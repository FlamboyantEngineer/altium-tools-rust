//! Authored sheet coordinates, terminal artwork and additional-list ownership.

mod source;

use std::io::{Cursor, Write};

use ecad_model::geometry::{Color, Fill, HAlign, Point, Shape, VAlign, mil};
use ecad_model::schematic::{LabelKind, Sheet};

fn read(main: &[&str], extra: &[&str]) -> Sheet {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (name, rows) in [("FileHeader", main), ("Additional", extra)] {
        let mut stream = file.create_stream(name).unwrap();
        for record in std::iter::once("|HEADER=Test").chain(rows.iter().copied()) {
            stream
                .write_all(&u32::try_from(record.len() + 1).unwrap().to_le_bytes())
                .unwrap();
            stream.write_all(record.as_bytes()).unwrap();
            stream.write_all(&[0]).unwrap();
        }
    }
    altium_tools::read_schdoc("example.SchDoc", &file.into_inner().into_inner())
        .unwrap()
        .schematic
        .unwrap()
        .sheets
        .remove(0)
}

fn at(x: f64, y: f64) -> Point {
    Point::new(mil(x * 10.0), mil(y * 10.0))
}

const PAPER: &str = "|RECORD=31|FONTIDCOUNT=2|FONTNAME1=Times New Roman|SIZE1=10|FONTNAME2=Times New Roman|SIZE2=10|BOLD2=T|AREACOLOR=16317695|VISIBLEGRIDON=T|VISIBLEGRIDSIZE=10";

#[test]
fn altium_saved_blanket_keeps_its_area_color_without_a_solid_fill_flag() {
    let sheet = read(
        &[PAPER],
        &[
            "|RECORD=225|COLOR=30940|AREACOLOR=11978970|LINESTYLE=1|LOCATIONCOUNT=4|X1=40|Y1=90|X2=90|Y2=90|X3=90|Y3=10|X4=40|Y4=10",
        ],
    );
    let area = &sheet.areas[0];
    assert_eq!(area.graphic.stroke.color, Some(Color::rgb(220, 120, 0)));
    assert_eq!(area.graphic.fill, Fill::Color(Color::rgb(218, 200, 182)));
}

#[test]
fn altium_saved_class_directives_have_an_upright_info_mark_and_caption() {
    let sheet = read(
        &[
            PAPER,
            "|RECORD=43|LOCATION.X=60|LOCATION.Y=90|NAME=Group|ORIENTATION=1|COLOR=30940",
            "|RECORD=41|OWNERINDEX=1|NAME=ClassName|TEXT=Group|ISHIDDEN=T|COLOR=128",
            "|RECORD=43|LOCATION.X=60|LOCATION.Y=10|NAME=Group|ORIENTATION=3|COLOR=30940",
            "|RECORD=41|OWNERINDEX=3|NAME=ClassName|TEXT=Group|ISHIDDEN=T|COLOR=128",
        ],
        &[],
    );
    assert!(sheet.texts.is_empty(), "hidden parameter children");
    for (index, y, sign) in [(0, 90.0, 1), (1, 10.0, -1)] {
        let label = &sheet.labels[index];
        let anchor = at(60.0, y);
        assert_eq!(label.text.position, anchor);
        assert_eq!(label.parameters["ClassName"], "Group");
        assert!(label.text.visible);
        assert_eq!(label.text.text, "Group");
        assert_eq!(label.text.style.color, Some(Color::rgb(220, 120, 0)));
        let [stem, ring, body, dot] = &label.graphics[..] else {
            panic!("expected stem, circle and i")
        };
        assert!(
            label
                .graphics
                .iter()
                .all(|g| g.stroke.color == label.text.style.color)
        );
        let Shape::Circle { center, radius } = ring.shape else {
            panic!("missing ring")
        };
        assert_eq!(center.x, anchor.x);
        assert!((center.y - anchor.y) * sign > radius);
        assert!(
            matches!(&stem.shape, Shape::Polyline { points } if points == &[anchor, Point::new(center.x, center.y - sign * radius)])
        );
        assert!(
            dot.shape.bbox().min.y > body.shape.bbox().max.y,
            "upright i"
        );
        assert!(label.length.unwrap() > (center.y - anchor.y).abs() + radius);
    }
}

