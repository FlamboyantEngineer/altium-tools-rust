//! Open libraries, copies between libraries, names in another case and reports of single items.

use std::io::{Cursor, Read as _, Write as _};

use altium_tools::library::{
    FootprintLibrary, ItemCopy, LibraryError, SymbolLibrary, copy_footprint, copy_symbol,
    put_footprint, put_symbol, read_footprint, read_symbol, remove_footprint, remove_symbol,
    symbol_bytes, update_footprint, update_symbol,
};
use altium_tools::write::{LibraryOptions, SymbolLibraryOptions, pcblib};
use altium_tools::{read_pcblib, read_schlib};
use ecad_model::board::{Board, Component, Graphic};
use ecad_model::geometry::{Point, Shape, Stroke};
use ecad_model::layer::Layer;

const SYMBOLS: &[u8] = include_bytes!("samples/simple.SchLib");
const FOOTPRINTS: &[u8] = include_bytes!("samples/Simple.PcbLib");
const MM: i64 = 1_000_000;

fn streams(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let paths: Vec<_> = cf.walk().filter(cfb::Entry::is_stream).collect();
    let read = |entry: cfb::Entry| {
        let mut data = Vec::new();
        cf.open_stream(entry.path())
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        // Windows joins the names with a backslash.
        let path = entry.path().to_string_lossy().replace('\\', "/");
        (path, data)
    };
    paths.into_iter().map(read).collect()
}

fn stream(bytes: &[u8], path: &str) -> Vec<u8> {
    let mut all = streams(bytes).into_iter();
    all.find(|(own, _)| own == path).unwrap().1
}

fn with_stream(bytes: &[u8], path: &str, data: &[u8]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).unwrap();
    cf.create_stream(path).unwrap().write_all(data).unwrap();
    cf.into_inner().into_inner()
}

fn drawn_on(name: &str, layer: Layer) -> Board {
    let mut b = Board::default();
    b.components.push(Component {
        footprint: name.into(),
        ..Component::default()
    });
    b.graphics.push(Graphic {
        layer,
        shape: Shape::Line {
            start: Point::ZERO,
            end: Point::new(MM, 0),
        },
        stroke: Stroke {
            width: 100_000,
            ..Stroke::default()
        },
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
        id: None,
    });
    b
}

/// AT-WR-6.5: what one library holds of a symbol, another one holds too.
#[test]
fn copied_symbols_are_as_they_were() {
    let from = SymbolLibrary::open(SYMBOLS).unwrap();
    let mut into = SymbolLibrary::new(&SymbolLibraryOptions::default());
    for name in from.names() {
        assert_eq!(into.copy(&from, &name, &name, false).unwrap(), [], "{name}");
    }
    let bytes = into.finish();
    let read = |bytes: &[u8]| read_schlib("", bytes).unwrap();
    assert_eq!(read(&bytes).symbols, read(SYMBOLS).symbols);
    assert_eq!(read(&bytes).diagnostics, read(SYMBOLS).diagnostics);
    // What no reader of this crate looks at is there as well.
    for name in from.names() {
        let sizes = |bytes: &[u8]| symbol_bytes(bytes, &name).unwrap().len();
        assert_eq!(sizes(&bytes), sizes(SYMBOLS), "{name}");
    }
    let has = |bytes: &[u8]| {
        let text = b"This is a description";
        let data = symbol_bytes(bytes, "PinProperties").unwrap();
        data.windows(text.len()).any(|w| w == text)
    };
    assert!(has(SYMBOLS) && has(&bytes));
}

