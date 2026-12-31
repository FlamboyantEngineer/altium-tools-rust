//! What a written or changed library keeps, and that the rest is reported.

mod diagnostics;
mod parts;

use diagnostics::reports;
use parts::MM;

use altium_tools::library::{
    put_footprint, put_symbol, remove_footprint, update_footprint, update_symbol,
};
use altium_tools::write::{LibraryOptions, SymbolLibraryOptions, pcblib, schlib};
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::board::{
    Board, Component, Graphic, KeepOut, Model3d, ModelFormat, ModelSource, PinLength, Track,
    ValueSource, Zone,
};
use ecad_model::geometry::{Color, Contour, Dash, Fill, Point, Polygon, Shape, Stroke, TextStyle};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{
    Field, FieldRole, Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, UnitBody,
};

const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");

const VIAS: KeepOut = KeepOut {
    vias: true,
    ..KeepOut::NONE
};
const ALL: KeepOut = KeepOut {
    footprints: false,
    ..KeepOut::ALL
};

fn footprint(name: &str) -> Board {
    parts::footprint(name, vec![parts::smd("1")])
}

fn graphic(layer: Layer, shape: Shape, keepout: Option<KeepOut>) -> Graphic {
    Graphic {
        keepout,
        ..parts::drawing(layer, shape)
    }
}

fn line(y: i64) -> Shape {
    Shape::Line {
        start: Point::new(-MM, y),
        end: Point::new(MM, y),
    }
}

fn square(half: i64) -> Contour {
    let corner = |x, y| Point::new(x * half, y * half);
    Contour::from_points(&[corner(-1, -1), corner(1, -1), corner(1, 1), corner(-1, 1)])
}

fn zone(layer: Layer, keepout: KeepOut) -> Zone {
    Zone {
        settings: None,
        layer,
        net: None,
        outline: square(2 * MM),
        fill: Vec::new(),
        priority: 0,
        keepout: Some(keepout),
        component: Some(0),
        name: None,
        holes: vec![square(MM)],
        id: None,
    }
}

fn read_one(bytes: &[u8], name: &str) -> Board {
    let read = read_pcblib("t.PcbLib", bytes).unwrap();
    let mut all = read.footprints.into_iter();
    all.find(|b| b.components[0].footprint == name).unwrap()
}

fn read_symbol(bytes: &[u8], name: &str) -> SchSymbol {
    let mut all = read_schlib("t.SchLib", bytes).unwrap().symbols.into_iter();
    all.find(|s| s.lib_id == name).unwrap()
}

