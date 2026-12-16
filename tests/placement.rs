//! Altium board placement and pad-stack regressions.

use std::io::{Cursor, Write as _};

use ecad_model::board::{ModelSource, PadShape};
use ecad_model::geometry::{Point, Size};
use ecad_model::layer::Layer;

const MIL: i64 = 25_400;

fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

fn read_board(streams: &[(&str, &[u8])]) -> ecad_model::board::Board {
    read_stack(streams, b"|ORIGINX=10mil|ORIGINY=20mil|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=2|V9_STACK_LAYER2_LAYERID=3|V9_STACK_LAYER3_LAYERID=65535|")
}

fn read_stack(streams: &[(&str, &[u8])], stack_props: &[u8]) -> ecad_model::board::Board {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let mut props = Vec::new();
    block(&mut props, stack_props);
    for &(name, bytes) in streams.iter().chain([("Board6", props.as_slice())].iter()) {
        cf.create_storage(name).unwrap();
        cf.create_stream(format!("{name}/Data"))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    let bytes = cf.into_inner().into_inner();
    altium_tools::read_pcbdoc("placement.PcbDoc", &bytes)
        .unwrap()
        .board
        .unwrap()
}

// A full-stack pad from the hole outwards, with independently offset copper.
// All values are in Altium's 1/10,000 mil units, saved before the pad's turn.
fn stack(layer: u8, mode: u8) -> Vec<u8> {
    let mut main = [0u8; 110];
    main[0] = layer;
    main[13..17].copy_from_slice(&1_100_000_i32.to_le_bytes());
    main[17..21].copy_from_slice(&2_200_000_i32.to_le_bytes());
    for (bytes, mils) in main[21..49]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([40_i32, 20, 32, 22, 40, 20, 10])
    {
        bytes.copy_from_slice(&(mils * 10_000).to_le_bytes());
    }
    main[49..52].copy_from_slice(&[2, 1, 1]);
    main[52..60].copy_from_slice(&90.0_f64.to_le_bytes());
    main[60] = 1;
    main[62] = mode;
    let mut extra = [0u8; 596];
    extra[0..4].copy_from_slice(&300_000_i32.to_le_bytes());
    extra[116..120].copy_from_slice(&300_000_i32.to_le_bytes());
    extra[232] = 3;
    for (i, x, y) in [(0, 3_i32, 0_i32), (1, -4, 1), (31, 8, -2)] {
        let off = 275 + i * 4;
        extra[off..off + 4].copy_from_slice(&(x * 10_000).to_le_bytes());
        extra[off + 128..off + 132].copy_from_slice(&(y * 10_000).to_le_bytes());
    }
    extra[532] = 9;
    extra[532 + 31] = 9;
    extra[564] = 30;
    extra[564 + 31] = 50;
    let mut pad = vec![2];
    for bytes in [&[1, b'1'][..], &[], &[], &[], &main, &extra] {
        block(&mut pad, bytes);
    }
    pad
}

#[test]
fn each_face_turns_around_the_same_hole() {
    let board = read_board(&[("Pads6", &stack(74, 2))]);
    let pad = &board.pads[0];
    let hole = Point::new(100 * MIL, 200 * MIL);
    let center = |layer| {
        let offset = pad.copper_on(layer).unwrap().offset;
        pad.position + offset.rotated(Point::ZERO, pad.rotation)
    };
    assert_eq!(
        pad.drill
            .as_ref()
            .unwrap()
            .contour(pad.position, pad.rotation)
            .bbox()
            .center(),
        hole
    );
    assert_eq!(center(Layer::TOP_COPPER), hole + Point::new(0, 3 * MIL));
    assert_eq!(center(Layer::Copper(1)), hole + Point::new(-MIL, -4 * MIL));
    assert_eq!(center(Layer::Copper(2)), hole);
    assert_eq!(
        center(Layer::BOTTOM_COPPER),
        hole + Point::new(2 * MIL, 8 * MIL)
    );
    assert_eq!(pad.shape, PadShape::Rect);
    assert_eq!(
        pad.copper_on(Layer::Copper(1)).unwrap().size,
        Size::new(30 * MIL, 30 * MIL)
    );
    // An unpopulated full-stack row inherits the middle face.
    assert_eq!(
        pad.copper_on(Layer::Copper(2)).unwrap().size,
        Size::new(32 * MIL, 22 * MIL)
    );
    assert_eq!(
        pad.copper_on(Layer::BOTTOM_COPPER).unwrap().shape,
        PadShape::RoundRect {
            corner_radius: 5 * MIL
        }
    );
}

#[test]
fn simple_and_full_stack_bottom_pads_use_their_own_face() {
    let mut pads = stack(32, 0);
    pads.extend(stack(32, 2));
    let board = read_board(&[("Pads6", &pads)]);
    let simple = &board.pads[0];
    assert_eq!(simple.position, Point::new(100 * MIL, 203 * MIL));
    assert_eq!(simple.shape, PadShape::Rect);
    let full = &board.pads[1];
    assert_eq!(full.position, Point::new(102 * MIL, 208 * MIL));
    assert_eq!(
        full.shape,
        PadShape::RoundRect {
            corner_radius: 5 * MIL
        }
    );
}

#[test]
fn legacy_body_vertices_stay_in_board_coordinates() {
    let mut components = Vec::new();
    block(
        &mut components,
        b"|X=110mil|Y=220mil|ROTATION=90|PATTERN=QFP|",
    );
    let mut record = vec![0; 18];
    block(
        &mut record,
        b"|MODEL.MODELTYPE=0|MODEL.EXTRUDED.MAXZ=30mil|\0",
    );
    record.extend(4_u32.to_le_bytes());
    for (x, y) in [
        (100.0_f64, 210.0_f64),
        (120., 210.),
        (120., 230.),
        (100., 230.),
    ] {
        record.extend((x * 10_000.).to_le_bytes());
        record.extend((y * 10_000.).to_le_bytes());
    }
    let mut bodies = vec![12];
    block(&mut bodies, &record);
    let board = read_board(&[("Components6", &components), ("ComponentBodies6", &bodies)]);
    let comp = &board.components[0];
    let ModelSource::Extruded { outline, .. } = &comp.models[0].source else {
        panic!("missing extruded body")
    };
    assert_eq!(outline.bbox().center(), comp.position);
    assert_eq!(outline.bbox().width(), 20 * MIL);
}

#[test]
fn step_body_without_explicit_placement_follows_its_component() {
    let mut components = Vec::new();
    let mut bodies = Vec::new();
    for (index, fields) in [
        (0_u16, "|X=40mil|Y=90mil|ROTATION=45|LAYER=TOP|"),
        (1, "|X=130mil|Y=155mil|ROTATION=180|LAYER=BOTTOM|"),
    ] {
        block(&mut components, fields.as_bytes());
        let mut record = vec![0; 18];
        record[7..9].copy_from_slice(&index.to_le_bytes());
        block(&mut record, b"|MODEL.MODELTYPE=1|MODEL.NAME=a.step|\0");
        bodies.push(12);
        block(&mut bodies, &record);
    }
    let board = read_board(&[("Components6", &components), ("ComponentBodies6", &bodies)]);
    assert_eq!(board.components[0].position, Point::new(30 * MIL, 70 * MIL));
    assert_eq!(
        board.components[1].position,
        Point::new(120 * MIL, 135 * MIL)
    );
    for component in &board.components {
        let model = &component.models[0];
        assert_eq!(model.offset.x, 0);
        assert_eq!(model.offset.y, 0);
        assert!(model.rotation[2].abs() < 1e-9);
    }
}

#[test]
fn internal_plane_uses_its_saved_layer_group_even_when_renamed() {
    // Layer 1 is a signal layer named PLANE1. Layer 2 is a negative plane
    // with a custom name. Both retain their physical positions in the stack.
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=16777217|V9_STACK_LAYER0_NAME=Front",
        "|V9_STACK_LAYER1_LAYERID=16777218|V9_STACK_LAYER1_NAME=PLANE1",
        "|V9_STACK_LAYER2_LAYERID=16842753|V9_STACK_LAYER2_NAME=Return",
        "|V9_STACK_LAYER3_LAYERID=16842751|V9_STACK_LAYER3_NAME=Back|"
    );
    let b = read_stack(&[("Pads6", &stack(74, 2))], props.as_bytes());
    assert_eq!(b.negative_planes, [Layer::Copper(2)]);
    assert_eq!(b.stackup[2].layer, Some(Layer::Copper(2)));
    assert_eq!(b.layers[1].name, "PLANE1");
    assert_eq!(b.layers[2].name, "Return");
    assert_eq!(
        b.pads[0].copper_on(Layer::Copper(1)).unwrap().size,
        Size::new(30 * MIL, 30 * MIL)
    );
    assert_eq!(read_board(&[]).negative_planes, Vec::<Layer>::new());
}