/// AT-WR-6.5: the numbers of fonts are those of the other library.
#[test]
fn a_copied_symbol_brings_its_fonts_and_images() {
    let mut other = read_symbol(SYMBOLS, "Multipart 1").unwrap().item;
    other.lib_id = "Other".into();
    other.fields[0].text.style.font = Some("Courier New".into());
    other.fields[0].text.style.height = 3 * MM;
    let into = put_symbol(None, &other, false).unwrap().bytes;
    for name in ["PinOverrides", "Graphic 1"] {
        let copy = ItemCopy {
            from: SYMBOLS,
            name,
            into: Some(&into),
            new_name: "Copy: one",
        };
        let copied = copy_symbol(&copy, false).unwrap();
        assert_eq!(copied.diagnostics, []);
        let mut wanted = read_symbol(SYMBOLS, name).unwrap().item;
        wanted.lib_id = "Copy: one".into();
        for value in wanted.properties.values_mut() {
            if value == name {
                *value = "Copy: one".into();
            }
        }
        assert_eq!(copied.item, wanted);
        let kept = read_symbol(&copied.bytes, "Other").unwrap().item;
        assert_eq!(kept, read_symbol(&into, "Other").unwrap().item);
        // Again, but only in the place of the first.
        let again = ItemCopy {
            into: Some(&copied.bytes),
            ..copy
        };
        let taken = copy_symbol(&again, false);
        assert_eq!(
            taken.unwrap_err(),
            LibraryError::Exists("Copy: one".to_owned())
        );
        assert_eq!(copy_symbol(&again, true).unwrap().item, wanted);
    }
}

/// AT-WR-6.5
#[test]
fn an_image_of_the_same_name_is_not_exchanged() {
    let copy = ItemCopy {
        from: SYMBOLS,
        name: "Graphic 1",
        into: None,
        new_name: "Graphic 1",
    };
    let alone = copy_symbol(&copy, false).unwrap().bytes;
    let mut storage = stream(&alone, "/Storage");
    let last = storage.len() - 1;
    storage[last] ^= 1;
    let other = with_stream(&alone, "/Storage", &storage);
    let copy = ItemCopy {
        into: Some(&other),
        new_name: "Second",
        ..copy
    };
    let refused = copy_symbol(&copy, false);
    assert!(
        matches!(&refused, Err(LibraryError::Unsupported(why)) if why.contains("another image")),
        "{refused:?}"
    );
}

/// AT-WR-6.6
#[test]
fn copied_footprints_are_as_they_were() {
    let from = FootprintLibrary::open(FOOTPRINTS).unwrap();
    let mut into = FootprintLibrary::new(&LibraryOptions::default());
    for name in from.names() {
        assert_eq!(into.copy(&from, &name, &name, false).unwrap(), [], "{name}");
    }
    let bytes = into.finish();
    let read = |bytes: &[u8]| read_pcblib("", bytes).unwrap().footprints;
    for (got, wanted) in read(&bytes).iter().zip(read(FOOTPRINTS)) {
        let name = &wanted.components[0].footprint;
        assert_eq!(got.components, wanted.components, "{name}");
        assert_eq!(got.pads, wanted.pads, "{name}");
        assert_eq!(got.vias, wanted.vias, "{name}");
        assert_eq!(got.texts, wanted.texts, "{name}");
        assert_eq!(got.graphics, wanted.graphics, "{name}");
        assert_eq!(got.tracks, wanted.tracks, "{name}");
        assert_eq!(got.zones, wanted.zones, "{name}");
    }
    assert_eq!(read(&bytes).len(), from.names().len());
    // All streams of the items but those with their names in them.
    let own = |bytes: &[u8]| -> Vec<_> {
        let all = streams(bytes).into_iter();
        let all = all.filter(|(path, _)| path.matches('/').count() > 1);
        all.filter(|(path, _)| !path.starts_with("/Library/") && !path.ends_with("/Parameters"))
            .filter(|(path, _)| !path.starts_with("/FileVersionInfo"))
            .collect()
    };
    assert_eq!(own(&bytes), own(FOOTPRINTS));
}