#[test]
fn keep_outs_are_keep_outs_and_never_copper() {
    let arc = Shape::Arc {
        center: Point::ZERO,
        radius: MM,
        start_angle: 30.0,
        sweep: 120.0,
    };
    let mut b = footprint("K");
    b.graphics = vec![
        graphic(Layer::TOP_COPPER, line(0), Some(VIAS)),
        graphic(Layer::BOTTOM_COPPER, arc, Some(ALL)),
        graphic(Layer::KeepOut, line(MM), Some(ALL)),
    ];
    let mut filled = graphic(
        Layer::TOP_COPPER,
        Shape::Polygon(Polygon::simple(square(MM))),
        Some(ALL),
    );
    filled.filled = true;
    filled.stroke.width = 0;
    b.zones = vec![zone(Layer::TOP_COPPER, VIAS), zone(Layer::KeepOut, ALL)];
    let (graphics, zones) = (b.graphics.clone(), b.zones.clone());
    b.graphics.push(filled);

    let new = pcblib(std::slice::from_ref(&b), &LibraryOptions::default());
    reports(&new.diagnostics, &[]);
    let added = put_footprint(Some(FOOTPRINTS), &b, &LibraryOptions::default(), false).unwrap();
    reports(&added.diagnostics, &[]);
    for bytes in [&new.bytes, &added.bytes] {
        let read = read_one(bytes, "K");
        assert_eq!(read.tracks, [], "no copper");
        assert_eq!(read.graphics, graphics);
        assert_eq!(read.zones.len(), 3);
        assert_eq!(read.zones[0].keepout, Some(ALL), "the filled drawing");
        assert_eq!(read.zones[1..], zones);
        // In place, the keep-outs stay as they are.
        let mut after = read;
        after.pads[0].number = "2".into();
        let changed = update_footprint(bytes, "K", &after).unwrap();
        assert_eq!(read_one(&changed.bytes, "K"), after);
    }

    // Altium does not keep out footprints. A keep-out of nothing else is left out.
    let mut b = footprint("K");
    let footprints = KeepOut {
        footprints: true,
        ..KeepOut::NONE
    };
    b.graphics = vec![
        graphic(Layer::TOP_COPPER, line(0), Some(KeepOut::ALL)),
        graphic(Layer::TOP_COPPER, line(MM), Some(KeepOut::NONE)),
    ];
    b.zones = vec![zone(Layer::TOP_COPPER, footprints)];
    let new = pcblib(&[b], &LibraryOptions::default());
    reports(
        &new.diagnostics,
        &[
            "2 restriction(s) of footprints",
            "1 keep-out(s) that restrict nothing",
        ],
    );
    let read = read_one(&new.bytes, "K");
    assert_eq!((read.tracks.len(), read.zones.len()), (0, 0));
    assert_eq!(read.graphics.len(), 1);
    assert_eq!(read.graphics[0].keepout, Some(ALL));
}

#[test]
fn footprints_of_one_name_are_all_reachable() {
    let new = pcblib(
        &[footprint("A"), footprint("A"), footprint("A~1")],
        &LibraryOptions::default(),
    );
    reports(
        &new.diagnostics,
        &["A: another footprint of this name is written as A~2"],
    );
    let read = read_pcblib("t", &new.bytes).unwrap();
    let mut names: Vec<_> = read
        .footprints
        .iter()
        .map(|b| &b.components[0].footprint[..])
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["A", "A~1", "A~2"]);
}

#[test]
fn what_a_footprint_loses_is_reported() {
    let mut b = footprint("F");
    b.nets.push(ecad_model::board::Net::new("GND"));
    b.pads[0].net = Some(0);
    let die = PinLength {
        length: 2_540_000,
        delay_ps: Some(12.5),
        source: ValueSource::File,
        note: String::new(),
    };
    b.pads[0].die = Some(die.clone());
    b.tracks.push(Track {
        layer: Layer::TOP_COPPER,
        width: 100_000,
        shape: line(0),
        net: Some(0),
        component: Some(0),
        id: None,
    });
    let mut dashed = graphic(Layer::Silkscreen(Side::Top), line(0), None);
    dashed.stroke.dash = Dash::Dash;
    let mut clear = graphic(Layer::TOP_COPPER, line(0), None);
    clear.clear = true;
    b.graphics = vec![dashed, clear];
    b.components.push(Component::default());
    b.components[0].models.push(Model3d {
        source: ModelSource::Embedded {
            name: "m.step".into(),
            data: b"ISO-10303-21;".to_vec().into(),
        },
        format: ModelFormat::Step,
        visible: false,
        ..Model3d::from_path("")
    });
    let new = pcblib(&[b], &LibraryOptions::default());
    reports(
        &new.diagnostics,
        &[
            "2 net name(s)",
            "1 dash style(s)",
            "1 graphic(s) that clear",
            "1 component(s) after the first",
            "1 hidden state(s) of 3D models",
        ],
    );
    let mut read = read_one(&new.bytes, "F");
    let got = read.pads[0].die.clone().unwrap();
    assert_eq!(got.length, die.length);
    assert!((got.delay_ps.unwrap() - 12.5).abs() < 1e-9, "{got:?}");

    // The same in place, also on a record without room for it.
    read.pads[0].die = None;
    let without = update_footprint(&new.bytes, "F", &read).unwrap();
    assert_eq!(read_one(&without.bytes, "F").pads[0].die, None);
    let name = "CAPC1608X09L";
    let mut old = read_one(FOOTPRINTS, name);
    old.pads[1].die = Some(PinLength {
        delay_ps: None,
        ..die
    });
    let new = update_footprint(FOOTPRINTS, name, &old).unwrap();
    reports(&new.diagnostics, &[]);
    assert_eq!(read_one(&new.bytes, name).pads, old.pads);
}

