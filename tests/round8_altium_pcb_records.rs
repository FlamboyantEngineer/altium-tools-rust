//! Round 8 regressions of the board reader, built from synthetic documents: names outside
//! Windows-1252, barcodes, 3D bodies, hatched pours, limits, layer names and board regions.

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
