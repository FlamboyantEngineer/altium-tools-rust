//! Items of a library changed in place read back as asked, or the difference is reported.

use std::io::{Cursor, Read as _, Write as _};

use altium_tools::library::{
    LibraryError, put_footprint, put_symbol, remove_footprint, remove_symbol, update_footprint,
    update_symbol,
};
use altium_tools::write::{LibraryOptions, SymbolLibraryOptions, pcblib, schlib};
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component, Drill, Pad, PadKind, PadShape};
use ecad_model::geometry::{Color, Fill, Point, Shape, Size, Stroke};
use ecad_model::layer::{Layer, LayerSpan};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol, UnitBody};

const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");
const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const MM: i64 = 1_000_000;
const MIL: i64 = 25_400;

fn messages(w: &[Diagnostic]) -> Vec<&str> {
    w.iter().map(|d| &d.message[..]).collect()
}

fn reports(w: &[Diagnostic], wanted: &[&str]) {
    let got = messages(w);
    assert_eq!(got.len(), wanted.len(), "{got:?}");
    for text in wanted {
        assert!(got.iter().any(|m| m.contains(text)), "{text}: {got:?}");
    }
}

fn footprint(bytes: &[u8], name: &str) -> Board {
    let read = read_pcblib("", bytes).unwrap();
    let mut all = read.footprints.into_iter();
    all.find(|b| b.components[0].footprint == name).unwrap()
}

fn symbol(bytes: &[u8], name: &str) -> SchSymbol {
    let read = read_schlib("", bytes).unwrap();
    let mut all = read.symbols.into_iter();
    all.find(|s| s.lib_id == name).unwrap()
}

fn stream(bytes: &[u8], path: &str) -> Vec<u8> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut out = Vec::new();
    let mut stream = file.open_stream(path).unwrap();
    stream.read_to_end(&mut out).unwrap();
    out
}

fn with_stream(bytes: &[u8], path: &str, data: &[u8]) -> Vec<u8> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    file.create_stream(path).unwrap().write_all(data).unwrap();
    file.into_inner().into_inner()
}

fn block(data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(data);
    out
}

fn record(text: &str) -> Vec<u8> {
    block(format!("{text}\0").as_bytes())
}

fn new_symbols(symbols: &[SchSymbol]) -> Vec<u8> {
    schlib(symbols, &SymbolLibraryOptions::default()).bytes
}

fn pin(number: &str, y: i64) -> Pin {
    Pin {
        number: number.into(),
        name: format!("N{number}"),
        position: Point::new(0, y * 100 * MIL),
        length: 100 * MIL,
        show_name: true,
        show_number: true,
        name_offset: 50 * MIL,
        ..Pin::default()
    }
}

fn new_symbol(name: &str) -> SchSymbol {
    SchSymbol {
        lib_id: name.into(),
        designator: "U?".into(),
        value: "V".into(),
        unit: 1,
        pins: vec![pin("1", 0), pin("2", 1)],
        ..SchSymbol::default()
    }
}

fn hole() -> Drill {
    Drill {
        diameter: MM / 2,
        plated: true,
        ..Drill::default()
    }
}

// ---------------------------------------------------------------- pads

/// AT-WR-5.7: a surface pad saved by Altium is marked as not plated.
#[test]
fn a_surface_pad_becomes_a_plated_through_pad_and_back() {
    let name = "Four pads";
    let before = footprint(FOOTPRINTS, name);
    let mut after = before.clone();
    after.pads[0] = Pad {
        kind: PadKind::ThroughHole,
        copper: Some(LayerSpan::THROUGH),
        drill: Some(hole()),
        mask: [true, true],
        paste: [false, false],
        ..after.pads[0].clone()
    };
    let w = update_footprint(FOOTPRINTS, name, &after).unwrap();
    reports(&w.diagnostics, &[]);
    let got = footprint(&w.bytes, name);
    assert_eq!(got.pads[0].kind, PadKind::ThroughHole);
    assert_eq!(got.pads[0].drill, after.pads[0].drill);
    assert_eq!(got.pads[1..], before.pads[1..]);
    let back = update_footprint(&w.bytes, name, &before).unwrap();
    reports(&back.diagnostics, &[]);
    assert_eq!(footprint(&back.bytes, name).pads, before.pads);
}