/// AT-WR-6.6: a footprint of this library keeps its model, though both have one id.
#[test]
fn models_with_one_id_stay_apart() {
    use ecad_model::board::{Model3d, ModelFormat, ModelSource};
    let with = |data: &[u8]| {
        let mut b = drawn_on("A", Layer::Mechanical(1));
        b.components[0].models.push(Model3d {
            source: ModelSource::Embedded {
                name: "m.step".into(),
                data: data.to_vec().into(),
            },
            format: ModelFormat::Step,
            ..Model3d::from_path("")
        });
        pcblib(&[b], &LibraryOptions::default()).bytes
    };
    let (ours, theirs) = (with(b"ISO-10303-21;1"), with(b"ISO-10303-21;2"));
    let copy = ItemCopy {
        from: &theirs,
        name: "A",
        into: Some(&ours),
        new_name: "B",
    };
    let copied = copy_footprint(&copy, false).unwrap();
    let models = |bytes: &[u8], name: &str| {
        let read = read_footprint(bytes, name).unwrap().item;
        read.components[0].models.clone()
    };
    assert_eq!(models(&copied.bytes, "B"), models(&theirs, "A"));
    assert_eq!(models(&copied.bytes, "A"), models(&ours, "A"));
}

/// AT-WR-6.6
#[test]
fn a_layer_that_is_something_else_there_is_reported() {
    let library = |b: Board| pcblib(&[b], &LibraryOptions::default()).bytes;
    let courtyard = Layer::Courtyard(ecad_model::layer::Side::Top);
    let from = library(drawn_on("A", courtyard));
    // Mechanical 15 is a plain layer with drawings in the other library.
    let used = library(drawn_on("Plain", Layer::Mechanical(15)));
    let copy = |into: &[u8]| {
        let copy = ItemCopy {
            from: &from,
            name: "A",
            into: Some(into),
            new_name: "A",
        };
        copy_footprint(&copy, false).unwrap()
    };
    let there = copy(&used);
    let codes: Vec<_> = there.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["altium.lib.layer-approximated"]);
    assert_eq!(there.item.graphics[0].layer, Layer::Mechanical(15));

    let free = library(drawn_on("Plain", Layer::Mechanical(1)));
    let there = copy(&free);
    assert_eq!(there.diagnostics, []);
    assert_eq!(there.item.graphics[0].layer, courtyard);
}

/// AT-WR-1.3
#[test]
fn every_function_finds_a_name_in_another_case() {
    for name in ["multipart 1", "MULTIPART 1"] {
        let mut symbol = read_symbol(SYMBOLS, name).unwrap().item;
        assert_eq!(symbol.lib_id, "Multipart 1");
        symbol.value = "New".into();
        let changed = update_symbol(SYMBOLS, name, &symbol).unwrap();
        assert_eq!(changed.item.value, "New");
        assert_eq!(changed.item.lib_id, "Multipart 1");
        let left = remove_symbol(SYMBOLS, name).unwrap();
        assert_eq!(left, remove_symbol(SYMBOLS, "Multipart 1").unwrap());
    }
    for name in ["capc1608x09l", "Capc1608X09L"] {
        let mut chip = read_footprint(FOOTPRINTS, name).unwrap().item;
        assert_eq!(chip.components[0].footprint, "CAPC1608X09L");
        chip.components[0].height = Some(MM);
        let changed = update_footprint(FOOTPRINTS, name, &chip).unwrap();
        assert_eq!(changed.item.components[0].height, Some(MM));
        assert_eq!(changed.item.components[0].footprint, "CAPC1608X09L");
        let left = remove_footprint(FOOTPRINTS, name).unwrap();
        assert_eq!(left, remove_footprint(FOOTPRINTS, "CAPC1608X09L").unwrap());
    }

    // With both spellings in the library the exact one is meant.
    let upper = read_symbol(SYMBOLS, "Multipart 1").unwrap().item;
    let mut lower = upper.clone();
    lower.lib_id = "multipart 1".into();
    let options = SymbolLibraryOptions::default();
    let mut both = altium_tools::write::schlib(&[upper, lower], &options).bytes;
    for name in read_schlib("", &both).unwrap().symbols {
        let mut after = name.clone();
        after.value = format!("of {}", name.lib_id);
        both = update_symbol(&both, &name.lib_id, &after).unwrap().bytes;
    }
    for symbol in read_schlib("", &both).unwrap().symbols {
        assert_eq!(symbol.value, format!("of {}", symbol.lib_id));
    }
}

