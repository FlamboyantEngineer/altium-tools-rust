//! Schematic record semantics on synthetic documents: ownership, defaults, bounds and
//! diagnostics.

mod fixture;
mod source;

use std::io::{Cursor, Write};

use ecad_model::Design;
use ecad_model::geometry::{Point, mil};
use ecad_model::schematic::{LabelKind, SchAreaKind, Sheet};

/// A binary schematic with these `FileHeader` and `Additional` records (after their headers).
fn schdoc(main: &[&str], extra: &[&str]) -> Vec<u8> {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (name, rows) in [("FileHeader", main), ("Additional", extra)] {
        let mut stream = file.create_stream(name).unwrap();
        let header = "|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0";
        for record in std::iter::once(header).chain(rows.iter().copied()) {
            stream
                .write_all(&u32::try_from(record.len() + 1).unwrap().to_le_bytes())
                .unwrap();
            stream.write_all(record.as_bytes()).unwrap();
            stream.write_all(&[0]).unwrap();
        }
    }
    file.into_inner().into_inner()
}

fn design(main: &[&str]) -> Design {
    altium_tools::read_schdoc("test.SchDoc", &schdoc(main, &[])).unwrap()
}

fn sheet(main: &[&str]) -> Sheet {
    design(main).schematic.unwrap().sheets.remove(0)
}

/// A point in schematic units of 10 mil.
fn at(x: f64, y: f64) -> Point {
    Point::new(mil(x * 10.0), mil(y * 10.0))
}

const PAPER: &str = "|RECORD=31|FONTIDCOUNT=1|FONTNAME1=Times New Roman|SIZE1=10";

#[test]
fn hidden_net_is_a_parameter_of_one_pin() {
    // In AD23 the pin's Connect To field becomes a separate, pin-owned parameter.
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=TestPower",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=-1|ELECTRICAL=7|PINCONGLOMERATE=28|NAME=VCC|DESIGNATOR=1",
        "|RECORD=41|OWNERINDEX=2|TEXT=ALTERNATE_SUPPLY|NAME=HiddenNetName",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=-1|ELECTRICAL=7|PINCONGLOMERATE=28|NAME=GND|DESIGNATOR=2",
        "|RECORD=41|OWNERINDEX=4|TEXT=XYZ|NAME=PinUniqueId",
        "|RECORD=41|OWNERINDEX=1|TEXT=OTHER|NAME=HiddenNetName",
    ]);
    let symbol = &s.symbols[0];
    assert!(symbol.pins[0].hidden);
    assert_eq!(symbol.pins[0].name, "VCC");
    assert_eq!(
        symbol.pins[0].hidden_net.as_deref(),
        Some("ALTERNATE_SUPPLY")
    );
    assert_eq!(symbol.pins[1].hidden_net, None);
    assert_eq!(symbol.properties["HiddenNetName"], "OTHER");
}

#[test]
fn only_the_selected_pcb_implementation_maps_pins_to_pads() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=Device",
        "|RECORD=44|OWNERINDEX=1",
        "|RECORD=45|OWNERINDEX=2|MODELTYPE=PCBLIB|MODELNAME=Old",
        "|RECORD=46|OWNERINDEX=3",
        "|RECORD=47|OWNERINDEX=4|DESINTF=1|DESIMPCOUNT=1|DESIMP0=old",
        "|RECORD=45|OWNERINDEX=2|MODELTYPE=PCBLIB|MODELNAME=Active|ISCURRENT=T",
        "|RECORD=46|OWNERINDEX=6",
        "|RECORD=47|OWNERINDEX=7|DESINTF=1|DESIMPCOUNT=2|DESIMP0=5|DESIMP1=7",
        "|RECORD=47|OWNERINDEX=7|DESINTF=2|DESIMPCOUNT=2|DESIMP0=8",
        "|RECORD=47|OWNERINDEX=7|DESINTF=3|DESIMPCOUNT=999999999|DESIMP0=9",
        "|RECORD=45|OWNERINDEX=2|MODELTYPE=SIM|MODELNAME=Spice|ISCURRENT=T",
        "|RECORD=46|OWNERINDEX=11",
        "|RECORD=47|OWNERINDEX=12|DESINTF=1|DESIMPCOUNT=1|DESIMP0=sim",
        "|RECORD=2|OWNERINDEX=1|DESIGNATOR=1",
        "|RECORD=2|OWNERINDEX=1|DESIGNATOR=2",
        "|RECORD=2|OWNERINDEX=1|DESIGNATOR=3",
    ]);
    let device = &s.symbols[0];
    assert_eq!(device.footprint.as_deref(), Some("Active"));
    assert_eq!(device.pins[0].number, "1");
    assert_eq!(device.pins[0].pad_numbers(), ["5", "7"]);
    assert_eq!(device.pins[1].pad_numbers(), ["2"]);
    assert_eq!(device.pins[2].pad_numbers(), ["3"]);
}

/// AT-SCH-3.5
#[test]
fn a_part_names_the_other_footprints_it_can_have() {
    let model = |name: &str, more: &str| {
        format!("|RECORD=45|OWNERINDEX=2|MODELTYPE=PCBLIB|MODELNAME={name}{more}")
    };
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=R",
        "|RECORD=44|OWNERINDEX=1",
        &model("R0603L", ""),
        &model("R0603N", "|ISCURRENT=T"),
        &model("R0603M", ""),
        &model("R0603L", ""),
        &model("*", ""),
        "|RECORD=45|OWNERINDEX=2|MODELTYPE=SIM|MODELNAME=Spice",
    ]);
    assert_eq!(s.symbols[0].footprint.as_deref(), Some("R0603N"));
    assert_eq!(s.symbols[0].alternate_footprints, ["R0603L", "R0603M"]);
}

/// AT-SCH-4.8
#[test]
fn a_pin_says_what_it_does() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U",
        "|RECORD=2|OWNERINDEX=1|DESIGNATOR=1|NAME=RST|DESCRIPTION=Active-low reset",
        "|RECORD=2|OWNERINDEX=1|DESIGNATOR=2|NAME=IO",
    ]);
    let said: Vec<_> = s.symbols[0].pins.iter().map(|p| &*p.description).collect();
    assert_eq!(said, ["Active-low reset", ""]);
}

#[test]
fn only_parameters_owned_by_the_component_are_its_fields() {
    let s = sheet(&[
        PAPER,
        // 1: component, 2: pin, 3: pin parameter, 4: designator, 5: comment parameter.
        "|RECORD=1|LIBREFERENCE=CAP|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1|UNIQUEID=AAAA",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=100|LOCATION.Y=100|PINLENGTH=10|NAME=1|DESIGNATOR=1",
        "|RECORD=41|OWNERINDEX=2|NAME=PinUniqueId|TEXT=XYZ",
        "|RECORD=34|OWNERINDEX=1|OWNERPARTID=-1|LOCATION.X=110|LOCATION.Y=110|TEXT=C10P|NAME=Designator",
        "|RECORD=41|OWNERINDEX=1|OWNERPARTID=-1|LOCATION.X=110|LOCATION.Y=90|TEXT=10uF|NAME=Comment",
        // 6: implementation list, 7: footprint, 8: map definer list, 9: impl params, 10: its parameter.
        "|RECORD=44|OWNERINDEX=1",
        "|RECORD=45|OWNERINDEX=6|MODELNAME=CAPC1608N|MODELTYPE=PCBLIB|ISCURRENT=T",
        "|RECORD=46|OWNERINDEX=7",
        "|RECORD=48|OWNERINDEX=7",
        "|RECORD=41|OWNERINDEX=9|NAME=Value|TEXT=100pF",
        // 11: simulation model with its own parameter.
        "|RECORD=45|OWNERINDEX=6|MODELNAME=Capacitor|MODELTYPE=SIM",
        "|RECORD=48|OWNERINDEX=11",
        "|RECORD=41|OWNERINDEX=12|NAME=Spice Prefix|TEXT=C",
    ]);
    assert_eq!(s.symbols.len(), 1);
    let c = &s.symbols[0];
    assert_eq!(c.designator, "C10P");
    assert_eq!(c.value, "10uF");
    assert_eq!(c.footprint.as_deref(), Some("CAPC1608N"));
    for key in ["PinUniqueId", "Value", "Spice Prefix"] {
        assert!(!c.properties.contains_key(key), "{key}");
    }
    let names: Vec<&str> = c.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Designator", "Comment"]);
    assert!(c.fields.iter().all(|f| f.text.position != Point::ZERO));
    assert_eq!(c.fields[1].text.position, at(110.0, 90.0));
    assert!(s.texts.is_empty(), "{:?}", s.texts);
}

/// Reads a project whose documents are the given synthetic sheets.
fn project(manifest: &str, docs: &[(&str, Vec<u8>)]) -> Design {
    source::read_project("Test.PrjPcb", manifest.as_bytes(), |rel| {
        docs.iter()
            .find(|(name, _)| *name == rel)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| format!("{rel} missing"))
    })
}

fn manifest(design: &str, docs: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut text = format!("[Design]\n{design}\n");
    for (i, doc) in docs.iter().enumerate() {
        let _ = write!(text, "[Document{}]\nDocumentPath={doc}\n", i + 1);
    }
    text
}

/// A top sheet placing `Channel.SchDoc` three times, each through a sheet entry `Input`, and
/// carrying a port `Top` of its own.
fn channel_top() -> Vec<u8> {
    let mut rows = vec![PAPER.to_owned()];
    for (i, name) in ["CH1", "CH2", "CH3"].iter().enumerate() {
        let owner = rows.len();
        let y = 500 - 100 * i;
        rows.push(format!(
            "|RECORD=15|LOCATION.X=600|LOCATION.Y={y}|XSIZE=100|YSIZE=60|UNIQUEID=SYM{i}"
        ));
        rows.push(format!(
            "|RECORD=16|OWNERINDEX={owner}|NAME=Input|DISTANCEFROMTOP=2|IOTYPE=2"
        ));
        rows.push(format!("|RECORD=32|OWNERINDEX={owner}|TEXT={name}"));
        rows.push(format!("|RECORD=33|OWNERINDEX={owner}|TEXT=Channel.SchDoc"));
    }
    rows.push("|RECORD=18|NAME=Top|LOCATION.X=100|LOCATION.Y=100|WIDTH=40".to_owned());
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    schdoc(&rows, &[])
}

fn channel() -> Vec<u8> {
    schdoc(
        &[
            PAPER,
            "|RECORD=18|NAME=Input|LOCATION.X=200|LOCATION.Y=400|WIDTH=40|IOTYPE=2",
            "|RECORD=25|TEXT=Inner|LOCATION.X=300|LOCATION.Y=400",
            "|RECORD=17|TEXT=GND|LOCATION.X=300|LOCATION.Y=300|STYLE=4",
            "|RECORD=1|LIBREFERENCE=RES|LOCATION.X=330|LOCATION.Y=433|CURRENTPARTID=1|UNIQUEID=RRRR",
            "|RECORD=34|OWNERINDEX=4|LOCATION.X=330|LOCATION.Y=440|TEXT=R1|NAME=Designator",
        ],
        &[],
    )
}

fn label_kinds(sheet: &Sheet) -> Vec<(String, LabelKind)> {
    sheet
        .labels
        .iter()
        .map(|l| (l.text.text.clone(), l.kind))
        .collect()
}

fn kinds(list: &[(&str, LabelKind)]) -> Vec<(String, LabelKind)> {
    list.iter().map(|(n, k)| ((*n).to_owned(), *k)).collect()
}

#[test]
fn sheet_entries_make_child_ports_hierarchical() {
    let docs = [("Top.SchDoc", channel_top()), ("Channel.SchDoc", channel())];
    let d = project(
        &manifest("HierarchyMode=0", &["Top.SchDoc", "Channel.SchDoc"]),
        &docs,
    );
    let sch = d.schematic.unwrap();
    assert_eq!(sch.instances.len(), 4);
    // The top sheet's own port has no parent to reach: it stays global.
    assert_eq!(
        label_kinds(&sch.sheets[0]),
        kinds(&[("Top", LabelKind::Global)])
    );
    assert_eq!(
        label_kinds(&sch.sheets[1]),
        kinds(&[
            ("Inner", LabelKind::Local),
            ("GND", LabelKind::Power),
            ("Input", LabelKind::Hierarchical),
        ])
    );
    let pins: Vec<&str> = sch.sheets[0]
        .sheet_symbols
        .iter()
        .flat_map(|s| s.pins.iter().map(|p| p.text.text.as_str()))
        .collect();
    assert_eq!(pins, ["Input", "Input", "Input"]);
    assert_eq!(
        sch.sheets[0].sheet_symbols[0].pins[0].kind,
        LabelKind::SheetPin
    );
    // A strict hierarchical project keeps power ports on their sheet too.
    let d = project(
        &manifest("HierarchyMode=4", &["Top.SchDoc", "Channel.SchDoc"]),
        &docs,
    );
    let sch = d.schematic.unwrap();
    assert_eq!(sch.sheets[1].labels[1].kind, LabelKind::Local);
    assert_eq!(sch.sheets[1].labels[2].kind, LabelKind::Hierarchical);
}

