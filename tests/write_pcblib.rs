//! Writes footprints with [`altium_tools::write::pcblib`] and reads them back.

use std::path::Path;
use std::sync::Arc;

use altium_tools::write::{LibraryOptions, pcblib};
use ecad_model::board::{
    Board, Component, Drill, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad, PadKind,
    PadShape,
};
use ecad_model::geometry::{Point, Point3, Shape, Size, Stroke};
use ecad_model::layer::{Layer, LayerSpan, Side};

const MM: i64 = 1_000_000;

fn smd(number: &str, x: i64, shape: PadShape) -> Pad {
    Pad {
        component: Some(0),
        number: number.to_owned(),
        kind: PadKind::Smd,
        position: Point::new(x, 0),
        rotation: 90.0,
        shape,
        size: Size::new(MM, 2 * MM),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        mask: [true, false],
        paste: [true, false],
        mask_margin: Some(50_800),
        paste_margin: Some(0),
        ..Pad::default()
    }
}

fn line(layer: Layer, a: (i64, i64), b: (i64, i64)) -> Graphic {
    Graphic {
        layer,
        shape: Shape::Line {
            start: Point::new(a.0, a.1),
            end: Point::new(b.0, b.1),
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
    }
}

fn footprint() -> Board {
    let mut board = Board::default();
    board.components.push(Component {
        footprint: "TEST-FOOTPRINT-WITH-A-NAME-LONGER-THAN-31".to_owned(),
        height: Some(MM),
        properties: [("Description".to_owned(), "A test footprint".to_owned())].into(),
        models: vec![Model3d {
            source: ModelSource::Embedded {
                name: "test.step".to_owned(),
                data: Arc::from(&b"ISO-10303-21; ... END-ISO-10303-21;"[..]),
            },
            format: ModelFormat::Step,
            offset: Point3 { x: 0, y: 0, z: 0 },
            rotation: [0.0, 0.0, 90.0],
            ..Model3d::from_path("test.step")
        }],
        ..Component::default()
    });
    board.pads.push(smd("1", -2 * MM, PadShape::Rect));
    board.pads.push(smd(
        "2",
        2 * MM,
        PadShape::RoundRect {
            corner_radius: 250_000,
        },
    ));
    board.pads.push(Pad {
        component: Some(0),
        number: "3".to_owned(),
        kind: PadKind::ThroughHole,
        position: Point::new(0, 3 * MM),
        rotation: 0.0,
        shape: PadShape::Oval,
        size: Size::new(2 * MM, MM),
        copper: Some(LayerSpan::THROUGH),
        mask: [true, true],
        paste: [false, false],
        mask_margin: Some(50_800),
        drill: Some(Drill {
            diameter: 600_000,
            slot_length: Some(1_200_000),
            slot_rotation: 0.0,
            offset: Point::ZERO,
            plated: true,
        }),
        ..Pad::default()
    });
    // A chamfered exposed pad without its own paste, and separate paste apertures.
    let mut ep = smd(
        "4",
        0,
        PadShape::Chamfered {
            chamfer: 300_000,
            corners: [true, false, false, false],
            corner_radius: 0,
        },
    );
    ep.position = Point::new(0, -3 * MM);
    ep.rotation = 0.0;
    ep.size = Size::new(2 * MM, 2 * MM);
    ep.paste = [false, false];
    board.pads.push(ep);
    board.pads.push(Pad {
        component: Some(0),
        number: String::new(),
        position: Point::new(-MM / 2, -3 * MM),
        shape: PadShape::Rect,
        size: Size::new(MM / 2, MM / 2),
        copper: None,
        paste: [true, false],
        ..Pad::default()
    });
    board
        .graphics
        .push(line(Layer::Silkscreen(Side::Top), (-MM, MM), (MM, MM)));
    board
        .graphics
        .push(line(Layer::Fabrication(Side::Top), (-MM, -MM), (MM, -MM)));
    board.graphics.push(line(
        Layer::Courtyard(Side::Top),
        (-3 * MM, -5 * MM),
        (3 * MM, -5 * MM),
    ));
    board.graphics.push(Graphic {
        shape: Shape::Arc {
            center: Point::ZERO,
            radius: MM,
            start_angle: 30.0,
            sweep: 120.0,
        },
        ..line(Layer::Silkscreen(Side::Top), (0, 0), (0, 0))
    });
    board
}

fn round_trip() -> (Board, Board, Vec<u8>) {
    let fp = footprint();
    let written = pcblib(
        std::slice::from_ref(&fp),
        &LibraryOptions {
            file_name: "test.PcbLib".to_owned(),
        },
    );
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let design = altium_tools::read_pcblib("test.PcbLib", &written.bytes).unwrap();
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    assert_eq!(design.footprints.len(), 1);
    (
        fp,
        design.footprints.into_iter().next().unwrap(),
        written.bytes,
    )
}

#[test]
fn native_pads_read_back_unchanged() {
    let (fp, back, _) = round_trip();
    for number in ["1", "2", "3"] {
        let a = fp.pads.iter().find(|p| p.number == number).unwrap();
        let b = back.pads.iter().find(|p| p.number == number).unwrap();
        assert_eq!(
            (
                &a.kind, a.position, a.rotation, &a.shape, a.size, a.mask, a.paste
            ),
            (
                &b.kind, b.position, b.rotation, &b.shape, b.size, b.mask, b.paste
            ),
            "pad {number}"
        );
        assert_eq!(a.drill, b.drill, "pad {number}");
        assert_eq!(a.mask_margin, b.mask_margin, "pad {number}");
    }
}

/// AT-WR-2.17: a hole without a pad is an unplated pad to Altium, and a slot goes any way.
#[test]
fn free_holes_and_turned_slots_read_back() {
    let mut board = footprint();
    board.pads.retain(|p| p.number == "3");
    let drill = board.pads[0].drill.as_mut().unwrap();
    drill.slot_rotation = 35.0;
    let slot = Drill {
        diameter: MM,
        slot_length: Some(3 * MM),
        slot_rotation: 60.0,
        ..Drill::default()
    };
    let round = Drill {
        slot_length: None,
        ..slot
    };
    board.holes = [(slot, 4 * MM), (round, -4 * MM)]
        .map(|(drill, x)| Hole {
            position: Point::new(x, 0),
            drill,
            ..Hole::default()
        })
        .to_vec();
    let written = pcblib(std::slice::from_ref(&board), &LibraryOptions::default());
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let read = altium_tools::read_pcblib("t.PcbLib", &written.bytes).unwrap();
    let pads = &read.footprints[0].pads;
    assert_eq!(pads.len(), 3);
    assert_eq!(pads[0].drill, board.pads[0].drill);
    for (pad, hole) in pads[1..].iter().zip(&board.holes) {
        assert_eq!(pad.kind, PadKind::NonPlated);
        assert!(pad.copper_on(Layer::TOP_COPPER).is_none());
        let got = pad.drill.unwrap().contour(pad.position, pad.rotation);
        let (got, want) = (got.bbox(), hole.drill.contour(hole.position, 0.0).bbox());
        for (a, b) in [(got.min, want.min), (got.max, want.max)] {
            assert!(
                (a.x - b.x).abs() < 10 && (a.y - b.y).abs() < 10,
                "{a:?} {b:?}"
            );
        }
    }
    board.holes[0].drill.plated = true;
    let written = pcblib(&[board], &LibraryOptions::default());
    assert!(
        written.diagnostics[0]
            .message
            .contains("1 hole(s) outside pads")
    );
}

#[test]
fn chamfered_pad_becomes_pad_and_exact_regions() {
    let (_, back, _) = round_trip();
    let ep = back.pads.iter().find(|p| p.number == "4").unwrap();
    assert_eq!(ep.paste, [false, false]);
    assert_eq!(ep.position, Point::new(0, -3 * MM));
    // Copper region of the chamfered outline, mask region, and the separate paste aperture.
    let copper: Vec<_> = back
        .zones
        .iter()
        .filter(|z| z.layer == Layer::TOP_COPPER)
        .collect();
    assert_eq!(copper.len(), 1);
    let bb = copper[0].outline.bbox();
    assert_eq!((bb.width(), bb.height()), (2 * MM, 2 * MM));
    assert_eq!(copper[0].outline.flatten(1000.0).len(), 5, "one corner cut");
    let on = |layer| {
        back.graphics
            .iter()
            .filter(|g| g.layer == layer && g.filled)
            .count()
    };
    assert_eq!(on(Layer::SolderMask(Side::Top)), 1);
    assert_eq!(on(Layer::SolderPaste(Side::Top)), 1);
}

#[test]
fn graphics_keep_their_layers_and_arcs() {
    let (fp, back, _) = round_trip();
    let mut a: Vec<String> = fp.graphics.iter().map(|g| format!("{g:?}")).collect();
    let mut b: Vec<String> = back
        .graphics
        .iter()
        .filter(|g| !g.filled)
        .map(|g| format!("{g:?}"))
        .collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
}

#[test]
fn legacy_layer_and_checksum_conflicts_warn_without_losing_recoverable_data() {
    let original = pcblib(&[footprint()], &LibraryOptions::default()).bytes;
    let expected = altium_tools::read_pcblib("old.PcbLib", &original).unwrap();
    let mut broken = original;
    // Simulate the old pad template's top-layer id on a drilled pad.
    let multi = [15, 0, 3, 1];
    let pos = broken
        .windows(4)
        .enumerate()
        .find(|(i, w)| *w == multi && *i >= 114 && broken[*i - 114] == 74)
        .unwrap()
        .0;
    broken[pos..pos + 4].copy_from_slice(&[1, 0, 0, 1]);
    for key in [b"MODEL.CHECKSUM=".as_slice(), b"|CHECKSUM="] {
        let mut bytes = broken.clone();
        let at = bytes.windows(key.len()).position(|w| w == key).unwrap() + key.len();
        let digit = at + usize::from(bytes[at] == b'-');
        bytes[digit] = if bytes[digit] == b'1' { b'2' } else { b'1' };
        let read = altium_tools::read_pcblib("old.PcbLib", &bytes).unwrap();
        assert_eq!(read.footprints, expected.footprints);
        for code in ["altium.pcb.pad-layer-conflict", "altium.pcb.step-checksum"] {
            assert!(expected.diagnostics.iter().all(|d| d.code != code));
            assert_eq!(
                read.diagnostics.iter().filter(|d| d.code == code).count(),
                1
            );
        }
    }
}

#[test]
fn model_table_and_body_agree_on_signed_vertical_offset() {
    for (nm, raw) in [(3_632_200, 1_430_000), (-1_500_000, -590_551), (0, 0)] {
        let mut fp = footprint();
        fp.components[0].models[0].offset.z = nm;
        let bytes = pcblib(&[fp], &LibraryOptions::default()).bytes;
        let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(&bytes)).unwrap();
        let mut record = Vec::new();
        std::io::Read::read_to_end(
            &mut cf.open_stream("/Library/Models/Data").unwrap(),
            &mut record,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&record[4..]).contains(&format!("|DZ={raw}|")));
        let read = altium_tools::read_pcblib("", &bytes).unwrap();
        assert_eq!(read.footprints[0].components[0].models[0].offset.z, nm);
    }
}

