//! Round 8 regressions of the board reader, built from synthetic documents: names outside
//! Windows-1252, barcodes, 3D bodies, hatched pours, limits, layer names and board regions.

mod source;

use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use ecad_model::Design;
use ecad_model::board::{Board, ModelSource};
use ecad_model::layer::{Layer, Side};

const MIL: i64 = 25_400;
const TWO: &str = "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|";

fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

fn blocks(texts: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for text in texts {
        block(&mut out, text.as_bytes());
    }
    out
}

/// A compound file with one `<storage>/Data` stream per entry without a slash.
fn compound(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for &(name, bytes) in streams {
        let path = if name.contains('/') {
            name.to_owned()
        } else {
            format!("{name}/Data")
        };
        let storage = &path[..path.rfind('/').unwrap()];
        if !cf.exists(storage) {
            cf.create_storage_all(storage).unwrap();
        }
        cf.create_stream(&path).unwrap().write_all(bytes).unwrap();
    }
    cf.into_inner().into_inner()
}

fn doc(streams: &[(&str, &[u8])], props: &str) -> Design {
    let props = blocks(&[props]);
    let mut all = streams.to_vec();
    all.push(("Board6", &props));
    altium_tools::read_pcbdoc("Demo Board.PcbDoc", &compound(&all)).unwrap()
}

fn board(streams: &[(&str, &[u8])], props: &str) -> Board {
    doc(streams, props).board.unwrap()
}

/// `code: message` of every diagnostic.
fn reports(design: &Design) -> Vec<String> {
    let all = design.diagnostics.iter();
    all.map(|d| format!("{}: {}", d.code, d.message)).collect()
}

fn reported(design: &Design, what: &str) -> bool {
    reports(design).iter().any(|r| r.contains(what))
}

/// The 13-byte head of a primitive.
fn head(layer: u8, net: u16, polygon: u16, component: u16) -> Vec<u8> {
    let mut b = vec![0; 13];
    b[0] = layer;
    b[3..5].copy_from_slice(&net.to_le_bytes());
    b[5..7].copy_from_slice(&polygon.to_le_bytes());
    b[7..9].copy_from_slice(&component.to_le_bytes());
    b
}

/// Appends lengths given in mils.
fn mils(out: &mut Vec<u8>, values: &[i32]) {
    for v in values {
        out.extend((v * 10_000).to_le_bytes());
    }
}

/// A 10 mil track.
fn track(layer: u8, net: u16, polygon: u16, ends: [i32; 4]) -> Vec<u8> {
    let mut b = head(layer, net, polygon, 0xFFFF);
    mils(&mut b, &ends);
    mils(&mut b, &[10]);
    let mut out = vec![4];
    block(&mut out, &b);
    out
}

/// A round 40 mil pad.
fn pad(number: &str, layer: u8, net: u16, component: u16, x: i32, hole: i32) -> Vec<u8> {
    let mut main = head(layer, net, 0xFFFF, component);
    mils(&mut main, &[x, 0, 40, 40, 40, 40, 40, 40, hole]);
    main.extend([1, 1, 1]);
    main.extend(0f64.to_le_bytes());
    main.push(1);
    main.resize(110, 0);
    let mut name = vec![u8::try_from(number.len()).unwrap()];
    name.extend(number.as_bytes());
    let mut out = vec![2];
    for part in [&name[..], &[], &[], &[], &main, &[]] {
        block(&mut out, part);
    }
    out
}

/// `UNICODE__` codes of a text.
fn codes(text: &str) -> String {
    let all: Vec<_> = text.chars().map(|c| u32::from(c).to_string()).collect();
    all.join(",")
}

