//! Checks the PCB readers against the sample files. Expected values come from
//! the CSV export Altium Designer produced for the same board.

mod source;

use ecad_model::board::PadShape;
use ecad_model::geometry::Shape;
use ecad_model::layer::Layer;
use ecad_model::layer::Side;

const UM: i64 = 1_000;

fn close(a: i64, mm1000: i64) -> bool {
    (a - mm1000 * UM).abs() <= 10
}

fn board() -> ecad_model::board::Board {
    let bytes = std::fs::read("tests/samples/simple.PcbDoc").unwrap();
    altium_tools::read_pcbdoc("simple.PcbDoc", &bytes)
        .unwrap()
        .board
        .unwrap()
}

#[test]
fn pcbdoc_counts() {
    let b = board();
    assert_eq!(b.copper_layer_count, 2);
    assert_eq!(b.components.len(), 3);
    assert_eq!(b.pads.len(), 4);
    assert_eq!(b.tracks.len(), 3);
    assert_eq!(b.vias.len(), 2);
    assert_eq!(b.outlines.len(), 1);
}

#[test]
fn pcbdoc_outline_is_60_by_40() {
    let bb = board().bbox();
    assert!(close(bb.width(), 60_000));
    assert!(close(bb.height(), 40_000));
}

#[test]
fn pcbdoc_pads() {
    let b = board();
    let p = &b.pads[0];
    assert!(close(p.position.x, 8_000) && close(p.position.y, 11_000));
    assert!(close(p.size.width, 1_850));
    assert!(
        matches!(p.shape, PadShape::RoundRect { corner_radius } if (corner_radius - 462_500).abs() <= 10)
    );
    assert_eq!(b.nets[p.net.unwrap()].name, "Net1");
    let rotated = &b.pads[2];
    assert_eq!(rotated.number, "2");
    assert!((rotated.rotation - 90.0).abs() < 1e-9);
    assert!(close(rotated.position.x, 8_725));
}

#[test]
fn pcbdoc_tracks_and_vias() {
    let b = board();
    let bottom = b
        .tracks
        .iter()
        .find(|t| t.layer == Layer::Copper(255))
        .unwrap();
    let Shape::Line { start, end } = bottom.shape else {
        panic!("line expected")
    };
    assert!(close(start.x, 14_000) && close(end.y, 15_000));
    let v = &b.vias[0];
    assert!(close(v.diameter, 400) && close(v.drill, 200));
}

#[test]
fn pcbdoc_components() {
    let b = board();
    let names: Vec<&str> = b.components.iter().map(|c| c.footprint.as_str()).collect();
    assert_eq!(names, ["TPS180", "FID90X190", "CAPC1608X09L"]);
    assert!(b.components.iter().all(|c| c.side == Side::Top));
    assert_eq!(
        b.components.iter().filter(|c| !c.models.is_empty()).count(),
        2
    );
}

#[test]
fn pcblib_footprints() {
    let bytes = std::fs::read("tests/samples/Simple.PcbLib").unwrap();
    let d = altium_tools::read_pcblib("Simple.PcbLib", &bytes).unwrap();
    assert_eq!(d.footprints.len(), 13);
    let qfp = d
        .footprints
        .iter()
        .find(|f| f.components[0].footprint.starts_with("SQFP"))
        .unwrap();
    assert_eq!(qfp.pads.len(), 33);
    let strings = d
        .footprints
        .iter()
        .find(|f| f.components[0].footprint == "Strings on Layers")
        .unwrap();
    assert_eq!(strings.texts.len(), 13);
    assert!(strings.texts.iter().all(|t| !t.text.text.is_empty()));
}

