//! Readers for Altium Designer files (`PcbDoc`, `PcbLib`) into the generic
//! [`ecad_model`] design model.
//!
//! This is a clean-room implementation written from format observations and
//! permissively licensed references. It is dual-licensed MIT OR Apache-2.0.

#![forbid(unsafe_code)]

pub mod binary;
pub mod pcb;
pub mod props;
pub mod sch;

pub use pcb::{read_pcbdoc, read_pcblib};
pub use sch::{read_schdoc, read_schlib};

use std::fmt;

use ecad_model::Design;

/// Reads any supported Altium file, choosing the reader by file extension.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] for unknown extensions, or the reader's error.
pub fn read_any(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".pcbdoc") {
        read_pcbdoc(file_name, bytes)
    } else if lower.ends_with(".pcblib") {
        read_pcblib(file_name, bytes)
    } else if lower.ends_with(".schdoc") {
        read_schdoc(file_name, bytes)
    } else if lower.ends_with(".schlib") {
        read_schlib(file_name, bytes)
    } else {
        Err(Error::Unsupported)
    }
}

/// Errors returned by the readers.
#[derive(Debug)]
pub enum Error {
    /// The file is not an OLE compound document.
    NotCompound(std::io::Error),
    /// A stream the format requires is missing.
    MissingStream(&'static str),
    /// The file type is not supported.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCompound(e) => write!(f, "not an Altium compound file: {e}"),
            Self::MissingStream(s) => write!(f, "missing stream {s}"),
            Self::Unsupported => f.write_str("unsupported file type"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotCompound(e) => Some(e),
            Self::MissingStream(_) | Self::Unsupported => None,
        }
    }
}