#[test]
fn names_that_look_alike_in_windows_1252_stay_apart() {
    // AP8-1: both names are `????` without their twins.
    let (a, b) = ("СИГА", "НОЛЬ");
    let nets = blocks(&[
        &format!("|UNICODE=EXISTS|NAME=????|UNICODE__NAME={}|", codes(a)),
        &format!("|UNICODE=EXISTS|NAME=????|UNICODE__NAME={}|", codes(b)),
        "|NAME=GND|",
    ]);
    let classes = blocks(&[
        &format!(
            "|KIND=0|NAME=???|UNICODE__NAME={}|M0=????|UNICODE__M0={}|",
            codes("Ток"),
            codes(a)
        ),
        "|KIND=0|NAME=Rest|M0=GND|",
    ]);
    let pairs = blocks(&[&format!(
        "|NAME=??|UNICODE__NAME={}|POSITIVENETNAME=????|UNICODE__POSITIVENETNAME={}\
         |NEGATIVENETNAME=????|UNICODE__NEGATIVENETNAME={}|",
        codes("ПА"),
        codes(a),
        codes(b)
    )]);
    let mut rules = vec![0, 0];
    let scope = format!("InNet('{b}')");
    block(
        &mut rules,
        format!(
            "|RULEKIND=Length|NAME=?|UNICODE__NAME={}|SCOPE1EXPRESSION=InNet('????')\
             |UNICODE__SCOPE1EXPRESSION={}|",
            codes("Д"),
            codes(&scope)
        )
        .as_bytes(),
    );
    let pads = [pad("1", 1, 0, 0xFFFF, 0, 0), pad("2", 1, 1, 0xFFFF, 100, 0)].concat();
    let props = format!(
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65537|V9_STACK_LAYER2_LAYERID=65535\
         |V9_STACK_LAYER0_NAME=????|UNICODE__V9_STACK_LAYER0_NAME={}\
         |VX0=0mil|VY0=0mil|VX1=9mil|VY1=0mil|VX2=9mil|VY2=9mil\
         |PLANE1NETNAME=????|UNICODE__PLANE1NETNAME={}|",
        codes("Верх"),
        codes(b)
    );
    let board = board(
        &[
            ("Nets6", &nets),
            ("Classes6", &classes),
            ("DifferentialPairs6", &pairs),
            ("Rules6", &rules),
            ("Pads6", &pads),
        ],
        &props,
    );
    let names: Vec<_> = board.nets.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, [a, b, "GND"]);
    assert_eq!((board.pads[0].net, board.pads[1].net), (Some(0), Some(1)));
    assert_eq!(board.nets[0].class.as_deref(), Some("Ток"));
    assert_eq!(board.nets[1].class, None);
    let pair = &board.diff_pairs[0];
    assert_eq!((pair.positive, pair.negative), (0, 1));
    assert_eq!(pair.name, "ПА");
    let rule = &board.length_rules[0];
    assert_eq!((rule.name.as_str(), &rule.scope), ("Д", &scope));
    assert_eq!(rule.nets, [1]);
    assert_eq!(board.zones[0].net, Some(1), "the plane's net");
    assert_eq!(board.layers[0].name, "Верх");
}

/// A 252-byte text record. `role` is the byte that marks a comment (40) or designator (41);
/// `barcode` makes it a 200 by 50 mil barcode: 0 Code 39, 1 Code 128.
fn text(layer: u8, role: Option<usize>, content: &str, barcode: Option<u8>) -> Vec<u8> {
    let mut b = vec![0; 252];
    b[..13].copy_from_slice(&head(layer, 0xFFFF, 0xFFFF, 0));
    b[21..25].copy_from_slice(&600_000_i32.to_le_bytes());
    b[36..40].copy_from_slice(&100_000_i32.to_le_bytes());
    if let Some(role) = role {
        b[role] = 1;
    }
    if let Some(kind) = barcode {
        b[124..128].copy_from_slice(&2_000_000_i32.to_le_bytes());
        b[128..132].copy_from_slice(&500_000_i32.to_le_bytes());
        b[157] = kind;
        b[160] = 2;
    }
    let mut out = vec![5];
    block(&mut out, &b);
    let mut s = vec![u8::try_from(content.len()).unwrap()];
    s.extend(content.as_bytes());
    block(&mut out, &s);
    out
}

