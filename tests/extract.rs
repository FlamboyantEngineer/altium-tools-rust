//! Symbols and footprints taken out of sheets and boards (AT-WR-7).

use std::io::{Cursor, Write as _};

use altium_tools::library::{
    ExtractOptions, LibraryError, Pick, extract_footprint, extract_footprints, extract_symbol,
    extract_symbols, put_footprint, put_symbol,
};
use altium_tools::write::LibraryOptions;
use ecad_model::board::{Board, ModelSource, ViaMask};
use ecad_model::geometry::{Point, Shape, mil};
use ecad_model::layer::{Layer, Side};
use ecad_model::schematic::SchSymbol;

const PLAIN: ExtractOptions<'_> = ExtractOptions {
    name: None,
    keep_fields: false,
};

fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

/// A compound file with these streams.
fn compound(streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (path, bytes) in streams {
        if let Some((storage, _)) = path.split_once('/') {
            cf.create_storage_all(storage).unwrap();
        }
        cf.create_stream(path).unwrap().write_all(bytes).unwrap();
    }
    cf.into_inner().into_inner()
}

fn records(rows: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for row in rows {
        block(&mut out, format!("{row}\0").as_bytes());
    }
    out
}

/// A sheet with these records after its own, which has the index 0.
fn schdoc(rows: &[String]) -> Vec<u8> {
    let header = "|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0";
    let paper = "|RECORD=31|FONTIDCOUNT=1|FONTNAME1=Times New Roman|SIZE1=10";
    let mut all = vec![header.to_owned(), paper.to_owned()];
    all.extend_from_slice(rows);
    compound(&[("FileHeader", records(&all))])
}

/// A part of a pin, a line and two parts, placed at (100, 200) as Altium stores it: turned
/// `turns` quarters after it was mirrored left to right. Its records start at `first`.
fn placed(first: usize, id: &str, designator: &str, turns: i32, mirrored: bool) -> Vec<String> {
    let at = |x: i32, y: i32| {
        let x = if mirrored { -x } else { x };
        let (x, y) = (0..turns).fold((x, y), |(x, y), _| (-y, x));
        (100 + x, 200 + y)
    };
    let quarter = |own: i32| {
        let own = if mirrored { 2 - own } else { own };
        (own + turns).rem_euclid(4)
    };
    let own = format!("|OWNERINDEX={first}");
    let pin = |number: &str, part: i32, x: i32, y: i32, to: i32| {
        let ((x, y), to) = (at(x, y), 0x18 + quarter(to));
        format!(
            "|RECORD=2{own}|OWNERPARTID={part}|DESIGNATOR={number}|NAME=P{number}|PINLENGTH=20|LOCATION.X={x}|LOCATION.Y={y}|PINCONGLOMERATE={to}"
        )
    };
    let ((ax, ay), (bx, by)) = (at(-10, 5), at(30, 15));
    let mirror = if mirrored { "|ISMIRRORED=T" } else { "" };
    vec![
        format!(
            "|RECORD=1|LIBREFERENCE={id}|PARTCOUNT=3|CURRENTPARTID=2|LOCATION.X=100|LOCATION.Y=200|ORIENTATION={turns}{mirror}|UNIQUEID=ID{designator}|SOURCELIBRARYNAME=Lost.SchLib"
        ),
        pin("1", 1, 30, 10, 0),
        pin("2", 2, -10, 10, 2),
        pin("3", 0, 0, 40, 1),
        format!(
            "|RECORD=13{own}|OWNERPARTID=1|LOCATION.X={ax}|LOCATION.Y={ay}|CORNER.X={bx}|CORNER.Y={by}|LINEWIDTH=1"
        ),
        format!("|RECORD=34{own}|OWNERPARTID=-1|NAME=Designator|TEXT={designator}"),
        format!("|RECORD=41{own}|OWNERPARTID=-1|NAME=Comment|TEXT==Value"),
        format!("|RECORD=41{own}|OWNERPARTID=-1|NAME=Value|TEXT=10k"),
        format!("|RECORD=44{own}"),
        format!(
            "|RECORD=45|OWNERINDEX={}|MODELNAME=SOT23|MODELTYPE=PCBLIB|ISCURRENT=T",
            first + 8
        ),
    ]
}