#[test]
fn embedded_model_name_height_and_description() {
    let (fp, back, _) = round_trip();
    let c = &back.components[0];
    assert_eq!(c.footprint, fp.components[0].footprint);
    assert_eq!(c.height, Some(MM));
    assert_eq!(
        c.properties.get("Description").map(String::as_str),
        Some("A test footprint")
    );
    assert_eq!(c.models.len(), 1);
    let m = &c.models[0];
    let ModelSource::Embedded { name, data } = &m.source else {
        panic!("{:?}", m.source);
    };
    assert_eq!(name, "test.step");
    assert_eq!(&data[..], b"ISO-10303-21; ... END-ISO-10303-21;");
    for (got, want) in m.rotation.iter().zip([0.0, 0.0, 90.0]) {
        assert!((got - want).abs() < 1e-9, "{:?}", m.rotation);
    }
}

#[test]
fn output_is_a_valid_compound_file() {
    let (_, _, bytes) = round_trip();
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).unwrap();
    let names: Vec<_> = cf
        .walk()
        .filter(cfb::Entry::is_stream)
        .map(|e| e.path().to_path_buf())
        .collect();
    for expected in ["/Library/Data", "/SectionKeys"] {
        assert!(names.iter().any(|p| p == Path::new(expected)), "{names:?}");
    }
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut cf.open_stream("/Library/Models/0").unwrap(), &mut data)
        .unwrap();
    assert_eq!(data[0], 0x78, "zlib stream");
}