/// AT-WR-5.7: these pads have the default modes.
#[test]
fn margins_of_a_pad_with_the_default_mode_change() {
    let name = "Single Pad (1,0)";
    let mut after = footprint(FOOTPRINTS, name);
    after.pads[0].mask_margin = Some(25_400);
    let w = update_footprint(FOOTPRINTS, name, &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(footprint(&w.bytes, name).pads, after.pads);
    after.pads[0].paste_margin = Some(-50_800);
    let w = update_footprint(FOOTPRINTS, name, &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(footprint(&w.bytes, name).pads, after.pads);
}

/// Where the geometry block and the size-and-shape block of the only pad of footprint `A`
/// start in its data.
fn pad_blocks(data: &[u8]) -> [usize; 2] {
    let len = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    let mut at = 4 + len(0) + 1;
    for _ in 0..4 {
        at += 4 + len(at);
    }
    [at + 4, at + 4 + len(at) + 4]
}

/// A library with one pad of 2 x 1 mm at 1.5 mm, whose copper is 0.5 mm right of the pad's own
/// place.
fn offset_pad(change: impl Fn(&mut [u8], [usize; 2])) -> Vec<u8> {
    let pad = Pad {
        component: Some(0),
        number: "1".into(),
        kind: PadKind::ThroughHole,
        position: Point::from_mm(1.5, 0.0),
        shape: PadShape::Rect,
        size: Size::new(2 * MM, MM),
        copper: Some(LayerSpan::THROUGH),
        mask: [true, true],
        drill: Some(Drill {
            offset: Point::from_mm(-0.5, 0.0),
            ..hole()
        }),
        ..Pad::default()
    };
    let board = Board {
        components: vec![Component {
            footprint: "A".into(),
            ..Component::default()
        }],
        pads: vec![pad],
        ..Board::default()
    };
    let bytes = pcblib(&[board], &LibraryOptions::default()).bytes;
    let mut data = stream(&bytes, "/A/Data");
    let at = pad_blocks(&data);
    change(&mut data, at);
    with_stream(&bytes, "/A/Data", &data)
}

/// Something done to a pad.
type Change<'a> = &'a dyn Fn(&mut Pad);

/// AT-WR-5.7: Altium allows an offset without a hole, which the model has no place for.
#[test]
fn a_surface_pad_with_an_offset_goes_where_it_should() {
    for bottom in [false, true] {
        let library = offset_pad(|data, [geometry, _]| {
            data[geometry] = if bottom { 32 } else { 1 };
            data[geometry + 45..geometry + 49].fill(0);
        });
        let before = footprint(&library, "A");
        assert_eq!(before.pads[0].position, Point::from_mm(1.5, 0.0));
        assert!(before.pads[0].drill.is_none());
        let changes: [Change; 6] = [
            &|p| p.position.y += MM,
            &|p| p.position.x += MM,
            &|p| p.rotation = 90.0,
            &|p| (p.rotation, p.position.x) = (33.3, 7 * MM),
            &|p| p.size.width = 3 * MM,
            &|p| {
                p.kind = PadKind::ThroughHole;
                p.copper = Some(LayerSpan::THROUGH);
                p.drill = Some(hole());
                (p.mask, p.paste) = ([true, true], [false, false]);
            },
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut after = before.clone();
            change(&mut after.pads[0]);
            let w = update_footprint(&library, "A", &after).unwrap();
            reports(&w.diagnostics, &[]);
            let (got, want) = (&footprint(&w.bytes, "A").pads[0], &after.pads[0]);
            let off = got.position - want.position;
            assert!(off.x.abs() + off.y.abs() < 6, "{i}: {:?}", got.position);
            assert_eq!((got.kind, got.size), (want.kind, want.size), "{i}");
            assert_eq!(got.rotation, want.rotation, "{i}");
            assert_eq!(got.drill, want.drill, "{i}");
        }
    }
}

/// AT-WR-5.7: a square hole reads as a round one.
#[test]
fn a_square_hole_stays_square_when_it_grows() {
    let library = offset_pad(|data, [_, stack]| data[stack + 262] = 1);
    let shape = |bytes: &[u8]| {
        let data = stream(bytes, "/A/Data");
        data[pad_blocks(&data)[1] + 262]
    };
    let mut after = footprint(&library, "A");
    after.pads[0].drill.as_mut().unwrap().diameter = 600_000;
    let w = update_footprint(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(footprint(&w.bytes, "A").pads, after.pads);
    assert_eq!(shape(&w.bytes), 1);
    after.pads[0].drill.as_mut().unwrap().slot_length = Some(MM);
    let w = update_footprint(&library, "A", &after).unwrap();
    assert_eq!(footprint(&w.bytes, "A").pads, after.pads);
    assert_eq!(shape(&w.bytes), 2);
}

/// AT-WR-5.7: other flags of the pad stay.
#[test]
fn a_tented_pad_keeps_its_other_flags() {
    let library = offset_pad(|data, [geometry, _]| data[geometry + 1] = 0x08);
    let mut after = footprint(&library, "A");
    after.pads[0].mask = [false, true];
    let w = update_footprint(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(footprint(&w.bytes, "A").pads, after.pads);
    let data = stream(&w.bytes, "/A/Data");
    assert_eq!(data[pad_blocks(&data)[0] + 1], 0x28);
}

/// AT-WR-5.7: every change of every pad of the samples reads back, or is reported or refused.
#[test]
fn pads_read_back_as_asked() {
    let changes: [(&str, Change); 14] = [
        ("place", &|p| p.position.x += 123_456),
        ("turn", &|p| p.rotation = 33.3),
        ("size", &|p| p.size = Size::new(MM, 2 * MM)),
        ("round", &|p| p.shape = PadShape::Oval),
        ("circle", &|p| {
            (p.shape, p.size) = (PadShape::Circle, Size::new(MM, MM));
        }),
        ("octagon", &|p| p.shape = PadShape::Octagon),
        ("corners", &|p| {
            p.shape = PadShape::RoundRect {
                corner_radius: 77_777,
            };
        }),
        ("number", &|p| p.number = "é|1".into()),
        ("mask", &|p| p.mask_margin = Some(12_700)),
        ("no mask", &|p| p.mask = [false, false]),
        ("paste", &|p| p.paste_margin = Some(-12_700)),
        ("no paste", &|p| p.paste = [false, false]),
        ("hole", &|p| {
            if let Some(d) = &mut p.drill {
                d.diameter = 300_000;
                d.offset = Point::new(100_000, 50_000);
            }
        }),
        ("side", &|p| {
            if p.kind == PadKind::Smd {
                let bottom = Layer::BOTTOM_COPPER;
                p.copper = Some(LayerSpan {
                    from: bottom,
                    to: bottom,
                });
                p.mask.swap(0, 1);
                p.paste.swap(0, 1);
            }
        }),
    ];
    let mut checked = 0;
    for before in read_pcblib("", FOOTPRINTS).unwrap().footprints {
        let name = &before.components[0].footprint;
        for i in 0..before.pads.len().min(2) {
            for (what, change) in changes {
                let mut after = before.clone();
                change(&mut after.pads[i]);
                let Ok(w) = update_footprint(FOOTPRINTS, name, &after) else {
                    assert!(!before.pads[i].layer_overrides.is_empty(), "{name} {what}");
                    continue;
                };
                reports(&w.diagnostics, &[]);
                let got = footprint(&w.bytes, name);
                assert_eq!(got.pads.len(), after.pads.len());
                let (got, want) = (&got.pads[i], &after.pads[i]);
                assert_eq!(got.number, want.number, "{name} {what}");
                assert_eq!(
                    (got.mask, got.paste),
                    (want.mask, want.paste),
                    "{name} {what}"
                );
                let off = got.position - want.position;
                assert!(off.x.abs() + off.y.abs() < 6, "{name} {what}: {off:?}");
                checked += 1;
            }
        }
    }
    assert!(checked > 100, "{checked}");
}

// ---------------------------------------------------------------- drawings and pins

fn rect(x: i64, width: i64) -> SchGraphic {
    SchGraphic {
        shape: Shape::Rect {
            min: Point::new(x * 100 * MIL, 0),
            max: Point::new((x + width) * 100 * MIL, 100 * MIL),
            corner_radius: 0,
        },
        stroke: Stroke::default(),
        fill: Fill::None,
    }
}

/// AT-WR-3.3: the 51st point starts the extra coordinates, including their fractions.
#[test]
fn long_polylines_keep_the_native_vertex_split() {
    let mut s = new_symbol("A");
    let points = (1..=50)
        .map(|x| Point::new(x * 10 * MIL, 10 * MIL))
        .collect();
    s.graphics.push(SchGraphic {
        shape: Shape::Polyline { points },
        stroke: Stroke::default(),
        fill: Fill::None,
    });
    let library = new_symbols(&[s]);
    assert_eq!(count(&library, "|LocationCount=50|"), 1);
    assert_eq!(count(&library, "|X50=50|Y50=1|"), 1);
    assert_eq!(count(&library, "|ExtraLocationCount="), 0);

    let mut after = symbol(&library, "A");
    let Shape::Polyline { points } = &mut after.graphics[0].shape else {
        panic!("expected a polyline");
    };
    points.push(Point::new(515 * MIL, -5 * MIL / 2));
    let edited = update_symbol(&library, "A", &after).unwrap();
    for bytes in [edited.bytes, new_symbols(std::slice::from_ref(&after))] {
        let extra = "|X50=50|Y50=1|ExtraLocationCount=1|EX51=51|EX51_Frac=50000|EY51_Frac=-25000|";
        assert_eq!(count(&bytes, "|LocationCount=50|"), 1);
        assert_eq!(count(&bytes, extra), 1);
        assert_eq!(count(&bytes, "|X51="), 0);
        assert_eq!(symbol(&bytes, "A").graphics, after.graphics);
    }
}

/// AT-WR-5.2
#[test]
fn rectangles_that_change_places_stay_apart() {
    let library = |graphics: Vec<SchGraphic>| {
        let mut s = new_symbol("A");
        s.graphics = graphics;
        new_symbols(&[s])
    };
    for (old, new) in [
        // A shift by one place, a swap, and one of two at one place.
        (vec![rect(0, 1), rect(2, 1)], vec![rect(2, 1), rect(4, 1)]),
        (vec![rect(0, 1), rect(2, 1)], vec![rect(2, 1), rect(0, 1)]),
        (vec![rect(0, 1), rect(0, 1)], vec![rect(0, 1), rect(4, 1)]),
        (vec![rect(0, 1), rect(0, 1)], vec![rect(4, 1), rect(0, 1)]),
        // One without a width that gets one.
        (vec![rect(0, 0)], vec![rect(0, 3)]),
    ] {
        let library = library(old);
        let mut after = symbol(&library, "A");
        for (g, new) in after.graphics.iter_mut().zip(&new) {
            g.shape = new.shape.clone();
        }
        let w = update_symbol(&library, "A", &after).unwrap();
        reports(&w.diagnostics, &[]);
        assert_eq!(symbol(&w.bytes, "A").graphics, after.graphics);
    }
}

/// AT-WR-5.4: a drawing without a part is on all of them.
#[test]
fn a_shared_rectangle_of_two_parts_is_refused() {
    let mut s = new_symbol("A");
    s.graphics = vec![rect(0, 1)];
    s.other_units = vec![UnitBody {
        unit: 2,
        graphics: Vec::new(),
        pins: vec![pin("3", 3)],
    }];
    let library = new_symbols(&[s]);
    let data = String::from_utf8_lossy(&stream(&library, "/A/Data")).into_owned();
    assert!(data.contains("|RECORD=14|"), "{data}");
    let mut bytes = stream(&library, "/A/Data");
    let at = bytes.windows(10).position(|w| w == b"|RECORD=14").unwrap();
    let key = b"OwnerPartId=1";
    let part = bytes[at..].windows(13).position(|w| w == key).unwrap();
    bytes[at + part + 12] = b'0';
    let library = with_stream(&library, "/A/Data", &bytes);
    let mut after = symbol(&library, "A");
    assert_eq!(after.other_units[0].graphics.len(), 1);
    after.graphics[0].shape = rect(4, 1).shape;
    let refused = update_symbol(&library, "A", &after);
    assert!(matches!(refused, Err(LibraryError::Unsupported(_))));
}

/// AT-WR-5.5: only what is written can be rounded.
#[test]
fn a_colour_change_does_not_round_a_pin() {
    let mut after = symbol(SYMBOLS, "Position");
    let odd = |p: &Pin| p.position.x % 254_000 != 0;
    let i = after.pins.iter().position(odd).unwrap();
    after.pins[i].color = Some(Color::rgb(1, 2, 3));
    let w = update_symbol(SYMBOLS, "Position", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "Position").pins, after.pins);
}

/// AT-WR-5.5: a pin that has no room or angle.
#[test]
fn pins_that_do_not_fit_are_reported() {
    let library = new_symbols(&[new_symbol("A")]);
    let mut after = symbol(&library, "A");
    after.pins[0].position.y = 40_000 * 254_000;
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &["1 pin(s) moved to 8.3 m"]);
    let mut after = symbol(&library, "A");
    after.pins[0].direction = 45.0;
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &["1 angle(s) between quarter turns"]);
}

// ---------------------------------------------------------------- names and texts

/// AT-WR-5.8
#[test]
fn a_colon_stays_in_the_name_of_a_symbol_without_a_designator() {
    let library = new_symbols(&[new_symbol("LM358X")]);
    let text = "|RECORD=1|LibReference=TI:LM358|PartCount=2|CurrentPartId=1|OwnerPartId=-1";
    let library = with_stream(&library, "/LM358X/Data", &record(text));
    let mut after = symbol(&library, "TI:LM358");
    let w = update_symbol(&library, "TI:LM358", &after).unwrap();
    reports(&w.diagnostics, &[]);
    symbol(&w.bytes, "TI:LM358");
    after.lib_id = "TI:LM324".into();
    after.footprint = Some("TI:SO14".into());
    let w = update_symbol(&library, "TI:LM358", &after).unwrap();
    reports(&w.diagnostics, &[]);
    let got = symbol(&w.bytes, "TI:LM324");
    assert_eq!(got.footprint.as_deref(), Some("TI:SO14"));

    // A symbol of another tool still loses its library's name.
    let library = new_symbols(&[new_symbol("R")]);
    let mut other = new_symbol("Device:R2");
    other.value = "10k".into();
    let w = update_symbol(&library, "R", &other).unwrap();
    symbol(&w.bytes, "R2");

    // What only this crate's reader makes is a proof too.
    let mut s = new_symbol("TI:LM358");
    s.properties.insert("DESIGNITEMID".into(), "X".into());
    let w = put_symbol(Some(&library), &s, false).unwrap();
    symbol(&w.bytes, "TI:LM358");
}

/// AT-WR-5.8: the reader calls a symbol without a name like its storage.
#[test]
fn a_symbol_without_a_name_in_its_record_is_found() {
    let library = new_symbols(&[new_symbol("A"), new_symbol("B")]);
    let text = record("|RECORD=1|PartCount=2|CurrentPartId=1");
    let library = with_stream(&library, "/A/Data", &text);
    let mut after = symbol(&library, "A");
    let w = update_symbol(&library, "A", &after).unwrap();
    symbol(&w.bytes, "A");
    after.lib_id = "C".into();
    let w = update_symbol(&library, "A", &after).unwrap();
    symbol(&w.bytes, "C");
    let taken = put_symbol(Some(&library), &new_symbol("A"), false).unwrap_err();
    assert_eq!(taken, LibraryError::Exists("A".into()));
    let left = remove_symbol(&library, "A").unwrap();
    assert_eq!(read_schlib("", &left).unwrap().symbols.len(), 1);
}

/// AT-WR-5.8
#[test]
fn a_new_name_that_changes_is_reported() {
    let library = new_symbols(&[new_symbol("A")]);
    let mut after = symbol(&library, "A");
    after.lib_id = "a|b".into();
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &["in the name"]);
    symbol(&w.bytes, "a b");
    after.lib_id = String::new();
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &["without a name"]);
    symbol(&w.bytes, "Unnamed");
    let mut after = symbol(&library, "A");
    after.value = "1\n2".into();
    after.pins[0].hidden = true;
    after.pins[0].hidden_net = Some("GND|x".into());
    let w = update_symbol(&library, "A", &after).unwrap();
    // The line break is lost, but the hidden net is an escaped Text property.
    reports(&w.diagnostics, &["1 bar(s), line breaks"]);
    let read = symbol(&w.bytes, "A");
    assert_eq!(read.value, "1 2");
    assert_eq!(read.pins[0].hidden_net.as_deref(), Some("GND|x"));
}

