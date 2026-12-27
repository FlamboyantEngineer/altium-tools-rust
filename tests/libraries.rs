//! Writing symbol libraries, and adding to libraries that Altium saved.

use altium_tools::library::{LibraryError, put_footprint, put_symbol};
use altium_tools::pcb::read_pcblib;
use altium_tools::sch::read_schlib;
use altium_tools::write::{self, LibraryOptions, SymbolLibraryOptions, pcblib, schlib};
use ecad_model::board::{Board, Component, Model3d, ModelFormat, ModelSource, Pad};
use ecad_model::geometry::{Fill, Point, Shape, Size, Stroke};
use ecad_model::schematic::{
    Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, SimModel, SimNode, UnitBody,
};

fn sample(path: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/samples/{path}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn pin(number: &str, name: &str, x: f64, y: f64, direction: f64) -> Pin {
    Pin {
        number: number.into(),
        name: name.into(),
        position: Point::from_mm(x, y),
        direction,
        length: 5_080_000,
        electrical: PinElectrical::OpenCollector,
        decoration: PinDecoration::Inverted,
        show_name: true,
        show_number: true,
        ..Pin::default()
    }
}

fn symbol(name: &str) -> SchSymbol {
    let body = SchGraphic {
        shape: Shape::Rect {
            min: Point::from_mm(-10.16, -7.62),
            max: Point::from_mm(10.16, 7.62),
            corner_radius: 0,
        },
        stroke: Stroke {
            width: 254_000,
            ..Stroke::default()
        },
        fill: Fill::Background,
    };
    SchSymbol {
        designator: "U".into(),
        value: "10 µF Ω".into(),
        lib_id: name.into(),
        footprint: Some("Parts:QFN-24".into()),
        unit: 1,
        unit_count: 2,
        graphics: vec![body.clone()],
        pins: vec![
            pin("1", "~{FLT}", -15.24, 2.54, 0.0),
            pin("2", "OUT", 15.24, 0.0, 180.0),
            pin("3", "VDD", 0.0, 12.7, 270.0),
            pin("4", "GND", 0.0, -12.7, 90.0),
        ],
        other_units: vec![UnitBody {
            unit: 2,
            graphics: vec![body],
            pins: vec![pin("5", "EN", -15.24, 0.0, 0.0)],
        }],
        properties: [
            ("Description".to_owned(), "A part".to_owned()),
            ("MPN".to_owned(), "X-1".to_owned()),
        ]
        .into(),
        ..SchSymbol::default()
    }
}

fn check(read: &SchSymbol, wrote: &SchSymbol) {
    assert_eq!(read.lib_id, wrote.lib_id);
    assert_eq!(read.value, wrote.value);
    assert_eq!(read.footprint.as_deref(), Some("QFN-24"));
    assert_eq!(read.properties["MPN"], "X-1");
    assert_eq!(read.unit_count, 2);
    assert_eq!(read.pins.len(), wrote.pins.len());
    for (a, b) in read.pins.iter().zip(&wrote.pins) {
        assert_eq!(
            (&a.number, a.position, a.length),
            (&b.number, b.position, b.length)
        );
        assert!((a.direction - b.direction).abs() < 1e-9, "{}", a.number);
        assert_eq!((a.electrical, a.decoration), (b.electrical, b.decoration));
        assert!(a.show_name && a.show_number && !a.hidden);
    }
    assert_eq!(read.pins[0].name, "~{FLT}");
    assert_eq!(read.graphics[0].shape, wrote.graphics[0].shape);
    assert_eq!(read.other_units[0].pins[0].name, "EN");
}

#[test]
fn a_written_symbol_library_reads_back() {
    let long = symbol("A symbol name longer than thirty-one characters");
    let slash = symbol("LM358/NOPB");
    let written = schlib(
        &[long.clone(), slash.clone()],
        &SymbolLibraryOptions::default(),
    );
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let d = read_schlib("t.SchLib", &written.bytes).unwrap();
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    assert_eq!(d.symbols.len(), 2);
    for s in [&long, &slash] {
        check(d.symbols.iter().find(|r| r.lib_id == s.lib_id).unwrap(), s);
    }
}

#[test]
fn literal_pipes_in_symbol_values_have_both_native_spellings() {
    let mut part = symbol("FILTER");
    part.properties.insert("MPN".into(), "A|B".into());
    part.value = "A | B=1".into();
    let written = schlib(&[part], &SymbolLibraryOptions::default());
    assert_eq!(written.diagnostics, []);
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(&written.bytes)).unwrap();
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut cf.open_stream("/FILTER/Data").unwrap(), &mut data).unwrap();
    let native = b"|%UTF8%Text=A\xc2\xa6B|||Text=A\x8eB|Name=MPN";
    assert!(data.windows(native.len()).any(|w| w == native));
    let back = read_schlib("", &written.bytes).unwrap();
    assert_eq!(back.symbols[0].properties["MPN"], "A|B");
    assert_eq!(back.symbols[0].value, "A | B=1");
}

