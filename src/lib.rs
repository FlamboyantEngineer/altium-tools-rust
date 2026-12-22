//! Readers for Altium Designer files into the generic [`ecad_model`] design model, and writers
//! for libraries.
//!
//! | File | Read with | Result in [`Design`] | Written with |
//! | --- | --- | --- | --- |
//! | `.PcbDoc` board | [`read_pcbdoc`] | `board` | changed in place with the feature `edit` |
//! | `.PcbLib` footprints | [`read_pcblib`] | `footprints`, one board each | [`write::pcblib`], [`write::add_footprint`] |
//! | `.SchDoc`, `.SchDot` sheet | [`read_schdoc`] | `schematic` with one sheet | fields of parts changed in place with the feature `edit` |
//! | `.SchLib` symbols | [`read_schlib`] | `symbols` | [`write::schlib`], [`write::add_symbol`] |
//! | `.PrjPcb` project | [`read_project`], [`read_project_with`] | `schematic`, `board`, `variants` | |
//!
//! [`read_any`] chooses the reader of a single file by its extension. A project is more than its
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
//! Readers fail only when a file cannot be opened at all ([`Error`]). Everything else that cannot
//! be read is skipped and listed in [`Design::diagnostics`]. The `specs` folder of the repository
//! lists what is read and written, the defaults, the limits and the diagnostic codes.
//!
//! The default feature `clock` reads the local date and time for the documents that print them
//! ([`DocumentTime::now`]). Without it, the readers that take no [`DocumentTime`] leave those
//! fields as written, such as `=CurrentDate`.
//!
//! Licensed under MIT or Apache-2.0, at your option.

#![forbid(unsafe_code)]

mod binary;
mod compound;
mod compound_writer;
#[cfg(feature = "edit")]
pub mod edit;
mod parameters;
pub mod pcb;
pub mod project;
mod props;
pub mod sch;
pub mod write;

pub use pcb::{read_pcbdoc, read_pcblib};
pub use project::{parse_prjpcb, read_project, read_project_with, read_project_with_time};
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
/// # Panics
///
/// With the feature `clock` in a browser, as [`DocumentTime::now`]; [`read_any_at`] does not.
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
    read_any_at(file_name, bytes, &DocumentTime::now())
}

/// Local time displayed by document and print fields. A caller can supply
/// fixed values for reproducible exports, or use the default local clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentTime {
    /// Display text for `CurrentDate` and `.Print_Date`.
    pub date: String,
    /// Display text for `CurrentTime` and `.Print_Time`.
    pub time: String,
}

impl DocumentTime {
    /// Snapshot the local clock once for all documents in a project, as `12/31/2026` and
    /// `1:05:09 PM`.
    ///
    /// # Panics
    ///
    /// On `wasm32-unknown-unknown` unless the application enables the `js` feature of `jiff`.
    #[cfg(feature = "clock")]
    pub fn now() -> Self {
        let now = jiff::ZonedDateTime::now();
        let hour = now.hour();
        Self {
            date: format!("{}/{}/{}", now.month(), now.day(), now.year()),
            time: format!(
                "{}:{:02}:{:02} {}",
                (hour + 11) % 12 + 1,
                now.minute(),
                now.second(),
                if hour < 12 { "AM" } else { "PM" }
            ),
        }
    }

    /// Stands in for the clock: a field without a value stays as the document has it.
    #[cfg(not(feature = "clock"))]
    pub(crate) fn now() -> Self {
        Self {
            date: String::new(),
            time: String::new(),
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
    let design = read_by_extension(file_name, bytes, at)?;
    Ok(with_damage(design, bytes))
}

/// Adds what [`compound::Compound::damage`] tells about the container of `bytes`, unless the
/// reader of `design` has.
pub(crate) fn with_damage(mut design: Design, bytes: &[u8]) -> Design {
    if !design
        .diagnostics
        .iter()
        .any(|d| d.code == compound::DAMAGED)
        && let Ok(cf) = compound::Compound::open(bytes)
    {
        design.diagnostics.extend(cf.damage());
    }
    design
}

fn read_by_extension(file_name: &str, bytes: &[u8], at: &DocumentTime) -> Result<Design, Error> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".pcbdoc") {
        let params = parameters::Parameters::new(&std::collections::BTreeMap::new(), at);
        let mut design = pcb::read_document(file_name, bytes, &params, None)?;
        design.diagnostics.extend(params.limit());
        Ok(design)
    } else if lower.ends_with(".pcblib") {
        read_pcblib(file_name, bytes)
    } else if lower.ends_with(".schdoc") || lower.ends_with(".schdot") {
        sch::read_document(file_name, bytes, at)
    } else if lower.ends_with(".schlib") {
        read_schlib(file_name, bytes)
    } else {
        Err(Error::Unsupported)
    }
}

/// Errors returned by the readers. Adding to a library has its own, [`write::UpdateError`].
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
