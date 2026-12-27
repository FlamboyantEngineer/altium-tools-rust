//! Drawings of symbols and footprints that change in place (AT-WR-5.13 to AT-WR-5.15).

use altium_tools::library::{LibraryError, update_footprint, update_symbol};
use altium_tools::write::{LibraryOptions, SymbolLibraryOptions, pcblib, schlib};
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::board::{Board, Component, Graphic};
use ecad_model::geometry::{Color, Contour, Fill, Point, Polygon, Shape, Stroke};
use ecad_model::layer::{Layer, Side};
use ecad_model::schematic::{Pin, PinDecoration, SchGraphic, SchSymbol, UnitBody};

const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");

fn symbol(lib: &[u8], name: &str) -> SchSymbol {
    let all = read_schlib("l.SchLib", lib).unwrap().symbols;
    all.into_iter().find(|s| s.lib_id == name).unwrap()
}

fn footprint(lib: &[u8], name: &str) -> Board {
    let all = read_pcblib("l.PcbLib", lib).unwrap().footprints;
    all.into_iter()
        .find(|b| b.components[0].footprint == name)
        .unwrap()
}

fn polygon(points: &[(f64, f64)]) -> Shape {
    let points: Vec<Point> = points.iter().map(|p| Point::from_mm(p.0, p.1)).collect();
    Shape::Polygon(Polygon::simple(Contour::from_points(&points)))
}

/// Shapes away from the origin: open, closed, rounded, filled in each way.
fn artwork() -> Vec<SchGraphic> {
    let line = Stroke {
        width: 254_000,
        color: Some(Color::rgb(0, 0, 255)),
        ..Stroke::default()
    };
    let with = |shape, fill| SchGraphic {
        shape,
        stroke: line,
        fill,
    };
    let red = Fill::Color(Color::rgb(255, 0, 0));
    vec![
        with(
            Shape::Rect {
                min: Point::from_mm(25.4, 25.4),
                max: Point::from_mm(35.56, 30.48),
                corner_radius: 1_270_000,
            },
            red,
        ),
        with(
            Shape::Line {
                start: Point::from_mm(-30.48, 5.08),
                end: Point::from_mm(-25.4, 7.62),
            },
            Fill::None,
        ),
        with(
            polygon(&[(12.7, -25.4), (17.78, -25.4), (15.24, -20.32)]),
            red,
        ),
        with(
            Shape::Arc {
                center: Point::from_mm(-20.32, -20.32),
                radius: 2_540_000,
                start_angle: 0.0,
                sweep: 270.0,
            },
            Fill::None,
        ),
    ]
}

fn plain_symbol() -> SchSymbol {
    SchSymbol {
        lib_id: "A".into(),
        designator: "U?".into(),
        unit: 1,
        unit_count: 1,
        graphics: vec![SchGraphic {
            shape: Shape::Rect {
                min: Point::from_mm(-5.08, -5.08),
                max: Point::from_mm(5.08, 5.08),
                corner_radius: 0,
            },
            stroke: Stroke::default(),
            fill: Fill::Background,
        }],
        pins: vec![Pin {
            number: "1".into(),
            name: "EN".into(),
            position: Point::from_mm(-10.16, 0.0),
            length: 5_080_000,
            show_name: true,
            show_number: true,
            ..Pin::default()
        }],
        ..SchSymbol::default()
    }
}

