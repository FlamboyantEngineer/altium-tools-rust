//! Schematic records: long outlines, omitted flags, parameters and their texts, images.

use std::io::{Cursor, Write};

use ecad_model::Design;
use ecad_model::geometry::{Point, Shape, mil};
use ecad_model::schematic::{LabelKind, Sheet};

fn records(rows: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for row in rows {
        out.extend(u32::try_from(row.len() + 1).unwrap().to_le_bytes());
        out.extend(row);
        out.push(0);
    }
    out
}

fn document(rows: &[Vec<u8>], storage: &[u8]) -> Design {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let mut all =
        vec![b"|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0".to_vec()];
    all.extend(rows.iter().cloned());
    let mut stream = file.create_stream("FileHeader").unwrap();
    stream.write_all(&records(&all)).unwrap();
    drop(stream);
    if !storage.is_empty() {
        let mut stream = file.create_stream("Storage").unwrap();
        stream.write_all(storage).unwrap();
    }
    let bytes = file.into_inner().into_inner();
    altium_tools::read_schdoc("test.SchDoc", &bytes).unwrap()
}

fn design(rows: &[&str]) -> Design {
    let rows: Vec<Vec<u8>> = rows.iter().map(|r| r.as_bytes().to_vec()).collect();
    document(&rows, &[])
}

fn sheet(rows: &[&str]) -> Sheet {
    design(rows).schematic.unwrap().sheets.remove(0)
}

fn texts(sheet: &Sheet) -> Vec<&str> {
    sheet.texts.iter().map(|t| t.text.as_str()).collect()
}

/// A point in schematic units of 10 mil.
fn at(x: f64, y: f64) -> Point {
    Point::new(mil(x * 10.0), mil(y * 10.0))
}

const PAPER: &str = "|RECORD=31|FONTIDCOUNT=1|FONTNAME1=Times New Roman|SIZE1=10|BORDERON=T";

/// A record with `count` vertices as Altium numbers them, the first 50 apart from the rest.
fn vertices(kind: u8, count: u32) -> String {
    use std::fmt::Write;
    let mut out = format!(
        "|RECORD={kind}|LOCATIONCOUNT=50|EXTRALOCATIONCOUNT={}",
        count - 50
    );
    for i in 1..=count {
        let extra = if i > 50 { "E" } else { "" };
        write!(out, "|{extra}X{i}={}|{extra}Y{i}={}", i * 10, 500 + i % 2).unwrap();
    }
    out + "|EX52_FRAC=50000"
}

#[test]
fn vertices_past_the_fiftieth_are_read() {
    let s = sheet(&[
        PAPER,
        &vertices(27, 52),
        &vertices(26, 60),
        &vertices(7, 60),
    ]);
    let wire = &s.wires[0].points;
    assert_eq!(wire.len(), 52);
    assert_eq!(wire[49], at(500.0, 500.0));
    assert_eq!(wire[50], at(510.0, 501.0));
    assert_eq!(wire[51], at(520.5, 500.0));
    assert_eq!(s.buses[0].points.len(), 60);
    let logo = &s.graphics[0].shape;
    assert!(matches!(logo, Shape::Polygon(_)), "{logo:?}");
    assert_eq!(logo.bbox().max, at(600.0, 501.0));
}

#[test]
fn a_hostile_vertex_count_is_bounded_by_the_record() {
    let huge = "|RECORD=27|LOCATIONCOUNT=50|EXTRALOCATIONCOUNT=9223372036854775807|EX51=7";
    let s = sheet(&[PAPER, huge]);
    assert!(s.wires[0].points.len() < 10, "{}", s.wires[0].points.len());
}

