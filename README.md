# Altium Tools Rust

[![CI](https://github.com/FlamboyantEngineer/altium-tools-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/FlamboyantEngineer/altium-tools-rust/actions/workflows/ci.yml)

A Rust library that reads Altium Designer files: boards, schematics, libraries and projects. The
result is the format-neutral design model `ecad-model`, with plain structs for pads, tracks,
symbols, pins and wires, so that code written for the model does not need to know the file
format. The library also writes footprint and symbol libraries, and adds, changes and removes
single items in existing ones. It is pure Rust without `unsafe` code and builds for WebAssembly.

![A small two-layer board read from a PcbDoc, with its pads, tracks, vias and silkscreen text labelled](docs/images/board.png)

![A schematic sheet read from a SchDoc: three symbols connected by wires, with power ports](docs/images/sheet.png)

![Three symbols of a SchLib: one with every pin property, one with shapes and text, and a resistor](docs/images/symbols.png)

![A 32-pin SQFP footprint as read from a PcbLib, next to the same footprint after writing and reading it again](docs/images/footprint.png)

The pictures are [made from the test samples](docs/images/README.md). Drawing is not part of this
library.

## What is supported

| File | Read | Written | Not supported |
| --- | --- | --- | --- |
| Board `.PcbDoc` | Stack-up, outline and cut-outs, pads with per-layer shapes, tracks, arcs, vias, fills, regions, polygon pours, text, components, length rules, embedded STEP models and extruded bodies; the design rules for new copper | Parts, tracks, vias and the layer stack of an existing board, with the feature `edit` | Other design rules; dimensions other than linear ones |
| Footprints `.PcbLib` | As boards, one board for each footprint | Pads, lines, arcs, regions, keep-outs, through vias, texts, STEP bodies; new files, and items added, changed or removed in a file | Writing blind vias |
| Schematic `.SchDoc`, `.SchDot` | Symbols with parts, pins, wires, buses, net labels, power ports, ports, sheet symbols, harnesses, text, images | Fields and simulation models of parts and simulation probes in an existing sheet, with the feature `edit` | |
| Symbols `.SchLib` | As schematics, every part of a symbol | Parts, pins, shapes, texts, parameters, footprint names with pad map; new files, and items added, changed or removed in a file | Writing images and text frames |
| Project `.PrjPcb` | Its sheets and board, parameters, variants, channels, net names across sheets | More documents in an existing file | Integrated and database libraries |

Only the binary files of Altium Designer are read, not ASCII ones, except for schematic sheets
saved as text. What a reader skips or a writer leaves out is listed in the diagnostics of the
result. The [specifications](specs/README.md) have the details, including the
[known gaps of the writers](specs/WRITING.md).

## Install

The crate is not published. It uses `ecad-model` from a checkout of
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) next to its own, and needs Rust 1.95 or newer:

```sh
git clone https://github.com/FlamboyantEngineer/pcb-viewer-rust
git clone https://github.com/FlamboyantEngineer/altium-tools-rust
cd altium-tools-rust
cargo build --locked
```

In a project beside them:

```toml
[dependencies]
altium-tools = { path = "../altium-tools-rust" }
ecad-model = { path = "../pcb-viewer-rust/crates/ecad-model" }
```

| Feature | Default | Adds | Cost |
| --- | --- | --- | --- |
| `serde` | No | Serialization of the project types, `FileKind` and changed fields | `serde` |
| `edit` | No | `edit`: moves parts and changes tracks and vias of a `.PcbDoc` in place, many at once; changes its layer stack; sets values, other fields and simulation models of the parts in a `.SchDoc`, and its simulation probes | The crate `ecad-edit` of pcb-viewer-rust |

To show the current date and time in the title blocks that print them, pass a `DocumentTime` to
`read_any_with` in its `ReadOptions`, or to `read_project_from` in its `ProjectOptions`; without one
such fields stay as written. The library reads no clock itself. The options also leave out 3D models
and pictures, or bound what they unpack to.

To serialize a design, enable the `serde` feature of `ecad-model`, which is on by default there.

## Use

Read one file. The extension of the name chooses the reader, or else what is in the file:

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read("tests/samples/simple.PcbDoc")?;
    let design = altium_tools::read_any("simple.PcbDoc", &bytes)?;
    let board = design.board.expect("a PcbDoc holds a board");
    for component in &board.components {
        println!("{} at {:?}", component.designator, component.position);
    }
    for note in &design.diagnostics {
        println!("{}: {}", note.code, note.message);
    }
    Ok(())
}
```

Open a project with all its documents, which also resolves net names across sheets:

```rust,no_run
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let design = altium_tools::read_project("design.PrjPcb".as_ref())?;
    for variant in &design.variants {
        println!("variant {}", variant.name);
    }
    Ok(())
}
```

`project::read_project_from` reads one from any source of files, such as an upload or an archive, and
`project::open_project` also tells which document became what. Both can take another board than the first.

Find out what a folder or an upload holds, and open it. The reader for each design is chosen for you:

```rust
use altium_tools::{find_designs, open_design, project::ProjectOptions};
use ecad_model::files::Folder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut folder = Folder::new("tests/samples").ignoring_case();
    for found in find_designs(&folder.paths()?, &mut folder) {
        let loaded = open_design(&found, &mut folder, &ProjectOptions::default())?;
        println!("{}: read from {} files", found.name, loaded.read.len());
    }
    Ok(())
}
```

A map of paths and bytes takes the place of `Folder` for files in memory. `FileKind::of` tells a file by its name and
`FileKind::of_bytes` by its content. For KiCad's files, `kicad-tools` has functions with the same names and results.

`pcb::read_rules` gives the clearances, widths and via sizes that the design rules of a board ask for.

Write a library, and add a symbol to an existing one:

```rust
use altium_tools::library::put_symbol;
use altium_tools::write::{LibraryOptions, pcblib};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read("tests/samples/Simple.PcbLib")?;
    let footprints = altium_tools::read_pcblib("Simple.PcbLib", &bytes)?.footprints;
    let written = pcblib(&footprints, &LibraryOptions { file_name: "new.PcbLib".into() });
    println!("{} bytes, {} notes", written.bytes.len(), written.diagnostics.len());

    let library = std::fs::read("tests/samples/simple.SchLib")?;
    let mut symbol = altium_tools::read_schlib("simple.SchLib", &library)?.symbols[0].clone();
    symbol.lib_id = "My symbol".into();
    let changed = put_symbol(Some(&library), &symbol, false)?;
    assert!(changed.bytes.len() > library.len());
    Ok(())
}
```

`library` has a function for each thing to do with one item, for symbols and footprints alike: list, read, put,
copy, update and remove. `update_symbol` and `update_footprint` change an item in place: pass a changed copy of
what the reader gives, and only what differs is written, so its other settings stay. `copy_symbol` and
`copy_footprint` move an item to another library with all that this crate does not read. For more than one item
open a `SymbolLibrary` or `FootprintLibrary`, which have the same as methods.
`extract_symbol` and `extract_footprint` take a part out of a `.SchDoc` or `.PcbDoc` file as a
library item, also when the library it came from is lost.

[examples/summary.rs](examples/summary.rs) prints what a file holds, and
[examples/pcblib_roundtrip.rs](examples/pcblib_roundtrip.rs) compares a library with its copy.
[Check a collection of native files](docs/interoperability.md) with the read-only
[verify_files example](examples/verify_files.rs).

## Documentation

- [specs/](specs/README.md): what is read and written, area by area, with limits and diagnostics.
- API documentation: `cargo doc --locked --no-deps --open`. Every public item is documented.

## Build and test

With `pcb-viewer-rust` beside this checkout, plain Cargo is all it takes:

```sh
cargo test --locked --features edit
cargo clippy --locked --all-targets --features edit -- -D warnings
cargo run --locked --example summary -- tests/samples/simple.PcbDoc
```

The clean build script below checks SHA-256 digests of the original Altium samples before and after
tests. Use `cargo test --locked --test input_integrity` for in-memory comparison failures and
`cargo test --locked --features edit` for changes to test copies. Keep old `sample-readonly`
and `verify-devmerge-diff` source snapshots, logs and arguments in `target/evidence`.
Do not create another scratch Cargo project for those comparisons.

Use `cargo test --locked --features edit --test input_integrity --test edit`
to verify an unreadable comparison copy and repeated edits with multiple backups.
The original sample stays read-only. Each writable copy has its own job directory,
and tests validate the owner and hold the run's shared lease.

The viewer runner creates a marked `.pcb-test-*` directory for synthetic file
tests. Tests hold a shared file lock. The runner removes known outputs on
success or failure and checks interrupted runs again on the next test.
Busy, redirected, unmarked or unexpected files stay in place.

### Clean builds, as in CI

CI builds through a script that starts each build with a clean `target`. It needs Python 3.11 or newer.

```sh
python3 scripts/clean-build.py build --locked
python3 scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked
python3 scripts/clean-build.py run --locked --example summary -- tests/samples/simple.PcbDoc
cargo fmt --check
```

In PowerShell use `python` in place of `python3`.

- `:::` separates Cargo stages that share one cleanup.
- `--preview` before the command shows what would be removed, and removes nothing.
- Only the local `target` is cleaned; output folders set in the environment are ignored. Keep
  nothing of yours in it. If a cleanup is blocked, let other builds finish and check the paths it
  prints.
- Plain Cargo and an IDE do not go through the script. Building this library as a dependency never cleans.
- The script is a launcher for the one in `pcb-viewer-rust`, which also has its tests.

Files in `tests/samples` are read-only: tests work on them in memory, and `input_integrity`
checks that they did not change.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. The test samples and the dependencies have their own licenses, listed in
[THIRD-PARTY.md](THIRD-PARTY.md).

This is an independent implementation. The record layouts were learned from sample files and from
KiCad\'s Altium importer; the code is this project\'s own.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