/// The pins and lines of all parts: what has to be the same however the part was placed.
fn drawing(symbol: &SchSymbol) -> Vec<String> {
    let units = symbol.other_units.iter();
    let units = units.map(|u| (u.unit, &u.pins, &u.graphics));
    let all = std::iter::once((symbol.unit, &symbol.pins, &symbol.graphics)).chain(units);
    let mut out = Vec::new();
    for (unit, pins, graphics) in all {
        out.extend(pins.iter().map(|p| {
            let (at, to) = (p.position, p.direction.rem_euclid(360.0));
            format!(
                "{unit}: pin {} {} {} {to:.0} {}",
                p.number, at.x, at.y, p.length
            )
        }));
        out.extend(graphics.iter().map(|g| format!("{unit}: {:?}", g.shape)));
    }
    out
}

/// AT-WR-7.1
#[test]
fn a_symbol_is_the_same_however_it_was_placed() {
    let taken = |turns, mirrored| {
        let sheet = schdoc(&placed(1, "Part", "U12", turns, mirrored));
        extract_symbol(&sheet, Pick::Reference("U12"), &PLAIN).unwrap()
    };
    let first = taken(0, false);
    let symbol = &first.item;
    assert_eq!(
        (first.name.as_str(), first.reference.as_str()),
        ("Part", "U12")
    );
    assert_eq!((symbol.unit, symbol.other_units.len()), (1, 1));
    // The end of the pin is its length away from the body.
    assert_eq!(symbol.pins[0].position, Point::new(mil(500.0), mil(100.0)));
    assert_eq!(symbol.designator, "U?");
    assert_eq!(symbol.footprint.as_deref(), Some("SOT23"));
    for turns in 0..4 {
        for mirrored in [false, true] {
            let other = taken(turns, mirrored).item;
            assert_eq!(drawing(&other), drawing(symbol), "{turns} {mirrored}");
            assert_eq!((other.position, other.rotation), (Point::ZERO, 0.0));
            assert!(!other.mirror_x && !other.mirror_y);
        }
    }
    let library = put_symbol(None, symbol, false).unwrap();
    assert_eq!(drawing(&library.item), drawing(symbol));
}

/// AT-WR-7.2
#[test]
fn the_comment_and_parameters_stay_out_unless_wanted() {
    let sheet = schdoc(&placed(1, "Part", "R1", 0, false));
    let take = |keep_fields| {
        let options = ExtractOptions {
            name: Some("RES"),
            keep_fields,
        };
        let taken = extract_symbol(&sheet, Pick::Id("IDR1"), &options).unwrap();
        (
            put_symbol(None, &taken.item, false).unwrap().item,
            taken.diagnostics,
        )
    };
    let (symbol, notes) = take(false);
    assert_eq!((symbol.lib_id.as_str(), symbol.value.as_str()), ("RES", ""));
    assert!(!symbol.properties.contains_key("Value"));
    let [note] = &notes[..] else {
        panic!("one report expected: {notes:?}");
    };
    assert_eq!(note.code, "altium.lib.fields-not-extracted");
    assert_eq!(
        note.message,
        "left out the part's comment and parameters: Comment, Value"
    );
    let (symbol, notes) = take(true);
    // The comment still follows the parameter.
    assert_eq!((symbol.value.as_str(), notes.len()), ("10k", 0));
    assert_eq!(symbol.properties["Value"], "10k");
    assert!(!symbol.properties.contains_key("SOURCELIBRARYNAME"));
}

/// AT-WR-7.3
#[test]
fn a_part_is_found_or_refused() {
    let mut rows = placed(1, "Part", "U1", 0, false);
    rows.extend(placed(11, "Other", "U1", 1, false));
    rows.extend(placed(21, "Part", "U2", 1, false));
    let sheet = schdoc(&rows);
    let name = |pick| extract_symbol(&sheet, pick, &PLAIN).map(|t| (t.name, t.reference));
    let found = |name: &str, reference: &str| Ok((name.to_owned(), reference.to_owned()));
    assert_eq!(name(Pick::Name("Part")), found("Part", "U1"));
    assert_eq!(name(Pick::Name("Other")), found("Other", "U1"));
    assert_eq!(name(Pick::Id("IDU2")), found("Part", "U2"));
    assert!(matches!(
        name(Pick::Reference("U1")),
        Err(LibraryError::Unsupported(_))
    ));
    assert_eq!(
        name(Pick::Reference("U9")),
        Err(LibraryError::Missing("U9".into()))
    );
    let not_a_sheet = extract_symbol(b"text", Pick::Reference("U1"), &PLAIN);
    assert!(matches!(not_a_sheet, Err(LibraryError::WrongFile { .. })));
}

