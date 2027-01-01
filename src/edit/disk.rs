//! Boards and sheets on disk.

use std::fs;
use std::path::{Path, PathBuf};

use ecad_edit::file::{Keep, ReplaceError, backup_of, replace};
use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};
use ecad_model::stackup::Stackup;

use super::{
    BoardBytes, EditError, FieldChange, FieldsChanged, SimulationChange, SimulationChanged,
    StackupChanged, change_fields, change_simulation,
};

/// Altium Designer puts no file beside one that it has open.
fn no_lock(_: &Path) -> Option<PathBuf> {
    None
}

impl From<ReplaceError> for EditError {
    fn from(e: ReplaceError) -> Self {
        match e {
            ReplaceError::Changed(path) => Self::Changed(path),
            ReplaceError::ReadOnly(path) => Self::ReadOnly(path),
            ReplaceError::Busy { staging } => Self::Busy { staging },
            ReplaceError::Io { path, error } => Self::Io { path, error },
            e => Self::Unsupported(e.to_string()),
        }
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, EditError> {
    fs::read(path).map_err(|error| EditError::Io {
        path: path.to_owned(),
        error,
    })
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
        let bytes = read_file(&self.path)?;
        if let Some(known) = self.known.as_ref().filter(|k| k.bytes() == bytes) {
            return Ok(known.clone());
        }
        let name = self.path.file_name().unwrap_or_default();
        let known = BoardBytes::new(name.to_string_lossy(), bytes)?;
        self.known = Some(known.clone());
        Ok(known)
    }

    fn replace(&mut self, now: &BoardBytes, written: BoardBytes) -> Result<(), EditError> {
        replace(&self.path, now.bytes(), written.bytes(), self.keep, no_lock)?;
        self.known = Some(written);
        Ok(())
    }

    /// Gives the board another layer stack, as [`change_stackup`](super::change_stackup). `expected` is the stack that `new` was made from.
    ///
    /// # Errors
    /// As [`change_stackup`](super::change_stackup) and [`ecad_edit::file::replace`]; [`EditError::Changed`] also when the stack in the file is no longer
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

/// [`change_fields`] on a `.SchDoc` file. `keep` says what to leave beside it; nothing is written when no field changes.
/// Someone who saves at the same moment loses nothing: the changes are then made in the new file.
///
/// # Errors
/// As [`change_fields`] and [`ecad_edit::file::replace`]; [`EditError::Changed`] when the file is being saved again and again.
pub fn change_fields_in_file(
    path: &Path,
    changes: &[FieldChange],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    in_file(path, keep, |bytes| {
        let result = change_fields(bytes, changes)?;
        let written = (!result.changed.is_empty()).then(|| result.bytes.clone());
        Ok((result, written))
    })
    .map(|(mut result, backup)| {
        result.backup = backup;
        result
    })
}

/// [`change_simulation`] on a `.SchDoc` file, as [`change_fields_in_file`]. Returns the path of the backup too.
///
/// # Errors
/// As [`change_fields_in_file`].
pub fn change_simulation_in_file(
    path: &Path,
    changes: &[SimulationChange],
    keep: Keep,
) -> Result<(SimulationChanged, Option<PathBuf>), EditError> {
    in_file(path, keep, |bytes| {
        let result = change_simulation(bytes, changes)?;
        let written = (!result.changed.is_empty()).then(|| result.bytes.clone());
        Ok((result, written))
    })
}

/// Changes a file by its bytes, and again when somebody saved it meanwhile. Returns the path of the backup too.
fn in_file<T>(
    path: &Path,
    keep: Keep,
    change: impl Fn(&[u8]) -> Result<(T, Option<Vec<u8>>), EditError>,
) -> Result<(T, Option<PathBuf>), EditError> {
    for _ in 0..TRIES {
        let bytes = read_file(path)?;
        let (result, written) = change(&bytes)?;
        let Some(written) = written else {
            return Ok((result, None));
        };
        match replace(path, &bytes, &written, keep, no_lock) {
            Err(ReplaceError::Changed(_)) => {}
            done => return Ok((result, done?)),
        }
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
    use ecad_model::geometry::Point;
    use ecad_model::layer::LayerSpan;
    use std::sync::Arc;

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
