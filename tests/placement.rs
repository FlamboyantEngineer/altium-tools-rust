//! Altium board placement and pad-stack regressions.

use std::io::{Cursor, Write as _};

use ecad_model::board::{ModelSource, PadShape};
use ecad_model::geometry::{Point, Size};
use ecad_model::layer::{Layer, Side};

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
    // Mid-Layer 1 is the record's middle face; the first inner row is Mid-Layer 2 (AP12).
    assert_eq!(
        pad.copper_on(Layer::Copper(1)).unwrap().size,
        Size::new(32 * MIL, 22 * MIL)
    );
    assert_eq!(
        pad.copper_on(Layer::Copper(2)).unwrap().size,
        Size::new(30 * MIL, 30 * MIL)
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
fn single_layer_inner_pads_use_their_own_stack_geometry() {
    let pads = [stack(2, 0), stack(3, 1), stack(3, 2), stack(39, 2)].concat();
    let board = read_stack(
        &[("Pads6", &pads)],
        b"|LAYER1NEXT=39|LAYER39NEXT=2|LAYER2NEXT=3|LAYER3NEXT=32|",
    );
    let [simple, middle, full, plane] = &board.pads[..] else {
        panic!()
    };
    let point = |x, y| Point::new(x * MIL, y * MIL);
    // Simple repeats the top. Three-layer mode uses the common middle
    // face, including the offset rotated by the pad's 90-degree angle.
    assert_eq!(simple.shape, PadShape::Rect);
    assert_eq!(simple.position, point(110, 223));
    assert_eq!(middle.size, Size::new(32 * MIL, 22 * MIL));
    assert_eq!(middle.position, point(109, 216));
    assert_eq!(full.copper.unwrap().from, Layer::Copper(3));
    assert_eq!(full.shape, PadShape::Octagon);
    assert_eq!(full.size, Size::new(30 * MIL, 30 * MIL));
    assert_eq!(full.position, point(110, 220));
    assert_eq!(plane.size, middle.size);
    assert_eq!(plane.position, point(110, 220));
    for pad in &board.pads {
        assert_eq!(pad.mask, [false; 2]);
        assert_eq!(pad.paste, [false; 2]);
        assert!(pad.drill.is_none());
    }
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
    // Mid-Layer 1 uses the record's middle face (AP12); the plane has no row of its own.
    assert_eq!(
        b.pads[0].copper_on(Layer::Copper(1)).unwrap().size,
        Size::new(32 * MIL, 22 * MIL)
    );
    assert_eq!(
        b.pads[0].copper_on(Layer::Copper(2)).unwrap().size,
        Size::new(32 * MIL, 22 * MIL)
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

/// AT-PCB-8.13: either fabrication flag makes a pad a test point.
#[test]
fn a_fabrication_test_point_is_told_from_other_pads() {
    use ecad_model::Owner;
    use ecad_model::fabrication::LandFunction;
    let pad = |flags: [u8; 2]| {
        let mut p = stack(1, 0);
        p[24..26].copy_from_slice(&flags);
        p
    };
    let pads = [[0x04, 0], [0x84, 0], [0x04, 1], [0x64, 0]].map(pad);
    let b = read_board(&[("Pads6", &pads.concat())]);
    assert_eq!(b.pads.len(), 4);
    let lands = b.fabrication.lands.iter();
    let lands: Vec<_> = lands.map(|l| (l.owner, l.function)).collect();
    let test = Some(LandFunction::Test);
    assert_eq!(lands, [(Owner::Pad(1), test), (Owner::Pad(2), test)]);
    assert!(b.fabrication.unstated.contains(&LandFunction::Bga));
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
    let sides: Vec<_> = b
        .vias
        .iter()
        .map(|v| [v.tented(Side::Top), v.tented(Side::Bottom)])
        .collect();
    assert_eq!(
        sides,
        [[false, false], [true, false], [false, true], [true, true]]
    );
}

#[test]
fn rigid_flex_regions_share_a_foil_without_extending_the_rigid_coatings() {
    use ecad_model::layer::{Side, StackMaterial};
    let mut properties = String::from(
        "|V9_SUBSTACK0_ID={R}|V9_SUBSTACK0_NAME=Rigid|V9_SUBSTACK0_ISFLEX=FALSE|V9_SUBSTACK1_ID={F}|V9_SUBSTACK1_NAME=Tail|V9_SUBSTACK1_ISFLEX=TRUE|",
    );
    for (i, (id, name, t, absent)) in [
        (196_616, "Top Paste", "", true),
        (196_618, "Top Solder", "", true),
        (1, "Top Layer", "COPTHICK=1mil", true),
        (262_145, "Laminate", "DIELHEIGHT=18mil", true),
        (2, "Signal B", "COPTHICK=1mil", false),
        (
            262_146,
            "Film",
            "DIELHEIGHT=2mil|V9_STACK_LAYER5_DIELMATERIAL=Polyimide",
            false,
        ),
        (65535, "Back", "COPTHICK=1mil", false),
        (196_619, "Bottom Solder", "", true),
    ]
    .into_iter()
    .enumerate()
    {
        use std::fmt::Write;
        let key = format!("V9_STACK_LAYER{i}_");
        write!(
            properties,
            "{key}LAYERID={id}|{key}NAME={name}|{key}{t}|{key}{{R}}CONTEXT=0|{key}{{F}}CONTEXT={}|",
            u8::from(absent)
        )
        .unwrap();
    }
    let mut regions = Vec::new();
    for (id, x0, x1) in [("R", 0., 10.), ("f", 10.0003, 28.), ("R", 28., 40.)] {
        let mut bytes = vec![0; 18];
        bytes[0] = 56;
        block(
            &mut bytes,
            format!("|ISBOARDCUTOUT=TRUE|OBJECTKIND=BoardRegion|LAYERSTACKID={{{id}}}|").as_bytes(),
        );
        bytes.extend(4u32.to_le_bytes());
        for (x, y) in [(x0, 0.), (x1, 0.), (x1, 8.), (x0, 8.)] {
            bytes.extend((x * 10_000.0_f64).to_le_bytes());
            bytes.extend((y * 10_000.0_f64).to_le_bytes());
        }
        regions.push(11);
        block(&mut regions, &bytes);
    }
    let board = read_stack(&[("BoardRegions", &regions)], properties.as_bytes());
    assert_eq!(board.outlines.len(), 1);
    assert_eq!(board.bbox().width(), 40 * MIL);
    assert_eq!(board.bbox().height(), 8 * MIL);
    assert_eq!(board.cutouts, [] as [ecad_model::geometry::Contour; 0]);
    assert_eq!(board.stack_regions.len(), 3);
    assert_eq!(board.thickness, 23 * MIL);
    assert_eq!(board.stackup[0].material, StackMaterial::SolderPaste);
    let rigid = &board.stack_regions[0];
    assert!(rigid.contains_layer(Layer::SolderMask(Side::Top)));
    let flex = &board.stack_regions[1];
    assert!(flex.is_flex);
    assert_eq!(flex.stack_name, "Tail");
    assert_eq!(flex.bottom, rigid.bottom);
    assert_eq!(flex.top - flex.bottom, 4 * MIL);
    assert_eq!(flex.layers.len(), 3);
    assert_eq!(flex.layers[0].layer, Some(Layer::Copper(1)));
    assert_eq!(flex.materials[1], "Polyimide");
    assert!(!flex.contains_layer(Layer::SolderMask(Side::Bottom)));

    // An explicit substack list encodes the same stack without context flags.
    let mut listed = properties
        .split('|')
        .filter(|value| !value.contains("CONTEXT"))
        .collect::<Vec<_>>()
        .join("|");
    listed.push_str("V9_SUBSTACK0_LAYERIDS=196616,196618,1,262145,2,262146,65535,196619|V9_SUBSTACK1_LAYERS=2;262146;65535|");
    let explicit = read_stack(&[("BoardRegions", &regions)], listed.as_bytes());
    assert_eq!(explicit.stack_regions, board.stack_regions);
}

#[test]
fn a_single_rigid_profile_omits_unused_laminates_from_depth_and_thickness() {
    let props = concat!(
        "|V9_SUBSTACK0_ID={R}|V9_SUBSTACK0_LAYERIDS=1,262146,65535|",
        "V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil|",
        "V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=20mil|",
        "V9_STACK_LAYER2_LAYERID=262146|V9_STACK_LAYER2_DIELHEIGHT=5mil|",
        "V9_STACK_LAYER3_LAYERID=65535|V9_STACK_LAYER3_COPTHICK=1mil|",
        "3DCONFIGURATION=CFG3D.TOPSOLDERMASKCOLOR=255|",
    );
    let board = read_stack(&[], props.as_bytes());
    assert_eq!(board.thickness, 7 * MIL);
    assert_eq!(
        board.stackup.iter().map(|s| s.thickness).sum::<i64>(),
        board.thickness
    );
    assert_eq!(board.stackup[0].layer, Some(Layer::SolderMask(Side::Top)));
    assert_eq!(
        board.stackup[0].color,
        Some(ecad_model::geometry::Color::rgb(255, 0, 0))
    );
}

#[test]
fn a_single_flexible_profile_uses_the_routed_outline() {
    use ecad_model::layer::StackMaterial;
    let props = concat!(
        "|VX0=0mil|VY0=0mil|VX1=50mil|VY1=0mil|VX2=50mil|VY2=10mil|VX3=0mil|VY3=10mil|",
        "V9_SUBSTACK0_ID={F}|V9_SUBSTACK0_ISFLEX=TRUE|",
        "V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil|",
        "V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=1mil|V9_STACK_LAYER1_IS_ADHESIVE=TRUE|",
        "V9_STACK_LAYER2_LAYERID=262146|V9_STACK_LAYER2_DIELHEIGHT=2mil|",
        "V9_STACK_LAYER3_LAYERID=65535|V9_STACK_LAYER3_COPTHICK=1mil|",
    );
    let board = read_stack(&[], props.as_bytes());
    assert_eq!(board.stack_regions.len(), 1);
    let flex = &board.stack_regions[0];
    assert!(flex.is_flex);
    assert_eq!(flex.polygon.outline, board.outlines[0]);
    assert_eq!(flex.layers[1].material, StackMaterial::Adhesive);
    assert_eq!(flex.top - flex.bottom, 5 * MIL);
}

/// A signal foil can be separated from its neighbour by several reordered
/// negative planes. Their editable names must not determine the palette.
#[test]
fn display_colours_follow_native_ids_in_physical_order() {
    use ecad_model::geometry::Color;
    use ecad_model::layer::{Layer, Side};
    use std::fmt::Write;

    let mut props = String::new();
    let rows = [
        (0x0103_0006, Layer::Silkscreen(Side::Top), [255, 255, 0]),
        (0x0103_000a, Layer::SolderMask(Side::Top), [128, 0, 128]),
        (0x0100_0001, Layer::TOP_COPPER, [255, 0, 0]),
        (0x0100_0003, Layer::Copper(1), [112, 219, 250]),
        (0x0101_0003, Layer::Copper(2), [128, 0, 128]),
        (0x0100_0002, Layer::Copper(3), [188, 142, 0]),
        (0x0101_0001, Layer::Copper(4), [0, 128, 0]),
        (0x0101_0004, Layer::Copper(5), [0, 128, 128]),
        (0x0101_0002, Layer::Copper(6), [128, 0, 0]),
        (0x0100_0004, Layer::Copper(7), [0, 204, 102]),
        (0x0100_ffff, Layer::BOTTOM_COPPER, [0, 0, 255]),
        (0x0103_000b, Layer::SolderMask(Side::Bottom), [255, 0, 255]),
        (0x0103_0007, Layer::Silkscreen(Side::Bottom), [128, 128, 0]),
    ];
    for (index, (id, _, _)) in rows.iter().enumerate() {
        write!(
            props,
            "|V9_STACK_LAYER{index}_LAYERID={id}|V9_STACK_LAYER{index}_NAME=Route{index}"
        )
        .unwrap();
    }
    let board = read_stack(&[], props.as_bytes());
    for (i, (_, layer, [r, g, b])) in rows.into_iter().enumerate() {
        assert_eq!(board.stackup[i].layer, Some(layer));
        assert_eq!(board.layers[i].layer, layer);
        assert_eq!(board.layers[i].name, format!("Route{i}"));
        assert_eq!(board.layers[i].color, Some(Color::rgb(r, g, b)));
        assert_eq!(board.stackup[i].color, None);
    }
    assert_eq!(
        board.negative_planes,
        [
            Layer::Copper(2),
            Layer::Copper(4),
            Layer::Copper(5),
            Layer::Copper(6)
        ]
    );
}

#[test]
fn display_overrides_are_distinct_from_coating_and_copper_materials() {
    use ecad_model::geometry::Color;
    use ecad_model::layer::{Layer, Side};
    let doc = concat!(
        "|V9_STACK_LAYER0_LAYERID=196618|V9_STACK_LAYER0_MATERIALCOLOR=#0C0A08",
        "|V9_STACK_LAYER1_LAYERID=1|V9_STACK_LAYER1_COLOR=197121",
        "|V9_STACK_LAYER2_LAYERID=65537|V9_STACK_LAYER2_LAYERCOLOR=#aabbcc",
        "|V9_STACK_LAYER3_LAYERID=2|V9_STACK_LAYER4_LAYERID=65535",
        "|V9_CACHE_LAYER1_LAYERID=2|V9_CACHE_LAYER1_DISPLAYCOLOR=#456789",
        "|V9_CACHE_LAYER2_LAYERID=131075|V9_CACHE_LAYER2_MECHKIND=CourtyardTop|V9_CACHE_LAYER2_NAME=Boundary",
        "|LAYER32COLOR=#3456ab|LAYER37COLOR=0",
        "|2DCONFIGURATION=CFG2D.LAYERCOLOR.INTERNALPLANE1=#cdef01`CFG2D.LAYERCOLOR.MECHANICAL3=255",
        "|3DCONFIGURATION=CFG3D.COPPERCOLOR=0|",
    );
    let board = read_stack(&[], doc.as_bytes());
    let color = |layer| {
        board
            .layers
            .iter()
            .find(|entry| entry.layer == layer)
            .unwrap()
            .color
            .unwrap()
    };
    assert_eq!(color(Layer::SolderMask(Side::Top)), Color::rgb(0, 0, 0));
    assert_eq!(color(Layer::TOP_COPPER), Color::rgb(1, 2, 3));
    assert_eq!(color(Layer::Copper(1)), Color::rgb(0xcd, 0xef, 1));
    assert_eq!(color(Layer::Copper(2)), Color::rgb(0x45, 0x67, 0x89));
    assert_eq!(color(Layer::BOTTOM_COPPER), Color::rgb(0x34, 0x56, 0xab));
    assert_eq!(color(Layer::Courtyard(Side::Top)), Color::rgb(255, 0, 0));
    assert_eq!(board.mask_color, Some(Color::rgb(12, 10, 8)));
    assert_eq!(board.stackup[1].color, Some(Color::rgb(0, 0, 0)));
}

/// Embedded STEP bodies for components given as `(component props, body props)`.
fn step_bodies(parts: &[(&str, &str)]) -> ecad_model::board::Board {
    let mut components = Vec::new();
    let mut bodies = Vec::new();
    for (index, (component, body)) in parts.iter().enumerate() {
        block(&mut components, component.as_bytes());
        let mut record = vec![0; 18];
        record[7..9].copy_from_slice(&u16::try_from(index).unwrap().to_le_bytes());
        block(
            &mut record,
            format!("|MODEL.MODELTYPE=1|MODEL.NAME=a.step|{body}\0").as_bytes(),
        );
        bodies.push(12);
        block(&mut bodies, &record);
    }
    read_board(&[("Components6", &components), ("ComponentBodies6", &bodies)])
}

#[test]
fn bottom_model_rotation_does_not_depend_on_the_component_angle() {
    // AP5 / S3-1 / CONTRACT D1: Altium stores ROTZ = −R for bottom bodies (absolute angles), so
    // the model's rotation inside the flipped frame Rz(R)·Rx(180°) is the same for every R.
    let parts: Vec<(String, String)> = [0.0_f64, 45.0, 90.0, 180.0, 270.0]
        .iter()
        .map(|r| {
            (
                format!("|X=100mil|Y=100mil|ROTATION={r}|LAYER=BOTTOM|"),
                format!(
                    "|MODEL.3D.ROTX=90|MODEL.3D.ROTZ={}|MODEL.2D.ROTATION=0|BODYPROJECTION=1|",
                    (360.0 - r) % 360.0
                ),
            )
        })
        .chain([(
            "|X=0mil|Y=0mil|ROTATION=30|LAYER=TOP|".to_owned(),
            "|MODEL.3D.ROTX=90|MODEL.3D.ROTZ=30|MODEL.2D.ROTATION=0|BODYPROJECTION=0|".to_owned(),
        )])
        .collect();
    let refs: Vec<_> = parts
        .iter()
        .map(|(c, b)| (c.as_str(), b.as_str()))
        .collect();
    let board = step_bodies(&refs);
    for component in &board.components {
        let r = component.models[0].rotation;
        assert!((r[0] - 90.0).abs() < 1e-9 && r[1].abs() < 1e-9, "{r:?}");
        assert!(
            r[2].abs() < 1e-9 || (r[2] - 360.0).abs() < 1e-9,
            "{r:?} at {}",
            component.rotation
        );
    }
}

#[test]
fn bottom_model_offsets_use_the_flipped_frame() {
    // CONTRACT D1: on the bottom, local Y is negated (flip about the footprint's own X axis).
    let board = step_bodies(&[
        (
            "|X=110mil|Y=120mil|ROTATION=90|LAYER=BOTTOM|",
            "|MODEL.2D.X=110mil|MODEL.2D.Y=130mil|MODEL.3D.ROTZ=270|MODEL.2D.ROTATION=0|BODYPROJECTION=1|",
        ),
        (
            "|X=110mil|Y=120mil|ROTATION=90|LAYER=TOP|",
            "|MODEL.2D.X=110mil|MODEL.2D.Y=130mil|MODEL.3D.ROTZ=90|MODEL.2D.ROTATION=0|",
        ),
    ]);
    let bottom = &board.components[0];
    let top = &board.components[1];
    // The body is 10 mil "north" of the part, which is turned by 90°.
    assert_eq!(
        (top.models[0].offset.x, top.models[0].offset.y),
        (10 * MIL, 0)
    );
    assert_eq!(
        (bottom.models[0].offset.x, bottom.models[0].offset.y),
        (10 * MIL, 0)
    );
    let local = Point::new(bottom.models[0].offset.x, bottom.models[0].offset.y);
    assert_eq!(
        bottom.local_to_board(local),
        bottom.position + Point::new(0, 10 * MIL)
    );
}

#[test]
fn opposite_projection_survives_missing_model_angles() {
    let board = step_bodies(&[
        (
            "|LAYER=TOP|ROTATION=45|",
            "|MODEL.3D.DZ=10mil|BODYPROJECTION=1|",
        ),
        (
            "|LAYER=BOTTOM|ROTATION=90|",
            "|MODEL.3D.DZ=10mil|BODYPROJECTION=0|",
        ),
        ("|LAYER=BOTTOM|ROTATION=90|", "|MODEL.3D.DZ=10mil|"),
    ]);
    for component in &board.components[..2] {
        let model = &component.models[0];
        assert_eq!(model.offset.z, -(board.thickness + 10 * MIL));
        assert!((model.rotation[0] - 180.).abs() < 1e-9);
        assert!(model.rotation[2].abs() < 1e-9);
    }
    assert_eq!(board.components[2].models[0].offset.z, 10 * MIL);
}

#[test]
fn a_body_projected_on_the_other_side_hangs_through_the_board() {
    let board = step_bodies(&[(
        "|X=0mil|Y=0mil|ROTATION=0|LAYER=TOP|",
        "|MODEL.3D.DZ=10mil|MODEL.3D.ROTZ=0|MODEL.2D.ROTATION=0|BODYPROJECTION=1|",
    )]);
    let model = &board.components[0].models[0];
    assert_eq!(model.offset.z, -(board.thickness + 10 * MIL));
    assert!(
        (model.rotation[0] - 180.0).abs() < 1e-9,
        "{:?}",
        model.rotation
    );
}

#[test]
fn pads_on_non_copper_layers_become_filled_artwork() {
    // AP6: Altium allows pads on any layer; off copper they are plain filled shapes.
    let pads = [stack(33, 0), stack(35, 0), stack(10, 0), stack(1, 0)].concat();
    let board = read_board(&[("Pads6", &pads)]);
    assert_eq!(board.pads.len(), 1, "only the top-copper pad stays a pad");
    assert_eq!(
        board.pads[0].copper.map(|c| c.from),
        Some(Layer::TOP_COPPER)
    );
    let layers: Vec<_> = board.graphics.iter().map(|g| (g.layer, g.filled)).collect();
    assert_eq!(
        layers,
        [
            (Layer::Silkscreen(Side::Top), true),
            (Layer::SolderPaste(Side::Top), true)
        ]
    );
    // 40 × 20 mil rectangle turned by 90°, centred on the copper centre.
    let bb = board.graphics[0].shape.bbox();
    assert_eq!((bb.width(), bb.height()), (20 * MIL, 40 * MIL));
    assert_eq!(bb.center(), board.pads[0].position);
}

#[test]
fn full_stack_rows_follow_altium_mid_layer_numbers_not_stack_positions() {
    // AP12: Top, Mid 1, Plane 1, Mid 2, Mid 3, Bottom. Inner rows are Mid-Layers 2..30 and the
    // 32-entry arrays are indexed by Altium layer number; planes have no entry.
    let mut pad = stack(74, 2);
    {
        // Pad record type, four short blocks (6 + 4 + 4 + 4 bytes), main block of 4 + 110.
        let extra = &mut pad[1 + 6 + 4 + 4 + 4 + 4 + 110 + 4..];
        for (row, (x, y)) in [(0_usize, (30_i32, 30_i32)), (1, (26, 24))] {
            extra[row * 4..row * 4 + 4].copy_from_slice(&(x * 10_000).to_le_bytes());
            extra[116 + row * 4..120 + row * 4].copy_from_slice(&(y * 10_000).to_le_bytes());
        }
        // Mid 3 copper sits 5 mil along the pad's X axis from the hole.
        extra[275 + 3 * 4..279 + 3 * 4].copy_from_slice(&50_000_i32.to_le_bytes());
    }
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=16777217|V9_STACK_LAYER1_LAYERID=16777218",
        "|V9_STACK_LAYER2_LAYERID=16842753|V9_STACK_LAYER3_LAYERID=16777219",
        "|V9_STACK_LAYER4_LAYERID=16777220|V9_STACK_LAYER5_LAYERID=16842751|",
    );
    let b = read_stack(&[("Pads6", &pad)], props.as_bytes());
    assert_eq!(b.negative_planes, [Layer::Copper(2)]);
    let p = &b.pads[0];
    let size = |layer| p.copper_on(layer).unwrap().size;
    assert_eq!(size(Layer::Copper(1)), Size::new(32 * MIL, 22 * MIL));
    assert_eq!(size(Layer::Copper(2)), Size::new(32 * MIL, 22 * MIL));
    assert_eq!(size(Layer::Copper(3)), Size::new(30 * MIL, 30 * MIL));
    assert_eq!(size(Layer::Copper(4)), Size::new(26 * MIL, 24 * MIL));
    // This stack has no origin, so the hole stays at its file position.
    let hole = Point::new(110 * MIL, 220 * MIL);
    let center = |layer| {
        let offset = p.copper_on(layer).unwrap().offset;
        p.position + offset.rotated(Point::ZERO, p.rotation)
    };
    // Pad turned by 90°: the 5 mil X offset of Mid 3 points along board Y.
    assert_eq!(center(Layer::Copper(4)), hole + Point::new(0, 5 * MIL));
    assert_eq!(center(Layer::Copper(3)), hole);
    assert_eq!(center(Layer::Copper(2)), hole);
}
