//! A board file on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};
use ecad_model::geometry::{Point, Shape};
use ecad_model::stackup::Stackup;

use super::backup::{backup, replace};
use super::{
    EditError, FieldChange, FieldsChanged, change, change_fields, change_stackup, open, read,
    unbroken,
};
use crate::pcb::Places;

/// A `.PcbDoc` file as a [`Target`] for bursts of changes.
///
/// What is open in Altium Designer but not saved is not in the file: save first, and let Altium load the file again
/// afterwards.
///
/// The file as the user left it is kept beside it, with `.bak` after its name, or `.2.bak` and so on when there is
/// another backup. Several bursts in a row have one backup, from before the first of them.
///
/// It remembers the board it read or wrote last, and reads the file's bytes again but not the board in them when they
/// are the same.
#[derive(Debug, Clone)]
pub struct BoardFile {
    path: PathBuf,
    known: Option<Arc<Known>>,
}

/// A board that was read from these bytes.
struct Known {
    bytes: Vec<u8>,
    snapshot: Snapshot,
    places: Places,
    /// Whether a [`BoardFile`] wrote them.
    written: bool,
}

impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("Known");
        out.field("length", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl BoardFile {
    /// The board in the file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            known: None,
        }
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the file is kept as it was before the bursts, or will be with the next one. This looks at the files on
    /// disk.
    pub fn backup(&self) -> PathBuf {
        backup(&self.path)
    }

    /// The board that is in the file now.
    fn current(&mut self) -> Result<Arc<Known>, EditError> {
        let bytes = fs::read(&self.path).map_err(EditError::Io)?;
        if let Some(known) = self.known.as_ref().filter(|k| k.bytes == bytes) {
            return Ok(Arc::clone(known));
        }
        let known = Arc::new(self.parse(bytes)?);
        self.known = Some(Arc::clone(&known));
        Ok(known)
    }

    /// Gives the board another layer stack, as [`change_stackup`]. `expected` is the stack that `new` was made from.
    /// Gives what to do or to know in Altium Designer.
    ///
    /// # Errors
    /// As [`change_stackup`], or when the file cannot be read or written, or its stack is no longer `expected`.
    pub fn change_stackup(
        &mut self,
        expected: &Stackup,
        new: &Stackup,
    ) -> Result<Vec<String>, EditError> {
        let changed = |path: &Path| {
            let why = "changed meanwhile: read it again";
            EditError::Unsupported(format!("{} {why}", path.display()))
        };
        let now = self.current()?;
        if now.snapshot.board.stack() != *expected {
            return Err(changed(&self.path));
        }
        let result = change_stackup(&self.name(), &now.bytes, new)?;
        let mut written = self.parse(result.bytes)?;
        written.written = true;
        if replace(&self.path, &now.bytes, &written.bytes)?.is_none() {
            return Err(changed(&self.path));
        }
        self.known = Some(Arc::new(written));
        Ok(result.notes)
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn parse(&self, bytes: Vec<u8>) -> Result<Known, EditError> {
        let cf = open(&bytes)?;
        let (snapshot, places) = read(&self.name(), &cf).map_err(EditError::Read)?;
        // A plan for a board that lacks some of its copper would short it.
        unbroken(&cf)?;
        drop(cf);
        Ok(Known {
            bytes,
            snapshot,
            places,
            written: false,
        })
    }
}

/// Whether two readings are of the same design. Ids are places in the file, so these have to be the same too.
fn same_board(a: &Snapshot, b: &Snapshot) -> bool {
    // Equal boards need no comparison of their contents, which looks at every item.
    a.ids == b.ids && (a == b || a.content() == b.content())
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

/// [`change_fields`] on a `.SchDoc` file. The file as the user left it is kept beside it, as for a
/// [`BoardFile`]; nothing is written when no field changes. Someone who saves at the same moment loses nothing: the changes are then made in the new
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
        let mut result = change_fields(&bytes, changes)?;
        if !result.changed.is_empty() {
            result.backup = replace(path, &bytes, &result.bytes)?;
            if result.backup.is_none() {
                continue;
            }
        }
        return Ok(result);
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
        Ok(self.current()?.snapshot.clone())
    }

    fn apply(
        &mut self,
        _title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<EditError>> {
        let now = self.current()?;
        if !same_board(&now.snapshot, expected) {
            return Err(ApplyError::Changed);
        }
        let cf = open(&now.bytes)?;
        let (changed, planned) = change(&cf, &now.snapshot, &now.places, changes)?;
        let mut written = self.parse(changed.bytes)?;
        written.written = true;
        if !as_planned(&written.snapshot, &planned, &changed.added) {
            let why = "the changed file does not read back as planned; the board is as before";
            return Err(EditError::Unsupported(why.to_owned()).into());
        }

        if replace(&self.path, &now.bytes, &written.bytes)?.is_none() {
            return Err(ApplyError::Changed);
        }
        self.known = Some(Arc::new(written));
        Ok(Applied {
            added: changed.added,
            notes: changed.notes,
        })
    }

    /// The changes that a `.PcbDoc` cannot hold, with the designator of the part or the net and place of the copper.
    /// None when the board cannot be read or is no longer `board`: [`apply`](Target::apply) tells that.
    fn unsupported(&mut self, board: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let known = self.known.clone().or_else(|| self.current().ok());
        let Some(known) = known.filter(|k| same_board(&k.snapshot, board)) else {
            return Vec::new();
        };
        let refused = open(&known.bytes)
            .and_then(|cf| super::refused(&cf, &known.snapshot, &known.places, changes));
        refused.unwrap_or_default()
    }

    fn written(&mut self) -> Option<Snapshot> {
        let known = self.known.as_ref().filter(|k| k.written);
        known.map(|k| k.snapshot.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::fixture;
    use ecad_model::layer::LayerSpan;

    fn via(x: f64) -> Change {
        Change::AddVia {
            position: Point::from_mm(x, 5.0),
            diameter: 600_000,
            drill: 300_000,
            span: LayerSpan::THROUGH,
            net: None,
        }
    }

    /// AT-ED-5.6: what is in memory already is not read again, and is given up when the file has other bytes.
    #[test]
    fn a_burst_reads_the_board_before_and_after_and_no_more() {
        let dir = fixture::Fixture::new();
        let path = dir.join("board.PcbDoc");
        fs::copy("tests/samples/simple.PcbDoc", &path).unwrap();
        let mut file = BoardFile::new(&path);
        let start = file.read().unwrap();
        let first = file.current().unwrap();
        assert!(Arc::ptr_eq(&first, &file.current().unwrap()));
        assert_eq!(file.written(), None);

        file.apply("", &start, &[via(5.0)]).unwrap();
        let written = file.known.clone().unwrap();
        assert_eq!(written.bytes, fs::read(&path).unwrap());
        let now = file.read().unwrap();
        assert!(Arc::ptr_eq(&written, &file.current().unwrap()));
        assert_eq!(now.board.vias.len(), start.board.vias.len() + 1);
        assert_eq!(file.written(), Some(now));

        fs::copy("tests/samples/simple.PcbDoc", &path).unwrap();
        assert_eq!(file.read().unwrap(), start);
        assert_eq!(file.written(), None);
    }
}
