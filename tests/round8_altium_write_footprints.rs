//! What a written footprint library holds, and that every loss is reported: pads with shapes of
//! their own, openings without copper, arcs, layers with a role, names and far places.

mod diagnostics;
mod parts;
mod streams;

use diagnostics::{messages, reports};
use parts::{MM, drawing, footprint};
use streams::{stream, with_stream};

use std::sync::Arc;

use altium_tools::library::{put_footprint, remove_footprint, update_footprint};
use altium_tools::read_pcblib;
use altium_tools::write::{LibraryOptions, Written, pcblib};
use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, Drill, Model3d, ModelFormat, ModelSource, Pad, PadKind, PadShape, Zone,
};
use ecad_model::geometry::{Contour, Point, Polygon, Shape, Size};
use ecad_model::layer::{Layer, LayerSpan, Side};

const SAVED: &[u8] = include_bytes!("samples/Simple.PcbLib");

fn pad(number: &str) -> Pad {
    Pad {
        shape: PadShape::Rect,
        ..parts::smd(number)
    }
}

fn through(number: &str) -> Pad {
    Pad {
        kind: PadKind::ThroughHole,
        copper: Some(LayerSpan::THROUGH),
        drill: Some(Drill {
            diameter: MM / 5,
            plated: true,
            ..Drill::default()
        }),
        mask: [true, true],
        paste: [false, false],
        ..pad(number)
    }
}

fn library(boards: &[Board]) -> Written {
    pcblib(boards, &LibraryOptions::default())
}

fn read(bytes: &[u8], name: &str) -> Board {
    let read = read_pcblib("", bytes).unwrap();
    let mut all = read.footprints.into_iter();
    all.find(|b| b.components[0].footprint == name).unwrap()
}

fn line() -> Shape {
    Shape::Line {
        start: Point::ZERO,
        end: Point::new(MM, 0),
    }
}

/// Whether `p` is on the copper of the polygons.
fn on_copper(polygons: &[Polygon], p: Point) -> bool {
    let inside = |c: &Contour| {
        let ring = c.flatten(500.0);
        let ends = ring.iter().zip(ring.iter().cycle().skip(1));
        let crossed = ends.filter(|(a, b)| {
            let (ay, by) = ((a.y - p.y) as f64, (b.y - p.y) as f64);
            (ay > 0.0) != (by > 0.0)
                && (a.x - p.x) as f64 + (b.x - a.x) as f64 * (ay / (ay - by)) > 0.0
        });
        crossed.count() % 2 == 1
    };
    polygons
        .iter()
        .any(|q| inside(&q.outline) && !q.holes.iter().any(inside))
}

fn points(at: &[(i64, i64)]) -> Vec<Point> {
    at.iter()
        .map(|&(x, y)| Point::new(x * 10_000, y * 10_000))
        .collect()
}

fn custom(outline: &[(i64, i64)]) -> PadShape {
    PadShape::Custom {
        polygons: vec![Polygon::simple(Contour::from_points(&points(outline)))],
    }
}

/// Shapes that do not cover the middle of their 2 x 2 mm box.
fn shapes() -> Vec<(&'static str, PadShape)> {
    let l = custom(&[
        (-100, -100),
        (100, -100),
        (100, -70),
        (-70, -70),
        (-70, 100),
        (-100, 100),
    ]);
    let u = custom(&[
        (-100, 100),
        (-100, -100),
        (100, -100),
        (100, 100),
        (60, 100),
        (60, -60),
        (-60, -60),
        (-60, 100),
    ]);
    let ring = PadShape::Custom {
        polygons: vec![Polygon {
            outline: Contour::circle(Point::ZERO, MM),
            holes: vec![Contour::circle(Point::ZERO, 700_000)],
        }],
    };
    let beside = custom(&[(20, -50), (100, -50), (100, 50), (20, 50)]);
    let triangle = custom(&[(-100, -100), (100, -100), (0, 100)]);
    // Barely covers the middle, so a pad there would be too small to use.
    let sliver = custom(&[
        (-100, -1),
        (0, -1),
        (0, -80),
        (100, -80),
        (100, 80),
        (0, 80),
        (0, 1),
        (-100, 1),
    ]);
    vec![
        ("L", l),
        ("U", u),
        ("ring", ring),
        ("beside", beside),
        ("triangle", triangle),
        ("sliver", sliver),
    ]
}