#[test]
fn stack_colors_keep_black_and_distinguish_front_and_back() {
    use ecad_model::geometry::Color;
    use ecad_model::layer::{Side, StackMaterial};
    let b=read_stack(&[], b"|V9_STACK_LAYER0_LAYERID=196618|V9_STACK_LAYER0_DIELHEIGHT=1mil|V9_STACK_LAYER0_MATERIALCOLOR=#FFFFFF|V9_STACK_LAYER1_LAYERID=1|V9_STACK_LAYER1_SURFACEFINISH=ENIG|V9_STACK_LAYER2_LAYERID=65535|V9_STACK_LAYER2_SURFACE_FINISH=ENIG|V9_STACK_LAYER3_LAYERID=196619|V9_STACK_LAYER3_MATERIALCOLOR=#102030|3DCONFIGURATION=CFG3D.TOPSOLDERMASKCOLOR=0`cfg3d.topsilkscreencolor=255`CFG3D.BOTSILKSCREENCOLOR=16711680|");
    assert_eq!(b.finish.as_deref(), Some("ENIG"));
    assert_eq!(b.stackup.len(), 6);
    let rows = &b.stackup;
    assert_eq!(rows[0].material, StackMaterial::Silkscreen);
    assert_eq!(rows[0].color, Some(Color::rgb(255, 0, 0)));
    assert_eq!(rows[1].layer, Some(Layer::SolderMask(Side::Top)));
    assert_eq!(rows[1].color, Some(Color::rgb(0, 0, 0)));
    assert_eq!(rows[1].thickness, MIL);
    assert_eq!(rows[4].layer, Some(Layer::SolderMask(Side::Bottom)));
    assert_eq!(rows[4].color, Some(Color::rgb(16, 32, 48)));
    assert_eq!(rows[5].layer, Some(Layer::Silkscreen(Side::Bottom)));
    assert_eq!(rows[5].color, Some(Color::rgb(0, 0, 255)));
    assert_eq!(b.mask_color, Some(Color::rgb(0, 0, 0)));
    assert_eq!(b.silkscreen_color, Some(Color::rgb(255, 0, 0)));
}

