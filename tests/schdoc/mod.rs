//! Schematic fixtures with independent owner indices in the two sections.

use std::io::{Cursor, Write};

/// A binary schematic with these `FileHeader` and `Additional` records (after their headers).
pub fn schdoc(main: &[&str], extra: &[&str]) -> Vec<u8> {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (name, rows) in [("FileHeader", main), ("Additional", extra)] {
        let mut stream = file.create_stream(name).unwrap();
        let header = "|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0";
        for record in std::iter::once(header).chain(rows.iter().copied()) {
            stream
                .write_all(&u32::try_from(record.len() + 1).unwrap().to_le_bytes())
                .unwrap();
            stream.write_all(record.as_bytes()).unwrap();
            stream.write_all(&[0]).unwrap();
        }
    }
    file.into_inner().into_inner()
}