/// AT-WR-2.4
#[test]
fn a_pad_of_a_free_shape_adds_no_copper() {
    for (name, shape) in shapes() {
        for rotation in [0.0, 30.0, 90.0] {
            for hole in [false, true] {
                let mut p = if hole { through("1") } else { pad("1") };
                p.position = Point::new(3 * MM, -2 * MM);
                p.rotation = rotation;
                p.size = Size::new(2 * MM, 2 * MM);
                p.shape = shape.clone();
                // Under the rule, Altium would open the mask past the shape.
                p.mask_margin = None;
                if let Some(d) = &mut p.drill {
                    d.offset = Point::new(-850_000, -850_000);
                }
                let what = format!("{name} {rotation} {hole}");
                let w = library(&[footprint("A", vec![p.clone()])]);
                assert!(
                    w.diagnostics.is_empty(),
                    "{what}: {:?}",
                    messages(&w.diagnostics)
                );
                let back = read(&w.bytes, "A");
                let land = p.placed_polygons(&p.copper_on(Layer::TOP_COPPER).unwrap(), 0);
                let square = &back.pads[0];
                assert!(square.size.width >= 100_000, "{what}: {:?}", square.size);
                let half = square.size.width / 2;
                for (x, y) in [(-1, -1), (1, -1), (1, 1), (-1, 1), (0, 1), (1, 0), (0, 0)] {
                    let corner = Point::new(x * half, y * half);
                    let at = square.position + corner.rotated(Point::ZERO, rotation);
                    assert!(on_copper(&land, at), "{what}: copper at {at:?}");
                }
                assert_eq!(square.mask_margin, Some(0), "{what}");
                assert_eq!(back.zones.len(), if hole { 2 } else { 1 }, "{what}");
                if let (Some(d), Some(was)) = (&square.drill, &p.drill) {
                    let at =
                        |p: &Pad, d: &Drill| p.position + d.offset.rotated(Point::ZERO, p.rotation);
                    let (a, b) = (at(square, d), at(&p, was));
                    assert!(
                        (a.x - b.x).abs() + (a.y - b.y).abs() < 10,
                        "{what}: {a:?} {b:?}"
                    );
                }
            }
        }
    }
}

/// AT-WR-2.4: copper too narrow for a pad is left out and reported.
#[test]
fn a_shape_without_room_for_a_pad_is_reported() {
    let mut p = pad("1");
    p.size = Size::new(2 * MM, 2 * MM);
    p.shape = PadShape::Custom {
        polygons: vec![Polygon::simple(Contour::rect(
            Point::new(-MM, 500_000),
            Point::new(MM, 505_000),
        ))],
    };
    let w = library(&[footprint("A", vec![p.clone()])]);
    reports(&w.diagnostics, &["1 pad(s) of a shape too narrow"]);
    let back = read(&w.bytes, "A");
    assert_eq!((back.pads.len(), back.zones.len()), (0, 0));
    p.shape = PadShape::Custom {
        polygons: Vec::new(),
    };
    let w = library(&[footprint("A", vec![p])]);
    reports(&w.diagnostics, &["1 pad(s) of a shape too narrow"]);
}