fn field(name: &str, text: &str, font: Option<&str>, height: i64) -> Field {
    Field {
        name: name.into(),
        text: ecad_model::geometry::Text {
            text: text.into(),
            position: Point::from_mm(0.0, 2.54),
            rotation: 0.0,
            style: TextStyle {
                font: font.map(Into::into),
                height,
                bold: font.is_some(),
                ..TextStyle::default()
            },
            visible: true,
        },
        role: FieldRole::from_name(name),
        show_name: name == "MPN",
    }
}

fn drawing(shape: Shape, width: i64, dash: Dash, fill: Fill) -> SchGraphic {
    SchGraphic {
        shape,
        stroke: Stroke {
            width,
            dash,
            ..Stroke::default()
        },
        fill,
    }
}

fn symbol(name: &str) -> SchSymbol {
    let pin = |number: &str, y: f64| Pin {
        number: number.into(),
        name: format!("P{number}"),
        position: Point::from_mm(-5.08, y),
        length: 2_540_000,
        show_name: true,
        show_number: true,
        ..Pin::default()
    };
    SchSymbol {
        designator: "U".into(),
        lib_id: name.into(),
        footprint: Some("QFN".into()),
        unit: 1,
        unit_count: 2,
        pins: vec![pin("1", 0.0), pin("2", 2.54), pin("3", 5.08)],
        other_units: vec![UnitBody {
            unit: 2,
            graphics: Vec::new(),
            pins: vec![pin("4", 0.0)],
        }],
        ..SchSymbol::default()
    }
}

/// The new symbol in a library of its own and in one that Altium saved.
fn both(s: &SchSymbol, wanted: &[&str]) -> [(Vec<u8>, SchSymbol); 2] {
    let new = schlib(std::slice::from_ref(s), &SymbolLibraryOptions::default());
    let added = put_symbol(Some(SYMBOLS), s, false).unwrap();
    let written = [
        (new.bytes, new.diagnostics),
        (added.bytes, added.diagnostics),
    ];
    written.map(|(bytes, diagnostics)| {
        reports(&diagnostics, wanted);
        let read = read_symbol(&bytes, &s.lib_id);
        (bytes, read)
    })
}

#[test]
fn custom_properties_are_reported_across_units_and_do_not_replace_parameters() {
    use ecad_model::schematic::CustomProperties;

    let annotate = |s: &mut SchSymbol| {
        s.custom = Some(Box::new(CustomProperties {
            own: [("MPN".into(), "from instance".into())].into(),
            library: [("MPN".into(), "from library".into())].into(),
        }));
        s.pins[0].custom = Some(Box::default());
        s.other_units[0].pins[0].custom = Some(Box::new(CustomProperties {
            library: [("PinType".into(), "sense".into())].into(),
            ..CustomProperties::default()
        }));
    };
    let mut s = symbol("P");
    s.properties.insert("MPN".into(), "kept".into());
    annotate(&mut s);
    let warning = ["3 custom properties"];
    for (bytes, mut read) in both(&s, &warning) {
        assert_eq!(read.properties["MPN"], "kept");
        assert_eq!(read.custom, None);
        assert_eq!(read.other_units[0].pins[0].custom, None);
        annotate(&mut read);
        read.pins[0].electrical = PinElectrical::OpenCollector;
        let edited = update_symbol(&bytes, "P", &read).unwrap();
        reports(&edited.diagnostics, &warning);
        let d = &edited.diagnostics[0];
        assert_eq!(d.code, "altium.lib.custom-property-not-written");
        assert_eq!(d.count, Some(3));
        let saved = read_symbol(&edited.bytes, "P");
        assert_eq!(saved.pins[0].electrical, PinElectrical::OpenCollector);
        assert_eq!(saved.properties["MPN"], "kept");
    }
}

