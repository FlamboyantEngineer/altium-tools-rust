//! What must survive when libraries are written and changed: names, other items' bytes and
//! damaged input. The container is checked with `cfb`, a reader this crate does not share code
//! with.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _, Write as _};
use std::time::Instant;

use altium_tools::pcb::read_pcblib;
use altium_tools::sch::read_schlib;
use altium_tools::write::{
    LibraryOptions, SymbolLibraryOptions, UpdateError, Written, add_footprint, add_symbol, pcblib,
    schlib,
};
use ecad_model::board::{
    Board, BoardText, Component, Drill, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad,
    TextRole,
};
use ecad_model::geometry::{Contour, Point, Polygon, Shape, Size, Stroke, Text, TextStyle};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{Pin, SchSymbol};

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
        add_symbol(&library, &symbol("rés"), false).unwrap_err(),
        UpdateError::Exists("rés".into())
    );
    let replaced = add_symbol(&library, &symbol("rés"), true).unwrap();
    assert_eq!(symbol_names(&replaced.bytes), ["OTHER", "rés"]);
    let library = footprints(&["RÉS", "OTHER"]).bytes;
    assert_eq!(
        add_footprint(&library, &footprint("rés"), false).unwrap_err(),
        UpdateError::Exists("rés".into())
    );
}

#[test]
fn items_named_like_the_formats_own_entries_survive() {
    let reserved = ["Library", "FileHeader", "SectionKeys", "FileVersionInfo"];
    for name in reserved {
        let names = footprint_names(&footprints(&[name, "Z"]).bytes);
        assert_eq!(names, [name, "Z"]);
        let old = sample("Simple.PcbLib");
        let added = add_footprint(&old, &footprint(name), false).unwrap();
        let names = footprint_names(&added.bytes);
        assert_eq!(names.len(), footprint_names(&old).len() + 1, "{name}");
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        let (streams, _) = contents(&added.bytes);
        assert!(streams.contains_key(&format!("/{name}~1/Data")), "{name}");
        assert_eq!(
            add_footprint(&added.bytes, &footprint(name), false).unwrap_err(),
            UpdateError::Exists(name.into())
        );
        add_footprint(&added.bytes, &footprint(name), true).unwrap();
    }
    for name in ["FileHeader", "Storage", "SectionKeys", ""] {
        let shown = if name.is_empty() { "Unnamed" } else { name };
        let names = symbol_names(&symbols(&[name, "Z"]).bytes);
        assert_eq!(names, [shown, "Z"]);
        let old = sample("simple.SchLib");
        let added = add_symbol(&old, &symbol(name), false).unwrap();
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
        let added = add_footprint(&library, &footprint(name), false).unwrap();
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
        add_footprint(&library, &footprint("ωX"), false).unwrap_err(),
        UpdateError::Exists("ωX".into())
    );
    let replaced = add_footprint(&library, &footprint("Ωx"), true).unwrap();
    assert_eq!(footprint_names(&replaced.bytes), all);
    let (replaced, _) = contents(&replaced.bytes);
    assert_eq!(&replaced["/Library/Data"], list);
    // A replacement with other capitals has its own spelling; the lists keep the old one.
    let replaced = add_footprint(&library, &footprint("ΩX"), true).unwrap();
    assert_eq!(footprint_names(&replaced.bytes)[1..3], ["µx", "ΩX"]);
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
    let added = add_footprint(&library, &footprint("Another/part"), false).unwrap();
    let (streams, _) = contents(&added.bytes);
    let new = [block(b"\x0CAnother/part"), block(b"\x0CAnother_part")].concat();
    let want = [&2u32.to_le_bytes()[..], &pair, &new].concat();
    assert_eq!(streams["/SectionKeys"], want);
}

