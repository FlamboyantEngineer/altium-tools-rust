//! One item of a library at a time: what comes back is what the reader of the whole library gives.

use altium_tools::library::{
    LibraryError, footprint_bytes, footprint_names, put_footprint, put_symbol, read_footprint,
    read_symbol, remove_footprint, remove_symbol, symbol_bytes, symbol_names, update_footprint,
    update_symbol,
};
use altium_tools::write::LibraryOptions;
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::board::Board;
use ecad_model::geometry::Point;
use ecad_model::schematic::SchSymbol;

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/samples/{name}")).unwrap()
}

/// The symbol of a library by the reader of all of it.
fn symbol(library: &[u8], name: &str) -> SchSymbol {
    let all = read_schlib("", library).unwrap().symbols;
    all.into_iter().find(|s| s.lib_id == name).unwrap()
}

fn footprint(library: &[u8], name: &str) -> Board {
    let all = read_pcblib("", library).unwrap().footprints;
    let named = |b: &Board| b.components[0].footprint == name;
    all.into_iter().find(named).unwrap()
}

/// AT-WR-6.1
#[test]
fn one_item_reads_as_in_the_whole_library() {
    let library = sample("simple.SchLib");
    let all = read_schlib("", &library).unwrap().symbols;
    let names: Vec<_> = all.iter().map(|s| s.lib_id.clone()).collect();
    assert_eq!(symbol_names(&library).unwrap(), names);
    for symbol in &all {
        assert_eq!(read_symbol(&library, &symbol.lib_id).unwrap().item, *symbol);
    }

    let library = sample("Simple.PcbLib");
    let all = read_pcblib("", &library).unwrap().footprints;
    let names: Vec<_> = all
        .iter()
        .map(|b| b.components[0].footprint.clone())
        .collect();
    assert_eq!(footprint_names(&library).unwrap(), names);
    for (board, name) in all.iter().zip(&names) {
        assert_eq!(read_footprint(&library, name).unwrap().item, *board);
    }
}

/// AT-WR-6.1, AT-WR-1.3
#[test]
fn a_name_in_another_case_is_found_when_the_exact_one_is_not_there() {
    let library = sample("simple.SchLib");
    let mut twin = symbol(&library, "Multipart 1");
    assert_eq!(
        read_symbol(&library, "MULTIPART 1").unwrap().item.lib_id,
        "Multipart 1"
    );
    twin.lib_id = "multipart 1".into();
    let replaced = put_symbol(Some(&library), &twin, true).unwrap();
    assert_eq!(replaced.item.lib_id, "multipart 1");
    let library = sample("Simple.PcbLib");
    let found = read_footprint(&library, "capc1608x09l").unwrap().item;
    assert_eq!(found.components[0].footprint, "CAPC1608X09L");
}

/// AT-WR-6.3
#[test]
fn a_changed_symbol_comes_back_as_the_library_reads() {
    let library = sample("simple.SchLib");
    for old in read_schlib("", &library).unwrap().symbols {
        let mut new = old.clone();
        new.lib_id = format!("{} B", old.lib_id);
        new.value = "changed".into();
        if let Some(pin) = new.pins.first_mut() {
            pin.name = "IN".into();
        }
        // Pins that several parts share are refused, which the change of the value is not.
        let changed = update_symbol(&library, &old.lib_id, &new).unwrap_or_else(|_| {
            new.pins.clone_from(&old.pins);
            update_symbol(&library, &old.lib_id, &new).unwrap()
        });
        assert_eq!(changed.item.value, "changed");
        assert_eq!(changed.item, symbol(&changed.bytes, &new.lib_id));

        new.lib_id = "Another".into();
        let added = put_symbol(Some(&library), &new, false).unwrap();
        assert_eq!(added.item, symbol(&added.bytes, "Another"));
        assert_eq!(
            added.bytes,
            put_symbol(Some(&library), &new, false).unwrap().bytes
        );
        let alone = put_symbol(None, &new, false).unwrap();
        assert_eq!(alone.item, symbol(&alone.bytes, "Another"));
    }
}