#[test]
fn net_label_reach_follows_ports_and_the_explicit_scope() {
    let a = schdoc(
        &[
            PAPER,
            "|RECORD=25|TEXT=LCD_XM|LOCATION.X=100|LOCATION.Y=100",
        ],
        &[],
    );
    let b = schdoc(
        &[
            PAPER,
            "|RECORD=25|TEXT=LCD_XM|LOCATION.X=100|LOCATION.Y=100",
            "|RECORD=17|TEXT=VCC|LOCATION.X=300|LOCATION.Y=300",
        ],
        &[],
    );
    let with_port = schdoc(
        &[
            PAPER,
            "|RECORD=25|TEXT=LCD_XM|LOCATION.X=100|LOCATION.Y=100",
            "|RECORD=18|NAME=P|LOCATION.X=200|LOCATION.Y=200|WIDTH=40",
        ],
        &[],
    );
    let kinds_of = |mode: &str, second: &[u8]| {
        let d = project(
            &manifest(mode, &["A.SchDoc", "B.SchDoc"]),
            &[("A.SchDoc", a.clone()), ("B.SchDoc", second.to_vec())],
        );
        let sch = d.schematic.unwrap();
        sch.sheets.iter().flat_map(label_kinds).collect::<Vec<_>>()
    };
    // No sheet entries and no ports: net labels join across sheets.
    assert_eq!(
        kinds_of("HierarchyMode=0", &b),
        kinds(&[
            ("LCD_XM", LabelKind::Global),
            ("LCD_XM", LabelKind::Global),
            ("VCC", LabelKind::Power),
        ])
    );
    // Ports but no sheet entries: flat, ports global and net labels local.
    assert_eq!(
        kinds_of("", &with_port),
        kinds(&[
            ("LCD_XM", LabelKind::Local),
            ("LCD_XM", LabelKind::Local),
            ("P", LabelKind::Global),
        ])
    );
    // An explicit global scope makes net labels global even with ports.
    assert_eq!(
        kinds_of("HierarchyMode=3", &with_port),
        kinds(&[
            ("LCD_XM", LabelKind::Global),
            ("LCD_XM", LabelKind::Global),
            ("P", LabelKind::Global),
        ])
    );
    // An explicit flat scope keeps net labels local even without ports.
    assert_eq!(
        kinds_of("HierarchyMode=1", &b)[0],
        ("LCD_XM".to_owned(), LabelKind::Local)
    );
    // A single sheet read on its own keeps the per-file kinds.
    let single = altium_tools::read_schdoc("B.SchDoc", &with_port).unwrap();
    assert_eq!(
        label_kinds(&single.schematic.unwrap().sheets[0]),
        kinds(&[("LCD_XM", LabelKind::Local), ("P", LabelKind::Global)])
    );
}

#[test]
fn global_scope_makes_named_net_labels_global() {
    // AS2: under the global scope every named net label is global, so each net keeps the name
    // Altium (and its board) gives it, also when the name is on one sheet only (KiCad's
    // importer would name that one `/ONLY_A`). Blank names and bus groups stay local.
    let a = schdoc(
        &[
            PAPER,
            "|RECORD=25|TEXT=SHARED|LOCATION.X=100|LOCATION.Y=100",
            "|RECORD=25|TEXT=ONLY_A|LOCATION.X=100|LOCATION.Y=200",
            "|RECORD=25|TEXT=VCC|LOCATION.X=100|LOCATION.Y=300",
            "|RECORD=25|TEXT={BUS}|LOCATION.X=100|LOCATION.Y=400",
        ],
        &[],
    );
    let b = schdoc(
        &[
            PAPER,
            "|RECORD=25|TEXT=SHARED|LOCATION.X=100|LOCATION.Y=100",
            "|RECORD=25|TEXT={BUS}|LOCATION.X=100|LOCATION.Y=400",
            "|RECORD=17|TEXT=VCC|LOCATION.X=300|LOCATION.Y=300",
        ],
        &[],
    );
    let d = project(
        &manifest("HierarchyMode=3", &["A.SchDoc", "B.SchDoc"]),
        &[("A.SchDoc", a), ("B.SchDoc", b)],
    );
    let sch = d.schematic.unwrap();
    assert_eq!(
        sch.sheets.iter().flat_map(label_kinds).collect::<Vec<_>>(),
        kinds(&[
            ("SHARED", LabelKind::Global),
            ("ONLY_A", LabelKind::Global),
            ("VCC", LabelKind::Global),
            ("{BUS}", LabelKind::Local),
            ("SHARED", LabelKind::Global),
            ("{BUS}", LabelKind::Local),
            ("VCC", LabelKind::Power),
        ])
    );
}

#[test]
fn strict_hierarchy_keeps_power_ports_on_their_sheet() {
    // AS2 / R17 (Altium project options: "power ports are kept local to each sheet").
    let a = schdoc(
        &[PAPER, "|RECORD=17|TEXT=VCC|LOCATION.X=300|LOCATION.Y=300"],
        &[],
    );
    let d = project(
        &manifest("HierarchyMode=4", &["A.SchDoc"]),
        &[("A.SchDoc", a)],
    );
    let sch = d.schematic.unwrap();
    assert_eq!(
        label_kinds(&sch.sheets[0]),
        kinds(&[("VCC", LabelKind::Local)])
    );
}

#[test]
fn a_repeat_sheet_symbol_creates_one_channel_per_index() {
    // AS5 / CX3 / R17 (Altium "Creating a Multi-channel Design"): Repeat(CH,1,3) makes
    // channels CH1..CH3; Repeat(Input) joins net Input<i> to channel i's port Input, and a
    // plain entry is shared by every channel.
    let top = schdoc(
        &[
            PAPER,
            "|RECORD=15|LOCATION.X=600|LOCATION.Y=500|XSIZE=100|YSIZE=60|UNIQUEID=SYM",
            "|RECORD=16|OWNERINDEX=1|NAME=Repeat(Input)|DISTANCEFROMTOP=2|IOTYPE=2",
            "|RECORD=16|OWNERINDEX=1|NAME=Shared|DISTANCEFROMTOP=4|IOTYPE=2",
            "|RECORD=32|OWNERINDEX=1|TEXT=Repeat(CH, 1, 3)",
            "|RECORD=33|OWNERINDEX=1|TEXT=Channel.SchDoc",
        ],
        &[],
    );
    let d = project(
        &manifest(
            "ChannelDesignatorFormatString=$Component_$RoomName",
            &["Top.SchDoc", "Channel.SchDoc"],
        ),
        &[("Top.SchDoc", top), ("Channel.SchDoc", channel())],
    );
    let sch = d.schematic.unwrap();
    let names: Vec<&str> = sch.sheets[0]
        .sheet_symbols
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["CH1", "CH2", "CH3"]);
    assert_eq!(sch.instances.len(), 4);
    let r1 = &sch.sheets[1].symbols[0];
    let got: Vec<&str> = sch.instances[1..]
        .iter()
        .map(|inst| r1.designator_in(&inst.path))
        .collect();
    assert_eq!(got, ["R1_CH1", "R1_CH2", "R1_CH3"]);
    // Each channel's Repeat entry sits on its own point, named Input<i> there by a hidden
    // local label; the shared entry stays on the original point for all three.
    let hidden: Vec<_> = sch.sheets[0]
        .labels
        .iter()
        .map(|l| {
            (
                l.text.text.as_str(),
                l.kind,
                l.text.visible,
                l.text.position,
            )
        })
        .collect();
    let mut repeat_points = Vec::new();
    for (i, s) in sch.sheets[0].sheet_symbols.iter().enumerate() {
        let input = &s.pins[0];
        assert_eq!(input.text.text, "Input");
        assert_eq!(input.text.visible, i == 0);
        repeat_points.push(input.text.position);
        assert_eq!(
            hidden[i],
            (
                ["Input1", "Input2", "Input3"][i],
                LabelKind::Local,
                false,
                input.text.position
            )
        );
        assert_eq!(
            s.pins[1].text.position,
            sch.sheets[0].sheet_symbols[0].pins[1].text.position
        );
    }
    repeat_points.dedup();
    assert_eq!(repeat_points.len(), 3);
}

#[test]
fn generated_channel_paths_preserve_explicit_ids_and_do_not_overwrite_designators() {
    let top = schdoc(
        &[
            PAPER,
            "|RECORD=15|UNIQUEID=A|NAME=Left|FILENAME=Channel.SchDoc",
            "|RECORD=15|UNIQUEID=A|NAME=Right|FILENAME=Channel.SchDoc",
            "|RECORD=15|UNIQUEID=A-2|NAME=Middle|FILENAME=Channel.SchDoc",
            "|RECORD=15|UNIQUEID=B|NAME=Repeat(CH,1,2)|FILENAME=Channel.SchDoc",
            "|RECORD=15|UNIQUEID=B1|NAME=Saved|FILENAME=Channel.SchDoc",
            "|RECORD=15|UNIQUEID=|NAME=Empty|FILENAME=Channel.SchDoc",
        ],
        &[],
    );
    let d = project(
        &manifest("", &["Top.SchDoc", "Channel.SchDoc"]),
        &[("Top.SchDoc", top), ("Channel.SchDoc", channel())],
    );
    let sch = d.schematic.unwrap();
    let parts = &sch.sheets[1].symbols[0];
    assert_eq!(parts.instance_designators.len(), 7);
    for (path, name) in [
        ("/A", "R1_Left"),
        ("/A-2", "R1_Middle"),
        ("/B1", "R1_Saved"),
        ("/Empty", "R1_Empty"),
    ] {
        assert_eq!(parts.designator_in(path), name);
    }
    for inst in &sch.instances[1..] {
        assert_eq!(parts.designator_in(&inst.path), format!("R1_{}", inst.name));
    }
    let copy = &sch.sheets[0].sheet_symbols[4];
    assert!(!copy.name_text.as_ref().unwrap().visible);
    assert!(!copy.file_text.as_ref().unwrap().visible);
}

#[test]
fn components_of_a_sheet_placed_three_times_get_channel_designators() {
    let docs = [("Top.SchDoc", channel_top()), ("Channel.SchDoc", channel())];
    let d = project(
        &manifest(
            "ChannelDesignatorFormatString=$Component_$RoomName",
            &["Top.SchDoc", "Channel.SchDoc"],
        ),
        &docs,
    );
    let sch = d.schematic.unwrap();
    let r1 = &sch.sheets[1].symbols[0];
    assert_eq!(r1.designator, "R1");
    let got: Vec<&str> = sch.instances[1..]
        .iter()
        .map(|inst| r1.designator_in(&inst.path))
        .collect();
    assert_eq!(got, ["R1_CH1", "R1_CH2", "R1_CH3"]);
    // A different format string.
    let d = project(
        &manifest(
            "ChannelDesignatorFormatString=$Component$ChannelAlpha",
            &["Top.SchDoc", "Channel.SchDoc"],
        ),
        &docs,
    );
    let sch = d.schematic.unwrap();
    let r1 = &sch.sheets[1].symbols[0];
    assert_eq!(r1.designator_in(&sch.instances[3].path), "R1C");
    // A sheet placed once keeps its plain designators.
    assert!(
        sch.sheets[0]
            .symbols
            .iter()
            .all(|s| s.instance_designators.is_empty())
    );
}

#[test]
fn project_parameters_answer_sheet_special_strings_and_variants_keep_alternates() {
    let sheet = schdoc(
        &[
            PAPER,
            "|RECORD=41|NAME=Title|TEXT=Board",
            "|RECORD=41|NAME=ProjectTitle|TEXT=Own",
        ],
        &[],
    );
    let text = "[Document1]\nDocumentPath=A.SchDoc\n[Parameter1]\nName=PRJ_DrawnBy\nValue=Ada\n\
                [Parameter2]\nName=projecttitle\nValue=Project\n\
                [ProjectVariant1]\nDescription=Lite\nVariation1=Designator=U1|Kind=0|AlternatePart=U1-ALT\n";
    let d = project(text, &[("A.SchDoc", sheet)]);
    let tb = &d.schematic.unwrap().sheets[0].title_block;
    assert_eq!(tb["PRJ_DrawnBy"], "Ada");
    assert_eq!(tb["ProjectTitle"], "Own");
    assert!(!tb.contains_key("projecttitle"));
    // AS7 / R1: the alternate part is stored in the variant, not reported.
    let lite = &d.variants[0];
    assert_eq!(lite.name, "Lite");
    assert_eq!(lite.description.as_deref(), Some("Lite"));
    let alternate = lite.parts["U1"].alternate.as_ref().unwrap();
    assert_eq!(alternate.lib_id, "U1-ALT");
    assert!(
        d.diagnostics.iter().all(|g| !g.code.contains("alternate")),
        "{:?}",
        d.diagnostics
    );
}