#[test]
fn updates_change_only_what_they_must() {
    let old_bytes = sample("Simple.PcbLib");
    let old = saved_contents(&old_bytes);
    let toc = "/Library/ComponentParamsTOC/Data";
    let added = add_footprint(&old_bytes, &footprint("NEW"), false).unwrap();
    let new = contents(&added.bytes);
    assert_kept(&old, &new, &["/Library/Data", toc]);
    assert_eq!(new.0.len(), old.0.len() + 4);
    // The table of contents is one text with one NUL, at its end.
    let list = &new.0[toc];
    assert_eq!(list[4..].iter().position(|&b| b == 0), Some(list.len() - 5));
    let line = b"\r\nName=NEW|Pad Count=1|Height=0|Description=\r\n\0";
    assert!(list.ends_with(line), "{:?}", String::from_utf8_lossy(list));
    let replaced = add_footprint(&added.bytes, &footprint("NEW"), true).unwrap();
    assert_kept(&new, &contents(&replaced.bytes), &[]);
    let (fresh, _) = contents(&footprints(&["A"]).bytes);
    assert!(fresh[toc].ends_with(b"\r\n\0"));

    // Altium gives the root and every symbol storage a class id.
    let old_bytes = sample("simple.SchLib");
    let old = saved_contents(&old_bytes);
    let nil = "00000000-0000-0000-0000-000000000000";
    assert!(old.1.values().any(|class| class != nil), "{:?}", old.1);
    let added = add_symbol(&old_bytes, &symbol("NEW"), false).unwrap();
    let new = contents(&added.bytes);
    assert_kept(&old, &new, &["/FileHeader"]);
    assert_eq!(new.0.len(), old.0.len() + 1);
    let slash = add_symbol(&added.bytes, &symbol("A/B"), false).unwrap();
    assert_kept(&new, &contents(&slash.bytes), &["/FileHeader"]);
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
    let added = add_symbol(&bad, &symbol("C/D"), false).unwrap();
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
        add_symbol(&bad, &symbol("C"), false).unwrap();
    }

    let library = footprints(&["A"]).bytes;
    let (streams, _) = contents(&library);
    let mut data = streams["/Library/Data"].clone();
    let at = data.len() - 10;
    assert_eq!(data[at..at + 4], [1, 0, 0, 0]);
    for count in [u32::MAX, 2] {
        data[at..at + 4].copy_from_slice(&count.to_le_bytes());
        let bad = with_stream(&library, "/Library/Data", &data);
        let added = add_footprint(&bad, &footprint("B"), false);
        assert!(matches!(added, Err(UpdateError::NotLibrary(_))), "{count}");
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
    assert_eq!(codes, ["altium.lib.pin-rounded"]);
    let read = read_schlib("t.SchLib", &written.bytes).unwrap();
    let x = read.symbols[0].pins[0].position.x;
    assert!(x < -8_000 * MM, "{x}");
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
    });
    b.pads[0].size = Size::new(2 * MM, MM);
    b.pads[0].paste = [true, false];
    b.pads[0].paste_margin_ratio = Some(-0.2);
    b.holes.push(Hole {
        drill: Drill {
            diameter: MM,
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
        "text(s)",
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
}

#[test]
fn the_texts_of_a_library_saved_by_altium_are_reported() {
    let read = read_pcblib("a", &sample("Simple.PcbLib")).unwrap();
    let written = pcblib(&read.footprints, &LibraryOptions::default());
    assert!(
        written
            .diagnostics
            .iter()
            .any(|d| d.message == "Strings on Layers: 13 text(s) not written"),
        "{:?}",
        written.diagnostics
    );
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
    let added = add_symbol(&library, &symbol("NEW"), false).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(symbol_names(&added.bytes).len(), 4_001);
    assert!(elapsed.as_secs() < 10, "symbols: {elapsed:?}");
    let started = Instant::now();
    let library = footprints(&names).bytes;
    let added = add_footprint(&library, &footprint("NEW"), false).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(footprint_names(&added.bytes).len(), 4_001);
    assert!(elapsed.as_secs() < 10, "footprints: {elapsed:?}");
}