/// AT-WR-6.3
#[test]
fn a_changed_footprint_comes_back_as_the_library_reads() {
    let library = sample("Simple.PcbLib");
    let options = LibraryOptions::default();
    for old in read_pcblib("", &library).unwrap().footprints {
        let name = &old.components[0].footprint;
        let mut new = old.clone();
        new.components[0].footprint = format!("{name} B");
        new.components[0].height = Some(1_270_000);
        if let Some(pad) = new.pads.first_mut() {
            pad.position = pad.position + Point::from_mm(0.254, 0.0);
        }
        let changed = update_footprint(&library, name, &new).unwrap();
        assert_eq!(changed.item.components[0].height, Some(1_270_000));
        assert_eq!(
            changed.item,
            footprint(&changed.bytes, &format!("{name} B"))
        );

        new.components[0].footprint = "Another".into();
        let added = put_footprint(Some(&library), &new, &options, false).unwrap();
        assert_eq!(added.item, footprint(&added.bytes, "Another"));
        let plain = put_footprint(Some(&library), &new, &LibraryOptions::default(), false).unwrap();
        assert_eq!(added.bytes, plain.bytes);
        assert_eq!(added.diagnostics, plain.diagnostics);
        let alone = put_footprint(None, &new, &options, false).unwrap();
        assert_eq!(alone.item, footprint(&alone.bytes, "Another"));
    }
}

/// AT-WR-6.1, AT-WR-6.2
#[test]
fn errors_say_what_is_wrong() {
    let (symbols, footprints) = (sample("simple.SchLib"), sample("Simple.PcbLib"));
    let missing = LibraryError::Missing("None".into());
    assert_eq!(read_symbol(&symbols, "None").unwrap_err(), missing);
    assert_eq!(read_footprint(&footprints, "None").unwrap_err(), missing);
    assert_eq!(remove_symbol(&symbols, "None").unwrap_err(), missing);
    assert_eq!(remove_footprint(&footprints, "None").unwrap_err(), missing);

    let is_no_library = |e: LibraryError| matches!(e, LibraryError::WrongFile { .. });
    for bytes in [&b"text"[..], &footprints] {
        assert!(is_no_library(symbol_names(bytes).unwrap_err()));
        assert!(is_no_library(read_symbol(bytes, "None").unwrap_err()));
    }
    for bytes in [&b"text"[..], &symbols] {
        assert!(is_no_library(footprint_names(bytes).unwrap_err()));
        assert!(is_no_library(read_footprint(bytes, "None").unwrap_err()));
    }
    let chip = read_symbol(&symbols, "Multipart 1").unwrap().item;
    assert_eq!(
        put_symbol(Some(&symbols), &chip, false).unwrap_err(),
        LibraryError::Exists("Multipart 1".into())
    );
}

/// AT-WR-6.4
#[test]
fn the_bytes_of_an_item_change_with_it_alone() {
    let library = sample("simple.SchLib");
    let names = symbol_names(&library).unwrap();
    let mut symbol = read_symbol(&library, &names[0]).unwrap().item;
    symbol.value = "changed".into();
    let changed = update_symbol(&library, &names[0], &symbol).unwrap().bytes;
    for name in &names {
        let (old, new) = (symbol_bytes(&library, name), symbol_bytes(&changed, name));
        assert_ne!(old.as_ref().unwrap().as_slice(), []);
        assert_eq!(old == new, *name != names[0], "{name}");
    }

    let library = sample("Simple.PcbLib");
    let names = footprint_names(&library).unwrap();
    let mut board = read_footprint(&library, &names[0]).unwrap().item;
    board.components[0].height = Some(1_270_000);
    let changed = update_footprint(&library, &names[0], &board).unwrap().bytes;
    for name in &names {
        let (old, new) = (
            footprint_bytes(&library, name),
            footprint_bytes(&changed, name),
        );
        assert_ne!(old.as_ref().unwrap().as_slice(), []);
        assert_eq!(old == new, *name != names[0], "{name}");
    }

    let upper = names[0].to_uppercase();
    assert_eq!(
        footprint_bytes(&library, &upper),
        footprint_bytes(&library, &names[0])
    );
    let missing = Err(LibraryError::Missing("none".into()));
    assert_eq!(footprint_bytes(&library, "none"), missing);
    assert!(matches!(
        symbol_bytes(&library, "none"),
        Err(LibraryError::WrongFile { .. })
    ));
}

/// AT-WR-6.8
#[test]
fn a_library_saved_as_ascii_says_so() {
    let ascii = b"|RECORD=Board|KIND=Protel_Advanced_PCB_Library|";
    let names = footprint_names(ascii).map(|n| n.len());
    let part = altium_tools::library::extract_footprints(ascii).map(|n| n.len());
    for (result, expected) in [
        (names, "Altium footprint library (.PcbLib)"),
        (part, "board document"),
    ] {
        assert_eq!(result, Err(LibraryError::Ascii { expected }));
    }
    let text = LibraryError::Ascii { expected: "board" }.to_string();
    assert!(text.contains("ASCII") && text.contains("binary"), "{text}");
}
