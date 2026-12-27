//! Regressions from saved Altium Designer project and library records.

mod source;

use altium_tools::{read_schdoc, read_schlib};
use ecad_model::geometry::{FontFamily, Point, Shape, mil};

#[test]
fn annotation_uses_the_whole_instance_uid_path() {
    let manifest = b"[Document1]\nDocumentPath=Top.SchDoc\n\
        [Document2]\nDocumentPath=Child.SchDoc\n\
        [Document3]\nDocumentPath=Design.Annotation\n";
    let top = b"|HEADER=Version 5.0\n\
        |RECORD=31\n\
        |RECORD=15|UNIQUEID=A|NAME=Left|FILENAME=Child.SchDoc\n\
        |RECORD=15|UNIQUEID=B|NAME=Right|FILENAME=Child.SchDoc\n";
    let child = b"|HEADER=Version 5.0\n\
        |RECORD=31\n|RECORD=1|UNIQUEID=PART|LIBREFERENCE=Resistor\n\
        |RECORD=34|OWNERINDEX=1|TEXT=R1\n";
    // AD23 Bluetooth Sentinel's annotation pairs physical names with hierarchical IDs.
    let annotation = b"\xef\xbb\xbf[DesignatorManager]\r\n\
        LogicalDesignator0=R1\r\nUniqueID0=\\A\\PART\r\nPhysicalDesignator0=R9\r\n\
        ChannelName0=Left2\r\nUniqueID2=\\Other\\PART\r\nPhysicalDesignator2=R10\r\n\
        [SheetNumberManager]\r\nUniqueID3=\\B\\PART\r\nPhysicalDesignator3=R11\r\n";
    let design = source::read_project("Design.PrjPcb", manifest, |file| {
        Ok(match file {
            "Top.SchDoc" => top.as_slice(),
            "Child.SchDoc" => child.as_slice(),
            "Design.Annotation" => annotation.as_slice(),
            _ => return Err("missing".to_owned()),
        }
        .to_vec())
    });
    let schematic = design.schematic.unwrap();
    let symbol = &schematic.sheets[1].symbols[0];
    assert_eq!(symbol.designator, "R1");
    assert_eq!(symbol.designator_in("/A"), "R9");
    assert_eq!(symbol.designator_in("/B"), "R1_Right");
    assert_eq!(schematic.instances[1].name, "Left2");
    assert_eq!(schematic.instances[2].name, "Right");
    assert_eq!(schematic.sheets[0].sheet_symbols[0].name, "Left");
}

#[test]
fn pin_text_data_sets_name_and_number_sizes_independently() {
    let lib = read_schlib(
        "Simple.SchLib",
        &std::fs::read("tests/samples/simple.SchLib").unwrap(),
    )
    .unwrap();
    let pins = &lib
        .symbols
        .iter()
        .find(|s| s.lib_id == "PinOverrides")
        .unwrap()
        .pins;
    // The saved symbol labels its own overrides. The font table has 9 pt Calibri and Arial.
    assert_eq!(pins[0].name, "Calibri");
    assert_eq!(
        pins[0].name_size,
        mil(81.0 * FontFamily::from_name("Calibri").cap_ratio())
    );
    assert_eq!(pins[0].number_size, pins[3].name_size);
    assert_eq!(pins[3].number_size, pins[0].name_size);
    assert_eq!(pins[2].name, "500 gap");
    assert_eq!(pins[2].name_offset, mil(500.0));
    assert_eq!(pins[5].name_offset, mil(50.0));
}

#[test]
fn ieee_mirror_field_reflects_the_mark_about_its_anchor() {
    // The AD23 SpiritLevel example stores MIRROR on the IEEE record.
    let doc = read_schdoc("Test.SchDoc", b"|HEADER=Version 5.0\n\
        |RECORD=31\n|RECORD=1|ISMIRRORED=T|LIBREFERENCE=Buffer\n\
        |RECORD=3|OWNERINDEX=1|OWNERPARTID=1|SYMBOL=11|LOCATION.X=50|LOCATION.Y=40|SCALEFACTOR=10|MIRROR=T\n").unwrap();
    let schematic = doc.schematic.unwrap();
    let Shape::Polyline { points } = &schematic.sheets[0].symbols[0].graphics[0].shape else {
        panic!("expected high-current triangle");
    };
    assert_eq!(points[1], Point::new(mil(400.0), mil(450.0)));
}

