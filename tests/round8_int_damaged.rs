//! Libraries and boards in a damaged container: no change of any kind writes them again.

#[cfg(feature = "edit")]
mod fixture;

use altium_tools::library::{
    LibraryError, put_footprint, put_symbol, remove_footprint, remove_symbol, update_footprint,
    update_symbol,
};
use altium_tools::write::LibraryOptions;
use altium_tools::{read_pcblib, read_schlib};

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new("tests/samples").join(name)).unwrap()
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn with(bytes: &[u8], at: usize, value: u32) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    out
}

/// Where the entries of the directory are in a file with 512-byte sectors, whose tables are
/// listed in the header.
fn directory(b: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut sector = u32_at(b, 0x30) as usize;
    while sector < 0xFFFF_FFFA {
        let start = (sector + 1) * 512;
        out.extend((start..start + 512).step_by(128));
        let fat = u32_at(b, 0x4C + 4 * (sector / 128)) as usize;
        sector = u32_at(b, (fat + 1) * 512 + 4 * (sector % 128)) as usize;
    }
    out
}

/// The file with one thing wrong in its container, in many ways.
fn damaged(good: &[u8]) -> Vec<(String, Vec<u8>)> {
    assert_eq!(good[0x1E], 9, "512-byte sectors");
    let mut out = Vec::new();
    let all = directory(good);
    let used = |at: &usize| good[at + 66] == 2 && u32_at(good, at + 120) > 0;
    let streams: Vec<usize> = all.iter().copied().filter(used).collect();
    for &at in streams.iter().step_by(streams.len().div_ceil(12)) {
        // The chain starts outside the file; the stream is longer than its chain.
        out.push((format!("start {at}"), with(good, at + 116, 0x00FF_FFF0)));
        let size = u32_at(good, at + 120);
        out.push((format!("size {at}"), with(good, at + 120, size + 0x20_0000)));
        let shared = streams.iter().find(|&&o| {
            let small = |e: usize| u32_at(good, e + 120) < 4096;
            o != at && small(o) == small(at)
        });
        let shared = u32_at(good, *shared.unwrap() + 116);
        out.push((format!("shared {at}"), with(good, at + 116, shared)));
    }
    // A regular chain that comes back to its first sector.
    let large = streams.iter().find(|&&at| u32_at(good, at + 120) >= 4096);
    let start = u32_at(good, large.unwrap() + 116);
    let fat = u32_at(good, 0x4C + 4 * (start as usize / 128)) as usize;
    let link = (fat + 1) * 512 + 4 * (start as usize % 128);
    out.push(("loop".into(), with(good, link, start)));
    // An entry with the name of one beside it.
    let pairs = all.iter().filter(|&&at| matches!(good[at + 66], 1 | 2));
    let mut pairs = pairs.filter_map(|&at| Some((at, *all.get(u32_at(good, at + 72) as usize)?)));
    let (one, other) = pairs.next().unwrap();
    let mut twins = good.to_vec();
    twins.copy_within(one..one + 66, other);
    out.push(("twins".into(), twins));
    // A storage without its entries.
    let storage = *all.iter().find(|&&at| good[at + 66] == 1).unwrap();
    out.push(("lost".into(), with(good, storage + 76, 0x7FFF_FFFF)));
    // The file ends inside a stream.
    let end = (start as usize + 1) * 512 + 100;
    out.push(("cut".into(), good[..end].to_vec()));
    out
}

fn refused<T>(how: &str, what: &str, result: Result<T, LibraryError>) {
    match result {
        // `Missing`: the item itself is what the file lost.
        Err(LibraryError::WrongFile { .. } | LibraryError::Missing(_)) => {}
        Err(e) => panic!("{what}, {how}: {e:?}"),
        Ok(_) => panic!("{what}, {how}: written"),
    }
}