#[test]
fn flags_altium_leaves_out_are_false() {
    let s = sheet(&[
        "|RECORD=31|FONTIDCOUNT=1|FONTNAME1=Arial|SIZE1=10|SHEETSTYLE=5",
        "|RECORD=22|LOCATION.X=10|LOCATION.Y=10",
        "|RECORD=22|LOCATION.X=20|LOCATION.Y=10|SYMBOL=Thin Cross|ISACTIVE=T|SUPPRESSALL=T",
        // Active, one kind only; then switched off, everything and one kind.
        "|RECORD=22|LOCATION.X=30|LOCATION.Y=10|SYMBOL=Thin Cross|ISACTIVE=T\
         |ERRORKINDSETTOSUPPRESS=Nets with no driving source",
        "|RECORD=22|LOCATION.X=40|LOCATION.Y=10|SYMBOL=Thin Cross|SUPPRESSALL=T",
        "|RECORD=22|LOCATION.X=50|LOCATION.Y=10|SYMBOL=Thin Cross|ERRORKINDSETTOSUPPRESS=Other",
    ]);
    assert!(!s.frame.as_ref().unwrap().border);
    assert_eq!(s.no_connects, [at(10.0, 10.0), at(20.0, 10.0)]);
    let marks: Vec<_> = s
        .labels
        .iter()
        .map(|l| {
            let off = l.parameters.get("IsActive").map(String::as_str);
            (l.text.position, l.parameters["NoErc"].as_str(), off)
        })
        .collect();
    assert_eq!(
        marks,
        [
            (at(30.0, 10.0), "Nets with no driving source", None),
            (at(40.0, 10.0), "All", Some("F")),
            (at(50.0, 10.0), "Other", Some("F")),
        ]
    );
    assert!(sheet(&[PAPER]).frame.unwrap().border);
}

#[test]
fn repeated_directive_parameters_are_all_kept() {
    let children = [
        "|RECORD=41|OWNERINDEX=1|NAME=Rule|TEXT=Width Constraint|ISHIDDEN=T",
        "|RECORD=41|OWNERINDEX=1|NAME=Rule 2|TEXT=named so|ISHIDDEN=T",
        "|RECORD=41|OWNERINDEX=1|NAME=RULE|TEXT=Clearance Constraint|ISHIDDEN=T",
        "|RECORD=41|OWNERINDEX=1|NAME=ClassName|TEXT=HV|ISHIDDEN=T",
        "|RECORD=41|OWNERINDEX=1|NAME=ClassName|TEXT=PWR|ISHIDDEN=T",
    ];
    let expected = [
        ("ClassName", "HV"),
        ("ClassName 2", "PWR"),
        ("RULE 3", "Clearance Constraint"),
        ("Rule", "Width Constraint"),
        ("Rule 2", "named so"),
    ];
    let expected: std::collections::BTreeMap<String, String> = expected
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    for owner in [
        "|RECORD=43|NAME=PS|LOCATION.X=1|LOCATION.Y=1",
        "|RECORD=225|LOCATION.X=1|LOCATION.Y=1|CORNER.X=9|CORNER.Y=9",
    ] {
        let mut rows = vec![PAPER, owner];
        rows.extend(children);
        let s = sheet(&rows);
        let parameters = if owner.contains("=43") {
            &s.labels[0].parameters
        } else {
            &s.areas[0].parameters
        };
        assert_eq!(*parameters, expected);
    }
}