const MILS: i32 = 10_000;

fn head(layer: u8, component: u16) -> Vec<u8> {
    let mut out = vec![layer, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF];
    out.extend(component.to_le_bytes());
    out.extend([0; 4]);
    out
}

fn numbers(out: &mut Vec<u8>, values: &[i32]) {
    for v in values {
        out.extend((v * MILS).to_le_bytes());
    }
}

fn track(layer: u8, component: u16, from: (i32, i32), to: (i32, i32)) -> Vec<u8> {
    let mut b = head(layer, component);
    numbers(&mut b, &[from.0, from.1, to.0, to.1, 6]);
    b.resize(45, 0);
    let mut out = vec![4];
    block(&mut out, &b);
    out
}

fn via(component: u16, at: (i32, i32), layers: [u8; 2]) -> Vec<u8> {
    let mut b = head(74, component);
    numbers(&mut b, &[at.0, at.1, 24, 12]);
    b.extend(layers);
    b.resize(74, 0);
    let mut out = vec![3];
    block(&mut out, &b);
    out
}

fn pad(layer: u8, component: u16, at: (i32, i32), angle: f64) -> Vec<u8> {
    let mut b = head(layer, component);
    numbers(&mut b, &[at.0, at.1, 40, 20, 40, 20, 40, 20, 0]);
    b.extend([2, 2, 2]);
    b.extend(angle.to_le_bytes());
    b.resize(110, 0);
    let mut out = vec![2];
    for bytes in [&[1, b'1'][..], &[], &[], &[], &b, &[]] {
        block(&mut out, bytes);
    }
    out
}

/// A body from 5 to 50 mil over a triangle.
fn body(component: u16, corners: [(i32, i32); 3], side: u8) -> Vec<u8> {
    let mut b = head(69, component);
    b.resize(18, 0);
    let props = format!(
        "|BODYPROJECTION={side}|BODYCOLOR3D=255|MODEL.MODELTYPE=0|MODEL.EXTRUDED.MINZ=5mil|MODEL.EXTRUDED.MAXZ=50mil\0"
    );
    block(&mut b, props.as_bytes());
    b.extend(3_u32.to_le_bytes());
    for (x, y) in corners {
        b.extend(f64::from(x * MILS).to_le_bytes());
        b.extend(f64::from(y * MILS).to_le_bytes());
    }
    let mut out = vec![12];
    block(&mut out, &b);
    out
}

/// A board with `T1` on the top, turned by 90 degrees, and the same footprint as `B1` on the bottom.
fn board() -> Vec<u8> {
    let component = |name: &str, side: &str, x: i32| {
        format!(
            "|SOURCEDESIGNATOR={name}|PATTERN=SOT|LAYER={side}|X={x}mil|Y=500mil|ROTATION=90|HEIGHT=40mil|SOURCEDESCRIPTION=The part|FOOTPRINTDESCRIPTION=Three pads"
        )
    };
    let parts = records(&[
        component("T1", "TOP", 1000),
        component("B1", "BOTTOM", 3000),
    ]);
    let props = "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|MECHPAIR0L1=MECHANICAL3|MECHPAIR0L2=MECHANICAL4";
    // In the footprint: a pad at (100, 20) turned by 30, a silkscreen line from (0, 0) to (50, 10),
    // one on Mechanical 3, and a via at (0, 40). Turned by 90 on the top (x, y) goes to (-y, x), and on
    // the bottom to (y, x).
    let pads = [pad(1, 0, (980, 600), 120.0), pad(32, 1, (3020, 600), 60.0)].concat();
    let tracks = [
        track(33, 0, (1000, 500), (990, 550)),
        track(59, 0, (1000, 500), (990, 550)),
        track(34, 1, (3000, 500), (3010, 550)),
        track(60, 1, (3000, 500), (3010, 550)),
        track(1, 0xFFFF, (0, 0), (10, 0)),
    ];
    let vias = [via(0, (960, 500), [1, 32]), via(1, (3040, 500), [1, 32])].concat();
    let bodies = [
        body(0, [(1000, 500), (1000, 600), (980, 500)], 0),
        body(1, [(3000, 500), (3000, 600), (3020, 500)], 1),
    ];
    compound(&[
        ("Board6/Data", records(&[props.to_owned()])),
        ("Components6/Data", parts),
        ("Pads6/Data", pads),
        ("Tracks6/Data", tracks.concat()),
        ("Vias6/Data", vias),
        ("ComponentBodies6/Data", bodies.concat()),
    ])
}

