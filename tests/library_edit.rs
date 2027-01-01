//! Changing items of libraries that Altium saved: only what changes is written.

use altium_tools::library::{
    LibraryError, put_footprint, put_symbol, remove_footprint, remove_symbol, update_footprint,
    update_symbol,
};
use altium_tools::write::LibraryOptions;
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::board::{Board, Model3d, ModelFormat, ModelSource, PadShape};
use ecad_model::geometry::{Point, Shape};
use ecad_model::schematic::{Pin, PinDecoration, PinElectrical, SchSymbol, SimModel, SimNode};

const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");

fn symbols(lib: &[u8]) -> Vec<SchSymbol> {
    read_schlib("l.SchLib", lib).unwrap().symbols
}

fn symbol(lib: &[u8], name: &str) -> SchSymbol {
    let all = symbols(lib);
    all.into_iter().find(|s| s.lib_id == name).unwrap()
}

fn footprints(lib: &[u8]) -> Vec<Board> {
    read_pcblib("l.PcbLib", lib).unwrap().footprints
}

fn footprint(lib: &[u8], name: &str) -> Board {
    let mut all = footprints(lib).into_iter();
    all.find(|b| b.components[0].footprint == name).unwrap()
}

/// Every item but the one called `name` reads as before.
fn others_kept(new: &[u8], name: &str) {
    let rest = |lib| -> Vec<SchSymbol> {
        let all = symbols(lib).into_iter();
        all.filter(|s| s.lib_id != name).collect()
    };
    assert_eq!(rest(new), rest(SYMBOLS));
}

fn other_footprints_kept(new: &[u8], name: &str) {
    let rest = |lib| -> Vec<Board> {
        let all = footprints(lib).into_iter();
        all.filter(|b| b.components[0].footprint != name).collect()
    };
    assert_eq!(rest(new), rest(FOOTPRINTS));
}

#[test]
fn nothing_changes_without_a_change() {
    for s in symbols(SYMBOLS) {
        let new = update_symbol(SYMBOLS, &s.lib_id, &s).unwrap();
        assert_eq!(symbols(&new.bytes), symbols(SYMBOLS), "{}", s.lib_id);
        assert!(new.diagnostics.is_empty(), "{:?}", new.diagnostics);
    }
    for b in footprints(FOOTPRINTS) {
        let name = &b.components[0].footprint;
        let new = update_footprint(FOOTPRINTS, name, &b).unwrap();
        assert_eq!(footprints(&new.bytes), footprints(FOOTPRINTS), "{name}");
    }
}

#[test]
fn pins_change_and_keep_their_settings() {
    // This symbol's pins have fonts and places of their own in a stream beside the records.
    let name = "PinOverrides";
    let mut s = symbol(SYMBOLS, name);
    s.pins[1].name = "EN".into();
    s.pins[1].decoration = PinDecoration::Inverted;
    s.pins[1].electrical = PinElectrical::Input;
    s.pins[2].number = "33".into();
    s.pins[3].position.x += 2_540_000;
    let new = update_symbol(SYMBOLS, name, &s).unwrap().bytes;
    assert_eq!(symbol(&new, name).pins, s.pins);
    others_kept(&new, name);

    // Without the first pin and with a new one, the others keep theirs.
    s.pins.remove(0);
    s.pins.push(Pin {
        number: "99".into(),
        name: "NEW".into(),
        position: Point::from_mm(25.4, 25.4),
        length: 5_080_000,
        show_name: true,
        show_number: true,
        ..Pin::default()
    });
    let new = update_symbol(SYMBOLS, name, &s).unwrap().bytes;
    let back = symbol(&new, name);
    assert_eq!(back.pins[..9], s.pins[..9]);
    assert_eq!((&back.pins[9].name[..], back.pins.len()), ("NEW", 10));
    others_kept(&new, name);
}

#[test]
fn a_moved_pin_drops_its_old_fraction() {
    let name = "Position";
    let mut s = symbol(SYMBOLS, name);
    let odd = |p: &Pin| p.position.x % 254_000 != 0 || p.position.y % 254_000 != 0;
    let i = s.pins.iter().position(odd).unwrap();
    s.pins[i].position = Point::from_mm(50.8, 50.8);
    s.pins[i].length = 2_540_000;
    let new = update_symbol(SYMBOLS, name, &s).unwrap();
    assert_eq!(symbol(&new.bytes, name).pins, s.pins);
    s.pins[i].position.x += 1_000;
    let new = update_symbol(SYMBOLS, name, &s).unwrap();
    assert_eq!(new.diagnostics[0].code, "altium.lib.pin-rounded");
}