#[test]
fn a_pin_without_an_electrical_type_is_an_input() {
    use ecad_model::schematic::PinElectrical;
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=100|PINLENGTH=10|NAME=EN|DESIGNATOR=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=110|PINLENGTH=10|NAME=P|DESIGNATOR=2|ELECTRICAL=4",
    ]);
    let pins = &s.symbols[0].pins;
    assert_eq!(pins[0].electrical, PinElectrical::Input);
    assert_eq!(pins[1].electrical, PinElectrical::Passive);
}

/// AS17: a component parameter shown with its name keeps the value as its text and says so
/// on the field (the drawing writes `Name: Value`). AS6: a pin's symbol line width sizes its
/// decoration marks.
#[test]
fn shown_field_names_and_pin_symbol_line_widths_reach_the_model() {
    use ecad_model::geometry::mm;
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=100|PINLENGTH=10|NAME=A|DESIGNATOR=1|SYMBOL_OUTEREDGE=1|SYMBOL_LINEWIDTH=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=110|PINLENGTH=10|NAME=B|DESIGNATOR=2|SYMBOL_OUTEREDGE=1",
        "|RECORD=34|OWNERINDEX=1|LOCATION.X=110|LOCATION.Y=110|TEXT=U1|NAME=Designator",
        "|RECORD=41|OWNERINDEX=1|LOCATION.X=110|LOCATION.Y=90|TEXT=100nF|NAME=Comment|SHOWNAME=T",
        "|RECORD=41|OWNERINDEX=1|LOCATION.X=110|LOCATION.Y=80|TEXT=X7R|NAME=Dielectric",
    ]);
    let c = &s.symbols[0];
    let fields: Vec<(&str, &str, bool)> = c
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.text.text.as_str(), f.show_name))
        .collect();
    assert_eq!(
        fields,
        [
            ("Designator", "U1", false),
            ("Comment", "100nF", true),
            ("Dielectric", "X7R", false),
        ]
    );
    assert_eq!(c.value, "100nF");
    assert_eq!(c.pins[0].decoration_width, Some(mm(0.254)));
    assert_eq!(c.pins[1].decoration_width, None);
}

#[test]
fn harness_connector_side_comes_from_its_own_key() {
    use ecad_model::geometry::Shape;
    // A connector 60 x 100 at (340, 540) with its contact 50 down: side 0 puts the brace tip on
    // the left edge, side 1 on the right, 2 on the top and 3 on the bottom.
    let tips = [
        (0, at(340.0, 490.0)),
        (1, at(400.0, 490.0)),
        (2, at(390.0, 540.0)),
        (3, at(390.0, 440.0)),
    ];
    for (side, tip) in tips {
        let record = format!(
            "|RECORD=215|LOCATION.X=340|LOCATION.Y=540|XSIZE=60|YSIZE=100|PRIMARYCONNECTIONPOSITION=50|HARNESSCONNECTORSIDE={side}"
        );
        let s = sheet(&[PAPER, &record]);
        let brace = s
            .graphics
            .iter()
            .find_map(|g| match &g.shape {
                Shape::Polyline { points } => Some(points),
                _ => None,
            })
            .unwrap();
        assert!(brace.contains(&tip), "side {side}: {brace:?}");
    }
}

#[test]
fn component_kind_comes_from_the_newest_key() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=FID|COMPONENTKINDVERSION2=5",
        "|RECORD=1|LIBREFERENCE=OLD|COMPONENTKIND=0|COMPONENTKINDVERSION2=4|COMPONENTKINDVERSION3=2",
        "|RECORD=1|LIBREFERENCE=HEATSINK|COMPONENTKIND=1",
        "|RECORD=1|LIBREFERENCE=R",
    ]);
    let flags: Vec<(bool, bool)> = s
        .symbols
        .iter()
        .map(|c| (c.exclude_from_bom, c.exclude_from_board))
        .collect();
    assert_eq!(
        flags,
        // AS8 / R17: a mechanical part is in the BOM but not synchronized to the board.
        [(true, false), (true, true), (false, true), (false, false)]
    );
}

#[test]
fn hostile_counts_and_numbers_are_bounded() {
    let started = std::time::Instant::now();
    let s = sheet(&[
        "|RECORD=31|FONTIDCOUNT=100000000|SIZE1=10",
        "|RECORD=6|LOCATIONCOUNT=4000000|X1=10|Y1=10|X2=20|Y2=20",
        "|RECORD=27|LOCATIONCOUNT=-5|X1=10|Y1=10",
        "|RECORD=4|TEXT=spin|LOCATION.X=10|LOCATION.Y=10|ORIENTATION=400000000000000000",
        "|RECORD=17|TEXT=VCC|LOCATION.X=9223372036854775807|LOCATION.Y=-9223372036854775808|ORIENTATION=-7",
        "|RECORD=1|LIBREFERENCE=X|PARTCOUNT=-9223372036854775808|ORIENTATION=-9223372036854775808",
        "|RECORD=14|LOCATION.X=1e300|LOCATION.Y=-1e300|CORNER.X=nan|CORNER.Y=inf",
    ]);
    assert!(started.elapsed().as_secs() < 5);
    let ecad_model::geometry::Shape::Polyline { points } = &s.graphics[0].shape else {
        panic!("{:?}", s.graphics[0].shape);
    };
    assert!(points.len() <= 8, "{}", points.len());
    assert!(s.wires[0].points.is_empty(), "{:?}", s.wires[0].points);
    assert!(s.texts[0].rotation.abs() < 1e-9);
    assert!(s.symbols[0].rotation.abs() < 1e-9);
    assert_eq!(s.symbols[0].unit_count, 0);
}

#[test]
fn an_embedded_image_bomb_is_refused_with_a_diagnostic() {
    // 80 MiB of zeros compress to a few kilobytes.
    let bomb = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 80 << 20], 9);
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    {
        let mut stream = file.create_stream("FileHeader").unwrap();
        for record in [
            "|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0",
            PAPER,
            "|RECORD=30|LOCATION.X=10|LOCATION.Y=10|CORNER.X=50|CORNER.Y=50|EMBEDIMAGE=T|FILENAME=c:\\big.bmp",
        ] {
            stream
                .write_all(&u32::try_from(record.len() + 1).unwrap().to_le_bytes())
                .unwrap();
            stream.write_all(record.as_bytes()).unwrap();
            stream.write_all(&[0]).unwrap();
        }
    }
    {
        let mut stream = file.create_stream("Storage").unwrap();
        let header = b"|HEADER=Icon storage\0";
        stream
            .write_all(&u32::try_from(header.len()).unwrap().to_le_bytes())
            .unwrap();
        stream.write_all(header).unwrap();
        let name = b"c:\\big.bmp";
        let mut body = vec![0xD0, u8::try_from(name.len()).unwrap()];
        body.extend_from_slice(name);
        body.extend_from_slice(&u32::try_from(bomb.len()).unwrap().to_le_bytes());
        body.extend_from_slice(&bomb);
        stream
            .write_all(&u32::try_from(body.len()).unwrap().to_le_bytes())
            .unwrap();
        stream.write_all(&body).unwrap();
    }
    let bytes = file.into_inner().into_inner();
    let d = altium_tools::read_schdoc("bomb.SchDoc", &bytes).unwrap();
    let sheets = d.schematic.unwrap().sheets;
    assert!(sheets[0].images.is_empty(), "{:?}", sheets[0].images);
    assert!(
        d.diagnostics
            .iter()
            .any(|g| g.code == "altium.sch.image-unreadable"),
        "{:?}",
        d.diagnostics
    );
}

#[test]
fn sheet_objects_go_to_their_model_places_and_unknown_records_are_counted() {
    // AS11 / R12: directives, areas, hyperlinks and IEEE symbols have model places now.
    let d = design(&[
        PAPER,
        // 1
        "|RECORD=9|LOCATION.X=100|LOCATION.Y=100|RADIUS=10|STARTANGLE=0|ENDANGLE=90|ISSOLID=T|AREACOLOR=255",
        // 2, 3: a parameter set with a hidden and a shown parameter.
        "|RECORD=43|LOCATION.X=10|LOCATION.Y=10|NAME=DIFFPAIR|ORIENTATION=2",
        "|RECORD=41|OWNERINDEX=2|NAME=DifferentialPair|TEXT=True|ISHIDDEN=T",
        // 4
        "|RECORD=41|OWNERINDEX=2|NAME=Net Class Name|TEXT=FAST|SHOWNAME=T|LOCATION.X=12|LOCATION.Y=12",
        // 5
        "|RECORD=226|LOCATION.X=20|LOCATION.Y=20|TEXT=Datasheet|URL=https://example.com/a.pdf",
        // 6: component with a frame, an IEEE clock and an IEEE "And" (no drawn shape).
        "|RECORD=1|LIBREFERENCE=MPCIE|LOCATION.X=300|LOCATION.Y=300|CURRENTPARTID=1",
        "|RECORD=28|OWNERINDEX=6|LOCATION.X=300|LOCATION.Y=300|CORNER.X=400|CORNER.Y=330|SHOWBORDER=T|TEXT=Nomenclature: ~1mPCIe",
        "|RECORD=3|OWNERINDEX=6|LOCATION.X=310|LOCATION.Y=310|SYMBOL=3",
        "|RECORD=3|OWNERINDEX=6|LOCATION.X=310|LOCATION.Y=310|SYMBOL=26",
        // 10, 11: a compile mask (rectangle) and a blanket (polygon) with a parameter.
        "|RECORD=211|LOCATION.X=500|LOCATION.Y=500|CORNER.X=600|CORNER.Y=550|ISCOLLAPSED=T",
        "|RECORD=225|LOCATIONCOUNT=3|X1=0|Y1=0|X2=100|Y2=0|X3=0|Y3=100|LINESTYLE=1",
        "|RECORD=41|OWNERINDEX=11|NAME=Scope|TEXT=All",
        "|RECORD=30|LOCATION.X=10|LOCATION.Y=10|CORNER.X=50|CORNER.Y=50|FILENAME=c:\\logo.bmp",
        "|RECORD=30|LOCATION.X=10|LOCATION.Y=10|CORNER.X=50|CORNER.Y=50|FILENAME=c:\\logo2.bmp",
        "|RECORD=99|LOCATION.X=10|LOCATION.Y=10",
    ]);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    let pie = &s.graphics[0];
    assert!(matches!(pie.shape, ecad_model::geometry::Shape::Polygon(_)));
    assert_eq!(pie.shape.bbox().max, at(110.0, 110.0));
    // Parameter set.
    let set = &s.labels[0];
    assert_eq!(set.kind, LabelKind::Directive);
    assert_eq!(set.text.text, "DIFFPAIR");
    assert!(!set.text.visible);
    assert_eq!(set.parameters["DifferentialPair"], "True");
    assert_eq!(set.parameters["Net Class Name"], "FAST");
    assert_eq!(set.graphics.len(), 2);
    // The flag points left (orientation 2) from its location.
    assert_eq!(set.graphics[0].shape.bbox().min, at(0.0, 10.0));
    assert!(s.texts.iter().any(|t| t.text == "Net Class Name: FAST"));
    // Hyperlink.
    assert_eq!(s.hyperlinks.len(), 1);
    assert_eq!(s.hyperlinks[0].url, "https://example.com/a.pdf");
    assert_eq!(s.hyperlinks[0].text.text, "Datasheet");
    // Symbol: frame text, frame outline and the clock wedge (10 units wide by default).
    let sym = &s.symbols[0];
    assert!(
        sym.fields
            .iter()
            .any(|f| f.text.text == "Nomenclature: \nmPCIe")
    );
    assert_eq!(sym.graphics.len(), 2);
    assert_eq!(sym.graphics[1].shape.bbox().min, at(310.0, 310.0));
    assert_eq!(sym.graphics[1].shape.bbox().max, at(320.0, 320.0));
    // Areas.
    assert_eq!(s.areas.len(), 2);
    assert_eq!(s.areas[0].kind, SchAreaKind::CompileMask);
    assert!(s.areas[0].collapsed);
    assert_eq!(s.areas[0].region.outline.bbox().min, at(500.0, 500.0));
    assert_eq!(s.areas[0].region.outline.bbox().max, at(600.0, 550.0));
    assert_eq!(s.areas[1].kind, SchAreaKind::Blanket);
    assert_eq!(s.areas[1].parameters["Scope"], "All");
    assert_eq!(
        s.areas[1].graphic.stroke.dash,
        ecad_model::geometry::Dash::Dash
    );
    let mut codes: Vec<(&str, &str)> = d
        .diagnostics
        .iter()
        .map(|g| (g.code.as_str(), g.message.as_str()))
        .collect();
    codes.sort_unstable();
    assert_eq!(
        codes,
        [
            (
                "altium.sch.image-missing",
                "2 image(s) linked, not embedded: c:\\logo.bmp, c:\\logo2.bmp"
            ),
            (
                "altium.sch.unsupported-record",
                "1 record(s) of kind 3 (IEEE symbol without a drawn shape) not shown"
            ),
            (
                "altium.sch.unsupported-record",
                "1 record(s) of kind 99 (unknown) not shown"
            ),
        ]
    );
}