/// AT-WR-5.2: Comment and its source have the same displayed text but different stored text.
#[test]
fn a_value_edit_keeps_the_link_to_its_parameter() {
    let mut s = new_symbol("A");
    s.value = "=Part Number".into();
    s.properties.insert("Part Number".into(), "=code".into());
    s.properties.insert("Code".into(), "100k".into());
    let library = new_symbols(&[s]);
    let mut after = symbol(&library, "A");
    assert_eq!(after.value, "100k");
    for mirrored in [false, true] {
        after.value = "47k".into();
        if mirrored {
            for name in ["Comment", "Part Number", "Code"] {
                after.properties.insert(name.into(), "47k".into());
            }
        }
        let w = update_symbol(&library, "A", &after).unwrap();
        reports(&w.diagnostics, &[]);
        assert_eq!(count(&w.bytes, "|Text==Part Number|Name=Comment|"), 1);
        assert_eq!(count(&w.bytes, "|Text==code|Name=Part Number|"), 1);
        assert_eq!(count(&w.bytes, "|Text=47k|Name=Code|"), 1);
        let mut next = symbol(&w.bytes, "A");
        assert_eq!(next.value, "47k");
        next.properties.insert("Code".into(), "22k".into());
        let w = update_symbol(&w.bytes, "A", &next).unwrap();
        assert_eq!(symbol(&w.bytes, "A").value, "22k");
    }
}

