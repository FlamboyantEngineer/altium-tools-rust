//! Readers for Altium Designer files into the generic [`ecad_model`] design model, and writers
//! for libraries.
//!
//! | File | Read with | Result in [`Design`] | Written with |
//! | --- | --- | --- | --- |
//! | `.PcbDoc` board | [`read_pcbdoc`] | `board` | changed in place with the feature `edit` |
//! | `.PcbLib` footprints | [`read_pcblib`] | `footprints`, one board each | [`write::pcblib`], [`library::put_footprint`] |
//! | `.SchDoc`, `.SchDot` sheet | [`read_schdoc`] | `schematic` with one sheet | fields of parts changed in place with the feature `edit` |
//! | `.SchLib` symbols | [`read_schlib`] | `symbols` | [`write::schlib`], [`library::put_symbol`] |
//! | `.PrjPcb` project | [`read_project`], [`read_project_with`] | `schematic`, `board`, `variants` | |
//!
//! [`read_any`] chooses the reader of a single file by its extension; [`FileKind`] holds them. A project is more than its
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
//! Some documents print the date and time. The caller passes them as a [`DocumentTime`] to
//! [`read_any_at`] and [`project::ProjectOptions`]; readers that take none leave those fields as
//! written, such as `=CurrentDate`.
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

pub use file_kind::FileKind;
pub use pcb::{read_pcbdoc, read_pcblib};
pub use project::{
    open_project, open_project_files, parse_prjpcb, project_documents, read_project,
    read_project_with, read_project_with_time,
};
pub use sch::{read_schdoc, read_schlib};

use std::fmt;

use ecad_model::Design;

/// Reads any supported Altium file, choosing the reader by file extension.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] for unknown extensions, projects included, or the reader's
/// error.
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
    read_any_at(file_name, bytes, &DocumentTime::default())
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

/// Like [`read_any`], with a supplied document clock.
///
/// # Errors
///
/// Returns the same format and input errors as [`read_any`].
///
/// # Examples
///
/// ```
/// use altium_tools::{DocumentTime, read_any_at};
///
/// let at = DocumentTime { date: "1/1/2026".into(), time: "12:00:00 PM".into() };
/// let bytes = std::fs::read("tests/samples/simple.SchDoc")?;
/// let design = read_any_at("simple.SchDoc", &bytes, &at)?;
/// let texts = &design.schematic.unwrap().sheets[0].texts;
/// assert!(texts.iter().any(|t| t.text == "1/1/2026"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_any_at(file_name: &str, bytes: &[u8], at: &DocumentTime) -> Result<Design, Error> {
    match FileKind::of(file_name) {
        Some(FileKind::Board) => {
            let params = parameters::Parameters::new(&std::collections::BTreeMap::new(), at);
            let mut design = pcb::read_document(file_name, bytes, &params, None)?;
            design.diagnostics.extend(params.limit());
            Ok(design)
        }
        Some(FileKind::FootprintLibrary) => read_pcblib(file_name, bytes),
        Some(FileKind::Sheet | FileKind::SheetTemplate) => sch::read_document(file_name, bytes, at),
        Some(FileKind::SymbolLibrary) => read_schlib(file_name, bytes),
        Some(FileKind::Project | FileKind::Annotation | FileKind::Harness) | None => {
            Err(Error::Unsupported)
        }
    }
}

/// Errors returned by the readers. Adding to a library has its own, [`library::LibraryError`].
#[derive(Debug)]
pub enum Error {
    /// The file is not an OLE compound document.
    NotCompound(std::io::Error),
    /// A stream the format requires is missing.
    MissingStream(&'static str),
    /// The file type is not supported.
    Unsupported,
    /// A file could not be read.
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCompound(e) => write!(f, "not an Altium compound file: {e}"),
            Self::MissingStream(s) => write!(f, "missing stream {s}"),
            Self::Unsupported => f.write_str("unsupported file type"),
            Self::Io(e) => write!(f, "cannot read file: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotCompound(e) | Self::Io(e) => Some(e),
            Self::MissingStream(_) | Self::Unsupported => None,
        }
    }
}

/// Compiles and runs the examples of the README with the documentation tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