#[test]
fn fields_body_and_name_change() {
    let name = "CombinedPinsRectGraphic";
    let mut s = symbol(SYMBOLS, name);
    s.lib_id = "A resistor with a name longer than a storage".into();
    s.designator = "RN?".into();
    s.value = "10k".into();
    s.footprint = Some("CAPC1608X09L".into());
    s.properties.insert("MPN".into(), "Ω-1".into());
    s.properties.insert("description".into(), "New text".into());
    let Shape::Rect { max, .. } = &mut s.graphics[0].shape else {
        panic!("{:?}", s.graphics);
    };
    max.y += 2_540_000;
    let new = update_symbol(SYMBOLS, name, &s).unwrap().bytes;
    let back = symbol(&new, &s.lib_id);
    assert_eq!(back.designator, "RN?");
    assert_eq!(back.value, "10k");
    assert_eq!(back.footprint, s.footprint);
    assert_eq!(back.properties["MPN"], "Ω-1");
    assert_eq!(back.properties["description"], "New text");
    assert_eq!(back.graphics, s.graphics);
    assert_eq!(back.pins, s.pins);
    assert_eq!(symbols(&new).len(), symbols(SYMBOLS).len());

    // Again, now that it has a storage name of its own and a footprint.
    let mut again = back;
    again.lib_id = "R".into();
    again.footprint = Some("Four pads".into());
    again.properties.remove("MPN");
    let newer = update_symbol(&new, &s.lib_id, &again).unwrap().bytes;
    let back = symbol(&newer, "R");
    assert_eq!(back.footprint.as_deref(), Some("Four pads"));
    assert!(!back.properties.contains_key("MPN"));

    again.lib_id = "Position".into();
    assert_eq!(
        update_symbol(&newer, "R", &again).unwrap_err(),
        LibraryError::Exists("Position".into())
    );
}

#[test]
fn a_simulation_model_is_added_and_replaced() {
    let name = "Resistor - Standard";
    let mut s = symbol(SYMBOLS, name);
    let model = |name: &str| SimModel {
        name: name.into(),
        kind: "SUBCKT".into(),
        nodes: vec![SimNode {
            name: "a".into(),
            pin: Some("1".into()),
        }],
        ..SimModel::default()
    };
    s.simulation = Some(model("FIRST"));
    let one = update_symbol(SYMBOLS, name, &s).unwrap().bytes;
    let mut loaded = symbol(&one, name);
    loaded.pins[0].name = "changed".into();
    assert!(update_symbol(&one, name, &loaded).is_ok());
    loaded.pins[0].number = "99".into();
    assert!(matches!(
        update_symbol(&one, name, &loaded),
        Err(LibraryError::Unsupported(why)) if why.contains("simulation mapping")
    ));
    loaded.pins.remove(0);
    assert!(matches!(
        update_symbol(&one, name, &loaded),
        Err(LibraryError::Unsupported(why)) if why.contains("simulation mapping")
    ));
    s.simulation = Some(model("OTHER"));
    let two = update_symbol(&one, name, &s).unwrap().bytes;
    assert_eq!(one.len(), two.len());
    let has = |lib: &[u8], text: &[u8]| lib.windows(text.len()).any(|w| w == text);
    assert!(has(&one, b"ModelName=FIRST") && !has(&two, b"ModelName=FIRST"));
    assert!(has(&two, b"ModelName=OTHER"));
}

#[test]
fn shared_views_are_refused() {
    let mut s = symbol(SYMBOLS, "Multimode 1");
    s.pins[0].name = "X".into();
    assert!(matches!(
        update_symbol(SYMBOLS, "Multimode 1", &s),
        Err(LibraryError::Unsupported(_))
    ));
    let mut s = symbol(SYMBOLS, "Multipart 1");
    s.other_units[0].pins[0].name = "X".into();
    let new = update_symbol(SYMBOLS, "Multipart 1", &s).unwrap().bytes;
    assert_eq!(symbol(&new, "Multipart 1").other_units, s.other_units);
}

#[test]
fn symbols_are_removed() {
    let mut lib = SYMBOLS.to_vec();
    let mut left = symbols(SYMBOLS);
    while let Some(s) = left.pop() {
        lib = remove_symbol(&lib, &s.lib_id).unwrap();
        assert_eq!(symbols(&lib), left);
        if left.len() == 5 {
            // The library still takes new ones.
            let added = put_symbol(Some(&lib), &s, false).unwrap().bytes;
            assert_eq!(symbols(&added).len(), 6);
        }
    }
    assert_eq!(
        remove_symbol(&lib, "Position"),
        Err(LibraryError::Missing("Position".into()))
    );
}