#[test]
fn only_active_generic_no_erc_marks_are_no_connects() {
    // AS10 / AS11: specific or inactive marks are directives with what they suppress.
    let d = design(&[
        PAPER,
        "|RECORD=22|LOCATION.X=10|LOCATION.Y=10|SYMBOL=Thin Cross|ISACTIVE=T|SUPPRESSALL=T",
        "|RECORD=22|LOCATION.X=20|LOCATION.Y=10",
        "|RECORD=22|LOCATION.X=30|LOCATION.Y=10|SYMBOL=Checkbox|ISACTIVE=T|SUPPRESSALL=F|ERRORKINDSETTOSUPPRESS=Nets with no driving source|CONNECTIONPAIRSTOSUPPRESS=PNB_PNR",
        "|RECORD=22|LOCATION.X=40|LOCATION.Y=10|ISACTIVE=F",
    ]);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    assert_eq!(s.no_connects, [at(10.0, 10.0), at(20.0, 10.0)]);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    let marks: Vec<_> = s
        .labels
        .iter()
        .map(|l| (l.kind, l.text.position, &l.parameters, l.graphics.len()))
        .collect();
    let params = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    assert_eq!(
        marks,
        [
            (
                LabelKind::Directive,
                at(30.0, 10.0),
                &params(&[
                    ("NoErc", "Nets with no driving source"),
                    ("ConnectionPairsToSuppress", "PNB_PNR")
                ]),
                2
            ),
            (
                LabelKind::Directive,
                at(40.0, 10.0),
                &params(&[("NoErc", "All"), ("IsActive", "F")]),
                2
            ),
        ]
    );
}

#[test]
fn word_wrapped_frames_become_text_boxes_the_viewer_wraps() {
    // A word-wrapping frame is a text box: the reader keeps its text whole and the consumer
    // breaks it inside the box with its own font metrics. One that does not wrap keeps its
    // lines as a plain text, because a text box always wraps.
    use ecad_model::geometry::{Fill, HAlign, VAlign};
    let sentence = "This sentence is long enough that it cannot fit on one line of the frame.";
    let rows = [
        PAPER.to_owned(),
        format!(
            "|RECORD=28|LOCATION.X=100|LOCATION.Y=130|CORNER.X=200|CORNER.Y=100|WORDWRAP=T|FONTID=1|ALIGNMENT=2|TEXTMARGIN=3|TEXT={sentence}"
        ),
        format!(
            "|RECORD=28|LOCATION.X=100|LOCATION.Y=200|CORNER.X=200|CORNER.Y=230|FONTID=1|TEXT={sentence}"
        ),
        "|RECORD=209|LOCATION.X=300|LOCATION.Y=300|CORNER.X=400|CORNER.Y=350|WORDWRAP=T|ALIGNMENT=1|SHOWBORDER=T|ISSOLID=T|AREACOLOR=255|TEXT=a note".to_owned(),
    ];
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let s = sheet(&rows);
    assert_eq!(s.text_boxes.len(), 2);
    let tb = &s.text_boxes[0];
    assert_eq!((tb.min, tb.max), (at(100.0, 100.0), at(200.0, 130.0)));
    assert_eq!(tb.text.text, sentence);
    assert_eq!(tb.margins.left, mil(30.0));
    assert_eq!(tb.wrap_width(), mil(1000.0 - 60.0));
    assert_eq!(tb.text.position, at(197.0, 127.0));
    assert_eq!(
        (tb.text.style.h_align, tb.text.style.v_align),
        (HAlign::Right, VAlign::Top)
    );
    // No border, no fill.
    assert!(tb.stroke.is_none());
    assert_eq!(tb.fill, Fill::None);
    let note = &s.text_boxes[1];
    assert_eq!(note.text.text, "a note");
    assert_eq!(note.text.style.h_align, HAlign::Left);
    assert_eq!(note.text.position, at(302.0, 348.0));
    assert!(!note.stroke.is_none());
    assert!(matches!(note.fill, Fill::Color(_)));
    // The frame that does not wrap stays a plain text with its lines as written.
    assert_eq!(s.texts.len(), 1);
    assert_eq!(s.texts[0].text, sentence);
    // AD23 omits ALIGNMENT for eHorizontalCentreAlign.
    assert_eq!(s.texts[0].style.h_align, HAlign::Center);
    assert_eq!(s.texts[0].position, at(150.0, 228.0));
}

#[test]
fn text_schematic_encoding_respects_the_bom_and_explicit_utf8_twin() {
    let text = "\u{feff}|HEADER=Version 5.0\n\
        |RECORD=25|TEXT=Réseau_電源\n\
        |RECORD=25|%UTF8%TEXT=測試|TEXT=legacy\n";
    let doc = altium_tools::read_schdoc("utf8.SchDoc", text.as_bytes()).unwrap();
    let labels = &doc.schematic.as_ref().unwrap().sheets[0].labels;
    assert_eq!(labels[0].text.text, "Réseau_電源");
    assert_eq!(labels[1].text.text, "測試");

    let latin = b"|HEADER=Version 5.0\n|RECORD=25|TEXT=R\xe9seau\n";
    let doc = altium_tools::read_schdoc("legacy.SchDoc", latin).unwrap();
    assert_eq!(
        doc.schematic.unwrap().sheets[0].labels[0].text.text,
        "Réseau"
    );
}

#[test]
fn a_second_header_in_a_text_document_starts_an_additional_section() {
    let text = "|HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0\r\n\
        |RECORD=31|FONTIDCOUNT=1|FONTNAME1=Arial|SIZE1=10\r\n\
        |RECORD=25|TEXT=A|LOCATION.X=10|LOCATION.Y=10\r\n\
        |HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0\r\n\
        |RECORD=215|LOCATION.X=340|LOCATION.Y=540|XSIZE=60|YSIZE=100|PRIMARYCONNECTIONPOSITION=50\r\n\
        |RECORD=216|OWNERINDEXADDITIONALLIST=T|NAME=Clock|SIDE=1|DISTANCEFROMTOP=1\r\n\
        |RECORD=217|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=0|TEXT=Bus\r\n";
    let d = altium_tools::read_schdoc("ascii.SchDoc", text.as_bytes()).unwrap();
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    let texts: Vec<&str> = s.texts.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["Clock", "Bus"]);
    assert_eq!(s.labels.len(), 1);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
}

#[test]
fn sheet_frame_zone_counts_are_bounded() {
    // D4-13: a hostile zone count, or a huge custom sheet that derives one, stays within
    // 512 zones per side, the most the drawing lays out.
    for record in [
        "|RECORD=31|USECUSTOMSHEET=T|CUSTOMX=1000|CUSTOMY=800|CUSTOMXZONES=4000000000|CUSTOMYZONES=2147483647",
        "|RECORD=31|USECUSTOMSHEET=T|CUSTOMX=2000000000|CUSTOMY=2000000000",
    ] {
        let frame = sheet(&[record]).frame.unwrap();
        assert!(
            (1..=512).contains(&frame.zones_x) && (1..=512).contains(&frame.zones_y),
            "{record}: {frame:?}"
        );
    }
    let frame = sheet(&[
        "|RECORD=31|USECUSTOMSHEET=T|CUSTOMX=1000|CUSTOMY=800|CUSTOMXZONES=6|CUSTOMYZONES=4",
    ])
    .frame
    .unwrap();
    assert_eq!((frame.zones_x, frame.zones_y), (6, 4));
}

#[test]
fn custom_sheet_size_and_margin_keep_their_fractions() {
    let s = sheet(&[
        "|RECORD=31|USECUSTOMSHEET=T|CUSTOMX=1181|CUSTOMX_FRAC=10240|CUSTOMY=787|CUSTOMY_FRAC=40160|CUSTOMMARGINWIDTH=19|CUSTOMMARGINWIDTH_FRAC=68504",
    ]);
    let paper = s.paper.unwrap();
    // 11811.024 mil (300 mm) by 7874.016 mil (200 mm), margin 196.85 mil (5 mm).
    assert!((paper.width - 300_000_000).abs() < 1_000, "{paper:?}");
    assert!((paper.height - 200_000_000).abs() < 1_000, "{paper:?}");
    let margin = s.frame.unwrap().margin;
    assert!((margin - 5_000_000).abs() < 1_000, "{margin}");
}

#[test]
fn omitted_values_mean_zero() {
    use ecad_model::geometry::{Color, Fill, Shape};
    use ecad_model::schematic::PinDecoration;
    let s = sheet(&[
        PAPER,
        // A 50 x 5 mil ellipse: the secondary radius has only a fraction.
        "|RECORD=8|LOCATION.X=100|LOCATION.Y=100|RADIUS=5|SECONDARYRADIUS_FRAC=50000",
        // A solid rectangle and a line with no colours: black.
        "|RECORD=14|LOCATION.X=10|LOCATION.Y=10|CORNER.X=20|CORNER.Y=20|ISSOLID=T",
        "|RECORD=13|LOCATION.X=10|LOCATION.Y=10|CORNER.X=20|CORNER.Y=20",
        // A component whose primitives of part 0 belong to every part.
        "|RECORD=1|LIBREFERENCE=U|CURRENTPARTID=2|PARTCOUNT=3",
        "|RECORD=2|OWNERINDEX=4|OWNERPARTID=0|NAME=VCC|DESIGNATOR=1|SYMBOL_OUTEREDGE=4",
        "|RECORD=2|OWNERINDEX=4|OWNERPARTID=2|NAME=Q|DESIGNATOR=2|SYMBOL_OUTEREDGE=17",
        "|RECORD=2|OWNERINDEX=4|OWNERPARTID=1|NAME=A|DESIGNATOR=3",
    ]);
    assert_eq!(
        s.graphics[0].shape,
        Shape::Ellipse {
            center: at(100.0, 100.0),
            radius_x: mil(50.0),
            radius_y: mil(5.0),
            rotation: 0.0
        }
    );
    let black = Color::rgb(0, 0, 0);
    assert_eq!(s.graphics[1].fill, Fill::Color(black));
    assert_eq!(s.graphics[1].stroke.color, Some(black));
    assert_eq!(s.graphics[2].stroke.color, Some(black));
    let pins: Vec<(&str, PinDecoration)> = s.symbols[0]
        .pins
        .iter()
        .map(|p| (p.name.as_str(), p.decoration))
        .collect();
    assert_eq!(
        pins,
        [
            ("VCC", PinDecoration::InputLow),
            ("Q", PinDecoration::OutputLow)
        ]
    );
}

#[test]
fn shown_names_and_absent_text_colours_follow_altium() {
    // AS17 / R17: a parameter shown with its name reads `Name: Value` (Altium knowledge base
    // "Component Parameter Name Appears with Value"); absent text, junction and border colours
    // are black, as zero is omitted from records.
    use ecad_model::geometry::Color;
    let s = sheet(&[
        "|RECORD=31|BORDERON=T|CUSTOMX=1000|CUSTOMY=800|USECUSTOMSHEET=T",
        "|RECORD=41|NAME=Revision|TEXT=B|SHOWNAME=T|LOCATION.X=10|LOCATION.Y=10",
        "|RECORD=41|NAME=Version|TEXT==Revision|SHOWNAME=T|LOCATION.X=10|LOCATION.Y=20",
        "|RECORD=41|NAME=Owner|TEXT==ProjectOwner|SHOWNAME=T|LOCATION.X=10|LOCATION.Y=30",
        "|RECORD=41|NAME=Plain|TEXT=only|LOCATION.X=10|LOCATION.Y=40",
        "|RECORD=4|TEXT=note|LOCATION.X=50|LOCATION.Y=50",
        "|RECORD=29|LOCATION.X=60|LOCATION.Y=60",
        "|RECORD=28|LOCATION.X=0|LOCATION.Y=0|CORNER.X=40|CORNER.Y=20|COLOR=255|TEXT=boxed",
    ]);
    let texts: Vec<&str> = s.texts.iter().map(|t| t.text.as_str()).collect();
    for expected in ["Revision: B", "Version: B", "=ProjectOwner", "only", "note"] {
        assert!(texts.contains(&expected), "{expected} in {texts:?}");
    }
    let black = Some(Color::rgb(0, 0, 0));
    let note = s.texts.iter().find(|t| t.text == "note").unwrap();
    assert_eq!(note.style.color, black);
    // The frame's COLOR is its border; its text colour is TEXTCOLOR, absent here.
    let boxed = s.texts.iter().find(|t| t.text == "boxed").unwrap();
    assert_eq!(boxed.style.color, black);
    assert_eq!(s.junctions[0].color, black);
    assert_eq!(s.frame.as_ref().unwrap().color, black);
}