#[test]
fn partial_appearance_does_not_imply_a_finish_or_duplicate_a_stack_layer() {
    use ecad_model::geometry::Color;
    use ecad_model::layer::Side;
    let b=read_stack(&[], b"|V9_STACK_LAYER0_LAYERID=196619|V9_STACK_LAYER1_LAYERID=1|V9_STACK_LAYER1_SURFACEFINISH=OSP|V9_STACK_LAYER2_LAYERID=65535|V9_STACK_LAYER2_SURFACE_FINISH=ENIG|3DCONFIGURATION=CFG3D.BOTSOLDERMASKCOLOR=197121`CFG3D.TOPSOLDERMASKCOLOR=invalid|");
    assert_eq!(b.finish, None);
    assert_eq!(b.stackup.len(), 3);
    assert_eq!(b.stackup[0].layer, Some(Layer::SolderMask(Side::Bottom)));
    assert_eq!(b.stackup[0].color, Some(Color::rgb(1, 2, 3)));
}

#[test]
fn pad_mask_and_paste_values_respect_modes_and_tenting_per_face() {
    fn pad(layer: u8, flags: u8, mode: u8, mask: i32, paste: i32) -> Vec<u8> {
        let mut p = stack(layer, 0);
        // Type, four short blocks, one length prefix, then the main record.
        let main = &mut p[23..][..110];
        assert_eq!(main[0], layer);
        main[1] = flags;
        main[86..90].copy_from_slice(&(paste * 10_000).to_le_bytes());
        main[90..94].copy_from_slice(&(mask * 10_000).to_le_bytes());
        main[101..105].copy_from_slice(&[mode, mode, 1, 1]);
        p
    }
    let pads = [
        pad(74, 0x20, 1, 2, 0),
        pad(74, 0x40, 2, -1, 0),
        pad(1, 0, 2, 0, -2),
        pad(32, 0, 0, 12, 12),
        pad(1, 0, 2, -11, -10),
    ]
    .concat();
    let b = read_stack(
        &[("Pads6", &pads)],
        b"|SOLDERMASKEXPANSION=3mil|PASTEMASKEXPANSION=-1mil|",
    );
    assert_eq!(b.pads.len(), 5);
    assert_eq!(b.pads[0].mask, [false, true]);
    assert_eq!(b.pads[0].mask_margin, Some(2 * MIL));
    assert_eq!(b.pads[1].mask, [true, false]);
    assert_eq!(b.pads[1].mask_margin, Some(-MIL));
    assert_eq!(b.pads[2].mask_margin, Some(0));
    assert_eq!(b.pads[2].paste_margin, Some(-2 * MIL));
    assert_eq!(b.pads[3].mask, [false, true]);
    assert_eq!(b.pads[3].mask_margin, Some(3 * MIL));
    assert_eq!(b.pads[3].paste_margin, Some(-MIL));
    assert_eq!(b.pads[4].mask, [false, false]);
    assert_eq!(b.pads[4].paste, [false, false]);
    assert_eq!(
        read_board(&[("Pads6", &pad(1, 0, 0, 0, 0))]).pads[0].mask_margin,
        Some(4 * MIL)
    );
}

#[test]
fn via_tenting_flags_are_independent_of_pad_settings() {
    let mut bytes = Vec::new();
    for flags in [0, 0x20, 0x40, 0x60] {
        let mut via = [0; 31];
        via[0] = 74;
        via[1] = flags;
        via[29] = 1;
        via[30] = 32;
        bytes.push(3);
        block(&mut bytes, &via);
    }
    let b = read_stack(&[("Vias6", &bytes)], b"|SOLDERMASKEXPANSION=6mil|");
    let sides: Vec<_> = b.vias.iter().map(|v| v.tented).collect();
    assert_eq!(
        sides,
        [[false, false], [true, false], [false, true], [true, true]]
    );
}