#[test]
fn writes_a_simulation_model_beside_the_footprint() {
    let node = |name: &str, pin: Option<&str>| SimNode {
        name: name.into(),
        pin: pin.map(Into::into),
    };
    let mut s = symbol("AMP1");
    s.simulation = Some(SimModel {
        name: "AMP".into(),
        kind: "SUBCKT".into(),
        nodes: vec![
            node("in", Some("5")),
            node("temp", None),
            node("out", Some("2")),
        ],
        params: vec![("GAIN".into(), "10k".into())],
        ..SimModel::default()
    });
    let bytes = schlib(std::slice::from_ref(&s), &SymbolLibraryOptions::default()).bytes;
    // Neither the model nor its parameters are taken for the footprint or part parameters.
    let read = read_schlib("a.SchLib", &bytes).unwrap();
    check(&read.symbols[0], &s);
    assert!(!read.symbols[0].properties.contains_key("GAIN"));

    let mut file = cfb::CompoundFile::open(std::io::Cursor::new(&bytes)).unwrap();
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut file.open_stream("/AMP1/Data").unwrap(), &mut data).unwrap();
    let has = |part: &[u8]| data.windows(part.len()).any(|w| w == part);
    assert!(has(b"|ModelName=AMP|ModelType=SIM|IsCurrent=T"));
    assert!(has(b"|DesIntf=5|DesImpCount=1|DesImp0=1"));
    assert!(has(b"|DesIntf=2|DesImpCount=1|DesImp0=3"));
    // Bars inside the netlist template are saved the way Altium does.
    assert!(has(
        b"|Text=@DESIGNATOR %1 %2 %3 @MODEL #\x8ePARAMS:\x8e ?GAIN\x8eGAIN=@GAIN\x8e|Name=Netlist"
    ));
}

#[test]
fn a_hidden_pin_under_another_stays_connected() {
    let mut s = symbol("STACK");
    let under = |number: &str, x: f64| Pin {
        hidden: true,
        ..pin(number, "OUT", x, 0.0, 180.0)
    };
    s.pins.extend([under("6", 15.24), under("7", 17.78)]);
    let written = schlib(&[s], &SymbolLibraryOptions::default());
    let d = read_schlib("t.SchLib", &written.bytes).unwrap();
    let read = |n: &str| d.symbols[0].pins.iter().find(|p| p.number == n).unwrap();
    let joined = read("6");
    assert!(!joined.hidden && !joined.show_name && !joined.show_number);
    assert_eq!(
        (joined.position, joined.name.as_str()),
        (read("2").position, "OUT")
    );
    assert!(read("7").hidden, "a hidden pin of its own");
}

#[test]
fn adds_a_symbol_to_a_library_saved_by_altium() {
    let old = sample("simple.SchLib");
    let before = read_schlib("a", &old).unwrap();
    let new = symbol("NEW");
    let written = put_symbol(Some(&old), &new, false).unwrap();
    let after = read_schlib("a", &written.bytes).unwrap();
    assert_eq!(after.symbols.len(), before.symbols.len() + 1);
    for s in &before.symbols {
        assert!(after.symbols.contains(s), "{} changed", s.lib_id);
    }
    check(
        after.symbols.iter().find(|s| s.lib_id == "NEW").unwrap(),
        &new,
    );
    assert_eq!(
        put_symbol(Some(&written.bytes), &new, false).unwrap_err(),
        LibraryError::Exists("NEW".into())
    );
    let mut changed = new;
    changed.properties.insert("MPN".into(), "X-2".into());
    let again = put_symbol(Some(&written.bytes), &changed, true).unwrap();
    let again = read_schlib("a", &again.bytes).unwrap();
    assert_eq!(again.symbols.len(), after.symbols.len());
    let read = again.symbols.iter().find(|s| s.lib_id == "NEW").unwrap();
    assert_eq!(read.properties["MPN"], "X-2");
}