#[test]
fn canonical_title_fields_and_displayed_text_resolve_the_same_project_expressions() {
    let manifest = b"[Document1]\nDocumentPath=Main.SchDoc\n\
        [Parameter1]\nName=Prefix\nValue=Driver\n\
        [Parameter2]\nName=Revision\nValue=B\n";
    let doc = b"|HEADER=Test\n|RECORD=31\n\
        |RECORD=41|NAME=Title|TEXT==Prefix+' - '+DocumentName\n\
        |RECORD=41|NAME=Revision|TEXT=*\n\
        |RECORD=41|NAME=Date|TEXT==CurrentDate\n\
        |RECORD=41|NAME=CompanyName|TEXT==Absent\n\
        |RECORD=41|NAME=SheetNumber|TEXT==SheetTotal\n\
        |RECORD=41|NAME=SheetTotal|TEXT==SheetNumber\n\
        |RECORD=4|TEXT==Title\n|RECORD=4|TEXT==Revision\n|RECORD=4|TEXT==Date\n";
    let at = altium_tools::DocumentTime {
        date: "1/2/2026".into(),
        time: "3:00 PM".into(),
    };
    let d = source::read_project_at("Board.PrjPcb", manifest, &at, |_| Ok(doc.to_vec()));
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    for (i, (key, value)) in [
        ("title", "Driver - Main.SchDoc"),
        ("revision", "B"),
        ("date", "1/2/2026"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(s.texts[i].text, value);
        assert_eq!(s.title_block[key], value);
    }
    assert_eq!(s.title_block["Title"], "=Prefix+' - '+DocumentName");
    assert_eq!(s.title_block["Revision"], "*");
    for key in ["sheet_number", "sheet_count", "company"] {
        assert!(!s.title_block.contains_key(key));
    }
}

#[test]
fn component_expressions_resolve_once_across_fields_project_and_metadata() {
    let doc = schdoc(
        &[
            PAPER,
            "|RECORD=41|NAME=Part|TEXT=sheet",
            "|RECORD=1|LIBREFERENCE=Switch|COMPONENTDESCRIPTION==LongName",
            "|RECORD=34|OWNERINDEX=2|TEXT==Ref",
            "|RECORD=41|OWNERINDEX=2|NAME=Comment|TEXT==LongName",
            "|RECORD=41|OWNERINDEX=2|NAME=LongName|TEXT==part+'-'+Grade",
            "|RECORD=41|OWNERINDEX=2|NAME=Part|TEXT=Local",
            "|RECORD=41|OWNERINDEX=2|NAME=Ref|TEXT=U1",
            "|RECORD=41|OWNERINDEX=2|NAME=Datasheet|TEXT=*",
            "|RECORD=41|OWNERINDEX=2|NAME=ComponentLink10Description|TEXT=Datasheet",
            "|RECORD=41|OWNERINDEX=2|NAME=ComponentLink10URL|TEXT=second.pdf",
            "|RECORD=41|OWNERINDEX=2|NAME=componentlink2description|TEXT=Device Datasheet",
            "|RECORD=41|OWNERINDEX=2|NAME=ComponentLink2Url|TEXT==Base+Part+'.pdf'",
            "|RECORD=41|OWNERINDEX=2|NAME=A|TEXT==B",
            "|RECORD=41|OWNERINDEX=2|NAME=B|TEXT==A",
            "|RECORD=41|OWNERINDEX=2|NAME=Missing|TEXT==Part+Unknown",
            "|RECORD=1|LIBREFERENCE=Another",
            "|RECORD=41|OWNERINDEX=16|NAME=Comment|TEXT==Part",
        ],
        &[],
    );
    let manifest = "[Document1]\nDocumentPath=S.SchDoc\n[Parameter1]\nName=Grade\nValue=B\n\
        [Parameter2]\nName=Base\nValue=https://example.com/\n";
    let design = project(manifest, &[("S.SchDoc", doc)]);
    let symbols = &design.schematic.as_ref().unwrap().sheets[0].symbols;
    let s = &symbols[0];
    assert_eq!(s.designator, "U1");
    assert_eq!(s.value, "Local-B");
    assert_eq!(s.fields[1].text.text, s.value);
    for key in ["Comment", "LongName", "description"] {
        assert_eq!(s.properties[key], s.value);
    }
    assert_eq!(s.properties["datasheet"], "https://example.com/Local.pdf");
    assert_eq!(s.properties["Datasheet"], "*");
    assert_eq!(s.properties["A"], "=B");
    assert_eq!(s.properties["B"], "=A");
    assert_eq!(s.properties["Missing"], "=Part+Unknown");
    assert_eq!(symbols[1].value, "sheet");
}

#[test]
fn canonical_title_block_and_property_keys() {
    let s = sheet(&[
        PAPER,
        "|RECORD=41|NAME=Title|TEXT=Adapter",
        "|RECORD=41|NAME=Revision|TEXT=B",
        "|RECORD=41|NAME=CompanyName|TEXT=ACME",
        "|RECORD=41|NAME=Date|TEXT=*",
        "|RECORD=41|NAME=SheetNumber|TEXT=2",
        "|RECORD=41|NAME=SheetTotal|TEXT=5",
        "|RECORD=1|LIBREFERENCE=U|COMPONENTDESCRIPTION=Bridge IC",
        "|RECORD=41|OWNERINDEX=7|NAME=ComponentLink1Description|TEXT=Datasheet",
        "|RECORD=41|OWNERINDEX=7|NAME=ComponentLink1URL|TEXT=https://example.com/ds.pdf",
    ]);
    let tb = &s.title_block;
    for (k, v) in [
        ("title", "Adapter"),
        ("revision", "B"),
        ("company", "ACME"),
        ("sheet_number", "2"),
        ("sheet_count", "5"),
        ("Title", "Adapter"),
        ("CompanyName", "ACME"),
    ] {
        assert_eq!(tb.get(k).map(String::as_str), Some(v), "{k}");
    }
    assert!(!tb.contains_key("date"));
    let props = &s.symbols[0].properties;
    assert_eq!(props["description"], "Bridge IC");
    assert!(!props.contains_key("COMPONENTDESCRIPTION"));
    assert_eq!(props["datasheet"], "https://example.com/ds.pdf");
}

#[test]
fn text_of_mirrored_parts_stays_readable() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|ISMIRRORED=T|ORIENTATION=2",
        "|RECORD=34|OWNERINDEX=1|LOCATION.X=10|LOCATION.Y=10|TEXT=U1|NAME=Designator|ISMIRRORED=T",
        "|RECORD=4|LOCATION.X=10|LOCATION.Y=10|TEXT=note|ISMIRRORED=T",
    ]);
    // A4-4: Altium mirrors left to right in the part's own frame, then turns it. At 180
    // degrees that is a mirror about the sheet's Y axis (X changes sign).
    assert!(s.symbols[0].mirror_y && !s.symbols[0].mirror_x);
    assert!(!s.symbols[0].fields[0].text.style.mirrored);
    assert!(!s.texts[0].style.mirrored);
}

#[test]
fn a_mirrored_part_turned_a_quarter_mirrors_about_the_sheet_x_axis() {
    // A4-4: turning by 90 degrees after a left-right mirror equals turning and then mirroring
    // top to bottom (Y changes sign), as the IEEE symbol frame maps it.
    for (orientation, x, y) in [(0, false, true), (1, true, false), (3, true, false)] {
        let record = format!("|RECORD=1|LIBREFERENCE=U|ISMIRRORED=T|ORIENTATION={orientation}");
        let s = sheet(&[PAPER, &record]);
        let sym = &s.symbols[0];
        assert_eq!((sym.mirror_x, sym.mirror_y), (x, y), "{orientation}");
    }
    let s = sheet(&[PAPER, "|RECORD=1|LIBREFERENCE=U|ORIENTATION=1"]);
    assert!(!s.symbols[0].mirror_x && !s.symbols[0].mirror_y);
}

#[test]
fn project_documents_match_files_in_any_case_and_templates_read_as_sheets() {
    let dir = fixture::Fixture::new();
    std::fs::create_dir_all(dir.join("Sub")).unwrap();
    let sheet_bytes = schdoc(&[PAPER, "|RECORD=25|TEXT=N|LOCATION.X=1|LOCATION.Y=1"], &[]);
    std::fs::write(dir.join("Sub").join("power.SchDoc"), &sheet_bytes).unwrap();
    std::fs::write(dir.join("Frame.SchDot"), &sheet_bytes).unwrap();
    std::fs::write(
        dir.join("Case.PrjPcb"),
        "[Document1]\r\nDocumentPath=SUB\\Power.SCHDOC\r\n[Document2]\r\nDocumentPath=frame.schdot\r\n",
    )
    .unwrap();
    let d = altium_tools::read_project(&dir.join("Case.PrjPcb")).unwrap();
    assert!(
        d.diagnostics.iter().all(|g| !g.code.contains("document")),
        "{:?}",
        d.diagnostics
    );
    assert_eq!(d.schematic.unwrap().sheets.len(), 2);
    assert!(altium_tools::read_any("Frame.SchDot", &sheet_bytes).is_ok());
}

/// One record of a pin side stream: `0xD0`, the pin ordinal as a short text, a zlib block.
fn pin_side_record(ordinal: usize, payload: &[u8]) -> Vec<u8> {
    let z = miniz_oxide::deflate::compress_to_vec_zlib(payload, 6);
    let index = ordinal.to_string();
    let mut body = vec![0xD0, u8::try_from(index.len()).unwrap()];
    body.extend(index.as_bytes());
    body.extend(u32::try_from(z.len()).unwrap().to_le_bytes());
    body.extend(z);
    let mut out = (u32::try_from(body.len()).unwrap() | 0x0100_0000)
        .to_le_bytes()
        .to_vec();
    out.extend(body);
    out
}

fn text_records(rows: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in rows {
        out.extend(u32::try_from(record.len() + 1).unwrap().to_le_bytes());
        out.extend(record.as_bytes());
        out.push(0);
    }
    out
}

/// AT-WR-6.1, AT-SYM-1.1. Only a text component record names a symbol.
#[test]
fn a_binary_pin_cannot_advertise_a_symbol_by_its_text() {
    use altium_tools::library::{SymbolLibrary, read_symbol, symbol_names};

    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (storage, name, kind) in [("A", "Bogus", 1), ("B", "Amp", 0), ("C", "AMP", 0)] {
        let mut data = text_records(&[&format!("|RECORD=1|LIBREFERENCE={name}|PARTCOUNT=2")]);
        data[3] = kind;
        file.create_storage(storage).unwrap();
        file.create_stream(format!("{storage}/Data"))
            .unwrap()
            .write_all(&data)
            .unwrap();
    }
    let bytes = file.into_inner().into_inner();
    assert_eq!(symbol_names(&bytes).unwrap(), ["Amp", "AMP"]);
    assert_eq!(SymbolLibrary::open(&bytes).unwrap().names(), ["Amp", "AMP"]);
    assert_eq!(read_symbol(&bytes, "AMP").unwrap().item.lib_id, "AMP");
    assert_eq!(read_symbol(&bytes, "amp").unwrap().item.lib_id, "Amp");
}

#[test]
fn schlib_pin_mapping_applies_to_every_unit_of_the_symbol() {
    let data = text_records(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=3",
        "|RECORD=2|OWNERPARTID=1|DESIGNATOR=A",
        "|RECORD=2|OWNERPARTID=2|DESIGNATOR=B",
        "|RECORD=45|MODELTYPE=PCBLIB|MODELNAME=Dual",
        "|RECORD=46|OWNERINDEX=3",
        "|RECORD=47|OWNERINDEX=4|DESINTF=A|DESIMPCOUNT=1|DESIMP0=1",
        "|RECORD=47|OWNERINDEX=4|DESINTF=B|DESIMPCOUNT=1|DESIMP0=4",
    ]);
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    file.create_storage("/U").unwrap();
    file.create_stream("/U/Data")
        .unwrap()
        .write_all(&data)
        .unwrap();
    let bytes = file.into_inner().into_inner();
    let d = altium_tools::read_schlib("lib.SchLib", &bytes).unwrap();
    let sym = &d.symbols[0];
    assert_eq!(sym.pins[0].pad_numbers(), ["1"]);
    assert_eq!(sym.other_units[0].pins[0].pad_numbers(), ["4"]);
}

