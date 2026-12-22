//! A board file on disk.

use std::fs;
use std::path::{Path, PathBuf};

use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};

use super::{EditError, change_board, read_board};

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
        self.beside("bak")
    }

    fn beside(&self, end: &str) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".");
        name.push(end);
        name.into()
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn snapshot(&self, bytes: &[u8]) -> Result<Snapshot, EditError> {
        read_board(&self.name(), bytes).map_err(EditError::Read)
    }
}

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
        let written = self.snapshot(&changed.bytes)?.board;
        let planned = now
            .with(changes)
            .map_err(|e| EditError::Unsupported(e.to_string()))?
            .board;
        let count = |b: &ecad_model::Board| {
            let copper = (b.tracks.len(), b.vias.len(), b.pads.len());
            (copper, b.components.len(), b.zones.len(), b.graphics.len())
        };
        if count(&written) != count(&planned) {
            let why = "the changed file does not read back as planned; the board is as before";
            return Err(EditError::Unsupported(why.to_owned()).into());
        }

        let permissions = fs::metadata(&self.path)
            .map_err(EditError::Io)?
            .permissions();
        if permissions.readonly() {
            let why = format!("{} is read-only", self.path.display());
            return Err(EditError::Unsupported(why).into());
        }
        let new = self.beside("new");
        let replace = || {
            fs::write(&new, &changed.bytes)?;
            fs::set_permissions(&new, permissions)?;
            // Someone may have saved while this was at work.
            if fs::read(&self.path)? != bytes {
                return Ok(false);
            }
            fs::write(self.backup(), &bytes)?;
            fs::rename(&new, &self.path)?;
            Ok(true)
        };
        let done = replace();
        if !matches!(done, Ok(true)) {
            let _ = fs::remove_file(&new);
        }
        if !done.map_err(EditError::Io)? {
            return Err(ApplyError::Changed);
        }
        Ok(Applied {
            added: changed.added,
            notes: changed.notes,
        })
    }
}