#[test]
fn pins_keep_their_pads_nets_and_text_sizes() {
    let mut s = symbol("P");
    s.pins[1].pad_numbers = vec!["5".into(), "6".into()];
    s.other_units[0].pins[0].pad_numbers = vec!["EP".into()];
    s.pins[2].hidden = true;
    s.pins[2].hidden_net = Some("GND".into());
    // 7 point of Times New Roman, as the reader gives it.
    s.pins[0].name_size = 1_059_332;
    s.pins[0].name_offset = 508_000;
    s.pins[1].decoration = PinDecoration::Clock;
    s.pins[1].decoration_width = Some(254_000);
    for (bytes, read) in both(&s, &[]) {
        assert_eq!(read.pins[0].pad_numbers, [""; 0]);
        assert_eq!(read.pins[1].pad_numbers, ["5", "6"]);
        assert_eq!(read.other_units[0].pins[0].pad_numbers, ["EP"]);
        assert_eq!(read.pins[2].hidden_net.as_deref(), Some("GND"));
        assert_eq!(read.pins[0].name_size, 1_059_332);
        assert_eq!(read.pins[0].name_offset, 508_000);
        assert_eq!(read.pins[1].name_offset, 1_270_000);
        assert_eq!(read.pins[1].decoration_width, Some(254_000));

        // The same in place.
        let mut after = read;
        after.pins[0].pad_numbers = vec!["9".into()];
        after.pins[1].pad_numbers.clear();
        after.pins[2].hidden_net = Some("VSS".into());
        after.pins[0].hidden = true;
        after.pins[0].hidden_net = Some("VCC".into());
        let mut extra = after.pins[1].clone();
        extra.number = "7".into();
        extra.position.y += 5_080_000;
        extra.decoration_width = None;
        extra.hidden_net = Some("AUX".into());
        after.pins.push(extra);
        let new = update_symbol(&bytes, "P", &after).unwrap();
        reports(&new.diagnostics, &[]);
        assert_eq!(read_symbol(&new.bytes, "P").pins, after.pins);
        assert_eq!(read_symbol(&new.bytes, "P").other_units, after.other_units);
        after.pins.remove(0);
        for p in &mut after.pins {
            p.pad_numbers.clear();
            p.hidden_net = None;
        }
        after.other_units[0].pins[0].pad_numbers.clear();
        let new = update_symbol(&new.bytes, "P", &after).unwrap();
        reports(&new.diagnostics, &[]);
        assert_eq!(read_symbol(&new.bytes, "P").pins, after.pins);
        let gone = |text: &[u8]| !new.bytes.windows(text.len()).any(|w| w == text);
        assert!(gone(b"HiddenNetName") && gone(b"DesImp0=EP"));
    }

    // Without a footprint there is no map, and one number has one entry in it.
    let mut s = symbol("P");
    s.footprint = None;
    s.pins[1].pad_numbers = vec!["5".into()];
    both(&s, &["1 pin to pad map(s) without a footprint"]);
    let mut s = symbol("P");
    s.pins[1].pad_numbers = vec!["5".into()];
    s.other_units[0].pins[0].number = "2".into();
    both(&s, &["1 pad map(s) of pins that share a number"]);
}