/// AT-SYM-3.1: a missing field must neither create an electrical pin at the origin nor
/// move the next pin's side data to a different pin.
#[test]
fn a_short_binary_pin_still_counts_for_side_streams() {
    let mut data = text_records(&["|RECORD=1|LIBREFERENCE=U|PARTCOUNT=2"]);
    data.extend(0x0100_0004_u32.to_le_bytes());
    data.extend(2_i32.to_le_bytes());
    data.extend(text_records(&[
        "|RECORD=2|OWNERPARTID=1|NAME=CLK|DESIGNATOR=7",
        "|RECORD=41|OWNERINDEX=2|NAME=HiddenNetName|TEXT=CLOCK",
    ]));
    let mut side = text_records(&["|HEADER=PinFrac|Weight=1"]);
    let mut frac = [0; 12];
    frac[..4].copy_from_slice(&50_000_i32.to_le_bytes());
    side.extend(pin_side_record(1, &frac));
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    file.create_storage("/U").unwrap();
    for (path, bytes) in [("/U/Data", data), ("/U/PinFrac", side)] {
        file.create_stream(path).unwrap().write_all(&bytes).unwrap();
    }
    let bytes = file.into_inner().into_inner();
    let d = altium_tools::read_schlib("lib.SchLib", &bytes).unwrap();
    let pins = &d.symbols[0].pins;
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].number, "7");
    assert_eq!(pins[0].position, at(0.5, 0.0));
    assert_eq!(pins[0].hidden_net.as_deref(), Some("CLOCK"));
    let mut notes = d.diagnostics.iter();
    assert!(notes.any(|d| d.code == "altium.sch.unsupported-record"));
}

fn wide_pin(ordinal: usize, properties: &str) -> Vec<u8> {
    let wide: Vec<u8> = properties
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut entry = u32::try_from(wide.len()).unwrap().to_le_bytes().to_vec();
    entry.extend(wide);
    let mut side = text_records(&["|HEADER=PinWideText|Weight=1"]);
    side.extend(pin_side_record(ordinal, &entry));
    side
}

/// AT-WR-5.6
#[test]
fn changing_a_pin_description_clears_both_aliases_and_keeps_the_wide_name() {
    use altium_tools::library::{put_symbol, update_symbol};
    use ecad_model::schematic::{Pin, SchSymbol};

    let symbol = SchSymbol {
        lib_id: "Sensor".into(),
        unit: 1,
        unit_count: 1,
        pins: vec![Pin {
            number: "1".into(),
            name: "Temp".into(),
            description: "Old".into(),
            ..Pin::default()
        }],
        ..SchSymbol::default()
    };
    let lib = put_symbol(None, &symbol, false).unwrap();
    let mut file = cfb::CompoundFile::open(Cursor::new(lib.bytes)).unwrap();
    let wide = wide_pin(0, "|NAME=温度|DESC=ΔT|DESCRIPTION=legacy");
    file.create_stream("/Sensor/PinWideText")
        .unwrap()
        .write_all(&wide)
        .unwrap();
    let bytes = file.into_inner().into_inner();
    let lib = altium_tools::read_schlib("s.SchLib", &bytes).unwrap();
    let mut changed = lib.symbols[0].clone();
    assert_eq!(changed.pins[0].description, "ΔT");
    changed.pins[0].description = "New".into();
    let saved = update_symbol(&bytes, "Sensor", &changed).unwrap();
    assert_eq!(saved.item.pins[0].description, "New");
    assert_eq!(saved.item.pins[0].name, "温度");
}

#[test]
fn schlib_pins_take_long_names_from_the_wide_text_stream() {
    // AS6 / R17: `PinWideText` holds, per pin ordinal, a u32 byte length and UTF-16LE property
    // text with the full name the binary pin record cuts (layout read from the pluots
    // `long-pindata.SchLib` and `simple.SchLib` samples).
    let long = format!("Ünïcode {}", "x".repeat(300));
    let fields = format!("|NAME={long}|DESC=温度 ΔT|OWNERPARTID=2|ELECTRICAL=7");
    let side = wide_pin(1, &fields);
    let data = text_records(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=2",
        "|RECORD=2|OWNERPARTID=1|LOCATION.X=0|LOCATION.Y=0|PINLENGTH=10|NAME=A|DESIGNATOR=1",
        "|RECORD=2|OWNERPARTID=1|LOCATION.X=0|LOCATION.Y=10|PINLENGTH=10|NAME=cut|DESIGNATOR=2",
    ]);
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    file.create_stream("/FileHeader")
        .unwrap()
        .write_all(&text_records(&[
            "|HEADER=Protel for Windows - Schematic Library Editor Binary File Version 5.0",
        ]))
        .unwrap();
    file.create_storage("/U").unwrap();
    file.create_stream("/U/Data")
        .unwrap()
        .write_all(&data)
        .unwrap();
    file.create_stream("/U/PinWideText")
        .unwrap()
        .write_all(&side)
        .unwrap();
    let bytes = file.into_inner().into_inner();
    let d = altium_tools::read_schlib("lib.SchLib", &bytes).unwrap();
    let names: Vec<&str> = d.symbols[0].pins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["A", long.as_str()]);
    let pins = &d.symbols[0].pins;
    assert_eq!(pins[0].description, "");
    assert_eq!(pins[1].description, "温度 ΔT");
    assert_eq!(pins[1].electrical, pins[0].electrical);
}

#[test]
fn schematic_library_images_use_exact_paths_then_only_unique_file_names() {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let mut storage = text_records(&["|HEADER=Icon storage"]);
    for (path, contents) in [
        (r"C:\A\logo.png", "first"),
        (r"C:\B\logo.png", "second"),
        (r"C:\A\single.png", "unique"),
        (r"C:\Bad\part.png", ""),
        (r"C:\A\part.png", "other"),
    ] {
        let bytes = if contents.is_empty() {
            vec![0]
        } else {
            miniz_oxide::deflate::compress_to_vec_zlib(contents.as_bytes(), 6)
        };
        let mut body = vec![0xD0, u8::try_from(path.len()).unwrap()];
        body.extend(path.as_bytes());
        body.extend(u32::try_from(bytes.len()).unwrap().to_le_bytes());
        body.extend(bytes);
        storage.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
        storage.extend(body);
    }
    file.create_stream("/Storage")
        .unwrap()
        .write_all(&storage)
        .unwrap();
    file.create_storage("/U").unwrap();
    let data = text_records(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=3",
        "|RECORD=30|FILENAME=c:/B/Logo.png",
        "|RECORD=30|FILENAME=old/logo.png",
        "|RECORD=30|FILENAME=single.png",
        "|RECORD=30|FILENAME=C:/bad/part.png",
    ]);
    file.create_stream("/U/Data")
        .unwrap()
        .write_all(&data)
        .unwrap();
    let bytes = file.into_inner().into_inner();
    let d = altium_tools::read_schlib("lib.SchLib", &bytes).unwrap();
    let images = &d.symbols[0].images;
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].data, b"second");
    assert_eq!(images[1].data, b"unique");
    assert!(
        d.diagnostics
            .iter()
            .any(|d| d.code == "altium.sch.image-unreadable")
    );
    assert!(
        d.diagnostics
            .iter()
            .any(|d| d.code == "altium.sch.image-ambiguous")
    );
}

#[test]
fn binary_storage_records_of_a_text_document_hold_its_images() {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    // AS13 / R17 (KiCad's ASCH_STORAGE_FILE): `|BINARY` records carry NAME, DATA_LEN and the
    // zlib bytes in hexadecimal; images name them by file name.
    let png = b"\x89PNG\r\n\x1a\nfake";
    let z = miniz_oxide::deflate::compress_to_vec_zlib(png, 6);
    let hex: String = z
        .iter()
        .flat_map(|b| [HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]])
        .map(char::from)
        .collect();
    let text = format!(
        "|HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0\r\n\
         |RECORD=31|FONTIDCOUNT=1|FONTNAME1=Arial|SIZE1=10\r\n\
         |RECORD=30|LOCATION.X=10|LOCATION.Y=10|CORNER.X=50|CORNER.Y=50|EMBEDIMAGE=T|FILENAME=C:\\logo.png\r\n\
         |RECORD=30|LOCATION.X=60|LOCATION.Y=10|CORNER.X=90|CORNER.Y=50|EMBEDIMAGE=T|FILENAME=C:\\other.png\r\n\
         |HEADER=Icon storage\r\n\
         |BINARY=1|NAME=C:\\logo.png|DATA_LEN={}|DATA={hex}\r\n\
         |BINARY=1|NAME=C:\\other.png|DATA_LEN=99|DATA=00\r\n",
        z.len()
    );
    let d = altium_tools::read_schdoc("ascii.SchDoc", text.as_bytes()).unwrap();
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    assert_eq!(s.images.len(), 1);
    assert_eq!(s.images[0].mime, "image/png");
    assert_eq!(s.images[0].data, png);
    let codes: Vec<&str> = d.diagnostics.iter().map(|g| g.code.as_str()).collect();
    assert_eq!(
        codes,
        ["altium.sch.image-unreadable", "altium.sch.image-missing"],
        "{:?}",
        d.diagnostics
    );
    assert_eq!(d.diagnostics[1].items, ["C:\\other.png"]);
    assert_eq!(d.diagnostics[1].count, Some(1));
    // AT-LIM-1.7: without pictures none is missing, and a budget holds for all of them.
    let read = |images, max_embedded| {
        let options = altium_tools::ReadOptions {
            images,
            max_embedded,
            ..altium_tools::ReadOptions::default()
        };
        let d = altium_tools::read_any_with("ascii.SchDoc", text.as_bytes(), &options).unwrap();
        let sheets = d.schematic.unwrap().sheets;
        (sheets[0].images.len(), d.diagnostics.len())
    };
    assert_eq!(read(false, 1 << 30), (0, 0));
    assert_eq!(read(true, png.len()), (1, 2));
    assert_eq!(read(true, png.len() - 1), (0, 2));
}

#[test]
fn a_port_wired_at_both_ends_connects_both() {
    // AL1: Altium connects both ends of a port. The visible label sits at the low end; a
    // hidden copy at the high end joins the second wire to the same net.
    let wire = |a: (i32, i32), b: (i32, i32)| {
        format!(
            "|RECORD=27|LOCATIONCOUNT=2|X1={}|Y1={}|X2={}|Y2={}",
            a.0, a.1, b.0, b.1
        )
    };
    let port = "|RECORD=18|NAME=SIG|LOCATION.X=100|LOCATION.Y=100|WIDTH=100|STYLE=3|IOTYPE=3";
    let both = [
        PAPER.to_owned(),
        wire((50, 100), (100, 100)),
        wire((200, 100), (250, 100)),
        port.to_owned(),
    ];
    let s = sheet(&both.iter().map(String::as_str).collect::<Vec<_>>());
    let got: Vec<_> = s
        .labels
        .iter()
        .map(|l| {
            (
                l.text.text.as_str(),
                l.kind,
                l.text.position,
                l.text.visible,
                l.graphics.is_empty(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("SIG", LabelKind::Global, at(100.0, 100.0), true, false),
            ("SIG", LabelKind::Global, at(200.0, 100.0), false, true),
        ]
    );
    // One wired end: one label, at that end.
    let one = [
        PAPER.to_owned(),
        wire((200, 100), (250, 100)),
        port.to_owned(),
    ];
    let s = sheet(&one.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(s.labels.len(), 1);
    assert_eq!(s.labels[0].text.position, at(200.0, 100.0));
}

#[test]
fn a_missing_manifest_sheet_cannot_place_a_different_sheet_with_the_same_name() {
    // The loaded child would appear unique if resolution ran a second time
    // after A/Child.SchDoc failed to load. It must stay an independent root.
    for reference in ["A/Child.SchDoc", "Child.SchDoc", r"X\Child.SchDoc"] {
        let top = schdoc(
            &[
                PAPER,
                &format!("|RECORD=15|UNIQUEID=U|NAME=Unit|FILENAME={reference}"),
            ],
            &[],
        );
        let design = project(
            &manifest("", &["B/Child.SchDoc", r"A\Child.SchDoc", "Top.SchDoc"]),
            &[
                ("B/Child.SchDoc", schdoc(&[PAPER], &[])),
                ("Top.SchDoc", top),
            ],
        );
        assert!(
            design
                .diagnostics
                .iter()
                .any(|d| d.code == "altium.project.missing-document")
        );
        let sch = design.schematic.unwrap();
        assert_eq!(sch.sheets[0].file_name, "B/Child.SchDoc", "{reference}");
        assert_eq!(sch.instances.len(), 2);
        assert!(
            sch.instances
                .iter()
                .all(|i| i.parent.is_none() && i.symbol.is_none()),
            "{reference}"
        );
    }
}

#[test]
fn a_unique_manifest_basename_can_place_a_sheet_in_a_subdirectory() {
    let top = schdoc(
        &[
            PAPER,
            "|RECORD=15|UNIQUEID=U|NAME=Unit|FILENAME=Child.SchDoc",
        ],
        &[],
    );
    let design = project(
        &manifest("", &[r"Lib\Child.SchDoc", "Top.SchDoc"]),
        &[
            ("Lib/Child.SchDoc", schdoc(&[PAPER], &[])),
            ("Top.SchDoc", top),
        ],
    );
    let sch = design.schematic.unwrap();
    assert_eq!(sch.sheets[0].file_name, "Top.SchDoc");
    let symbol = &sch.sheets[0].sheet_symbols[0];
    assert_eq!(symbol.file_name, "Lib/Child.SchDoc");
    assert_eq!(symbol.file_text.as_ref().unwrap().text, "Child.SchDoc");
    assert_eq!(sch.instances.len(), 2);
    assert_eq!(sch.instances[1].parent, Some(0));
    assert_eq!(sch.instances[1].sheet, 1);
    assert_eq!(sch.instances[1].path, "/U");
}

#[test]
fn a_sheet_symbol_naming_a_foreign_folder_still_finds_its_child() {
    // AL3: the child is listed first and its sheet symbol names `Lib\Child.SchDoc`, a folder
    // the project does not have. The unique base name still finds it, so the top sheet is the
    // root and the child is placed once, under it.
    let top = schdoc(
        &[
            PAPER,
            "|RECORD=15|LOCATION.X=100|LOCATION.Y=500|XSIZE=100|YSIZE=100|UNIQUEID=AAAA",
            "|RECORD=32|OWNERINDEX=1|TEXT=U_Child",
            "|RECORD=33|OWNERINDEX=1|TEXT=Lib\\Child.SchDoc",
        ],
        &[],
    );
    let child = schdoc(
        &[
            PAPER,
            "|RECORD=1|LIBREFERENCE=RES|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1|UNIQUEID=BBBB",
            "|RECORD=34|OWNERINDEX=1|TEXT=R1|LOCATION.X=100|LOCATION.Y=120|NAME=Designator",
        ],
        &[],
    );
    let d = project(
        &manifest("", &["Child.SchDoc", "Top.SchDoc"]),
        &[("Child.SchDoc", child), ("Top.SchDoc", top)],
    );
    let sch = d.schematic.unwrap();
    assert_eq!(sch.sheets[0].file_name, "Top.SchDoc");
    assert_eq!(sch.sheets[0].sheet_symbols[0].file_name, "Child.SchDoc");
    let instances: Vec<_> = sch
        .instances
        .iter()
        .map(|i| (i.path.as_str(), i.sheet))
        .collect();
    assert_eq!(instances.len(), 2, "{instances:?}");
    assert_eq!(instances[0], ("/", 0));
    assert_eq!(instances[1].1, 1);
}

#[test]
fn a_word_wrapped_frame_in_a_symbol_is_a_symbol_text_box() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=RES|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1|UNIQUEID=AAAA",
        "|RECORD=28|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=100|LOCATION.Y=100|CORNER.X=150|CORNER.Y=120|WORDWRAP=T|TEXT=inside the part",
    ]);
    let sym = &s.symbols[0];
    assert_eq!(sym.text_boxes.len(), 1, "{:?}", sym.fields);
    assert_eq!(sym.text_boxes[0].text.text, "inside the part");
    assert!(sym.fields.iter().all(|f| f.text.text != "inside the part"));
}

