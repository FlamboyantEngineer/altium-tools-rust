//! What must survive when libraries are written and changed: names, other items' bytes and
//! damaged input. The container is checked with `cfb`, a reader this crate does not share code
//! with.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _, Write as _};
use std::time::Instant;

use altium_tools::library::{
    LibraryError, put_footprint, put_symbol, remove_footprint, update_footprint,
};
use altium_tools::pcb::read_pcblib;
use altium_tools::sch::read_schlib;
use altium_tools::write::{LibraryOptions, SymbolLibraryOptions, Written, pcblib, schlib};
use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, BoardText, Component, Drill, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad,
    PadKind, TextRole,
};
use ecad_model::geometry::{
    Contour, Fill, HAlign, Point, Polygon, Shape, Size, Stroke, Text, TextStyle, VAlign,
};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{Field, FieldRole, Pin, SchGraphic, SchSymbol};

const MM: i64 = 1_000_000;

fn sample(path: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/samples/{path}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn symbol(name: &str) -> SchSymbol {
    SchSymbol {
        designator: "U".into(),
        lib_id: name.into(),
        unit: 1,
        unit_count: 1,
        pins: vec![Pin {
            number: "1".into(),
            length: 2_540_000,
            ..Pin::default()
        }],
        ..SchSymbol::default()
    }
}

fn footprint(name: &str) -> Board {
    let mut b = Board::default();
    b.components.push(Component {
        footprint: name.into(),
        ..Component::default()
    });
    b.pads.push(Pad {
        component: Some(0),
        number: "1".into(),
        size: Size::new(MM, MM),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        ..Pad::default()
    });
    b
}

fn symbols(names: &[&str]) -> Written {
    let symbols: Vec<_> = names.iter().map(|n| symbol(n)).collect();
    schlib(&symbols, &SymbolLibraryOptions::default())
}

fn footprints(names: &[&str]) -> Written {
    let boards: Vec<_> = names.iter().map(|n| footprint(n)).collect();
    pcblib(&boards, &LibraryOptions::default())
}

/// Names of the symbols in a library, sorted.
fn symbol_names(bytes: &[u8]) -> Vec<String> {
    let read = read_schlib("t.SchLib", bytes).unwrap();
    let mut names: Vec<_> = read.symbols.into_iter().map(|s| s.lib_id).collect();
    names.sort();
    names
}

/// Names of the footprints in a library, sorted.
fn footprint_names(bytes: &[u8]) -> Vec<String> {
    let read = read_pcblib("t.PcbLib", bytes).unwrap();
    let mut names: Vec<_> = read
        .footprints
        .iter()
        .map(|b| b.components[0].footprint.clone())
        .collect();
    names.sort();
    names
}

/// Every stream by path, and the class id of every storage.
type Contents = (BTreeMap<String, Vec<u8>>, BTreeMap<String, String>);

/// The contents of a file this crate wrote, which must follow the format to the letter.
fn contents(bytes: &[u8]) -> Contents {
    read_contents(cfb::CompoundFile::open_strict(Cursor::new(bytes)).unwrap())
}

/// The contents of a file Altium saved, which `cfb` does not call strictly valid.
fn saved_contents(bytes: &[u8]) -> Contents {
    read_contents(cfb::CompoundFile::open(Cursor::new(bytes)).unwrap())
}

fn read_contents(mut cf: cfb::CompoundFile<Cursor<&[u8]>>) -> Contents {
    let entries: Vec<_> = cf.walk().collect();
    let (mut streams, mut classes) = Contents::default();
    for e in entries {
        let path = e.path().to_str().unwrap().replace('\\', "/");
        if e.is_stream() {
            let mut data = Vec::new();
            let mut stream = cf.open_stream(e.path()).unwrap();
            stream.read_to_end(&mut data).unwrap();
            streams.insert(path, data);
        } else {
            classes.insert(path, e.clsid().to_string());
        }
    }
    (streams, classes)
}

/// `bytes` with the stream at `path` replaced.
fn with_stream(bytes: &[u8], path: &str, data: &[u8]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    cf.create_stream(path).unwrap().write_all(data).unwrap();
    cf.into_inner().into_inner()
}

fn block(data: &[u8]) -> Vec<u8> {
    [&(data.len() as u32).to_le_bytes()[..], data].concat()
}

/// Asserts that the streams of `old` are in `new` byte for byte, except at `changed`.
fn assert_kept(old: &Contents, new: &Contents, changed: &[&str]) {
    for (path, data) in &old.0 {
        let now = new.0.get(path);
        assert!(now.is_some(), "{path} is gone");
        let kept = now == Some(data);
        assert_eq!(kept, !changed.contains(&path.as_str()), "{path}");
    }
    for (path, class) in &old.1 {
        assert_eq!(new.1.get(path), Some(class), "class id of {path}");
    }
}

#[test]
fn names_that_differ_in_non_ascii_case_do_not_overwrite_each_other() {
    let names = ["RÉS", "rés"];
    assert_eq!(symbol_names(&symbols(&names).bytes), names);
    assert_eq!(footprint_names(&footprints(&names).bytes), names);

    let library = symbols(&["RÉS", "OTHER"]).bytes;
    assert_eq!(
        put_symbol(Some(&library), &symbol("rés"), false).unwrap_err(),
        LibraryError::Exists("rés".into())
    );
    let replaced = put_symbol(Some(&library), &symbol("rés"), true).unwrap();
    assert_eq!(symbol_names(&replaced.bytes), ["OTHER", "rés"]);
    let library = footprints(&["RÉS", "OTHER"]).bytes;
    assert_eq!(
        put_footprint(
            Some(&library),
            &footprint("rés"),
            &LibraryOptions::default(),
            false
        )
        .unwrap_err(),
        LibraryError::Exists("rés".into())
    );
}

#[test]
fn items_named_like_the_formats_own_entries_survive() {
    let reserved = ["Library", "FileHeader", "SectionKeys", "FileVersionInfo"];
    for name in reserved {
        let names = footprint_names(&footprints(&[name, "Z"]).bytes);
        assert_eq!(names, [name, "Z"]);
        let old = sample("Simple.PcbLib");
        let added = put_footprint(
            Some(&old),
            &footprint(name),
            &LibraryOptions::default(),
            false,
        )
        .unwrap();
        let names = footprint_names(&added.bytes);
        assert_eq!(names.len(), footprint_names(&old).len() + 1, "{name}");
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        let (streams, _) = contents(&added.bytes);
        assert!(streams.contains_key(&format!("/{name}~1/Data")), "{name}");
        assert_eq!(
            put_footprint(
                Some(&added.bytes),
                &footprint(name),
                &LibraryOptions::default(),
                false
            )
            .unwrap_err(),
            LibraryError::Exists(name.into())
        );
        put_footprint(
            Some(&added.bytes),
            &footprint(name),
            &LibraryOptions::default(),
            true,
        )
        .unwrap();
    }
    for name in ["FileHeader", "Storage", "SectionKeys", ""] {
        let shown = if name.is_empty() { "Unnamed" } else { name };
        let names = symbol_names(&symbols(&[name, "Z"]).bytes);
        assert_eq!(names, [shown, "Z"]);
        let old = sample("simple.SchLib");
        let added = put_symbol(Some(&old), &symbol(name), false).unwrap();
        let names = symbol_names(&added.bytes);
        assert_eq!(names.len(), symbol_names(&old).len() + 1, "{name}");
        assert!(names.iter().any(|n| n == shown), "{name}: {names:?}");
    }
}

#[test]
fn storage_names_count_utf_16_units() {
    // 20 characters, 40 code units: the storage name and its section key are cut alike.
    let name = "\u{1D11E}".repeat(20);
    let library = symbols(&[&name, &format!("{name}2")]).bytes;
    assert_eq!(symbol_names(&library), [name.clone(), format!("{name}2")]);
    let (streams, _) = contents(&library);
    let storage = "\u{1D11E}".repeat(15);
    assert!(streams.contains_key(&format!("/{storage}/Data")));
    let keys = String::from_utf8_lossy(&streams["/SectionKeys"]).into_owned();
    assert!(
        keys.contains(&format!("%UTF8%SectionKey0={storage}|")),
        "{keys}"
    );
}

#[test]
fn footprint_names_outside_ascii_are_kept() {
    let written = footprints(&["RÉS_0603 ±5°"]);
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    assert_eq!(footprint_names(&written.bytes), ["RÉS_0603 ±5°"]);
    let (streams, _) = contents(&written.bytes);
    let listed = b"R\xC9S_0603 \xB15\xB0";
    assert!(streams["/Library/Data"].ends_with(listed));

    // Not in Windows-1252: listed under a plain name, and still different footprints.
    let mut library = written.bytes;
    for name in ["Ωx", "µx", "Яx", "電阻"] {
        let added = put_footprint(
            Some(&library),
            &footprint(name),
            &LibraryOptions::default(),
            false,
        )
        .unwrap();
        let codes: Vec<_> = added.diagnostics.iter().map(|d| d.code.as_str()).collect();
        let want: &[&str] = if name == "µx" {
            &[]
        } else {
            &["altium.lib.name-changed"]
        };
        assert_eq!(codes, want, "{name}: {:?}", added.diagnostics);
        library = added.bytes;
    }
    let all = ["RÉS_0603 ±5°", "µx", "Ωx", "Яx", "電阻"];
    assert_eq!(footprint_names(&library), all);
    let (streams, _) = contents(&library);
    let list = &streams["/Library/Data"];
    assert!(
        list.ends_with(b"\x03\0\0\0\x02_x\x03\0\0\0\x02\xB5x\x05\0\0\0\x04_x~1\x03\0\0\0\x02__"),
        "{:?}",
        &list[list.len() - 40..]
    );
    assert_eq!(
        put_footprint(
            Some(&library),
            &footprint("ωX"),
            &LibraryOptions::default(),
            false
        )
        .unwrap_err(),
        LibraryError::Exists("ωX".into())
    );
    let replaced = put_footprint(
        Some(&library),
        &footprint("Ωx"),
        &LibraryOptions::default(),
        true,
    )
    .unwrap();
    assert_eq!(footprint_names(&replaced.bytes), all);
    let (replaced, _) = contents(&replaced.bytes);
    assert_eq!(&replaced["/Library/Data"], list);
    // A replacement with other capitals has its own spelling; the lists keep the old one.
    let replaced = put_footprint(
        Some(&library),
        &footprint("ΩX"),
        &LibraryOptions::default(),
        true,
    )
    .unwrap();
    assert_eq!(footprint_names(&replaced.bytes)[1..3], ["µx", "ΩX"]);
}

#[test]
fn distinct_unicode_names_that_encode_identically_keep_separate_list_entries() {
    let greek = "\u{3bc}F";
    let micro = "\u{b5}F";
    for [first, second] in [[greek, micro], [micro, greek]] {
        let original = footprints(&[first, second]).bytes;
        let list = &contents(&original).0["/Library/Data"];
        assert!(list.ends_with(b"\x03\0\0\0\x02\xB5F\x05\0\0\0\x04\xB5F~1"));
        assert_eq!(footprint_names(&original), [micro, greek]);

        let mut part = altium_tools::library::read_footprint(&original, second)
            .unwrap()
            .item;
        part.components[0].height = Some(2_540_000);
        let edited = update_footprint(&original, second, &part).unwrap();
        let left = remove_footprint(&edited.bytes, first).unwrap();
        assert_eq!(footprint_names(&left), [second]);
        let toc = &contents(&left).0["/Library/ComponentParamsTOC/Data"];
        assert!(toc[4..].starts_with(b"Name=\xB5F~1|Pad Count=1|Height=100|"));
    }
}

#[test]
fn a_symbol_and_its_footprint_agree_on_a_name() {
    let mut s = symbol("R");
    s.footprint = Some("Lib:RÉS_0603".into());
    let library = schlib(&[s], &SymbolLibraryOptions::default());
    let read = read_schlib("t.SchLib", &library.bytes).unwrap();
    let names = footprint_names(&footprints(&["RÉS_0603"]).bytes);
    assert_eq!(read.symbols[0].footprint.as_ref(), Some(&names[0]));
}

#[test]
fn adding_leaves_other_section_keys_as_they_are() {
    // Bytes this crate would not write itself: an undefined Windows-1252 code.
    let pair = [
        block(b"\x11R\xE9sistance/\x81xial"),
        block(b"\x11R\xE9sistance_\x81xial"),
    ]
    .concat();
    let keys = [&1u32.to_le_bytes()[..], &pair].concat();
    let library = with_stream(&footprints(&["A"]).bytes, "/SectionKeys", &keys);
    let added = put_footprint(
        Some(&library),
        &footprint("Another/part"),
        &LibraryOptions::default(),
        false,
    )
    .unwrap();
    let (streams, _) = contents(&added.bytes);
    let new = [block(b"\x0CAnother/part"), block(b"\x0CAnother_part")].concat();
    let want = [&2u32.to_le_bytes()[..], &pair, &new].concat();
    assert_eq!(streams["/SectionKeys"], want);
}

#[test]
fn section_keys_recover_a_missing_pattern_and_keep_legacy_names_on_edit() {
    let base = footprints(&["A/B", "Y/Z"]).bytes;
    let nameless = with_stream(&base, "/A_B/Parameters", &block(b"|HEIGHT=0mil\0"));
    let wide = block(b"|PATTERN=Y/Z|UNICODE__PATTERN=937,47,90\0");
    let nameless = with_stream(&nameless, "/Y_Z/Parameters", &wide);
    let second = [block(b"Y/Z\0"), block(b"\x03Y_Z")].concat();
    for display in [b"A/B\0", b"\x03A/B"] {
        let first = [block(display), block(b"\x03a_b")].concat();
        let keys = [&2u32.to_le_bytes()[..], &first, &second].concat();
        let library = with_stream(&nameless, "/SectionKeys", &keys);
        let want = ["A/B", "\u{3a9}/Z"];
        assert_eq!(footprint_names(&library), want);
        let part = altium_tools::library::read_footprint(&library, "A/B")
            .unwrap()
            .item;
        let kept = update_footprint(&library, "A/B", &part).unwrap();
        assert_eq!(footprint_names(&kept.bytes), want);
        let removed = remove_footprint(&library, "A/B").unwrap();
        let remaining = [&1u32.to_le_bytes()[..], &second].concat();
        assert_eq!(contents(&removed).0["/SectionKeys"], remaining);
        assert_eq!(footprint_names(&removed), &want[1..]);
    }
}

#[test]
fn a_cut_section_index_does_not_rename_a_footprint_or_lose_unread_pairs() {
    let base = footprints(&["A"]).bytes;
    let nameless = with_stream(&base, "/A/Parameters", &block(b"|HEIGHT=0mil\0"));
    let keys = [
        &u32::MAX.to_le_bytes()[..],
        &block(b"X/Y\0"),
        &[3, 0, 0, 0, 1, b'A'],
    ]
    .concat();
    let library = with_stream(&nameless, "/SectionKeys", &keys);
    assert_eq!(footprint_names(&library), ["A"]);
    let removed = remove_footprint(&library, "A");
    assert!(matches!(removed, Err(LibraryError::WrongFile { .. })));
}

#[test]
fn removing_the_last_pads_updates_counts_and_ids_even_when_no_pad_moves() {
    let library = sample("Simple.PcbLib");
    let data = "/Four pads/UniqueIDPrimitiveInformation/Data";
    let header = "/Four pads/UniqueIDPrimitiveInformation/Header";
    let original = &saved_contents(&library).0[data];
    for keep in [3u32, 0] {
        let mut part = altium_tools::library::read_footprint(&library, "Four pads")
            .unwrap()
            .item;
        part.pads.truncate(keep as usize);
        let updated = update_footprint(&library, "Four pads", &part).unwrap();
        let streams = contents(&updated.bytes).0;
        assert_eq!(streams["/Four pads/Header"], keep.to_le_bytes());
        assert_eq!(streams[header], keep.to_le_bytes());
        // The four original records are the same length and already in pad order.
        let end = original.len() / 4 * keep as usize;
        assert_eq!(streams[data], original[..end]);
    }
}

#[test]
fn a_partial_or_stale_identity_list_is_not_written_back() {
    let base = sample("Simple.PcbLib");
    let name = "Four pads";
    let mut part = altium_tools::library::read_footprint(&base, name)
        .unwrap()
        .item;
    part.pads.pop();
    let path = "/Four pads/UniqueIDPrimitiveInformation/Data";
    let rows = &saved_contents(&base).0[path];
    for data in [&rows[..rows.len() - 1], &rows[..rows.len() / 4 * 3]] {
        let broken = with_stream(&base, path, data);
        assert!(matches!(
            update_footprint(&broken, name, &part),
            Err(LibraryError::Unsupported(_))
        ));
    }
}

#[test]
fn footprint_metadata_edits_keep_records_after_the_parameters() {
    let path = "/A/Parameters";
    let base = footprints(&["A"]).bytes;
    let mut params = contents(&base).0[path].clone();
    let tail = block(b"|FUTURE=preserved\0");
    params.extend_from_slice(&tail);
    let library = with_stream(&base, path, &params);
    let mut part = altium_tools::library::read_footprint(&library, "A")
        .unwrap()
        .item;
    part.components[0].height = Some(MM);
    let updated = update_footprint(&library, "A", &part).unwrap();
    let written = &contents(&updated.bytes).0[path];
    assert_ne!(written, &params);
    assert!(written.ends_with(&tail));
}

#[test]
fn the_table_of_contents_counts_only_pad_records_written() {
    let mut board = footprint("A");
    let mut inner = board.pads[0].clone();
    // Altium has 30 middle layers.
    inner.copper = Some(LayerSpan {
        from: Layer::Copper(31),
        to: Layer::Copper(31),
    });
    board.pads.push(inner);
    let written = pcblib(&[board], &LibraryOptions::default());
    let read = read_pcblib("", &written.bytes).unwrap();
    assert_eq!(read.footprints[0].pads.len(), 1);
    let toc = &contents(&written.bytes).0["/Library/ComponentParamsTOC/Data"];
    assert!(toc[4..].starts_with(b"Name=A|Pad Count=1|"));
}

#[test]
fn reusing_a_footprint_name_changes_only_the_new_model_id_fields() {
    let model = |name: String, bytes: &[u8]| Model3d {
        source: ModelSource::Embedded {
            name,
            data: bytes.to_vec().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    };
    let mut first = footprint("A");
    let old_model = model("old.step".into(), b"ISO-10303-21; first");
    first.components[0].models.push(old_model.clone());
    let original = pcblib(&[first], &LibraryOptions::default()).bytes;
    let table = &contents(&original).0["/Library/Models/Data"];
    let row = std::str::from_utf8(&table[4..]).unwrap();
    let id = row.split_once("|ID=").unwrap().1.split('|').next().unwrap();

    // A rename keeps the original model and its ID. Adding another A will
    // generate this same ID for its first model, which needs a separate payload.
    let mut renamed = altium_tools::library::read_footprint(&original, "A")
        .unwrap()
        .item;
    renamed.components[0].footprint = "B".into();
    let library = update_footprint(&original, "A", &renamed).unwrap();
    let mut next = footprint("A");
    next.pads[0].number = format!("|MODELID={id}|");
    let new_model = model(format!("{id}.step"), b"ISO-10303-21; second");
    next.components[0].models.push(new_model.clone());
    let added = put_footprint(
        Some(&library.bytes),
        &next,
        &LibraryOptions::default(),
        false,
    )
    .unwrap();

    let a = altium_tools::library::read_footprint(&added.bytes, "A")
        .unwrap()
        .item;
    let b = altium_tools::library::read_footprint(&added.bytes, "B")
        .unwrap()
        .item;
    assert_eq!(a.pads[0].number, next.pads[0].number);
    assert_eq!(a.components[0].models, [new_model]);
    assert_eq!(b.components[0].models, [old_model]);
    assert_eq!(
        contents(&added.bytes).0["/Library/Models/Header"],
        2u32.to_le_bytes()
    );
}

#[test]
fn model_updates_keep_side_streams_and_compact_only_the_known_payloads() {
    let side = "/Library/Models/Other";
    let library = with_stream(&sample("Simple.PcbLib"), side, b"keep");
    let before = saved_contents(&library).0;
    let mut part = altium_tools::library::read_footprint(&library, "CAPC1608X09L")
        .unwrap()
        .item;
    part.components[0].footprint = "New".into();
    let added = put_footprint(Some(&library), &part, &LibraryOptions::default(), false).unwrap();
    let streams = contents(&added.bytes).0;
    assert_eq!(streams[side], b"keep");
    assert_eq!(streams["/Library/Models/Header"], 3u32.to_le_bytes());
    let removed = remove_footprint(&added.bytes, "CAPC1608X09L").unwrap();
    let streams = contents(&removed).0;
    assert_eq!(streams[side], b"keep");
    assert_eq!(streams["/Library/Models/0"], before["/Library/Models/1"]);
    assert!(!streams.contains_key("/Library/Models/2"));
}

fn identity_row(tag: u32, index: u32, id: u8) -> [u8; 24] {
    let mut row = [id; 24];
    row[..4].copy_from_slice(&tag.to_le_bytes());
    row[4..8].copy_from_slice(&index.to_le_bytes());
    row
}

fn with_guids(base: Vec<u8>, name: &str, rows: &[[u8; 24]]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(base)).unwrap();
    let path = format!("/{name}/PrimitiveGuids");
    cf.create_storage_all(&path).unwrap();
    let bytes = cf.into_inner().into_inner();
    let bytes = with_stream(
        &bytes,
        &format!("{path}/Header"),
        &(rows.len() as u32).to_le_bytes(),
    );
    with_stream(&bytes, &format!("{path}/Data"), rows.as_flattened())
}

#[test]
fn surviving_and_new_pads_keep_separate_identities() {
    let name = "Four pads";
    let root = identity_row(85, 0, 9);
    let original = [
        root,
        identity_row(2, 3, 4),
        identity_row(2, 1, 2),
        identity_row(2, 2, 3),
    ];
    let base = with_guids(sample("Simple.PcbLib"), name, &original);
    let mut part = altium_tools::library::read_footprint(&base, name)
        .unwrap()
        .item;
    let pad = part.pads.remove(1);
    let less = update_footprint(&base, name, &part).unwrap();
    let table = "/Four pads/PrimitiveGuids/Data";
    let header = "/Four pads/PrimitiveGuids/Header";
    let short = "/Four pads/UniqueIDPrimitiveInformation/Data";
    let kept = [root, identity_row(2, 2, 4), identity_row(2, 1, 3)];
    let streams = contents(&less.bytes).0;
    assert_eq!(streams[header], 3u32.to_le_bytes());
    assert_eq!(streams[table], kept.as_flattened());
    part.pads.push(pad);
    let more = update_footprint(&less.bytes, name, &part).unwrap();
    let streams = contents(&more.bytes).0;
    assert_eq!(streams[header], 4u32.to_le_bytes());
    let rows = &streams[table];
    assert_eq!(&rows[..72], kept.as_flattened());
    assert_eq!(&rows[72..80], &identity_row(2, 3, 0)[..8]);
    assert!(original.iter().all(|row| row[8..] != rows[80..]));
    let previous = &contents(&less.bytes).0[short];
    let extra = streams[short].strip_prefix(previous.as_slice()).unwrap();
    let id = extra[4..]
        .strip_prefix(b"|PRIMITIVEINDEX=3|PRIMITIVEOBJECTID=Pad|UNIQUEID=")
        .unwrap();
    assert_eq!(id.len(), 9);
    assert!(id[..8].iter().all(u8::is_ascii_uppercase));
    assert!(!previous.windows(8).any(|old| old == &id[..8]));
}

#[test]
fn a_damaged_guid_table_blocks_structural_changes() {
    let pad = identity_row(2, 0, 1);
    for rows in [
        vec![pad, pad],
        vec![identity_row(4, 0, 1)],
        vec![identity_row(2, 1, 1)],
    ] {
        let base = with_guids(footprints(&["A"]).bytes, "A", &rows);
        let mut part = altium_tools::library::read_footprint(&base, "A")
            .unwrap()
            .item;
        part.pads.clear();
        assert!(matches!(
            update_footprint(&base, "A", &part),
            Err(LibraryError::Unsupported(_))
        ));
    }
}

#[test]
fn footprint_mask_settings_follow_the_region_after_a_drawing_is_removed() {
    let mut board = footprint("A");
    let silk = Layer::Silkscreen(Side::Top);
    let line = Graphic {
        layer: silk,
        shape: Shape::Line {
            start: Point::ZERO,
            end: Point::new(MM, 0),
        },
        stroke: Stroke {
            width: MM / 10,
            ..Stroke::default()
        },
        filled: false,
        clear: false,
        keepout: None,
        component: Some(0),
        net: None,
        id: None,
    };
    board.graphics.push(line.clone());
    board.graphics.push(Graphic {
        layer: Layer::TOP_COPPER,
        shape: Shape::Rect {
            min: Point::ZERO,
            max: Point::new(MM, MM),
            corner_radius: 0,
        },
        filled: true,
        stroke: Stroke {
            width: 0,
            ..Stroke::default()
        },
        ..line
    });
    let base = pcblib(&[board], &LibraryOptions::default()).bytes;
    let base = with_guids(base, "A", &[identity_row(4, 1, 5), identity_row(89, 2, 6)]);
    let mut cf = cfb::CompoundFile::open(Cursor::new(base)).unwrap();
    let table = "/A/ExtendedPrimitiveInformation";
    cf.create_storage(table).unwrap();
    let base = cf.into_inner().into_inner();
    let base = with_stream(&base, &format!("{table}/Header"), &1u32.to_le_bytes());
    let path = format!("{table}/Data");
    let row = |index: usize| {
        let fields = format!(
            "|PRIMITIVEINDEX={index}|PRIMITIVEOBJECTID=Region|TYPE=Mask|\
             SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=4mil|\
             PASTEMASKEXPANSIONMODE=Manual|PASTEMASKEXPANSION_MANUAL=0mil\0"
        );
        block(fields.as_bytes())
    };
    // One pad, then the silk track, then the first region at mixed index 2.
    for index in [2, 0] {
        let library = with_stream(&base, &path, &row(index));
        let mut part = altium_tools::library::read_footprint(&library, "A")
            .unwrap()
            .item;
        part.graphics.retain(|g| g.layer != silk);
        assert_eq!(part.graphics.len(), 2);
        assert_eq!(part.graphics[0].layer, Layer::SolderMask(Side::Top));
        assert_eq!(part.graphics[1].layer, Layer::SolderPaste(Side::Top));
        let updated = update_footprint(&library, "A", &part).unwrap();
        let streams = contents(&updated.bytes).0;
        assert_eq!(streams[&path], row(1));
        assert_eq!(streams["/A/PrimitiveGuids/Data"], identity_row(89, 1, 6));
        let got = altium_tools::library::read_footprint(&updated.bytes, "A")
            .unwrap()
            .item;
        assert_eq!(got.graphics, part.graphics);
    }
}

#[test]
fn model_updates_refuse_a_rebuild_that_would_drop_data() {
    let empty = footprints(&["A"]).bytes;
    let native = sample("Simple.PcbLib");
    let part = altium_tools::library::read_footprint(&native, "CAPC1608X09L")
        .unwrap()
        .item;
    let data = "/Library/Models/Data";
    let header = "/Library/Models/Header";
    let row = block(b"EMBED=TRUE|ID=old\0");
    let missing = with_stream(&empty, data, &row);
    let mut cf = cfb::CompoundFile::open(Cursor::new(empty.clone())).unwrap();
    cf.create_storage("/Library/Models/0").unwrap();
    cf.create_stream("/Library/Models/0/custom")
        .unwrap()
        .write_all(b"nested")
        .unwrap();
    for old in [
        with_stream(&empty, data, &[1, 0, 0, 0]),
        with_stream(&empty, header, &1u32.to_le_bytes()),
        with_stream(&missing, header, &1u32.to_le_bytes()),
        with_stream(&empty, "/Library/Models/0", b"unindexed"),
        cf.into_inner().into_inner(),
    ] {
        let rejected = put_footprint(Some(&old), &part, &LibraryOptions::default(), false);
        assert!(matches!(rejected, Err(LibraryError::WrongFile { .. })));
        let added = put_footprint(
            Some(&old),
            &footprint("B"),
            &LibraryOptions::default(),
            false,
        )
        .unwrap();
        let after = contents(&added.bytes).0;
        for (path, bytes) in saved_contents(&old).0 {
            if path.starts_with("/Library/Models/") {
                assert_eq!(after[&path], bytes);
            }
        }
    }
}

#[test]
fn updates_change_only_what_they_must() {
    let old_bytes = sample("Simple.PcbLib");
    let old = saved_contents(&old_bytes);
    let toc = "/Library/ComponentParamsTOC/Data";
    let added = put_footprint(
        Some(&old_bytes),
        &footprint("NEW"),
        &LibraryOptions::default(),
        false,
    )
    .unwrap();
    let new = contents(&added.bytes);
    assert_kept(&old, &new, &["/Library/Data", toc]);
    assert_eq!(new.0.len(), old.0.len() + 4);
    // The table of contents is one text with one NUL, at its end.
    let list = &new.0[toc];
    assert_eq!(list[4..].iter().position(|&b| b == 0), Some(list.len() - 5));
    let line = b"\r\nName=NEW|Pad Count=1|Height=0|Description=\r\n\0";
    assert!(list.ends_with(line), "{:?}", String::from_utf8_lossy(list));
    let replaced = put_footprint(
        Some(&added.bytes),
        &footprint("NEW"),
        &LibraryOptions::default(),
        true,
    )
    .unwrap();
    assert_kept(&new, &contents(&replaced.bytes), &[]);
    let (fresh, _) = contents(&footprints(&["A"]).bytes);
    assert!(fresh[toc].ends_with(b"\r\n\0"));

    // Altium gives the root and every symbol storage a class id.
    let old_bytes = sample("simple.SchLib");
    let old = saved_contents(&old_bytes);
    let nil = "00000000-0000-0000-0000-000000000000";
    assert!(old.1.values().any(|class| class != nil), "{:?}", old.1);
    let added = put_symbol(Some(&old_bytes), &symbol("NEW"), false).unwrap();
    let new = contents(&added.bytes);
    assert_kept(&old, &new, &["/FileHeader"]);
    assert_eq!(new.0.len(), old.0.len() + 1);
    let slash = put_symbol(Some(&added.bytes), &symbol("A/B"), false).unwrap();
    assert_kept(&new, &contents(&slash.bytes), &["/FileHeader"]);
}

#[test]
fn pcb_header_matches_altium_and_old_lengths_are_repaired_on_edit() {
    let reference = saved_contents(&sample("Simple.PcbLib")).0;
    let library = footprints(&["A"]).bytes;
    let header = &contents(&library).0["/FileHeader"];
    let native = &reference["/FileHeader"];
    assert_eq!(header.len(), native.len());
    let id = header.len() - 8;
    assert_eq!(header[..id], native[..id]);

    let mut old = header.clone();
    old[0] += 1;
    old[id - 5] += 1;
    let replace = |bytes: &[u8]| {
        let input = with_stream(&library, "/FileHeader", bytes);
        let edited = put_footprint(
            Some(&input),
            &footprint("A"),
            &LibraryOptions::default(),
            true,
        )
        .unwrap();
        contents(&edited.bytes).0.remove("/FileHeader").unwrap()
    };
    assert_eq!(replace(&old), *header);
    old.push(0);
    assert_eq!(replace(&old), old);
}

#[test]
fn altium_step_checksums_match_the_model_table_and_body_in_a_native_library() {
    let sample = sample("Simple.PcbLib");
    let read = read_pcblib("", &sample).unwrap();
    let written = pcblib(&read.footprints, &LibraryOptions::default());
    // The two native models exercise both sides of the signed 32-bit boundary.
    for streams in [saved_contents(&sample).0, contents(&written.bytes).0] {
        let table = String::from_utf8_lossy(&streams["/Library/Models/Data"]);
        for (storage, checksum) in [
            ("CAPC1608X09L", 1_687_024_371u32),
            ("SQFP50P800X800X300_HS-33T300X30", 2_311_354_243),
        ] {
            let body = String::from_utf8_lossy(&streams[&format!("/{storage}/Data")]);
            assert!(table.contains(&format!("|CHECKSUM={}|", checksum as i32)));
            assert!(body.contains(&format!("|MODEL.CHECKSUM={checksum}|")));
        }
    }
}

/// Geometry and size/shape blocks of the first pad in a library's Data stream.
fn pad_blocks(data: &[u8]) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let block = |at: usize| {
        let start = at + 4;
        let bytes = data[at..start].try_into().unwrap();
        start..start + u32::from_le_bytes(bytes) as usize
    };
    let record = block(0).end;
    assert_eq!(data[record], 2);
    let mut pos = record + 1;
    for _ in 0..4 {
        pos = block(pos).end;
    }
    let geometry = block(pos);
    let stack = block(geometry.end);
    (geometry, stack)
}

