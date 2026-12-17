//! Schematic record semantics on synthetic documents: ownership, defaults, bounds and
//! diagnostics.

use std::io::{Cursor, Write};

use ecad_model::Design;
use ecad_model::geometry::{Point, mil};
use ecad_model::schematic::Sheet;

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
    assert!(s.texts.is_empty());
}
