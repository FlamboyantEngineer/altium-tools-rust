//! Boards in memory and files on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};
use ecad_model::board::{Via, ViaMask};
use ecad_model::geometry::{Point, Shape};
use ecad_model::layer::Layer;
use ecad_model::stackup::Stackup;

use super::{
    Changed, EditError, FieldChange, FieldsChanged, Keep, StackupChanged, backup_of, change,
    change_fields, change_stackup, open, read, replace_file, unbroken, unsupported,
};
use crate::pcb::Places;

/// The bytes of a `.PcbDoc` file as a [`Target`] for bursts of changes, for a program that has them from elsewhere than
/// a disk: an upload, a database, a browser.
///
/// Each burst gives new [`bytes`](Self::bytes), which are read back and compared with the plan first.
///
/// ```no_run
/// use altium_tools::edit::BoardBytes;
/// use ecad_edit::{Options, Target, run};
///
/// # let upload = Vec::new();
/// let mut board = BoardBytes::new("main.PcbDoc", upload)?;
/// let read = board.read()?;
/// let changes = Vec::new();
/// let report = run(&mut board, &read, changes, &Options::default(), |_, _| Vec::new());
/// let changed = board.into_bytes();
/// # Ok::<(), altium_tools::edit::EditError>(())
/// ```
#[derive(Debug, Clone)]
pub struct BoardBytes {
    name: String,
    known: Arc<Known>,
    /// Whether a change wrote them.
    written: bool,
}

/// A board that was read from these bytes.
struct Known {
    bytes: Vec<u8>,
    snapshot: Snapshot,
    places: Places,
}

impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("Known");
        out.field("length", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl BoardBytes {
    /// Reads the board in `bytes`. `file_name` names it in the design and in errors.
    ///
    /// # Errors
    /// When it cannot be read, or some of its copper or parts are damaged.
    pub fn new(file_name: impl Into<String>, bytes: Vec<u8>) -> Result<Self, EditError> {
        let name = file_name.into();
        let cf = open(&bytes)?;
        let (snapshot, places) = read(&name, &cf).map_err(EditError::Read)?;
        // A plan for a board that lacks some of its copper would short it.
        unbroken(&cf)?;
        drop(cf);
        let known = Known {
            bytes,
            snapshot,
            places,
        };
        Ok(Self {
            name,
            known: Arc::new(known),
            written: false,
        })
    }

    /// The file as it is now.
    pub fn bytes(&self) -> &[u8] {
        &self.known.bytes
    }

    /// The file as it is now.
    pub fn into_bytes(self) -> Vec<u8> {
        match Arc::try_unwrap(self.known) {
            Ok(known) => known.bytes,
            Err(shared) => shared.bytes.clone(),
        }
    }

    /// Gives the board another layer stack, as [`change_stackup`]. `expected` is the stack that `new` was made from.
    ///
    /// # Errors
    /// As [`change_stackup`], or [`EditError::Changed`] when the stack is no longer `expected`.
    pub fn change_stackup(
        &mut self,
        expected: &Stackup,
        new: &Stackup,
    ) -> Result<StackupChanged, EditError> {
        let (written, changed) = self.with_stackup(expected, new)?;
        *self = written;
        Ok(changed)
    }

    fn with_stackup(
        &self,
        expected: &Stackup,
        new: &Stackup,
    ) -> Result<(Self, StackupChanged), EditError> {
        if self.known.snapshot.board.stack() != *expected {
            return Err(EditError::Changed((&self.name).into()));
        }
        let changed = change_stackup(&self.name, &self.known.bytes, new)?;
        Ok((self.read_back(changed.bytes.clone())?, changed))
    }

    /// The board with changes, which reads back as planned.
    pub(super) fn with(&self, changes: &[Change]) -> Result<(Self, Changed), EditError> {
        let now = &*self.known;
        let cf = open(&now.bytes)?;
        let (changed, planned) = change(&cf, &now.snapshot, &now.places, changes)?;
        let written = self.read_back(changed.bytes.clone())?;
        if as_planned(&written.known.snapshot, &planned, &changed.added) {
            Ok((written, changed))
        } else {
            Err(unsupported(
                "the changed file does not read back as planned; the board is as before",
            ))
        }
    }

    fn with_expected(
        &self,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<(Self, Applied), ApplyError<EditError>> {
        if !same_board(&self.known.snapshot, expected) {
            return Err(ApplyError::Changed);
        }
        let (written, changed) = self.with(changes)?;
        let applied = Applied {
            added: changed.added,
            notes: changed.diagnostics.into_iter().map(|d| d.message).collect(),
        };
        Ok((written, applied))
    }

    fn read_back(&self, bytes: Vec<u8>) -> Result<Self, EditError> {
        let mut written = Self::new(self.name.clone(), bytes)?;
        written.written = true;
        Ok(written)
    }
}

impl Target for BoardBytes {
    type Error = EditError;

    /// Nothing: bytes have no undo, no check and no pours that fill themselves.
    fn access(&self) -> Access {
        Access::default()
    }

    fn read(&mut self) -> Result<Snapshot, EditError> {
        Ok(self.known.snapshot.clone())
    }

    fn apply(
        &mut self,
        _title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<EditError>> {
        let (written, applied) = self.with_expected(expected, changes)?;
        *self = written;
        Ok(applied)
    }

    /// The changes that a `.PcbDoc` cannot hold, with the designator of the part or the net and place of the copper.
    /// None when the board is no longer `board`: [`apply`](Target::apply) tells that.
    fn unsupported(&mut self, board: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let known = &*self.known;
        if !same_board(&known.snapshot, board) {
            return Vec::new();
        }
        let refused = open(&known.bytes)
            .and_then(|cf| super::refused(&cf, &known.snapshot, &known.places, changes));
        refused.unwrap_or_default()
    }

    fn written(&mut self) -> Option<Snapshot> {
        self.written.then(|| self.known.snapshot.clone())
    }
}

/// A `.PcbDoc` file on disk as a [`Target`] for bursts of changes: [`BoardBytes`] with a path.
///
/// What is open in Altium Designer but not saved is not in the file: save first, and let Altium load the file again
/// afterwards.
///
/// The file as the user left it is kept beside it, unless [`keep`](Self::keep) says otherwise.
///
/// It remembers the board it read or wrote last, and reads the file's bytes again but not the board in them when they
/// are the same.
#[derive(Debug, Clone)]
pub struct BoardFile {
    path: PathBuf,
    keep: Keep,
    known: Option<BoardBytes>,
}

impl BoardFile {
    /// The board in the file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            keep: Keep::default(),
            known: None,
        }
    }

    /// Says what to leave beside the file when it is changed.
    #[must_use]
    pub fn keep(self, keep: Keep) -> Self {
        Self { keep, ..self }
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the file is kept with [`Keep::Beside`] as it was before the bursts, or will be with the next one. This
    /// looks at the files on disk.
    pub fn backup(&self) -> PathBuf {
        backup_of(&self.path)
    }

    /// The board that is in the file now.
    fn current(&mut self) -> Result<BoardBytes, EditError> {
        let bytes = fs::read(&self.path).map_err(EditError::io(&self.path))?;
        if let Some(known) = self.known.as_ref().filter(|k| k.bytes() == bytes) {
            return Ok(known.clone());
        }
        let name = self.path.file_name().unwrap_or_default();
        let known = BoardBytes::new(name.to_string_lossy(), bytes)?;
        self.known = Some(known.clone());
        Ok(known)
    }

    fn replace(&mut self, now: &BoardBytes, written: BoardBytes) -> Result<(), EditError> {
        replace_file(&self.path, now.bytes(), written.bytes(), self.keep)?;
        self.known = Some(written);
        Ok(())
    }

    /// Gives the board another layer stack, as [`change_stackup`]. `expected` is the stack that `new` was made from.
    ///
    /// # Errors
    /// As [`change_stackup`] and [`replace_file`]; [`EditError::Changed`] also when the stack in the file is no longer
    /// `expected`.
    pub fn change_stackup(
        &mut self,
        expected: &Stackup,
        new: &Stackup,
    ) -> Result<StackupChanged, EditError> {
        let now = self.current()?;
        let (written, changed) = now.with_stackup(expected, new).map_err(|e| match e {
            // By its path rather than its name.
            EditError::Changed(_) => EditError::Changed(self.path.clone()),
            e => e,
        })?;
        self.replace(&now, written)?;
        Ok(changed)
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
                && same_finish(via, planned)
        })
    })
}