#[test]
fn altium_saved_signal_port_matches_the_sheet_entry_hairline() {
    let sheet = read(
        &[
            PAPER,
            "|RECORD=15|LOCATION.X=140|LOCATION.Y=120|XSIZE=80|YSIZE=70",
            "|RECORD=16|OWNERINDEX=1|NAME=Data|DISTANCEFROMTOP=3|IOTYPE=2|COLOR=128",
            "|RECORD=18|NAME=Data|LOCATION.X=40|LOCATION.Y=90|WIDTH=60|HEIGHT=10|IOTYPE=2|COLOR=128",
            "|RECORD=27|LOCATIONCOUNT=2|X1=100|Y1=90|X2=140|Y2=90",
        ],
        &[],
    );
    let port = &sheet.labels[0];
    let entry = &sheet.sheet_symbols[0].pins[0];
    assert_eq!(port.text.position, at(100.0, 90.0));
    assert_eq!(entry.text.position, at(140.0, 90.0));
    assert_eq!(entry.graphics[0].stroke.width, mil(2.0));
    assert_eq!(port.graphics[0].stroke, entry.graphics[0].stroke);
}

#[test]
fn terminal_flags_extend_inward_and_reserve_space_for_the_name() {
    let s = read(
        &[
            PAPER,
            "|RECORD=15|LOCATION.X=20|LOCATION.Y=100|XSIZE=130|YSIZE=90|ISSOLID=T|AREACOLOR=8454016|COLOR=128",
            "|RECORD=32|OWNERINDEX=1|LOCATION.X=20|LOCATION.Y=110|TEXT=Processor|FONTID=2",
            "|RECORD=33|OWNERINDEX=1|LOCATION.X=20|LOCATION.Y=100|TEXT=logic.SchDoc|FONTID=1",
            "|RECORD=16|OWNERINDEX=1|NAME=Supply|DISTANCEFROMTOP=2|AREACOLOR=8454143",
            "|RECORD=16|OWNERINDEX=1|NAME=SPI|DISTANCEFROMTOP=3|SIDE=1|HARNESSTYPE=Serial|TEXTFONTID=2",
            "|RECORD=16|OWNERINDEX=1|NAME=Top|DISTANCEFROMTOP=6|DISTANCEFROMTOP_FRAC1=500000|SIDE=2",
            "|RECORD=16|OWNERINDEX=1|NAME=Bottom|DISTANCEFROMTOP=6|SIDE=3",
        ],
        &[],
    );
    assert_eq!(s.visible_grid, Some(mil(100.0)));
    assert_eq!(s.background, Some(Color::rgb(255, 252, 248)));
    let sym = &s.sheet_symbols[0];
    assert_eq!(sym.stroke.color, Some(Color::rgb(128, 0, 0)));
    assert_eq!(sym.fill, Fill::Color(Color::rgb(128, 255, 128)));
    let name = sym.name_text.as_ref().unwrap();
    let file = sym.file_text.as_ref().unwrap();
    assert!(name.style.bold && !file.style.bold);
    assert_eq!(name.style.color, Some(Color::rgb(0, 0, 0)));
    assert!(name.position.y > file.position.y);
    assert_eq!(file.position.y, sym.position.y);
    let expected = [
        (at(20.0, 80.0), at(37.5, 80.0), HAlign::Left),
        (at(150.0, 70.0), at(132.5, 70.0), HAlign::Right),
        (at(85.0, 100.0), at(85.0, 82.5), HAlign::Right),
        (at(80.0, 10.0), at(80.0, 27.5), HAlign::Left),
    ];
    assert_eq!(sym.pins.len(), expected.len());
    assert_eq!(sym.pins[1].harness_type(), Some("Serial"));
    assert_eq!(sym.pins[0].harness_type(), None);
    for (pin, (contact, label, h)) in sym.pins.iter().zip(expected) {
        assert_eq!(pin.text.position, contact);
        let placed = pin.artwork_text().unwrap();
        assert_eq!(placed.position, label);
        assert_eq!(placed.style.h_align, h);
        assert_eq!(placed.style.v_align, VAlign::Middle);
        assert_eq!(placed.style.color, Some(Color::rgb(0, 0, 0)));
    }
    let rect = &sym.pins[0].graphics[0];
    assert_eq!(rect.shape.bbox().min, at(20.0, 76.0));
    assert_eq!(rect.shape.bbox().max, at(35.0, 84.0));
    assert_eq!(rect.fill, Fill::Color(Color::rgb(255, 255, 128)));
    let harness = &sym.pins[1].graphics[0];
    assert_eq!(harness.fill, Fill::Color(Color::rgb(227, 235, 250)));
    assert!(matches!(&harness.shape, Shape::Polygon(poly) if poly.outline.segments.len() == 6));
    assert!(sym.pins[1].text.style.bold);
}