fn footprint(name: &str, model: &str) -> Board {
    let mut b = Board::default();
    b.components.push(Component {
        footprint: name.into(),
        models: vec![Model3d {
            source: ModelSource::Embedded {
                name: format!("{name}.step"),
                data: model.as_bytes().to_vec().into(),
            },
            format: ModelFormat::Step,
            ..Model3d::from_path("")
        }],
        ..Component::default()
    });
    b.pads.push(Pad {
        component: Some(0),
        number: "1".into(),
        size: Size {
            width: 1_000_000,
            height: 500_000,
        },
        copper: Some(ecad_model::layer::LayerSpan {
            from: ecad_model::layer::Layer::TOP_COPPER,
            to: ecad_model::layer::Layer::TOP_COPPER,
        }),
        ..Pad::default()
    });
    b
}

/// Names and embedded model bytes of every footprint.
fn models(bytes: &[u8]) -> Vec<(String, Vec<Vec<u8>>)> {
    let d = read_pcblib("t.PcbLib", bytes).unwrap();
    let mut out: Vec<_> = d
        .footprints
        .iter()
        .map(|f| {
            let c = &f.components[0];
            let data = c.models.iter().filter_map(|m| match &m.source {
                ModelSource::Embedded { data, .. } => Some(data.to_vec()),
                _ => None,
            });
            (c.footprint.clone(), data.collect())
        })
        .collect();
    out.sort();
    out
}

#[test]
fn adds_and_replaces_a_footprint_with_its_model() {
    let old = sample("Simple.PcbLib");
    let before = models(&old);
    assert!(before.iter().any(|(_, m)| !m.is_empty()));
    let long = "A footprint name longer than thirty-one characters";
    let one = put_footprint(
        Some(&old),
        &footprint(long, "first"),
        &LibraryOptions::default(),
        false,
    )
    .unwrap();
    let after = models(&one.bytes);
    assert_eq!(after.len(), before.len() + 1);
    for f in &before {
        assert!(after.contains(f), "{} changed", f.0);
    }
    assert!(after.contains(&(long.to_owned(), vec![b"first".to_vec()])));
    let taken = put_footprint(
        Some(&one.bytes),
        &footprint(long, "x"),
        &LibraryOptions::default(),
        false,
    )
    .unwrap_err();
    assert_eq!(taken, LibraryError::Exists(long.into()));
    let two = put_footprint(
        Some(&one.bytes),
        &footprint(long, "second"),
        &LibraryOptions::default(),
        true,
    )
    .unwrap();
    let again = models(&two.bytes);
    assert_eq!(again.len(), after.len());
    assert!(again.contains(&(long.to_owned(), vec![b"second".to_vec()])));
    // Replacing the other footprints' models never happens, and the old model is gone.
    for f in &before {
        assert!(again.contains(f), "{} changed", f.0);
    }
    assert!(two.bytes.len() <= one.bytes.len() + 4096);
}

#[test]
fn refuses_libraries_of_the_other_kind() {
    let sch = schlib(&[symbol("A")], &SymbolLibraryOptions::default()).bytes;
    let pcb = pcblib(&[footprint("F", "m")], &LibraryOptions::default()).bytes;
    assert!(matches!(
        put_symbol(Some(&pcb), &symbol("A"), false),
        Err(LibraryError::WrongFile { .. })
    ));
    assert!(matches!(
        put_footprint(
            Some(&sch),
            &footprint("F", "m"),
            &LibraryOptions::default(),
            false
        ),
        Err(LibraryError::WrongFile { .. })
    ));
    assert!(put_symbol(Some(b"text"), &symbol("A"), false).is_err());
    assert_eq!(write::symbol_name(&symbol("Lib:A")), "A");
}