/// AT-WR-6.7: one library for many items gives what one file after the other gives.
#[test]
fn many_changes_are_the_same_as_one_at_a_time() {
    let mut symbol = read_symbol(SYMBOLS, "Multipart 1").unwrap().item;
    let mut library = SymbolLibrary::open(SYMBOLS).unwrap();
    let mut bytes = SYMBOLS.to_vec();
    for i in 0..40 {
        symbol.lib_id = format!("New {i}/{}", i % 7);
        assert_eq!(library.put(&symbol, false).unwrap(), []);
        bytes = put_symbol(Some(&bytes), &symbol, false).unwrap().bytes;
    }
    library.remove("New 3/3").unwrap();
    bytes = remove_symbol(&bytes, "New 3/3").unwrap();
    let mut after = library.read("New 4/4").unwrap().item;
    after.lib_id = "Renamed".into();
    library.update("New 4/4", &after).unwrap();
    bytes = update_symbol(&bytes, "New 4/4", &after).unwrap().bytes;
    assert_eq!(
        library.names(),
        altium_tools::library::symbol_names(&bytes).unwrap()
    );
    assert_eq!(streams(&library.finish()), streams(&bytes));

    let mut chip = read_footprint(FOOTPRINTS, "CAPC1608X09L").unwrap().item;
    let options = LibraryOptions::default();
    let mut library = FootprintLibrary::open(FOOTPRINTS).unwrap();
    let mut bytes = FOOTPRINTS.to_vec();
    for i in 0..10 {
        chip.components[0].footprint = format!("New {i}/{}", i % 7);
        assert_eq!(library.put(&chip, false).unwrap(), []);
        let put = put_footprint(Some(&bytes), &chip, &options, false).unwrap();
        bytes = put.bytes;
    }
    library.remove("new 3/3").unwrap();
    bytes = remove_footprint(&bytes, "New 3/3").unwrap();
    assert_eq!(streams(&library.finish()), streams(&bytes));
}

/// AT-WR-6.7
#[test]
fn a_failed_change_leaves_an_open_library_as_it_was() {
    let mut library = FootprintLibrary::open(FOOTPRINTS).unwrap();
    let before = library.clone().finish();
    let chip = library.read("CAPC1608X09L").unwrap().item;
    let exists = LibraryError::Exists("CAPC1608X09L".to_owned());
    assert_eq!(library.put(&chip, false).unwrap_err(), exists);
    let other = library.clone();
    let taken = library.copy(&other, "Four pads", "CAPC1608X09L", false);
    assert_eq!(taken.unwrap_err(), exists);
    assert_eq!(
        library.copy(&other, "Four pads", " ", false).unwrap_err(),
        LibraryError::NoName
    );
    let mut renamed = chip.clone();
    renamed.components[0].footprint = "Four pads".into();
    assert!(library.update("CAPC1608X09L", &renamed).is_err());
    assert_eq!(
        library.remove("None").unwrap_err(),
        LibraryError::Missing("None".to_owned())
    );
    assert_eq!(library.finish(), before);
}

/// AT-WR-6.1: the report of the reader for one item, and not that of its neighbours.
#[test]
fn reading_one_item_reports_what_is_wrong_with_it() {
    let path = "/CAPC1608X09L/Data";
    let mut data = stream(FOOTPRINTS, path);
    // A record of a kind that no version has.
    data.extend([99, 4, 0, 0, 0, 1, 2, 3, 4]);
    let library = with_stream(FOOTPRINTS, path, &data);
    let all = read_pcblib("", &library).unwrap().diagnostics;
    let before = read_pcblib("", FOOTPRINTS).unwrap().diagnostics;
    let new: Vec<_> = all.iter().filter(|d| !before.contains(d)).collect();
    assert_eq!(new.len(), 1, "{all:?}");
    let own = read_footprint(&library, "CAPC1608X09L")
        .unwrap()
        .diagnostics;
    assert!(own.contains(new[0]), "{own:?}");
    let other = read_footprint(&library, "Four pads").unwrap().diagnostics;
    assert_eq!(other, []);
}
