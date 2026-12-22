//! Files of another kind than their name says, and damage through each reader.

use std::io::{Cursor, Write};

use altium_tools::{Error, read_any, read_pcbdoc, read_pcblib, read_schdoc, read_schlib};

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/samples/{name}")).unwrap()
}

#[test]
fn a_file_of_another_kind_is_refused() {
    let other = {
        let mut c = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        let mut stream = c.create_stream("/WordDocument").unwrap();
        stream.write_all(b"hello").unwrap();
        drop(stream);
        c.into_inner().into_inner()
    };
    let files = [
        ("PcbDoc", sample("simple.PcbDoc")),
        ("PcbLib", sample("Simple.PcbLib")),
        ("SchDoc", sample("simple.SchDoc")),
        ("SchLib", sample("simple.SchLib")),
        ("", other),
    ];
    for (kind, bytes) in &files {
        for name in ["PcbDoc", "PcbLib", "SchDoc", "SchLib"] {
            let result = read_any(&format!("x.{name}"), bytes);
            if name == *kind {
                let design = result.unwrap();
                assert!(
                    !design
                        .diagnostics
                        .iter()
                        .any(|d| d.code.contains("damaged")),
                    "{:?}",
                    design.diagnostics
                );
            } else {
                assert!(
                    matches!(result, Err(Error::MissingStream(_) | Error::Unsupported)),
                    "{kind} as {name}"
                );
            }
        }
    }
}

/// Every reader tells about damage, also when it is called by itself, and once.
#[test]
fn each_reader_reports_damage() {
    type Read = fn(&str, &[u8]) -> Result<ecad_model::Design, Error>;
    for (file, read) in [
        ("simple.PcbDoc", read_pcbdoc as Read),
        ("Simple.PcbLib", read_pcblib),
        ("simple.SchDoc", read_schdoc),
        ("simple.SchLib", read_schlib),
    ] {
        // The same file with one more stream, which has no first sector.
        let mut c = cfb::CompoundFile::open(Cursor::new(sample(file))).unwrap();
        let mut stream = c.create_stream("/Zz").unwrap();
        stream.write_all(&[1; 700]).unwrap();
        drop(stream);
        let mut bytes = c.into_inner().into_inner();
        let at = (512..bytes.len())
            .step_by(128)
            .find(|&at| bytes[at..at + 6] == *b"Z\0z\0\0\0" && bytes[at + 66] == 2)
            .unwrap();
        bytes[at + 116..at + 120].copy_from_slice(&0x00FF_FFF0u32.to_le_bytes());
        for design in [read(file, &bytes), read_any(file, &bytes)] {
            let design = design.unwrap();
            let found: Vec<_> = design
                .diagnostics
                .iter()
                .filter(|d| d.code == "altium.container.damaged-stream")
                .collect();
            assert_eq!(found.len(), 1, "{file}: {:?}", design.diagnostics);
            assert!(found[0].message.ends_with(": Zz"), "{found:?}");
        }
    }
}