#[test]
fn a_map_reaches_a_symbol_that_gets_its_footprint_in_place() {
    let name = "Resistor - Standard";
    let mut s = read_symbol(SYMBOLS, name);
    s.footprint = Some("LIB:R0603".into());
    s.pins[0].pad_numbers = vec!["A".into(), "B".into()];
    let new = update_symbol(SYMBOLS, name, &s).unwrap();
    reports(&new.diagnostics, &[]);
    let read = read_symbol(&new.bytes, name);
    assert_eq!(read.pins, s.pins);
    // In an Altium library the colon is part of the name.
    assert_eq!(read.footprint, s.footprint);
}

#[test]
fn lines_fills_and_fonts_are_kept() {
    let rect = Shape::Rect {
        min: Point::from_mm(-2.54, -2.54),
        max: Point::from_mm(2.54, 2.54),
        corner_radius: 0,
    };
    let line = Shape::Line {
        start: Point::ZERO,
        end: Point::from_mm(2.54, 0.0),
    };
    let half = Fill::Color(Color::rgba(1, 2, 3, 128));
    let mut s = symbol("G");
    s.graphics = vec![
        drawing(line.clone(), 50_800, Dash::Dot, Fill::None),
        drawing(line, 254_000, Dash::DashDot, Fill::None),
        drawing(rect.clone(), 762_000, Dash::Dash, half),
    ];
    for (name, text, font, height) in [
        ("Reference", "U", Some("Arial"), 1_964_131),
        ("MPN", "X-1", None, 1_270_000),
        ("", "body", Some("Arial"), 1_964_131),
    ] {
        s.fields.push(field(name, text, font, height));
    }
    s.properties.insert("MPN".into(), "X-1".into());
    s.exclude_from_bom = true;
    for (_, read) in both(&s, &[]) {
        for (a, b) in read.graphics.iter().zip(&s.graphics) {
            assert_eq!((&a.shape, a.fill), (&b.shape, b.fill));
            assert_eq!(a.stroke.width, b.stroke.width);
            assert_eq!(a.stroke.dash, b.stroke.dash);
        }
        let style = |name: &str| {
            let f = read.fields.iter().find(|f| f.name == name).unwrap();
            let s = &f.text.style;
            (s.font.clone().unwrap(), s.height, s.bold, f.show_name)
        };
        let arial = ("Arial".to_owned(), 1_964_131, true, false);
        // 12 point: 12 × 9 mil × 0.716.
        assert_eq!(style("Designator"), arial);
        assert_eq!(style(""), arial);
        assert_eq!(
            (&style("MPN").0[..], style("MPN").3),
            ("Times New Roman", true)
        );
        assert!(read.exclude_from_bom && !read.exclude_from_board);
    }

    let mut s = symbol("G");
    s.do_not_populate = true;
    let circle = Shape::Circle {
        center: Point::ZERO,
        radius: 2_540_000,
    };
    let arc = Shape::Arc {
        center: Point::ZERO,
        radius: 2_540_000,
        start_angle: 0.0,
        sweep: 90.0,
    };
    s.graphics = vec![
        drawing(circle, 0, Dash::Dash, Fill::None),
        drawing(arc, 0, Dash::Solid, Fill::Background),
        drawing(rect, 0, Dash::Solid, Fill::Color(Color::rgba(1, 2, 3, 200))),
    ];
    both(
        &s,
        &[
            "do not populate",
            "dash style(s) of curves",
            "fill(s) of open shapes",
            "fill opacity",
        ],
    );
}

#[test]
fn every_combination_of_board_and_bom_flags_is_kept() {
    let mut library = schlib(&[symbol("K")], &SymbolLibraryOptions::default()).bytes;
    for (bom, board) in [(true, false), (true, true), (false, true), (false, false)] {
        let mut s = read_symbol(&library, "K");
        s.exclude_from_bom = bom;
        s.exclude_from_board = board;
        for (_, read) in both(&s, &[]) {
            assert_eq!(
                (read.exclude_from_bom, read.exclude_from_board),
                (bom, board)
            );
        }
        library = update_symbol(&library, "K", &s).unwrap().bytes;
        let read = read_symbol(&library, "K");
        assert_eq!(
            (read.exclude_from_bom, read.exclude_from_board),
            (bom, board)
        );
    }
}

