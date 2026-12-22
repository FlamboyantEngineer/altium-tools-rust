//! Readers for Altium Designer files into the generic [`ecad_model`] design model, and writers
//! for libraries.
//!
//! - Reads boards (`PcbDoc`), footprint libraries (`PcbLib`), schematic sheets (`SchDoc`),
//!   symbol libraries (`SchLib`) and projects (`PrjPcb`): [`read_any`], [`read_project`].
//! - Writes `PcbLib` and `SchLib` libraries and adds items to existing ones: [`mod@write`].
//!
//! The default feature `clock` reads the local date and time for the documents that print them
//! ([`DocumentTime::now`]). Without it, the readers that take no [`DocumentTime`] leave those
//! fields as written, such as `=CurrentDate`.
//!
//! This is a clean-room implementation written from format observations and
//! permissively licensed references. It is dual-licensed MIT OR Apache-2.0.

#![forbid(unsafe_code)]

mod binary;
mod compound;
mod compound_writer;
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
/// Returns [`Error::Unsupported`] for unknown extensions, or the reader's error.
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
    /// Snapshot the local clock once for all documents in a project.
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
pub fn read_any_at(file_name: &str, bytes: &[u8], at: &DocumentTime) -> Result<Design, Error> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".pcbdoc") {
        pcb::read_document(
            file_name,
            bytes,
            &parameters::Parameters::new(&std::collections::BTreeMap::new(), at),
            None,
        )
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