/// Whether the lands and the mask openings of a via are as planned.
fn same_finish(via: &Via, planned: &Via) -> bool {
    let same = |a: Option<i64>, b: Option<i64>| match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() < 20,
        (None, None) => true,
        _ => false,
    };
    // An opening within the hole is none.
    let opening = |v: &Via, side: usize| match v.mask[side] {
        ViaMask::Open { diameter } if diameter > v.drill => Some(diameter),
        ViaMask::Open { .. } | ViaMask::Covered => None,
    };
    let layers = [via, planned].map(|v| v.layer_diameters.iter().map(|(layer, _)| *layer));
    let mut layers = layers.into_iter().flatten();
    let ends = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].into_iter();
    layers.all(|l| same(via.diameter_on(l), planned.diameter_on(l)))
        && ends.enumerate().all(|(side, end)| {
            let planned = planned
                .diameter_on(end)
                .and_then(|_| opening(planned, side));
            same(opening(via, side), planned)
        })
}

/// [`change_fields`] on a `.SchDoc` file. `keep` says what to leave beside it; nothing is written when no field changes.
/// Someone who saves at the same moment loses nothing: the changes are then made in the new file.
///
/// # Errors
/// As [`change_fields`] and [`replace_file`]; [`EditError::Changed`] when the file is being saved again and again.
pub fn change_fields_in_file(
    path: &Path,
    changes: &[FieldChange],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    for _ in 0..TRIES {
        let bytes = fs::read(path).map_err(EditError::io(path))?;
        let mut result = change_fields(&bytes, changes)?;
        if !result.changed.is_empty() {
            result.backup = match replace_file(path, &bytes, &result.bytes, keep) {
                Err(EditError::Changed(_)) => continue,
                done => done?,
            };
        }
        return Ok(result);
    }
    Err(EditError::Changed(path.to_owned()))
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
        self.current()?.read()
    }

    fn apply(
        &mut self,
        _title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<EditError>> {
        let now = self.current()?;
        let (written, applied) = now.with_expected(expected, changes)?;
        match self.replace(&now, written) {
            Ok(()) => Ok(applied),
            Err(EditError::Changed(_)) => Err(ApplyError::Changed),
            Err(e) => Err(e.into()),
        }
    }

    /// As that of [`BoardBytes`], and none when the board cannot be read.
    fn unsupported(&mut self, board: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let known = self.known.clone().or_else(|| self.current().ok());
        known.map_or_else(Vec::new, |mut k| k.unsupported(board, changes))
    }

    fn written(&mut self) -> Option<Snapshot> {
        self.known.as_mut()?.written()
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
            finish: None,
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
        assert!(Arc::ptr_eq(&first.known, &file.current().unwrap().known));
        assert_eq!(file.written(), None);

        file.apply("", &start, &[via(5.0)]).unwrap();
        let written = file.known.clone().unwrap();
        assert_eq!(written.bytes(), fs::read(&path).unwrap());
        let now = file.read().unwrap();
        assert!(Arc::ptr_eq(&written.known, &file.current().unwrap().known));
        assert_eq!(now.board.vias.len(), start.board.vias.len() + 1);
        assert_eq!(file.written(), Some(now));

        fs::copy("tests/samples/simple.PcbDoc", &path).unwrap();
        assert_eq!(file.read().unwrap(), start);
        assert_eq!(file.written(), None);
    }
}
