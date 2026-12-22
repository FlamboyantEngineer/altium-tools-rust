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