#[test]
fn pad_extensions_describe_the_bytes_written() {
    let original = footprints(&["A"]).bytes;
    let mut data = contents(&original).0.remove("/A/Data").unwrap();
    let (geometry, stack) = pad_blocks(&data);
    assert_eq!(geometry.len(), 194);
    // A pad in a native library can have the per-layer shape array disabled.
    data[stack.start + 531] = 0;
    let bytes = with_stream(&original, "/A/Data", &data);
    let mut part = read_pcblib("", &bytes).unwrap().footprints.remove(0);
    part.pads[0].die = Some(ecad_model::board::PinLength {
        length: 2_540_000,
        delay_ps: Some(12.5),
        source: ecad_model::board::ValueSource::File,
        note: String::new(),
    });
    part.pads[0].shape = ecad_model::board::PadShape::RoundRect {
        corner_radius: MM / 4,
    };
    // Do not grow the extension over unrelated bytes after its declared end.
    data[geometry.start + 172] = 9;
    let short = with_stream(&original, "/A/Data", &data);
    assert!(matches!(
        update_footprint(&short, "A", &part),
        Err(LibraryError::Unsupported(_))
    ));
    let changed = update_footprint(&bytes, "A", &part).unwrap();
    let new = pcblib(&[part], &LibraryOptions::default());
    for bytes in [changed.bytes, new.bytes] {
        let data = &contents(&bytes).0["/A/Data"];
        let (geometry, stack) = pad_blocks(data);
        let g = &data[geometry];
        assert_eq!(g.len(), 202);
        assert_eq!(g[171], 1);
        assert_eq!(g[172..176], 26_u32.to_le_bytes());
        let s = &data[stack];
        assert_eq!((s[531], s[532], s[564]), (1, 9, 50));
    }
}