/// What the footprint holds, in mils.
fn content(footprint: &Board) -> Vec<String> {
    let mils = |p: Point| {
        format!(
            "({:.0}, {:.0})",
            p.x as f64 / 25_400.0,
            p.y as f64 / 25_400.0
        )
    };
    let mut out = Vec::new();
    for p in &footprint.pads {
        let (at, angle) = (mils(p.position), p.rotation.rem_euclid(180.0));
        let hole = p.drill.is_some();
        out.push(format!(
            "pad {:?} {at} {angle:.0} {hole} {:?}",
            p.number, p.copper
        ));
    }
    for via in &footprint.vias {
        let drill = via.drill as f64 / 25_400.0;
        out.push(format!(
            "via {} {drill:.0} {:?}",
            mils(via.position),
            via.span
        ));
    }
    let tracks = footprint.tracks.iter().map(|t| (t.layer, &t.shape));
    let graphics = footprint.graphics.iter().map(|g| (g.layer, &g.shape));
    for (layer, shape) in tracks.chain(graphics) {
        let Shape::Line { start, end } = shape else {
            panic!("a line expected: {shape:?}");
        };
        out.push(format!("{layer:?} {} {}", mils(*start), mils(*end)));
    }
    for model in &footprint.components[0].models {
        let ModelSource::Extruded {
            outline,
            standoff,
            height,
            color,
        } = &model.source
        else {
            panic!("an extruded body expected");
        };
        let mut corners: Vec<_> = outline.flatten(1_000.0).into_iter().map(mils).collect();
        corners.sort();
        out.push(format!("body {corners:?} {standoff} {height} {color:?}"));
    }
    out
}

/// AT-WR-7.4, AT-WR-7.5
#[test]
fn a_footprint_is_the_same_from_both_sides() {
    let board = board();
    let take = |name| extract_footprint(&board, Pick::Reference(name), &PLAIN).unwrap();
    let (top, bottom) = (take("T1"), take("B1"));
    let own = content(&top.item);
    assert_eq!(own.len(), 5);
    assert!(
        own[0].starts_with("pad \"1\" (100, 20) 30 false"),
        "{own:?}"
    );
    assert!(own[1].starts_with("via (0, 40) 12 "), "{own:?}");
    let layers = [Layer::Silkscreen(Side::Top), Layer::Mechanical(3)];
    for (line, layer) in own[2..4].iter().zip(layers) {
        assert_eq!(*line, format!("{layer:?} (0, 0) (50, 10)"));
    }
    assert!(
        own[4].starts_with("body [\"(0, 0)\", \"(0, 20)\", \"(100, 0)\"]"),
        "{own:?}"
    );
    assert_eq!(content(&bottom.item), own);
    for taken in [&top, &bottom] {
        let part = &taken.item.components[0];
        assert_eq!(
            (part.position, part.rotation, part.side),
            (Point::ZERO, 0.0, Side::Top)
        );
        assert_eq!(
            (part.footprint.as_str(), part.description()),
            ("SOT", "Three pads")
        );
        assert_eq!(part.height, Some(mil(40.0)));
        assert_eq!(part.designator, "");
        assert_eq!(taken.diagnostics, []);
    }

    let options = LibraryOptions::default();
    let library = put_footprint(None, &top.item, &options, false).unwrap();
    assert_eq!(content(&library.item), own);
    assert_eq!(library.diagnostics, []);
}