#[test]
fn names_are_shown_with_computed_values() {
    let s = sheet(&[
        PAPER,
        "|RECORD=41|NAME=Rev|TEXT==A|LOCATION.X=10|LOCATION.Y=10|SHOWNAME=T",
        "|RECORD=41|NAME=A|TEXT==B|LOCATION.X=10|LOCATION.Y=20",
        "|RECORD=41|NAME=B|TEXT=7|ISHIDDEN=T",
        "|RECORD=41|NAME=It's|TEXT==A+'/'+B|LOCATION.X=10|LOCATION.Y=30|SHOWNAME=T",
        "|RECORD=41|NAME=Doc|TEXT==DocumentName|LOCATION.X=10|LOCATION.Y=40|SHOWNAME=T",
        "|RECORD=43|NAME=PS|LOCATION.X=1|LOCATION.Y=1",
        // A set's own values come first, also those of later records.
        "|RECORD=41|OWNERINDEX=6|NAME=P|TEXT==Q|LOCATION.X=10|LOCATION.Y=50|SHOWNAME=T",
        "|RECORD=41|OWNERINDEX=6|NAME=R|TEXT=='it''s '+b|LOCATION.X=10|LOCATION.Y=60",
        "|RECORD=41|OWNERINDEX=6|NAME=Q|TEXT==B|ISHIDDEN=T",
        "|RECORD=41|OWNERINDEX=6|NAME=B|TEXT=own|ISHIDDEN=T",
        // Loops and unknown names stay as written.
        "|RECORD=41|OWNERINDEX=6|NAME=Loop|TEXT==Loop|LOCATION.X=10|LOCATION.Y=70|SHOWNAME=T",
        "|RECORD=41|OWNERINDEX=6|NAME=U|TEXT==B+Unknown|LOCATION.X=10|LOCATION.Y=80|SHOWNAME=T",
        "|RECORD=41|NAME=Bad|TEXT==A+|LOCATION.X=10|LOCATION.Y=90|SHOWNAME=T",
    ]);
    assert_eq!(
        texts(&s),
        [
            "Rev: 7",
            "7",
            "It's: 7/7",
            "Doc: test.SchDoc",
            "P: own",
            "it's own",
            "=Loop",
            "=B+Unknown",
            "=A+",
        ]
    );
}

#[test]
fn sheet_parameters_may_name_the_sheet_and_sit_at_its_edge() {
    let s = sheet(&[
        PAPER,
        "|RECORD=41|OWNERINDEX=0|NAME=Title|TEXT=T1|LOCATION.X=10|LOCATION.Y=10",
        "|RECORD=41|NAME=Zero|TEXT=edge|LOCATION.Y=20",
        "|RECORD=41|NAME=Frac|TEXT=near|LOCATION.X_FRAC=50000",
        "|RECORD=41|NAME=Nowhere|TEXT=unplaced",
    ]);
    assert_eq!(s.title_block["Title"], "T1");
    assert_eq!(texts(&s), ["T1", "edge", "near"]);
    assert_eq!(s.texts[1].position, at(0.0, 20.0));
    assert_eq!(s.texts[2].position, at(0.5, 0.0));
}

#[test]
fn shown_parameters_of_sheet_symbols_ports_and_templates_are_drawn() {
    let d = design(&[
        PAPER,
        "|RECORD=15|LOCATION.X=100|LOCATION.Y=100|XSIZE=10|YSIZE=10",
        "|RECORD=41|OWNERINDEX=1|NAME=Variant|TEXT=A|SHOWNAME=T|LOCATION.X=100|LOCATION.Y=110",
        "|RECORD=41|OWNERINDEX=1|NAME=Secret|TEXT=x|ISHIDDEN=T|LOCATION.X=100|LOCATION.Y=110",
        "|RECORD=18|NAME=P|WIDTH=20|LOCATION.X=10|LOCATION.Y=30",
        "|RECORD=41|OWNERINDEX=4|NAME=N|TEXT=on port|LOCATION.X=100|LOCATION.Y=120",
        "|RECORD=39|FILENAME=x.SchDot",
        "|RECORD=41|OWNERINDEX=6|NAME=N|TEXT=on template|LOCATION.X=100|LOCATION.Y=130",
        "|RECORD=4|OWNERINDEX=1|TEXT=stray|LOCATION.X=100|LOCATION.Y=130",
    ]);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    assert_eq!(texts(s), ["Variant: A", "on port", "on template"]);
    assert_eq!(s.texts[0].position, at(100.0, 110.0));
    assert!(s.title_block.is_empty(), "{:?}", s.title_block);
    let messages: Vec<&str> = d.diagnostics.iter().map(|g| g.message.as_str()).collect();
    assert_eq!(
        messages,
        ["1 record(s) of kind 4 (part of a sheet symbol) not shown"]
    );
}

