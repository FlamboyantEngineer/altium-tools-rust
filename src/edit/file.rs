//! A board file on disk.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};
use ecad_model::geometry::{Point, Shape};

use super::{
    EditError, FieldChange, FieldsChanged, change_board, change_fields, read_board, unbroken,
};

/// A `.PcbDoc` file as a [`Target`] for bursts of changes.
///
/// What is open in Altium Designer but not saved is not in the file: save first, and let Altium load the file again
/// afterwards. The file before the last burst is kept beside it, with `.bak` after its name.
#[derive(Debug, Clone)]
pub struct BoardFile {
    path: PathBuf,
}

impl BoardFile {
    /// The board in the file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the file as it was before the last burst is.
    pub fn backup(&self) -> PathBuf {
        beside(&real(&self.path), "bak")
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn snapshot(&self, bytes: &[u8]) -> Result<Snapshot, EditError> {
        let read = read_board(&self.name(), bytes).map_err(EditError::Read)?;
        // A plan for a board that lacks some of its copper would short it.
        unbroken(bytes)?;
        Ok(read)
    }
}

/// The file that a link stands for, so that the link stays one.
fn real(path: &Path) -> PathBuf {
    let link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let real = link.then(|| fs::canonicalize(path).ok()).flatten();
    real.unwrap_or_else(|| path.to_owned())
}

/// Whether two shapes of copper are the same, but for Altium's steps of 2.54 nm.
fn near(a: &Shape, b: &Shape) -> bool {
    let close = |a: Point, b: Point| a.distance(b) < 10.0;
    match (a, b) {
        (Shape::Line { start: a, end: b }, Shape::Line { start: c, end: d }) => {
            close(*a, *c) && close(*b, *d)
        }
        (
            Shape::Arc {
                center: a,
                radius: r,
                sweep: s,
                ..
            },
            Shape::Arc {
                center: b,
                radius: q,
                sweep: t,
                ..
            },
        ) => close(*a, *b) && (r - q).abs() < 10 && (s.abs() - t.abs()).abs() < 0.001,
        _ => false,
    }
}

fn net_name(board: &ecad_model::Board, net: Option<ecad_model::board::NetId>) -> Option<&str> {
    net.and_then(|n| board.nets.get(n)).map(|n| n.name.as_str())
}

/// Whether a file that was written holds what was planned. `added` are the ids of the new copper in it.
fn as_planned(written: &Snapshot, planned: &Snapshot, added: &[String]) -> bool {
    let (w, p) = (&written.board, &planned.board);
    let count = |b: &ecad_model::Board| {
        let copper = (b.tracks.len(), b.vias.len(), b.pads.len());
        (copper, b.components.len(), b.zones.len(), b.graphics.len())
    };
    if count(w) != count(p) {
        return false;
    }
    let same = |a: i64, b: i64| (a - b).abs() < 10;
    let close = |a: Point, b: Point| a.distance(b) < 10.0;
    let mut parts = w.components.iter().zip(&p.components);
    let mut pads = w.pads.iter().zip(&p.pads);
    if !parts.all(|(a, b)| close(a.position, b.position))
        || !pads.all(|(a, b)| close(a.position, b.position))
    {
        return false;
    }
    // New copper comes last in the plan.
    let (vias, tracks): (Vec<&String>, Vec<_>) = added.iter().partition(|id| id.starts_with("via"));
    let find =
        |ids: &[Option<String>], id: &String| ids.iter().position(|i| i.as_ref() == Some(id));
    let mut new_tracks = tracks
        .iter()
        .zip(&p.tracks[p.tracks.len() - tracks.len()..]);
    let mut new_vias = vias.iter().zip(&p.vias[p.vias.len() - vias.len()..]);
    new_tracks.all(|(id, planned)| {
        let index = find(&written.ids.tracks, id);
        index.is_some_and(|i| {
            let track = &w.tracks[i];
            track.layer == planned.layer
                && net_name(w, track.net) == net_name(p, planned.net)
                && same(track.width, planned.width)
                && near(&track.shape, &planned.shape)
        })
    }) && new_vias.all(|(id, planned)| {
        let index = find(&written.ids.vias, id);
        index.is_some_and(|i| {
            let via = &w.vias[i];
            close(via.position, planned.position)
                && via.span == planned.span
                && net_name(w, via.net) == net_name(p, planned.net)
                && same(via.diameter, planned.diameter)
                && same(via.drill, planned.drill)
                && via.layer_diameters.is_empty()
        })
    })
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.to_owned().into_os_string();
    name.push(".");
    name.push(end);
    name.into()
}

/// Puts `new` in the place of `old` and keeps that as the backup. `false` when the file is no longer `old`.
fn replace(path: &Path, old: &[u8], new: &[u8]) -> Result<bool, EditError> {
    let path = &real(path);
    let permissions = fs::metadata(path).map_err(EditError::Io)?.permissions();
    if permissions.readonly() {
        let why = format!("{} is read-only", path.display());
        return Err(EditError::Unsupported(why));
    }
    // Own the staging directory exclusively so two edits cannot share scratch files.
    let stage = beside(path, "editing");
    fs::create_dir(&stage).map_err(|e| {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return EditError::Io(e);
        }
        EditError::Unsupported(format!(
            "{} exists: another edit is at work, or one was interrupted. In that case take out the backup if it \
             holds one, and delete it",
            stage.display()
        ))
    })?;
    let written = stage.join("document");
    let original = stage.join("original");
    let previous = stage.join("previous");
    let backup = beside(path, "bak");
    let swap = || {
        File::create_new(&written)?.write_all(new)?;
        fs::set_permissions(&written, permissions)?;
        File::create_new(&original)?.write_all(old)?;
        // Someone may have saved while this was at work.
        if fs::read(path)? != old {
            return Ok(false);
        }
        // Windows can allow a read but refuse replacement while an editor has the
        // file open. Keep the previous backup until the document rename succeeds.
        let metadata = match fs::symlink_metadata(&backup) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let saved = metadata.is_some();
        if let Some(meta) = metadata {
            if !meta.is_file() || meta.permissions().readonly() {
                return Err(std::io::Error::other(format!(
                    "cannot replace {}",
                    backup.display()
                )));
            }
            fs::rename(&backup, &previous)?;
        }
        if let Err(error) = fs::rename(&original, &backup) {
            if saved {
                fs::rename(&previous, &backup)?;
            }
            return Err(error);
        }
        if let Err(error) = fs::rename(&written, path) {
            if saved {
                fs::rename(&previous, &backup)?;
            } else {
                fs::remove_file(&backup)?;
            }
            return Err(error);
        }
        if saved {
            let _ = fs::remove_file(&previous);
        }
        Ok(true)
    };
    let done = swap();
    if !matches!(done, Ok(true)) {
        let _ = fs::remove_file(&written);
        let _ = fs::remove_file(&original);
    }
    // A backup which could not be restored must stay in the staging directory.
    let _ = fs::remove_dir(&stage);
    done.map_err(EditError::Io)
}

