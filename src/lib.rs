//! Readers for Altium Designer files into the generic [`ecad_model`] design model, and writers
//! for libraries.
//!
//! | File | Read with | Result in [`Design`] | Written with |
//! | --- | --- | --- | --- |
//! | `.PcbDoc` board | [`read_pcbdoc`] | `board` | changed in place with the feature `edit` |
//! | `.PcbLib` footprints | [`read_pcblib`] | `footprints`, one board each | [`write::pcblib`], [`library::put_footprint`] |
//! | `.SchDoc`, `.SchDot` sheet | [`read_schdoc`] | `schematic` with one sheet | fields of parts changed in place with the feature `edit` |
//! | `.SchLib` symbols | [`read_schlib`] | `symbols` | [`write::schlib`], [`library::put_symbol`] |
//! | `.PrjPcb` project | [`read_project`], [`read_project_from`] | `schematic`, `board`, `variants` | [`project::add_documents`] lists more documents |
//!
//! [`read_any`] chooses the reader of a single file by its extension, or by what is in it when the name has none
//! that is known ([`FileKind`]). [`find_designs`] finds the projects, documents and libraries of a folder or an
//! upload, and [`open_design`] opens each with its reader. A project is more than its
//! files: it resolves sheet hierarchy, channels, net naming and project parameters, so open the
//! project when there is one.
//!
//! ```
//! let bytes = std::fs::read("tests/samples/simple.PcbDoc")?;
//! let design = altium_tools::read_any("simple.PcbDoc", &bytes)?;
//! let board = design.board.expect("a PcbDoc holds a board");
//! assert_eq!((board.components.len(), board.pads.len()), (3, 4));
//! // Lengths are nanometres.
//! assert_eq!(board.bbox().width(), 60_000_000);
//! // What was skipped or approximated.
//! for note in &design.diagnostics {
//!     println!("{}: {}", note.code, note.message);
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`library`] lists, reads, adds, copies, changes and removes the items of a library.
//!
//! Readers fail only when a file cannot be opened at all ([`Error`]). Everything else that cannot
//! be read is skipped and listed in [`Design::diagnostics`]. The `specs` folder of the repository
//! lists what is read and written, the defaults, the limits and the diagnostic codes.
//!
//! Some documents print the date and time. The caller passes them as a [`DocumentTime`] in
//! [`ReadOptions`]; readers that take none leave those fields as written, such as `=CurrentDate`. The same
//! options leave out 3D models and pictures, or bound their memory.
//!
//! Licensed under MIT or Apache-2.0, at your option.

#![cfg_attr(
    not(test),
    warn(
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::unwrap_in_result,
        clippy::unwrap_used
    )
)]
#![forbid(unsafe_code)]

mod binary;
mod compound;
mod compound_writer;
mod designs;
#[cfg(feature = "edit")]
pub mod desktop;
#[cfg(feature = "edit")]
pub mod edit;
mod extract;
mod file_kind;
pub mod library;
mod parameters;
pub mod pcb;
mod primitive_guids;
pub mod project;
mod props;
pub mod sch;
pub mod write;

pub use designs::{find_designs, open_design};
pub use file_kind::FileKind;
pub use pcb::{read_pcbdoc, read_pcblib};
pub use project::{open_project, parse_prjpcb, project_documents, read_project, read_project_from};
pub use sch::{read_schdoc, read_schlib};

use std::fmt;

use ecad_model::Design;

/// Reads any supported Altium file. The extension of `file_name` chooses the reader. When it is none that is
/// known, as in `upload` or `Main.PcbDoc.bak`, what is in the file does.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] for unknown files, projects included, or the reader's error.
///
/// # Examples
///
/// ```
/// let bytes = std::fs::read("tests/samples/simple.SchDoc")?;
/// let design = altium_tools::read_any("simple.SchDoc", &bytes)?;
/// let sheet = &design.schematic.expect("a SchDoc holds a schematic").sheets[0];
/// assert_eq!(sheet.symbols.len(), 3);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_any(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    read_any_with(file_name, bytes, &ReadOptions::default())
}

/// Local time displayed by document and print fields, as the caller gives it: this library reads
/// no clock. In the default, both texts are empty and the fields stay as the document has them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentTime {
    /// Display text for `CurrentDate` and `.Print_Date`.
    pub date: String,
    /// Display text for `CurrentTime` and `.Print_Time`.
    pub time: String,
}

impl DocumentTime {
    /// The texts for a local date and time, as `12/31/2026` and `1:05:09 PM`. Months and days
    /// count from 1, hours from 0 to 23.
    ///
    /// ```
    /// let at = altium_tools::DocumentTime::of([2026, 12, 31], [13, 5, 9]);
    /// assert_eq!((at.date.as_str(), at.time.as_str()), ("12/31/2026", "1:05:09 PM"));
    /// ```
    #[must_use]
    pub fn of([year, month, day]: [u16; 3], [hour, minute, second]: [u8; 3]) -> Self {
        let half = if hour < 12 { "AM" } else { "PM" };
        let hour = match hour % 12 {
            0 => 12,
            hour => hour,
        };
        Self {
            date: format!("{month}/{day}/{year}"),
            time: format!("{hour}:{minute:02}:{second:02} {half}"),
        }
    }
}