#[test]
fn changes_a_symbol_cannot_take_in_place_are_not_silent() {
    let name = "PinOverrides";
    let mut s = read_symbol(SYMBOLS, name);
    s.do_not_populate = true;
    s.pins[0].name_size *= 2;
    s.pins[1].electrical = PinElectrical::Unspecified;
    s.fields[0].text.position.x += 2_540_000;
    let new = update_symbol(SYMBOLS, name, &s).unwrap();
    reports(
        &new.diagnostics,
        &[
            "do not populate",
            "pin's text size",
            "pin type(s)",
            "place or look of a field",
        ],
    );
    let mut s = read_symbol(SYMBOLS, "Graphic 1");
    s.images.clear();
    assert!(update_symbol(SYMBOLS, "Graphic 1", &s).is_err());

    // The keys of the component's record are no parameters.
    let mut s = read_symbol(SYMBOLS, name);
    s.properties.insert("DESIGNITEMID".into(), "ID-7".into());
    let new = update_symbol(SYMBOLS, name, &s).unwrap();
    assert_eq!(
        read_symbol(&new.bytes, name).properties["DESIGNITEMID"],
        "ID-7"
    );
    assert_eq!(read_symbol(&new.bytes, name).fields, s.fields);

    // A parameter called like the description is another thing.
    let mut s = symbol("D");
    s.properties
        .insert("COMPONENTDESCRIPTION".into(), "own".into());
    s.properties.insert("Description".into(), "param".into());
    let library = schlib(&[s], &SymbolLibraryOptions::default()).bytes;
    let mut s = read_symbol(&library, "D");
    s.properties.insert("Description".into(), "new".into());
    let new = update_symbol(&library, "D", &s).unwrap().bytes;
    assert_eq!(read_symbol(&new, "D").properties, s.properties);
}

#[test]
fn changes_a_footprint_cannot_take_in_place_are_not_silent() {
    let name = "CAPC1608X09L";
    let old = read_one(FOOTPRINTS, name);
    let mut b = old.clone();
    b.tracks.push(Track {
        layer: Layer::TOP_COPPER,
        width: 100_000,
        shape: line(0),
        net: None,
        component: Some(0),
        id: None,
    });
    assert!(update_footprint(FOOTPRINTS, name, &b).is_err());
    let mut b = old.clone();
    b.zones.push(zone(Layer::TOP_COPPER, ALL));
    assert!(update_footprint(FOOTPRINTS, name, &b).is_err());

    let mut b = old.clone();
    b.components[0].value = "10n".into();
    b.pads[0].net = Some(0);
    let new = update_footprint(FOOTPRINTS, name, &b).unwrap();
    reports(&new.diagnostics, &["1 net name(s)", "component change(s)"]);

    // Either key of the description counts.
    for key in ["Description", "description"] {
        let mut b = old.clone();
        b.components[0].properties.insert(key.into(), "New".into());
        let new = update_footprint(FOOTPRINTS, name, &b).unwrap();
        let read = read_one(&new.bytes, name);
        assert_eq!(read.components[0].properties["Description"], "New");
    }
}

