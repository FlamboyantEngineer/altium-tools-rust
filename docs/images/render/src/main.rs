//! Draws the README pictures of `altium-tools` as SVG files, from the sample files alone.
//! `../render.mjs` crops them, adds captions and saves PNG files. See `../README.md`.

use std::error::Error;
use std::path::Path;

use altium_tools::{DocumentTime, ReadOptions};
use altium_tools::write::{LibraryOptions, pcblib};
use ecad_model::board::Board;
use ecad_model::layer::{Layer, Side};
use ecad_model::schematic::{SchSymbol, Sheet};
use ecad_svg::{PcbOptions, SheetTheme, render_board, render_sheet};

/// The footprint and the symbols shown.
const FOOTPRINT: &str = "SQFP50P800X800X300_HS-33T300X300";
const SYMBOLS: [&str; 3] = [
    "PinProperties",
    "Mixed with shape and text",
    "Resistor - Standard",
];

fn main() -> Result<(), Box<dyn Error>> {
    let out = std::env::args()
        .nth(1)
        .ok_or("usage: render-doc-images <output folder>")?;
    let out = Path::new(&out);
    std::fs::create_dir_all(out)?;
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/samples");
    let read = |name: &str| -> Result<ecad_model::Design, Box<dyn Error>> {
        // A fixed clock, so that the pictures do not change from day to day.
        let options = ReadOptions {
            time: DocumentTime {
                date: "1/1/2026".to_owned(),
                time: "12:00:00 PM".to_owned(),
            },
            ..ReadOptions::default()
        };
        let bytes = std::fs::read(samples.join(name))?;
        Ok(altium_tools::read_any_with(name, &bytes, &options)?)
    };

    let board = read("simple.PcbDoc")?.board.ok_or("no board")?;
    let svg = render_board(&board, &PcbOptions::default());
    std::fs::write(out.join("board.svg"), svg)?;

    let sheet = read("simple.SchDoc")?.schematic.ok_or("no schematic")?;
    let svg = render_sheet(&sheet.sheets[0], &SheetTheme::altium());
    std::fs::write(out.join("sheet.svg"), svg)?;

    let footprints = read("Simple.PcbLib")?.footprints;
    std::fs::write(out.join("footprint.svg"), footprint(find(&footprints)?))?;

    // The same footprint, written to a new library and read back.
    let options = LibraryOptions {
        file_name: "written.PcbLib".to_owned(),
    };
    let written = pcblib(&footprints, &options);
    let back = altium_tools::read_pcblib("written.PcbLib", &written.bytes)?.footprints;
    std::fs::write(out.join("written.svg"), footprint(find(&back)?))?;

    let symbols = read("simple.SchLib")?.symbols;
    for (i, name) in SYMBOLS.iter().enumerate() {
        let symbol = symbols
            .iter()
            .find(|s| s.lib_id == *name)
            .ok_or("symbol not found")?;
        std::fs::write(out.join(format!("symbol-{}.svg", i + 1)), draw(symbol))?;
    }
    Ok(())
}

fn find(footprints: &[Board]) -> Result<&Board, &'static str> {
    footprints
        .iter()
        .find(|b| b.components[0].footprint == FOOTPRINT)
        .ok_or("footprint not found")
}

fn footprint(board: &Board) -> String {
    let side = Side::Top;
    render_board(
        board,
        &PcbOptions {
            layers: Some(vec![
                Layer::TOP_COPPER,
                Layer::Silkscreen(side),
                Layer::Fabrication(side),
                Layer::Courtyard(side),
                Layer::Mechanical(13),
                Layer::Mechanical(15),
            ]),
            margin: 500_000,
            ..PcbOptions::default()
        },
    )
}

/// A library symbol alone on an empty sheet.
fn draw(symbol: &SchSymbol) -> String {
    let sheet = Sheet {
        symbols: vec![symbol.clone()],
        ..Sheet::default()
    };
    render_sheet(&sheet, &SheetTheme::altium())
}