/// [`change_fields`] on a `.SchDoc` file. The file as it was is kept beside it, with `.bak` after its name; nothing is
/// written when no field changes. Someone who saves at the same moment loses nothing: the changes are then made in the new
/// file.
///
/// # Errors
/// As [`change_fields`], or when the file cannot be read or written.
pub fn change_fields_in_file(
    path: &Path,
    changes: &[FieldChange],
) -> Result<FieldsChanged, EditError> {
    for _ in 0..TRIES {
        let bytes = fs::read(path).map_err(EditError::Io)?;
        let result = change_fields(&bytes, changes)?;
        if result.changed.is_empty() || replace(path, &bytes, &result.bytes)? {
            return Ok(result);
        }
    }
    let why = format!("{} is being saved again and again", path.display());
    Err(EditError::Unsupported(why))
}

/// How many times a file may change between reading and writing.
const TRIES: usize = 5;

impl Target for BoardFile {
    type Error = EditError;

    /// Nothing: a file has no undo, no check and no pours that fill themselves.
    fn access(&self) -> Access {
        Access::default()
    }

    fn read(&mut self) -> Result<Snapshot, EditError> {
        self.snapshot(&fs::read(&self.path).map_err(EditError::Io)?)
    }

    fn apply(
        &mut self,
        _title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<EditError>> {
        let bytes = fs::read(&self.path).map_err(EditError::Io)?;
        let now = self.snapshot(&bytes)?;
        // Ids are places in the file, so these have to be the same too.
        if now.content() != expected.content() || now.ids != expected.ids {
            return Err(ApplyError::Changed);
        }
        let changed = change_board(&self.name(), &bytes, changes)?;
        let written = self.snapshot(&changed.bytes)?;
        let planned = now
            .with(changes)
            .map_err(|e| EditError::Unsupported(e.to_string()))?;
        if !as_planned(&written, &planned, &changed.added) {
            let why = "the changed file does not read back as planned; the board is as before";
            return Err(EditError::Unsupported(why.to_owned()).into());
        }

        if !replace(&self.path, &bytes, &changed.bytes)? {
            return Err(ApplyError::Changed);
        }
        Ok(Applied {
            added: changed.added,
            notes: changed.notes,
        })
    }
}