/// AT-WR-5.13
#[test]
fn drawings_of_a_symbol_come_change_and_go() {
    let library = schlib(&[plain_symbol()], &SymbolLibraryOptions::default()).bytes;
    let was = symbol(&library, "A");
    let mut s = was.clone();
    s.graphics.splice(0..0, artwork().into_iter().take(1));
    s.graphics.extend(artwork().into_iter().skip(1));
    let new = update_symbol(&library, "A", &s).unwrap();
    assert!(new.diagnostics.is_empty(), "{:?}", new.diagnostics);
    let back = symbol(&new.bytes, "A");
    assert_eq!(back.graphics, s.graphics);
    assert_eq!(back.pins, s.pins);

    // The body becomes rounded, the line is another one, and the triangle goes.
    let mut s = back;
    if let Shape::Rect { corner_radius, .. } = &mut s.graphics[1].shape {
        *corner_radius = 508_000;
    }
    s.graphics[2].stroke.color = Some(Color::rgb(0, 128, 0));
    s.graphics.remove(3);
    let new = update_symbol(&new.bytes, "A", &s).unwrap();
    assert!(new.diagnostics.is_empty(), "{:?}", new.diagnostics);
    assert_eq!(symbol(&new.bytes, "A").graphics, s.graphics);

    // Without any drawing, and then with one again.
    s.graphics.clear();
    let none = update_symbol(&new.bytes, "A", &s).unwrap().bytes;
    assert_eq!(symbol(&none, "A").graphics, []);
    s.graphics = artwork();
    let again = update_symbol(&none, "A", &s).unwrap().bytes;
    let back = symbol(&again, "A");
    assert_eq!((back.graphics, back.pins), (s.graphics, was.pins));
}

/// AT-WR-5.13: each part has its own drawings, and the marks of a pin are the pin's.
#[test]
fn drawings_belong_to_a_part_or_a_pin() {
    let mut s = plain_symbol();
    s.pins[0].decoration = PinDecoration::Inverted;
    s.unit_count = 2;
    s.other_units = vec![UnitBody {
        unit: 2,
        graphics: s.graphics.clone(),
        pins: Vec::new(),
    }];
    let library = schlib(&[s], &SymbolLibraryOptions::default()).bytes;
    let mut s = symbol(&library, "A");
    s.other_units[0].graphics.extend(artwork());
    let new = update_symbol(&library, "A", &s).unwrap().bytes;
    let back = symbol(&new, "A");
    assert_eq!(back.other_units[0].graphics, s.other_units[0].graphics);
    assert_eq!(back.graphics, s.graphics);

    let marks = symbol(SYMBOLS, "PinOverrides");
    let mut s = marks.clone();
    s.graphics.extend(artwork());
    let new = update_symbol(SYMBOLS, "PinOverrides", &s).unwrap().bytes;
    let back = symbol(&new, "PinOverrides");
    assert!(artwork().iter().all(|g| back.graphics.contains(g)));
    assert_eq!(back.pins, marks.pins);
}

/// AT-WR-5.13: a drawing that shows nothing is left out and reported.
#[test]
fn a_drawing_that_shows_nothing_is_reported() {
    let library = schlib(&[plain_symbol()], &SymbolLibraryOptions::default()).bytes;
    let mut s = symbol(&library, "A");
    let mut g = artwork().remove(1);
    g.stroke.width = -1;
    s.graphics.push(g);
    let new = update_symbol(&library, "A", &s).unwrap();
    assert_eq!(new.diagnostics.len(), 1, "{:?}", new.diagnostics);
    assert_eq!(symbol(&new.bytes, "A").graphics.len(), 1);
}

fn drawing(layer: Layer, shape: Shape, width: i64, filled: bool) -> Graphic {
    Graphic {
        layer,
        shape,
        stroke: Stroke {
            width,
            ..Stroke::default()
        },
        filled,
        component: None,
        net: None,
        clear: false,
        keepout: None,
        id: None,
    }
}

fn plain_footprint() -> Board {
    let line = |x: f64| Shape::Line {
        start: Point::from_mm(x, -1.0),
        end: Point::from_mm(x, 1.0),
    };
    Board {
        components: vec![Component {
            footprint: "F".into(),
            ..Component::default()
        }],
        graphics: vec![
            drawing(Layer::Silkscreen(Side::Top), line(-1.0), 120_000, false),
            drawing(Layer::Silkscreen(Side::Top), line(1.0), 120_000, false),
        ],
        ..Board::default()
    }
}