#[test]
fn a_port_whose_high_end_touches_a_pin_or_a_wire_middle_connects_there() {
    // A4-2: a port connects at the end where a pin, sheet entry, power port or any point of
    // a wire is, not only at a wire end.
    let pin_at_high = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=RES|LOCATION.X=300|LOCATION.Y=100|CURRENTPARTID=1",
        // Pointing left (180 degrees): its hot end is at (290, 100).
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=300|LOCATION.Y=100|PINLENGTH=10|PINCONGLOMERATE=2|NAME=2|DESIGNATOR=2",
        "|RECORD=18|NAME=SIG|LOCATION.X=250|LOCATION.Y=100|WIDTH=40",
    ]);
    assert_eq!(pin_at_high.symbols[0].pins[0].position, at(290.0, 100.0));
    let ends: Vec<_> = pin_at_high
        .labels
        .iter()
        .map(|l| (l.text.position, l.text.visible))
        .collect();
    assert_eq!(ends, [(at(290.0, 100.0), true)]);
    let wire_through_high = sheet(&[
        PAPER,
        "|RECORD=27|LOCATIONCOUNT=2|X1=290|Y1=150|X2=290|Y2=250",
        "|RECORD=18|NAME=SIG|LOCATION.X=250|LOCATION.Y=200|WIDTH=40",
    ]);
    let ends: Vec<_> = wire_through_high
        .labels
        .iter()
        .map(|l| (l.text.position, l.text.visible))
        .collect();
    assert_eq!(ends, [(at(290.0, 200.0), true)]);
    // A wire at the low end and a pin at the high end: both ends are joined.
    let both = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=RES|LOCATION.X=300|LOCATION.Y=100|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=300|LOCATION.Y=100|PINLENGTH=10|PINCONGLOMERATE=2|NAME=2|DESIGNATOR=2",
        "|RECORD=27|LOCATIONCOUNT=2|X1=200|Y1=100|X2=250|Y2=100",
        "|RECORD=18|NAME=SIG|LOCATION.X=250|LOCATION.Y=100|WIDTH=40",
    ]);
    let ends: Vec<_> = both
        .labels
        .iter()
        .map(|l| (l.text.position, l.text.visible))
        .collect();
    assert_eq!(ends, [(at(250.0, 100.0), true), (at(290.0, 100.0), false)]);
}

#[test]
fn nested_channel_repeats_report_hierarchy_limits() {
    let parent = |child: &str| {
        schdoc(
            &[
                PAPER,
                "|RECORD=15|LOCATION.X=600|LOCATION.Y=500|XSIZE=100|YSIZE=60|UNIQUEID=SYM",
                "|RECORD=32|OWNERINDEX=1|TEXT=Repeat(CH,1,256)",
                &format!("|RECORD=33|OWNERINDEX=1|TEXT={child}"),
            ],
            &[],
        )
    };
    let d = project(
        &manifest("", &["Top.SchDoc", "Mid.SchDoc", "Child.SchDoc"]),
        &[
            ("Top.SchDoc", parent("Mid.SchDoc")),
            ("Mid.SchDoc", parent("Child.SchDoc")),
            ("Child.SchDoc", schdoc(&[PAPER], &[])),
        ],
    );
    assert!(
        d.diagnostics
            .iter()
            .any(|d| d.code == "altium.sch.instance-limit")
    );
    let sch = d.schematic.unwrap();
    assert_eq!(sch.instances.len(), 3);
    assert!(sch.instances.iter().all(|i| i.parent.is_none()));
}

#[test]
fn a_part_in_an_alternate_display_mode_keeps_its_designator_and_parameters() {
    // AS5-1: designator and parameter records carry no display mode; they are the symbol's
    // fields in every mode. Drawn items still follow the mode.
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=AND|CURRENTPARTID=1|DISPLAYMODE=1|DISPLAYMODECOUNT=2",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|OWNERPARTDISPLAYMODE=1|NAME=A|DESIGNATOR=1",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|NAME=B|DESIGNATOR=2",
        "|RECORD=14|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=0|LOCATION.Y=0|CORNER.X=10|CORNER.Y=10",
        "|RECORD=34|OWNERINDEX=1|OWNERPARTID=-1|TEXT=U7|NAME=Designator",
        "|RECORD=41|OWNERINDEX=1|OWNERPARTID=-1|NAME=Comment|TEXT=74HC08",
    ]);
    let c = &s.symbols[0];
    assert_eq!(c.designator, "U7");
    assert_eq!(c.value, "74HC08");
    assert_eq!(c.fields.len(), 2);
    let pins: Vec<_> = c.pins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(pins, ["A"]);
    assert!(c.graphics.is_empty(), "{:?}", c.graphics);
}

#[test]
fn cached_and_inferred_automatic_junctions_match_without_recolouring_manual_dots() {
    let s = sheet(&[
        PAPER,
        "|RECORD=27|LINEWIDTH=2|COLOR=2232046|LOCATIONCOUNT=2|X1=520|Y1=290|X2=520|Y2=240",
        "|RECORD=27|LINEWIDTH=2|COLOR=2232046|LOCATIONCOUNT=2|X1=520|Y1=280|X2=530|Y2=280",
        "|RECORD=27|LINEWIDTH=2|COLOR=2232046|LOCATIONCOUNT=2|X1=520|Y1=270|X2=530|Y2=270",
        "|RECORD=29|INDEXINSHEET=-1|LOCATION.X=520|LOCATION.Y=280|COLOR=128",
        "|RECORD=29|INDEXINSHEET=7|LOCATION.X=520|LOCATION.Y=240|COLOR=128",
    ]);
    assert_eq!(s.junctions.len(), 3);
    for j in [&s.junctions[0], &s.junctions[2]] {
        assert_eq!(j.color, Some(ecad_model::geometry::Color::rgb(0, 0, 128)));
        assert_eq!(j.diameter, mil(60.0));
    }
    assert_eq!(
        s.junctions[1].color,
        Some(ecad_model::geometry::Color::rgb(128, 0, 0))
    );
    assert_eq!(s.junctions[1].diameter, mil(40.0));
}

#[test]
fn wire_tees_and_pins_on_wires_get_automatic_junctions() {
    // AS5-2: A T and a pin end on a wire's middle get a
    // dot; a crossing does not; a stored junction is not doubled.
    let s = sheet(&[
        PAPER,
        "|RECORD=27|LOCATIONCOUNT=2|X1=100|Y1=100|X2=200|Y2=100|COLOR=128",
        "|RECORD=27|LOCATIONCOUNT=2|X1=150|Y1=100|X2=150|Y2=50",
        "|RECORD=27|LOCATIONCOUNT=2|X1=180|Y1=150|X2=180|Y2=50",
        "|RECORD=27|LOCATIONCOUNT=2|X1=300|Y1=0|X2=300|Y2=100",
        "|RECORD=27|LOCATIONCOUNT=2|X1=300|Y1=50|X2=350|Y2=50",
        "|RECORD=29|LOCATION.X=300|LOCATION.Y=50",
        "|RECORD=1|LIBREFERENCE=R|CURRENTPARTID=1",
        // Pin body at (120, 140), 40 long pointing down: its end lands on (120, 100).
        "|RECORD=2|OWNERINDEX=7|OWNERPARTID=1|LOCATION.X=120|LOCATION.Y=140|PINLENGTH=40|PINCONGLOMERATE=3|NAME=1|DESIGNATOR=1",
    ]);
    let dots: Vec<_> = s.junctions.iter().map(|j| j.position).collect();
    assert_eq!(dots, [at(300.0, 50.0), at(120.0, 100.0), at(150.0, 100.0)]);
    assert!(s.junctions[1].color.is_some());
}