#[test]
fn a_value_edit_leaves_locked_sources_and_formula_inputs_alone() {
    let base = new_symbols(&[new_symbol("A")]);
    for (expression, lock) in [("=Code", 2), ("=Code", 3), ("=Code+' units'", 0)] {
        let source = format!("|RECORD=41|Name=Code|Text=10|ReadOnlyState={lock}");
        let data = [
            record("|RECORD=1|LibReference=A|PartCount=2|CurrentPartId=1"),
            record(&format!("|RECORD=41|Name=Comment|Text={expression}")),
            record(&source),
        ]
        .concat();
        let library = with_stream(&base, "/A/Data", &data);
        let mut after = symbol(&library, "A");
        after.value = "replacement".into();
        let w = update_symbol(&library, "A", &after).unwrap();
        assert_eq!(count(&w.bytes, &source), 1);
        assert_eq!(symbol(&w.bytes, "A").value, "replacement");
    }
}

#[test]
fn a_value_edit_does_not_guess_between_parameter_sources() {
    let mut s = new_symbol("A");
    s.value = "=Code".into();
    s.properties.insert("Code".into(), "part".into());
    s.properties.insert("code".into(), "other".into());
    let library = new_symbols(&[s]);
    let mut after = symbol(&library, "A");
    after.value = "label".into();
    let w = update_symbol(&library, "A", &after).unwrap();
    let got = symbol(&w.bytes, "A");
    assert_eq!(got.value, "label");
    assert_eq!(got.properties["Code"], "part");
    assert_eq!(got.properties["code"], "other");
}

