//! Printed copper in a footprint library: inner layers, openings of the board and net ties.

use std::io::{Cursor, Read as _, Write as _};

use altium_tools::library::{put_footprint, read_footprint, update_footprint};
use altium_tools::read_pcblib;
use altium_tools::write::{LibraryOptions, pcblib};
use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component, Graphic, Pad, PadShape, Track, Via};
use ecad_model::geometry::{Contour, Coord, Point, Polygon, Shape, Size, Stroke};
use ecad_model::layer::{Layer, LayerSpan};

const SAVED: &[u8] = include_bytes!("samples/Simple.PcbLib");
const MM: Coord = 1_000_000;

const fn at(x: Coord, y: Coord) -> Point {
    Point::new(x * MM, y * MM)
}

fn pad(number: &str, layer: Layer, position: Point) -> Pad {
    Pad {
        component: Some(0),
        number: number.into(),
        position,
        size: Size::new(MM, MM),
        shape: PadShape::Rect,
        copper: Some(LayerSpan {
            from: layer,
            to: layer,
        }),
        ..Pad::default()
    }
}

fn track(layer: Layer, start: Point, end: Point) -> Track {
    Track {
        component: Some(0),
        ..Track::new(layer, MM / 5, Shape::Line { start, end })
    }
}

/// A coil on four layers around an opening.
fn coil() -> Board {
    let plate = Polygon {
        outline: Contour::rect(at(8, 0), at(12, 4)),
        holes: vec![Contour::rect(at(9, 1), at(10, 2))],
    };
    Board {
        components: vec![Component {
            footprint: "Coil".into(),
            net_ties: vec![vec!["1".into(), "2".into()]],
            ..Component::default()
        }],
        pads: vec![
            pad("1", Layer::TOP_COPPER, at(0, 0)),
            pad("2", Layer::Copper(2), at(5, 0)),
        ],
        tracks: vec![
            track(Layer::TOP_COPPER, at(0, 0), at(3, 0)),
            track(Layer::Copper(1), at(3, 0), at(3, 3)),
        ],
        graphics: vec![Graphic {
            component: Some(0),
            filled: true,
            ..Graphic::new(Layer::Copper(2), Shape::Polygon(plate), Stroke::default())
        }],
        cutouts: vec![Contour::circle(at(20, 0), 2 * MM)],
        ..Board::default()
    }
}