#[test]
fn altium_pad_layers_agree_on_write_and_in_place_edits() {
    // Altium prefers the V7 id. Reading the legacy layer alone misses an SMT pad
    // on the wrong side or a through pad with no visible hole.
    let check = |bytes: &[u8], layer: u8, id: u32| {
        let data = &contents(bytes).0["/A/Data"];
        let geometry = &data[pad_blocks(data).0];
        assert_eq!(geometry[0], layer);
        assert_eq!(geometry[114..118], id.to_le_bytes());
    };
    let mut library = footprints(&["A"]).bytes;
    check(&library, 1, 0x0100_0001);
    for (kind, layer, id) in [
        (PadKind::ThroughHole, 74, 0x0103_000F),
        (PadKind::Smd, 32, 0x0100_FFFF),
        (PadKind::NonPlated, 74, 0x0103_000F),
    ] {
        let mut board = read_pcblib("", &library).unwrap().footprints.remove(0);
        let pad = &mut board.pads[0];
        pad.kind = kind;
        pad.copper = Some(if kind == PadKind::Smd {
            LayerSpan {
                from: Layer::BOTTOM_COPPER,
                to: Layer::BOTTOM_COPPER,
            }
        } else {
            LayerSpan::THROUGH
        });
        pad.drill = (kind != PadKind::Smd).then_some(Drill {
            diameter: MM / 2,
            plated: kind == PadKind::ThroughHole,
            ..Drill::default()
        });
        let replaced =
            put_footprint(Some(&library), &board, &LibraryOptions::default(), true).unwrap();
        check(&replaced.bytes, layer, id);
        library = update_footprint(&library, "A", &board).unwrap().bytes;
        check(&library, layer, id);
    }
}