#[test]
fn power_circle_and_text_share_the_contact_owner_and_face_outward() {
    let s = read(
        &[
            PAPER,
            "|RECORD=17|TEXT=Return|LOCATION.X=20|LOCATION.Y=40|ORIENTATION=2|SHOWNETNAME=T|COLOR=128",
            "|RECORD=17|TEXT=Supply|LOCATION.X=60|LOCATION.Y=40|SHOWNETNAME=T",
            "|RECORD=17|TEXT=Hidden|LOCATION.X=80|LOCATION.Y=40",
            "|RECORD=17|TEXT=Away|LOCATION.X=100|LOCATION.Y=40|ISCROSSSHEETCONNECTOR=T|SHOWNETNAME=T|COLOR=255",
        ],
        &[],
    );
    assert_eq!(s.texts.len(), 0);
    let left = &s.labels[0];
    assert_eq!(left.kind, LabelKind::Power);
    assert_eq!(left.text.position, at(20.0, 40.0));
    let circle = &left.graphics[1];
    assert_eq!(circle.fill, Fill::None);
    assert_eq!(
        circle.shape,
        Shape::Circle {
            center: at(13.0, 40.0),
            radius: mil(30.0)
        }
    );
    let name = left.artwork_text().unwrap();
    assert_eq!(name.position, at(7.5, 40.0));
    assert_eq!(name.style.h_align, HAlign::Right);
    assert_eq!(name.style.v_align, VAlign::Middle);
    assert!(name.rotation.abs() < 1e-9);
    let right = s.labels[1].artwork_text().unwrap();
    assert_eq!(right.position, at(72.5, 40.0));
    assert_eq!(right.style.h_align, HAlign::Left);
    assert!(!s.labels[2].text.visible);
    // AS6-6: with no `TEXTCOLOR`, the name has the object's `COLOR` (BGR), like its glyph;
    // absent `COLOR` is black.
    assert_eq!(left.text.style.color, Some(Color::rgb(128, 0, 0)));
    assert_eq!(left.graphics[1].stroke.color, Some(Color::rgb(128, 0, 0)));
    assert_eq!(s.labels[1].text.style.color, Some(Color::rgb(0, 0, 0)));
    let away = &s.labels[3];
    assert_eq!(away.kind, LabelKind::Global);
    assert_eq!(away.text.style.color, Some(Color::rgb(255, 0, 0)));
}

#[test]
fn text_frames_decode_escaped_bars_without_moving_table_columns() {
    let s = read(
        &[
            PAPER,
            "|RECORD=28|LOCATION.X=10|LOCATION.Y=10|CORNER.X=160|CORNER.Y=60|WORDWRAP=T|TEXT=BOOT1 ~2 BOOT0 ~2 Mode~1  X   ~2   0   ~2 Flash",
            "|RECORD=28|LOCATION.X=10|LOCATION.Y=60|CORNER.X=160|CORNER.Y=80|TEXT=~~2 ~2 ~9 ~~1",
        ],
        &[],
    );
    assert_eq!(
        s.text_boxes[0].text.text,
        "BOOT1 | BOOT0 | Mode\n  X   |   0   | Flash"
    );
    assert!(s.texts.iter().any(|t| t.text == "~2 | ~9 ~1"));
}