/// AT-WR-7.5
#[test]
fn a_reversed_through_via_keeps_its_lands_and_asymmetric_mask_on_the_bottom() {
    let part = "|SOURCEDESIGNATOR=B1|PATTERN=SOT|LAYER=BOTTOM|X=0mil|Y=0mil".to_owned();
    let props = "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535";
    let mut bytes = via(0, (10, 50), [32, 1]);
    bytes.resize(5 + 246, 0);
    bytes[1..5].copy_from_slice(&246_u32.to_le_bytes());
    let data = &mut bytes[5..];
    data[74] = 1;
    for (offset, mils) in [(75, 26), (75 + 31 * 4, 30), (54, 4), (242, 1)] {
        data[offset..offset + 4].copy_from_slice(&(mils * MILS).to_le_bytes());
    }
    let board = compound(&[
        ("Board6/Data", records(&[props.to_owned()])),
        ("Components6/Data", records(&[part])),
        ("Vias6/Data", bytes),
    ]);
    let taken = extract_footprint(&board, Pick::Name("SOT"), &PLAIN).unwrap();
    let [via] = &taken.item.vias[..] else {
        panic!("one via expected: {:?}", taken.item.vias);
    };
    assert_eq!(via.diameter_on(Layer::TOP_COPPER), Some(mil(30.0)));
    assert_eq!(via.diameter_on(Layer::BOTTOM_COPPER), Some(mil(26.0)));
    let open = |mils: f64| ViaMask::Open {
        diameter: mil(mils),
    };
    assert_eq!(via.mask, [open(32.0), open(34.0)]);
    let written = put_footprint(None, &taken.item, &LibraryOptions::default(), false).unwrap();
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let read = &written.item.vias[0];
    assert_eq!((read.position, read.mask), (via.position, via.mask));
    for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
        assert_eq!(read.diameter_on(layer), via.diameter_on(layer));
    }
}

/// AT-WR-7.5, AT-WR-2.18
#[test]
fn what_cannot_change_sides_or_go_to_a_library_is_reported() {
    let part = "|SOURCEDESIGNATOR=B1|PATTERN=SOT|LAYER=BOTTOM|X=0mil|Y=0mil".to_owned();
    let props =
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=2|V9_STACK_LAYER2_LAYERID=65535";
    let board = compound(&[
        ("Board6/Data", records(&[props.to_owned()])),
        ("Components6/Data", records(&[part])),
        ("Tracks6/Data", track(59, 0, (0, 0), (10, 0))),
        ("Vias6/Data", via(0, (0, 0), [1, 2])),
    ]);
    let taken = extract_footprint(&board, Pick::Name("SOT"), &PLAIN).unwrap();
    assert_eq!(taken.item.pads, []);
    let [note] = &taken.diagnostics[..] else {
        panic!("one report expected: {:?}", taken.diagnostics);
    };
    assert_eq!(note.code, "altium.lib.layer-not-changed");
    assert!(note.message.contains("Mechanical 3"), "{note:?}");
    // The library has no pairs of layers to drill between.
    assert_eq!(taken.item.vias.len(), 1);
    let written = put_footprint(None, &taken.item, &LibraryOptions::default(), false).unwrap();
    let codes: Vec<_> = written
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    assert_eq!(codes, ["altium.lib.via-not-written"]);
}

/// AT-WR-7.6: all at once is each of them alone.
#[test]
fn all_items_come_out_in_one_read() {
    let sample = |name: &str| std::fs::read(format!("tests/samples/{name}")).unwrap();
    let board = sample("simple.PcbDoc");
    let all = extract_footprints(&board).unwrap();
    let parts = altium_tools::read_pcbdoc("", &board).unwrap().board;
    let mut names: Vec<String> = Vec::new();
    for part in parts.unwrap().components {
        if !names.contains(&part.footprint) {
            names.push(part.footprint);
        }
    }
    assert_ne!(names, [""; 0]);
    let found: Vec<_> = all.iter().map(|t| t.name.clone()).collect();
    assert_eq!(found, names);
    for taken in all {
        let alone = extract_footprint(&board, Pick::Name(&taken.name), &PLAIN).unwrap();
        assert_eq!(taken, alone);
    }

    let mut rows = placed(1, "Part", "U1", 0, false);
    rows.extend(placed(11, "Other", "U2", 1, false));
    rows.extend(placed(21, "Part", "U3", 1, false));
    let sheet = schdoc(&rows);
    let all = extract_symbols(&sheet, false).unwrap();
    let found: Vec<_> = all
        .iter()
        .map(|t| (&t.name[..], &t.reference[..]))
        .collect();
    assert_eq!(found, [("Part", "U1"), ("Other", "U2")]);
    for taken in all {
        let alone = extract_symbol(&sheet, Pick::Name(&taken.name), &PLAIN).unwrap();
        assert_eq!(taken, alone);
    }
    assert!(matches!(
        extract_footprints(&sheet),
        Err(LibraryError::WrongFile { .. })
    ));
}