#[test]
fn annotation_can_follow_a_replaced_sheet_uid_on_a_unique_channel() {
    let design = source::read_project(
        "Design.PrjPcb",
        b"[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Child.SchDoc\n[Document3]\nDocumentPath=Map.Annotation\n",
        |p| Ok(match p {
            "Top.SchDoc" => "|HEADER=Test\n|RECORD=15|UNIQUEID=NEW|NAME=Unit|FILENAME=Child.SchDoc\n",
            "Child.SchDoc" => "|HEADER=Test\n|RECORD=1|UNIQUEID=PART|LIBREFERENCE=U\n|RECORD=34|OWNERINDEX=0|TEXT=U1\n",
            "Map.Annotation" => "[DesignatorManager]\nLogicalDesignator0=U1\nDocumentName0=Child.SchDoc\nChannelName0=Unit\nUniqueID0=\\OLD\\PART\nPhysicalDesignator0=U4\n",
            _ => return Err("missing".to_owned()),
        }.as_bytes().to_vec()),
    );
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets[1].symbols[0].designator_in("/NEW"), "U4");
}

#[test]
#[ignore = "requires the Altium Designer 23 Examples directory in ALTIUM_EXAMPLES"]
fn bluetooth_sentinel_designators_match_the_placed_board() {
    let root = std::path::PathBuf::from(std::env::var_os("ALTIUM_EXAMPLES").unwrap());
    let design =
        altium_tools::read_project(&root.join("Bluetooth Sentinel/Bluetooth_Sentinel.PrjPcb"))
            .unwrap();
    let schematic = design.schematic.unwrap();
    let mut parts = std::collections::BTreeSet::new();
    let mut leds = std::collections::BTreeSet::new();
    for instance in &schematic.instances {
        if instance.name.starts_with("Red_LED") {
            leds.insert(instance.name.as_str());
        }
        for symbol in &schematic.sheets[instance.sheet].symbols {
            parts.insert(symbol.designator_in(&instance.path));
        }
    }
    let board = design.board.unwrap();
    let matched = board
        .components
        .iter()
        .filter(|c| parts.contains(c.designator.as_str()))
        .map(|c| &c.designator)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(matched.len(), 72);
    assert_eq!(leds.len(), 6);
}

#[test]
#[ignore = "requires the Altium Designer 23 Examples directory in ALTIUM_EXAMPLES"]
fn mini_pc_scope_and_directives_use_the_saved_sheet_hierarchy() {
    use ecad_model::schematic::LabelKind::{Directive, Global, Hierarchical, Local, Power};
    let root = std::path::PathBuf::from(std::env::var_os("ALTIUM_EXAMPLES").unwrap())
        .join("Mini PC/Mini PC - Motherboard");
    let mut manifest = std::fs::read(root.join("MiniPC.PrjPcb")).unwrap();
    // AD23 ships this project as hierarchical. Switch only that one byte in memory
    // and keep both real sheets unchanged across the other three modes.
    let key = b"HierarchyMode=2";
    let index = manifest.windows(key.len()).position(|w| w == key).unwrap() + key.len() - 1;
    for (mode, port, net, power) in [
        (b'2', Hierarchical, Local, Power),
        (b'1', Global, Local, Power),
        (b'3', Global, Global, Power),
        (b'4', Hierarchical, Local, Local),
    ] {
        manifest[index] = mode;
        let design = source::read_project("MiniPC.PrjPcb", &manifest, |p| match p {
            "Arria10.SchDoc" | "2XSFP_Arria10.SchDoc" => {
                std::fs::read(root.join(p)).map_err(|e| e.to_string())
            }
            _ => Err("outside test subtree".to_owned()),
        });
        let schematic = design.schematic.unwrap();
        assert_eq!(schematic.instances.len(), 2);
        let labels = &schematic.sheets[1].labels;
        for (name, kind) in [("SFP_PORT_A", port), ("SFPA_RX_P", net), ("GND", power)] {
            assert!(
                labels.iter().any(|l| l.text.text == name && l.kind == kind),
                "{mode}: {name}"
            );
        }
        let flags = labels.iter().filter(|l| {
            l.kind == Directive
                && l.parameters
                    .get("DifferentialPair")
                    .is_some_and(|v| v == "True")
        });
        assert_eq!(flags.count(), 18);
    }
}