#[test]
fn additional_list_harness_owns_entries_and_trunk_connects_to_port() {
    let s = read(
        &[
            PAPER,
            "|RECORD=18|NAME=Group|LOCATION.X=80|LOCATION.Y=490|STYLE=3|HARNESSTYPE=Bus|WIDTH=60|HEIGHT=10",
            "|RECORD=28|TEXT=Top~1Bottom~~1|LOCATION.X=30|LOCATION.Y=70|CORNER.X=100|CORNER.Y=100",
        ],
        &[
            "|RECORD=218|LOCATIONCOUNT=2|X1=140|Y1=490|X2=340|Y2=490|LINEWIDTH=2",
            "|RECORD=215|LOCATION.X=340|LOCATION.Y=540|XSIZE=60|YSIZE=100|PRIMARYCONNECTIONPOSITION=50",
            "|RECORD=216|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=1|NAME=Clock|SIDE=1|DISTANCEFROMTOP=1",
            "|RECORD=217|OWNERINDEXADDITIONALLIST=T|OWNERINDEX=1|TEXT=Invisible|ISHIDDEN=T",
        ],
    );
    assert_eq!(s.harnesses[0].points, [at(140.0, 490.0), at(340.0, 490.0)]);
    let connector = &s.harness_connectors[0];
    assert_eq!(connector.harness_type, "Invisible");
    assert_eq!(connector.position, at(340.0, 490.0));
    assert_eq!(connector.entries[0].position, at(400.0, 530.0));
    assert_eq!(connector.entries[0].name, "Clock");
    assert_eq!(s.labels[0].harness_type(), Some("Bus"));
    assert!(
        s.graphics.iter().any(
            |g| matches!(&g.shape,Shape::Polyline{points} if points.contains(&at(340.0,490.0)))
        )
    );
    assert!(
        s.graphics
            .iter()
            .any(|g| matches!(g.shape,Shape::Circle{center,..} if center==at(400.0,530.0)))
    );
    assert!(s.texts.iter().any(|t| t.text == "Clock"));
    assert!(s.texts.iter().all(|t| t.text != "Invisible"));
    assert!(s.texts.iter().any(|t| t.text == "Top\nBottom~1"));
    let port = &s.labels[0];
    assert_eq!(port.text.position, at(140.0, 490.0));
    assert_eq!(port.artwork_text().unwrap().position, at(110.0, 490.0));
    // A soft shadow under a pale blue port with 45 degree ends.
    assert_eq!(
        port.graphics[0].fill,
        Fill::Color(Color::rgba(119, 132, 156, 64))
    );
    assert_eq!(
        port.graphics[1].fill,
        Fill::Color(Color::rgb(213, 228, 255))
    );
    assert_eq!(port.graphics[1].stroke.width, mil(2.0));
}

#[test]
fn managed_sheet_revision_beats_duplicate_basename_and_repeated_placements_are_distinct() {
    const ID: &str = "01234567-abcd-4567-8901-012345678901";
    let managed = format!("Managed/Sheets/{ID}/Leaf.SchDoc");
    let manifest = format!(
        "[Document1]\nDocumentPath=Nested/Root.SchDoc\n[Document2]\nDocumentPath=Leaf.SchDoc\n[DeviceSheet1]\nDocumentPath={managed}\n"
    );
    let header = "|HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0";
    let leaf = format!(
        "|RECORD=15|SYMBOLTYPE=Design Item|NAME=Block|FILENAME=Leaf.SchDoc|REVISIONGUID={ID}|XSIZE=80|YSIZE=60"
    );
    let root = format!("{header}\n{leaf}\n{leaf}\n|RECORD=15|NAME=Other|FILENAME=Leaf.SchDoc");
    let utf16 = format!("\u{feff}{manifest}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let design = source::read_project("Test.PrjPcb", &utf16, |path| {
        Ok(if path == "Nested/Root.SchDoc" {
            root.as_bytes()
        } else {
            header.as_bytes()
        }
        .to_vec())
    });
    let sch = design.schematic.unwrap();
    assert_eq!(sch.sheets.len(), 3);
    assert_eq!(sch.instances.len(), 4);
    assert!(sch.sheets[0].sheet_symbols[0].device_sheet);
    assert!(!sch.sheets[0].sheet_symbols[2].device_sheet);
    assert_eq!(sch.sheets[sch.instances[1].sheet].file_name, managed);
    assert_eq!(sch.instances[1].sheet, sch.instances[2].sheet);
    assert_ne!(sch.instances[1].path, sch.instances[2].path);
    assert_eq!(sch.sheets[sch.instances[3].sheet].file_name, "Leaf.SchDoc");
    assert_eq!(
        sch.sheets[0].sheet_symbols[0]
            .file_text
            .as_ref()
            .unwrap()
            .text,
        "Leaf.SchDoc"
    );
}

