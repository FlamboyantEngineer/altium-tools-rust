//! Inspect or change compound streams independently of the Altium reader.

use std::io::{Cursor, Read as _, Write as _};

/// All streams in file order, with the same path separators on Windows and Unix.
#[allow(dead_code, reason = "some tests inspect only one stream")]
pub fn all(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let entries: Vec<_> = file.walk().filter(cfb::Entry::is_stream).collect();
    entries
        .into_iter()
        .map(|entry| {
            let mut data = Vec::new();
            // Blank AltiumSharp boards use FREESECT for zero-length streams.
            // They have no sector to read, but cfb tries to follow the sentinel.
            if !entry.is_empty() {
                file.open_stream(entry.path())
                    .unwrap()
                    .read_to_end(&mut data)
                    .unwrap();
            }
            let path = entry.path().to_string_lossy().replace('\\', "/");
            (path, data)
        })
        .collect()
}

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
    file.flush().unwrap();
    file.into_inner().into_inner()
}