#[test]
fn a_value_edit_leaves_explicit_source_changes_and_cycles_alone() {
    for text in ["part", "=Comment"] {
        let mut s = new_symbol("A");
        s.value = "=Code".into();
        s.properties.insert("Code".into(), text.into());
        let library = new_symbols(&[s]);
        let mut after = symbol(&library, "A");
        after.value = "label".into();
        let source = if text == "part" {
            after.properties.insert("Code".into(), "other".into());
            "other"
        } else {
            text
        };
        let w = update_symbol(&library, "A", &after).unwrap();
        assert_eq!(symbol(&w.bytes, "A").value, "label");
        assert_eq!(count(&w.bytes, &format!("|Text={source}|Name=Code|")), 1);
    }
}

/// AT-WR-5.9
#[test]
fn parameters_that_differ_in_case_are_told_apart() {
    let mut s = new_symbol("A");
    for (key, value) in [("MPN", "one"), ("mpn", "two"), ("Datasheet", "http://x")] {
        s.properties.insert(key.into(), value.into());
    }
    let library = new_symbols(&[s]);
    let before = symbol(&library, "A");
    let mut after = before.clone();
    after.properties.insert("mpn".into(), "new".into());
    after.properties.insert("Mpn".into(), "third".into());
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "A").properties, after.properties);
    let mut after = before.clone();
    after.properties.remove("mpn");
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "A").properties, after.properties);
    // The reader's copy still reaches the parameter it came from.
    let mut after = before;
    after
        .properties
        .insert("datasheet".into(), "http://y".into());
    let w = update_symbol(&library, "A", &after).unwrap();
    let got = symbol(&w.bytes, "A").properties;
    assert_eq!(
        (&got["Datasheet"][..], &got["datasheet"][..]),
        ("http://y", "http://y")
    );

    // Two of one name: the reader gives the last one's value.
    let mut data = stream(&library, "/A/Data");
    data.extend(record("|RECORD=41|OwnerPartId=-1|Text=last|Name=MPN"));
    let library = with_stream(&library, "/A/Data", &data);
    let before = symbol(&library, "A");
    assert_eq!(before.properties["MPN"], "last");
    let mut after = before;
    after.properties.insert("MPN".into(), "new".into());
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "A").properties["MPN"], "new");
    after.properties.remove("MPN");
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert!(!symbol(&w.bytes, "A").properties.contains_key("MPN"));
}

/// AT-WR-5.5: what has no record to go to does not vanish without a word.
#[test]
fn a_designator_without_a_record_is_reported() {
    let library = new_symbols(&[new_symbol("A")]);
    let text = record("|RECORD=1|LibReference=A|PartCount=2|CurrentPartId=1");
    let library = with_stream(&library, "/A/Data", &text);
    let mut after = symbol(&library, "A");
    after.designator = "U?".into();
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(
        &w.diagnostics,
        &["designator change(s) that read back differently"],
    );
}

// ---------------------------------------------------------------- footprints of a symbol