/// Bytes that do not compress.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

#[test]
fn files_past_109_fat_sectors_use_difat() {
    // 109 FAT sectors reach 109 * 128 * 512 bytes, about 7.1 MB.
    let mut b = footprint();
    b.components[0].models[0].source = ModelSource::Embedded {
        name: "huge.step".to_owned(),
        data: Arc::from(noise(8_000_000)),
    };
    let written = pcblib(&[b], &LibraryOptions::default());
    assert!(written.bytes.len() > 8_000_000);
    let design = altium_tools::read_pcblib("x.PcbLib", &written.bytes).unwrap();
    let ModelSource::Embedded { data, .. } = &design.footprints[0].components[0].models[0].source
    else {
        panic!()
    };
    assert_eq!(data.len(), 8_000_000);
    cfb::CompoundFile::open(std::io::Cursor::new(written.bytes)).unwrap();
}

#[test]
fn many_and_large_streams_lay_out() {
    // Enough footprints for several directory sectors, and a model past the mini-stream cutoff
    // and past one FAT sector's reach.
    let mut boards = Vec::new();
    for i in 0..60 {
        let mut b = footprint();
        b.components[0].footprint = format!("FP{i}");
        if i == 0 {
            let big = noise(300_000);
            b.components[0].models[0].source = ModelSource::Embedded {
                name: "big.step".to_owned(),
                data: Arc::from(big),
            };
        }
        boards.push(b);
    }
    let written = pcblib(&boards, &LibraryOptions::default());
    let design = altium_tools::read_pcblib("x.PcbLib", &written.bytes).unwrap();
    assert_eq!(design.footprints.len(), 60);
    let ModelSource::Embedded { data, .. } = &design.footprints[0].components[0].models[0].source
    else {
        panic!()
    };
    assert_eq!(data.len(), 300_000);
    cfb::CompoundFile::open(std::io::Cursor::new(written.bytes)).unwrap();
}