#[test]
fn barcodes_hold_the_text_of_special_strings() {
    // AP8-2: a scanner must not read `.Designator`.
    let parts = blocks(&["|SOURCEDESIGNATOR=R1|SOURCECOMMENT=10K|"]);
    let bars = |content: &str, role, kind| {
        let texts = text(33, role, content, Some(kind));
        let design = doc(&[("Components6", &parts), ("Texts6", &texts)], TWO);
        assert_eq!(reports(&design), Vec::<String>::new(), "{content}");
        let board = design.board.unwrap();
        assert_eq!(board.texts.len(), 0);
        let shapes = board.graphics.iter().map(|g| g.shape.clone());
        shapes.collect::<Vec<_>>()
    };
    for kind in [0, 1] {
        let want = bars("R1", None, kind);
        assert!(want.len() > 10, "{}", want.len());
        assert_eq!(bars(".Designator", None, kind), want);
        assert_eq!(bars("", Some(41), kind), want);
        assert_eq!(bars(".Comment", None, kind), bars("10K", None, kind));
        assert_eq!(
            bars("'.Designator'-A", None, kind),
            bars("R1-A", None, kind)
        );
    }
    let file = bars("Demo Board.PcbDoc", None, 1);
    assert_eq!(bars(".PCB_File_Name", None, 1), file);

    // Each copy of a Multi-Layer barcode has its own layer name.
    let props = "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_NAME=A|V9_STACK_LAYER1_LAYERID=65535\
                 |V9_STACK_LAYER1_NAME=BOTTOM|";
    let texts = text(74, None, ".Layer_Name", Some(0));
    let board = board(&[("Texts6", &texts)], props);
    let on = |layer| board.graphics.iter().filter(|g| g.layer == layer).count();
    assert_eq!(on(Layer::TOP_COPPER), 15);
    assert_eq!(on(Layer::BOTTOM_COPPER), 40);
}

#[test]
fn barcodes_resolve_project_parameters() {
    let texts = text(33, None, "=Serial", Some(0));
    let props = blocks(&[TWO]);
    let file = compound(&[("Board6", &props), ("Texts6", &texts)]);
    let project = b"[Document1]\nDocumentPath=a.PcbDoc\n[Parameter1]\nName=Serial\nValue=A7\n";
    let design = source::read_project("a.PrjPcb", project, |_| Ok(file.clone()));
    // Two characters, start and stop: five bars each.
    assert_eq!(design.board.unwrap().graphics.len(), 20);
}

#[test]
fn a_library_barcode_keeps_component_placeholders() {
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(text(33, None, ".Designator", Some(1)));
    data.extend(text(33, None, ".Designator", Some(0)));
    let file = compound(&[("FP", &data)]);
    let design = altium_tools::read_pcblib("a.PcbLib", &file).unwrap();
    // Eleven characters, start and check with three bars each, and the stop's four.
    assert_eq!(design.footprints[0].graphics.len(), 43);
    assert!(
        reported(
            &design,
            "1 barcode(s) with text the symbology cannot encode"
        ),
        "{:?}",
        reports(&design)
    );
}

#[test]
fn a_barcode_follows_the_rules_of_designator_strings() {
    // AP8-8: a barcode is a font. The string still names the part, and stays hidden with it.
    for (shown, bars) in [("FALSE", 0), ("TRUE", 20)] {
        let parts = blocks(&[&format!("|SOURCEDESIGNATOR=R1|NAMEON={shown}|")]);
        let texts = text(33, Some(41), "R7", Some(0));
        let board = board(&[("Components6", &parts), ("Texts6", &texts)], TWO);
        assert_eq!(board.graphics.len(), bars, "NAMEON={shown}");
        assert_eq!(board.components[0].designator, "R7");
    }
}

/// A 3D body record of component 0 with plain vertices in mils.
fn body(props: &str, points: &[(f64, f64)]) -> Vec<u8> {
    let mut b = head(57, 0xFFFF, 0xFFFF, 0);
    b.resize(18, 0);
    block(&mut b, format!("{props}\0").as_bytes());
    b.extend(u32::try_from(points.len()).unwrap().to_le_bytes());
    for (x, y) in points {
        b.extend((x * 1e4).to_le_bytes());
        b.extend((y * 1e4).to_le_bytes());
    }
    let mut out = vec![12];
    block(&mut out, &b);
    out
}

const SQUARE: [(f64, f64); 4] = [(-10., -10.), (10., -10.), (10., 10.), (-10., 10.)];

fn bodies(side: &str, bodies: &[Vec<u8>]) -> Design {
    let parts = blocks(&[&format!("|X=0mil|Y=0mil|LAYER={side}|")]);
    let bodies = bodies.concat();
    doc(
        &[("Components6", &parts), ("ComponentBodies6", &bodies)],
        TWO,
    )
}