/// A symbol with the current footprint FP1 and another one, FP2.
fn two_footprints() -> Vec<u8> {
    let mut s = new_symbol("A");
    s.footprint = Some("FP1".into());
    s.pins[0].pad_numbers = vec!["7".into()];
    let library = new_symbols(&[s]);
    let mut data = stream(&library, "/A/Data");
    let (mut at, mut n, mut list) = (0, 0, 0);
    while at < data.len() {
        let head = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let len = (head & 0x00FF_FFFF) as usize;
        if data[at + 4..].starts_with(b"|RECORD=44") {
            list = n;
        }
        at += 4 + len;
        n += 1;
    }
    data.extend(record(&format!(
        "|RECORD=45|OwnerIndex={list}|IndexInSheet=-1|ModelName=FP2|ModelType=PCBLIB"
    )));
    with_stream(&library, "/A/Data", &data)
}

fn count(bytes: &[u8], text: &str) -> usize {
    let data = stream(bytes, "/A/Data");
    String::from_utf8_lossy(&data).matches(text).count()
}

/// AT-WR-5.10
#[test]
fn one_of_two_footprints_goes_or_becomes_current() {
    let library = two_footprints();
    let before = symbol(&library, "A");
    assert_eq!(before.footprint.as_deref(), Some("FP1"));
    let mut after = before.clone();
    after.footprint = None;
    let w = update_symbol(&library, "A", &after).unwrap();
    assert!(
        messages(&w.diagnostics)
            .iter()
            .any(|m| m.contains("1 removal(s) of the symbol's other footprints")),
        "{:?}",
        messages(&w.diagnostics)
    );
    assert_eq!(count(&w.bytes, "ModelName=FP1"), 0);

    let mut after = before.clone();
    after.footprint = Some("FP2".into());
    after.pins[1].pad_numbers = vec!["8".into(), "9".into()];
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    let got = symbol(&w.bytes, "A");
    assert_eq!((&got.footprint, &got.pins), (&after.footprint, &after.pins));
    for name in ["ModelName=FP1", "ModelName=FP2", "IsCurrent=T"] {
        assert_eq!(count(&w.bytes, name), 1, "{name}");
    }
    // And back, where the first one still has its map.
    let w = update_symbol(&w.bytes, "A", &before).unwrap();
    reports(&w.diagnostics, &[]);
    let got = symbol(&w.bytes, "A");
    assert_eq!(
        (&got.footprint, &got.pins),
        (&before.footprint, &before.pins)
    );
    // A name that no model has renames the current one.
    let mut after = before;
    after.footprint = Some("FP3".into());
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "A").footprint, after.footprint);
    assert_eq!(count(&w.bytes, "ModelName=FP1"), 0);
}

/// AT-WR-3.7
#[test]
fn other_pads_of_a_second_pin_of_a_number_are_reported() {
    let mut s = new_symbol("A");
    s.pins[1].number = "1".into();
    s.footprint = Some("F".into());
    let library = new_symbols(&[s]);
    let mut after = symbol(&library, "A");
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    after.pins[1].pad_numbers = vec!["7".into(), "8".into()];
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(
        &w.diagnostics,
        &["1 pad map(s) of pins that share a number"],
    );
}

/// AT-WR-5.2: the work grows with the pins, not with their square.
#[test]
fn the_map_of_a_large_part_changes_in_linear_time() {
    let mut s = new_symbol("B");
    s.footprint = Some("B".into());
    s.pins = (0..4_000)
        .map(|i| Pin {
            pad_numbers: vec![format!("A{i}")],
            ..pin(&i.to_string(), i)
        })
        .collect();
    let library = new_symbols(&[s]);
    let mut after = symbol(&library, "B");
    after.pins[0].pad_numbers = vec!["Z9".into()];
    let started = std::time::Instant::now();
    let w = update_symbol(&library, "B", &after).unwrap();
    // The same with every other pin gone.
    let mut fewer = after.clone();
    let mut keep = [true, false].into_iter().cycle();
    fewer.pins.retain(|_| keep.next().unwrap());
    let half = update_symbol(&library, "B", &fewer).unwrap();
    let elapsed = started.elapsed();
    reports(&w.diagnostics, &[]);
    reports(&half.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "B").pins, after.pins);
    assert_eq!(symbol(&half.bytes, "B").pins, fewer.pins);
    // One change took over 100 s before in a debug build.
    assert!(elapsed.as_secs() < 40, "{elapsed:?}");
}

// ---------------------------------------------------------------- lists and damage

/// AT-WR-3.6, AT-WR-4.2: Altium separates the UTF-8 spelling from its ANSI twin with three pipes.
#[test]
fn unicode_pairs_survive_symbol_and_header_edits() {
    let mut b = new_symbol("B");
    b.properties
        .insert("COMPONENTDESCRIPTION".into(), "155\u{b0}C".into());
    b.value = "1\u{3a9}".into();
    let library = new_symbols(&[new_symbol("A"), b]);
    let contains = |bytes: &[u8], pair: &[u8]| bytes.windows(pair.len()).any(|s| s == pair);
    let header = b"|%UTF8%CompDescr1=155\xc2\xb0C|||CompDescr1=155\xb0C|";
    assert!(contains(&stream(&library, "/FileHeader"), header));
    assert!(contains(
        &stream(&library, "/B/Data"),
        b"|%UTF8%Text=1\xce\xa9|||Text=1?|"
    ));

    // An edit to another symbol rewrites the header. Removal also renumbers both keys.
    let added = put_symbol(Some(&library), &new_symbol("C"), false).unwrap();
    assert!(contains(&stream(&added.bytes, "/FileHeader"), header));
    let left = remove_symbol(&added.bytes, "A").unwrap();
    assert!(contains(
        &stream(&left, "/FileHeader"),
        b"|%UTF8%CompDescr0=155\xc2\xb0C|||CompDescr0=155\xb0C|"
    ));

    let mut b = symbol(&left, "B");
    b.value = "2\u{3a9}".into();
    let changed = update_symbol(&left, "B", &b).unwrap();
    let data = stream(&changed.bytes, "/B/Data");
    assert!(contains(&data, b"|%UTF8%Text=2\xce\xa9|||Text=2?|"));
    assert!(!contains(&data, b"1\xce\xa9"));
    assert_eq!(symbol(&changed.bytes, "B").value, b.value);
}