#[test]
fn other_models_of_a_footprint_stay() {
    let model = |name: &str| Model3d {
        source: ModelSource::Embedded {
            name: name.into(),
            data: format!("ISO-10303-21; {name}").into_bytes().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    };
    let name = "CAPC1608X09L";
    let mut b = read_one(FOOTPRINTS, name);
    b.components[0].models = vec![model("one.step"), model("two.step")];
    let two = put_footprint(Some(FOOTPRINTS), &b, &LibraryOptions::default(), true)
        .unwrap()
        .bytes;
    // A body of another format, which could not be written again.
    let foreign = two
        .windows(8)
        .position(|w| w == b"one.step")
        .expect("the name in the body");
    let mut two = two;
    let mut at = foreign;
    while let Some(i) = two[at..].windows(8).position(|w| w == b"one.step") {
        two[at + i..at + i + 8].copy_from_slice(b"one.x__t");
        at += i;
    }
    let mut b = read_one(&two, name);
    assert_ne!(b.components[0].models[0].format, ModelFormat::Step);
    b.components[0].models[1] = model("new.step");
    let new = update_footprint(&two, name, &b).unwrap();
    reports(&new.diagnostics, &[]);
    let read = read_one(&new.bytes, name);
    assert_eq!(read.components[0].models, b.components[0].models);
    b.components[0].models.remove(1);
    let new = update_footprint(&new.bytes, name, &b).unwrap();
    let read = read_one(&new.bytes, name);
    assert_eq!(read.components[0].models, b.components[0].models);
}

#[test]
fn names_that_differ_in_case_are_told_apart() {
    let library = pcblib(
        &[footprint("part"), footprint("PART")],
        &LibraryOptions::default(),
    );
    let mut b = read_one(&library.bytes, "PART");
    b.pads[0].number = "9".into();
    for bytes in [
        update_footprint(&library.bytes, "PART", &b).unwrap().bytes,
        put_footprint(Some(&library.bytes), &b, &LibraryOptions::default(), true)
            .unwrap()
            .bytes,
    ] {
        assert_eq!(read_one(&bytes, "PART").pads[0].number, "9");
        assert_eq!(read_one(&bytes, "part").pads[0].number, "1");
    }
    let left = remove_footprint(&library.bytes, "PART").unwrap();
    read_one(&left, "part");

    let library = schlib(
        &[symbol("part"), symbol("PART")],
        &SymbolLibraryOptions::default(),
    );
    let mut s = read_symbol(&library.bytes, "PART");
    s.value = "new".into();
    let bytes = put_symbol(Some(&library.bytes), &s, true).unwrap().bytes;
    assert_eq!(read_symbol(&bytes, "PART").value, "new");
    assert_eq!(read_symbol(&bytes, "part").value, "");
}

#[test]
fn alternate_display_modes_are_reported_once() {
    let read = read_schlib("simple.SchLib", SYMBOLS).unwrap();
    let modes: Vec<_> = read
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.sch.display-mode")
        .collect();
    assert_eq!(modes.len(), 1);
    assert!(modes[0].message.starts_with("1 symbol"), "{modes:?}");
}

#[test]
fn square_holes_are_reported_once() {
    let mut boards = [footprint("A"), footprint("B")];
    for b in &mut boards {
        b.pads[0].kind = ecad_model::board::PadKind::ThroughHole;
        b.pads[0].copper = Some(LayerSpan::THROUGH);
        b.pads[0].drill = Some(ecad_model::board::Drill {
            diameter: 600_000,
            slot_length: Some(1_200_000),
            plated: true,
            ..ecad_model::board::Drill::default()
        });
    }
    let mut bytes = pcblib(&boards, &LibraryOptions::default()).bytes;
    // The hole's shape and slot length: 2 is a slot, 1 a square.
    let slot = [&[2][..], &472_441_i32.to_le_bytes()].concat();
    let mut found = 0;
    while let Some(i) = bytes.windows(5).position(|w| w == slot) {
        bytes[i..i + 5].copy_from_slice(&[1, 0, 0, 0, 0]);
        found += 1;
    }
    assert_eq!(found, 2);
    let read = read_pcblib("t", &bytes).unwrap();
    let messages: Vec<_> = read
        .diagnostics
        .iter()
        .map(|d| (&d.code[..], &d.message[..]))
        .collect();
    assert_eq!(
        messages,
        [(
            "altium.pcb.approximated-hole",
            "2 square pad hole(s) read as round holes of the same width"
        )]
    );
}
