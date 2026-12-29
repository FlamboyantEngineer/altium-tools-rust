//! Adds documents to a project file.

use std::collections::HashSet;
use std::fmt::Write as _;

use super::{document_path, numbered, parse, parse_prjpcb_bytes, project_text};
use crate::FileKind;
use crate::props::{fold, to_windows_1252, windows_1252};

/// Why documents were not added to a project file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProjectEditError {
    /// The bytes are not those of a project or a library package.
    NotAProject,
    /// This path is empty, or has spaces around it or a line end, which the file cannot hold.
    Path(String),
    /// This path has a character that the encoding of the file lacks.
    Encoding(String),
    /// There is no number for another document.
    TooMany,
}

impl std::fmt::Display for ProjectEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAProject => f.write_str("this is not a project file"),
            Self::Path(path) => write!(f, "{path:?} cannot be the path of a document"),
            Self::Encoding(path) => {
                write!(
                    f,
                    "the encoding of the project file does not have every character of {path}"
                )
            }
            Self::TooMany => f.write_str("the project file has no number for another document"),
        }
    }
}

impl std::error::Error for ProjectEditError {}

/// How a project file writes its text.
#[derive(Clone, Copy)]
enum Encoding {
    Utf16Le,
    Utf16Be,
    Utf8,
    Windows1252,
}

impl Encoding {
    fn of(bytes: &[u8]) -> Self {
        if bytes.starts_with(&[0xff, 0xfe]) {
            Self::Utf16Le
        } else if bytes.starts_with(&[0xfe, 0xff]) {
            Self::Utf16Be
        } else if bytes.starts_with(b"\xef\xbb\xbf") || std::str::from_utf8(bytes).is_ok() {
            Self::Utf8
        } else {
            Self::Windows1252
        }
    }

    /// `text` in this encoding, or `None` when it lacks a character.
    fn encode(self, text: &str) -> Option<Vec<u8>> {
        Some(match self {
            Self::Utf16Le => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            Self::Utf16Be => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Windows1252 => {
                Some(to_windows_1252(text)).filter(|bytes| windows_1252(bytes) == text)?
            }
        })
    }
}

/// Lists the documents at `paths` in the project or library package in `manifest`, and gives the new file. An empty
/// `manifest` starts a new one.
///
/// A path goes from the folder of the file, with `/` or `\\` between its parts. One that is listed already is not
/// added again. All bytes of `manifest` stay as they are.
///
/// # Errors
/// When `manifest` is something else, or a path cannot be written to it. Nothing is added then.
///
/// # Examples
///
/// ```
/// use altium_tools::project::{add_documents, library_sources};
///
/// let package = b"[Design]\r\nVersion=1.0\r\n[Document1]\r\nDocumentPath=Parts.SchLib\r\n";
/// let package = add_documents(package, &["Parts.SchLib", "lib/Parts.PcbLib"])?;
/// assert_eq!(library_sources(&package), ["Parts.SchLib", "lib\\Parts.PcbLib"]);
/// # Ok::<(), altium_tools::project::ProjectEditError>(())
/// ```
pub fn add_documents(manifest: &[u8], paths: &[&str]) -> Result<Vec<u8>, ProjectEditError> {
    let encoding = Encoding::of(manifest);
    let wide = matches!(encoding, Encoding::Utf16Le | Encoding::Utf16Be);
    let text = project_text(manifest);
    let parsed = parse(&text);
    let blank = text.trim_start_matches('\u{feff}').trim().is_empty();
    if !(parsed.is_project || blank) || wide && !manifest.len().is_multiple_of(2) {
        return Err(ProjectEditError::NotAProject);
    }
    let identity = |path: &str| fold(&document_path(path));
    let mut listed: HashSet<String> = parsed.spellings.iter().map(|p| identity(p)).collect();
    let mut number = text.lines().filter_map(document_number).max().unwrap_or(0);
    let mut out = manifest.to_vec();
    for &path in paths {
        if path.trim() != path || path.is_empty() || path.contains(['\r', '\n', '\0']) {
            return Err(ProjectEditError::Path(path.to_owned()));
        }
        if !listed.insert(identity(path)) {
            continue;
        }
        number = number.checked_add(1).ok_or(ProjectEditError::TooMany)?;
        let mut section = String::new();
        if !out.is_empty() {
            section.push_str("\r\n");
        }
        let written = path.replace('/', "\\");
        let _ = write!(section, "[Document{number}]\r\nDocumentPath={written}\r\n");
        let section = encoding.encode(&section);
        out.extend(section.ok_or_else(|| ProjectEditError::Encoding(path.to_owned()))?);
    }
    Ok(out)
}

/// The number of a line such as `[Document7]`.
fn document_number(line: &str) -> Option<u32> {
    let line = line.trim_start_matches('\u{feff}').trim();
    let name = line.strip_prefix('[')?.strip_suffix(']')?;
    let upper = name.to_ascii_uppercase();
    let digits = numbered(&upper, "DOCUMENT")?;
    // A larger section number likewise leaves no room for another document.
    Some(digits.parse().unwrap_or(u32::MAX))
}

/// The libraries of symbols and footprints that a project or library package lists, in its order and as it writes them.
pub fn library_sources(bytes: &[u8]) -> Vec<String> {
    let mut documents = parse_prjpcb_bytes(bytes).documents;
    documents.retain(|path| {
        matches!(
            FileKind::of(path),
            Some(FileKind::SymbolLibrary | FileKind::FootprintLibrary)
        )
    });
    documents
}