/// Where the extruded models of component 0 start and end.
fn heights(design: &Design) -> Vec<(i64, i64)> {
    let models = &design.board.as_ref().unwrap().components[0].models;
    models
        .iter()
        .map(|m| match m.source {
            ModelSource::Extruded {
                standoff, height, ..
            } => (standoff, height),
            _ => panic!("{m:?}"),
        })
        .collect()
}

#[test]
fn extruded_bodies_can_hang_through_the_board() {
    // AP8-3: heights are above the component's own face, so the other side starts at -thickness.
    let extruded = "|MODEL.MODELTYPE=0|MODEL.EXTRUDED.MINZ=5mil|MODEL.EXTRUDED.MAXZ=100mil";
    let cylinder = "|MODEL.MODELTYPE=2|MODEL.CYLINDER.RADIUS=10mil|MODEL.CYLINDER.HEIGHT=95mil|STANDOFFHEIGHT=5mil";
    for (side, same, other) in [("TOP", 0, 1), ("BOTTOM", 1, 0)] {
        for shape in [extruded, cylinder] {
            let design = bodies(
                side,
                &[
                    body(&format!("{shape}|"), &SQUARE),
                    body(&format!("{shape}|BODYPROJECTION={same}|"), &SQUARE),
                    body(&format!("{shape}|BODYPROJECTION={other}|"), &SQUARE),
                ],
            );
            let near = (5 * MIL, 100 * MIL);
            let t = design.board.as_ref().unwrap().thickness;
            let far = (-t - 100 * MIL, -t - 5 * MIL);
            assert_eq!(heights(&design), [near, near, far], "{side} {shape}");
        }
    }
}

#[test]
fn tilted_cylinders_are_reported() {
    // AP8-6: the model's extrusion is always upright.
    let cylinder = |angles: &str| {
        body(
            &format!(
                "|MODEL.MODELTYPE=2|MODEL.CYLINDER.RADIUS=10mil|MODEL.CYLINDER.HEIGHT=200mil{angles}|"
            ),
            &SQUARE,
        )
    };
    let design = bodies(
        "TOP",
        &[
            cylinder("|MODEL.3D.ROTX=90"),
            cylinder("|MODEL.3D.ROTY=-30"),
        ],
    );
    assert_eq!(heights(&design), [(0, 200 * MIL); 2]);
    assert_eq!(
        reports(&design),
        ["altium.pcb.approximated-body: 2 tilted cylinder 3D body(ies) drawn upright"]
    );
    let upright = [
        "",
        "|MODEL.3D.ROTX=180|MODEL.3D.ROTZ=45",
        "|MODEL.3D.ROTY=360",
    ];
    let design = bodies("TOP", &upright.map(cylinder));
    assert_eq!(reports(&design), Vec::<String>::new());
}

#[test]
fn a_body_without_its_points_is_no_model() {
    // AP8-13: nine vertices announced, none stored.
    let cut = |props: &str| {
        let mut record = body(props, &[]);
        let at = record.len() - 4;
        record[at..].copy_from_slice(&9_u32.to_le_bytes());
        record
    };
    let size = "|MODEL.MODELTYPE=2|MODEL.CYLINDER.RADIUS=10mil|MODEL.CYLINDER.HEIGHT=20mil";
    let design = bodies(
        "TOP",
        &[
            cut("|MODEL.MODELTYPE=0|MODEL.EXTRUDED.MAXZ=100mil|"),
            cut(&format!("{size}|")),
            cut(&format!("{size}|MODEL.2D.X=1mil|MODEL.2D.Y=2mil|")),
        ],
    );
    assert_eq!(
        heights(&design),
        [(0, 20 * MIL)],
        "the cylinder with a centre"
    );
    assert!(
        reported(&design, "2 3D body(ies) without complete geometry"),
        "{:?}",
        reports(&design)
    );
}

/// A 10 mil arc or circle about the origin.
fn arc(polygon: u16, radius: i32, angles: [f64; 2]) -> Vec<u8> {
    let mut b = head(1, 0, polygon, 0xFFFF);
    mils(&mut b, &[0, 0, radius]);
    b.extend(angles[0].to_le_bytes());
    b.extend(angles[1].to_le_bytes());
    mils(&mut b, &[10]);
    let mut out = vec![1];
    block(&mut out, &b);
    out
}

