//! What a written symbol library holds, and that every loss is reported.

use altium_tools::read_schlib;
use altium_tools::write::{SymbolLibraryOptions, Written, schlib};
use ecad_model::Diagnostic;
use ecad_model::geometry::{Color, Fill, Point, Shape, Stroke, Text, TextStyle};
use ecad_model::schematic::{Field, FieldRole, Pin, SchGraphic, SchSymbol};

const MM: i64 = 1_000_000;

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

fn symbol(name: &str) -> SchSymbol {
    SchSymbol {
        lib_id: name.into(),
        designator: "U?".into(),
        unit: 1,
        ..SchSymbol::default()
    }
}

fn field(name: &str, role: FieldRole, text: &str) -> Field {
    Field {
        name: name.into(),
        text: Text {
            text: text.into(),
            position: Point::ZERO,
            rotation: 0.0,
            style: TextStyle::default(),
            visible: true,
        },
        role,
        show_name: false,
    }
}

fn round_trip(s: SchSymbol) -> (Written, SchSymbol) {
    let w = schlib(&[s], &SymbolLibraryOptions::default());
    let read = read_schlib("", &w.bytes).unwrap().symbols.remove(0);
    (w, read)
}

/// AT-WR-3.1, AT-WR-3.8
#[test]
fn texts_that_change_are_reported() {
    let mut s = symbol("A|B");
    s.value = "a|b\nc".into();
    s.properties.insert("Note".into(), "x|y".into());
    s.pins = vec![Pin {
        number: "1|2".into(),
        name: "a|b".into(),
        length: 2_540_000,
        ..Pin::default()
    }];
    let (w, read) = round_trip(s);
    reports(&w.diagnostics, &["in the name", "1 bar(s), line breaks"]);
    assert_eq!((&read.lib_id[..], &read.value[..]), ("A B", "a|b c"));
    assert_eq!(read.properties["Note"], "x|y");
    // A pin's record has room for any character.
    let p = &read.pins[0];
    assert_eq!((&p.number[..], &p.name[..]), ("1|2", "a|b"));
    let (w, read) = round_trip(symbol(""));
    reports(&w.diagnostics, &["without a name"]);
    assert_eq!(read.lib_id, "Unnamed");
}

/// AT-WR-3.6
#[test]
fn fields_without_a_property_and_empty_ones_are_written() {
    let mut s = symbol("A");
    s.fields = vec![
        field("Reference", FieldRole::Reference, "U"),
        field("Value", FieldRole::Value, ""),
        field("Datasheet", FieldRole::Other, ""),
        field("Extra", FieldRole::Other, "x"),
        field("Unset", FieldRole::Other, ""),
        field("ki_keywords", FieldRole::Other, "k"),
    ];
    for key in ["Datasheet", "Unset", "Nowhere"] {
        s.properties.insert(key.into(), String::new());
    }
    let (w, read) = round_trip(s);
    reports(&w.diagnostics, &[]);
    let names: Vec<_> = read.fields.iter().map(|f| &f.name[..]).collect();
    assert_eq!(names, ["Designator", "Comment", "Unset", "Extra"]);
    assert_eq!(read.properties["Extra"], "x");
    assert_eq!(read.properties["Unset"], "");

    // An Altium symbol has a parameter to be filled in on the sheet.
    let mut s = symbol("A");
    s.fields = vec![field("Designator", FieldRole::Reference, "U?")];
    s.properties.insert("Tolerance".into(), String::new());
    let (w, read) = round_trip(s);
    reports(&w.diagnostics, &[]);
    assert_eq!(read.properties["Tolerance"], "");
    let (_, again) = round_trip(read.clone());
    assert_eq!(again.properties, read.properties);

    let mut s = symbol("A");
    let twice = field("Extra", FieldRole::Other, "x");
    s.fields = vec![
        twice.clone(),
        twice,
        field("comment", FieldRole::Other, "y"),
    ];
    let (w, _) = round_trip(s);
    reports(
        &w.diagnostics,
        &[
            "1 field(s) with the name of another",
            "1 field(s) with a name Altium",
        ],
    );
}

