//! Binary record regressions for the board reader, built from synthetic documents.

mod source;

use std::io::{Cursor, Write as _};

use ecad_model::Design;
use ecad_model::board::{Board, KeepOut, PadShape, ViaProtection};
use ecad_model::geometry::{Point, Shape};
use ecad_model::layer::{Layer, Side};

const MIL: i64 = 25_400;

fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

/// Writes a compound file with one `<storage>/Data` stream per entry.
fn compound(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for &(name, bytes) in streams {
        let path = if name.contains('/') {
            name.to_owned()
        } else {
            format!("{name}/Data")
        };
        let storage = &path[..path.rfind('/').unwrap()];
        if !cf.exists(storage) {
            cf.create_storage_all(storage).unwrap();
        }
        cf.create_stream(&path).unwrap().write_all(bytes).unwrap();
    }
    cf.into_inner().into_inner()
}

fn read_doc(streams: &[(&str, &[u8])], board_props: &str) -> Design {
    let mut props = Vec::new();
    block(&mut props, board_props.as_bytes());
    let mut all = streams.to_vec();
    all.push(("Board6", &props));
    altium_tools::read_pcbdoc("records.PcbDoc", &compound(&all)).unwrap()
}

fn read_board(streams: &[(&str, &[u8])]) -> Board {
    read_doc(
        streams,
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    )
    .board
    .unwrap()
}

fn pairs(out: &mut Vec<u8>, points: &[(f64, f64)]) {
    out.extend(u32::try_from(points.len()).unwrap().to_le_bytes());
    for (x, y) in points {
        out.extend((x * 10_000.0).to_le_bytes());
        out.extend((y * 10_000.0).to_le_bytes());
    }
}

fn square(x: f64, y: f64, size: f64) -> [(f64, f64); 4] {
    [(x, y), (x + size, y), (x + size, y + size), (x, y + size)]
}

