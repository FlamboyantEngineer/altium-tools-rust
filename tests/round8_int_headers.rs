//! Changing a library whose records hold more than Altium reads of them.

use std::io::{Cursor, Read, Write};

use altium_tools::library::{put_footprint, remove_symbol, update_symbol};
use altium_tools::read_schlib;
use altium_tools::write::{self, LibraryOptions};

fn stream(bytes: &[u8], path: &str) -> Vec<u8> {
    let mut data = Vec::new();
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut stream = cf.open_stream(path).unwrap();
    stream.read_to_end(&mut data).unwrap();
    data
}

/// The library with the first text record of the stream changed by `change`.
fn with_record(bytes: &[u8], path: &str, change: impl Fn(String) -> String) -> Vec<u8> {
    let data = stream(bytes, path);
    let len = u32::from_le_bytes(*data.first_chunk().unwrap()) as usize;
    let text = String::from_utf8(data[4..4 + len].to_vec()).unwrap();
    let text = change(text.trim_end_matches('\0').to_owned());
    let mut new = (text.len() as u32).to_le_bytes().to_vec();
    new.extend(text.as_bytes());
    new.extend(&data[4 + len..]);
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    cf.create_stream(path).unwrap().write_all(&new).unwrap();
    cf.into_inner().into_inner()
}

fn library() -> Vec<u8> {
    let mut symbols = read_schlib("", &std::fs::read("tests/samples/simple.SchLib").unwrap())
        .unwrap()
        .symbols;
    symbols.truncate(2);
    symbols[0].lib_id = "A".into();
    symbols[1].lib_id = "B".into();
    write::schlib(&symbols, &write::SymbolLibraryOptions::default()).bytes
}

/// A record ends at its first NUL. A second list of fonts behind it came into force when the
/// field before it was written again, so that every text got another size.
#[test]
fn what_is_behind_the_end_of_a_record_stays_out_of_force() {
    let fonts = "|FontIdCount=1|Size1=40|FontName1=Arial";
    let stale = |text: String| format!("{text}\0{fonts}{}\0", "|LibReference=Other");
    let bytes = with_record(&library(), "/FileHeader", |text| {
        stale(text.replace("|FontIdCount=", "|FontIdCount=x"))
    });
    let bytes = with_record(&bytes, "/B/Data", |text| {
        let name = "|LibReference=B";
        assert!(text.contains(name), "{text}");
        // The name is the last field, so the rename replaces the one that holds the NUL.
        stale(text.replacen(name, "", 1) + name)
    });
    let before = read_schlib("", &bytes).unwrap().symbols;
    assert_eq!(before[1].lib_id, "B");

    let same = update_symbol(&bytes, "B", &before[1]).unwrap();
    assert_eq!(read_schlib("", &same.bytes).unwrap().symbols, before);

    let mut after = before[1].clone();
    after.lib_id = "C".into();
    let renamed = update_symbol(&bytes, "B", &after).unwrap();
    assert_eq!(
        read_schlib("", &renamed.bytes).unwrap().symbols,
        [before[0].clone(), after]
    );

    let fewer = remove_symbol(&bytes, "B").unwrap();
    assert_eq!(read_schlib("", &fewer).unwrap().symbols, before[..1]);
}

#[test]
fn an_extreme_weight_does_not_overflow() {
    let bytes = with_record(&library(), "/FileHeader", |text| {
        let at = text.find("|Weight=").unwrap();
        let end = at + 1 + text[at + 1..].find('|').unwrap();
        format!("{}|Weight={}{}\0", &text[..at], i64::MIN, &text[end..])
    });
    let fewer = remove_symbol(&bytes, "B").unwrap();
    assert_eq!(read_schlib("", &fewer).unwrap().symbols.len(), 1);
}

#[test]
fn an_extreme_layer_id_does_not_overflow() {
    let good = std::fs::read("tests/samples/Simple.PcbLib").unwrap();
    let mut footprint = altium_tools::read_pcblib("", &good).unwrap().footprints[0].clone();
    footprint.components[0].footprint = "NEW".into();
    let bytes = with_record(&good, "/Library/Data", |text| {
        let id = "|V9_CACHE_LAYER0_LAYERID=";
        assert!(text.contains(id));
        text.replace(id, &format!("|V9_CACHE_LAYER999_LAYERID={}{id}", i64::MIN)) + "\0"
    });
    assert!(put_footprint(Some(&bytes), &footprint, &LibraryOptions::default(), false).is_ok());
}

/// Extreme owners and counts in a sheet whose fields change.
#[cfg(feature = "edit")]
#[test]
fn extreme_owners_and_weights_of_a_sheet_do_not_overflow() {
    use altium_tools::edit::{FieldChange, change_fields};
    let good = std::fs::read("tests/samples/simple.SchDoc").unwrap();
    let bytes = with_record(&good, "/FileHeader", |text| {
        let max = i64::MAX;
        let at = text.find("|Weight=").unwrap();
        let end = text[at + 1..].find('|').map_or(text.len(), |i| at + 1 + i);
        format!("{}|Weight={max}{}\0", &text[..at], &text[end..])
    });
    // One more record, of an owner that cannot be.
    let mut data = stream(&bytes, "/FileHeader");
    let record = format!("|RECORD=41|OwnerIndex={}|Name=X\0", i64::MAX);
    data.extend((record.len() as u32).to_le_bytes());
    data.extend(record.as_bytes());
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut header = cf.create_stream("/FileHeader").unwrap();
    header.write_all(&data).unwrap();
    drop(header);
    let bytes = cf.into_inner().into_inner();
    let change = FieldChange {
        // The unique id of a part.
        part: "QGWUWWUG".into(),
        field: "Brand new".into(),
        text: "x".into(),
        ..FieldChange::default()
    };
    let result = change_fields(&bytes, &[change]).unwrap();
    assert_eq!(result.added, [0], "{:?}", result.conflicts);
}