#[test]
fn pads_change_in_place() {
    let name = "SQFP50P800X800X300_HS-33T300X300";
    let mut b = footprint(FOOTPRINTS, name);
    b.pads[0].size.width = 500_000;
    b.pads[1].position.x -= 100_000;
    b.pads[2].number = "EP1".into();
    b.pads[3].shape = PadShape::RoundRect {
        corner_radius: 50_000,
    };
    let new = update_footprint(FOOTPRINTS, name, &b).unwrap().bytes;
    let back = footprint(&new, name);
    assert_eq!(back.pads, b.pads);
    assert_eq!(back.graphics, b.graphics);
    assert_eq!(back.components, b.components);
    other_footprints_kept(&new, name);

    let mut extra = b.pads[0].clone();
    extra.number = "34".into();
    extra.position = Point::from_mm(5.0, 5.0);
    b.pads.remove(4);
    b.pads.push(extra);
    b.components[0].footprint = "SQFP-32 with a name that is too long".into();
    let text = "Changed";
    for key in ["Description", "description"] {
        b.components[0].properties.insert(key.into(), text.into());
    }
    let new = update_footprint(FOOTPRINTS, name, &b).unwrap().bytes;
    let back = footprint(&new, "SQFP-32 with a name that is too long");
    assert_eq!(back.pads, b.pads);
    assert_eq!(back.components, b.components);
    assert_eq!(footprints(&new).len(), footprints(FOOTPRINTS).len());
}

/// AT-PCB-7.5: `ViaStructures` of a footprint names records by their place among all of them.
#[test]
fn via_types_stay_with_their_via_when_a_pad_goes() {
    use std::io::{Cursor, Read as _, Write as _};
    let name = "SQFP50P800X800X300_HS-33T300X300";
    let links = |records: &[u32]| {
        let mut out = (records.len() as u32).to_le_bytes().to_vec();
        for record in records {
            let text = format!("|PRIMITIVEINDEX={record}|VIASTRUCTUREINDEX=0\0");
            out.extend((text.len() as u32).to_le_bytes());
            out.extend(text.bytes());
        }
        out
    };
    let open = |bytes: &[u8]| cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    let path = |bytes: &[u8]| {
        let file = open(bytes);
        let mut storages = file.read_root_storage();
        let storage = storages.find(|e| e.name().starts_with("SQFP")).unwrap();
        format!("/{}/ViaStructures", storage.name())
    };
    let mut library = open(FOOTPRINTS);
    let mut stream = library.create_stream(path(FOOTPRINTS)).unwrap();
    stream.write_all(&links(&[0, 34, 40])).unwrap();
    drop(stream);
    let library = library.into_inner().into_inner();

    let mut changed = footprint(&library, name);
    let place = changed.pads.len() - 1;
    changed.pads.remove(place);
    let new = update_footprint(&library, name, &changed).unwrap().bytes;
    let mut read = Vec::new();
    let mut written = open(&new);
    let mut stream = written.open_stream(path(&new)).unwrap();
    stream.read_to_end(&mut read).unwrap();
    // Record 34 was that pad.
    assert_eq!(read, links(&[0, 39]));
}

#[test]
fn the_model_is_replaced_and_leaves_with_its_footprint() {
    let name = "CAPC1608X09L";
    let mut b = footprint(FOOTPRINTS, name);
    b.components[0].models = vec![Model3d {
        source: ModelSource::Embedded {
            name: "cap.step".into(),
            data: b"ISO-10303-21;\nEND-ISO-10303-21;\n".to_vec().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    }];
    let new = update_footprint(FOOTPRINTS, name, &b).unwrap().bytes;
    let back = footprint(&new, name);
    assert_eq!(back.components[0].models, b.components[0].models);
    assert_eq!(back.pads, b.pads);
    assert!(new.len() < FOOTPRINTS.len(), "the old model is gone");
    other_footprints_kept(&new, name);

    let gone = remove_footprint(&new, name).unwrap();
    other_footprints_kept(&gone, name);
    assert_eq!(footprints(&gone).len(), footprints(FOOTPRINTS).len() - 1);
    let same = put_footprint(Some(&gone), &b, &LibraryOptions::default(), false)
        .unwrap()
        .bytes;
    assert_eq!(footprint(&same, name).pads.len(), 2);
}

/// Altium has one description. Which spelling of the key brings it is no loss.
#[test]
fn a_new_description_of_a_symbol_is_written_without_a_warning() {
    let mut after = symbol(SYMBOLS, "Position");
    after.properties.insert("Description".into(), "New".into());
    let done = update_symbol(SYMBOLS, "Position", &after).unwrap();
    assert_eq!(done.item.description(), "New");
    assert!(done.diagnostics.is_empty(), "{:?}", done.diagnostics);
}