/// The 18-byte head of a region or body record: layer, flags, net, polygon, component, five
/// unknown bytes, the hole count at offset 14 and two more bytes.
fn region_head(layer: u8, holes: u16) -> Vec<u8> {
    let mut head = vec![0; 18];
    head[0] = layer;
    head[3..5].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    head[5..7].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    head[7..9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    head[14..16].copy_from_slice(&holes.to_le_bytes());
    head
}

/// A plain-vertex region record (type byte included) with `holes` square holes.
fn plain_region(
    layer: u8,
    props: &str,
    outline: &[(f64, f64)],
    holes: &[[(f64, f64); 4]],
) -> Vec<u8> {
    let mut record = region_head(layer, u16::try_from(holes.len()).unwrap());
    block(&mut record, format!("{props}\0").as_bytes());
    pairs(&mut record, outline);
    for hole in holes {
        pairs(&mut record, hole);
    }
    let mut out = vec![11];
    block(&mut out, &record);
    out
}

#[test]
fn a_shape_based_circle_is_not_a_pair_of_degenerate_corners() {
    let mut record = region_head(1, 0);
    block(&mut record, b"|KIND=0|");
    // One arc and the explicit copy of vertex zero at the end.
    record.extend(1_u32.to_le_bytes());
    for _ in 0..2 {
        record.push(1);
        record.extend(100_000_i32.to_le_bytes());
        record.extend([0; 12]);
        record.extend(100_000_i32.to_le_bytes());
        record.extend(0_f64.to_le_bytes());
        record.extend(360_f64.to_le_bytes());
    }
    let mut stream = vec![11];
    block(&mut stream, &record);
    let board = read_board(&[("ShapeBasedRegions6", &stream)]);
    let outline = &board.zones[0].fill[0].outline;
    assert_eq!(outline.segments.len(), 1);
    assert_eq!(outline.bbox().width(), 20 * MIL);
    assert_eq!(outline.bbox().height(), 20 * MIL);
}

#[test]
fn region_hole_count_is_read_at_offset_14() {
    // AP1: 300 holes do not fit a byte; the count sits in the u16 at offset 14.
    let holes: Vec<_> = (0..300)
        .map(|i| {
            square(
                f64::from(i % 20) * 10.0 + 2.0,
                f64::from(i / 20) * 10.0 + 2.0,
                5.0,
            )
        })
        .collect();
    let mut record = region_head(1, 300);
    // A non-zero byte just before the count must not leak into it.
    record[13] = 0x5A;
    block(&mut record, b"|KIND=0|\0");
    // Shape-based outline: count + 1 vertices of 37 bytes.
    let outline = square(0.0, 0.0, 200.0);
    record.extend(4_u32.to_le_bytes());
    for (x, y) in outline.iter().chain(&outline[..1]) {
        record.push(0);
        record.extend(((x * 10_000.0) as i32).to_le_bytes());
        record.extend(((y * 10_000.0) as i32).to_le_bytes());
        record.extend([0; 28]);
    }
    for hole in &holes {
        pairs(&mut record, hole);
    }
    let mut stream = vec![11];
    block(&mut stream, &record);
    let board = read_board(&[("ShapeBasedRegions6", &stream)]);
    assert_eq!(board.zones.len(), 1);
    let fill = &board.zones[0].fill[0];
    assert_eq!(fill.holes.len(), 300);
    assert_eq!(board.zones[0].holes, fill.holes);
    assert!(fill.holes.iter().all(|h| h.segments.len() >= 3));
    assert_eq!(fill.outline.bbox().width(), 200 * MIL);
}

#[test]
fn keepout_region_excludes_its_holes_from_the_restricted_area() {
    let mut region = plain_region(
        74,
        "|KIND=0|",
        &square(0.0, 0.0, 50.0),
        &[square(10.0, 10.0, 20.0)],
    );
    region[5 + 2] = 2;
    let board = read_board(&[("Regions6", &region)]);
    let zone = &board.zones[0];
    assert_eq!(zone.layer, Layer::KeepOut);
    assert!(zone.keepout.is_some() && zone.fill.is_empty());
    assert_eq!(zone.holes.len(), 1);
    assert_eq!(zone.holes[0].bbox().width(), 20 * MIL);
}

#[test]
fn library_metadata_is_case_insensitive_and_uses_the_same_unicode_as_the_board() {
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(text(&TextRec::default(), "?"));
    data.extend(text(
        &TextRec {
            wide_index: 1,
            ..TextRec::default()
        },
        "fallback",
    ));
    let mut params = Vec::new();
    block(&mut params, b"|PATTERN=Legacy|UNICODE__PATTERN=937,49|DESCRIPTION=?|UNICODE__DESCRIPTION=55357,56481,0|");
    block(&mut params, b"|PATTERN=Other|DESCRIPTION=Later|");
    let mut wide = Vec::new();
    block(
        &mut wide,
        b"|ENCODEDTEXT0=128161,937,0,|ENCODEDTEXT1=55357,65|",
    );
    let bytes = compound(&[
        ("LIBRARY", &[]),
        ("fileversioninfo", &[]),
        ("FP", &data),
        ("FP/Parameters", &params),
        ("FP/WideStrings", &wide),
    ]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    assert_eq!(design.footprints.len(), 1);
    let fp = &design.footprints[0];
    let c = &fp.components[0];
    assert_eq!(c.footprint, "Ω1");
    assert_eq!(
        altium_tools::library::footprint_names(&bytes).unwrap(),
        ["Ω1"]
    );
    let one = altium_tools::library::read_footprint(&bytes, "Ω1").unwrap();
    assert_eq!(one.item.components[0], *c);
    assert_eq!(c.properties["description"], "\u{1f4a1}");
    assert_eq!(fp.texts[0].text.text, "\u{1f4a1}Ω");
    assert_eq!(fp.texts[1].text.text, "fallback");
}

#[test]
fn library_regions_and_bodies_use_plain_vertices() {
    // AP2: footprint streams in a PcbLib store `count` pairs of f64, not 37-byte vertices.
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(plain_region(
        57,
        "|KIND=0|",
        &square(-10.0, -10.0, 20.0),
        &[],
    ));
    let mut body = region_head(57, 0);
    block(
        &mut body,
        b"|MODEL.MODELTYPE=0|MODEL.EXTRUDED.MAXZ=10mil|\0",
    );
    pairs(&mut body, &square(-5.0, -5.0, 10.0));
    data.push(12);
    block(&mut data, &body);
    let bytes = compound(&[("FP", &data)]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    let fp = &design.footprints[0];
    let Shape::Polygon(poly) = &fp.graphics[0].shape else {
        panic!("region graphic expected")
    };
    assert_eq!(poly.outline.segments.len(), 4);
    let bb = poly.outline.bbox();
    assert_eq!(
        (bb.min, bb.max),
        (
            Point::new(-10 * MIL, -10 * MIL),
            Point::new(10 * MIL, 10 * MIL)
        )
    );
    let ecad_model::board::ModelSource::Extruded { outline, .. } =
        &fp.components[0].models[0].source
    else {
        panic!("extruded body expected")
    };
    assert_eq!(outline.bbox().width(), 10 * MIL);
    assert_eq!(outline.bbox().center(), Point::ZERO);
}

#[test]
fn board_regions_ignore_the_shape_based_property() {
    // AP19: a `BoardRegions` record marked ISSHAPEBASED=TRUE still holds plain vertices.
    let props = concat!(
        "|V9_SUBSTACK0_ID={R}|V9_SUBSTACK0_NAME=Rigid|V9_SUBSTACK0_ISFLEX=FALSE",
        "|V9_SUBSTACK1_ID={F}|V9_SUBSTACK1_NAME=Flex|V9_SUBSTACK1_ISFLEX=TRUE",
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil|V9_STACK_LAYER0_{R}CONTEXT=0",
        "|V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=10mil|V9_STACK_LAYER1_{F}CONTEXT=1",
        "|V9_STACK_LAYER2_LAYERID=65537|V9_STACK_LAYER2_COPTHICK=1mil|PLANE1NETNAME=GND",
        "|V9_STACK_LAYER3_LAYERID=262146|V9_STACK_LAYER3_DIELHEIGHT=2mil",
        "|V9_STACK_LAYER4_LAYERID=65535|V9_STACK_LAYER4_COPTHICK=1mil|",
    );
    let mut regions = Vec::new();
    for (id, x0) in [("R", 0.0), ("F", 10.0)] {
        regions.extend(plain_region(
            56,
            &format!("|ISSHAPEBASED=TRUE|OBJECTKIND=BoardRegion|LAYERSTACKID={{{id}}}|"),
            &[(x0, 0.0), (x0 + 10.0, 0.0), (x0 + 10.0, 8.0), (x0, 8.0)],
            &[],
        ));
    }
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=GND|");
    let board = read_doc(&[("BoardRegions", &regions), ("Nets6", &nets)], props)
        .board
        .unwrap();
    // Board6 has no perimeter. The plane must use the one recovered
    // from the adjacent rigid and flexible regions.
    assert_eq!(board.zones.len(), 1);
    assert_eq!(board.zones[0].outline, board.outlines[0]);
    assert_eq!(board.zones[0].net, Some(0));
    assert_eq!(board.zones[0].outline.bbox().width(), 20 * MIL);
    assert_eq!(board.stack_regions.len(), 2);
    for region in &board.stack_regions {
        assert_eq!(region.polygon.outline.segments.len(), 4);
        assert_eq!(region.polygon.outline.bbox().width(), 10 * MIL);
    }
}

/// A track record (type byte included) from `(x0, y0)` to `(x1, y1)` mil, 10 mil wide.
fn track(layer: u8, from: (i32, i32), to: (i32, i32)) -> Vec<u8> {
    let mut b = vec![0; 33];
    b[0] = layer;
    b[3..5].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    b[7..9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    for (i, v) in [from.0, from.1, to.0, to.1, 10].into_iter().enumerate() {
        b[13 + 4 * i..17 + 4 * i].copy_from_slice(&(v * 10_000).to_le_bytes());
    }
    let mut out = vec![4];
    block(&mut out, &b);
    out
}

#[test]
fn v8_layer_keys_describe_the_stack_when_v9_keys_are_absent() {
    // AP3: an AD 14-era board with two internal planes and no V9 keys.
    let props = concat!(
        "|LAYER_V8_0NAME=Top Solder|LAYER_V8_0LAYERID=16973834|LAYER_V8_0DIELHEIGHT=0.4mil",
        "|LAYER_V8_1NAME=Top Layer|LAYER_V8_1LAYERID=16777217|LAYER_V8_1COPTHICK=1.4mil",
        "|LAYER_V8_2NAME=Dielectric1|LAYER_V8_2LAYERID=17039361|LAYER_V8_2DIELHEIGHT=12.6mil",
        "|LAYER_V8_3NAME=Internal Plane 1|LAYER_V8_3LAYERID=16842753|LAYER_V8_3COPTHICK=1.4mil",
        "|LAYER_V8_4NAME=Dielectric2|LAYER_V8_4LAYERID=17039362|LAYER_V8_4DIELHEIGHT=35mil",
        "|LAYER_V8_5NAME=Internal Plane 2|LAYER_V8_5LAYERID=16842754|LAYER_V8_5COPTHICK=1.4mil",
        "|LAYER_V8_6NAME=Dielectric3|LAYER_V8_6LAYERID=17039363|LAYER_V8_6DIELHEIGHT=12.6mil",
        "|LAYER_V8_7NAME=Bottom Layer|LAYER_V8_7LAYERID=16842751|LAYER_V8_7COPTHICK=1.4mil",
        "|LAYER_V8_8NAME=Bottom Solder|LAYER_V8_8LAYERID=16973835|LAYER_V8_8DIELHEIGHT=0.4mil|",
    );
    let tracks = [track(39, (0, 0), (100, 0)), track(40, (0, 0), (0, 100))].concat();
    let board = read_doc(&[("Tracks6", &tracks)], props).board.unwrap();
    assert_eq!(board.copper_layer_count, 4);
    assert_eq!(board.negative_planes, [Layer::Copper(1), Layer::Copper(2)]);
    let layers: Vec<_> = board.tracks.iter().map(|t| t.layer).collect();
    assert_eq!(layers, [Layer::Copper(1), Layer::Copper(2)]);
    // 4 × 1.4 + 12.6 + 35 + 12.6 mil plus both 0.4 mil solder masks: the whole finished
    // stack, as KiCad counts its board thickness (S3-13).
    let mil10 = |tenths: i64| tenths * MIL / 10;
    assert!((board.thickness - mil10(56 + 126 + 350 + 126 + 8)).abs() <= 10);
    assert_eq!(
        board
            .layers
            .iter()
            .find(|l| l.layer == Layer::Copper(2))
            .unwrap()
            .name,
        "Internal Plane 2"
    );
}

#[test]
fn v8_substack_contexts_accept_both_layer_id_separators() {
    let props = concat!(
        "|LAYERSUBSTACK_V8_0ID={R}|LAYERSUBSTACK_V8_0NAME=Rigid",
        "|LAYERSUBSTACK_V8_1ID={F}|LAYERSUBSTACK_V8_1NAME=Flex|LAYERSUBSTACK_V8_1ISFLEX=TRUE",
        "|LAYER_V8_1LAYERID=16777217|LAYER_V8_1COPTHICK=1mil",
        "|LAYER_V8_2LAYERID=17039361|LAYER_V8_2DIELHEIGHT=10mil|LAYER_V8_2_{F}CONTEXT=1",
        "|LAYER_V8_3LAYERID=17039362|LAYER_V8_3DIELHEIGHT=2mil|LAYER_V8_3{R}CONTEXT=1",
        "|LAYER_V8_4LAYERID=16842751|LAYER_V8_4COPTHICK=1mil|",
    );
    let mut regions = Vec::new();
    for (id, x) in [("R", 0.0), ("F", 10.0)] {
        regions.extend(plain_region(
            56,
            &format!("|OBJECTKIND=BoardRegion|LAYERSTACKID={{{id}}}|"),
            &square(x, 0.0, 10.0),
            &[],
        ));
    }
    let board = read_doc(&[("BoardRegions", &regions)], props)
        .board
        .unwrap();
    assert_eq!(board.thickness, 12 * MIL);
    let [rigid, flex] = &board.stack_regions[..] else {
        panic!("both V8 substacks must be resolved");
    };
    assert_eq!(rigid.stack_name, "Rigid");
    assert_eq!(rigid.top - rigid.bottom, 12 * MIL);
    assert_eq!(flex.stack_name, "Flex");
    assert_eq!(flex.top - flex.bottom, 4 * MIL);
}

#[test]
fn sparse_stack_and_cache_indices_keep_their_physical_order() {
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil",
        "|V9_STACK_LAYER2_LAYERID=65537|V9_STACK_LAYER2_COPTHICK=1mil",
        "|V9_STACK_LAYER12_LAYERID=65535|V9_STACK_LAYER12_COPTHICK=1mil",
        "|V9_STACK_LAYER9_LAYERID=262145|V9_STACK_LAYER9_DIELHEIGHT=15mil",
        "|V9_STACK_LAYER10_LAYERID=2|V9_STACK_LAYER10_COPTHICK=1mil",
        "|V9_CACHE_LAYER340_LAYERID=131075|V9_CACHE_LAYER340_MECHKIND=CourtyardTop",
        "|V9_CACHE_LAYER340_NAME=Placement boundary|",
    );
    let tracks = [39, 2, 32, 59].map(|l| track(l, (0, 0), (10, 0))).concat();
    let board = read_doc(&[("Tracks6", &tracks)], props).board.unwrap();
    assert_eq!(board.copper_layer_count, 4);
    assert_eq!(board.negative_planes, [Layer::Copper(1)]);
    assert_eq!(board.thickness, 19 * MIL);
    assert_eq!(
        board.tracks.iter().map(|t| t.layer).collect::<Vec<_>>(),
        [Layer::Copper(1), Layer::Copper(2), Layer::BOTTOM_COPPER]
    );
    assert_eq!(board.graphics[0].layer, Layer::Courtyard(Side::Top));
}

#[test]
fn v8_stack_uses_native_colour_and_dielectric_keys_after_a_gap() {
    let props = concat!(
        "|LAYER_V8_1LAYERID=16777217|LAYER_V8_1LAYERCOLOR=#2468AC",
        "|LAYER_V8_4LAYERID=17039361|LAYER_V8_4DIELHEIGHT=1mm|LAYER_V8_4DIELCONST=4.2",
        "|LAYER_V8_7LAYERID=16842751|LAYER_V8_7NAME=Lower foil|",
    );
    let board = read_doc(&[], props).board.unwrap();
    assert_eq!(board.thickness, 1_000_000);
    assert_eq!(
        board.layers[0].color,
        Some(ecad_model::geometry::Color::rgb(0x24, 0x68, 0xac))
    );
    assert_eq!(board.layers[1].name, "Lower foil");
    assert_eq!(board.stackup[1].dielectric_constant, Some(4.2));
}

#[test]
fn the_legacy_layer_chain_is_followed_without_stack_ids() {
    // AP3 (b): only `LAYER<n>NEXT` links, top → plane 1 → mid 1 → bottom.
    let props = concat!(
        "|LAYER1NAME=Top|LAYER1NEXT=39|LAYER1COPTHICK=1mil|LAYER1DIELHEIGHT=10mil",
        "|LAYER39NAME=GND|LAYER39NEXT=2|LAYER39COPTHICK=1mil|LAYER39DIELHEIGHT=20mil",
        "|LAYER2NAME=Mid|LAYER2NEXT=32|LAYER2COPTHICK=1mil|LAYER2DIELHEIGHT=10mil",
        "|LAYER32NAME=Bottom|LAYER32NEXT=0|LAYER32COPTHICK=1mil|",
    );
    let tracks = [track(39, (0, 0), (100, 0)), track(2, (0, 0), (0, 100))].concat();
    let board = read_doc(&[("Tracks6", &tracks)], props).board.unwrap();
    assert_eq!(board.copper_layer_count, 4);
    assert_eq!(board.negative_planes, [Layer::Copper(1)]);
    let layers: Vec<_> = board.tracks.iter().map(|t| t.layer).collect();
    assert_eq!(layers, [Layer::Copper(1), Layer::Copper(2)]);
    assert_eq!(board.thickness, 44 * MIL);
}

/// Appends `extra` bytes to a record built by one of the helpers above and patches its length.
fn extend_record(record: &[u8], len: usize, at: usize, value: &[u8]) -> Vec<u8> {
    let mut body = record[5..].to_vec();
    body.resize(len, 0);
    body[at..at + value.len()].copy_from_slice(value);
    let mut out = vec![record[0]];
    block(&mut out, &body);
    out
}

/// A fill record (type byte included) with corners in mil.
fn fill(layer: u8, flags2: u8, a: (i32, i32), b: (i32, i32)) -> Vec<u8> {
    let mut r = vec![0; 37];
    r[0] = layer;
    r[2] = flags2;
    r[3..5].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    r[7..9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    for (i, v) in [a.0, a.1, b.0, b.1].into_iter().enumerate() {
        r[13 + 4 * i..17 + 4 * i].copy_from_slice(&(v * 10_000).to_le_bytes());
    }
    let mut out = vec![6];
    block(&mut out, &r);
    out
}

#[test]
fn mechanical_layers_above_16_use_the_v7_layer_id() {
    // AP4: the legacy byte saturates at 72 (Mechanical 16); the V7 id names the real layer.
    let v7 = |n: u32| (0x0102_0000 + n).to_le_bytes();
    let tracks = [
        extend_record(&track(72, (0, 0), (10, 0)), 45, 41, &v7(17)),
        extend_record(&track(72, (0, 0), (10, 0)), 45, 41, &v7(16)),
        track(72, (0, 0), (10, 0)),
    ]
    .concat();
    let fills = extend_record(&fill(72, 0, (0, 0), (5, 5)), 46, 42, &v7(23));
    let board = read_board(&[("Tracks6", &tracks), ("Fills6", &fills)]);
    let layers: Vec<_> = board.graphics.iter().map(|g| g.layer).collect();
    assert_eq!(
        layers,
        [
            Layer::Mechanical(17),
            Layer::Mechanical(16),
            Layer::Mechanical(16),
            Layer::Mechanical(23)
        ]
    );
}

#[test]
fn keep_out_areas_become_keep_out_zones_on_their_own_layer() {
    // AP16 / CONTRACT D9 / R4: keep-outs restrict the layer they are drawn on (Multi-Layer:
    // every copper layer, `Layer::KeepOut`) with the restrictions the record stores.
    let fills = [
        fill(1, 2, (0, 0), (10, 10)),
        fill(74, 2, (20, 0), (30, 10)),
        fill(56, 0, (40, 0), (50, 10)),
        // Vias and tracks only (restriction byte at 46).
        extend_record(&fill(1, 2, (60, 0), (70, 10)), 47, 46, &[0x03]),
        // No restriction at all: skipped and reported.
        extend_record(&fill(1, 2, (80, 0), (90, 10)), 47, 46, &[0]),
    ]
    .concat();
    let regions = {
        let mut r = plain_region(
            32,
            "|KIND=0|KEEPOUTRESTRICTIONS=28|",
            &square(0.0, 20.0, 10.0),
            &[],
        );
        r[5 + 2] = 2;
        r
    };
    let flagged = |t: &[u8]| {
        let mut t = t.to_vec();
        t[5 + 2] = 2;
        t
    };
    let tracks = [
        flagged(&track(1, (0, 0), (10, 0))),
        // Tracks only (restriction byte at 45).
        flagged(&extend_record(&track(32, (0, 0), (10, 0)), 46, 45, &[0x02])),
        flagged(&track(74, (0, 0), (10, 0))),
    ]
    .concat();
    let design = read_doc(
        &[
            ("Fills6", &fills),
            ("Regions6", &regions),
            ("Tracks6", &tracks),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let board = design.board.unwrap();
    let all = KeepOut {
        footprints: false,
        ..KeepOut::ALL
    };
    let zones: Vec<_> = board
        .zones
        .iter()
        .map(|z| (z.layer, z.keepout, z.fill.len()))
        .collect();
    assert_eq!(
        zones,
        [
            (Layer::TOP_COPPER, Some(all), 0),
            (Layer::KeepOut, Some(all), 0),
            // AP5-6: an unflagged fill on the Keep-Out layer keeps everything out too.
            (Layer::KeepOut, Some(all), 0),
            (
                Layer::TOP_COPPER,
                Some(KeepOut {
                    vias: true,
                    tracks: true,
                    ..KeepOut::NONE
                }),
                0
            ),
            // 28 = copper pours and both pad kinds.
            (
                Layer::BOTTOM_COPPER,
                Some(KeepOut {
                    pours: true,
                    pads: true,
                    ..KeepOut::NONE
                }),
                0
            ),
        ]
    );
    assert_eq!(board.zones[0].outline.bbox().width(), 10 * MIL);
    // Keep-out lines (read first: tracks come before fills) are graphics on the layer they
    // restrict, carrying their restrictions.
    let art: Vec<_> = board
        .graphics
        .iter()
        .map(|g| (g.layer, g.filled, g.keepout))
        .collect();
    assert_eq!(
        art,
        [
            (Layer::TOP_COPPER, false, Some(all)),
            (
                Layer::BOTTOM_COPPER,
                false,
                Some(KeepOut {
                    tracks: true,
                    ..KeepOut::NONE
                })
            ),
            (Layer::KeepOut, false, Some(all)),
        ]
    );
    assert!(board.tracks.is_empty(), "{:?}", board.tracks);
    assert!(
        design
            .diagnostics
            .iter()
            .any(|d| d.code == "altium.pcb.empty-keepout" && d.message.starts_with("1 ")),
        "{:?}",
        design.diagnostics
    );
}

#[test]
fn unmapped_layers_are_reported_once_per_kind_and_multi_layer_copies_to_copper() {
    // AP17: a 2-layer board has no Mid-Layer 4 (byte 5).
    let tracks = [
        track(5, (0, 0), (10, 0)),
        track(5, (0, 0), (0, 10)),
        track(6, (0, 0), (0, 10)),
        track(74, (0, 0), (5, 5)),
    ]
    .concat();
    let fills = fill(5, 0, (0, 0), (5, 5));
    let design = read_doc(
        &[("Tracks6", &tracks), ("Fills6", &fills)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let codes: Vec<_> = design
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.message.as_str()))
        .collect();
    assert_eq!(
        codes,
        [
            (
                "altium.pcb.unmapped-layer",
                "1 fill(s) skipped: layer 5 not in the board's layer stack"
            ),
            (
                "altium.pcb.unmapped-layer",
                "3 track(s) skipped: layer 5, 6 not in the board's layer stack"
            ),
        ]
    );
    let board = design.board.unwrap();
    let layers: Vec<_> = board.tracks.iter().map(|t| t.layer).collect();
    assert_eq!(layers, [Layer::TOP_COPPER, Layer::BOTTOM_COPPER]);
}

/// `zlib.compress(b"Altium embedded model " * 20, 9)`.
const ZMODEL: [u8; 35] = [
    120, 218, 115, 204, 41, 201, 44, 205, 85, 72, 205, 77, 74, 77, 73, 73, 77, 81, 200, 205, 79,
    73, 205, 81, 112, 28, 21, 29, 228, 162, 0, 127, 10, 160, 141,
];

fn step_body(component: u16) -> Vec<u8> {
    let mut record = region_head(0, 0);
    record[7..9].copy_from_slice(&component.to_le_bytes());
    block(
        &mut record,
        b"|MODEL.MODELTYPE=1|MODELID={M}|MODEL.3D.ROTZ=0|MODEL.2D.ROTATION=0|\0",
    );
    let mut out = vec![12];
    block(&mut out, &record);
    out
}

fn embedded(model: &ecad_model::board::Model3d) -> &std::sync::Arc<[u8]> {
    match &model.source {
        ecad_model::board::ModelSource::Embedded { data, .. } => data,
        other => panic!("embedded model expected, got {other:?}"),
    }
}

#[test]
fn instances_of_an_embedded_model_share_one_buffer() {
    // AP22 / S3-7: every body that uses a model holds the same bytes, not a copy.
    let mut models = Vec::new();
    block(&mut models, b"|ID={M}|NAME=part.step|\0");
    let mut components = Vec::new();
    block(&mut components, b"|X=0mil|Y=0mil|PATTERN=A|");
    block(&mut components, b"|X=100mil|Y=0mil|PATTERN=A|");
    let bodies = [step_body(0), step_body(1)].concat();
    let board = read_doc(
        &[
            ("Models", &models),
            ("Models/0", &ZMODEL),
            ("Components6", &components),
            ("ComponentBodies6", &bodies),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    )
    .board
    .unwrap();
    let a = embedded(&board.components[0].models[0]);
    let b = embedded(&board.components[1].models[0]);
    assert_eq!(&a[..], &b"Altium embedded model ".repeat(20)[..]);
    assert!(std::sync::Arc::ptr_eq(a, b));
}

/// AT-LIM-1.7
#[test]
fn a_caller_leaves_models_out_or_bounds_them() {
    let mut models = Vec::new();
    block(&mut models, b"|ID={M}|NAME=part.step|\0");
    let mut footprint = Vec::new();
    block(&mut footprint, b"A");
    footprint.extend(step_body(0));
    let library = compound(&[
        ("Library/Models/Data", &models),
        ("Library/Models/0", &ZMODEL),
        ("A", &footprint),
    ]);
    let mut components = Vec::new();
    block(&mut components, b"|X=0mil|Y=0mil|PATTERN=A|");
    let document = compound(&[
        ("Board6", b"\0\0\0\0"),
        ("Models", &models),
        ("Models/0", &ZMODEL),
        ("Components6", &components),
        ("ComponentBodies6", &step_body(0)),
    ]);
    let read = |models, max_embedded| {
        let options = altium_tools::ReadOptions {
            models,
            max_embedded,
            ..altium_tools::ReadOptions::default()
        };
        [("a.PcbLib", &library), ("a.PcbDoc", &document)].map(|(name, bytes)| {
            let design = altium_tools::read_any_with(name, bytes, &options).unwrap();
            let board = design.footprints.first().or(design.board.as_ref());
            let model = board.unwrap().components[0].models[0].source.clone();
            let limits = design.diagnostics.iter();
            let limits = limits.filter(|d| d.code == "altium.pcb.size-limit").count();
            (model, limits)
        })
    };
    let named = ecad_model::board::ModelSource::Path {
        path: "part.step".to_owned(),
    };
    let size = b"Altium embedded model ".len() * 20;
    for (model, limits) in read(true, size) {
        let ecad_model::board::ModelSource::Embedded { data, .. } = model else {
            panic!("embedded model expected, got {model:?}")
        };
        assert_eq!((data.len(), limits), (size, 0));
    }
    for (model, limits) in read(true, size - 1) {
        assert_eq!((model, limits), (named.clone(), 1));
    }
    for (model, limits) in read(false, size) {
        assert_eq!((model, limits), (named.clone(), 0));
    }
}

#[test]
fn library_footprints_share_the_library_models() {
    // AP23: the model table is lent to each footprint, not copied, and the bytes are shared.
    let mut models = Vec::new();
    block(&mut models, b"|ID={M}|NAME=part.step|\0");
    let footprint = |name: &[u8]| {
        let mut data = Vec::new();
        block(&mut data, name);
        data.extend(step_body(0));
        data
    };
    let (a, b) = (footprint(b"A"), footprint(b"B"));
    let bytes = compound(&[
        ("Library/Models/Data", &models),
        ("Library/Models/0", &ZMODEL),
        ("A", &a),
        ("B", &b),
    ]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    assert_eq!(design.footprints.len(), 2);
    let first = embedded(&design.footprints[0].components[0].models[0]);
    let second = embedded(&design.footprints[1].components[0].models[0]);
    assert!(std::sync::Arc::ptr_eq(first, second));
}

/// Points every `Data` stream entry of `size` bytes at `start` / `new_size`.
fn repoint_data(bytes: &mut [u8], size: usize, start: u32, new_size: usize) -> usize {
    let name: Vec<u8> = "Data\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut patched = 0;
    for at in (512..bytes.len().saturating_sub(128)).step_by(128) {
        let e = &mut bytes[at..at + 128];
        if e.starts_with(&name)
            && e[66] == 2
            && e[120..124] == u32::try_from(size).unwrap().to_le_bytes()
        {
            e[116..120].copy_from_slice(&start.to_le_bytes());
            e[120..124].copy_from_slice(&u32::try_from(new_size).unwrap().to_le_bytes());
            patched += 1;
        }
    }
    patched
}

fn data_start(bytes: &[u8], size: usize) -> u32 {
    let name: Vec<u8> = "Data\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    (512..bytes.len() - 128)
        .step_by(128)
        .map(|at| &bytes[at..at + 128])
        .find(|e| {
            e.starts_with(&name)
                && e[66] == 2
                && e[120..124] == u32::try_from(size).unwrap().to_le_bytes()
        })
        .map(|e| u32::from_le_bytes(e[116..120].try_into().unwrap()))
        .unwrap()
}

#[test]
fn a_library_whose_footprints_share_one_data_stream_reads_it_once() {
    // AP6-1: footprint storages whose `Data` entries all point at one large stream would copy
    // and parse it once per footprint; output must stay bounded by the file's own bytes.
    let footprint = |name: &[u8], tracks: i32| {
        let mut data = Vec::new();
        block(&mut data, name);
        for i in 0..tracks {
            data.extend(track(1, (0, i), (10, i)));
        }
        data
    };
    let a = footprint(b"A", 200);
    let others: Vec<Vec<u8>> = (1..=8).map(|i| footprint(b"B", 200 + i)).collect();
    let mut streams: Vec<(String, &[u8])> = vec![("A".to_owned(), &a)];
    for (i, data) in others.iter().enumerate() {
        streams.push((format!("F{i}"), data));
    }
    let named: Vec<(&str, &[u8])> = streams.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let mut bytes = compound(&named);
    let start = data_start(&bytes, a.len());
    for data in &others {
        assert_eq!(repoint_data(&mut bytes, data.len(), start, a.len()), 1);
    }
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    let tracks: usize = design.footprints.iter().map(|f| f.tracks.len()).sum();
    assert_eq!(design.footprints.len(), 1);
    assert_eq!(tracks, 200);
}

#[test]
fn split_planes_keep_their_outline_net_and_void_artwork() {
    // AP7 / CONTRACT D6: the reader lists the plane, keeps the split-plane zone with its
    // outline and net, and stores void artwork on the plane as read. It synthesises no fill.
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=16777217|V9_STACK_LAYER1_LAYERID=16842753",
        "|V9_STACK_LAYER2_LAYERID=16842751|",
    );
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=GND|");
    let mut polygons = Vec::new();
    block(
        &mut polygons,
        concat!(
            "|LAYER=PLANE1|POLYGONTYPE=Split Plane|NET=0|POURINDEX=0",
            "|VX0=0mil|VY0=0mil|VX1=100mil|VY1=0mil|VX2=100mil|VY2=50mil|VX3=0mil|VY3=50mil",
            "|VX4=0mil|VY4=0mil|",
        )
        .as_bytes(),
    );
    let tracks = track(39, (0, 0), (100, 0));
    let board = read_doc(
        &[
            ("Nets6", &nets),
            ("Polygons6", &polygons),
            ("Tracks6", &tracks),
        ],
        props,
    )
    .board
    .unwrap();
    assert_eq!(board.negative_planes, [Layer::Copper(1)]);
    let zone = &board.zones[0];
    assert_eq!(zone.layer, Layer::Copper(1));
    assert_eq!(board.nets[zone.net.unwrap()].name, "GND");
    assert_eq!(zone.outline.segments.len(), 4);
    assert_eq!(zone.outline.bbox().width(), 100 * MIL);
    assert!(zone.fill.is_empty(), "{:?}", zone.fill);
    assert_eq!(board.tracks.len(), 1);
    assert_eq!(board.tracks[0].layer, Layer::Copper(1));
}

/// A 246-byte via record: 10 mil hole on a 20 mil land with the given mask settings.
fn via(flags1: u8, front_mil: i32, manual: bool, from_hole: bool, back: Option<i32>) -> Vec<u8> {
    let mut v = vec![0; 246];
    v[0] = 74;
    v[1] = flags1;
    v[21..25].copy_from_slice(&200_000_i32.to_le_bytes());
    v[25..29].copy_from_slice(&100_000_i32.to_le_bytes());
    v[29] = 1;
    v[30] = 32;
    v[54..58].copy_from_slice(&(front_mil * 10_000).to_le_bytes());
    v[66] = if manual { 0x02 } else { 0 };
    v[67] = u8::from(from_hole);
    match back {
        Some(mil) => v[242..246].copy_from_slice(&(mil * 10_000).to_le_bytes()),
        None => v[241] = 1,
    }
    let mut out = vec![3];
    block(&mut out, &v);
    out
}

fn mask(board: &Board) -> Vec<[Option<i64>; 2]> {
    board
        .vias
        .iter()
        .map(|v| [Side::Top, Side::Bottom].map(|side| v.mask_opening(side).map(|d| d / MIL)))
        .collect()
}

#[test]
fn via_mask_openings_follow_manual_expansions_from_the_hole_edge() {
    // AP8 / R2: land 20 mil, hole 10 mil; the opening is exact, from the hole or the land.
    let vias = [
        via(0x0c, 0, true, true, None), // eDP: 0 from the hole edge → covered
        via(0x0c, 2, true, true, Some(6)), // 14 mil top opening over the land; back 22 mil
        via(0x0c, 2, false, true, None), // rule value; the stale hole byte is ignored
        via(0x0c, 2, true, false, None), // from the land edge: 24 mil
        via(0x2c, 6, true, true, Some(6)), // the top flag tents whatever the expansion
        via(0x0c, -6, true, false, None), // shrinks the opening below the hole: covered
    ]
    .concat();
    let board = read_board(&[("Vias6", &vias)]);
    assert_eq!(
        mask(&board),
        [
            [None, None],
            [Some(14), Some(22)],
            [Some(24), Some(24)],
            [Some(24), Some(24)],
            [None, Some(22)],
            [None, None],
        ]
    );
}

/// `ViaStructureManager` and `ViaStructures` with the given (type, side of its features) and
/// (record, structure) entries.
fn via_structures(kinds: &[(u8, u8)], links: &[(u8, u8)]) -> [Vec<u8>; 2] {
    let mut manager = Vec::new();
    for (kind, side) in kinds {
        let text = format!(
            "|STRUCTURETYPE={kind}|FEATURESCOUNT=2|TYPE0=2|SIDE0={side}|TYPE1=1|SIDE1={side}|"
        );
        block(&mut manager, text.as_bytes());
    }
    let mut list = Vec::new();
    for (record, structure) in links {
        let text = format!("|PRIMITIVEINDEX={record}|VIASTRUCTUREINDEX={structure}|");
        block(&mut list, text.as_bytes());
    }
    [manager, list]
}

/// AT-PCB-7.5
#[test]
fn vias_have_the_protection_of_their_ipc_4761_type() {
    let vias = via(0, 2, false, false, None).repeat(6);
    // VII, IIIa from below, V, none, and a type that does not exist.
    let kinds = [(12, 2), (5, 1), (9, 2), (0, 2), (13, 2)];
    let links = [(0, 0), (2, 1), (3, 2), (4, 3), (5, 4), (9, 0)];
    let [manager, links] = via_structures(&kinds, &links);
    let board = read_board(&[
        ("Vias6", &vias),
        ("ViaStructureManager", &manager),
        ("ViaStructures", &links),
    ]);
    let open = ViaProtection::default();
    let read: Vec<_> = board.vias.iter().map(|v| v.protection).collect();
    assert_eq!(
        read,
        [
            ViaProtection {
                filled: true,
                capped: true,
                ..open
            },
            open,
            ViaProtection {
                plugged: [false, true],
                ..open
            },
            ViaProtection {
                filled: true,
                ..open
            },
            open,
            open,
        ]
    );
}

/// AT-PCB-7.5
#[test]
fn via_types_in_a_library_count_the_records_of_every_kind() {
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(via(0, 2, false, false, None));
    data.extend(track(1, (0, 50), (100, 50)));
    data.extend(via(0, 2, false, false, None));
    let counted = via_structures(&[(9, 2)], &[(2, 0)])
        .map(|records| [&1_u32.to_le_bytes(), records.as_slice()].concat());
    let bytes = compound(&[
        ("FP", &data),
        ("FP/ViaStructureManager", &counted[0]),
        ("FP/ViaStructures", &counted[1]),
    ]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    let filled: Vec<_> = design.footprints[0]
        .vias
        .iter()
        .map(|v| v.protection.filled)
        .collect();
    assert_eq!(filled, [false, true]);
}

#[test]
fn short_payloads_do_not_connect_to_zero_or_fill_missing_clearances() {
    // Every outer block fits its stream. Only the inner geometry is
    // damaged, so the following record must remain readable.
    let mut tracks = extend_record(&track(1, (50, 5), (70, 5)), 21, 0, &[]);
    tracks.extend(track(1, (10, 10), (15, 10)));
    let fills = extend_record(&fill(1, 0, (90, 10), (120, 20)), 21, 0, &[]);
    let mut arcs = vec![1];
    let mut arc = [0_u8; 25];
    arc[0] = 1;
    arc[21..25].copy_from_slice(&200_000_i32.to_le_bytes());
    block(&mut arcs, &arc);
    let mut pads = vec![2];
    let mut main = [0_u8; 29];
    main[0] = 74;
    for payload in [&[1_u8, b'1'][..], &[], &[], &[], &main, &[]] {
        block(&mut pads, payload);
    }
    let region = plain_region(1, "|KIND=0|", &square(0., 0., 50.), &[square(2., 2., 7.)]);
    let mut regions = extend_record(&region, region.len() - 5 - 16, 0, &[]);
    regions.extend(plain_region(1, "|KIND=0|", &square(60., 0., 10.), &[]));
    let design = read_doc(
        &[
            ("Tracks6", &tracks),
            ("Fills6", &fills),
            ("Arcs6", &arcs),
            ("Pads6", &pads),
            ("Regions6", &regions),
        ],
        "|LAYER1NEXT=32|",
    );
    let board = design.board.unwrap();
    assert_eq!(board.tracks.len(), 1);
    assert_eq!(board.tracks[0].shape.bbox().min.x, 10 * MIL);
    assert_eq!(board.graphics.len(), 0);
    assert_eq!(board.pads.len(), 0);
    assert_eq!(board.zones.len(), 1);
    assert_eq!(board.zones[0].outline.bbox().width(), 10 * MIL);
    assert_eq!(
        design
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("without complete geometry"))
            .count(),
        5
    );
}

#[test]
fn damaged_records_cannot_add_phantom_copper_or_drill_through_a_board() {
    let mut tracks = track(1, (0, 0), (10, 0));
    let mut broken = track(1, (20, 0), (30, 0));
    broken.truncate(26);
    tracks.extend(broken);
    let mut vias = Vec::new();
    for (from, to) in [(1, 2), (1, 33), (32, 32), (0, 0), (32, 1)] {
        let mut v = via(0, 0, false, false, None);
        v[5 + 29] = from;
        v[5 + 30] = to;
        vias.extend(v);
    }
    vias.push(3);
    block(&mut vias, &[]);
    let mut truncated = via(0, 0, false, false, None);
    truncated.truncate(34);
    vias.extend(truncated);
    let design = read_doc(&[("Tracks6", &tracks), ("Vias6", &vias)], "|LAYER1NEXT=32|");
    let board = design.board.unwrap();
    assert_eq!(board.tracks.len(), 1);
    assert_eq!(board.vias.len(), 2);
    assert_eq!(board.vias[0].span, ecad_model::layer::LayerSpan::THROUGH);
    assert_eq!(board.vias[1].span.from, Layer::BOTTOM_COPPER);
    assert_eq!(
        design
            .diagnostics
            .iter()
            .filter(|d| d.code == "altium.pcb.truncated-record")
            .count(),
        2
    );
    assert!(design.diagnostics.iter().any(|d| {
        d.message
            .starts_with("3 via(s) with an invalid copper span")
    }));
}

#[test]
fn blind_and_buried_vias_open_only_the_mask_they_reach() {
    let mut vias = Vec::new();
    for (from, to, short) in [(1, 2, false), (2, 3, false), (32, 3, true)] {
        let mut v = via(0, 2, true, true, None);
        v[5 + 29] = from;
        v[5 + 30] = to;
        if short {
            v = extend_record(&v, 31, 0, &[]);
        }
        vias.extend(v);
    }
    let board = read_doc(
        &[("Vias6", &vias)],
        "|LAYER1NEXT=2|LAYER2NEXT=3|LAYER3NEXT=32|",
    )
    .board
    .unwrap();
    assert_eq!(
        mask(&board),
        [[Some(14), None], [None, None], [None, Some(20)]]
    );
}

/// A `Rules6` record: a `u16` kind and a sized property text.
fn rule(text: &str) -> Vec<u8> {
    let mut out = 1_u16.to_le_bytes().to_vec();
    block(&mut out, text.as_bytes());
    out
}

#[test]
fn rule_expansions_of_vias_are_measured_where_the_via_rule_says() {
    // AP8 / R2: a non-manual via holds the rule's value; the rule says hole or land edge.
    let vias = via(0x0c, 2, false, false, None);
    let rules = [
        rule("|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=All|PRIORITY=2|EXPANSION=2mil|"),
        rule(
            "|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=IsVia|PRIORITY=1|ENABLED=TRUE\
             |EXPANSION=2mil|SOLDERMASKFROMHOLE=TRUE|",
        ),
        rule("|RULEKIND=Clearance|SCOPE1EXPRESSION=All|PRIORITY=1|SOLDERMASKFROMHOLE=FALSE|"),
    ]
    .concat();
    let board = read_board(&[("Vias6", &vias), ("Rules6", &rules)]);
    assert_eq!(mask(&board), [[Some(14), Some(14)]]);
    // A disabled hole-edge rule leaves the land-edge rule in charge.
    let rules = [
        rule("|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=All|PRIORITY=2|"),
        rule(
            "|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=IsVia|PRIORITY=1|ENABLED=FALSE\
             |SOLDERMASKFROMHOLE=TRUE|",
        ),
    ]
    .concat();
    let board = read_board(&[("Vias6", &vias), ("Rules6", &rules)]);
    assert_eq!(mask(&board), [[Some(24), Some(24)]]);
}

#[test]
fn via_stacks_give_per_layer_lands_and_land_edge_openings() {
    // R5 via stacks / AP8: mode 1 (top-middle-bottom) with 25 mil on top and 30 mil at the
    // bottom; the openings measured from the land use each side's land.
    let mut v = via(0x0c, 2, true, false, None);
    let rec = &mut v[5..];
    rec[74] = 1;
    for (index, mil) in [(0, 25), (1, 20), (31, 30)] {
        let at = 75 + 4 * index;
        rec[at..at + 4].copy_from_slice(&(mil * 10_000_i32).to_le_bytes());
    }
    let board = read_board(&[("Vias6", &v)]);
    let via = &board.vias[0];
    assert_eq!(
        via.layer_diameters,
        [
            (Layer::TOP_COPPER, 25 * MIL),
            (Layer::BOTTOM_COPPER, 30 * MIL)
        ]
    );
    assert_eq!(via.diameter, 20 * MIL);
    assert_eq!(mask(&board), [[Some(29), Some(34)]]);
}

/// Options of a synthetic 252-byte text record.
#[derive(Default)]
struct TextRec {
    truetype: bool,
    inverted: bool,
    inverted_rect: bool,
    frame: bool,
    rect: (i32, i32),
    justification: u8,
    valid: bool,
    wide_index: u32,
}

fn text(t: &TextRec, pascal: &str) -> Vec<u8> {
    let mut b = vec![0; 252];
    b[0] = 33;
    b[7..9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    b[21..25].copy_from_slice(&600_000_i32.to_le_bytes());
    b[36..40].copy_from_slice(&100_000_i32.to_le_bytes());
    b[43] = u8::from(t.truetype);
    // Records of 230 bytes or more repeat the font type at byte 160 (AP5-2).
    b[160] = b[43];
    b[110] = u8::from(t.inverted);
    b[111..115].copy_from_slice(&20_000_i32.to_le_bytes());
    b[115..119].copy_from_slice(&t.wide_index.to_le_bytes());
    b[123] = u8::from(t.inverted_rect);
    b[124..128].copy_from_slice(&(t.rect.0 * 10_000).to_le_bytes());
    b[128..132].copy_from_slice(&(t.rect.1 * 10_000).to_le_bytes());
    b[132] = t.justification;
    b[230] = u8::from(t.frame);
    b[240] = u8::from(t.valid);
    let mut out = vec![5];
    block(&mut out, &b);
    let mut s = vec![u8::try_from(pascal.len()).unwrap()];
    s.extend(pascal.as_bytes());
    block(&mut out, &s);
    out
}

#[test]
fn physical_board_designators_take_priority_over_logical_schematic_names() {
    let mut components = Vec::new();
    let mut texts = Vec::new();
    for (i, contents) in ["R3", ".Designator"].into_iter().enumerate() {
        block(&mut components, b"|SOURCEDESIGNATOR=R1|");
        let mut record = text(&TextRec::default(), contents);
        record[5 + 7..5 + 9].copy_from_slice(&u16::try_from(i).unwrap().to_le_bytes());
        record[5 + 41] = 1;
        texts.extend(record);
    }
    let board = read_board(&[("Components6", &components), ("Texts6", &texts)]);
    assert_eq!(board.components[0].designator, "R3");
    assert_eq!(board.components[1].designator, "R1");
}

#[test]
fn component_placeholders_use_the_final_names_without_changing_literal_text() {
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEDESIGNATOR=R1|SOURCECOMMENT=?|UNICODE__SOURCECOMMENT=49,107,937|NAMEON=F|COMMENTON=T|");
    let mut texts = Vec::new();
    for (contents, role) in [
        ("'.designator' = '.COMMENT'", None),
        (".DesignatorSuffix", None),
        ("literal.Comment", None),
        ("'.designator'", Some(41)),
        (".Comment", Some(40)),
        ("R9", Some(41)),
    ] {
        let mut record = text(&TextRec::default(), contents);
        record[5 + 7..5 + 9].copy_from_slice(&0_u16.to_le_bytes());
        if let Some(offset) = role {
            record[5 + offset] = 1;
        }
        texts.extend(record);
    }
    let board = read_board(&[("Components6", &components), ("Texts6", &texts)]);
    assert_eq!(board.components[0].value, "1kΩ");
    let got: Vec<_> = board
        .texts
        .iter()
        .map(|t| (t.text.text.as_str(), t.text.visible))
        .collect();
    assert_eq!(
        got,
        [
            ("R9 = 1kΩ", true),
            (".DesignatorSuffix", true),
            ("literal.Comment", true),
            ("R9", false),
            ("1kΩ", true),
            ("R9", false),
        ]
    );
}

#[test]
fn a_reusable_footprint_defers_labels_but_draws_the_resolved_barcode() {
    use altium_tools::library::{ExtractOptions, Pick, extract_footprint};
    let mut props = Vec::new();
    block(
        &mut props,
        b"|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let mut components = Vec::new();
    block(
        &mut components,
        b"|SOURCEDESIGNATOR=R1|SOURCECOMMENT=10k|PATTERN=R0603|",
    );
    let label = "'.Designator' = '.Comment'";
    let mut record = text(&TextRec::default(), label);
    let mut barcode = barcode_text(".Designator", 1, false, 0);
    for item in [&mut record, &mut barcode] {
        item[5 + 7..5 + 9].copy_from_slice(&0_u16.to_le_bytes());
    }
    record.extend(barcode);
    let data = compound(&[
        ("Board6", &props),
        ("Components6", &components),
        ("Texts6", &record),
    ]);
    let board = altium_tools::read_pcbdoc("sample.PcbDoc", &data)
        .unwrap()
        .board
        .unwrap();
    assert_eq!(board.texts[0].text.text, "R1 = 10k");
    let extracted =
        extract_footprint(&data, Pick::Reference("R1"), &ExtractOptions::default()).unwrap();
    assert_eq!(extracted.item.texts[0].text.text, label);
    assert!(matches!(
        board.graphics.first().map(|bar| &bar.shape),
        Some(Shape::Polygon(_))
    ));
    assert_eq!(extracted.item.graphics, board.graphics);
}

#[test]
fn component_metadata_accepts_unicode_scalars_and_utf16_pairs() {
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEUNIQUEID=/parent/leaf|UNICODE__SOURCEDESIGNATOR=937,49|PATTERN=Legacy|UNICODE__PATTERN=55357,56481|UNICODE__SOURCEFOOTPRINTLIBRARY=128161|SOURCEDESCRIPTION=fallback|UNICODE__SOURCEDESCRIPTION=55357,65|");
    let board = read_board(&[("Components6", &components)]);
    let c = &board.components[0];
    assert_eq!(c.uid.as_deref(), Some("leaf"));
    assert_eq!(c.designator, "Ω1");
    assert_eq!(c.footprint, "\u{1f4a1}");
    assert_eq!(c.library.as_deref(), Some("\u{1f4a1}"));
    assert_eq!(c.properties["description"], "fallback");
}

#[test]
fn wide_strings_are_read_from_the_binary_table() {
    // AP9: `WideStrings6` holds index, byte length and UTF-16LE text.
    let mut table = Vec::new();
    for (index, s) in [(0_u32, "Ωμ 测试"), (1, "second")] {
        let mut units: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        units.extend([0, 0]);
        table.extend(index.to_le_bytes());
        table.extend(u32::try_from(units.len()).unwrap().to_le_bytes());
        table.extend(units);
    }
    let texts = [
        text(&TextRec::default(), "??"),
        text(
            &TextRec {
                wide_index: 1,
                ..TextRec::default()
            },
            "x",
        ),
        text(
            &TextRec {
                wide_index: 7,
                ..TextRec::default()
            },
            "pascal",
        ),
    ]
    .concat();
    let board = read_board(&[("WideStrings6", &table), ("Texts6", &texts)]);
    let got: Vec<_> = board.texts.iter().map(|t| t.text.text.as_str()).collect();
    assert_eq!(got, ["Ωμ 测试", "second", "pascal"]);
}

#[test]
fn text_rectangle_justification_is_column_major_from_the_top() {
    // AP10: 1 left-top, 2 left-centre, 3 left-bottom, … 7 right-top, 9 right-bottom.
    use ecad_model::geometry::{HAlign, VAlign};
    let rec = |justification, valid| TextRec {
        truetype: true,
        inverted: true,
        inverted_rect: true,
        rect: (200, 60),
        justification,
        valid,
        ..TextRec::default()
    };
    let texts = [
        text(&rec(3, true), "a"),
        text(&rec(7, true), "b"),
        text(&rec(2, true), "c"),
        text(&rec(9, false), "d"),
    ]
    .concat();
    let board = read_board(&[("Texts6", &texts)]);
    let got: Vec<_> = board
        .texts
        .iter()
        .map(|t| {
            let f = t.frame.as_ref().unwrap();
            (f.horizontal, f.vertical)
        })
        .collect();
    assert_eq!(
        got,
        [
            (HAlign::Left, VAlign::Bottom),
            (HAlign::Right, VAlign::Top),
            (HAlign::Left, VAlign::Middle),
            (HAlign::Left, VAlign::Bottom),
        ]
    );
    assert!(board.texts.iter().all(|t| t.knockout));
}

#[test]
fn text_frames_hold_unstretched_text_at_their_justification() {
    // AP11: a stroke text frame is not stretched to its rectangle and is not knocked out.
    use ecad_model::geometry::{HAlign, VAlign};
    let texts = [
        text(
            &TextRec {
                frame: true,
                rect: (400, 50),
                justification: 5,
                valid: true,
                ..TextRec::default()
            },
            "framed",
        ),
        // An ordinary stroke text keeps its autosized box as the width to fill.
        text(
            &TextRec {
                rect: (100, 30),
                ..TextRec::default()
            },
            "plain",
        ),
        // Stroke text cannot be inverted in Altium.
        text(
            &TextRec {
                inverted: true,
                inverted_rect: true,
                rect: (100, 30),
                ..TextRec::default()
            },
            "stroke",
        ),
    ]
    .concat();
    let board = read_board(&[("Texts6", &texts)]);
    let framed = &board.texts[0];
    let f = framed.frame.as_ref().unwrap();
    assert_eq!(f.size, ecad_model::geometry::Size::new(400 * MIL, 50 * MIL));
    assert_eq!((f.horizontal, f.vertical), (HAlign::Center, VAlign::Middle));
    assert_eq!(framed.text.style.fit_width, 0);
    assert!(!framed.knockout);
    let plain = &board.texts[1];
    assert!(plain.frame.is_none());
    assert_eq!(plain.text.style.fit_width, 100 * MIL - 2 * 10 * MIL);
    assert!(!board.texts[2].knockout);
    assert!(board.texts[2].frame.is_none());
}

#[test]
fn empty_wide_strings_carry_no_bytes() {
    // AP9: an empty entry stores length 2 and no text; the next entry follows at once.
    let mut table = Vec::new();
    for index in 0_u32..3 {
        table.extend(index.to_le_bytes());
        table.extend(2_u32.to_le_bytes());
    }
    let units: Vec<u8> = "ok\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    table.extend(3_u32.to_le_bytes());
    table.extend(u32::try_from(units.len()).unwrap().to_le_bytes());
    table.extend(units);
    let texts = [
        text(
            &TextRec {
                wide_index: 1,
                ..TextRec::default()
            },
            "legacy",
        ),
        text(
            &TextRec {
                wide_index: 3,
                ..TextRec::default()
            },
            "x",
        ),
    ]
    .concat();
    let board = read_board(&[("WideStrings6", &table), ("Texts6", &texts)]);
    let got: Vec<_> = board.texts.iter().map(|t| t.text.text.as_str()).collect();
    assert_eq!(got, ["legacy", "ok"]);
}

/// AT-PCB-6.5. A board can carry a rule mode without a stored expansion, even on a fill.
#[test]
fn primitive_masks_inherit_the_winning_board_rule() {
    let mut info = Vec::new();
    let mut rules =
        rule("|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=All|PRIORITY=9|EXPANSION=9mil|");
    for (kind, value) in [("Arc", 1), ("Track", 2), ("Fill", 3), ("Region", 4)] {
        let row = format!(
            "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID={kind}|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Rule|"
        );
        block(&mut info, row.as_bytes());
        rules.extend(rule(&format!("|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=( Is{kind} )|PRIORITY={value}|EXPANSION={value}mil|")));
    }
    // All has a lower priority number than the object-specific paste rule.
    block(
        &mut info,
        b"|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=Fill|TYPE=Mask|PASTEMASKEXPANSIONMODE=Rule|",
    );
    rules.extend(rule(
        "|RULEKIND=PasteMaskExpansion|SCOPE1EXPRESSION=IsFill|PRIORITY=2|EXPANSION=7mil|",
    ));
    rules.extend(rule(
        "|RULEKIND=PasteMaskExpansion|SCOPE1EXPRESSION=All|PRIORITY=1|EXPANSION=5mil|",
    ));
    let mut arc = region_head(1, 0);
    arc.resize(45, 0);
    arc[21..25].copy_from_slice(&200_000_i32.to_le_bytes());
    arc[33..41].copy_from_slice(&90.0_f64.to_le_bytes());
    arc[41..45].copy_from_slice(&100_000_i32.to_le_bytes());
    let mut arcs = vec![1];
    block(&mut arcs, &arc);
    let board = read_board(&[
        ("ExtendedPrimitiveInformation", &info),
        ("Rules6", &rules),
        ("Arcs6", &arcs),
        ("Tracks6", &track(1, (0, 50), (100, 50))),
        ("Fills6", &fill(32, 0, (10, 0), (15, 5))),
        (
            "Regions6",
            &plain_region(1, "|KIND=0|", &square(0.0, 0.0, 10.0), &[]),
        ),
    ]);
    let openings: Vec<_> = board
        .graphics
        .iter()
        .filter(|g| !g.layer.is_copper())
        .map(|g| (g.layer, g.stroke.width))
        .collect();
    let top = Layer::SolderMask(Side::Top);
    assert_eq!(
        openings,
        [
            (top, 12 * MIL),
            (top, 14 * MIL),
            (Layer::SolderMask(Side::Bottom), 6 * MIL),
            (Layer::SolderPaste(Side::Bottom), 10 * MIL),
            (top, 8 * MIL),
        ]
    );
}

/// The default remains zero when a scoped rule could override the general one.
#[test]
fn primitive_mask_fallback_requires_a_known_rule_and_no_stored_value() {
    let width = |mode: &str, other: &str| {
        let mut info = Vec::new();
        let row = format!(
            "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=Fill|TYPE=Mask|SOLDERMASKEXPANSIONMODE={mode}|"
        );
        block(&mut info, row.as_bytes());
        let mut rules = rule(
            "|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=All|PRIORITY=2|EXPANSION=1.5748mil|USESEPARATEEXPANSIONS=TRUE|EXPANSIONBOTTOM=1.5748mil|",
        );
        rules.extend(rule(&format!(
            "|RULEKIND=SolderMaskExpansion|EXPANSION=3mil|{other}|"
        )));
        let board = read_board(&[
            ("ExtendedPrimitiveInformation", &info),
            ("Rules6", &rules),
            ("Fills6", &fill(32, 0, (10, 0), (15, 5))),
        ]);
        board
            .graphics
            .iter()
            .find(|g| g.layer == Layer::SolderMask(Side::Bottom))
            .map(|g| g.stroke.width)
    };
    let via = "SCOPE1EXPRESSION=IsVia|PRIORITY=1";
    assert_eq!(width("Rule", via), Some(80_000));
    assert_eq!(
        width("Rule", "SCOPE1EXPRESSION=IsFill|PRIORITY=1|ENABLED=FALSE"),
        Some(80_000)
    );
    assert_eq!(
        width("Rule", "SCOPE1EXPRESSION=InNet('A')|PRIORITY=3"),
        Some(80_000)
    );
    for scope in [
        "SCOPE1EXPRESSION=InNet('A')|PRIORITY=1",
        "SCOPE1EXPRESSION=IsFill|PRIORITY=2",
        "SCOPE1EXPRESSION=All|PRIORITY=1|USESEPARATEEXPANSIONS=TRUE|EXPANSIONBOTTOM=1mil",
        "SCOPE1EXPRESSION=All|PRIORITY=1|ISTENTINGTOP=TRUE",
    ] {
        assert_eq!(width("Rule", scope), Some(0), "{scope}");
    }
    assert_eq!(width("Rule|SOLDERMASKEXPANSION_MANUAL=0mil", via), Some(0));
    assert_eq!(width("Manual", via), Some(0));
    assert_eq!(
        width("Manual|SOLDERMASKEXPANSION_MANUAL=2mil", via),
        Some(4 * MIL)
    );
    assert_eq!(width("None", via), None);
}

#[test]
fn extended_primitive_information_opens_mask_and_paste_over_copper() {
    // AP13 / R3: expansions by stream index; negative ones shrink the opening.
    let mut info = Vec::new();
    for record in [
        "|PRIMITIVEINDEX=1|PRIMITIVEOBJECTID=Region|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=2mil|PASTEMASKEXPANSIONMODE=None|",
        "|PRIMITIVEINDEX=2|PRIMITIVEOBJECTID=Region|TYPE=Mask|SOLDERMASKEXPANSIONMODE=None|PASTEMASKEXPANSIONMODE=Manual|PASTEMASKEXPANSION_MANUAL=-1mil|",
        "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=TRACK|TYPE=Mask|SOLDERMASKEXPANSIONMODE=MANUAL|SOLDERMASKEXPANSION_MANUAL=1mil|PASTEMASKEXPANSIONMODE=rule|PASTEMASKEXPANSION_MANUAL=-1mil|",
        "|PRIMITIVEINDEX=1|PRIMITIVEOBJECTID=Track|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=-5mil|",
        "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=Fill|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=-1mil|",
        "|PRIMITIVEINDEX=1|PRIMITIVEOBJECTID=Fill|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=-3mil|",
    ] {
        block(&mut info, record.as_bytes());
    }
    let regions = [
        plain_region(1, "|KIND=0|", &square(0.0, 0.0, 10.0), &[]),
        plain_region(32, "|KIND=0|", &square(20.0, 0.0, 10.0), &[]),
        plain_region(
            1,
            "|KIND=0|",
            &square(40.0, 0.0, 20.0),
            &[square(46.0, 6.0, 8.0)],
        ),
    ]
    .concat();
    let tracks = [track(1, (0, 50), (100, 50)), track(1, (0, 80), (100, 80))].concat();
    let fills = [fill(1, 0, (0, 0), (5, 5)), fill(1, 0, (10, 0), (15, 5))].concat();
    let design = read_doc(
        &[
            ("ExtendedPrimitiveInformation", &info),
            ("Regions6", &regions),
            ("Tracks6", &tracks),
            ("Fills6", &fills),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let board = design.board.unwrap();
    let openings: Vec<_> = board
        .graphics
        .iter()
        .filter(|g| !g.layer.is_copper())
        .map(|g| {
            let size = g.shape.bbox();
            (
                g.layer,
                g.filled,
                g.stroke.width,
                size.width() / MIL,
                size.height() / MIL,
            )
        })
        .collect();
    let (mask, paste) = (Layer::SolderMask(Side::Top), Layer::SolderPaste(Side::Top));
    assert_eq!(
        openings,
        [
            // Track: 10 mil wide, 1 mil each side on the mask; paste 10 − 2 mil. The second
            // track's −5 mil leaves nothing.
            (mask, false, 12 * MIL, 100, 0),
            (paste, false, 8 * MIL, 100, 0),
            // Fill 5 × 5 mil inset by 1 mil; the second fill (−3 mil) collapses.
            (mask, true, 0, 3, 3),
            // Second region (bottom copper), grown by 2 mil with a 4 mil stroke.
            (Layer::SolderMask(Side::Bottom), true, 4 * MIL, 10, 10),
            // Third region inset by 1 mil, its hole grown by 1 mil.
            (paste, true, 0, 18, 18),
        ]
    );
    let Shape::Polygon(p) = &board.graphics.last().unwrap().shape else {
        panic!("polygon expected")
    };
    assert_eq!(p.holes.len(), 1);
    assert_eq!(p.holes[0].bbox().width(), 10 * MIL);
    assert_eq!(p.outline.bbox().min, Point::new(41 * MIL, MIL));
    // The openings that collapse are reported once, with their count.
    let collapsed: Vec<_> = design
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.pcb.collapsed-opening")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(collapsed.len(), 1, "{:?}", design.diagnostics);
    assert!(collapsed[0].starts_with("2 "), "{collapsed:?}");
}

fn polygon_record(layer: &str, net: i64, pour: i64) -> String {
    format!(
        "|LAYER={layer}|NET={net}|POURINDEX={pour}|VX0=0mil|VY0=0mil|VX1=10mil|VY1=0mil|VX2=10mil|VY2=10mil|"
    )
}

#[test]
fn nets_classes_and_pour_order() {
    // CX22: no empty-named net; AP15: classes from Classes6; AP18: inverted pour index.
    let mut nets = Vec::new();
    for name in ["GND", "", "USB_D_P", "USB_D_N"] {
        block(&mut nets, format!("|NAME={name}|").as_bytes());
    }
    let mut classes = Vec::new();
    for record in [
        "|KIND=0|NAME=All Nets|SUPERCLASS=TRUE|M0=GND|M1=USB_D_P|M2=USB_D_N|",
        "|KIND=0|NAME=DIFF90|SUPERCLASS=FALSE|M0=USB_D_P|M1=USB_D_N|",
        "|KIND=0|NAME=Other|SUPERCLASS=FALSE|M0=USB_D_N|M1=GND|",
        "|KIND=1|NAME=Parts|M0=GND|",
    ] {
        block(&mut classes, record.as_bytes());
    }
    let mut polygons = Vec::new();
    for (net, pour) in [(0, 1), (2, 18), (1, 5)] {
        block(&mut polygons, polygon_record("TOP", net, pour).as_bytes());
    }
    // Primitives name nets by file index: index 1 has no name, index 3 is USB_D_N.
    let mut tracks = track(1, (0, 0), (10, 0));
    tracks[5 + 3..5 + 5].copy_from_slice(&1_u16.to_le_bytes());
    let mut second = track(1, (0, 0), (10, 0));
    second[5 + 3..5 + 5].copy_from_slice(&3_u16.to_le_bytes());
    // Neither is part of a polygon.
    for record in [&mut tracks, &mut second] {
        record[5 + 5..5 + 7].fill(0xFF);
    }
    tracks.extend(second);
    let board = read_board(&[
        ("Nets6", &nets),
        ("Classes6", &classes),
        ("Polygons6", &polygons),
        ("Tracks6", &tracks),
    ]);
    let names: Vec<_> = board
        .nets
        .iter()
        .map(|n| (n.name.as_str(), n.class.as_deref()))
        .collect();
    assert_eq!(
        names,
        [
            ("GND", Some("Other")),
            ("USB_D_P", Some("DIFF90")),
            ("USB_D_N", Some("DIFF90"))
        ]
    );
    let nets_of: Vec<_> = board
        .tracks
        .iter()
        .map(|t| t.net.map(|n| board.nets[n].name.as_str()))
        .collect();
    assert_eq!(nets_of, [None, Some("USB_D_N")]);
    let zones: Vec<_> = board
        .zones
        .iter()
        .map(|z| (z.net.map(|n| board.nets[n].name.as_str()), z.priority))
        .collect();
    assert_eq!(zones, [(Some("GND"), 17), (Some("USB_D_P"), 0), (None, 13)]);
}

#[test]
fn layer_names_out_of_range_name_no_layer() {
    // AP20: MID255, PLANE0, PLANE250 and MECHANICAL0 are not layers.
    let mut polygons = Vec::new();
    for layer in ["MID255", "PLANE0", "PLANE250", "MECHANICAL0", "MID0", "TOP"] {
        block(&mut polygons, polygon_record(layer, -1, 0).as_bytes());
    }
    let board = read_board(&[("Polygons6", &polygons)]);
    let layers: Vec<_> = board.zones.iter().map(|z| z.layer).collect();
    assert_eq!(layers, [Layer::TOP_COPPER]);
}

#[test]
fn layer_name_and_file_name_special_strings_are_substituted() {
    // AP21: `.Layer_Name` is the text's own layer; the file name is known too.
    let texts = [
        text(&TextRec::default(), "'.Layer_Name'"),
        text(&TextRec::default(), ".layer_name"),
        text(
            &TextRec::default(),
            "rev '.PCB_Revision' of '.Pcb_File_Name_No_Path'",
        ),
    ]
    .concat();
    let design = read_doc(
        &[("Texts6", &texts)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|LAYER33NAME=Top Overlay|",
    );
    let got: Vec<_> = design
        .board
        .as_ref()
        .unwrap()
        .texts
        .iter()
        .map(|t| t.text.text.as_str())
        .collect();
    assert_eq!(
        got,
        [
            "Top Overlay",
            "Top Overlay",
            "rev '.PCB_Revision' of records.PcbDoc"
        ]
    );
}

#[test]
fn components_have_normalised_angles_canonical_keys_and_schematic_ids() {
    // CX4, CX18, CX19, CONTRACT D9 (non-finite numbers).
    let mut components = Vec::new();
    for record in [
        "|X=0mil|Y=0mil|ROTATION=360|SOURCEUNIQUEID=\\SHEETA\\SYMBOLB|UNIQUEID=OWN|SOURCEDESCRIPTION=Part|FOOTPRINTDESCRIPTION=Footprint|",
        "|X=0mil|Y=0mil|ROTATION=-90|UNIQUEID=OWN2|FOOTPRINTDESCRIPTION=Only footprint|",
        "|X=inf|Y=NaNmil|ROTATION=NaN|SOURCEDESCRIPTION=x|UNICODE__SOURCEDESCRIPTION=177,49,48,37|",
    ] {
        block(&mut components, record.as_bytes());
    }
    let mut pad = vec![0_u8; 110];
    pad[0] = 1;
    pad[3..5].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    pad[7..9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    pad[52..60].copy_from_slice(&(-450.0_f64).to_le_bytes());
    let mut pads = vec![2];
    for bytes in [&[1, b'1'][..], &[], &[], &[], &pad, &[]] {
        block(&mut pads, bytes);
    }
    let board = read_board(&[("Components6", &components), ("Pads6", &pads)]);
    let c = &board.components;
    assert_eq!(
        c.iter().map(|c| c.rotation).collect::<Vec<_>>(),
        [0.0, 270.0, 0.0]
    );
    assert_eq!(c[0].uid.as_deref(), Some("SYMBOLB"));
    assert_eq!(c[1].uid.as_deref(), Some("OWN2"));
    assert_eq!(c[0].properties["description"], "Part");
    assert_eq!(c[1].properties["description"], "Only footprint");
    assert_eq!(c[2].properties["description"], "±10%");
    assert_eq!(c[2].position, Point::ZERO);
    assert!((board.pads[0].rotation - 270.0).abs() < 1e-9);
}

#[test]
fn board_diagnostic_codes_follow_the_shared_grammar() {
    // CX23: `altium.pcb.kebab-name`.
    let tracks = [track(5, (0, 0), (10, 0)), vec![99, 0, 0, 0, 0]].concat();
    let design = read_doc(
        &[("Tracks6", &tracks)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    assert!(design.diagnostics.len() >= 2);
    for d in &design.diagnostics {
        let rest = d
            .code
            .strip_prefix("altium.pcb.")
            .unwrap_or_else(|| panic!("{}", d.code));
        assert!(
            !rest.is_empty()
                && rest.split('-').all(|w| !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())),
            "{}",
            d.code
        );
    }
}

#[test]
fn truetype_cap_heights_use_the_model_font_families() {
    // DR-5: the cap height stored for a TrueType text must be the one the drawing divides by
    // (`FontFamily::cap_ratio`), so the em it rebuilds is Altium's 0.895 of the cell.
    use ecad_model::geometry::FontFamily;
    let with_font = |name: &str| {
        let mut rec = text(
            &TextRec {
                truetype: true,
                ..TextRec::default()
            },
            "x",
        );
        // Record id, block length, then the font name (UTF-16, 32 units) at offset 46.
        let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        rec[5 + 46..5 + 46 + units.len()].copy_from_slice(&units);
        rec
    };
    let names = ["Courier New", "Georgia", "Arial", "Times New Roman"];
    let texts: Vec<u8> = names.iter().flat_map(|n| with_font(n)).collect();
    let board = read_board(&[("Texts6", &texts)]);
    let got: Vec<_> = board.texts.iter().map(|t| t.text.style.height).collect();
    let want: Vec<_> = names
        .iter()
        .map(|n| (60.0 * MIL as f64 * 0.895 * FontFamily::from_name(n).cap_ratio()).round() as i64)
        .collect();
    assert_eq!(got, want);
}

#[test]
fn library_extended_information_accepts_per_type_indices_when_the_kind_differs() {
    // Neither index names a matching record in Data. Track 0 and Fill 1 are per-type indices.
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(fill(1, 0, (0, 0), (5, 5)));
    data.extend(track(1, (0, 50), (100, 50)));
    data.extend(fill(1, 0, (10, 0), (20, 10)));
    let mut info = Vec::new();
    for record in [
        "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=Track|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=1mil|",
        "|PRIMITIVEINDEX=1|PRIMITIVEOBJECTID=Fill|TYPE=Mask|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=2mil|",
    ] {
        block(&mut info, record.as_bytes());
    }
    let bytes = compound(&[
        ("FP", &data),
        ("FP/ExtendedPrimitiveInformation/Data", &info),
    ]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    let fp = &design.footprints[0];
    let openings: Vec<_> = fp
        .graphics
        .iter()
        .filter(|g| g.layer == Layer::SolderMask(Side::Top))
        .map(|g| {
            let size = g.shape.bbox();
            (
                g.filled,
                g.stroke.width,
                size.width() / MIL,
                size.height() / MIL,
            )
        })
        .collect();
    assert_eq!(
        openings,
        [
            // The track, 1 mil each side.
            (false, 12 * MIL, 100, 0),
            // The second fill (10 × 10 mil) grown by 2 mil with a 4 mil stroke.
            (true, 4 * MIL, 10, 10),
        ]
    );
}

#[test]
fn skipped_geometry_is_reported_once_per_kind() {
    // AL7 (CONTRACT D9): input with geometry that the reader skips is counted, not dropped
    // silently.
    let mut multi = text(&TextRec::default(), "multi");
    multi[5] = 74; // Multi-Layer
    let texts = [multi, text(&TextRec::default(), "kept")].concat();
    let bodies = [step_body(0xFFFF), step_body(0xFFFF)].concat();
    let mut polygons = Vec::new();
    block(&mut polygons, polygon_record("MID5", 0, 0).as_bytes());
    let mut dimensions = Vec::new();
    // Each `Dimensions6` record has two bytes before its property block (AP5-5); angular
    // dimensions are not drawn.
    for _ in 0..2 {
        dimensions.extend([0, 0]);
        block(&mut dimensions, b"|LAYER=MECHANICAL1|DIMENSIONKIND=0|\0");
    }
    let design = read_doc(
        &[
            ("Texts6", &texts),
            ("ComponentBodies6", &bodies),
            ("Polygons6", &polygons),
            ("Dimensions6", &dimensions),
            ("EmbeddedBoards6", &[]),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let got: Vec<_> = design
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.pcb.unsupported-record")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        got,
        [
            "2 dimension(s) skipped: not supported",
            "2 free 3D body(ies) without a component skipped: not supported",
            "1 polygon(s) on a layer with no model layer skipped: not supported",
        ]
    );
    // AP5-7: the Multi-Layer text is copied to both copper layers.
    let board = design.board.unwrap();
    let texts: Vec<_> = board
        .texts
        .iter()
        .map(|t| (t.text.text.as_str(), t.layer))
        .collect();
    assert_eq!(
        texts,
        [
            ("multi", Layer::TOP_COPPER),
            ("multi", Layer::BOTTOM_COPPER),
            ("kept", Layer::Silkscreen(Side::Top)),
        ]
    );
}

#[test]
fn keep_outs_on_a_negative_plane_keep_their_own_restrictions() {
    // A keep-out on an internal plane is not plane-copper removal: it carries the restrictions
    // it stores (here tracks only), like on any other copper layer, and is not plain artwork
    // that would void the plane.
    let props = concat!(
        "|LAYER_V8_0NAME=Top Layer|LAYER_V8_0LAYERID=16777217|LAYER_V8_0COPTHICK=1.4mil",
        "|LAYER_V8_1NAME=Internal Plane 1|LAYER_V8_1LAYERID=16842753|LAYER_V8_1COPTHICK=1.4mil",
        "|LAYER_V8_2NAME=Bottom Layer|LAYER_V8_2LAYERID=16842751|LAYER_V8_2COPTHICK=1.4mil|",
    );
    let mut keepout = extend_record(&track(39, (0, 0), (10, 0)), 46, 45, &[0x02]);
    keepout[5 + 2] = 2;
    let board = read_doc(&[("Tracks6", &keepout)], props).board.unwrap();
    assert_eq!(board.negative_planes, [Layer::Copper(1)]);
    let got: Vec<_> = board
        .graphics
        .iter()
        .map(|g| (g.layer, g.keepout))
        .collect();
    assert_eq!(
        got,
        [(
            Layer::Copper(1),
            Some(KeepOut {
                tracks: true,
                ..KeepOut::NONE
            })
        )]
    );
    assert!(board.tracks.is_empty(), "{:?}", board.tracks);
}

#[test]
fn regions_on_mechanical_layers_above_16_with_a_role_keep_their_layer() {
    // A4-1: a region names its layer in `V7_LAYER`; the legacy byte saturates at 72
    // (Mechanical 16). A layer above 16 with a role maps to that role, not to Mechanical 16.
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535",
        "|V9_CACHE_LAYER0_LAYERID=16908308|V9_CACHE_LAYER0_MECHKIND=CourtyardTop",
        "|V9_CACHE_LAYER1_LAYERID=16908309|",
    );
    let regions = [
        plain_region(
            72,
            "|KIND=0|V7_LAYER=MECHANICAL20",
            &square(0.0, 0.0, 10.0),
            &[],
        ),
        plain_region(
            72,
            "|KIND=0|V7_LAYER=MECHANICAL21",
            &square(0.0, 0.0, 10.0),
            &[],
        ),
        plain_region(
            72,
            "|KIND=0|V7_LAYER=MECHANICAL16",
            &square(0.0, 0.0, 10.0),
            &[],
        ),
    ]
    .concat();
    let board = read_doc(&[("Regions6", &regions)], props).board.unwrap();
    let layers: Vec<_> = board.graphics.iter().map(|g| g.layer).collect();
    assert_eq!(
        layers,
        [
            Layer::Courtyard(Side::Top),
            Layer::Mechanical(21),
            Layer::Mechanical(16)
        ]
    );
}

#[test]
fn invalid_stack_ids_cannot_redirect_copper_to_another_layer() {
    let tracks = [track(1, (0, 0), (10, 0)), track(32, (0, 0), (10, 0))].concat();
    let design = read_doc(
        &[("Tracks6", &tracks)],
        concat!(
            "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=257",
            "|V9_STACK_LAYER2_LAYERID=65537|V9_STACK_LAYER3_LAYERID=65793",
            "|V9_STACK_LAYER4_LAYERID=1|V9_STACK_LAYER5_LAYERID=65535|",
        ),
    );
    let b = design.board.unwrap();
    assert_eq!(b.copper_layer_count, 3);
    assert_eq!(b.negative_planes, [Layer::Copper(1)]);
    assert_eq!(b.tracks[0].layer, Layer::TOP_COPPER);
    assert_eq!(b.tracks[1].layer, Layer::BOTTOM_COPPER);
    assert!(
        design
            .diagnostics
            .iter()
            .any(|d| d.code == "altium.pcb.unsupported-record")
    );
}

#[test]
fn out_of_range_finite_lengths_cannot_overflow_stack_or_origin_math() {
    let mut components = Vec::new();
    block(&mut components, b"|X=1e100mm|Y=-1e100mil|HEIGHT=3mm|");
    let design = read_doc(
        &[("Components6", &components)],
        concat!(
            "|ORIGINX=-1e100mm|ORIGINY=1e100mil",
            "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1e100mil",
            "|V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=1mm",
            "|V9_STACK_LAYER2_LAYERID=65535|V9_STACK_LAYER2_COPTHICK=1e100mil|",
        ),
    );
    let b = design.board.unwrap();
    assert_eq!(b.thickness, 1_000_000);
    assert_eq!(b.components[0].position, Point::ZERO);
    assert_eq!(b.components[0].height, Some(3_000_000));
}

#[test]
fn mechanical_layers_above_255_do_not_wrap_and_glue_points_are_adhesive() {
    // A4-7: Mechanical 257 must not take over Mechanical 1's role and name; MECHKIND
    // GluePointsTop is the model's adhesive layer.
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535",
        "|V9_CACHE_LAYER0_LAYERID=16908545|V9_CACHE_LAYER0_MECHKIND=CourtyardTop",
        "|V9_CACHE_LAYER0_NAME=Far",
        "|V9_CACHE_LAYER1_LAYERID=16908289|V9_CACHE_LAYER1_NAME=First",
        "|V9_CACHE_LAYER2_LAYERID=16908290|V9_CACHE_LAYER2_MECHKIND=GluePointsTop",
        "|V9_CACHE_LAYER2_NAME=Glue|",
    );
    let tracks = [track(57, (0, 0), (10, 0)), track(58, (0, 0), (10, 0))].concat();
    let design = read_doc(&[("Tracks6", &tracks)], props);
    let board = design.board.unwrap();
    let layers: Vec<_> = board.graphics.iter().map(|g| g.layer).collect();
    assert_eq!(layers, [Layer::Mechanical(1), Layer::Adhesive(Side::Top)]);
    let names: Vec<_> = board
        .layers
        .iter()
        .filter(|l| !l.layer.is_copper())
        .filter(|l| ["Far", "First", "Glue"].contains(&l.name.as_str()))
        .map(|l| (l.layer, l.name.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            (Layer::Mechanical(1), "First"),
            (Layer::Adhesive(Side::Top), "Glue")
        ]
    );
    assert!(
        design.diagnostics.iter().any(|d| d.message
            == "1 mechanical layer(s) numbered above 255 skipped: not supported"),
        "{:?}",
        design.diagnostics
    );
}

const PLANE_STACK: &str = concat!(
    "|V9_STACK_LAYER0_LAYERID=16777217|V9_STACK_LAYER1_LAYERID=16842753",
    "|V9_STACK_LAYER2_LAYERID=16842751",
    "|VX0=0mil|VY0=0mil|VX1=100mil|VY1=0mil|VX2=100mil|VY2=50mil|VX3=0mil|VY3=50mil",
    "|VX4=0mil|VY4=0mil|",
);

#[test]
fn a_plane_without_a_split_takes_its_net_from_board6() {
    // A4-5 / CONTRACT D6: a plane with no split-plane polygon is the board area on the net
    // `PLANE<n>NETNAME` names: an outline-only zone, so pads and vias on that net connect.
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=GND|");
    let props = format!("{PLANE_STACK}PLANE1NETNAME=GND|PLANE2NETNAME=(No Net)|");
    let board = read_doc(&[("Nets6", &nets)], &props).board.unwrap();
    assert_eq!(board.negative_planes, [Layer::Copper(1)]);
    assert_eq!(board.zones.len(), 1, "{:?}", board.zones);
    let zone = &board.zones[0];
    assert_eq!(zone.layer, Layer::Copper(1));
    assert_eq!(board.nets[zone.net.unwrap()].name, "GND");
    assert_eq!(zone.outline, board.outlines[0]);
    assert!(zone.fill.is_empty() && zone.keepout.is_none(), "{zone:?}");
    // "(No Net)" or a name that is no net adds nothing.
    block(&mut nets, b"|NAME=(No Net)|");
    for name in ["(No Net)", "VCC"] {
        let props = format!("{PLANE_STACK}PLANE1NETNAME={name}|");
        let board = read_doc(&[("Nets6", &nets)], &props).board.unwrap();
        assert!(board.zones.is_empty(), "{name}: {:?}", board.zones);
    }
    // A split-plane polygon already describes the plane: no second zone.
    let mut polygons = Vec::new();
    block(
        &mut polygons,
        concat!(
            "|LAYER=PLANE1|POLYGONTYPE=Split Plane|NET=0|POURINDEX=0",
            "|VX0=0mil|VY0=0mil|VX1=50mil|VY1=0mil|VX2=50mil|VY2=50mil|VX3=0mil|VY3=50mil",
            "|VX4=0mil|VY4=0mil|",
        )
        .as_bytes(),
    );
    let board = read_doc(&[("Nets6", &nets), ("Polygons6", &polygons)], &props)
        .board
        .unwrap();
    assert_eq!(board.zones.len(), 1, "{:?}", board.zones);
    assert_eq!(board.zones[0].outline.bbox().width(), 50 * MIL);
}

#[test]
fn a_free_region_on_a_plane_is_void_artwork() {
    // Objects drawn on an Altium plane layer are voids (CONTRACT D6). A region that belongs
    // to no split-plane polygon is stored like a fill there: filled artwork, holes kept.
    let regions = plain_region(
        39,
        "|KIND=0|",
        &square(0.0, 0.0, 40.0),
        &[square(10.0, 10.0, 10.0)],
    );
    let board = read_doc(&[("Regions6", &regions)], PLANE_STACK)
        .board
        .unwrap();
    assert!(board.zones.is_empty(), "{:?}", board.zones);
    assert_eq!(board.graphics.len(), 1);
    let g = &board.graphics[0];
    assert_eq!(g.layer, Layer::Copper(1));
    assert!(g.filled && !g.clear);
    let Shape::Polygon(poly) = &g.shape else {
        panic!("{:?}", g.shape)
    };
    assert_eq!(poly.holes.len(), 1);
}

#[test]
fn library_footprints_share_one_parsed_layer_stack() {
    // A4-8: the library's layer stack and mechanical roles are parsed once and given to every
    // footprint; what that parse skips is reported once, not once per footprint.
    let mut library = Vec::new();
    block(
        &mut library,
        concat!(
            "|V9_CACHE_LAYER0_LAYERID=16908289|V9_CACHE_LAYER0_MECHKIND=CourtyardTop",
            "|V9_CACHE_LAYER0_NAME=Yard|V9_CACHE_LAYER1_LAYERID=16908545|\0",
        )
        .as_bytes(),
    );
    let footprint = |name: &[u8]| {
        let mut data = Vec::new();
        block(&mut data, name);
        data.extend(track(57, (0, 0), (10, 0)));
        data
    };
    let (a, b, c) = (footprint(b"A"), footprint(b"B"), footprint(b"C"));
    let bytes = compound(&[("Library", &library), ("A", &a), ("B", &b), ("C", &c)]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    assert_eq!(design.footprints.len(), 3);
    for fp in &design.footprints {
        assert_eq!(fp.graphics[0].layer, Layer::Courtyard(Side::Top));
        assert!(
            fp.layers
                .iter()
                .any(|l| l.layer == Layer::Courtyard(Side::Top) && l.name == "Yard"),
            "{:?}",
            fp.layers
        );
    }
    let skipped: Vec<_> = design
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("above 255"))
        .collect();
    assert_eq!(skipped.len(), 1, "{:?}", design.diagnostics);
}

#[test]
fn diff_pairs_xsignals_length_rules_and_permittivity() {
    let mut nets = Vec::new();
    for n in ["D_P", "D_N", "QSPI_CLK"] {
        block(&mut nets, format!("|NAME={n}|").as_bytes());
    }
    let mut pairs = Vec::new();
    block(
        &mut pairs,
        b"|NAME=D|POSITIVENETNAME=D_P|NEGATIVENETNAME=D_N|",
    );
    let mut classes = Vec::new();
    block(
        &mut classes,
        b"|NAME=HS|KIND=0|SUPERCLASS=FALSE|M0=QSPI_CLK|",
    );
    block(&mut classes, b"|NAME=DP|KIND=6|SUPERCLASS=FALSE|M0=D|");
    let mut signal_classes = Vec::new();
    block(
        &mut signal_classes,
        b"|NAME=USB|KIND=10|SUPERCLASS=FALSE|M0=X1|",
    );
    let mut rules = Vec::new();
    for r in [
        "|RULEKIND=Length|NAME=L|ENABLED=TRUE|PRIORITY=1|SCOPE1EXPRESSION=InNetClass('HS')|MINLIMIT=100mil|MAXLIMIT=2000mil|",
        "|RULEKIND=MatchedLengths|NAME=M|ENABLED=TRUE|PRIORITY=2|SCOPE1EXPRESSION=InDifferentialPairClass('DP')|TOLERANCE=10mil|CHECKNETSINDIFFPAIR=TRUE|CHECKDIFFPAIRVSDIFFPAIR=FALSE|CHECKXSIGNALS=FALSE|CHECKOTHERS=FALSE|",
        "|RULEKIND=MatchedLengths|NAME=X|ENABLED=FALSE|SCOPE1EXPRESSION=InxSignalClass('USB')|TOLERANCE=5mil|CHECKXSIGNALS=TRUE|",
    ] {
        rules.extend(2u16.to_le_bytes());
        block(&mut rules, r.as_bytes());
    }
    let board = read_doc(
        &[
            ("Nets6", &nets),
            ("DifferentialPairs6", &pairs),
            ("Classes6", &classes),
            ("SignalClasses", &signal_classes),
            ("Rules6", &rules),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil\
         |V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=10mil|V9_STACK_LAYER1_DIELCONST=4.100|V9_STACK_LAYER1_DIELLOSSTANGENT=0.015\
         |V9_STACK_LAYER2_LAYERID=65535|V9_STACK_LAYER2_COPTHICK=1mil\
         |PINPAIRCOUNT=1|PINPAIRNAME0=X1|PINPAIRPINS0=U3-5,R6-2,R6-1,J5-3|",
    )
    .board
    .unwrap();
    let dielectric = &board.stackup[1];
    assert_eq!(dielectric.dielectric_constant, Some(4.1));
    assert_eq!(dielectric.loss_tangent, Some(0.015));
    assert_eq!(board.diff_pairs.len(), 1);
    assert_eq!(board.diff_pairs[0].classes, vec!["DP".to_owned()]);
    assert_eq!(board.xsignals[0].pins.len(), 4);
    assert_eq!(board.xsignals[0].pins[0].designator, "U3");
    assert_eq!(board.xsignals[0].classes, vec!["USB".to_owned()]);
    let r = &board.length_rules;
    assert_eq!(r.len(), 3);
    assert_eq!(r[0].nets, vec![board.net_by_name("QSPI_CLK").unwrap()]);
    assert_eq!((r[0].min, r[0].max), (Some(100 * MIL), Some(2000 * MIL)));
    assert_eq!(r[1].kind, ecad_model::board::LengthRuleKind::Skew);
    assert_eq!(r[1].nets.len(), 2);
    assert_eq!(r[1].tolerance, Some(10 * MIL));
    assert!(!r[2].enabled);
    assert_eq!(r[2].xsignals, vec!["X1".to_owned()]);
}

#[test]
fn grouped_rule_queries_accept_escaped_quotes_but_reject_combined_filters() {
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=CLK'1|");
    block(&mut nets, b"|NAME=CLK\"2|");
    let mut classes = Vec::new();
    block(&mut classes, b"|NAME=G|KIND=10|M0=B|M1=A|M2=B|");
    let rules = [
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=( (InNet('CLK''1')) )|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=InNet(\"CLK\"\"2\")|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=InNet('CLK'1')|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=(InNet('CLK''1')) Or (InNet('A'))|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=(InxSignalClass('G'))|"),
        rule("|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=( IsVia )|SOLDERMASKFROMHOLE=T|"),
    ]
    .concat();
    let board = read_doc(
        &[
            ("Nets6", &nets),
            ("Rules6", &rules),
            ("SignalClasses", &classes),
            ("Vias6", &via(0, 2, false, false, None)),
        ],
        "|PINPAIRCOUNT=2|PINPAIRNAME0=A|PINPAIRNAME1=B|",
    )
    .board
    .unwrap();
    let r = &board.length_rules;
    assert_eq!(r[0].nets, [0]);
    assert_eq!(r[0].scope, "( (InNet('CLK''1')) )");
    assert_eq!(r[1].nets, [1]);
    assert_eq!(r[2].nets.len(), 0);
    assert_eq!(r[3].nets.len(), 0);
    assert_eq!(r[4].xsignals, ["B", "A"]);
    assert_eq!(mask(&board), [[Some(14), Some(14)]]);
}

#[test]
fn rule_resolution_preserves_scopes_and_matches_every_pad_of_a_pin() {
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=A|");
    block(&mut nets, b"|NAME=B|");
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEDESIGNATOR=U1|");
    let mut pads = Vec::new();
    for (number, net) in [(b'1', u16::MAX), (b'1', 0), (b'2', 1)] {
        let mut main = [0u8; 110];
        main[0] = 1;
        main[3..5].copy_from_slice(&net.to_le_bytes());
        main[21..25].copy_from_slice(&200_000_i32.to_le_bytes());
        main[25..29].copy_from_slice(&200_000_i32.to_le_bytes());
        pads.push(2);
        for bytes in [&[1, number][..], &[], &[], &[], &main, &[]] {
            block(&mut pads, bytes);
        }
    }
    let scope = " InXSignal ( 'Path' ) ";
    let rules = [
        rule(&format!(
            "|RULEKIND=LENGTH|SCOPE1EXPRESSION={scope}|ENABLED=T|"
        )),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=InxSignal('Path') Or InxSignal('Other')|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=inxsignalclass('All xSignals')|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=INNET(\"B\")|ENABLED=1|"),
        rule("|RULEKIND=Length|SCOPE1EXPRESSION=InxSignal('Unknown')|"),
        rule(
            "|RULEKIND=SolderMaskExpansion|SCOPE1EXPRESSION=IsVia|ENABLED=T|SOLDERMASKFROMHOLE=1|",
        ),
    ]
    .concat();
    let board = read_doc(
        &[
            ("Nets6", &nets),
            ("Components6", &components),
            ("Pads6", &pads),
            ("Rules6", &rules),
            ("Vias6", &via(0, 2, false, false, None)),
        ],
        "|PINPAIRCOUNT=1|PINPAIRNAME0=Path|PINPAIRPINS0=U1-1,U1-2|",
    )
    .board
    .unwrap();
    let r = &board.length_rules;
    assert_eq!(r.len(), 5);
    assert!(r[0].enabled && r[3].enabled);
    assert_eq!(r[0].scope, scope);
    for i in [0, 2] {
        assert_eq!(r[i].xsignals, ["Path"]);
        assert_eq!(r[i].nets, [0, 1]);
    }
    for i in [1, 4] {
        assert!(r[i].xsignals.is_empty() && r[i].nets.is_empty());
    }
    assert_eq!(r[3].nets, [1]);
    assert_eq!(mask(&board), [[Some(14), Some(14)]]);
}

#[test]
fn project_uses_the_first_readable_board_without_importing_later_board_diagnostics() {
    let manifest = b"[Document1]\nDocumentPath=missing.PcbDoc\n\
        [Document2]\nDocumentPath=./Boards/old/../Main.PcbDoc\n\
        [Document3]\nDocumentPath=Other.PcbDoc\n";
    let mut props = Vec::new();
    block(&mut props, b"|LAYER1NEXT=32|");
    let design = source::read_project("Demo.PrjPcb", manifest, |name| match name {
        "missing.PcbDoc" => Err("missing".to_owned()),
        "Boards/Main.PcbDoc" => Ok(compound(&[("Board6", &props)])),
        "Other.PcbDoc" => Ok(compound(&[("Board6", &props), ("Tracks6", &[255])])),
        _ => panic!("unexpected path {name}"),
    });
    assert!(design.board.is_some());
    assert_eq!(
        design
            .diagnostics
            .iter()
            .map(|d| d.code.as_str())
            .collect::<Vec<_>>(),
        [
            "altium.project.missing-document",
            "altium.project.extra-board"
        ]
    );
}

#[test]
fn a_project_resolves_document_expressions_in_schematic_and_silk_text() {
    let manifest = "[Document1]\nDocumentPath=Demo.SchDoc\n[Document2]\nDocumentPath=Demo.PcbDoc\n\
        [Parameter1]\nName=Prefix\nValue=BRD\n[Parameter2]\nName=Build\nValue=09\n\
        [Parameter3]\nName=Title\nValue=Main\n[Parameter4]\nName=Code\nValue==Prefix+'-'+Build";
    let sch = "|HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0\n\
        |RECORD=31\n|RECORD=41|NAME=Title|TEXT=Controller\n|RECORD=41|NAME=SheetNumber|TEXT=2\n\
        |RECORD=41|NAME=SheetTotal|TEXT=4\n|RECORD=4|TEXT==Title+', Schematic'\n\
        |RECORD=4|TEXT==Code+'-SCH'\n|RECORD=4|TEXT==SheetNumber+' of '+SheetTotal\n\
        |RECORD=4|TEXT==CurrentDate\n|RECORD=4|TEXT==CurrentTime\n|RECORD=4|TEXT==Unknown";
    let mut props = Vec::new();
    block(
        &mut props,
        b"|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let texts = [
        text(&TextRec::default(), "'.prefix'-0'.Build'"),
        text(&TextRec::default(), ".Code"),
        text(&TextRec::default(), "'.Print_Date'_'.Unknown'"),
    ]
    .concat();
    let board = compound(&[("Board6", &props), ("Texts6", &texts)]);
    let d = source::read_project("Demo.PrjPcb", manifest.as_bytes(), |name| {
        Ok(if name.ends_with(".SchDoc") {
            sch.as_bytes().to_vec()
        } else {
            board.clone()
        })
    });
    let t = &d.schematic.as_ref().unwrap().sheets[0].texts;
    let values: Vec<_> = t.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(
        &values[..3],
        ["Controller, Schematic", "BRD-09-SCH", "2 of 4"]
    );
    // Nobody gave a time, so the fields stay as written.
    assert_eq!(values[3..5], ["=CurrentDate", "=CurrentTime"]);
    assert_eq!(values[5], "=Unknown");
    let t = &d.board.as_ref().unwrap().texts;
    assert_eq!(t[0].text.text, "BRD-009");
    assert_eq!(t[1].text.text, "BRD-09");
    assert!(
        t[2].text.text.contains("'.Print_Date'") && t[2].text.text.ends_with("_'.Unknown'"),
        "{t:?}"
    );
}

#[test]
fn indexed_channels_take_physical_order_from_their_placed_uid_paths() {
    let manifest = b"[Design]\nChannelDesignatorFormatString=$Component_$ChannelIndex\n\
        [Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Child.SchDoc\n\
        [Document3]\nDocumentPath=Main.PcbDoc\n";
    let top = b"|HEADER=Version 5.0\n|RECORD=31\n\
        |RECORD=15|UNIQUEID=A|NAME=Unit|FILENAME=Child.SchDoc\n\
        |RECORD=15|UNIQUEID=B|NAME=Unit|FILENAME=Child.SchDoc\n";
    let child = b"|HEADER=Version 5.0\n|RECORD=31\n\
        |RECORD=1|UNIQUEID=PART|LIBREFERENCE=Resistor\n|RECORD=34|OWNERINDEX=1|TEXT=R1\n\
        |RECORD=1|UNIQUEID=UNPLACED|LIBREFERENCE=Cap\n|RECORD=34|OWNERINDEX=3|TEXT=C1\n";
    let load = |second: &str| {
        let mut components = Vec::new();
        let mut props = Vec::new();
        block(&mut props, b"|VERSION=5.0|");
        let mut texts = Vec::new();
        for (i, (channel, contents)) in [("A", "R1_2"), ("B", second)].into_iter().enumerate() {
            block(
                &mut components,
                format!("|SOURCEDESIGNATOR=R1|SOURCEUNIQUEID=\\{channel}\\PART|").as_bytes(),
            );
            let mut record = text(&TextRec::default(), contents);
            record[5 + 7..5 + 9].copy_from_slice(&u16::try_from(i).unwrap().to_le_bytes());
            record[5 + 41] = 1;
            texts.extend(record);
        }
        let pcb = compound(&[
            ("Board6", &props),
            ("Components6", &components),
            ("Texts6", &texts),
        ]);
        let design = source::read_project("Demo.PrjPcb", manifest, |name| {
            Ok(match name {
                "Top.SchDoc" => top.to_vec(),
                "Child.SchDoc" => child.to_vec(),
                "Main.PcbDoc" => pcb.clone(),
                _ => return Err("unknown".to_owned()),
            })
        });
        design.schematic.unwrap()
    };
    let s = load("R1_1");
    assert_eq!(s.sheets[1].symbols[0].designator_in("/A"), "R1_2");
    assert_eq!(s.sheets[1].symbols[1].designator_in("/B"), "C1_1");
    assert_eq!(s.sheets[0].sheet_symbols[0].name, "Unit");
    assert_eq!(s.instances[1].name, "2");
    assert_eq!(s.instances[2].name, "1");

    // A stale or conflicting board cannot collapse both instances onto R1_2.
    for second in [".Designator", "R1_2", "R1_7"] {
        let fallback = load(second);
        let r = &fallback.sheets[1].symbols[0];
        assert_eq!(r.designator_in("/A"), "R1_1");
        assert_eq!(r.designator_in("/B"), "R1_2");
    }
}

#[test]
fn library_footprints_keep_their_designator_and_comment_placeholders() {
    // AP5-1: a footprint has no designator or comment, so the special strings stay literal.
    let mut data = Vec::new();
    block(&mut data, b"FP");
    let mut designator = text(&TextRec::default(), ".Designator");
    designator[5 + 41] = 1;
    let mut comment = text(&TextRec::default(), ".Comment");
    comment[5 + 40] = 1;
    data.extend(designator);
    data.extend(comment);
    data.extend(text(&TextRec::default(), ".Designator"));
    let bytes = compound(&[("FP", &data)]);
    let design = altium_tools::read_pcblib("lib.PcbLib", &bytes).unwrap();
    let got: Vec<_> = design.footprints[0]
        .texts
        .iter()
        .map(|t| t.text.text.as_str())
        .collect();
    assert_eq!(got, [".Designator", ".Comment", ".Designator"]);
}

/// A 252-byte barcode text: font type 0 at byte 43, overridden by 2 at byte 160, a
/// `w × h` mil rectangle, `margin` mil, symbology `kind` and inversion.
fn barcode_text(content: &str, kind: u8, inverted: bool, margin: i32) -> Vec<u8> {
    let mut record = text(
        &TextRec {
            rect: (200, 50),
            ..TextRec::default()
        },
        content,
    );
    let body = 5;
    record[body + 145..body + 149].copy_from_slice(&(margin * 10_000).to_le_bytes());
    record[body + 149..body + 153].copy_from_slice(&(margin * 10_000).to_le_bytes());
    record[body + 157] = kind;
    record[body + 159] = u8::from(inverted);
    record[body + 160] = 2;
    record
}

#[test]
fn barcode_texts_are_drawn_as_bars() {
    // AP5-2: byte 160 says barcode, so the payload is bars, not letters.
    let texts = [
        barcode_text("ABC123", 0, false, 10),
        barcode_text("ABC123", 1, false, 0),
        barcode_text("ABC", 0, true, 10),
        barcode_text("abc", 0, false, 0),
    ]
    .concat();
    let design = read_doc(
        &[("Texts6", &texts)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let board = design.board.unwrap();
    assert!(board.texts.is_empty(), "{:?}", board.texts);
    let polygons: Vec<_> = board
        .graphics
        .iter()
        .map(|g| {
            assert!(g.filled && g.layer == Layer::Silkscreen(Side::Top), "{g:?}");
            let Shape::Polygon(p) = &g.shape else {
                panic!("{g:?}")
            };
            p
        })
        .collect();
    // `*ABC123*`: 8 characters of 5 bars; Code 128: start, 6 characters, check (3 bars each)
    // and stop (4 bars); inverted `*ABC*`: one plate with 25 open bars.
    assert_eq!(polygons.len(), 40 + 28 + 1);
    // The first Code 39 bar starts inside the 10 mil margin from the text position (0, 0).
    let first = polygons[0].outline.bbox();
    assert_eq!(first.min, Point::new(10 * MIL, 10 * MIL));
    assert_eq!(first.max.y, 40 * MIL);
    // The last bar ends at the right margin.
    assert_eq!(polygons[39].outline.bbox().max.x, 190 * MIL);
    // Code 128 without margin spans the whole rectangle.
    assert_eq!(polygons[40].outline.bbox().min.x, 0);
    assert_eq!(polygons[67].outline.bbox().max.x, 200 * MIL);
    let plate = polygons[68];
    assert_eq!(plate.holes.len(), 25);
    assert_eq!(plate.outline.bbox().width(), 200 * MIL);
    assert!(
        design.diagnostics.iter().any(|d| d.message
            == "1 barcode(s) with text the symbology cannot encode skipped: not supported"),
        "{:?}",
        design.diagnostics
    );
}

#[test]
fn cylinder_and_sphere_bodies_are_round() {
    // AP5-3: the point list of a cylinder or sphere is its bounding box, not its outline.
    let mut components = Vec::new();
    block(&mut components, b"|X=0mil|Y=0mil|PATTERN=A|");
    let body = |props: &str| {
        let mut record = region_head(0, 0);
        record[7..9].copy_from_slice(&0_u16.to_le_bytes());
        block(&mut record, format!("{props}\0").as_bytes());
        pairs(&mut record, &square(-50.0, -50.0, 100.0));
        let mut out = vec![12];
        block(&mut out, &record);
        out
    };
    let bodies = [
        body(
            "|MODEL.MODELTYPE=2|MODEL.CYLINDER.RADIUS=50mil|MODEL.CYLINDER.HEIGHT=200mil|STANDOFFHEIGHT=10mil|MODEL.2D.X=20mil|MODEL.2D.Y=0mil|",
        ),
        body("|MODEL.MODELTYPE=3|MODEL.SPHERE.RADIUS=30mil|STANDOFFHEIGHT=5mil|"),
        body("|MODEL.MODELTYPE=2|MODEL.CYLINDER.RADIUS=0mil|MODEL.CYLINDER.HEIGHT=10mil|"),
    ]
    .concat();
    let design = read_doc(
        &[("Components6", &components), ("ComponentBodies6", &bodies)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let board = design.board.unwrap();
    let got: Vec<_> = board.components[0]
        .models
        .iter()
        .map(|m| {
            let ecad_model::board::ModelSource::Extruded {
                outline,
                standoff,
                height,
                ..
            } = &m.source
            else {
                panic!("{m:?}")
            };
            let bb = outline.bbox();
            (
                outline.segments.len(),
                bb.center(),
                bb.width() / MIL,
                *standoff / MIL,
                *height / MIL,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (2, Point::new(20 * MIL, 0), 100, 10, 210),
            (2, Point::ZERO, 60, 5, 65),
        ]
    );
    let messages: Vec<_> = design
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        messages.contains(&"1 sphere 3D body(ies) drawn as the cylinder around the sphere"),
        "{messages:?}"
    );
    assert!(
        messages
            .contains(&"1 cylinder or sphere 3D body(ies) without a size skipped: not supported"),
        "{messages:?}"
    );
}

#[test]
fn linear_dimensions_are_drawn_as_lines_and_text() {
    // AP5-5: two-byte prefix, then the properties. 100 mil between the references, the
    // dimension line 50 mil above them.
    let mut dimensions = Vec::new();
    dimensions.extend([0, 0]);
    block(
        &mut dimensions,
        concat!(
            "|LAYER=MECHANICAL1|DIMENSIONKIND=1|REFERENCES_COUNT=2",
            "|REFERENCE0POINTX=0mil|REFERENCE0POINTY=0mil|REFERENCE1POINTX=100mil|REFERENCE1POINTY=0mil",
            "|X1=0mil|Y1=50mil|LINEWIDTH=2mil|ARROWSIZE=10mil|TEXT1X=40mil|TEXT1Y=60mil",
            "|TEXTHEIGHT=20mil|TEXTLINEWIDTH=3mil|TEXTPRECISION=1|TEXTDIMENSIONUNIT=Millimeters",
            "|TEXTPREFIX=L=|TEXTSUFFIX=mm|ANGLE=0|\0"
        )
        .as_bytes(),
    );
    let design = read_doc(
        &[("Dimensions6", &dimensions)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    assert!(
        !design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("dimension")),
        "{:?}",
        design.diagnostics
    );
    let board = design.board.unwrap();
    let lines: Vec<_> = board
        .graphics
        .iter()
        .map(|g| {
            assert_eq!(g.layer, Layer::Mechanical(1));
            assert_eq!(g.stroke.width, 2 * MIL);
            let Shape::Line { start, end } = g.shape else {
                panic!("{g:?}")
            };
            (start, end)
        })
        .collect();
    let p = |x, y| Point::new(x * MIL, y * MIL);
    // Two extension lines, the dimension line and two barbs per arrow.
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[0], (p(0, 0), p(0, 50)));
    assert_eq!(lines[1], (p(100, 0), p(100, 50)));
    assert_eq!(lines[2], (p(0, 50), p(100, 50)));
    // The barbs point back along the line from each tip.
    assert_eq!(lines[3].0, p(0, 50));
    assert!(lines[3].1.x > 9 * MIL && lines[3].1.x < 10 * MIL);
    assert_eq!(lines[5].0, p(100, 50));
    assert!(lines[5].1.x < 91 * MIL);
    assert_eq!(board.texts.len(), 1);
    let t = &board.texts[0];
    // 100 mil = 2.54 mm, one decimal.
    assert_eq!(t.text.text, "L=2.5mm");
    assert_eq!(t.text.position, p(40, 60));
    assert_eq!(t.text.style.height, 20 * MIL);
    assert_eq!(t.text.style.thickness, 3 * MIL);
}

#[test]
fn artwork_on_the_keep_out_layer_is_a_keep_out() {
    // AP5-6: Altium's Keep-Out layer keeps everything out of every copper layer, flag or not.
    let tracks = track(56, (0, 0), (100, 0));
    let fills = fill(56, 0, (0, 0), (10, 10));
    let board = read_board(&[("Tracks6", &tracks), ("Fills6", &fills)]);
    assert_eq!(board.graphics.len(), 1);
    assert_eq!(board.graphics[0].layer, Layer::KeepOut);
    let all = Some(KeepOut {
        footprints: false,
        ..KeepOut::ALL
    });
    assert_eq!(board.graphics[0].keepout, all);
    assert_eq!(board.zones.len(), 1);
    assert_eq!(board.zones[0].layer, Layer::KeepOut);
    assert_eq!(board.zones[0].keepout, all);
}

#[test]
fn polygons_on_mechanical_layers_above_16_use_layer_v7() {
    // AP5-8: `LAYER` saturates at Mechanical 16.
    let mut polygons = Vec::new();
    block(
        &mut polygons,
        polygon_record("MECHANICAL16|LAYER_V7=MECHANICAL20", 0, 0).as_bytes(),
    );
    block(
        &mut polygons,
        polygon_record("MECHANICAL3|LAYER_V7=MECHANICAL3", 0, 0).as_bytes(),
    );
    let board = read_board(&[("Polygons6", &polygons)]);
    let layers: Vec<_> = board.zones.iter().map(|z| z.layer).collect();
    assert_eq!(layers, [Layer::Mechanical(20), Layer::Mechanical(3)]);
}

#[test]
fn dashed_outline_regions_are_drawn_and_cavities_reported() {
    // AP5-9: KIND=2 is a dashed outline on its layer; KIND=4 (cavity) is counted.
    let regions = [
        plain_region(57, "|KIND=2|", &square(0.0, 0.0, 50.0), &[]),
        plain_region(57, "|KIND=4|", &square(0.0, 0.0, 50.0), &[]),
        plain_region(1, "|KIND=1|", &square(0.0, 0.0, 50.0), &[]),
    ]
    .concat();
    let design = read_doc(
        &[("Regions6", &regions)],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let board = design.board.unwrap();
    assert!(board.zones.is_empty(), "{:?}", board.zones);
    assert_eq!(board.graphics.len(), 1);
    let g = &board.graphics[0];
    assert_eq!(g.layer, Layer::Mechanical(1));
    assert!(!g.filled);
    assert_eq!(g.stroke.width, 100_000);
    assert_eq!(g.stroke.dash, ecad_model::geometry::Dash::Dash);
    assert!(
        design
            .diagnostics
            .iter()
            .any(|d| d.message == "1 cavity region(s) skipped: not supported"),
        "{:?}",
        design.diagnostics
    );
}

#[test]
fn a_dimension_line_leaves_out_its_text() {
    // AT-PCB-12.1: a line drawn from right to left (`ANGLE` 180) with upright text on it.
    let mut dimensions = vec![0, 0];
    block(
        &mut dimensions,
        concat!(
            "|LAYER=MECHANICAL1|DIMENSIONKIND=1|REFERENCES_COUNT=2|X1=10000mil|Y1=500mil",
            "|REFERENCE0POINTX=10000mil|REFERENCE0POINTY=0mil",
            "|REFERENCE1POINTX=0mil|REFERENCE1POINTY=0mil",
            "|LINEWIDTH=10mil|ARROWSIZE=60mil|TEXTHEIGHT=210mil|TEXTLINEWIDTH=6mil|TEXTGAP=20mil",
            "|TEXTDIMENSIONUNIT=Millimeters|TEXTPRECISION=1|TEXTSUFFIX= mm",
            "|TEXT1X=4000mil|TEXT1Y=400mil|TEXT1ANGLE=0|ANGLE=180|\0",
        )
        .as_bytes(),
    );
    let board = read_board(&[("Dimensions6", &dimensions)]);
    let text = &board.texts[0].text;
    assert_eq!(text.text, "254.0 mm");
    assert_eq!((text.position, text.rotation), (mil_point(4000, 400), 0.0));
    let along: Vec<_> = board
        .graphics
        .iter()
        .filter_map(|g| match g.shape {
            Shape::Line { start, end } if start.y == end.y => Some((start, end)),
            _ => None,
        })
        .collect();
    // "254.0 mm" is 162 of the font's 21 units wide: 1620 mil.
    assert_eq!(
        along,
        [
            (mil_point(10_000, 500), mil_point(5640, 500)),
            (mil_point(3980, 500), mil_point(0, 500)),
        ]
    );
}

fn mil_point(x: i64, y: i64) -> Point {
    Point::new(x * 25_400, y * 25_400)
}

/// The main block of a rectangular 20 by 10 mil pad turned by 90 degrees, at (100, 0) mil.
fn pad_block(layer: u8, component: u16) -> [u8; 120] {
    let mut main = [0u8; 120];
    let mut put = |at: usize, bytes: &[u8]| main[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &[layer]);
    put(3, &0xFFFF_u16.to_le_bytes());
    put(5, &0xFFFF_u16.to_le_bytes());
    put(7, &component.to_le_bytes());
    put(13, &1_000_000_i32.to_le_bytes());
    for face in [21, 29, 37] {
        put(face, &200_000_i32.to_le_bytes());
        put(face + 4, &100_000_i32.to_le_bytes());
    }
    put(49, &[2; 3]);
    put(52, &90_f64.to_le_bytes());
    main
}

fn pad_record(main: &[u8]) -> Vec<u8> {
    pad_with_stack(main, &[])
}

fn pad_with_stack(main: &[u8], stack: &[u8]) -> Vec<u8> {
    let mut out = vec![2];
    for bytes in [&b"\x011"[..], &[], &[], &[], main, stack] {
        block(&mut out, bytes);
    }
    out
}

/// AT-PCB-8.2, AT-PCB-8.4
#[test]
fn rounded_pad_faces_can_have_rectangular_legacy_shapes() {
    let mut main = pad_block(74, u16::MAX);
    main[60] = 1;
    main[62] = 1;
    let mut stack = [0; 596];
    stack[532] = 9;
    stack[564] = 40;
    stack[532 + 31] = 9;
    stack[564 + 31] = 100;
    // Konium writes all 32 shape codes but leaves byte 531 clear.
    for flag in [1, 0] {
        stack[531] = flag;
        if flag == 0 {
            stack[533..563].fill(2);
        }
        let pads = pad_with_stack(&main, &stack);
        let board = read_board(&[("Pads6", &pads)]);
        let pad = &board.pads[0];
        let rounded = PadShape::RoundRect {
            corner_radius: 2 * MIL,
        };
        assert_eq!(pad.shape, rounded);
        assert_eq!(pad.layer_overrides.len(), 1);
        assert_eq!(pad.layer_overrides[0].0, Layer::BOTTOM_COPPER);
        assert_eq!(pad.layer_overrides[0].1.shape, PadShape::Oval);
    }
}

/// A pad whose paste, or else mask, opening has a shape of its own.
fn custom_pad(layer: u8, value_at: usize, mode_at: usize) -> Vec<u8> {
    let mut main = pad_block(layer, 0);
    main[value_at..value_at + 4].copy_from_slice(&(-999_989_999_i32).to_le_bytes());
    main[mode_at] = 2;
    pad_record(&main)
}

/// AT-PCB-8.11
#[test]
fn pads_keep_paste_and_mask_openings_of_their_own_shape() {
    const PASTE: (usize, usize) = (86, 101);
    const MASK: (usize, usize) = (90, 102);
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEDESIGNATOR=U1|");
    let read = |pad: Vec<u8>, shapes: &str| {
        let mut stream = Vec::new();
        block(
            &mut stream,
            format!("|PRIMITIVEINDEX=1{shapes}\0").as_bytes(),
        );
        let pads = [pad_record(&pad_block(1, 0)), pad].concat();
        let design = read_doc(
            &[
                ("Components6", &components),
                ("Pads6", &pads),
                ("CustomMaskShapes", &stream),
            ],
            "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
        );
        let notes = design.diagnostics.iter();
        let notes = notes.filter(|d| d.code == "altium.pcb.custom-mask-shape");
        let notes: Vec<_> = notes.map(|d| d.count).collect();
        (design.board.unwrap(), notes)
    };
    let bounds = |board: &Board, layer: Layer| {
        let own = board.graphics.iter().filter(|g| g.layer == layer);
        let own: Vec<_> = own.collect();
        assert_eq!(own.len(), 1, "{:?}", board.graphics);
        assert!(own[0].filled && own[0].component == Some(0));
        let Shape::Polygon(polygon) = &own[0].shape else {
            panic!("{:?}", own[0].shape)
        };
        polygon.outline.bbox()
    };

    // The sizes of a real board: 27.5591 by 11.811 mil, turned with the pad.
    let paste = "|SPM0.LAYER=TOPPASTE|SPM0.SHAPE=ROUNDEDRECTANGLE|SPM0.XSIZE=275591\
                 |SPM0.YSIZE=118110|SPM0.CRPCT=50";
    let (board, notes) = read(custom_pad(1, PASTE.0, PASTE.1), paste);
    assert_eq!(notes, []);
    // The pad before it is as it was.
    assert_eq!(board.pads[0].paste, [true, false]);
    assert_eq!(board.pads[1].paste, [false; 2]);
    assert_eq!(board.pads[1].paste_margin, None);
    assert_eq!(board.pads[1].mask, [true, false]);
    let opening = bounds(&board, Layer::SolderPaste(Side::Top));
    assert_eq!((opening.width(), opening.height()), (300_000, 700_000));
    assert_eq!(opening.center(), Point::new(100 * MIL, 0));

    let mask = "|SPM0.LAYER=BOTTOMSOLDER|SPM0.SHAPE=ROUND|SPM0.XSIZE=300000|SPM0.YSIZE=200000";
    let (board, notes) = read(custom_pad(32, MASK.0, MASK.1), mask);
    assert_eq!(notes, []);
    assert_eq!(
        (board.pads[1].mask, board.pads[1].mask_margin),
        ([false; 2], None)
    );
    assert_eq!(board.pads[1].paste, [false, true]);
    let opening = bounds(&board, Layer::SolderMask(Side::Bottom));
    assert_eq!((opening.width(), opening.height()), (20 * MIL, 30 * MIL));

    // An opening like the copper is the plain one.
    let same = "|SPM0.LAYER=TOPPASTE|SPM0.SHAPE=RECTANGLE|SPM0.XSIZE=200000|SPM0.YSIZE=100000";
    let (board, notes) = read(custom_pad(1, PASTE.0, PASTE.1), same);
    assert_eq!((board.graphics.len(), notes.len()), (0, 0));
    assert_eq!(
        (board.pads[1].paste, board.pads[1].paste_margin),
        ([true, false], Some(0))
    );

    // What is not known keeps an opening like the copper, and is told.
    for odd in [
        "",
        "|SPM0.LAYER=TOPPASTE|SPM0.SHAPE=STAR|SPM0.XSIZE=200000|SPM0.YSIZE=100000",
        "|SPM0.LAYER=TOPPASTE|SPM0.SHAPE=ROUND|SPM0.XSIZE=9|SPM0.YSIZE=9|SPM0.HOLES=2",
        "|SPM0.LAYER=TOPPASTE|SPM0.SHAPE=ROUND|SPM0.XSIZE=0|SPM0.YSIZE=9",
    ] {
        let (board, notes) = read(custom_pad(1, PASTE.0, PASTE.1), odd);
        assert_eq!(notes, [Some(1)], "{odd}");
        assert_eq!(board.graphics.len(), 0);
        assert_eq!(
            (board.pads[1].paste, board.pads[1].paste_margin),
            ([true, false], Some(0))
        );
    }
}

/// AT-PCB-5.5
#[test]
fn a_board_holds_the_parameters_of_its_parts() {
    let mut components = Vec::new();
    block(&mut components, b"|UNIQUEID=FIRST|SOURCEDESIGNATOR=R1|");
    block(
        &mut components,
        b"|UNIQUEID=ABCDEFGH|SOURCEDESIGNATOR=R2|SOURCEDESCRIPTION=Resistor|",
    );
    block(&mut components, b"|SOURCEDESIGNATOR=R3|");
    let mut stream = Vec::new();
    for record in [
        // The id counts, not the number.
        "|PRIMITIVEID=ABCDEFGH|ID=Component#0|VARIANTGUID=|COUNT=5",
        "|NAME=Manufacturer Part Number 1|VALUE=RC0603FR-07|ISIMPORTED=TRUE",
        "|NAME=Link|VALUE=https://example.com/?file{}a",
        "|NAME=Tol?|VALUE=?|UNICODE__NAME=84,111,108,937|UNICODE__VALUE=177,49,37",
        "|NAME=Description|VALUE=Other",
        "|NAME=ID|VALUE=|ID=Component#0",
        "|PRIMITIVEID=ABCDEFGH|ID=Component#1|APPURTENANCE=Footprint|VARIANTGUID=|COUNT=1",
        "|NAME=Of the footprint|VALUE=1",
        "|PRIMITIVEID=ABCDEFGH|ID=Component#1|VARIANTGUID={1}|COUNT=1",
        "|NAME=Of a variant|VALUE=1",
        "|PRIMITIVEID=GONE|ID=Component#0|VARIANTGUID=|COUNT=1",
        "|NAME=Of another part|VALUE=1",
        "|PRIMITIVEID=|ID=Component#2|COUNT=1",
        "|NAME=Power|VALUE=1 W",
    ] {
        block(&mut stream, format!("{record}\0").as_bytes());
    }
    let board = read_board(&[
        ("Components6", &components),
        ("PrimitiveParameters", &stream),
    ]);
    let of = |i: usize| {
        let properties = board.components[i].properties.iter();
        let properties = properties.map(|(k, v)| (k.as_str(), v.as_str()));
        properties.collect::<Vec<_>>()
    };
    assert_eq!(of(0), []);
    assert_eq!(
        of(1),
        [
            ("ID", ""),
            ("Link", "https://example.com/?file=a"),
            ("Manufacturer Part Number 1", "RC0603FR-07"),
            ("Tol\u{3a9}", "\u{b1}1%"),
            ("description", "Resistor"),
            ("sourcedescription", "Resistor"),
        ]
    );
    assert_eq!(of(2), [("Power", "1 W")]);
}

/// AT-PCB-5.6, AT-PCB-8.12
#[test]
fn parts_and_pads_have_the_ids_of_the_file() {
    let mut components = Vec::new();
    for id in ["AAAAAAAA", "TWICETWO", "TWICETWO", ""] {
        block(&mut components, format!("|UNIQUEID={id}|").as_bytes());
    }
    let pads = pad_record(&pad_block(1, 0)).repeat(3);
    let mut ids = Vec::new();
    for (kind, index, id) in [
        ("Pad", 0, "PADPADPA"),
        ("Via", 1, "VIAVIAVI"),
        ("Pad", 2, "TWO"),
    ] {
        let text = format!("|PRIMITIVEINDEX={index}|PRIMITIVEOBJECTID={kind}|UNIQUEID={id}");
        block(&mut ids, text.as_bytes());
    }
    let board = read_board(&[
        ("Components6", &components),
        ("Pads6", &pads),
        ("UniqueIDPrimitiveInformation", &ids),
    ]);
    let parts: Vec<_> = board.components.iter().map(|c| c.id.as_deref()).collect();
    assert_eq!(parts, [Some("AAAAAAAA"), None, None, None]);
    let pads: Vec<_> = board.pads.iter().map(|p| p.id.as_deref()).collect();
    assert_eq!(pads, [Some("PADPADPA"), None, Some("TWO")]);
}

/// AT-PCB-8.9
#[test]
fn a_pad_on_a_high_mechanical_layer_is_drawn_there() {
    let mut main = pad_block(72, 0xFFFF);
    main[114..118].copy_from_slice(&0x0102_0014_u32.to_le_bytes());
    let board = read_board(&[("Pads6", &pad_record(&main))]);
    assert_eq!(board.graphics[0].layer, Layer::Mechanical(20));
}

/// AT-PCB-9.6
#[test]
fn the_plane_clearance_is_that_of_its_rule() {
    let read = |rules: &[&str]| {
        let rules: Vec<_> = rules
            .iter()
            .map(|r| rule(&format!("|RULEKIND=PlaneClearance{r}")))
            .collect();
        read_board(&[("Rules6", &rules.concat())]).plane_clearance
    };
    let all = "|SCOPE1EXPRESSION=All|SCOPE2EXPRESSION=All|ENABLED=TRUE";
    let first = format!("{all}|PRIORITY=2|CLEARANCE=15mil");
    let better = format!("{all}|PRIORITY=1|CLEARANCE=8mil");
    let off = "|SCOPE1EXPRESSION=All|ENABLED=FALSE|PRIORITY=0|CLEARANCE=1mil";
    let scoped = "|SCOPE1EXPRESSION=InNet('GND')|PRIORITY=0|CLEARANCE=2mil";
    assert_eq!(read(&[&first, off, scoped]), Some(15 * MIL));
    assert_eq!(read(&[&first, &better]), Some(8 * MIL));
    assert_eq!(read(&[off, scoped]), None);
}

/// AT-PCB-13.1
#[test]
fn a_net_has_all_its_classes() {
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=VCC|");
    block(&mut nets, b"|NAME=CLK|");
    let mut classes = Vec::new();
    for class in [
        "|NAME=All Nets|KIND=0|SUPERCLASS=TRUE|M0=VCC|M1=CLK",
        "|NAME=Digital|KIND=0|SUPERCLASS=FALSE|M0=VCC|M1=CLK|M2=VCC",
        "|NAME=Power|KIND=0|SUPERCLASS=FALSE|M0=VCC",
        "|NAME=Digital|KIND=0|SUPERCLASS=FALSE|M0=VCC",
    ] {
        block(&mut classes, class.as_bytes());
    }
    let board = read_board(&[("Nets6", &nets), ("Classes6", &classes)]);
    let of = |i: usize| (board.nets[i].class.as_deref(), &board.nets[i].classes[..]);
    assert_eq!(of(0).0, Some("Digital"));
    assert_eq!(of(0).1, ["Digital", "Power"]);
    assert_eq!(of(1), (Some("Digital"), &["Digital".to_owned()][..]));
}

/// AT-PCB-13.8, AT-PCB-13.9
#[test]
fn the_design_rules_are_read_on_their_own() {
    let mut nets = Vec::new();
    block(&mut nets, b"|NAME=VCC|");
    let mut classes = Vec::new();
    for name in ["Digital", "Power"] {
        let class = format!("|NAME={name}|KIND=0|SUPERCLASS=FALSE|M0=VCC");
        block(&mut classes, class.as_bytes());
    }
    let rules = [
        rule("|RULEKIND=Clearance|NAME=Clearance|SCOPE1EXPRESSION=All|SCOPE2EXPRESSION=All|PRIORITY=2|GAP=6mil"),
        rule("|RULEKIND=Clearance|NAME=Clearance_Room|SCOPE1EXPRESSION=WithinRoom('A')|PRIORITY=1|GAP=4mil"),
        // The second class of the net counts too.
        rule("|RULEKIND=Width|NAME=Width_Power|SCOPE1EXPRESSION=InNetClass('Power')|PREFEREDWIDTH=20mil"),
    ]
    .concat();
    let bytes = compound(&[
        ("Board6", b"\0\0\0\0"),
        ("Nets6", &nets),
        ("Classes6", &classes),
        ("Rules6", &rules),
    ]);
    let (rules, notes) = altium_tools::pcb::read_rules(&bytes).unwrap();
    assert_eq!(rules.default.clearance, 6 * MIL);
    let board = altium_tools::read_pcbdoc("a.PcbDoc", &bytes)
        .unwrap()
        .board
        .unwrap();
    assert_eq!(rules.of(&board, Some(0)).track_width, 20 * MIL);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].code, "altium.pcb.rule-not-read");
    assert_eq!(notes[0].items, ["Clearance_Room"]);
    let sheet = std::fs::read("tests/samples/simple.SchDoc").unwrap();
    let error = altium_tools::pcb::read_rules(&sheet).unwrap_err();
    assert!(matches!(
        error,
        altium_tools::Error::MissingStream("Board6")
    ));
}

/// AT-PCB-8.11, AT-WR-7.4: openings with a shape of their own go with the part into a library, the pad keeps none
/// like its copper.
#[test]
fn openings_of_their_own_shape_go_into_a_library() {
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEDESIGNATOR=U1|PATTERN=QFN|");
    let mut shapes = Vec::new();
    for (pad, layer) in [(0, "TOPPASTE"), (1, "TOPSOLDER")] {
        let text = format!(
            "|PRIMITIVEINDEX={pad}|SPM0.LAYER={layer}|SPM0.SHAPE=ROUND|SPM0.XSIZE=300000|SPM0.YSIZE=150000\0"
        );
        block(&mut shapes, text.as_bytes());
    }
    let pads = [custom_pad(1, 86, 101), custom_pad(1, 90, 102)].concat();
    let mut props = Vec::new();
    block(
        &mut props,
        b"|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|",
    );
    let document = compound(&[
        ("Components6", &components),
        ("Pads6", &pads),
        ("CustomMaskShapes", &shapes),
        ("Board6", &props),
    ]);
    let taken = altium_tools::library::extract_footprints(&document).unwrap();
    let taken = &taken[0].item;
    let options = altium_tools::write::LibraryOptions::default();
    let made = altium_tools::library::put_footprint(None, taken, &options, false);
    let made = made.unwrap();
    assert!(made.diagnostics.is_empty(), "{:?}", made.diagnostics);
    let openings = |board: &Board| {
        let pads: Vec<_> = board.pads.iter().map(|p| (p.paste, p.mask)).collect();
        let sized = |layer| {
            let own = board.graphics.iter().filter(|g| g.layer == layer);
            let boxes = own.map(|g| g.shape.bbox());
            boxes
                .map(|b| [b.width(), b.height()].map(|v| v / 1000))
                .collect::<Vec<_>>()
        };
        let sides = [Layer::SolderPaste(Side::Top), Layer::SolderMask(Side::Top)];
        (pads, sides.map(sized))
    };
    let own = vec![[15 * MIL / 1000, 30 * MIL / 1000]];
    let expected = (
        vec![([false; 2], [true, false]), ([true, false], [false; 2])],
        [own.clone(), own],
    );
    assert_eq!(openings(taken), expected);
    assert_eq!(openings(&made.item), expected);
}

/// AT-PCB-3.15, AT-PCB-7.6
#[test]
fn a_board_says_which_layers_are_a_pair_and_whose_a_via_is() {
    let mut components = Vec::new();
    block(&mut components, b"|SOURCEDESIGNATOR=U1|");
    let own = via(0, 2, false, false, None);
    let mut part = own.clone();
    // The component of a record is at byte 7 of its block.
    part[5 + 7..5 + 9].copy_from_slice(&0_u16.to_le_bytes());
    let mut free = own;
    free[5 + 7..5 + 9].copy_from_slice(&0xFFFF_u16.to_le_bytes());
    let design = read_doc(
        &[
            ("Components6", &components),
            ("Vias6", &[part, free].concat()),
        ],
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535\
         |V9_CACHE_LAYER0_LAYERID=16908291|V9_CACHE_LAYER0_NAME=A|V9_CACHE_LAYER0_MECHKIND=AssemblyTop\
         |MECHPAIR0L1=MECHANICAL11|MECHPAIR0L2=MECHANICAL21|MECHPAIR1L1=MECHANICAL3|MECHPAIR1L2=MECHANICAL4\
         |MECHPAIR2L1=MECHANICAL11|MECHPAIR2L2=MECHANICAL12\
         |MECHPAIR3L1=MECHANICAL13|MECHPAIR3L2=MECHANICAL14\r\n",
    );
    let board = design.board.unwrap();
    let parts: Vec<_> = board.vias.iter().map(|v| v.component).collect();
    assert_eq!(parts, [Some(0), None]);
    let assembly = Layer::Fabrication(Side::Top);
    assert_eq!(
        board.layer_pairs,
        [
            [Layer::Mechanical(11), Layer::Mechanical(21)],
            [assembly, Layer::Mechanical(4)],
            [Layer::Mechanical(13), Layer::Mechanical(14)],
        ]
    );
    assert_eq!(board.flipped_layer(Layer::Mechanical(4)), assembly);
}

/// AT-PCB-9.7
#[test]
fn a_polygon_has_the_fill_settings_of_its_record() {
    use ecad_model::board::{Islands, ZoneSettings};
    let settings = |layer: &str, rest: &str| {
        let mut polygons = Vec::new();
        let record = polygon_record(&format!("{layer}|{rest}"), 0, 0);
        block(&mut polygons, record.as_bytes());
        read_board(&[("Polygons6", &polygons)]).zones[0]
            .settings
            .clone()
    };
    // 3100 square mils are 2 mm².
    let solid = "POLYGONTYPE=Polygon|HATCHSTYLE=Solid|REMOVEISLANDSBYAREA=TRUE|AREATHRESHOLD=310000000000.000000\
                 |REMOVENECKS=TRUE|NECKWIDTHTHRESHOLD=5mil";
    let expected = |min_width, islands| {
        Some(ZoneSettings {
            min_width,
            islands,
            ..ZoneSettings::default()
        })
    };
    let area = Islands::RemoveBelow {
        area: 1_999_996_000_000,
    };
    assert_eq!(
        settings("TOP", &format!("{solid}|REMOVEDEAD=FALSE")),
        expected(Some(5 * MIL), Some(area))
    );
    assert_eq!(
        settings("TOP", &format!("{solid}|REMOVEDEAD=TRUE")),
        expected(Some(5 * MIL), Some(Islands::Remove))
    );
    // The two are for solid pours only.
    let hatched = solid.replace("Solid", "45Degree");
    assert_eq!(
        settings("TOP", &format!("{hatched}|REMOVEDEAD=FALSE")),
        expected(None, Some(Islands::Keep))
    );
    assert_eq!(settings("TOP", "POLYGONTYPE=Polygon"), None);
    let plane = solid.replace("=Polygon", "=Split Plane");
    assert_eq!(settings("TOP", &format!("{plane}|REMOVEDEAD=TRUE")), None);
    assert_eq!(settings("MECHANICAL3", solid), None);
}
