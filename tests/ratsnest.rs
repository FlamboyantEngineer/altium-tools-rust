//! Colours and visibility of connection lines, and jumper parts (AT-PCB-8.10, AT-PCB-13.7).

use std::io::{Cursor, Write as _};

use ecad_model::board::{Board, Jumper};
use ecad_model::geometry::Color;
use ecad_model::ratsnest::Ratsnest;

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

/// A square pad of 40 mil on the top, without the bytes after `length`.
fn pad(net: u16, component: u16, x: i32, jumper: i16, length: usize) -> Vec<u8> {
    let mut main = vec![0; 13];
    main[0] = 1;
    main[3..5].copy_from_slice(&net.to_le_bytes());
    main[5..7].copy_from_slice(&u16::MAX.to_le_bytes());
    main[7..9].copy_from_slice(&component.to_le_bytes());
    for mil in [x, 0, 40, 40, 40, 40, 40, 40, 0] {
        main.extend((mil * 10_000).to_le_bytes());
    }
    main.extend([2, 2, 2]);
    main.resize(110, 0);
    main.extend(jumper.to_le_bytes());
    main.resize(length, 0);
    let mut out = vec![2];
    for part in [&b"\x011"[..], &[], &[], &[], &main, &[]] {
        block(&mut out, part);
    }
    out
}

fn read(nets: &[&str], pads: &[Vec<u8>]) -> Board {
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let props = "|V9_STACK_LAYER0_LAYERID=1|V9_STACK_LAYER1_LAYERID=65535|";
    let parts = ["|SOURCEDESIGNATOR=JP1|", "|SOURCEDESIGNATOR=JP2|"];
    for (name, bytes) in [
        ("Board6", blocks(&[props])),
        ("Nets6", blocks(nets)),
        ("Components6", blocks(&parts)),
        ("Pads6", pads.concat()),
    ] {
        file.create_storage(name).unwrap();
        let mut stream = file.create_stream(format!("{name}/Data")).unwrap();
        stream.write_all(&bytes).unwrap();
    }
    let bytes = file.into_inner().into_inner();
    let design = altium_tools::read_pcbdoc("demo.PcbDoc", &bytes).unwrap();
    design.board.unwrap()
}

const NONE: u16 = u16::MAX;

#[test]
fn nets_keep_the_colour_of_their_lines_and_whether_they_are_shown() {
    let nets = [
        // Red is the low byte.
        "|NAME=A|COLOR=255|VISIBLE=TRUE|",
        "|NAME=B|COLOR=7709086|VISIBLE=FALSE|",
        "|NAME=C|",
    ];
    let board = read(&nets, &[]);
    let colors: Vec<_> = board.net_display.colors.into_iter().collect();
    let want = [
        (0, Color::rgb(255, 0, 0)),
        (1, Color::rgb(0x9E, 0xA1, 0x75)),
    ];
    assert_eq!(colors, want);
    assert_eq!(board.net_display.hidden, [1].into());
    assert!(!board.net_display.all_hidden);
}

#[test]
fn pads_of_one_part_with_one_jumper_number_are_joined_by_a_wire() {
    let pads = [
        pad(0, 0, 0, 1, 120),
        pad(0, 0, 200, 1, 120),
        // The same number on another part, no number, and no part.
        pad(0, 1, 400, 1, 120),
        pad(0, 1, 600, 0, 120),
        pad(0, NONE, 800, 1, 120),
        // A record that ends before the number.
        pad(0, 0, 1000, 1, 110),
    ];
    let board = read(&["|NAME=A|"], &pads);
    let jumper = |drawn| Jumper {
        pads: vec![0, 1],
        drawn,
    };
    assert_eq!(board.jumpers, [jumper(true)]);
    let lines = Ratsnest::of(&board);
    assert_eq!((lines.open.len(), lines.jumpers.len()), (4, 1));

    let board = read(&["|NAME=A|JUMPERSVISIBLE=FALSE|"], &pads);
    assert_eq!(board.jumpers, [jumper(false)]);
    let hidden = Ratsnest::of(&board);
    assert_eq!((hidden.open, hidden.jumpers), (lines.open, vec![]));
}