#[test]
#[ignore = "requires the Altium Designer 23 Examples directory in ALTIUM_EXAMPLES"]
fn spirit_level_saved_ieee_symbol_is_mirrored() {
    let root = std::path::PathBuf::from(std::env::var_os("ALTIUM_EXAMPLES").unwrap());
    let data = std::fs::read(root.join("SpiritLevel-SL1/SL_Config_2E.SchDoc")).unwrap();
    let doc = read_schdoc("SL_Config_2E.SchDoc", &data).unwrap();
    let schematic = doc.schematic.unwrap();
    let mut graphics = schematic.sheets[0].symbols.iter().flat_map(|s| &s.graphics);
    assert!(
        graphics.any(|g| matches!(&g.shape, Shape::Polyline { points }
            if points.get(1) == Some(&Point::new(mil(2920.0), mil(3710.0)))
        ))
    );
}

#[test]
fn stale_entry_type_needs_a_confirmed_child_harness_definition() {
    let manifest = b"[Document1]\nDocumentPath=Top.SchDoc\n\
        [Document2]\nDocumentPath=Child.SchDoc\n[Document3]\nDocumentPath=Bus.Harness\n";
    let top = b"|HEADER=Version 5.0\n|RECORD=31\n\
        |RECORD=15|UNIQUEID=A|NAME=Child|FILENAME=Child.SchDoc|XSIZE=80|YSIZE=90\n\
        |RECORD=16|OWNERINDEX=1|NAME=Link|DISTANCEFROMTOP=2|HARNESSTYPE=Old\n";
    let child = b"|HEADER=Version 5.0\n|RECORD=31\n\
        |RECORD=18|NAME=Link|LOCATION.X=80|LOCATION.Y=490|WIDTH=60|HEIGHT=10|HARNESSTYPE=New\n\
        |HEADER=Version 5.0\n\
        |RECORD=218|LOCATIONCOUNT=2|X1=140|Y1=490|X2=340|Y2=490\n\
        |RECORD=215|LOCATION.X=340|LOCATION.Y=540|XSIZE=60|YSIZE=100|PRIMARYCONNECTIONPOSITION=50\n\
        |RECORD=216|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=1|NAME=Clock|SIDE=1|DISTANCEFROMTOP=1\n\
        |RECORD=216|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=1|NAME=Data|SIDE=1|DISTANCEFROMTOP=2\n\
        |RECORD=217|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=1|TEXT=New\n";
    let read = |declaration: &str| {
        let design = source::read_project("Demo.PrjPcb", manifest, |file| {
            Ok(match file {
                "Top.SchDoc" => top.as_slice(),
                "Child.SchDoc" => child.as_slice(),
                "Bus.Harness" => declaration.as_bytes(),
                _ => return Err("unknown".to_owned()),
            }
            .to_vec())
        });
        let s = design.schematic.unwrap();
        assert_eq!(s.sheets[1].harness_connectors[0].entries.len(), 2);
        let pin = &s.sheets[0].sheet_symbols[0].pins[0];
        if pin.harness_type() == Some("New") {
            assert_eq!(pin.parameters["SourceHarnessType"], "Old");
            assert!(
                design
                    .diagnostics
                    .iter()
                    .any(|d| d.code == "altium.project.harness-type")
            );
        }
        s.sheets[0].sheet_symbols[0].pins[0]
            .harness_type()
            .unwrap()
            .to_owned()
    };
    assert_eq!(read("New=Clock,Data\r\n"), "New");
    assert_eq!(read("New=data, CLOCK\nNEW=Clock,Data\n"), "New");
    for other in [
        "",
        "New=Clock",
        "New=Clock,Data\nOld=X,Y",
        "New=Clock,Data\nNew=A,B",
    ] {
        assert_eq!(read(other), "Old", "{other}");
    }
}
