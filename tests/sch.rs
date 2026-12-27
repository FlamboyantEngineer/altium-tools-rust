//! Checks the schematic readers against the sample files.

mod source;

use ecad_model::geometry::mil;
use ecad_model::schematic::{LabelKind, LabelShape};

fn sheet() -> ecad_model::schematic::Sheet {
    let bytes = std::fs::read("tests/samples/simple.SchDoc").unwrap();
    let d = altium_tools::read_schdoc("simple.SchDoc", &bytes).unwrap();
    d.schematic.unwrap().sheets.remove(0)
}

#[test]
fn schdoc_counts() {
    let s = sheet();
    assert_eq!(s.name, "simple");
    assert_eq!(s.symbols.len(), 3);
    assert_eq!(s.symbols.iter().map(|s| s.pins.len()).sum::<usize>(), 9);
    assert_eq!(s.wires.len(), 9);
    assert_eq!(s.buses.len(), 1);
    // AS6-7: the bus carries the same width code as the wires but is drawn thicker.
    assert!(
        s.buses[0].stroke.width > s.wires[0].stroke.width,
        "{:?} {:?}",
        s.buses[0].stroke,
        s.wires[0].stroke
    );
    assert_eq!(s.sheet_symbols.len(), 1);
    assert_eq!(s.images.len(), 1);
}

#[test]
fn schdoc_symbols() {
    let s = sheet();
    let gate = s
        .symbols
        .iter()
        .find(|s| s.lib_id.starts_with("Gate"))
        .unwrap();
    assert_eq!(gate.designator, "U?");
    // Pin A sits at (510, 460) pointing left with length 10: it connects at (500, 460).
    let a = gate.pins.iter().find(|p| p.name == "A").unwrap();
    assert_eq!(a.number, "1");
    assert_eq!((a.position.x, a.position.y), (mil(5000.0), mil(4600.0)));
    assert_eq!(a.body_end().x, mil(5100.0));
    let r = s
        .symbols
        .iter()
        .find(|s| s.lib_id.starts_with("Resistor"))
        .unwrap();
    assert_eq!(r.footprint.as_deref(), Some("R0603L"));
}

#[test]
fn schdoc_ports_and_power() {
    let s = sheet();
    let label = |name: &str| s.labels.iter().find(|l| l.text.text == name).unwrap();
    let gnd = label("GND");
    assert_eq!(
        (gnd.kind, gnd.shape),
        (LabelKind::Power, LabelShape::Ground)
    );
    let out = label("OUT");
    assert_eq!(
        (out.kind, out.shape),
        (LabelKind::Global, LabelShape::Output)
    );
    assert_eq!(out.length, Some(mil(600.0)));
    // IN1 is wired at its right end, so it extends left from there.
    let in1 = s
        .labels
        .iter()
        .find(|l| l.text.text == "IN1" && l.kind == LabelKind::Global)
        .unwrap();
    assert_eq!(in1.text.position.x, mil(3900.0));
    assert!((in1.text.rotation - 180.0).abs() < 1e-9);
    let entries: Vec<&str> = s.sheet_symbols[0]
        .pins
        .iter()
        .map(|p| p.text.text.as_str())
        .collect();
    assert_eq!(entries, ["IN1", "OUT1", "INOUT1"]);
    assert_eq!(s.sheet_symbols[0].file_name, "Foobar.SchDoc");
}

#[test]
fn schlib_symbols() {
    let bytes = std::fs::read("tests/samples/simple.SchLib").unwrap();
    let d = altium_tools::read_schlib("simple.SchLib", &bytes).unwrap();
    assert_eq!(d.symbols.len(), 10);
    let pos = d.symbols.iter().find(|s| s.lib_id == "Position").unwrap();
    assert_eq!(pos.pins.len(), 27);
    let first = pos.pins.iter().find(|p| p.number == "1").unwrap();
    // Binary pin: body end at (-10, 0), length 10, pointing right.
    assert_eq!(first.body_end().x, mil(-100.0));
    // AS6-9: the binary pin's colour is kept; this library's pins are black.
    assert_eq!(first.color, Some(ecad_model::geometry::Color::rgb(0, 0, 0)));
}

#[test]
fn project_reads_the_same_from_memory() {
    let dir = std::path::Path::new("tests/samples");
    let bytes = std::fs::read(dir.join("simple-proj.PrjPcb")).unwrap();
    let mut asked = Vec::new();
    let from_memory = source::read_project("simple-proj.PrjPcb", &bytes, |rel| {
        asked.push(rel.to_owned());
        std::fs::read(dir.join(rel)).map_err(|e| e.to_string())
    });
    let from_disk = altium_tools::read_project(&dir.join("simple-proj.PrjPcb")).unwrap();
    assert!(asked.iter().all(|p| !p.contains('\\')));
    assert_eq!(from_memory.board.is_some(), from_disk.board.is_some());
    assert_eq!(
        from_memory.schematic.as_ref().map(|s| s.sheets.len()),
        from_disk.schematic.as_ref().map(|s| s.sheets.len())
    );
}

#[test]
fn schlib_pin_fractions_place_off_grid_pins() {
    let bytes = std::fs::read("tests/samples/simple.SchLib").unwrap();
    let d = altium_tools::read_schlib("simple.SchLib", &bytes).unwrap();
    let sym = d
        .symbols
        .iter()
        .find(|s| s.lib_id == "CombinedPins")
        .unwrap();
    let pin = sym
        .pins
        .iter()
        .find(|p| p.name == "Pin (1005,200)")
        .unwrap();
    let end = pin.body_end();
    assert_eq!((end.x, end.y), (mil(1005.0), mil(200.0)));
}

#[test]
fn schematic_sources_name_their_format_version() {
    let bytes = std::fs::read("tests/samples/simple.SchDoc").unwrap();
    let d = altium_tools::read_schdoc("simple.SchDoc", &bytes).unwrap();
    assert_eq!(d.source.version.as_deref(), Some("5.0"));
    let bytes = std::fs::read("tests/samples/simple.SchLib").unwrap();
    let d = altium_tools::read_schlib("simple.SchLib", &bytes).unwrap();
    assert_eq!(d.source.version.as_deref(), Some("5.0"));
}
