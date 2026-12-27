//! Libraries from items that no tool of Altium or KiCad gave: built by hand, or by another reader.

use std::io::{Cursor, Read as _};

use altium_tools::library::{put_footprint, put_symbol, update_footprint, update_symbol};
use altium_tools::write::{LibraryOptions, pcblib};
use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, BoardText, Component, Graphic, Model3d, ModelFormat, ModelSource, Pad, PadShape,
    TextRole, Via, ViaMask,
};
use ecad_model::geometry::{
    Contour, Dash, HAlign, Point, Polygon, Shape, Size, Stroke, Text, TextStyle, VAlign,
};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{Field, FieldRole, Pin, SchGraphic, SchSymbol};

const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");
const MM: i64 = 1_000_000;

fn stream(bytes: &[u8], path: &str) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut out = Vec::new();
    cf.open_stream(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<(&str, u32)> {
    diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.count.unwrap_or(1)))
        .collect()
}

fn field(name: &str, role: FieldRole, text: &str, at: Point) -> Field {
    Field {
        name: name.into(),
        text: Text {
            text: text.into(),
            position: at,
            rotation: 0.0,
            style: TextStyle::default(),
            visible: true,
        },
        role,
        show_name: false,
    }
}

fn symbol(name: &str) -> SchSymbol {
    SchSymbol {
        lib_id: name.into(),
        designator: "R".into(),
        value: "10k".into(),
        unit: 1,
        unit_count: 1,
        graphics: vec![SchGraphic {
            shape: Shape::Rect {
                min: Point::from_mm(-2.54, -2.54),
                max: Point::from_mm(2.54, 2.54),
                corner_radius: 0,
            },
            stroke: Stroke::default(),
            fill: ecad_model::geometry::Fill::None,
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
    b
}

fn step(name: &str) -> Model3d {
    Model3d {
        source: ModelSource::Embedded {
            name: name.into(),
            data: b"ISO-10303-21;".to_vec().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    }
}

/// AT-WR-3.6: the role tells which field is the designator, whatever another tool calls it.
#[test]
fn fields_of_another_tool_keep_their_places() {
    let mut s = symbol("RES");
    let places = [Point::from_mm(1.27, 5.08), Point::from_mm(1.27, -5.08)];
    s.fields = vec![
        field("NAME", FieldRole::Reference, "R", places[0]),
        field("PARTVALUE", FieldRole::Value, "10k", places[1]),
    ];
    for library in [None, Some(SYMBOLS)] {
        let put = put_symbol(library, &s, false).unwrap();
        assert_eq!(put.diagnostics, []);
        let got = put.item.fields.iter();
        let got: Vec<_> = got
            .map(|f| (f.name.as_str(), f.text.position, f.text.visible))
            .collect();
        assert_eq!(
            got,
            [
                ("Designator", places[0], true),
                ("Comment", places[1], true)
            ]
        );
    }
}

/// AT-WR-3.6
#[test]
fn a_symbol_without_fields_shows_designator_and_value_beside_its_body() {
    let put = put_symbol(None, &symbol("RES"), false).unwrap();
    assert_eq!(put.diagnostics, []);
    let place = |name: &str| {
        let field = put.item.fields.iter().find(|f| f.name == name).unwrap();
        assert!(field.text.visible, "{name} is hidden");
        field.text.position.y
    };
    assert!(place("Designator") > 2_540_000);
    assert!(place("Comment") < -2_540_000);
}

/// AT-WR-3.1: only for a symbol of KiCad the part before the colon is known to be a library.
#[test]
fn a_prefix_that_can_be_part_of_the_name_is_not_cut_silently() {
    let put = put_symbol(None, &symbol("LM358:DUAL:A"), false).unwrap();
    assert_eq!(put.item.lib_id, "DUAL:A");
    assert_eq!(codes(&put.diagnostics), [("altium.lib.name-changed", 1)]);
    assert!(put.diagnostics[0].message.contains("LM358:"));

    let mut kicad = symbol("Device:R");
    kicad.fields = vec![field("Reference", FieldRole::Reference, "R", Point::ZERO)];
    let put = put_symbol(None, &kicad, false).unwrap();
    assert_eq!((put.item.lib_id.as_str(), put.diagnostics.len()), ("R", 0));
}

/// AT-WR-3.4
#[test]
fn descriptions_of_pins_are_in_their_records() {
    let mut s = symbol("RES");
    s.pins = vec![Pin {
        number: "1".into(),
        name: "A".into(),
        description: "Anode".into(),
        position: Point::from_mm(-5.08, 0.0),
        length: 2_540_000,
        ..Pin::default()
    }];
    let put = put_symbol(None, &s, false).unwrap();
    let has = |bytes: &[u8], text: &[u8]| {
        let data = stream(bytes, "/RES/Data");
        data.windows(text.len()).any(|w| w == text)
    };
    assert!(has(&put.bytes, b"\x05Anode"));

    let mut after = put.item.clone();
    after.pins[0].description = "Plus".into();
    let changed = update_symbol(&put.bytes, "RES", &after).unwrap();
    assert!(has(&changed.bytes, b"\x04Plus") && !has(&changed.bytes, b"Anode"));
}

/// AT-WR-1.1: a program can tell a missing pad from a dash that became a solid line.
#[test]
fn a_loss_has_a_kind_a_number_and_an_effect() {
    let mut b = footprint("F");
    b.vias.push(Via {
        diameter: MM,
        drill: MM / 2,
        span: LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::Copper(1),
        },
        ..Via::new(Point::ZERO, MM, MM / 2)
    });
    let line = |y: i64| Graphic {
        layer: Layer::Silkscreen(Side::Top),
        shape: Shape::Line {
            start: Point::new(0, y),
            end: Point::new(MM, y),
        },
        stroke: Stroke {
            width: 100_000,
            dash: Dash::Dash,
            ..Stroke::default()
        },
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
        id: None,
    };
    b.graphics = vec![line(0), line(MM)];
    let corners = [(0, 0), (MM, 0), (MM, 2_000), (0, 2_000)];
    b.pads.push(Pad {
        number: "1".into(),
        shape: PadShape::Custom {
            polygons: vec![Polygon {
                outline: Contour::from_points(&corners.map(|(x, y)| Point::new(x, y))),
                holes: Vec::new(),
            }],
        },
        size: Size::new(MM, 2_000),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        component: Some(0),
        ..Pad::default()
    });
    let written = pcblib(&[b], &LibraryOptions::default());
    let mut got = codes(&written.diagnostics);
    got.sort_unstable();
    assert_eq!(
        got,
        [
            ("altium.lib.dash-approximated", 2),
            ("altium.lib.pad-not-written", 1),
            ("altium.lib.via-not-written", 1),
        ]
    );
    assert!(written.diagnostics.iter().all(|d| d.items == ["F"]));
}

/// AT-WR-2.18
#[test]
fn a_via_keeps_its_lands_and_its_mask() {
    let mut b = footprint("F");
    b.vias.push(Via {
        position: Point::from_mm(1.0, 2.0),
        diameter: MM,
        drill: MM / 2,
        span: LayerSpan::THROUGH,
        layer_diameters: vec![(Layer::TOP_COPPER, MM), (Layer::BOTTOM_COPPER, MM * 8 / 10)],
        mask: [
            ViaMask::Open {
                diameter: MM * 12 / 10,
            },
            ViaMask::Covered,
        ],
        ..Via::new(Point::ZERO, MM, MM / 2)
    });
    let put = put_footprint(None, &b, &LibraryOptions::default(), false).unwrap();
    assert_eq!(put.diagnostics, []);
    let [got] = &put.item.vias[..] else {
        panic!("one via expected: {:?}", put.item.vias);
    };
    let near = |a: i64, b: i64| (a - b).abs() < 10;
    assert!(near(got.position.x, MM) && near(got.position.y, 2 * MM));
    assert!(near(got.drill, MM / 2));
    assert!(near(got.diameter_on(Layer::TOP_COPPER).unwrap(), MM));
    let back = got.diameter_on(Layer::BOTTOM_COPPER).unwrap();
    assert!(near(back, MM * 8 / 10), "{back}");
    let [ViaMask::Open { diameter }, ViaMask::Covered] = got.mask else {
        panic!("open above and tented below expected: {:?}", got.mask);
    };
    assert!(near(diameter, MM * 12 / 10), "{diameter}");
}

/// AT-WR-2.19, AT-WR-2.11: fields are no artwork, but artwork is never lost without a word.
#[test]
fn texts_are_written_and_fields_are_no_loss() {
    let text = |text: &str, visible: bool, style: TextStyle| BoardText {
        layer: Layer::Silkscreen(Side::Top),
        text: Text {
            text: text.into(),
            position: Point::from_mm(1.0, 2.0),
            rotation: 90.0,
            style,
            visible,
        },
        role: TextRole::Plain,
        component: Some(0),
        knockout: false,
        frame: None,
        id: None,
    };
    let left = TextStyle {
        height: MM,
        thickness: 150_000,
        h_align: HAlign::Left,
        v_align: VAlign::Bottom,
        ..TextStyle::default()
    };
    let mut b = footprint("F");
    let part = &mut b.components[0];
    part.properties = [("Description".to_owned(), "A diode".to_owned())].into();
    b.texts = vec![
        text("A diode", false, left.clone()),
        text("", false, left.clone()),
        text("+", true, left.clone()),
    ];
    let put = |b: &Board| put_footprint(None, b, &LibraryOptions::default(), false).unwrap();
    let plain = put(&b);
    assert_eq!(plain.diagnostics, []);
    let [got] = &plain.item.texts[..] else {
        panic!("one text expected: {:?}", plain.item.texts);
    };
    assert_eq!((got.layer, got.text.text.as_str()), (b.texts[2].layer, "+"));
    let near = |a: Point, b: Point| (a.x - b.x).abs() < 10 && (a.y - b.y).abs() < 10;
    assert!(near(got.text.position, Point::from_mm(1.0, 2.0)));
    assert!((got.text.rotation - 90.0).abs() < 1e-9);

    b.texts.push(text("Secret", false, left.clone()));
    let hidden = put(&b);
    assert_eq!(
        codes(&hidden.diagnostics),
        [("altium.lib.text-not-written", 1)]
    );

    // One line in the stroke font keeps its middle where it was.
    b.texts = vec![text(
        "+",
        true,
        TextStyle {
            h_align: HAlign::Center,
            v_align: VAlign::Middle,
            ..left
        },
    )];
    let centred = put(&b);
    assert_eq!(centred.diagnostics, []);
    // It runs upwards, so its lower left is to the right of and below the middle.
    let at = centred.item.texts[0].text.position;
    assert!(at.x > MM && at.y < 2 * MM, "{at:?}");
}

/// AT-WR-2.9, AT-WR-5.3
#[test]
fn a_changed_model_name_is_reported_in_place_too() {
    let mut chip = altium_tools::library::read_footprint(FOOTPRINTS, "CAPC1608X09L")
        .unwrap()
        .item;
    chip.components[0].models = vec![step("корпус.step")];
    let new = put_footprint(None, &chip, &LibraryOptions::default(), false).unwrap();
    let changed = update_footprint(FOOTPRINTS, "CAPC1608X09L", &chip).unwrap();
    let wanted = [("altium.lib.model-name-changed", 1)];
    assert_eq!(codes(&new.diagnostics), wanted);
    assert_eq!(codes(&changed.diagnostics), wanted);

    chip.components[0].models = vec![step("body")];
    let changed = update_footprint(FOOTPRINTS, "CAPC1608X09L", &chip).unwrap();
    assert_eq!(codes(&changed.diagnostics), wanted);
}

/// AT-WR-2.9, AT-WR-4.2: a library with a layer plan of its own keeps it.
#[test]
fn a_3d_body_goes_to_the_layer_with_the_assembly_role() {
    // Move the role that the first footprint gives to mechanical 13 to mechanical 2.
    let mut drawn = footprint("Drawn");
    drawn.graphics.push(Graphic {
        layer: Layer::Fabrication(Side::Top),
        shape: Shape::Line {
            start: Point::ZERO,
            end: Point::new(MM, 0),
        },
        stroke: Stroke {
            width: 100_000,
            ..Stroke::default()
        },
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
        id: None,
    });
    let library = pcblib(&[drawn], &LibraryOptions::default()).bytes;
    let mut data = stream(&library, "/Library/Data");
    let text = String::from_utf8_lossy(&data).into_owned();
    let id = |n: u32| format!("_LAYERID={}|", 0x0102_0000 + n);
    let row = |n: u32| {
        let at = text.find(&id(n)).unwrap();
        let from = text[..at].rfind('|').unwrap();
        (from, at, text[from + 1..at].to_owned())
    };
    let (_, _, own) = row(13);
    let (_, _, other) = row(2);
    let swap = |data: &mut Vec<u8>, from: &str, to: &str| {
        assert_eq!(from.len(), to.len());
        let at = data.windows(from.len()).position(|w| w == from.as_bytes());
        data.splice(at.unwrap()..at.unwrap() + from.len(), to.bytes());
    };
    // The two ids have as many digits, so the lengths in the file stay.
    swap(
        &mut data,
        &format!("{own}{}", id(13)),
        &format!("{own}{}", id(2)),
    );
    swap(
        &mut data,
        &format!("{other}{}", id(2)),
        &format!("{other}{}", id(13)),
    );
    let mut cf = cfb::CompoundFile::open(Cursor::new(library)).unwrap();
    std::io::Write::write_all(&mut cf.create_stream("/Library/Data").unwrap(), &data).unwrap();
    let library = cf.into_inner().into_inner();

    let mut plain = footprint("Plain");
    plain.components[0].models = vec![step("body.step")];
    let put = put_footprint(Some(&library), &plain, &LibraryOptions::default(), false).unwrap();
    assert_eq!(put.diagnostics, []);
    let mut without = put.item.clone();
    without.components[0].models.clear();
    let bare = update_footprint(&put.bytes, "Plain", &without).unwrap();
    let mut with = bare.item.clone();
    with.components[0].models = vec![step("body.step")];
    let changed = update_footprint(&bare.bytes, "Plain", &with).unwrap();
    for bytes in [put.bytes, changed.bytes] {
        let data = stream(&bytes, "/Plain/Data");
        let name = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        // The kind of the first record, its length, and its layer: mechanical 2.
        let body = &data[4 + name..];
        assert_eq!((body[0], body[5]), (12, 58));
        let text = String::from_utf8_lossy(body);
        assert!(text.contains("V7_LAYER=MECHANICAL2|"), "{text}");
    }
}

/// AT-WR-3.7, AT-WR-5.10
#[test]
fn a_symbol_keeps_the_other_footprints_it_can_have() {
    let mut s = symbol("R");
    s.footprint = Some("Resistor_SMD:R0603".into());
    s.pins.push(Pin {
        number: "1".into(),
        length: 2_540_000,
        pad_numbers: vec!["7".into()],
        ..Pin::default()
    });
    let names = |all: &[&str]| -> Vec<String> { all.iter().map(|&n| n.into()).collect() };
    s.alternate_footprints = names(&["Resistor_SMD:R0402", "R0805", "R0603", "R0805"]);
    let made = put_symbol(None, &s, false).unwrap();
    let ours = |all: &[Diagnostic]| all.iter().filter(|d| d.code.contains("footprint")).count();
    assert_eq!(ours(&made.diagnostics), 0, "{:?}", made.diagnostics);
    assert_eq!(made.item.footprint.as_deref(), Some("R0603"));
    assert_eq!(made.item.alternate_footprints, ["R0402", "R0805"]);
    assert_eq!(made.item.pins[0].pad_numbers, ["7"]);

    let change = |bytes: &[u8], footprint: Option<&str>, others: &[&str]| {
        let mut s = altium_tools::library::read_symbol(bytes, "R").unwrap().item;
        s.footprint = footprint.map(str::to_owned);
        s.alternate_footprints = names(others);
        update_symbol(bytes, "R", &s).unwrap()
    };
    // One goes, one comes, and another is current.
    let new = change(&made.bytes, Some("R0805"), &["R0603", "R1206"]);
    assert_eq!(codes(&new.diagnostics), []);
    assert_eq!(new.item.footprint.as_deref(), Some("R0805"));
    assert_eq!(new.item.alternate_footprints, ["R0603", "R1206"]);
    assert_eq!(new.item.pins[0].pad_numbers, ["7"]);
    // Another order is not made, and told.
    let order = change(&new.bytes, Some("R0805"), &["R1206", "R0603"]);
    assert_eq!(
        codes(&order.diagnostics),
        [("altium.lib.change-approximated", 1)]
    );
    // Without any, and from none.
    let none = change(&new.bytes, None, &[]);
    assert_eq!(codes(&none.diagnostics), []);
    assert_eq!(none.item.footprint, None);
    let again = change(&none.bytes, Some("A"), &["B"]);
    assert_eq!(codes(&again.diagnostics), []);
    assert_eq!(again.item.footprint.as_deref(), Some("A"));
    assert_eq!(again.item.alternate_footprints, ["B"]);

    // Altium takes the only footprint for the current one.
    let alone = [("altium.lib.alternate-footprint-not-written", 1)];
    let lost = change(&none.bytes, None, &["B"]);
    assert_eq!(codes(&lost.diagnostics), alone);
    assert_eq!(lost.item.footprint, None);
    s.pins[0].pad_numbers.clear();
    (s.footprint, s.alternate_footprints) = (None, names(&["B"]));
    let lost = put_symbol(None, &s, false).unwrap();
    assert_eq!(codes(&lost.diagnostics), alone);
    assert_eq!(lost.item.footprint, None);
}
