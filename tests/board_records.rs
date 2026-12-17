//! Binary record regressions for the board reader, built from synthetic documents.

use std::io::{Cursor, Write as _};

use ecad_model::Design;
use ecad_model::board::Board;
use ecad_model::geometry::{Point, Shape};

const MIL: i64 = 25_400;

fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

/// Writes a compound file with one `<storage>/Data` stream per entry.
fn compound(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for &(name, bytes) in streams {
        let (storage, stream) = name.split_once('/').unwrap_or((name, "Data"));
        if !cf.exists(storage) {
            cf.create_storage(storage).unwrap();
        }
        cf.create_stream(format!("{storage}/{stream}"))
            .unwrap()
            .write_all(bytes)
            .unwrap();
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
    assert!(fill.holes.iter().all(|h| h.segments.len() >= 3));
    assert_eq!(fill.outline.bbox().width(), 200 * MIL);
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
        "|V9_STACK_LAYER2_LAYERID=262146|V9_STACK_LAYER2_DIELHEIGHT=2mil",
        "|V9_STACK_LAYER3_LAYERID=65535|V9_STACK_LAYER3_COPTHICK=1mil|",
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
    let board = read_doc(&[("BoardRegions", &regions)], props)
        .board
        .unwrap();
    assert_eq!(board.stack_regions.len(), 2);
    for region in &board.stack_regions {
        assert_eq!(region.polygon.outline.segments.len(), 4);
        assert_eq!(region.polygon.outline.bbox().width(), 10 * MIL);
    }
}