fn copper(board: &Board) -> Vec<(Layer, i64)> {
    let tracks = board.tracks.iter().map(|t| (t.layer, t.shape.bbox()));
    let drawn = board.graphics.iter().map(|g| (g.layer, g.shape.bbox()));
    // A filled shape on copper is read as a zone.
    let zones = board.zones.iter().map(|z| (z.layer, z.outline.bbox()));
    let all = tracks.chain(drawn).chain(zones);
    let all = all.filter(|(layer, _)| layer.is_copper());
    let mut all: Vec<_> = all.map(|(l, b)| (l, (b.max.x + 500) / 1000)).collect();
    all.sort_by_key(|&(layer, x)| (x, format!("{layer:?}")));
    all
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<&str> {
    diagnostics.iter().map(|d| d.code.as_str()).collect()
}

fn holds_the_coil(back: &Board) {
    let pads: Vec<_> = back
        .pads
        .iter()
        .map(|p| (p.number.as_str(), p.copper.unwrap().from))
        .collect();
    assert_eq!(pads, [("1", Layer::TOP_COPPER), ("2", Layer::Copper(2))]);
    assert_eq!(
        copper(back),
        copper(&coil()),
        "tracks and shapes stay on their layers"
    );
    assert_eq!(back.copper_layer_count, 4);
    let [cutout] = back.cutouts.as_slice() else {
        panic!("one opening expected: {:?}", back.cutouts);
    };
    let size = cutout.bbox();
    assert!((size.max.x - 22 * MM).abs() < 1_000, "{size:?}");
    assert_eq!(back.components[0].net_ties, [["1", "2"]]);
}

/// AT-WR-2.7, AT-WR-2.12, AT-WR-2.21, AT-WR-2.22
#[test]
fn a_new_library_holds_copper_on_inner_layers_openings_and_net_ties() {
    let written = pcblib(&[coil()], &LibraryOptions::default());
    assert_eq!(written.diagnostics, []);
    let back = read_pcblib("", &written.bytes).unwrap();
    assert_eq!(back.diagnostics, []);
    holds_the_coil(&back.footprints[0]);
    let names: Vec<_> = back.footprints[0]
        .layers
        .iter()
        .filter(|l| l.layer.is_copper())
        .map(|l| l.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["Top Layer", "Mid-Layer 1", "Mid-Layer 2", "Bottom Layer"]
    );
}

/// AT-WR-2.7, AT-FPL-2.9: the library has two copper layers.
#[test]
fn a_library_of_two_layers_takes_copper_on_mid_layers() {
    let changed = put_footprint(Some(SAVED), &coil(), &LibraryOptions::default(), false).unwrap();
    assert_eq!(changed.diagnostics, []);
    holds_the_coil(&changed.item);
}

/// AT-WR-2.22
#[test]
fn a_net_tie_of_some_pads_joins_all_and_is_reported() {
    let mut board = coil();
    board.pads.push(pad("3", Layer::TOP_COPPER, at(0, 5)));
    let written = pcblib(&[board], &LibraryOptions::default());
    assert_eq!(
        codes(&written.diagnostics),
        ["altium.lib.net-tie-approximated"]
    );
    let back = read_pcblib("", &written.bytes).unwrap();
    assert_eq!(back.footprints[0].components[0].net_ties, [["1", "2", "3"]]);
}

/// AT-WR-2.22, AT-FPL-2.10
#[test]
fn a_net_tie_can_be_out_of_the_bill_of_materials() {
    let mut board = coil();
    board.components[0].exclude_from_bom = true;
    let written = pcblib(&[board], &LibraryOptions::default());
    let back = read_pcblib("", &written.bytes).unwrap();
    let part = &back.footprints[0].components[0];
    assert!(part.exclude_from_bom);
    assert_eq!(part.net_ties, [["1", "2"]]);
}

/// AT-WR-2.22, AT-WR-5.1
#[test]
fn a_footprint_becomes_a_net_tie_and_a_standard_one_again_in_place() {
    let mut plain = coil();
    plain.components[0].net_ties.clear();
    let library = pcblib(&[plain], &LibraryOptions::default()).bytes;
    let mut part = read_footprint(&library, "Coil").unwrap().item;
    assert_eq!(part.components[0].net_ties, [[""; 0]; 0]);

    part.components[0].net_ties = vec![vec!["1".into(), "2".into()]];
    let tied = update_footprint(&library, "Coil", &part).unwrap();
    assert_eq!(tied.diagnostics, []);
    assert_eq!(tied.item.components[0].net_ties, [["1", "2"]]);

    part.components[0].net_ties.clear();
    let free = update_footprint(&tied.bytes, "Coil", &part).unwrap();
    assert_eq!(free.diagnostics, []);
    assert_eq!(free.item.components[0].net_ties, [[""; 0]; 0]);
}

/// AT-WR-2.21
#[test]
fn the_edge_of_an_opening_is_not_reported_as_a_lost_drawing() {
    let mut board = coil();
    let edge = Shape::Circle {
        center: at(20, 0),
        radius: 2 * MM,
    };
    board
        .graphics
        .push(Graphic::new(Layer::BoardOutline, edge, Stroke::default()));
    let written = pcblib(&[board], &LibraryOptions::default());
    assert_eq!(written.diagnostics, []);
}

/// AT-WR-2.21
#[test]
fn an_edge_that_closes_nothing_is_reported_beside_an_opening() {
    let mut board = coil();
    let edge = |shape| Graphic::new(Layer::BoardOutline, shape, Stroke::default());
    // The four sides of the opening, and a line that is part of nothing.
    let opening = &board.cutouts[0];
    let corners: Vec<Point> = opening.flatten(1_000.0);
    let sides = corners.iter().zip(corners.iter().cycle().skip(1));
    let sides = sides.map(|(&start, &end)| edge(Shape::Line { start, end }));
    let sides: Vec<Graphic> = sides.collect();
    board.graphics.extend(sides);
    let written = pcblib(&[board.clone()], &LibraryOptions::default());
    assert_eq!(written.diagnostics, []);
    board.graphics.push(edge(Shape::Line {
        start: at(-5, -5),
        end: at(40, -5),
    }));
    let written = pcblib(&[board], &LibraryOptions::default());
    assert_eq!(
        codes(&written.diagnostics),
        ["altium.lib.layer-not-written"]
    );
    assert_eq!(written.diagnostics[0].count, Some(1));
}

/// AT-WR-2.22, AT-WR-5.3, AT-FPL-2.10
#[test]
fn a_part_stays_out_of_the_bill_of_materials_without_its_net_tie() {
    let mut board = coil();
    board.components[0].exclude_from_bom = true;
    let library = pcblib(&[board], &LibraryOptions::default()).bytes;
    let mut part = read_footprint(&library, "Coil").unwrap().item;
    part.components[0].net_ties.clear();
    let free = update_footprint(&library, "Coil", &part).unwrap();
    assert_eq!(free.diagnostics, []);
    let own = &free.item.components[0];
    assert_eq!(own.net_ties, [[""; 0]; 0]);
    assert!(own.exclude_from_bom);

    // A new library holds the same, and the part can go back into the bill of materials.
    let new = pcblib(&[free.item], &LibraryOptions::default()).bytes;
    let mut part = read_footprint(&new, "Coil").unwrap().item;
    assert!(part.components[0].exclude_from_bom);
    part.components[0].exclude_from_bom = false;
    let listed = update_footprint(&new, "Coil", &part).unwrap();
    assert_eq!(listed.diagnostics, []);
    assert!(!listed.item.components[0].exclude_from_bom);
}

/// AT-FPL-2.9: the library has two copper layers.
#[test]
fn a_via_keeps_its_lands_on_mid_layers_that_the_library_lacks() {
    let mut board = coil();
    board.vias.push(Via {
        layer_diameters: vec![(Layer::Copper(2), 2 * MM)],
        component: Some(0),
        ..Via::new(at(5, 8), MM, MM / 2)
    });
    let changed = put_footprint(Some(SAVED), &board, &LibraryOptions::default(), false).unwrap();
    assert_eq!(
        changed.item.vias[0].layer_diameters,
        [(Layer::Copper(2), 2 * MM)]
    );
}

/// AT-WR-5.7: an internal plane takes the number of its layer, so the mid layers after it move.
#[test]
fn a_pad_on_an_inner_layer_changes_beside_internal_planes() {
    let library = pcblib(&[coil()], &LibraryOptions::default()).bytes;
    let mut file = cfb::CompoundFile::open(Cursor::new(library)).unwrap();
    let mut data = Vec::new();
    let mut stream = file.open_stream("/Library/Data").unwrap();
    stream.read_to_end(&mut data).unwrap();
    drop(stream);
    // Mid-Layer 1 becomes Internal Plane 1, and Mid-Layer 2 the first mid layer.
    let text: String = data.iter().map(|&b| char::from(b)).collect();
    let text = text
        .replacen("LAYERID=16777218|", "LAYERID=16842753|", 1)
        .replacen("LAYERID=16777219|", "LAYERID=16777218|", 1);
    let data: Vec<u8> = text.chars().map(|c| c as u8).collect();
    let mut stream = file.create_stream("/Library/Data").unwrap();
    stream.write_all(&data).unwrap();
    drop(stream);
    let library = file.into_inner().into_inner();
    let mut other = coil();
    other.components[0].footprint = "Other".into();
    other.components[0].net_ties.clear();
    let library = put_footprint(Some(&library), &other, &LibraryOptions::default(), false);
    let library = library.unwrap().bytes;
    let mut part = read_footprint(&library, "Other").unwrap().item;
    let inner = part.pads.iter().position(|p| p.number == "2").unwrap();
    let on = part.pads[inner].copper.unwrap().from;
    assert_eq!(on, Layer::Copper(2));
    part.pads[inner].size = Size::new(2 * MM, MM);
    part.pads[0].copper = part.pads[inner].copper;
    part.pads.push(pad("3", Layer::Copper(2), at(9, 9)));
    let changed = update_footprint(&library, "Other", &part).unwrap();
    assert_eq!(changed.diagnostics, []);
    let pads = |b: &Board| -> Vec<_> { b.pads.iter().map(|p| (p.copper, p.size)).collect() };
    assert_eq!(pads(&changed.item), pads(&part));
}