/// AT-WR-5.14
#[test]
fn drawings_of_a_footprint_come_change_and_go() {
    let library = pcblib(&[plain_footprint()], &LibraryOptions::default()).bytes;
    let was = footprint(&library, "F");
    let mut b = was.clone();
    let area = polygon(&[(4.0, 3.0), (6.0, 3.0), (6.0, 5.0)]);
    let rounded = Shape::Rect {
        min: Point::from_mm(-8.0, 2.0),
        max: Point::from_mm(-4.0, 4.0),
        corner_radius: 500_000,
    };
    b.graphics.extend([
        drawing(Layer::Silkscreen(Side::Top), area.clone(), 0, true),
        drawing(Layer::Courtyard(Side::Top), rounded, 50_000, false),
        drawing(Layer::Silkscreen(Side::Bottom), area, 0, true),
    ]);
    let new = update_footprint(&library, "F", &b).unwrap();
    let back = footprint(&new.bytes, "F");
    assert_eq!(back.graphics[..2], was.graphics[..]);
    let on = |b: &Board, layer| b.graphics.iter().filter(|g| g.layer == layer).count();
    let filled = |b: &Board| b.graphics.iter().filter(|g| g.filled).count();
    // Four sides and four corners.
    assert_eq!(
        on(&back, Layer::Courtyard(Side::Top)),
        8,
        "{:?}",
        new.diagnostics
    );
    assert_eq!(on(&back, Layer::Silkscreen(Side::Bottom)), 1);
    assert_eq!(
        (on(&back, Layer::Silkscreen(Side::Top)), filled(&back)),
        (3, 2)
    );

    // The first line and the filled area on top go; another line gets wider.
    let mut b = back;
    b.graphics.remove(2);
    b.graphics.remove(0);
    b.graphics[0].stroke.width = 200_000;
    let new = update_footprint(&new.bytes, "F", &b).unwrap().bytes;
    let back = footprint(&new, "F");
    assert_eq!(back.graphics.len(), b.graphics.len());
    assert!(b.graphics.iter().all(|g| back.graphics.contains(g)));
}

/// AT-WR-5.14: in a library that Altium saved, the other footprints and all else in this one stay.
#[test]
fn drawings_of_altium_change_and_all_else_stays() {
    let all = |lib: &[u8]| read_pcblib("l.PcbLib", lib).unwrap().footprints;
    let mut drawn = 0;
    for (i, was) in all(FOOTPRINTS).iter().enumerate() {
        let name = &was.components[0].footprint;
        let mut b = was.clone();
        let mark = polygon(&[(4.0, 3.0), (6.0, 3.0), (6.0, 5.0)]);
        b.graphics
            .push(drawing(Layer::Silkscreen(Side::Top), mark, 0, true));
        let new = update_footprint(FOOTPRINTS, name, &b).unwrap().bytes;
        let mut back = all(&new);
        let own = back[i].graphics.pop().unwrap();
        assert!(own.filled && own.layer == Layer::Silkscreen(Side::Top));
        assert_eq!(back, all(FOOTPRINTS), "{name}");

        // And one of its own drawings goes.
        let Some(k) = was
            .graphics
            .iter()
            .position(|g| g.layer == Layer::Silkscreen(Side::Top))
        else {
            continue;
        };
        let mut b = was.clone();
        b.graphics.remove(k);
        let new = update_footprint(FOOTPRINTS, name, &b).unwrap().bytes;
        assert_eq!(all(&new)[i], b, "{name}");
        drawn += 1;
    }
    assert!(drawn > 0);
}

/// AT-WR-5.4
#[test]
fn texts_of_a_footprint_do_not_change() {
    let all = read_pcblib("l.PcbLib", FOOTPRINTS).unwrap().footprints;
    let mut b = all.into_iter().find(|b| !b.texts.is_empty()).unwrap();
    b.texts[0].text.position.x += 1_000_000;
    let refused = update_footprint(FOOTPRINTS, &b.components[0].footprint, &b);
    assert!(matches!(refused, Err(LibraryError::Unsupported(_))));
}