/// Two pads 100 mil apart on net 0, with a polygon of that net around them.
fn hatched(tracks: &[u8], arcs: &[u8]) -> Board {
    let nets = blocks(&["|NAME=SIG|"]);
    let parts = blocks(&["|SOURCEDESIGNATOR=R1|"]);
    let polygons = blocks(&[concat!(
        "|LAYER=TOP|NET=0|POURINDEX=0|HATCHSTYLE=90Degree|VX0=-50mil|VY0=-50mil",
        "|VX1=150mil|VY1=-50mil|VX2=150mil|VY2=50mil|VX3=-50mil|VY3=50mil|"
    )]);
    let pads = [pad("1", 1, 0, 0, 0, 0), pad("2", 1, 0, 0, 100, 0)].concat();
    board(
        &[
            ("Nets6", &nets),
            ("Components6", &parts),
            ("Polygons6", &polygons),
            ("Pads6", &pads),
            ("Tracks6", tracks),
            ("Arcs6", arcs),
        ],
        TWO,
    )
}

#[test]
fn hatched_pours_are_poured_copper() {
    // AP8-7: Altium stores a hatched pour as tracks and arcs that name their polygon.
    let ends = [0, 0, 100, 0];
    let arcs = [
        arc(0, 20, [0.0, 90.0]),
        arc(0, 20, [0.0, 0.0]),
        arc(0, 4, [0.0, 90.0]),
    ]
    .concat();
    let board = hatched(&track(1, 0, 0, ends), &arcs);
    assert_eq!(board.tracks.len(), 0);
    let mil2 = (MIL * MIL) as f64;
    let areas: Vec<_> = board.zones[0]
        .fill
        .iter()
        .map(|p| {
            let holes: f64 = p.holes.iter().map(|h| h.signed_area().abs()).sum();
            (p.outline.signed_area().abs() - holes) / mil2
        })
        .collect();
    let round = std::f64::consts::PI * 25.0;
    let quarter = std::f64::consts::PI * 100.0;
    // The arcs come first in the file. Areas are measured on flattened arcs.
    let want = [quarter + round, 4.0 * quarter, 1000.0 + round];
    assert_eq!(areas.len(), want.len());
    for (area, want) in areas.iter().zip(want) {
        assert!((area / want - 1.0).abs() < 0.005, "{areas:?} {want}");
    }
    let bounds = board.zones[0].fill[2].outline.bbox();
    assert_eq!(bounds.min.x, -5 * MIL);
    assert_eq!(bounds.max.x, 105 * MIL);
    // The arc under its own pen is still copper without a length.
    assert_eq!(board.graphics.len(), 1);
    assert_eq!(board.graphics[0].net, Some(0));
    // Reading measures nothing (AT-PCB-13.5).
    assert!(board.lengths.is_empty());
    let mut board = board;
    board.update_lengths();
    assert_eq!(board.lengths.nets[0].unrouted.len(), 1);

    // A track of no polygon, and one of a polygon past the list, are routing.
    for polygon in [0xFFFF, 7] {
        let mut board = hatched(&track(1, 0, polygon, ends), &[]);
        board.update_lengths();
        assert_eq!(board.tracks.len(), 1);
        assert_eq!(board.zones[0].fill.len(), 0);
        assert_eq!(board.lengths.nets[0].unrouted.len(), 0);
    }
    // So is one on another layer than its polygon.
    assert_eq!(hatched(&track(32, 0, 0, ends), &[]).tracks.len(), 1);
}