#[test]
fn a_symbol_library_in_a_damaged_container_is_not_changed() {
    let good = sample("simple.SchLib");
    let symbol = read_schlib("", &good).unwrap().symbols[0].clone();
    let mut new = symbol.clone();
    new.lib_id = "NEW".into();
    let name = symbol.lib_id.as_str();
    assert!(put_symbol(Some(&good), &new, false).is_ok());
    assert!(update_symbol(&good, name, &new).is_ok());
    assert!(remove_symbol(&good, name).is_ok());
    for (how, bytes) in damaged(&good) {
        refused(&how, "add", put_symbol(Some(&bytes), &new, false));
        refused(&how, "replace", put_symbol(Some(&bytes), &symbol, true));
        refused(&how, "update", update_symbol(&bytes, name, &new));
        refused(&how, "remove", remove_symbol(&bytes, name));
    }
}

#[test]
fn a_footprint_library_in_a_damaged_container_is_not_changed() {
    let good = sample("Simple.PcbLib");
    let footprint = read_pcblib("", &good).unwrap().footprints[0].clone();
    let mut new = footprint.clone();
    new.components[0].footprint = "NEW".into();
    let name = footprint.components[0].footprint.as_str();
    assert!(put_footprint(Some(&good), &new, &LibraryOptions::default(), false).is_ok());
    assert!(update_footprint(&good, name, &new).is_ok());
    assert!(remove_footprint(&good, name).is_ok());
    for (how, bytes) in damaged(&good) {
        refused(
            &how,
            "add",
            put_footprint(Some(&bytes), &new, &LibraryOptions::default(), false),
        );
        refused(
            &how,
            "replace",
            put_footprint(Some(&bytes), &footprint, &LibraryOptions::default(), true),
        );
        refused(&how, "update", update_footprint(&bytes, name, &new));
        refused(&how, "remove", remove_footprint(&bytes, name));
    }
}

#[cfg(feature = "edit")]
#[test]
fn a_board_in_a_damaged_container_is_not_changed() {
    use altium_tools::edit::{change_board, read_board};
    let good = sample("simple.PcbDoc");
    let snapshot = read_board("a.PcbDoc", &good).unwrap();
    let part = snapshot.board.components[0].clone();
    let change = |bytes: &[u8]| {
        let id = snapshot.ids.components[0].clone().unwrap();
        let mut position = part.position;
        position.x += 2_540_000;
        let change = ecad_edit::Change::MoveComponent {
            id,
            position,
            rotation: part.rotation,
        };
        change_board("a.PcbDoc", bytes, &[change])
    };
    assert!(change(&good).is_ok(), "{:?}", change(&good).err());
    for (how, bytes) in damaged(&good) {
        assert!(change(&bytes).is_err(), "{how}");
    }
}

/// AT-ED-1.3, AT-ED-5.2: the file stays as it is, without a backup or a staging folder beside it.
#[cfg(feature = "edit")]
#[test]
fn a_damaged_board_file_is_left_alone() {
    use altium_tools::edit::BoardFile;
    use ecad_edit::Target as _;
    let good = sample("simple.PcbDoc");
    let folder = fixture::Fixture::new();
    let path = folder.join("board.PcbDoc");
    let mut file = BoardFile::new(&path);
    let mut read = 0;
    for (how, bytes) in damaged(&good) {
        std::fs::write(&path, &bytes).unwrap();
        // Damage that hides no copper is only found when the file is written.
        let Ok(start) = file.read() else { continue };
        let Some(id) = start.ids.components.iter().flatten().next().cloned() else {
            continue;
        };
        read += 1;
        let at = start
            .ids
            .components
            .iter()
            .position(|i| i.as_ref() == Some(&id));
        let part = &start.board.components[at.unwrap()];
        let mut position = part.position;
        position.x += 2_540_000;
        let change = ecad_edit::Change::MoveComponent {
            id,
            position,
            rotation: part.rotation,
        };
        let error = file.apply("", &start, &[change]).err();
        assert!(
            matches!(error, Some(ecad_edit::ApplyError::Failed(_))),
            "{how}: {error:?}"
        );
        assert!(std::fs::read(&path).unwrap() == bytes, "{how}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "{how}");
    }
    assert!(read > 0, "no damage got as far as the change");
}