#[test]
fn a_hidden_pin_has_no_marks() {
    let pin = |flags: u8| {
        format!(
            "|RECORD=2|OWNERINDEX=1|DESIGNATOR=1|NAME=A|PINLENGTH=20|PINCONGLOMERATE={flags}\
             |SYMBOL_OUTER=33|SYMBOL_INNER=13|LOCATION.X=100|LOCATION.Y=100"
        )
    };
    let graphics = |flags| {
        let s = sheet(&[PAPER, "|RECORD=1|LIBREFERENCE=U", &pin(flags)]);
        (s.symbols[0].pins[0].hidden, s.symbols[0].graphics.len())
    };
    assert_eq!(graphics(4), (true, 0));
    assert_eq!(graphics(0), (false, 4));
}

#[test]
fn pin_name_overbars_use_the_models_markup() {
    let s = sheet(&[
        PAPER,
        "|RECORD=1|LIBREFERENCE=U",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=1|NAME=R\E\S\E\T\",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=2|NAME=S\M\B\A\/F\L\T\",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=3|NAME=A\B",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=4|NAME=D{0}\",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=5|NAME=PLAIN",
        r"|RECORD=2|OWNERINDEX=1|DESIGNATOR=6|NAME=V\S\|ELECTRICAL=7|PINCONGLOMERATE=4",
        r"|RECORD=25|LOCATION.X=1|LOCATION.Y=1|TEXT=C\S\",
    ]);
    let pins = &s.symbols[0].pins;
    let names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "~{RESET}",
            "~{SMBA}/~{FLT}",
            "~{A}B",
            r"D{0}\",
            "PLAIN",
            "~{VS}"
        ]
    );
    // Net names keep Altium's spelling, and a hidden power pin still joins its net.
    assert_eq!(s.labels[0].text.text, r"C\S\");
    let nets: Vec<Option<&str>> = pins.iter().map(|p| p.hidden_net.as_deref()).collect();
    assert_eq!(nets, [None, None, None, None, None, Some(r"V\S\")]);
}

fn stored(name: &[u8], data: &[u8]) -> Vec<u8> {
    let z = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
    let mut body = vec![0xD0, u8::try_from(name.len()).unwrap()];
    body.extend(name);
    body.extend(u32::try_from(z.len()).unwrap().to_le_bytes());
    body.extend(z);
    let mut out = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
    out.extend(body);
    out
}

#[test]
fn an_image_is_found_by_its_name_in_the_systems_code_page() {
    // "логотип.png" in code page 1251, with its UTF-8 twin.
    let ansi = b"C:\\\xeb\xee\xe3\xee\xf2\xe8\xef.png";
    let image = |ansi: &[u8]| {
        let mut row = b"|RECORD=30|CORNER.X=10|CORNER.Y=10|EMBEDIMAGE=T|%UTF8%FILENAME=".to_vec();
        row.extend("C:\\логотип.png".as_bytes());
        row.extend(b"|FileName=");
        row.extend(ansi);
        row
    };
    let mut storage = records(&[b"|HEADER=Icon storage".to_vec()]);
    storage.extend(stored(ansi, b"\x89PNG..."));
    let d = document(&[PAPER.into(), image(ansi)], &storage);
    let sheet = |d: &Design| d.schematic.as_ref().unwrap().sheets[0].clone();
    assert_eq!(sheet(&d).images.len(), 1);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    // One that is really missing is not called a linked image.
    let d = document(&[PAPER.into(), image(b"C:\\else.png")], &storage);
    assert!(sheet(&d).images.is_empty(), "{:?}", d.diagnostics);
    assert_eq!(d.diagnostics[0].code, "altium.sch.image-missing");
    assert_eq!(
        d.diagnostics[0].message,
        "1 image(s) without usable data among the embedded files: C:\\логотип.png"
    );
}

#[test]
fn an_embedded_image_of_another_format_is_kept_and_reported() {
    let mut storage = records(&[b"|HEADER=Icon storage".to_vec()]);
    storage.extend(stored(b"a.emf", b"\x01\x00\x00\x00emf"));
    let row = b"|RECORD=30|CORNER.X=10|CORNER.Y=10|EMBEDIMAGE=T|FILENAME=a.emf".to_vec();
    let d = document(&[PAPER.into(), row], &storage);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    assert_eq!(s.images[0].mime, "application/octet-stream");
    assert_eq!(d.diagnostics.len(), 1, "{:?}", d.diagnostics);
    assert_eq!(d.diagnostics[0].code, "altium.sch.image-unreadable");
    assert!(
        d.diagnostics[0].message.ends_with(": a.emf"),
        "{:?}",
        d.diagnostics
    );
}

#[test]
fn curves_with_odd_vertex_counts_reach_their_last_vertex() {
    let d = design(&[
        PAPER,
        "|RECORD=5|LOCATIONCOUNT=2|X1=1|Y1=1|X2=9|Y2=9",
        "|RECORD=5|LOCATIONCOUNT=3|X1=1|Y1=1|X2=9|Y2=9|X3=20|Y3=1",
        "|RECORD=5|LOCATIONCOUNT=6|X1=1|Y1=1|X2=9|Y2=9|X3=20|Y3=1|X4=30|Y4=1|X5=40|Y5=9|X6=50|Y6=1",
        "|RECORD=5|LOCATIONCOUNT=1|X1=1|Y1=1",
    ]);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    let ends: Vec<(usize, Point)> = s
        .graphics
        .iter()
        .map(|g| match &g.shape {
            Shape::Polyline { points } => (points.len(), *points.last().unwrap()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        ends,
        [(2, at(9.0, 9.0)), (3, at(20.0, 1.0)), (19, at(50.0, 1.0))]
    );
    assert_eq!(
        d.diagnostics[0].message,
        "1 record(s) of kind 5 (curve with fewer than two points) not shown"
    );
}

/// Wires that all cross each other, `n` of them, with `step` more run for each next one.
fn diagonals(n: i64, step: i64) -> Design {
    let mut rows = vec![PAPER.to_owned()];
    for i in 0..n {
        rows.push(format!(
            "|RECORD=27|LOCATIONCOUNT=2|X1={i}|Y1=0|X2={}|Y2=99991",
            i + 50_000 + i * step
        ));
    }
    // A wire that ends on the middle of the first diagonal (x = 0..50000, y = 0..99991).
    rows.push("|RECORD=27|LOCATIONCOUNT=2|X1=25000|Y1=49995|Y1_FRAC=50000|X2=25000|Y2=-9".into());
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    design(&rows)
}

#[test]
fn junctions_do_not_compare_every_end_with_every_diagonal() {
    let start = std::time::Instant::now();
    let d = diagonals(40_000, 0);
    let took = start.elapsed();
    assert!(took.as_secs() < 20, "{took:?}");
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    let tee = at(25_000.0, 49_995.5);
    assert!(s.junctions.iter().any(|j| j.position == tee));
}

#[test]
fn too_many_directions_of_wires_are_reported() {
    let codes =
        |d: &Design| -> Vec<String> { d.diagnostics.iter().map(|g| g.code.clone()).collect() };
    assert_eq!(codes(&diagonals(3000, 1)), ["altium.sch.junction-limit"]);
    assert!(codes(&diagonals(300, 1)).is_empty(), "300 directions");
}

#[test]
fn sheet_entries_keep_their_kind() {
    // The unhandled children of a sheet symbol are counted, its own parts are not.
    let d = design(&[
        PAPER,
        "|RECORD=15|LOCATION.X=100|LOCATION.Y=100|XSIZE=10|YSIZE=10",
        "|RECORD=16|OWNERINDEX=1|NAME=E",
        "|RECORD=32|OWNERINDEX=1|TEXT=Sub",
        "|RECORD=33|OWNERINDEX=1|TEXT=Sub.SchDoc",
    ]);
    let s = &d.schematic.as_ref().unwrap().sheets[0];
    assert_eq!(s.sheet_symbols[0].pins[0].kind, LabelKind::SheetPin);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
}