/// A region record of `BoardRegions` or `Regions6` on Multi-Layer; the first ring is the outline.
fn region(props: &str, rings: &[&[(f64, f64)]]) -> Vec<u8> {
    let mut b = head(74, 0xFFFF, 0xFFFF, 0xFFFF);
    b.resize(18, 0);
    b[14..16].copy_from_slice(&u16::try_from(rings.len() - 1).unwrap().to_le_bytes());
    block(&mut b, format!("{props}\0").as_bytes());
    for ring in rings {
        b.extend(u32::try_from(ring.len()).unwrap().to_le_bytes());
        for (x, y) in *ring {
            b.extend((x * 1e4).to_le_bytes());
            b.extend((y * 1e4).to_le_bytes());
        }
    }
    let mut out = vec![11];
    block(&mut out, &b);
    out
}

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> [(f64, f64); 4] {
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

const LIMIT: &str = "altium.pcb.size-limit";

#[test]
fn many_texts_cannot_repeat_one_long_string() {
    // AP8-5 b.
    let read = |count: usize, length: usize| {
        let mut wide = 1_u32.to_le_bytes().to_vec();
        wide.extend(u32::try_from(2 * length).unwrap().to_le_bytes());
        wide.extend("A\0".repeat(length).as_bytes());
        let mut texts = Vec::new();
        for _ in 0..count {
            let mut b = head(33, 0xFFFF, 0xFFFF, 0xFFFF);
            b.resize(119, 0);
            b[115..119].copy_from_slice(&1_u32.to_le_bytes());
            texts.push(5);
            block(&mut texts, &b);
            block(&mut texts, &[0]);
        }
        let design = doc(&[("WideStrings6", &wide), ("Texts6", &texts)], TWO);
        let limited = reported(&design, LIMIT);
        let texts = design.board.unwrap().texts;
        let bytes: usize = texts.iter().map(|t| t.text.text.len()).sum();
        (texts.len(), bytes, limited)
    };
    assert_eq!(read(3, 60_000), (3, 180_000, false));
    assert_eq!(read(3, 70_000), (0, 0, true));
    let (count, bytes, limited) = read(400, 60_000);
    assert!(
        limited && count == 279 && bytes <= 16 << 20,
        "{count} {bytes}"
    );
}

#[test]
fn many_texts_cannot_print_one_long_name() {
    let name = "R".repeat(500_000);
    let parts = blocks(&[&format!("|SOURCEDESIGNATOR={name}|")]);
    let texts = text(33, Some(41), "", None).repeat(500);
    let design = doc(&[("Components6", &parts), ("Texts6", &texts)], TWO);
    assert!(reported(&design, LIMIT), "{:?}", reports(&design));
    let board = design.board.unwrap();
    let bytes: usize = board.texts.iter().map(|t| t.text.text.len()).sum();
    assert_eq!(board.texts.len(), 500);
    assert!(bytes <= 64 * 500_000, "{bytes}");
}

#[test]
fn barcodes_share_one_total_of_bars() {
    let texts = text(33, None, &"A".repeat(250), Some(0)).repeat(400);
    let design = doc(&[("Texts6", &texts)], TWO);
    assert!(reported(&design, LIMIT), "{:?}", reports(&design));
    let bars = design.board.unwrap().graphics.len();
    assert!((200_000..=262_144).contains(&bars), "{bars}");
}

#[test]
fn many_rules_cannot_list_every_net() {
    // AP8-5 c.
    let names: Vec<_> = (0..4000).map(|i| format!("|NAME={i}|")).collect();
    let nets = blocks(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let read = |count: usize| {
        let mut rules = Vec::new();
        for _ in 0..count {
            rules.extend([0, 0]);
            block(
                &mut rules,
                b"|RULEKIND=Length|SCOPE1EXPRESSION=InNetClass('All Nets')|",
            );
        }
        let design = doc(&[("Nets6", &nets), ("Rules6", &rules)], TWO);
        let limited = reported(&design, LIMIT);
        let rules = design.board.unwrap().length_rules;
        assert_eq!(rules.len(), count, "no rule is lost");
        let ids: usize = rules.iter().map(|r| r.nets.len()).sum();
        (ids, limited)
    };
    assert_eq!(read(10), (40_000, false));
    assert_eq!(read(1200), (4_000_000, true));
}

#[test]
fn many_substacks_cannot_copy_every_layer() {
    // AP8-5 a.
    let mut props = String::from("|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil");
    for i in 1..1000 {
        write!(
            props,
            "|V9_STACK_LAYER{i}_LAYERID=262145|V9_STACK_LAYER{i}_DIELHEIGHT=1"
        )
        .unwrap();
    }
    for i in 0..1000 {
        write!(
            props,
            "|V9_SUBSTACK{i}_ID=a{i}|V9_SUBSTACK{i}_LAYERS=1,262145"
        )
        .unwrap();
    }
    let mut regions = Vec::new();
    for _ in 0..2000 {
        regions.extend(region(
            "|OBJECTKIND=BoardRegion|LAYERSTACKID=a0|",
            &[&rect(0., 0., 9., 9.)],
        ));
    }
    let design = doc(&[("BoardRegions", &regions)], &props);
    assert!(reported(&design, LIMIT), "{:?}", reports(&design));
    let board = design.board.unwrap();
    assert_eq!(board.stackup.len(), 1000, "the first substack");
    let rows: usize = board.stack_regions.iter().map(|r| r.layers.len()).sum();
    assert!(rows < 400_000, "{rows}");
}

#[test]
fn old_files_keep_the_names_of_mechanical_layers() {
    // AP8-14: without `V9_CACHE_LAYER` keys the names are in one of two older families.
    let texts = [
        text(57, None, ".Layer_Name", None),
        text(58, None, ".Layer_Name", None),
    ]
    .concat();
    let read = |props: &str| {
        let board = board(&[("Texts6", &texts)], props);
        let of = |i: usize| {
            let text = &board.texts[i];
            let info = board.layers.iter().find(|l| l.layer == text.layer);
            let color = info.and_then(|l| l.color).map(|c| (c.r, c.g, c.b));
            (text.layer, text.text.text.clone(), color)
        };
        (of(0), of(1))
    };
    let (one, two) = read(concat!(
        "|LAYER_V8_0NAME=Top Layer|LAYER_V8_0LAYERID=16777217",
        "|LAYER_V8_1NAME=Bottom Layer|LAYER_V8_1LAYERID=16842751",
        "|LAYER_V8_2NAME=Top Assembly|LAYER_V8_2LAYERID=16908289|LAYER_V8_2MECHKIND=AssemblyTop",
        "|LAYER_V8_2COLOR=255|LAYER_V8_3NAME=Notes|LAYER_V8_3LAYERID=16908290|",
    ));
    assert_eq!(
        (one.0, one.1.as_str()),
        (Layer::Fabrication(Side::Top), "Top Assembly")
    );
    assert_eq!(one.2, Some((255, 0, 0)));
    assert_eq!((two.0, two.1.as_str()), (Layer::Mechanical(2), "Notes"));

    let (one, two) = read(concat!(
        "|LAYER1NAME=Top Layer|LAYER1NEXT=32|LAYER32NAME=Bottom Layer",
        "|LAYER57NAME=Board Notes|LAYER57MECHENABLED=TRUE|LAYER57COLOR=65280",
        "|LAYER58NAME=Mechanical 2|LAYER58MECHENABLED=FALSE|",
    ));
    assert_eq!(
        (one.0, one.1.as_str()),
        (Layer::Mechanical(1), "Board Notes")
    );
    assert_eq!(one.2, Some((0, 255, 0)));
    assert_eq!(
        (two.0, two.1.as_str()),
        (Layer::Mechanical(2), ".Layer_Name")
    );
}

#[test]
fn values_repeated_per_layer_do_not_depend_on_the_order_of_a_map() {
    // AP8-15.
    let props = concat!(
        "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535",
        "|V9_STACK_LAYER2_SURFACEFINISH=ENIG|V9_STACK_LAYER10_SURFACEFINISH=Enig",
        "|V9_CACHE_LAYER2_LAYERID=16908289|V9_CACHE_LAYER2_COLOR=1|V9_CACHE_LAYER2_NAME=M",
        "|V9_CACHE_LAYER10_LAYERID=16908289|V9_CACHE_LAYER10_COLOR=2|",
    );
    for _ in 0..30 {
        let board = board(&[], props);
        assert_eq!(board.finish.as_deref(), Some("ENIG"));
        let layers = &board.layers;
        let mechanical = layers.iter().find(|l| l.layer == Layer::Mechanical(1));
        assert_eq!(mechanical.unwrap().color.unwrap().r, 2);
    }
}

const RIGID_FLEX: &str = concat!(
    "|V9_SUBSTACK0_ID={R}|V9_SUBSTACK0_NAME=Rigid|V9_SUBSTACK0_ISFLEX=FALSE",
    "|V9_SUBSTACK1_ID={F}|V9_SUBSTACK1_NAME=Flex|V9_SUBSTACK1_ISFLEX=TRUE",
    "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER0_COPTHICK=1mil|V9_STACK_LAYER0_{R}CONTEXT=0",
    "|V9_STACK_LAYER1_LAYERID=262145|V9_STACK_LAYER1_DIELHEIGHT=10mil",
    "|V9_STACK_LAYER1_{F}CONTEXT=1|V9_STACK_LAYER3_LAYERID=262146",
    "|V9_STACK_LAYER3_DIELHEIGHT=2mil|V9_STACK_LAYER4_LAYERID=65535",
    "|V9_STACK_LAYER4_COPTHICK=1mil|VX0=0mil|VY0=0mil|VX1=200mil|VY1=0mil",
    "|VX2=200mil|VY2=80mil|VX3=0mil|VY3=80mil|",
);

#[test]
fn an_opening_described_twice_is_one_cutout() {
    // AP8-11: by a board region's hole and by a cut-out region.
    let (hole, other) = (rect(20., 20., 60., 60.), rect(70., 20., 80., 60.));
    let regions = [
        region(
            "|OBJECTKIND=BoardRegion|LAYERSTACKID={R}|",
            &[&rect(0., 0., 100., 80.), &hole, &other],
        ),
        region(
            "|OBJECTKIND=BoardRegion|LAYERSTACKID={F}|",
            &[&rect(100., 0., 200., 80.)],
        ),
    ]
    .concat();
    let cut = region("|KIND=0|ISBOARDCUTOUT=TRUE|", &[&hole]);
    let board = board(
        &[("BoardRegions", &regions), ("Regions6", &cut)],
        RIGID_FLEX,
    );
    let areas = board.cutouts.iter().map(|c| c.signed_area().abs());
    let areas: Vec<_> = areas.map(|a| (a / (MIL * MIL) as f64).round()).collect();
    assert_eq!(
        areas,
        [1600.0, 400.0],
        "the second one has no cut-out region"
    );
}

#[test]
fn a_board_region_without_a_stack_is_reported() {
    // AP8-12.
    let on = |stack: &str, x: f64| {
        region(
            &format!("|OBJECTKIND=BoardRegion|LAYERSTACKID={stack}|"),
            &[&rect(x, 0., x + 100., 80.)],
        )
    };
    let regions = [on("{R}", 0.), on("{LOST}", 100.)].concat();
    let design = doc(&[("BoardRegions", &regions)], RIGID_FLEX);
    assert_eq!(design.board.as_ref().unwrap().stack_regions.len(), 1);
    assert!(
        reported(&design, "1 board region(s) without a known layer stack"),
        "{:?}",
        reports(&design)
    );
}

#[test]
fn the_hole_of_a_single_layer_pad_is_reported() {
    // AP8-10.
    let pads = [
        pad("1", 1, 0xFFFF, 0xFFFF, 0, 20),
        pad("2", 1, 0xFFFF, 0xFFFF, 90, 0),
        pad("3", 74, 0xFFFF, 0xFFFF, 180, 20),
    ]
    .concat();
    let design = doc(&[("Pads6", &pads)], TWO);
    assert_eq!(
        reports(&design),
        ["altium.pcb.unsupported-record: 1 hole(s) of single-layer pads skipped: not supported"]
    );
    let drills = design
        .board
        .unwrap()
        .pads
        .into_iter()
        .map(|p| p.drill.is_some());
    assert_eq!(drills.collect::<Vec<_>>(), [false, false, true]);
}

#[test]
fn a_component_without_a_positive_height_has_none() {
    let parts = blocks(&["|HEIGHT=0mil|", "|HEIGHT=-1mil|", "|HEIGHT=2mil|"]);
    let board = board(&[("Components6", &parts)], TWO);
    let heights: Vec<_> = board.components.iter().map(|c| c.height).collect();
    assert_eq!(heights, [None, None, Some(2 * MIL)]);
}

#[test]
fn openings_belong_to_the_part_of_their_copper() {
    // AP8-9.
    let info = blocks(&[concat!(
        "|PRIMITIVEINDEX=0|PRIMITIVEOBJECTID=Track|TYPE=Mask",
        "|SOLDERMASKEXPANSIONMODE=Manual|SOLDERMASKEXPANSION_MANUAL=2mil|"
    )]);
    let mut data = Vec::new();
    block(&mut data, b"FP");
    data.extend(track(1, 0xFFFF, 0xFFFF, [0, 0, 50, 0]));
    let file = compound(&[
        ("FP", &data),
        ("FP/ExtendedPrimitiveInformation/Data", &info),
    ]);
    let design = altium_tools::read_pcblib("a.PcbLib", &file).unwrap();
    let opening = &design.footprints[0].graphics[0];
    assert_eq!(opening.layer, Layer::SolderMask(Side::Top));
    assert_eq!(opening.component, Some(0));
}