// The reference model hashes predate the finish properties, the custom properties of KiCad 11 and the elements
// of a circuit simulation. Check the finishes
// separately. Of the others only empty ones are left out of the hash, so one that this reader fills changes it.
fn model_hash(design: &ecad_model::Design) -> u64 {
    let finishes: [ecad_model::stackup::MaterialProperties; 2] = Default::default();
    for board in design.board.iter().chain(&design.footprints) {
        assert_eq!(board.fabrication.finishes, finishes);
    }
    let empty = format!(", finishes: {finishes:?}");
    format!("{design:?}")
        .split(&empty)
        .flat_map(|part| part.split(", uid: None, custom: {}"))
        .flat_map(|part| part.split(", custom: None"))
        .flat_map(|part| part.split("exclude_from_simulation: false, "))
        .flat_map(|part| part.split(", probes: []"))
        .flat_map(str::bytes)
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

// The sample title block displays =CurrentDate. Freeze the input clock,
// including for the same sheet loaded through its project.
fn export_time() -> altium_tools::DocumentTime {
    altium_tools::DocumentTime {
        date: "12/18/2026".into(),
        time: "12:00:00 PM".into(),
    }
}

#[test]
fn sample_models_are_unchanged() {
    let expected: [(&str, u64); 4] = [
        ("simple.PcbDoc", 0x36f7_2929_1178_560f),
        ("Simple.PcbLib", 0x6bfa_9ad6_4dbf_7e50),
        ("simple.SchDoc", 0x0119_be27_5300_5291),
        ("simple.SchLib", 0x61fa_eafe_3175_5928),
    ];
    let options = altium_tools::ReadOptions {
        time: export_time(),
        ..altium_tools::ReadOptions::default()
    };
    let mut wrong = Vec::new();
    for (name, hash) in expected {
        let bytes = std::fs::read(format!("tests/samples/{name}")).unwrap();
        let design = altium_tools::read_any_with(name, &bytes, &options).expect("readable");
        let got = model_hash(&design);
        if got != hash {
            wrong.push(format!("{name}: {got:#018x}"));
        }
    }
    assert!(wrong.is_empty(), "models changed: {wrong:?}");
}

#[test]
fn project_model_is_unchanged() {
    let prj = std::fs::read("tests/samples/simple-proj.PrjPcb").unwrap();
    let design = source::read_project_at("simple-proj.PrjPcb", &prj, &export_time(), |rel| {
        let sample = match rel {
            "First Doc.SchDoc" => "simple.SchDoc",
            "First PCB.PcbDoc" => "simple.PcbDoc",
            other => return Err(format!("{other} is not a sample")),
        };
        std::fs::read(format!("tests/samples/{sample}")).map_err(|e| e.to_string())
    });
    let got = model_hash(&design);
    assert_eq!(got, 0x5058_cc52_c201_6c95, "model changed: {got:#018x}");
}

#[test]
fn a_file_that_is_not_compound_is_refused() {
    let err = altium_tools::read_any("x.PcbDoc", b"not a compound file").unwrap_err();
    assert!(matches!(err, altium_tools::Error::NotCompound(_)), "{err}");
    let err = altium_tools::read_any("x.SchDoc", &[0u8; 600]).unwrap_err();
    assert!(matches!(err, altium_tools::Error::NotCompound(_)), "{err}");
}

#[test]
fn pcbdoc_colors_follow_the_saved_board_configuration() {
    use ecad_model::geometry::Color;
    let b = board();
    for (side, foil) in [
        (Side::Top, Layer::TOP_COPPER),
        (Side::Bottom, Layer::BOTTOM_COPPER),
    ] {
        for (layer, expected) in [
            (Layer::Silkscreen(side), Color::rgb(250, 250, 250)),
            (Layer::SolderMask(side), Color::rgb(36, 120, 50)),
            (foil, Color::rgb(193, 169, 36)),
        ] {
            let entries: Vec<_> = b
                .stackup
                .iter()
                .filter(|row| row.layer == Some(layer))
                .collect();
            assert_eq!(entries.len(), 1, "{layer:?}");
            assert_eq!(entries[0].color, Some(expected), "{layer:?}");
        }
    }
    assert_eq!(b.finish, None);
}
