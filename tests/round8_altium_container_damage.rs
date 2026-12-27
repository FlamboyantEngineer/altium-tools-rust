//! Damaged containers: what is lost is named, and is never written again as good data.

use std::io::{Cursor, Read, Write};
use std::path::Path;

use altium_tools::library::{LibraryError, put_symbol};
use altium_tools::read_any;
use ecad_model::Design;

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(Path::new("tests/samples").join(name)).unwrap()
}

/// The start of the only stream `Data` with `size` bytes, and the file offset of its link in the
/// mini FAT.
fn first_mini_link(b: &[u8], size: u32) -> (u32, usize) {
    let entry = (512..b.len())
        .step_by(128)
        .find(|&e| b[e + 66] == 2 && b[e..e + 4] == *b"D\0a\0" && u32_at(b, e + 120) == size)
        .unwrap();
    let start = u32_at(b, entry + 116);
    let mut sector = u32_at(b, 0x3C) as usize;
    for _ in 0..start / 128 {
        let fat = u32_at(b, 0x4C + 4 * (sector / 128)) as usize;
        sector = u32_at(b, (fat + 1) * 512 + 4 * (sector % 128)) as usize;
    }
    (start, (sector + 1) * 512 + 4 * (start as usize % 128))
}

fn damage(design: &Design) -> Vec<&str> {
    design
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.container.damaged-stream")
        .map(|d| d.message.as_str())
        .collect()
}

#[test]
fn a_board_without_its_nets_says_so() {
    let good = sample("simple.PcbDoc");
    let whole = read_any("a.PcbDoc", &good).unwrap();
    assert_eq!(whole.board.as_ref().unwrap().nets.len(), 4);
    assert!(damage(&whole).is_empty(), "{:?}", whole.diagnostics);
    // The list of nets.
    let (start, at) = first_mini_link(&good, 1874);
    for link in [0x00FF_FFF0, start, 0xFFFF_FFFE, 0xFFFF_FFFF] {
        let mut bytes = good.clone();
        bytes[at..at + 4].copy_from_slice(&link.to_le_bytes());
        let design = read_any("a.PcbDoc", &bytes).unwrap();
        let found = damage(&design);
        assert_eq!(found.len(), 1, "{link:x}: {:?}", design.diagnostics);
        assert!(found[0].contains("Nets6/Data"), "{found:?}");
        // In a project too, once.
        let design = altium_tools::read_project_with(
            "p.PrjPcb",
            b"[Document1]\nDocumentPath=a.PcbDoc\n",
            |_| Ok(bytes.clone()),
        );
        assert_eq!(damage(&design).len(), 1, "{:?}", design.diagnostics);
    }
}

#[test]
fn a_damaged_library_is_reported_and_not_added_to() {
    let good = sample("simple.SchLib");
    let whole = read_any("a.SchLib", &good).unwrap();
    let mut symbol = whole.symbols[0].clone();
    symbol.lib_id = "NEW".into();
    assert!(put_symbol(Some(&good), &symbol, false).is_ok());
    let (start, at) = first_mini_link(&good, 1096);
    for link in [0xFFFF_FFFE, start] {
        let mut bytes = good.clone();
        bytes[at..at + 4].copy_from_slice(&link.to_le_bytes());
        let design = read_any("a.SchLib", &bytes).unwrap();
        assert_eq!(design.symbols.len(), whole.symbols.len() - 1);
        assert_eq!(damage(&design).len(), 1, "{:?}", design.diagnostics);
        let result = put_symbol(Some(&bytes), &symbol, false).map(|w| w.bytes.len());
        assert!(
            matches!(result, Err(LibraryError::WrongFile { .. })),
            "{result:?}"
        );
    }
}

/// `count` storages that `name` names; only the first has a footprint.
fn library(count: usize, name: impl Fn(usize) -> String) -> Vec<u8> {
    let mut src = cfb::CompoundFile::open(Cursor::new(sample("Simple.PcbLib"))).unwrap();
    let mut out = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for i in 0..count {
        out.create_storage(format!("/S{i:05}")).unwrap();
    }
    out.create_storage("/Library").unwrap();
    for (from, to) in [
        ("/Library/Data", "/Library/Data"),
        ("/CAPC1608X09L/Data", "/S00000/Data"),
    ] {
        let mut data = Vec::new();
        src.open_stream(from)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        out.create_stream(to).unwrap().write_all(&data).unwrap();
    }
    let mut b = out.into_inner().into_inner();
    for at in (512..b.len() - 127).step_by(128) {
        let units: Vec<u16> = (0..6)
            .map(|k| u16::from_le_bytes([b[at + 2 * k], b[at + 2 * k + 1]]))
            .collect();
        let old = String::from_utf16_lossy(&units);
        let Some(index) = old.strip_prefix('S').and_then(|n| n.parse().ok()) else {
            continue;
        };
        if b[at + 66] != 1 {
            continue;
        }
        let new: Vec<u16> = name(index).encode_utf16().collect();
        for k in 0..32 {
            let unit = new.get(k).copied().unwrap_or(0).to_le_bytes();
            b[at + 2 * k..at + 2 * k + 2].copy_from_slice(&unit);
        }
        b[at + 64] = (2 * new.len() + 2) as u8;
    }
    b
}

#[test]
fn storages_of_one_name_are_read_once() {
    let distinct = read_any("x.PcbLib", &library(3, |i| format!("S{i:05}"))).unwrap();
    assert_eq!(distinct.footprints.len(), 1);
    assert!(damage(&distinct).is_empty(), "{:?}", distinct.diagnostics);
    let slashes = ["S", "S/", "/S", "S//"];
    for bytes in [
        library(2000, |_| "SAME".into()),
        library(4, |i| slashes[i].into()),
    ] {
        let design = read_any("x.PcbLib", &bytes).unwrap();
        assert!(design.footprints.len() <= 1, "{}", design.footprints.len());
        assert_eq!(damage(&design).len(), 1, "{:?}", design.diagnostics);
        assert!(damage(&design)[0].len() < 1000);
    }
}