/// AT-WR-3.8
#[test]
fn angles_between_quarter_turns_are_reported() {
    let mut s = symbol("A");
    let mut label = field("", FieldRole::Other, "body");
    label.text.rotation = 45.0;
    let mut straight = field("", FieldRole::Other, "straight");
    straight.text.rotation = -90.0;
    s.fields = vec![label, straight];
    s.pins = vec![
        Pin {
            number: "1".into(),
            direction: 30.0,
            ..Pin::default()
        },
        Pin {
            number: "2".into(),
            direction: 270.0,
            ..Pin::default()
        },
    ];
    let (w, _) = round_trip(s);
    reports(&w.diagnostics, &["2 angle(s) between quarter turns"]);
}

fn drawing(shape: Shape, width: i64, fill: Fill) -> SchGraphic {
    SchGraphic {
        shape,
        stroke: Stroke {
            width,
            ..Stroke::default()
        },
        fill,
    }
}

/// AT-WR-3.3
#[test]
fn an_arc_without_a_sweep_is_a_dot() {
    let arc = |start_angle: f64, sweep: f64| {
        let shape = Shape::Arc {
            center: Point::ZERO,
            radius: 2_540_000,
            start_angle,
            sweep,
        };
        let mut s = symbol("A");
        s.graphics = vec![drawing(shape, 0, Fill::None)];
        let (w, mut read) = round_trip(s);
        (w, read.graphics.pop().map(|g| g.shape))
    };
    // The last one starts before a full turn and ends after it.
    for (start, sweep) in [
        (90.0, 0.0),
        (90.0, 0.0004),
        (90.0, -0.0004),
        (359.9999, 0.0004),
    ] {
        let (w, shape) = arc(start, sweep);
        reports(&w.diagnostics, &[]);
        let Some(Shape::Line { start: a, end: b }) = shape else {
            panic!("{start} {sweep}: {shape:?}");
        };
        assert_eq!(a, b);
    }
    for sweep in [360.0, -360.0, 359.9999, 500.0] {
        let (w, shape) = arc(90.0, sweep);
        reports(&w.diagnostics, &[]);
        let full = matches!(shape, Some(Shape::Arc { sweep, .. }) if sweep > 359.999);
        assert!(full, "{sweep}: {shape:?}");
    }
    let (w, shape) = arc(f64::NAN, 90.0);
    reports(&w.diagnostics, &["1 arc(s) with an angle"]);
    assert_eq!(shape, None);
}

/// AT-WR-3.3
#[test]
fn a_shape_without_an_outline_gets_none() {
    let circle = Shape::Circle {
        center: Point::ZERO,
        radius: MM,
    };
    let line = Shape::Line {
        start: Point::ZERO,
        end: Point::new(MM, 0),
    };
    let red = Color::rgb(200, 10, 20);
    let mut s = symbol("A");
    s.graphics = vec![
        drawing(circle.clone(), -1, Fill::None),
        drawing(line, -1, Fill::None),
        drawing(circle, -1, Fill::Color(red)),
    ];
    let (w, read) = round_trip(s);
    reports(&w.diagnostics, &[]);
    assert_eq!(read.graphics.len(), 1);
    let g = &read.graphics[0];
    assert_eq!((g.fill, g.stroke.color), (Fill::Color(red), Some(red)));
}

/// AT-WR-3.4: past the edge of Altium's sheets.
#[test]
fn a_pin_too_far_out_is_reported() {
    let mut s = symbol("A");
    s.pins = vec![Pin {
        number: "1".into(),
        position: Point::new(0, 40_000 * 254_000),
        ..Pin::default()
    }];
    let (w, read) = round_trip(s);
    reports(&w.diagnostics, &["1 pin(s) moved to 8.3 m from the origin"]);
    assert_eq!(read.pins[0].position.y, 32_767 * 254_000);
}
