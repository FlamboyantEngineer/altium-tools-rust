//! Which files a project is made of.

use std::collections::{HashMap, HashSet};

use ecad_model::files::Loaded;

use super::{MAX_SPELLINGS, NetScope, ProjectFile, document_path, parse, project_text};
use crate::FileKind;
use crate::props::fold;

/// The documents of a project by what they are to its design, each list in the order of the
/// project file. Output jobs, bills of materials and other documents that no reader here opens
/// are in none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
#[non_exhaustive]
pub struct ProjectDocuments {
    /// The file of the board. Of several boards it is the one that [`BoardChoice`](super::BoardChoice) names, else
    /// the first one that can be read.
    pub board: Option<String>,
    /// The other boards of the project, each a [`BoardChoice::Named`](super::BoardChoice::Named) of its own.
    pub other_boards: Vec<String>,
    /// Sheets and sheet templates.
    pub sheets: Vec<String>,
    /// Annotation files.
    pub annotations: Vec<String>,
    /// Harness files.
    pub harnesses: Vec<String>,
    /// Libraries of symbols and footprints. They are no part of the design: open them on their
    /// own.
    pub libraries: Vec<String>,
    /// Documents of the design that are not there or cannot be loaded. [`project_documents`] has only
    /// their paths from the project's folder.
    pub missing: Vec<String>,
    /// Boards and sheets that are there and are damaged or of another format. Only
    /// [`open_project`](super::open_project) can tell.
    pub unreadable: Vec<String>,
}

impl ProjectDocuments {
    /// The files that the design is read from: the board, the sheets, and the annotation and
    /// harness files.
    pub fn used(&self) -> impl Iterator<Item = &str> {
        let others = [&self.sheets, &self.annotations, &self.harnesses];
        let others = others.into_iter().flatten();
        self.board.iter().chain(others).map(String::as_str)
    }

    /// Puts a document that is there into its list.
    pub(super) fn add(&mut self, kind: FileKind, file: String) {
        match kind {
            FileKind::Board if self.board.is_none() => self.board = Some(file),
            FileKind::Board => self.other_boards.push(file),
            FileKind::Sheet | FileKind::SheetTemplate => self.sheets.push(file),
            FileKind::Annotation => self.annotations.push(file),
            FileKind::Harness => self.harnesses.push(file),
            FileKind::FootprintLibrary | FileKind::SymbolLibrary => self.libraries.push(file),
            // A project cannot be a document of another one, nor of a library package.
            FileKind::Project | FileKind::LibraryPackage => {}
        }
    }
}

/// A project that was read, and what it was read from.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OpenedProject {
    /// Its design, with the files that were read and those that are missing.
    pub loaded: Loaded,
    /// Its documents, by the paths the source was asked for.
    pub documents: ProjectDocuments,
    /// The project file, with parameters such as a title and a revision.
    pub project: ProjectFile,
    /// How far names of nets reach, never [`NetScope::Automatic`]: it says what that came to. `None` when no sheet
    /// was read.
    pub net_scope: Option<NetScope>,
}

/// Tells which files the project in `bytes` is made of, without reading them.
///
/// `find` gets each document's path from the project's folder and returns the caller's own name of the file, or
/// `None` when it is not there. A project can list one file in several spellings; it counts once
/// when `find` returns the same name for them.
///
/// # Examples
///
/// ```
/// use altium_tools::project::project_documents;
///
/// let project = b"[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Lib\\My.PcbLib\n\
///                 [Document3]\nDocumentPath=Main.PcbDoc\n[Document4]\nDocumentPath=Gone.SchDoc\n";
/// let found = project_documents(project, |path| {
///     (path != "Gone.SchDoc").then(|| format!("designs/{path}"))
/// });
/// assert_eq!(found.board.as_deref(), Some("designs/Main.PcbDoc"));
/// assert_eq!(found.sheets, ["designs/Top.SchDoc"]);
/// assert_eq!(found.libraries, ["designs/Lib/My.PcbLib"]);
/// assert_eq!(found.missing, ["Gone.SchDoc"]);
/// ```
pub fn project_documents(
    bytes: &[u8],
    mut find: impl FnMut(&str) -> Option<String>,
) -> ProjectDocuments {
    let mut out = ProjectDocuments::default();
    let mut seen = HashSet::new();
    let mut spellings: HashMap<String, usize> = HashMap::new();
    for document in parse(&project_text(bytes)).spellings {
        let Some(kind) = FileKind::of(&document) else {
            continue;
        };
        let path = document_path(&document);
        let before = spellings.entry(fold(&path)).or_default();
        *before += 1;
        if *before > MAX_SPELLINGS {
            continue;
        }
        match find(&path) {
            Some(file) => {
                if seen.insert(file.clone()) {
                    out.add(kind, file);
                }
            }
            // The other spellings of one file do not have to be there.
            None if *before == 1 && kind.is_read_in_project() => out.missing.push(path),
            None => {}
        }
    }
    out
}