/// How much of a document is read. By default everything is, and texts that print the time stay as written.
///
/// ```
/// use altium_tools::ReadOptions;
///
/// // For a parts list: no 3D models and no pictures.
/// let options = ReadOptions { models: false, images: false, ..ReadOptions::default() };
/// let bytes = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let design = altium_tools::read_any_with("simple.PcbDoc", &bytes, &options)?;
/// assert_eq!(design.board.unwrap().components.len(), 3);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOptions {
    /// The time that documents print.
    pub time: DocumentTime,
    /// Unpacks embedded 3D models. Without them a model keeps its name and place, as
    /// [`ModelSource::Path`](ecad_model::board::ModelSource::Path).
    pub models: bool,
    /// Unpacks the pictures of sheets and symbols. Without them they are left out.
    pub images: bool,
    /// Most bytes that the 3D models or the pictures of one document unpack to. What does not fit is left out and
    /// reported. Fixed limits, 256 MiB for one model or for the pictures of a document, hold as well.
    pub max_embedded: usize,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            time: DocumentTime::default(),
            models: true,
            images: true,
            max_embedded: 1 << 30,
        }
    }
}

/// Like [`read_any`], with a document clock and with limits.
///
/// # Errors
///
/// Returns the same format and input errors as [`read_any`].
///
/// # Examples
///
/// ```
/// use altium_tools::{DocumentTime, ReadOptions, read_any_with};
///
/// let time = DocumentTime { date: "1/1/2026".into(), time: "12:00:00 PM".into() };
/// let options = ReadOptions { time, ..ReadOptions::default() };
/// let bytes = std::fs::read("tests/samples/simple.SchDoc")?;
/// let design = read_any_with("simple.SchDoc", &bytes, &options)?;
/// let texts = &design.schematic.unwrap().sheets[0].texts;
/// assert!(texts.iter().any(|t| t.text == "1/1/2026"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_any_with(
    file_name: &str,
    bytes: &[u8],
    options: &ReadOptions,
) -> Result<Design, Error> {
    match FileKind::of(file_name).or_else(|| FileKind::of_bytes(bytes)) {
        Some(FileKind::Board) => pcb::read_board_document(file_name, bytes, options),
        Some(FileKind::FootprintLibrary) => pcb::read_footprint_library(file_name, bytes, options),
        Some(FileKind::Sheet | FileKind::SheetTemplate) => {
            sch::read_document(file_name, bytes, options)
        }
        Some(FileKind::SymbolLibrary) => sch::read_symbol_library(file_name, bytes, options),
        None if is_ascii_document(bytes) => Err(Error::Ascii),
        Some(
            FileKind::Project | FileKind::LibraryPackage | FileKind::Annotation | FileKind::Harness,
        )
        | None => Err(Error::Unsupported),
    }
}

/// A number for [`ecad_model::Diagnostic::times`].
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `note` about `items`, all of them.
fn about_all(mut note: ecad_model::Diagnostic, items: Vec<String>) -> ecad_model::Diagnostic {
    note.count = Some(count(items.len()));
    note.items = items;
    note
}

/// Opens the container of a binary document.
fn open_compound(bytes: &[u8]) -> Result<compound::Compound<'_>, Error> {
    compound::Compound::open(bytes).map_err(|e| {
        if is_ascii_document(bytes) {
            Error::Ascii
        } else {
            Error::NotCompound(e)
        }
    })
}

/// Whether the file is one of property records without a container, as Altium Designer saves boards, sheets and
/// libraries as ASCII.
fn is_ascii_document(bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = text.trim_ascii_start();
    [&b"|RECORD="[..], b"|HEADER="].iter().any(|start| {
        let head = text.get(..start.len());
        head.is_some_and(|head| head.eq_ignore_ascii_case(start))
    })
}

/// Errors returned by the readers. Adding to a library has its own, [`library::LibraryError`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file is not an OLE compound document.
    NotCompound(std::io::Error),
    /// The file was saved as ASCII, which is read for sheets only. Altium Designer can save it in the binary format.
    Ascii,
    /// A stream the format requires is missing.
    MissingStream(&'static str),
    /// The file type is not supported.
    Unsupported,
    /// A file could not be read.
    Io {
        /// Its path, as given to the reader.
        path: String,
        /// Why.
        error: std::io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCompound(e) => write!(f, "not an Altium compound file: {e}"),
            Self::Ascii => f.write_str(
                "the file was saved as ASCII, which cannot be read; save it as a binary file in Altium Designer",
            ),
            Self::MissingStream(s) => write!(f, "missing stream {s}"),
            Self::Unsupported => f.write_str("unsupported file type"),
            Self::Io { path, error } => write!(f, "cannot read {path}: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotCompound(e) | Self::Io { error: e, .. } => Some(e),
            Self::Ascii | Self::MissingStream(_) | Self::Unsupported => None,
        }
    }
}

/// Compiles and runs the examples of the README with the documentation tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