/// The corners of a port's outline (its last graphic) in schematic units of 10 mil.
fn corners(graphic: &ecad_model::schematic::SchGraphic) -> Vec<(f64, f64)> {
    let Shape::Polygon(poly) = &graphic.shape else {
        panic!("not a polygon")
    };
    poly.outline
        .segments
        .iter()
        .map(|s| {
            let ecad_model::geometry::PathSegment::Line { to } = s else {
                panic!("not a corner")
            };
            (to.x as f64 / 254_000.0, to.y as f64 / 254_000.0)
        })
        .collect()
}

#[test]
fn port_arrows_follow_the_io_type_not_the_style() {
    // Altium draws an unspecified port as a plain box, even with the "Left & Right" style.
    let s = read(
        &[
            PAPER,
            "|RECORD=18|NAME=VDD|LOCATION.X=20|LOCATION.Y=15|WIDTH=60|HEIGHT=10|STYLE=3|AREACOLOR=8454143",
            "|RECORD=27|LOCATIONCOUNT=2|X1=80|Y1=15|X2=90|Y2=15|COLOR=255|LINEWIDTH=2",
            "|RECORD=18|NAME=OUT|LOCATION.X=20|LOCATION.Y=45|WIDTH=60|HEIGHT=10|STYLE=0|IOTYPE=1",
        ],
        &[],
    );
    let vdd = &s.labels[0];
    assert_eq!(vdd.text.position, at(80.0, 15.0));
    let mut got = corners(vdd.graphics.last().unwrap());
    got.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(
        got,
        [(20.0, 10.0), (20.0, 20.0), (80.0, 10.0), (80.0, 20.0)]
    );
    assert_eq!(vdd.graphics[0].stroke.width, mil(2.0));
    assert_eq!(vdd.graphics[0].fill, Fill::Color(Color::rgb(255, 255, 128)));
    // An output port points away from its connection.
    assert_eq!(corners(&s.labels[1].graphics[0]).len(), 5);
}

#[test]
fn power_bar_stands_100_mil_from_its_connection() {
    let s = read(
        &[
            PAPER,
            "|RECORD=17|TEXT=GND|LOCATION.X=230|LOCATION.Y=40|STYLE=2|ORIENTATION=3|SHOWNETNAME=T",
        ],
        &[],
    );
    let gnd = &s.labels[0];
    assert_eq!(
        gnd.graphics[1].shape,
        Shape::Line {
            start: at(225.0, 30.0),
            end: at(235.0, 30.0)
        }
    );
    assert_eq!(gnd.graphics[0].stroke.width, mil(10.0));
}

#[test]
fn harness_connector_uses_its_own_colours_and_one_brace() {
    let s = read(
        &[
            PAPER,
            "|RECORD=215|LOCATION.X=100|LOCATION.Y=100|XSIZE=60|YSIZE=70|PRIMARYCONNECTIONPOSITION=35|COLOR=13213327|AREACOLOR=16381942",
            "|RECORD=216|OWNERINDEX=1|NAME=LED1|SIDE=1|DISTANCEFROMTOP=1|TEXTCOLOR=8388608",
        ],
        &[],
    );
    let body = &s.graphics[0];
    assert_eq!(body.fill, Fill::Color(Color::rgb(246, 247, 249)));
    assert!(body.stroke.is_none());
    let brace = &s.graphics[1];
    assert_eq!(brace.stroke.color, Some(Color::rgb(143, 158, 201)));
    assert_eq!(brace.stroke.width, mil(10.0));
    let dot = &s.graphics[2];
    assert_eq!(
        dot.shape,
        Shape::Circle {
            center: at(160.0, 90.0),
            radius: mil(10.0)
        }
    );
    assert_eq!(dot.fill, Fill::Color(Color::rgb(0, 0, 128)));
}