/// AT-WR-2.4: looking for a place does not take forever on a comb of many teeth.
#[test]
fn a_shape_with_many_corners_takes_linear_time() {
    let mut comb = vec![Point::new(-MM, -MM)];
    for i in 0..20_000_i64 {
        let x = -MM + i * 100;
        comb.push(Point::new(x, if i % 4 < 2 { MM } else { -900_000 }));
    }
    comb.push(Point::new(MM, -MM));
    let mut p = pad("1");
    p.size = Size::new(2 * MM, 2 * MM);
    p.shape = PadShape::Custom {
        polygons: vec![Polygon::simple(Contour::from_points(&comb))],
    };
    let started = std::time::Instant::now();
    library(&[footprint("A", vec![p])]);
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

fn boxes(b: &Board, layer: Layer) -> Vec<(i64, i64)> {
    let own = b.graphics.iter().filter(|g| g.layer == layer);
    own.map(|g| (g.shape.bbox().width(), g.shape.bbox().height()))
        .collect()
}

/// AT-WR-2.5
#[test]
fn openings_without_copper_keep_their_margins() {
    let aperture = Pad {
        copper: None,
        mask_margin: Some(100_000),
        paste_margin: Some(-200_000),
        ..pad("")
    };
    let mut ratio = aperture.clone();
    ratio.size = Size::new(MM, 2 * MM);
    (ratio.paste_margin, ratio.paste_margin_ratio) = (None, Some(-0.1));
    let mut closed = aperture.clone();
    closed.paste_margin = Some(-MM);
    let w = library(&[
        footprint("A", vec![aperture]),
        footprint("B", vec![ratio]),
        footprint("C", vec![closed]),
    ]);
    reports(&w.diagnostics, &[]);
    let (mask, paste) = (Layer::SolderMask(Side::Top), Layer::SolderPaste(Side::Top));
    let a = read(&w.bytes, "A");
    assert_eq!(boxes(&a, mask), [(1_200_000, 1_200_000)]);
    assert_eq!(boxes(&a, paste), [(600_000, 600_000)]);
    assert_eq!(boxes(&read(&w.bytes, "B"), paste), [(800_000, 1_600_000)]);
    let c = read(&w.bytes, "C");
    assert_eq!((boxes(&c, mask).len(), boxes(&c, paste).len()), (1, 0));
}

/// AT-WR-2.10
#[test]
fn openings_that_altium_pads_lack_become_regions() {
    let mut pasted = through("1");
    pasted.paste = [true, false];
    let mut far = pad("2");
    (far.mask, far.paste) = ([true, true], [false, true]);
    let mut free = through("3");
    free.shape = shapes().remove(0).1;
    free.size = Size::new(2 * MM, 2 * MM);
    free.paste = [false, true];
    let w = library(&[
        footprint("A", vec![pasted]),
        footprint("B", vec![far]),
        footprint("C", vec![free]),
    ]);
    reports(&w.diagnostics, &[]);
    let top = |b: &Board| boxes(b, Layer::SolderPaste(Side::Top));
    let bottom = |b: &Board| boxes(b, Layer::SolderPaste(Side::Bottom));
    let a = read(&w.bytes, "A");
    assert_eq!((top(&a), bottom(&a)), (vec![(MM, MM)], vec![]));
    let b = read(&w.bytes, "B");
    // The pad's own paste stays off.
    assert_eq!(
        (b.pads[0].mask, b.pads[0].paste),
        ([true, false], [false; 2])
    );
    assert_eq!((top(&b), bottom(&b)), (vec![], vec![(MM, MM)]));
    let mask = boxes(&b, Layer::SolderMask(Side::Bottom));
    // On Altium's grid of 2.54 nm.
    assert_eq!(mask.len(), 1);
    assert!((mask[0].0 - 1_101_600).abs() < 6, "{mask:?}");
    let c = read(&w.bytes, "C");
    assert_eq!((top(&c).len(), bottom(&c).len()), (0, 1));

    // In place there is only the pad's record.
    let plain = library(&[footprint("A", vec![through("1"), pad("2")])]).bytes;
    let mut after = read(&plain, "A");
    after.pads[0].paste = [true, false];
    let w = update_footprint(&plain, "A", &after).unwrap();
    reports(&w.diagnostics, &["1 mask or paste opening(s)"]);
    let mut after = read(&plain, "A");
    after.pads[1].mask = [true, true];
    let w = update_footprint(&plain, "A", &after).unwrap();
    reports(&w.diagnostics, &["1 mask or paste opening(s)"]);
}

/// AT-WR-2.7: Altium's equal angles are a full turn.
#[test]
fn an_arc_without_a_sweep_is_a_dot_and_a_full_one_a_circle() {
    let arc = |start_angle: f64, sweep: f64| {
        let shape = Shape::Arc {
            center: Point::ZERO,
            radius: 5 * MM,
            start_angle,
            sweep,
        };
        let mut b = footprint("A", vec![pad("1")]);
        b.graphics
            .push(drawing(Layer::Silkscreen(Side::Top), shape));
        let w = library(&[b]);
        let shape = read(&w.bytes, "A").graphics.pop().map(|g| g.shape);
        (w, shape)
    };
    for sweep in [0.0, -0.0] {
        let (w, shape) = arc(90.0, sweep);
        reports(&w.diagnostics, &[]);
        let end = Point::new(0, 5 * MM);
        let dot = Shape::Line { start: end, end };
        assert_eq!(shape, Some(dot), "{sweep}");
    }
    for sweep in [360.0, -360.0, 720.0] {
        let (w, shape) = arc(30.0, sweep);
        reports(&w.diagnostics, &[]);
        let circle = matches!(shape, Some(Shape::Circle { radius, .. }) if radius == 5 * MM);
        assert!(circle, "{sweep}: {shape:?}");
    }
    for (start, sweep) in [(f64::NAN, 90.0), (0.0, f64::INFINITY)] {
        let (w, shape) = arc(start, sweep);
        reports(&w.diagnostics, &["1 angle(s) that are not numbers"]);
        assert_eq!(shape, None);
    }
}

/// AT-WR-2.12, AT-WR-4.2
#[test]
fn a_courtyard_added_to_a_library_is_one() {
    let courtyard = Layer::Courtyard(Side::Top);
    let with = |name: &str, layer: Layer| {
        let mut b = footprint(name, vec![pad("1")]);
        b.graphics.push(drawing(layer, line()));
        b
    };
    let new = with("NEW", courtyard);
    let old = library(&[footprint("OLD", vec![pad("1")])]).bytes;
    let w = put_footprint(Some(&old), &new, &LibraryOptions::default(), false).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(read(&w.bytes, "NEW").graphics[0].layer, courtyard);
    // Again, and one with another role.
    let more = with("MORE", Layer::Fabrication(Side::Bottom));
    let w = put_footprint(Some(&w.bytes), &more, &LibraryOptions::default(), false).unwrap();
    reports(&w.diagnostics, &[]);
    let w = put_footprint(
        Some(&w.bytes),
        &with("LAST", courtyard),
        &LibraryOptions::default(),
        false,
    )
    .unwrap();
    reports(&w.diagnostics, &[]);
    for (name, layer) in [
        ("NEW", courtyard),
        ("LAST", courtyard),
        ("MORE", Layer::Fabrication(Side::Bottom)),
    ] {
        assert_eq!(read(&w.bytes, name).graphics[0].layer, layer, "{name}");
    }

    // Another footprint draws on that layer already, which would become a courtyard.
    let taken = library(&[with("OLD", Layer::Mechanical(15))]).bytes;
    let w = put_footprint(Some(&taken), &new, &LibraryOptions::default(), false).unwrap();
    reports(&w.diagnostics, &["1 assembly or courtyard role(s)"]);
    assert_eq!(
        read(&w.bytes, "NEW").graphics[0].layer,
        Layer::Mechanical(15)
    );
    assert_eq!(
        read(&w.bytes, "OLD").graphics[0].layer,
        Layer::Mechanical(15)
    );
    // Unless it is the one that goes.
    let w = put_footprint(
        Some(&taken),
        &with("OLD", courtyard),
        &LibraryOptions::default(),
        true,
    )
    .unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(read(&w.bytes, "OLD").graphics[0].layer, courtyard);

    // The library has its courtyard on another layer.
    let text = b"MECHKIND=CourtyardTop";
    let library_data = {
        let held = library(&[with("OLD", courtyard)]).bytes;
        let mut data = stream(&held, "/Library/Data");
        let from = data.windows(8).position(|w| w == b"16908303").unwrap();
        // Mechanical 15 becomes mechanical 5, and the other way round.
        data[from..from + 8].copy_from_slice(b"16908293");
        assert!(data.windows(text.len()).any(|w| w == text));
        with_stream(&held, "/Library/Data", &data)
    };
    let w = put_footprint(Some(&library_data), &new, &LibraryOptions::default(), false).unwrap();
    reports(&w.diagnostics, &[]);
    assert_eq!(read(&w.bytes, "NEW").graphics[0].layer, courtyard);
}

/// AT-WR-2.12
#[test]
fn drawings_on_a_layer_with_a_role_are_reported() {
    let mut both = footprint("A", vec![pad("1")]);
    for layer in [Layer::Fabrication(Side::Top), Layer::Mechanical(13)] {
        both.graphics.push(drawing(layer, line()));
    }
    let w = library(&[both]);
    reports(&w.diagnostics, &["1 own layer(s) of drawings"]);

    // A courtyard drawn as an area only.
    let mut area = footprint("A", vec![pad("1")]);
    area.zones.push(Zone {
        settings: None,
        layer: Layer::Courtyard(Side::Top),
        net: None,
        outline: Contour::rect(Point::new(-MM, -MM), Point::new(MM, MM)),
        holes: Vec::new(),
        fill: Vec::new(),
        priority: 0,
        keepout: None,
        component: Some(0),
        name: None,
        id: None,
    });
    let w = library(&[area]);
    reports(&w.diagnostics, &[]);
    let layer = read(&w.bytes, "A").graphics[0].layer;
    assert_eq!(layer, Layer::Courtyard(Side::Top));

    // Mechanical 13 of a library saved by Altium holds other things.
    let mut b = footprint("NEW", vec![pad("1")]);
    b.graphics
        .push(drawing(Layer::Fabrication(Side::Top), line()));
    let w = put_footprint(Some(SAVED), &b, &LibraryOptions::default(), false).unwrap();
    let layer = read(&w.bytes, "NEW").graphics[0].layer;
    assert_eq!(
        w.diagnostics.is_empty(),
        layer == Layer::Fabrication(Side::Top),
        "{layer:?} {:?}",
        messages(&w.diagnostics)
    );
}

/// The names in the library's list.
fn listed(bytes: &[u8]) -> Vec<String> {
    let data = stream(bytes, "/Library/Data");
    let int = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    let mut at = 4 + int(0);
    let count = int(at);
    at += 4;
    let mut out = Vec::new();
    for _ in 0..count {
        let len = int(at);
        out.push(String::from_utf8_lossy(&data[at + 5..at + 4 + len]).into_owned());
        at += 4 + len;
    }
    assert_eq!(at, data.len());
    out.sort();
    out
}

/// AT-WR-2.2, AT-WR-4.5
#[test]
fn no_two_footprints_have_one_name_in_the_lists() {
    let (omega, plain) = ("R\u{3a9}", "R_");
    let one = |name: &str| footprint(name, vec![pad("1")]);
    let contents = |bytes: &[u8]| {
        let data = stream(bytes, "/Library/ComponentParamsTOC/Data");
        String::from_utf8_lossy(&data).matches("Name=").count()
    };
    let check = |bytes: &[u8], diagnostics: &[Diagnostic], what: &str| {
        assert_eq!(listed(bytes), ["R_", "R_~1"], "{what}");
        reports(diagnostics, &["lists this footprint as R_~1"]);
        for name in [omega, plain] {
            let left = remove_footprint(bytes, name).unwrap();
            assert_eq!((listed(&left).len(), contents(&left)), (1, 1), "{what}");
            let other = if name == omega { plain } else { omega };
            read(&left, other);
            // It can come back.
            let again =
                put_footprint(Some(&left), &one(name), &LibraryOptions::default(), false).unwrap();
            assert_eq!(listed(&again.bytes).len(), 2, "{what}");
        }
        let kept =
            put_footprint(Some(bytes), &one(plain), &LibraryOptions::default(), true).unwrap();
        assert_eq!(listed(&kept.bytes), ["R_", "R_~1"], "{what}");
    };
    let new = library(&[one(omega), one(plain)]);
    check(&new.bytes, &new.diagnostics, "omega first");
    let new = library(&[one(plain), one(omega)]);
    check(&new.bytes, &new.diagnostics, "omega last");
    let lone = library(&[one(omega)]).bytes;
    let added = put_footprint(Some(&lone), &one(plain), &LibraryOptions::default(), false).unwrap();
    check(&added.bytes, &added.diagnostics, "added");
    let other = put_footprint(Some(&lone), &one("B"), &LibraryOptions::default(), false)
        .unwrap()
        .bytes;
    let mut b = read(&other, "B");
    b.components[0].footprint = plain.into();
    let renamed = update_footprint(&other, "B", &b).unwrap();
    check(&renamed.bytes, &renamed.diagnostics, "renamed");
}

/// AT-WR-2.1
#[test]
fn an_empty_description_gives_way_to_the_next_one() {
    let mut b = footprint("A", vec![pad("1")]);
    let properties = &mut b.components[0].properties;
    properties.insert("Description".into(), "~".into());
    properties.insert("ki_description".into(), "0603 resistor".into());
    let w = library(&[b]);
    let part = &read(&w.bytes, "A").components[0];
    assert_eq!(part.properties["Description"], "0603 resistor");
}

/// AT-WR-2.1, AT-WR-2.10
#[test]
fn characters_that_end_a_field_are_reported() {
    let mut b = footprint("A|B", vec![pad("A|1")]);
    let properties = &mut b.components[0].properties;
    properties.insert("Description".into(), "one\ntwo".into());
    let w = library(&[b]);
    reports(&w.diagnostics, &["in the name", "in the description"]);
    // A pad's number has no such character.
    assert_eq!(read(&w.bytes, "A B").pads[0].number, "A|1");

    let old = library(&[footprint("C", vec![pad("1")])]).bytes;
    let mut b = read(&old, "C");
    b.components[0].footprint = "D|E".into();
    let w = update_footprint(&old, "C", &b).unwrap();
    reports(&w.diagnostics, &["in the name"]);
    read(&w.bytes, "D E");
    b.components[0].footprint = String::new();
    let w = update_footprint(&old, "C", &b).unwrap();
    reports(&w.diagnostics, &["keeps this one"]);
    read(&w.bytes, "C");
    let mut b = read(&old, "C");
    let properties = &mut b.components[0].properties;
    properties.insert("Description".into(), "one|two".into());
    let w = update_footprint(&old, "C", &b).unwrap();
    reports(&w.diagnostics, &["in the description"]);
}

/// AT-WR-2.3
#[test]
fn a_circle_is_as_wide_as_its_longer_side() {
    let mut p = pad("1");
    (p.shape, p.size) = (PadShape::Circle, Size::new(2 * MM, MM));
    let w = library(&[footprint("A", vec![p])]);
    let back = read(&w.bytes, "A").pads.remove(0);
    assert_eq!(back.shape, PadShape::Circle);
    assert_eq!(back.size, Size::new(2 * MM, 2 * MM));
}

/// AT-WR-2.10
#[test]
fn what_is_past_the_coordinates_is_left_out_and_reported() {
    let far = 6_000 * MM;
    let mut p = pad("1");
    p.position = Point::new(far, 0);
    let mut b = footprint("A", vec![p, pad("2")]);
    let silk = Layer::Silkscreen(Side::Top);
    let at = Point::new(0, -far);
    b.graphics = vec![
        drawing(silk, Shape::Line { start: at, end: at }),
        drawing(
            silk,
            Shape::Circle {
                center: Point::ZERO,
                radius: far,
            },
        ),
        drawing(silk, line()),
    ];
    let mut area = drawing(
        silk,
        Shape::Rect {
            min: at,
            max: Point::ZERO,
            corner_radius: 0,
        },
    );
    (area.filled, area.stroke.width) = (true, 0);
    b.graphics.push(area);
    let w = library(&[b]);
    reports(
        &w.diagnostics,
        &["4 item(s) more than 5.4 m from the origin"],
    );
    let back = read(&w.bytes, "A");
    assert_eq!((back.pads.len(), back.graphics.len()), (1, 1));

    let mut b = read(&w.bytes, "A");
    b.pads[0].position.x = far;
    assert!(update_footprint(&w.bytes, "A", &b).is_err());
}

/// AT-WR-1.1
#[test]
fn a_pad_angle_that_is_no_number_is_reported() {
    let mut p = pad("1");
    p.rotation = f64::NAN;
    let w = library(&[footprint("A", vec![p])]);
    reports(&w.diagnostics, &["1 angle(s) of pads"]);
    assert_eq!(read(&w.bytes, "A").pads[0].rotation, 0.0);
}

/// AT-WR-2.9
#[test]
fn a_model_without_an_extension_stays_a_step_model() {
    let mut b = footprint("A", vec![pad("1")]);
    b.components[0].models = vec![Model3d {
        source: ModelSource::Embedded {
            name: "body".into(),
            data: Arc::from(&b"ISO-10303-21;"[..]),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    }];
    let w = library(&[b]);
    reports(&w.diagnostics, &["1 model name(s) with .step added"]);
    let back = read(&w.bytes, "A");
    assert_eq!(back.components[0].models[0].format, ModelFormat::Step);
    reports(&library(&[back]).diagnostics, &[]);
}

/// AT-WR-2.6: a ratio of a long, narrow pad leaves the opening that KiCad makes.
#[test]
fn a_relative_paste_margin_keeps_the_opening_of_a_narrow_pad() {
    let mut narrow = pad("1");
    narrow.size = Size::new(1_475_000, 300_000);
    narrow.paste_margin_ratio = Some(-0.125);
    let w = library(&[footprint("A", vec![narrow.clone()])]);
    reports(&w.diagnostics, &[]);
    let a = read(&w.bytes, "A");
    assert_eq!(a.pads[0].paste, [false; 2]);
    let paste = boxes(&a, Layer::SolderPaste(Side::Top));
    assert_eq!(paste.len(), 1);
    assert!(
        (paste[0].0 - 1_106_250).abs() < 6 && (paste[0].1 - 225_000).abs() < 6,
        "{paste:?}"
    );

    // A pad that changes in place has no region, and keeps an opening too.
    let plain = Pad {
        paste_margin_ratio: None,
        ..narrow
    };
    let old = library(&[footprint("A", vec![plain])]);
    let mut after = read(&old.bytes, "A");
    after.pads[0].paste_margin_ratio = Some(-0.125);
    let changed = update_footprint(&old.bytes, "A", &after).unwrap();
    reports(&changed.diagnostics, &["1 different paste margin(s)"]);
    let own = &read(&changed.bytes, "A").pads[0];
    assert_eq!(own.paste, [true, false]);
    assert!((own.paste_margin.unwrap() + 37_500).abs() < 6);

    // A positive ratio plus a fixed reduction can already close the short side.
    after.pads[0].paste_margin_ratio = Some(0.125);
    after.pads[0].paste_margin = Some(-200_000);
    assert_eq!(after.pads[0].paste_polygons(Side::Top), Vec::new());
    let closed = update_footprint(&old.bytes, "A", &after).unwrap();
    reports(&closed.diagnostics, &["1 different paste margin(s)"]);
    assert_eq!(read(&closed.bytes, "A").pads[0].paste, [false; 2]);
}

/// AT-WR-2.4: inner layers have only the pad itself, which has to keep its ring.
#[test]
fn a_drilled_pad_of_its_own_shape_keeps_the_ring_around_its_hole() {
    let mut cut = through("1");
    cut.size = Size::new(1_700_000, 1_700_000);
    cut.shape = PadShape::Chamfered {
        chamfer: 300_000,
        corners: [true, false, false, false],
        corner_radius: 0,
    };
    let hole = cut.drill.as_mut().unwrap();
    hole.diameter = MM;
    let mut slot = cut.clone();
    slot.size = Size::new(3 * MM, 3 * MM);
    slot.rotation = 30.0;
    let hole = slot.drill.as_mut().unwrap();
    (hole.slot_length, hole.slot_rotation) = (Some(2 * MM), 45.0);
    hole.offset = Point::new(100_000, 0);
    let w = library(&[
        footprint("A", vec![cut]),
        footprint("B", vec![slot.clone()]),
    ]);
    reports(&w.diagnostics, &[]);
    let land = &read(&w.bytes, "A").pads[0];
    assert_eq!(land.shape, PadShape::Circle);
    assert!(
        (1_690_000..=1_700_000).contains(&land.size.width),
        "{:?}",
        land.size
    );

    let land = &read(&w.bytes, "B").pads[0];
    let hole = land.drill.as_ref().unwrap();
    assert!(
        land.size.width > 2 * MM && land.size.height > MM,
        "{:?}",
        land.size
    );
    // The hole stays where it was and as it was turned.
    assert!((land.rotation + hole.slot_rotation - 75.0).abs() < 1e-6);
    let place = slot.position + hole_offset(&slot);
    let now = land.position + hole_offset(land);
    assert!(
        (now.x - place.x).abs() < 6 && (now.y - place.y).abs() < 6,
        "{now:?}"
    );
}

fn hole_offset(pad: &Pad) -> Point {
    let drill = pad.drill.as_ref().unwrap();
    drill.offset.rotated(Point::ZERO, pad.rotation)
}