/// AT-WR-4.2: the list behind the header spells names in Windows-1252.
#[test]
fn the_names_behind_the_header_follow() {
    let library = new_symbols(&[new_symbol("A"), new_symbol("B")]);
    let mut header = stream(&library, "/FileHeader");
    header.extend(2_u32.to_le_bytes());
    for name in [b"\x01A", b"\x01B"] {
        header.extend(block(name));
    }
    let library = with_stream(&library, "/FileHeader", &header);
    let names = |bytes: &[u8]| {
        let header = stream(bytes, "/FileHeader");
        let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let rest = &header[4 + len..];
        let count = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let mut at = 4;
        let mut out = Vec::new();
        while at < rest.len() {
            let n = u32::from_le_bytes(rest[at..at + 4].try_into().unwrap()) as usize;
            out.push(String::from_utf8_lossy(&rest[at + 5..at + 4 + n]).into_owned());
            at += 4 + n;
        }
        assert_eq!(count, out.len());
        out
    };
    // Both are spelled `?1` there.
    let mut library = library;
    for name in ["\u{3a9}1", "\u{3b1}1"] {
        library = put_symbol(Some(&library), &new_symbol(name), false)
            .unwrap()
            .bytes;
    }
    assert_eq!(names(&library), ["A", "B", "?1", "?1"]);
    let mut after = symbol(&library, "\u{3b1}1");
    after.lib_id = "C".into();
    let w = update_symbol(&library, "\u{3b1}1", &after).unwrap();
    assert_eq!(names(&w.bytes), ["A", "B", "?1", "C"]);
    let left = remove_symbol(&w.bytes, "\u{3a9}1").unwrap();
    assert_eq!(names(&left), ["A", "B", "C"]);
}

/// AT-WR-4.4: what a cut item lost would be saved as if it had never been there.
#[test]
fn a_library_with_a_cut_item_is_refused() {
    let data = stream(SYMBOLS, "/Position/Data");
    let cut = with_stream(SYMBOLS, "/Position/Data", &data[..data.len() - 5]);
    let other = symbol(SYMBOLS, "PinOverrides");
    let refused = Err(LibraryError::WrongFile {
        expected: "Altium symbol library (.SchLib)",
    });
    assert_eq!(
        update_symbol(&cut, "PinOverrides", &other).map(|c| c.bytes),
        refused
    );
    assert_eq!(
        put_symbol(Some(&cut), &other, true).map(|c| c.bytes),
        refused
    );
    assert_eq!(remove_symbol(&cut, "PinOverrides"), refused);

    let data = stream(FOOTPRINTS, "/CAPC1608X09L/Data");
    let cut = &data[..data.len() - 5];
    let cut = with_stream(FOOTPRINTS, "/CAPC1608X09L/Data", cut);
    let other = footprint(FOOTPRINTS, "Four pads");
    let refused = Err(LibraryError::WrongFile {
        expected: "Altium footprint library (.PcbLib)",
    });
    assert_eq!(
        update_footprint(&cut, "Four pads", &other).map(|c| c.bytes),
        refused
    );
    assert_eq!(
        put_footprint(Some(&cut), &other, &LibraryOptions::default(), true).map(|c| c.bytes),
        refused
    );
    assert_eq!(remove_footprint(&cut, "Four pads"), refused);

    // The name of a footprint is in its parameters. Without it the one below would go by its
    // storage, and an edit would change the footprint whose name differs only in case.
    let data = stream(FOOTPRINTS, "/CAPC1608X09L/Parameters");
    let cut = &data[..data.len() - 5];
    let cut = with_stream(FOOTPRINTS, "/CAPC1608X09L/Parameters", cut);
    assert_eq!(
        update_footprint(&cut, "Four pads", &other).map(|c| c.bytes),
        refused
    );
}

fn pin_side_entry(ordinal: u8, data: &[u8]) -> Vec<u8> {
    let key = ordinal.to_string();
    let mut entry = vec![0xD0, key.len() as u8];
    entry.extend(key.as_bytes());
    entry.extend(block(&miniz(data)));
    let mut out = (entry.len() as u32 | 1 << 24).to_le_bytes().to_vec();
    out.extend(entry);
    out
}

fn wide_pin_text(ordinal: u8, text: &str) -> Vec<u8> {
    let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut wide = record("|HEADER=PinWideText|Weight=1");
    wide.extend(pin_side_entry(ordinal, &block(&utf16)));
    wide
}

#[test]
fn a_wide_pin_number_counts_until_the_pin_is_renumbered() {
    let library = new_symbols(&[new_symbol("A")]);
    for keys in [
        "|Desig=\u{3a9}2",
        "|Designator=\u{3a9}2",
        "|Desig=\u{3a9}2|Designator=old",
    ] {
        let text = format!("|Name=\u{3b1}{keys}|Record=41|OwnerIndex=99|Electrical=7");
        let wide = wide_pin_text(1, &text);
        let input = with_stream(&library, "/A/PinWideText", &wide);
        let mut after = symbol(&input, "A");
        let mut expected = symbol(&library, "A");
        expected.pins[1].name = "\u{3b1}".into();
        expected.pins[1].number = "\u{3a9}2".into();
        assert_eq!(after.pins, expected.pins);
        after.pins[1].number = "42".into();
        let edited = update_symbol(&input, "A", &after).unwrap();
        reports(&edited.diagnostics, &[]);
        assert_eq!(symbol(&edited.bytes, "A").pins, after.pins);
    }
}