#[test]
fn schlib_symbols_list_their_other_parts() {
    // AS5-3: the sample's `Multipart 1` has 3 parts with two pins each.
    let bytes = std::fs::read("tests/samples/simple.SchLib").unwrap();
    let d = altium_tools::read_schlib("simple.SchLib", &bytes).unwrap();
    let sym = d
        .symbols
        .iter()
        .find(|s| s.lib_id == "Multipart 1")
        .expect("Multipart 1");
    assert_eq!((sym.unit, sym.unit_count), (1, 3));
    assert_eq!(sym.pins.len(), 2);
    let units: Vec<_> = sym
        .other_units
        .iter()
        .map(|u| (u.unit, u.pins.len()))
        .collect();
    assert_eq!(units, [(2, 2), (3, 2)]);
    let numbers: Vec<_> = sym
        .other_units
        .iter()
        .flat_map(|u| u.pins.iter().map(|p| p.number.as_str()))
        .chain(sym.pins.iter().map(|p| p.number.as_str()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(numbers.len(), 6, "{numbers:?}");
}

#[test]
fn net_labels_name_nets_ahead_of_power_ports_unless_the_project_says_otherwise() {
    // AS5-4: `PowerPortNamesTakePriority` off (Altium's default) or a lone sheet: labels win.
    assert!(
        design(&[PAPER])
            .schematic
            .unwrap()
            .labels_name_nets_before_power
    );
    let doc = || schdoc(&[PAPER], &[]);
    for (option, labels_first) in [
        ("HierarchyMode=1", true),
        ("HierarchyMode=1\nPowerPortNamesTakePriority=0", true),
        ("HierarchyMode=1\nPowerPortNamesTakePriority=1", false),
    ] {
        let d = project(&manifest(option, &["A.SchDoc"]), &[("A.SchDoc", doc())]);
        assert_eq!(
            d.schematic.unwrap().labels_name_nets_before_power,
            labels_first,
            "{option}"
        );
    }
}

#[test]
fn ports_do_not_name_nets_unless_the_project_allows_it() {
    // AS6-1: `AllowPortNetNames` and `NameNetsHierarchically` are off by default: a lone sheet
    // and a project without the keys carry Altium's defaults, the keys switch them on.
    let flags = |d: Design| {
        let s = d.schematic.unwrap();
        (s.ports_name_nets, s.higher_level_names_win)
    };
    assert_eq!(flags(design(&[PAPER])), (Some(false), Some(false)));
    let doc = || schdoc(&[PAPER], &[]);
    for (option, expected) in [
        ("HierarchyMode=1", (Some(false), Some(false))),
        (
            "AllowPortNetNames=0\nNameNetsHierarchically=0",
            (Some(false), Some(false)),
        ),
        ("AllowPortNetNames=1", (Some(true), Some(false))),
        (
            "AllowPortNetNames=T\nNameNetsHierarchically=0",
            (Some(true), Some(false)),
        ),
        ("NameNetsHierarchically=1", (Some(false), Some(true))),
        (
            "AllowPortNetNames=1\nNameNetsHierarchically=1",
            (Some(true), Some(true)),
        ),
    ] {
        let d = project(&manifest(option, &["A.SchDoc"]), &[("A.SchDoc", doc())]);
        assert_eq!(flags(d), expected, "{option}");
    }
    let prj =
        altium_tools::parse_prjpcb("[Design]\nAllowPortNetNames=1\nNameNetsHierarchically=1\n");
    assert!(prj.allow_port_net_names && prj.name_nets_hierarchically);
    let prj = altium_tools::parse_prjpcb("[Design]\nAllowPortNetNames=0\n");
    assert!(!prj.allow_port_net_names && !prj.name_nets_hierarchically);
}

#[test]
fn pin_inside_and_outside_symbols_and_low_input_clocks() {
    use ecad_model::geometry::Shape;
    use ecad_model::schematic::PinDecoration;
    // AS5-5: a clock with an active-low input is the model's `ClockLow`. AS5-7: Outside 6
    // alone is the non-logic cross; other Inside / Outside symbols are drawn as graphics.
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|NAME=CLK|DESIGNATOR=1|SYMBOL_OUTEREDGE=4|SYMBOL_INNEREDGE=3",
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|NAME=NC|DESIGNATOR=2|SYMBOL_OUTER=6",
        // Pin pointing right from (100, 100): Schmitt inside the body (to the left).
        "|RECORD=2|OWNERINDEX=1|OWNERPARTID=1|LOCATION.X=100|LOCATION.Y=100|PINLENGTH=30|NAME=S|DESIGNATOR=3|SYMBOL_INNER=13|SYMBOL_OUTER=5",
    ]);
    let c = &s.symbols[0];
    let decorations: Vec<_> = c.pins.iter().map(|p| p.decoration).collect();
    assert_eq!(
        decorations,
        [
            PinDecoration::ClockLow,
            PinDecoration::NonLogic,
            PinDecoration::Line
        ]
    );
    // Schmitt: two polylines left of the body edge; analog: one polyline right of it.
    assert_eq!(c.graphics.len(), 3, "{:?}", c.graphics);
    let xs = |g: &ecad_model::schematic::SchGraphic| match &g.shape {
        Shape::Polyline { points } => (
            points.iter().map(|p| p.x).min().unwrap(),
            points.iter().map(|p| p.x).max().unwrap(),
        ),
        other => panic!("{other:?}"),
    };
    let body = at(100.0, 100.0).x;
    assert!(xs(&c.graphics[0]).1 < body && xs(&c.graphics[1]).1 < body);
    assert!(xs(&c.graphics[2]).0 > body);
}

#[test]
fn transparent_solid_fills_are_half_opaque() {
    use ecad_model::geometry::{Color, Fill};
    // AS5-6: ISSOLID with TRANSPARENT is drawn at 50 % alpha.
    let s = sheet(&[
        PAPER,
        "|RECORD=14|LOCATION.X=10|LOCATION.Y=10|CORNER.X=20|CORNER.Y=20|ISSOLID=T|TRANSPARENT=T|AREACOLOR=255",
        "|RECORD=14|LOCATION.X=10|LOCATION.Y=10|CORNER.X=20|CORNER.Y=20|ISSOLID=T|AREACOLOR=255",
    ]);
    assert_eq!(s.graphics[0].fill, Fill::Color(Color::rgba(255, 0, 0, 128)));
    assert_eq!(s.graphics[1].fill, Fill::Color(Color::rgb(255, 0, 0)));
}

#[test]
fn bus_entries_get_no_junction_dot() {
    // AS6-2: a bus entry ends inside its bus; Altium draws no dot there (KiCad's
    // `AllowsExplicitJunction` refuses one too). A bus ending on the middle of another bus is a
    // real fork and keeps its dot.
    let line = |record: u8, a: (i32, i32), b: (i32, i32)| {
        format!(
            "|RECORD={record}|LOCATIONCOUNT=2|X1={}|Y1={}|X2={}|Y2={}",
            a.0, a.1, b.0, b.1
        )
    };
    let entry = |a: (i32, i32), b: (i32, i32)| {
        format!(
            "|RECORD=37|LOCATION.X={}|LOCATION.Y={}|CORNER.X={}|CORNER.Y={}",
            a.0, a.1, b.0, b.1
        )
    };
    let records = [
        PAPER.to_owned(),
        line(26, (470, 400), (470, 300)),
        entry((470, 370), (480, 380)),
        entry((470, 350), (480, 360)),
        line(27, (480, 380), (520, 380)),
        line(27, (480, 360), (520, 360)),
    ];
    let s = sheet(&records.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(s.bus_entries.len(), 2);
    assert!(s.junctions.is_empty(), "{:?}", s.junctions);
    let mut fork = records.to_vec();
    fork.push(line(26, (470, 330), (400, 330)));
    let s = sheet(&fork.iter().map(String::as_str).collect::<Vec<_>>());
    let dots: Vec<Point> = s.junctions.iter().map(|j| j.position).collect();
    assert_eq!(dots, [at(470.0, 330.0)]);
}

#[test]
fn pin_ends_meet_wires_on_fractional_grids() {
    // AS6-5: a pin's connection end is its location plus its length, summed before rounding as
    // the wire end Altium stores there. Rounding the two apart misses the wire by 1 nm.
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.X_FRAC=10|LOCATION.Y=100|PINLENGTH=20|PINLENGTH_FRAC=30|NAME=A|DESIGNATOR=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=90|LOCATION.Y_FRAC=10|PINLENGTH=20|PINLENGTH_FRAC=30|PINCONGLOMERATE=3|NAME=B|DESIGNATOR=2",
        "|RECORD=27|LOCATIONCOUNT=2|X1=120|X1_FRAC=40|Y1=100|X2=150|Y2=100",
        "|RECORD=27|LOCATIONCOUNT=2|X1=100|Y1=69|Y1_FRAC=99980|X2=100|Y2=50",
        // A port whose far end lands on a fractional wire end.
        "|RECORD=18|NAME=P|LOCATION.X=200|LOCATION.X_FRAC=10|LOCATION.Y=200|WIDTH=20|WIDTH_FRAC=30|STYLE=3|IOTYPE=3",
        "|RECORD=27|LOCATIONCOUNT=2|X1=220|X1_FRAC=40|Y1=200|X2=250|Y2=200",
    ]);
    let pins = &s.symbols[0].pins;
    assert_eq!(pins[0].position, s.wires[0].points[0]);
    assert_eq!(pins[1].position, s.wires[1].points[0]);
    let port = s.labels.iter().find(|l| l.text.text == "P").unwrap();
    assert_eq!(port.text.position, s.wires[2].points[0]);
}

#[test]
fn a_pin_keeps_its_colour() {
    // AS6-9: a pin's `COLOR` (BGR) reaches the model; absent is black like every Altium colour.
    use ecad_model::geometry::Color;
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U|LOCATION.X=100|LOCATION.Y=100|CURRENTPARTID=1",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=100|PINLENGTH=10|NAME=A|DESIGNATOR=1|COLOR=16711680",
        "|RECORD=2|OWNERINDEX=1|LOCATION.X=100|LOCATION.Y=110|PINLENGTH=10|NAME=B|DESIGNATOR=2",
    ]);
    let pins = &s.symbols[0].pins;
    assert_eq!(pins[0].color, Some(Color::rgb(0, 0, 255)));
    assert_eq!(pins[1].color, Some(Color::rgb(0, 0, 0)));
}

#[test]
fn repeated_channels_are_bounded_per_sheet() {
    // AS6-3: every `Repeat(X,0,1023)` symbol makes 1024 channels; their total per sheet is
    // bounded, and the symbols past the budget stay single with one warning.
    let mut rows = vec![PAPER.to_owned()];
    for i in 0..10 {
        let owner = rows.len();
        rows.push(format!(
            "|RECORD=15|LOCATION.X=600|LOCATION.Y=500|XSIZE=100|YSIZE=60|UNIQUEID=S{i}"
        ));
        rows.push(format!(
            "|RECORD=32|OWNERINDEX={owner}|TEXT=Repeat(A{i},0,1023)"
        ));
        rows.push(format!("|RECORD=33|OWNERINDEX={owner}|TEXT=Child.SchDoc"));
    }
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let d = project(
        &manifest("", &["Top.SchDoc"]),
        &[("Top.SchDoc", schdoc(&rows, &[]))],
    );
    let symbols = d.schematic.unwrap().sheets[0].sheet_symbols.len();
    assert_eq!(symbols, 4 * 1024 + 6);
    let limits = d
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.sch.repeat-limit")
        .count();
    assert_eq!(limits, 1, "{:?}", d.diagnostics);
}

#[test]
fn schlib_side_streams_ignore_entries_without_a_pin() {
    // AS6-4: side stream entries for pin ordinals the symbol does not have are not inflated,
    // and all side streams of a library share one inflate budget.
    let wide_entry = |text: &str, size: usize| {
        let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut entry = u32::try_from(wide.len()).unwrap().to_le_bytes().to_vec();
        entry.extend(&wide);
        entry.resize(size.max(entry.len()), 0);
        entry
    };
    let library = |side: &[u8]| {
        let data = text_records(&[
            "|RECORD=1|LIBREFERENCE=U",
            "|RECORD=2|LOCATION.X=0|LOCATION.Y=0|PINLENGTH=10|NAME=cut|DESIGNATOR=1",
        ]);
        let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        file.create_storage("/U").unwrap();
        file.create_stream("/U/Data")
            .unwrap()
            .write_all(&data)
            .unwrap();
        file.create_stream("/U/PinWideText")
            .unwrap()
            .write_all(side)
            .unwrap();
        altium_tools::read_schlib("lib.SchLib", &file.into_inner().into_inner()).unwrap()
    };
    let limited = |d: &Design| {
        d.diagnostics
            .iter()
            .any(|d| d.code == "altium.sch.pin-side-stream-limit")
    };
    // 100 MiB of entries for pins 1.. that do not exist: none is inflated, so none is charged.
    let big = wide_entry("|NAME=ghost", 1_000_000);
    let mut side = text_records(&["|HEADER=PinWideText|Weight=1"]);
    let ghost = pin_side_record(1, &big);
    for _ in 0..100 {
        side.extend(&ghost);
    }
    side.extend(pin_side_record(0, &wide_entry("|NAME=Full", 0)));
    let d = library(&side);
    assert!(!limited(&d), "{:?}", d.diagnostics);
    assert_eq!(d.symbols[0].pins[0].name, "Full");
    // 100 MiB of entries for an existing pin run past the budget and are reported.
    let mut side = text_records(&["|HEADER=PinWideText|Weight=1"]);
    let real = pin_side_record(0, &big);
    for _ in 0..100 {
        side.extend(&real);
    }
    let d = library(&side);
    assert!(limited(&d), "{:?}", d.diagnostics);
}

#[test]
fn port_placement_does_not_scan_every_wire_per_port() {
    // AS6-10: each port end is looked up in a per-sheet index, not checked against every wire,
    // pin and label. 16 000 wires and ports took about 10 s in release when scanned (and far
    // longer in a debug build); indexed they take well under a second.
    const N: i32 = 16_000;
    let mut rows = vec![PAPER.to_owned()];
    for i in 0..N {
        let y = 10 * i;
        rows.push(format!(
            "|RECORD=27|LOCATIONCOUNT=2|X1=100|Y1={y}|X2=150|Y2={y}"
        ));
    }
    for i in 0..N {
        let y = 10 * i;
        rows.push(format!(
            "|RECORD=18|NAME=P{i}|LOCATION.X=150|LOCATION.Y={y}|WIDTH=50|STYLE=3"
        ));
    }
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let bytes = schdoc(&rows, &[]);
    let started = std::time::Instant::now();
    let s = altium_tools::read_schdoc("test.SchDoc", &bytes)
        .unwrap()
        .schematic
        .unwrap()
        .sheets
        .remove(0);
    let elapsed = started.elapsed();
    assert_eq!(s.labels.len(), usize::try_from(N).unwrap());
    // Every port is wired at its low end only.
    assert!(
        s.labels
            .iter()
            .all(|l| l.text.visible && l.text.rotation.abs() < 1e-9)
    );
    assert!(elapsed.as_secs() < 10, "{elapsed:?}");
}