#[test]
fn libraries_have_ids_of_their_own() {
    let id = |names: &[&str]| {
        let (streams, _) = contents(&footprints(names).bytes);
        let header = &streams["/FileHeader"];
        header[header.len() - 8..].to_vec()
    };
    let a = id(&["A"]);
    assert!(a.iter().all(u8::is_ascii_uppercase), "{a:?}");
    assert_eq!(a, id(&["A"]));
    assert_ne!(a, id(&["B"]));
}

#[test]
fn counts_in_a_damaged_library_do_not_size_the_work() {
    let started = Instant::now();
    let library = symbols(&["A/B"]).bytes;
    let keys = block(b"|KeyCount=300000000|LibRef0=A/B|SectionKey0=A_B\0");
    let bad = with_stream(&library, "/SectionKeys", &keys);
    let added = put_symbol(Some(&bad), &symbol("C/D"), false).unwrap();
    let (streams, _) = contents(&added.bytes);
    assert_eq!(
        streams["/SectionKeys"],
        block(b"|KeyCount=2|LibRef0=A/B|SectionKey0=A_B|LibRef1=C/D|SectionKey1=C_D\0")
    );

    let (streams, _) = contents(&library);
    let header = String::from_utf8(streams["/FileHeader"][4..].to_vec()).unwrap();
    for count in ["3000000000", "9223372036854775807"] {
        let bad = header.replace("|CompCount=1|", &format!("|CompCount={count}|"));
        let bad = bad.replace("|Weight=", "|Weight=9223372036854775807|Was=");
        let bad = with_stream(&library, "/FileHeader", &block(bad.as_bytes()));
        put_symbol(Some(&bad), &symbol("C"), false).unwrap();
    }

    let library = footprints(&["A"]).bytes;
    let (streams, _) = contents(&library);
    let mut data = streams["/Library/Data"].clone();
    let at = data.len() - 10;
    assert_eq!(data[at..at + 4], [1, 0, 0, 0]);
    for count in [u32::MAX, 2] {
        data[at..at + 4].copy_from_slice(&count.to_le_bytes());
        let bad = with_stream(&library, "/Library/Data", &data);
        let added = put_footprint(
            Some(&bad),
            &footprint("B"),
            &LibraryOptions::default(),
            false,
        );
        assert!(
            matches!(added, Err(LibraryError::WrongFile { .. })),
            "{count}"
        );
    }
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

#[test]
fn a_pin_off_the_sheet_stops_at_its_edge() {
    let mut s = symbol("FAR");
    // On the grid, 36 000 units out, and its body end further still.
    s.pins[0].position = Point::new(-36_000 * 254_000, 0);
    s.pins[0].direction = 180.0;
    let written = schlib(&[s], &SymbolLibraryOptions::default());
    let codes: Vec<_> = written.diagnostics.iter().map(|d| &d.code[..]).collect();
    assert_eq!(codes, ["altium.lib.pin-out-of-range"]);
    let read = read_schlib("t.SchLib", &written.bytes).unwrap();
    let x = read.symbols[0].pins[0].position.x;
    assert!(x < -8_000 * MM, "{x}");
}

fn messages(written: &[Diagnostic]) -> Vec<&str> {
    let messages = written.iter().map(|d| &d.message[..]);
    messages.collect()
}

fn field(name: &str, role: FieldRole, text: &str, at: i64) -> Field {
    Field {
        name: name.into(),
        text: Text {
            text: text.into(),
            position: Point::new(at * 254_000, 0),
            rotation: 0.0,
            style: TextStyle::default(),
            visible: true,
        },
        role,
        show_name: false,
    }
}

#[test]
fn symbols_saved_by_altium_keep_their_fields_and_texts() {
    let before = read_schlib("a", &sample("simple.SchLib")).unwrap();
    let written = schlib(&before.symbols, &SymbolLibraryOptions::default());
    let after = read_schlib("a", &written.bytes).unwrap();
    assert_eq!(after.symbols.len(), before.symbols.len());
    let mut texts = Vec::new();
    for old in &before.symbols {
        let new = after.symbols.iter().find(|s| s.lib_id == old.lib_id);
        let new = new.unwrap();
        let name = &old.lib_id;
        assert_eq!(new.properties, old.properties, "{name}");
        assert_eq!((&new.designator, &new.value), (&old.designator, &old.value));
        // Everything but the font, which is the library's first.
        let fields = |s: &SchSymbol| {
            let mut fields: Vec<_> = s
                .fields
                .iter()
                .map(|f| {
                    let t = &f.text;
                    let place = (t.position.x, t.position.y, t.rotation as i32);
                    let look = format!("{:?}", (t.style.h_align, t.style.v_align, t.style.color));
                    (f.name.clone(), t.text.clone(), place, t.visible, look)
                })
                .collect();
            fields.sort();
            fields
        };
        assert_eq!(fields(new), fields(old), "{name}");
        texts.extend(new.fields.iter().filter(|f| f.name.is_empty()));
    }
    let mut texts: Vec<_> = texts.iter().map(|f| &f.text.text[..]).collect();
    texts.sort_unstable();
    assert_eq!(texts, ["Fruit Module", "Test Text String"]);
    let images: Vec<_> = messages(&written.diagnostics)
        .into_iter()
        .filter(|m| !m.contains("pin(s) moved"))
        .collect();
    assert_eq!(images.len(), 2, "{images:?}");
    assert!(
        images
            .iter()
            .all(|m| m.ends_with(": 1 image(s) not written"))
    );
}

#[test]
fn an_altium_symbol_keeps_the_colon_in_its_name() {
    let mut s = symbol("LM358:A");
    assert_eq!(
        symbol_names(&schlib(&[s.clone()], &SymbolLibraryOptions::default()).bytes),
        ["A"]
    );
    s.fields = vec![field("Designator", FieldRole::Reference, "U?", 0)];
    s.footprint = Some("SO:8".into());
    let library = put_symbol(Some(&symbols(&["A"]).bytes), &s, true)
        .unwrap()
        .bytes;
    let read = read_schlib("a", &library).unwrap();
    assert_eq!(symbol_names(&library), ["A", "LM358:A"]);
    let read = read.symbols.iter().find(|s| s.lib_id == "LM358:A").unwrap();
    assert_eq!(read.footprint.as_deref(), Some("SO:8"));
    // Read back, it is written and found under the same name again.
    let again = schlib(std::slice::from_ref(read), &SymbolLibraryOptions::default());
    assert_eq!(symbol_names(&again.bytes), ["LM358:A"]);
    assert_eq!(
        put_symbol(Some(&library), read, false).unwrap_err(),
        LibraryError::Exists("LM358:A".into())
    );
}

#[test]
fn parameters_are_written_once_under_their_own_names() {
    let read_one = |s: SchSymbol| {
        let written = schlib(&[s], &SymbolLibraryOptions::default());
        let read = read_schlib("a", &written.bytes).unwrap();
        (read.symbols[0].clone(), written)
    };
    let names =
        |s: &SchSymbol| -> Vec<String> { s.fields.iter().map(|f| f.name.clone()).collect() };
    // Altium: a parameter called Value stands beside the comment.
    let mut s = symbol("A");
    s.fields = vec![
        field("Designator", FieldRole::Reference, "*", 1),
        field("Value", FieldRole::Value, "10k", 2),
        field("Comment", FieldRole::Value, "RES", 3),
    ];
    s.designator = "*".into();
    s.value = "RES".into();
    s.properties = [
        ("Comment", "RES"),
        ("ComponentLink1Description", "Datasheet"),
        ("ComponentLink1URL", "http://x"),
        ("DESIGNITEMID", "ID-1"),
        ("Description", "A parameter"),
        ("Value", "10k"),
        ("datasheet", "http://x"),
        ("description", "A part"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .into();
    let (read, written) = read_one(s.clone());
    assert!(
        messages(&written.diagnostics).is_empty(),
        "{:?}",
        messages(&written.diagnostics)
    );
    assert_eq!(read.properties, s.properties);
    assert_eq!((&read.designator[..], &read.value[..]), ("*", "RES"));
    let place = |name: &str| {
        let f = read.fields.iter().find(|f| f.name == name).unwrap();
        (f.text.position.x / 254_000, f.text.visible)
    };
    assert_eq!(place("Designator"), (1, true));
    assert_eq!(place("Value"), (2, true));
    assert_eq!(place("Comment"), (3, true));
    let comments = names(&read).iter().filter(|n| *n == "Comment").count();
    assert_eq!(comments, 1);

    // AT-WR-2.1: an empty description gives way to the next one, but not Altium's own.
    let mut described = symbol("B");
    described.properties = [("description", ""), ("ki_description", "LDO")]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
    assert_eq!(read_one(described.clone()).0.description(), "LDO");
    let own = ("COMPONENTDESCRIPTION".to_owned(), "Regulator".to_owned());
    described.properties.extend([own]);
    assert_eq!(read_one(described).0.description(), "Regulator");

    // KiCad: the value is the comment, so a field of that name has no place.
    let mut s = symbol("B");
    s.value = "10k".into();
    s.fields = vec![field("Reference", FieldRole::Reference, "R", 1)];
    s.properties = [
        ("Comment", "thin film"),
        ("Datasheet", "http://x"),
        ("Value", "10k"),
        ("datasheet", "http://x"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .into();
    let (read, written) = read_one(s);
    assert_eq!(names(&read), ["Designator", "Comment", "Datasheet"]);
    assert_eq!(read.value, "10k");
    assert_eq!(
        messages(&written.diagnostics),
        ["B: 1 field(s) with a name Altium reserves (Designator, Comment) not written"]
    );
}

#[test]
fn what_a_symbol_loses_is_reported_and_its_texts_are_written() {
    let mut s = symbol("PARTS");
    s.position = Point::new(MM, 0);
    s.graphics.push(SchGraphic {
        shape: Shape::Polygon(Polygon {
            outline: square(4 * MM),
            holes: vec![square(MM), square(2 * MM)],
        }),
        stroke: Stroke::default(),
        fill: Fill::Background,
    });
    let mut label = field("", FieldRole::Other, "two\nlines", 4);
    label.text.rotation = 90.0;
    label.text.style.h_align = HAlign::Center;
    label.text.style.v_align = VAlign::Top;
    let mut hidden = field("", FieldRole::Other, "hidden", 4);
    hidden.text.visible = false;
    s.fields = vec![label, hidden];
    let written = schlib(&[s], &SymbolLibraryOptions::default());
    assert_eq!(
        messages(&written.diagnostics),
        [
            "PARTS: 1 line break(s) in texts not written",
            "PARTS: 1 placement(s) other than the origin (items stay where they are) not written",
            "PARTS: 2 polygon hole(s) not written",
        ]
    );
    let read = read_schlib("a", &written.bytes).unwrap();
    let texts: Vec<_> = read.symbols[0]
        .fields
        .iter()
        .filter(|f| f.name.is_empty())
        .collect();
    assert_eq!(texts.len(), 1);
    let t = &texts[0].text;
    assert_eq!(
        (&t.text[..], t.position.x, t.rotation),
        ("two lines", 4 * 254_000, 90.0)
    );
    assert_eq!(
        (t.style.h_align, t.style.v_align),
        (HAlign::Center, VAlign::Top)
    );
}

#[test]
fn symbols_of_one_name_are_all_reachable() {
    let written = symbols(&["Device:R", "Other:R", "R~1", "R"]);
    let names = ["R", "R~1", "R~2", "R~3"];
    assert_eq!(symbol_names(&written.bytes), names);
    assert_eq!(
        messages(&written.diagnostics),
        [
            "R: another symbol of this name is written as R~2",
            "R: another symbol of this name is written as R~3",
            "R: Device: before the name is left out, as the name of a library",
            "R: Other: before the name is left out, as the name of a library"
        ]
    );
    assert!(
        written
            .diagnostics
            .iter()
            .all(|d| d.code == "altium.lib.name-changed")
    );
    let (streams, _) = contents(&written.bytes);
    let header = String::from_utf8_lossy(&streams["/FileHeader"]).into_owned();
    for (i, name) in ["R", "R~2", "R~1", "R~3"].iter().enumerate() {
        assert!(header.contains(&format!("|LibRef{i}={name}|")), "{header}");
    }
    for name in names {
        let taken = put_symbol(Some(&written.bytes), &symbol(name), false).unwrap_err();
        assert_eq!(taken, LibraryError::Exists(name.into()));
    }
    // A bar ends a field in the lists, so it is written, and looked for, as a space.
    let library = symbols(&["A|B"]).bytes;
    assert_eq!(
        put_symbol(Some(&library), &symbol("A|B"), false).unwrap_err(),
        LibraryError::Exists("A B".into())
    );
}

#[test]
fn the_weight_counts_the_header_as_altium_does() {
    let check = |(streams, _): Contents| {
        let mut records = 1;
        for (_, data) in streams.iter().filter(|(path, _)| path.ends_with("/Data")) {
            let mut data = &data[..];
            while let Some((len, rest)) = data.split_first_chunk::<4>() {
                // The top byte is the record's kind.
                let len = u32::from_le_bytes(*len) & 0x00FF_FFFF;
                data = &rest[len as usize..];
                records += 1;
            }
        }
        let header = String::from_utf8_lossy(&streams["/FileHeader"]).into_owned();
        assert!(
            header.contains(&format!("|Weight={records}|")),
            "{records}: {header}"
        );
    };
    let old = sample("simple.SchLib");
    check(saved_contents(&old));
    check(contents(
        &put_symbol(Some(&old), &symbol("NEW"), false).unwrap().bytes,
    ));
    let fresh = symbols(&["A", "B"]).bytes;
    check(contents(&fresh));
    check(contents(
        &put_symbol(Some(&fresh), &symbol("A"), true).unwrap().bytes,
    ));
}

fn square(half: i64) -> Contour {
    let corner = |x: i64, y: i64| Point::new(x * half, y * half);
    Contour::from_points(&[corner(-1, -1), corner(1, -1), corner(1, 1), corner(-1, 1)])
}

#[test]
fn holes_are_written_and_what_is_left_out_is_reported() {
    let mut b = footprint("PARTS");
    b.graphics.push(Graphic {
        layer: Layer::TOP_COPPER,
        shape: Shape::Polygon(Polygon {
            outline: square(4 * MM),
            holes: vec![square(MM)],
        }),
        stroke: Stroke::default(),
        filled: true,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
        id: None,
    });
    b.pads[0].size = Size::new(2 * MM, MM);
    b.pads[0].paste = [true, false];
    b.pads[0].paste_margin_ratio = Some(-0.2);
    b.holes.push(Hole {
        drill: Drill {
            diameter: MM,
            plated: true,
            ..Drill::default()
        },
        ..Hole::default()
    });
    b.outlines.push(square(5 * MM));
    b.components[0].rotation = 90.0;
    b.components[0].models.push(Model3d {
        source: ModelSource::Embedded {
            name: "m.step".into(),
            data: b"ISO-10303-21;".to_vec().into(),
        },
        format: ModelFormat::Step,
        scale: [2.0; 3],
        ..Model3d::from_path("")
    });
    for role in [TextRole::Plain, TextRole::Designator, TextRole::Value] {
        b.texts.push(BoardText {
            layer: Layer::Silkscreen(Side::Top),
            text: Text {
                text: "T".into(),
                position: Point::ZERO,
                rotation: 0.0,
                style: TextStyle::default(),
                visible: true,
            },
            role,
            component: Some(0),
            knockout: false,
            frame: None,
            id: None,
        });
    }
    let written = pcblib(&[b], &LibraryOptions::default());
    let messages: Vec<_> = written.diagnostics.iter().map(|d| &d.message[..]).collect();
    let left_out = [
        "3D model scale(s)",
        "board outline(s)",
        "component placement(s)",
        "different paste margin(s)",
        "hole(s) outside pads",
    ];
    assert_eq!(messages.len(), left_out.len(), "{messages:?}");
    for (message, what) in messages.iter().zip(left_out) {
        assert!(
            message.starts_with(&format!("PARTS: 1 {what}")),
            "{message}"
        );
    }
    let read = read_pcblib("t.PcbLib", &written.bytes).unwrap();
    assert!(read.diagnostics.is_empty(), "{:?}", read.diagnostics);
    let read = &read.footprints[0];
    assert_eq!(read.zones.len(), 1);
    assert_eq!(read.zones[0].holes.len(), 1);
    assert_eq!(read.zones[0].holes[0].bbox(), square(MM).bbox());
    assert_eq!(read.pads[0].paste_margin, Some(-400_000));
    // The designator and the value come from the part.
    let texts: Vec<_> = read.texts.iter().map(|t| t.text.text.as_str()).collect();
    assert_eq!(texts, ["T"]);
}

/// AT-WR-2.18, AT-WR-2.19: vias and texts that Altium saved are the same in a new library.
#[test]
fn vias_and_texts_of_a_library_saved_by_altium_are_written() {
    let read = read_pcblib("a", &sample("Simple.PcbLib")).unwrap();
    let written = pcblib(&read.footprints, &LibraryOptions::default());
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let copy = read_pcblib("b", &written.bytes).unwrap();
    let find = |all: &[Board], name: &str| -> Board {
        let mut all = all.iter();
        all.find(|b| b.components[0].footprint == name)
            .unwrap()
            .clone()
    };
    let name = "SQFP50P800X800X300_HS-33T300X300";
    let (old, new) = (find(&read.footprints, name), find(&copy.footprints, name));
    assert_eq!((old.vias.len(), &old.vias), (9, &new.vias));
    let name = "Strings on Layers";
    let (old, new) = (find(&read.footprints, name), find(&copy.footprints, name));
    assert_eq!(old.texts.len(), 13);
    for (old, new) in old.texts.iter().zip(&new.texts) {
        assert_eq!(new, old);
    }
}

#[test]
fn thousands_of_items_take_linear_time() {
    // Scanning every sibling for each of 4000 storages took over 6 s per kind in release, and
    // far longer in a debug build.
    let names: Vec<String> = (0..4_000)
        .map(|i| format!("A long name that many parts share {i}"))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let started = Instant::now();
    let library = symbols(&names).bytes;
    let added = put_symbol(Some(&library), &symbol("NEW"), false).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(symbol_names(&added.bytes).len(), 4_001);
    assert!(elapsed.as_secs() < 10, "symbols: {elapsed:?}");
    let started = Instant::now();
    let library = footprints(&names).bytes;
    let added = put_footprint(
        Some(&library),
        &footprint("NEW"),
        &LibraryOptions::default(),
        false,
    )
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(footprint_names(&added.bytes).len(), 4_001);
    assert!(elapsed.as_secs() < 10, "footprints: {elapsed:?}");
}

/// AT-WR-2.11. Footprints that a program made have the designator once more on the assembly layer.
#[test]
fn a_text_that_shows_the_designator_is_no_loss() {
    let library = std::fs::read("tests/samples/Simple.PcbLib").unwrap();
    let texts = |texts: &[&str]| {
        let mut b = read_pcblib("", &library).unwrap().footprints.remove(0);
        b.components[0].footprint = "NEW".into();
        b.components[0].designator = "REF**".into();
        b.texts = texts
            .iter()
            .map(|text| BoardText {
                layer: Layer::Silkscreen(Side::Top),
                text: Text {
                    text: (*text).to_owned(),
                    position: Point::ZERO,
                    rotation: 0.0,
                    style: TextStyle::default(),
                    visible: true,
                },
                role: TextRole::Plain,
                component: Some(0),
                knockout: false,
                frame: None,
                id: None,
            })
            .collect();
        let new = pcblib(std::slice::from_ref(&b), &LibraryOptions::default());
        let added = put_footprint(Some(&library), &b, &LibraryOptions::default(), false).unwrap();
        assert!(new.diagnostics.is_empty(), "{:?}", new.diagnostics);
        assert!(added.diagnostics.is_empty(), "{:?}", added.diagnostics);
        let written = |bytes: &[u8]| -> Vec<String> {
            let read = read_pcblib("", bytes).unwrap().footprints;
            let mut read = read.iter();
            let new = read.find(|b| b.components[0].footprint == "NEW").unwrap();
            new.texts.iter().map(|t| t.text.text.clone()).collect()
        };
        assert_eq!(written(&new.bytes), written(&added.bytes));
        written(&new.bytes)
    };
    assert_eq!(
        texts(&["REF**", "${REFERENCE}", "%R", ".Designator"]),
        [""; 0]
    );
    assert_eq!(
        texts(&["${REFERENCE}", "Pin 1 here", "REF", "${VALUE}"]),
        ["Pin 1 here", "REF", ".Comment"]
    );
}

/// AT-WR-5.4, AT-WR-5.6
#[test]
fn a_pin_that_is_cut_off_does_not_lock_the_others() {
    let path = "/A/Data";
    let base = symbols(&["A"]).bytes;
    let mut data = contents(&base).0[path].clone();
    // A pin record that ends within its name.
    let mut cut = vec![2, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0];
    cut.extend([10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 200, b'X']);
    let size = cut.len() as u32 | 1 << 24;
    data.extend(size.to_le_bytes());
    data.extend(&cut);
    let library = with_stream(&base, path, &data);
    let read = altium_tools::library::read_symbol(&library, "A").unwrap();
    let mut item = read.item;
    assert_eq!(item.pins.len(), 1);
    item.pins[0].name = "EN".into();
    let changed = altium_tools::library::update_symbol(&library, "A", &item).unwrap();
    assert_eq!(changed.item.pins, item.pins);
    assert!(contents(&changed.bytes).0[path].ends_with(&cut));
}