#[test]
fn removing_a_pin_renumbers_opaque_pin_streams_without_rewriting_the_payload() {
    let library = new_symbols(&[new_symbol("A")]);
    for name in [
        "PinDesc",
        "PinMiscData",
        "PinPackageLength",
        "PinPropagationDelay",
        "PinFunctionData",
        "PinVerticalMarginData",
    ] {
        let path = format!("/A/{name}");
        let header = |count: usize| record(&format!("|HEADER={name}|Weight={count}"));
        let mut side = header(2);
        side.extend(pin_side_entry(0, b"removed"));
        side.extend(pin_side_entry(1, b"kept"));
        let input = with_stream(&library, &path, &side);
        let mut after = symbol(&input, "A");
        after.pins.remove(0);
        let edited = update_symbol(&input, "A", &after).unwrap();
        reports(&edited.diagnostics, &[]);
        let mut expected = header(1);
        expected.extend(pin_side_entry(0, b"kept"));
        assert_eq!(stream(&edited.bytes, &path), expected, "{name}");
    }
}

/// Libraries of older versions keep their pins as text, with long names beside the records.
#[test]
fn an_update_keeps_the_long_names_of_text_pins() {
    let library = new_symbols(&[new_symbol("A")]);
    let long = "\u{dc}n\u{ef}code \u{3a9}";
    let data = [
        record("|RECORD=1|LibReference=A|PartCount=2|CurrentPartId=1|AllPinCount=2"),
        record("|RECORD=2|OwnerPartId=1|PinLength=10|Name=A|Designator=1"),
        record("|RECORD=2|OwnerPartId=1|PinLength=10|Location.Y=10|Name=cut|Designator=2"),
    ]
    .concat();
    let wide = wide_pin_text(1, &format!("|Name={long}"));
    let library = with_stream(&library, "/A/Data", &data);
    let library = with_stream(&library, "/A/PinWideText", &wide);
    let mut after = symbol(&library, "A");
    assert_eq!(after.pins[1].name, long);
    after.value = "new".into();
    let w = update_symbol(&library, "A", &after).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(symbol(&w.bytes, "A").pins, after.pins);
    let data = String::from_utf8_lossy(&stream(&w.bytes, "/A/Data")).into_owned();
    assert!(data.contains("|AllPinCount=2"), "{data}");
}

/// A zlib stream with one stored block.
fn miniz(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01, 0x01];
    let len = data.len() as u16;
    out.extend(len.to_le_bytes());
    out.extend((!len).to_le_bytes());
    out.extend_from_slice(data);
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend((b << 16 | a).to_be_bytes());
    out
}

/// AT-WR-5.6: what stands beside the records stays with a pin that is renumbered and moved, also
/// when the stream has no header.
#[test]
fn a_renumbered_and_moved_pin_keeps_its_looks() {
    let library = new_symbols(&[new_symbol("A")]);
    let mut texts = record("|HEADER=PinTextData|Weight=2");
    let header = texts.len();
    for (ordinal, margin) in [(0, 0_i32), (1, 200_000)] {
        // A name margin and no fonts.
        let own = [&[1][..], &margin.to_le_bytes(), &[0]].concat();
        texts.extend(pin_side_entry(ordinal, &own));
    }
    for texts in [&texts[..], &texts[header..]] {
        let library = with_stream(&library, "/A/PinTextData", texts);
        let mut after = symbol(&library, "A");
        assert_eq!(after.pins[0].name_offset, 0);
        after.pins[0].number = "77".into();
        after.pins[0].position.x += 100 * MIL;
        let w = update_symbol(&library, "A", &after).unwrap();
        reports(&w.diagnostics, &[]);
        assert_eq!(symbol(&w.bytes, "A").pins, after.pins);

        let gone = after.pins.remove(0);
        let w = update_symbol(&library, "A", &after).unwrap();
        reports(&w.diagnostics, &[]);
        let left = symbol(&w.bytes, "A").pins;
        assert_eq!(left, after.pins, "without {}", gone.number);
    }
}

#[test]
fn owners_past_the_records_do_no_harm() {
    let library = new_symbols(&[new_symbol("A")]);
    let data = stream(&library, "/A/Data");
    for owner in [i64::MAX, i64::MIN, -1, 100] {
        let text = format!("|RECORD=41|OwnerIndex={owner}|OwnerPartId=-1|Text=x|Name=N");
        let data = [data.clone(), record(&text)].concat();
        let library = with_stream(&library, "/A/Data", &data);
        let mut after = symbol(&library, "A");
        after.pins[1].number = "77".into();
        after.pins[1].position.x += 100 * MIL;
        after.pins.push(pin("5", 5));
        let w = update_symbol(&library, "A", &after).unwrap();
        let numbers =
            |s: &SchSymbol| -> Vec<String> { s.pins.iter().map(|p| p.number.clone()).collect() };
        let got = symbol(&w.bytes, "A");
        assert_eq!(numbers(&got), numbers(&after), "{owner}");
        assert_eq!(got.pins[..2], after.pins[..2], "{owner}");
    }
}
