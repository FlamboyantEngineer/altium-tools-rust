//! Inspect or change one library stream independently of the Altium reader.

use std::io::{Cursor, Read as _, Write as _};

/// The bytes at a compound file path, without unpacking other streams.
#[track_caller]
pub fn stream(bytes: &[u8], path: &str) -> Vec<u8> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut out = Vec::new();
    file.open_stream(path)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// A copy with one stream added or overwritten.
#[track_caller]
pub fn with_stream(bytes: &[u8], path: &str, data: &[u8]) -> Vec<u8> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    file.create_stream(path).unwrap().write_all(data).unwrap();
    file.into_inner().into_inner()
}
