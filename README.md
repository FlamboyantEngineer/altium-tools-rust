# Altium Tools Rust

Reads Altium Designer files into the format-neutral `ecad-model`:

- `PcbDoc` and `PcbLib`: layers and stack-up, board outline and cut-outs, pads (including
  per-layer shapes and holes), tracks, arcs, vias, fills, regions and polygon pours, text,
  component bodies with embedded STEP models or extruded shapes;
- `SchDoc` and `SchLib`: components with parts and display modes, pins, wires, buses, net
  labels, power ports, ports, sheet symbols and entries, text frames and images;
- `PrjPcb` projects with variants (not-fitted parts and parameter overrides).

```rust
let design = altium_tools::read_any("board.PcbDoc", &std::fs::read(path)?)?;
let project = altium_tools::read_project(std::path::Path::new("design.PrjPcb"))?;
```

It also writes footprint libraries: `altium_tools::write::pcblib` turns footprints (one
component per board, as the readers produce them) into a `.PcbLib` with pads, lines, arcs,
regions and embedded STEP bodies. Pads Altium has no shape for (chamfered, trapezoid, custom)
become a small pad plus exact copper, mask and paste regions. `examples/pcblib_roundtrip.rs`
reads libraries, writes them again and compares.

`write::schlib` writes `.SchLib` symbol libraries, with the footprint each symbol uses.
`write::add_symbol` and `write::add_footprint` add one item to a library that exists, or
replace the one of the same name, and copy everything else byte for byte.
`write::update_symbol` and `write::update_footprint` change an item in place: pass a changed copy
of what the reader gives, and only what differs is written, so its other settings stay.
`write::remove_symbol` and `write::remove_footprint` take an item out. Names are compared
without case. What cannot be written (a footprint's free texts and holes outside pads, a
symbol's images and text boxes, model scale and others) is reported in the returned
diagnostics. A symbol named like an earlier one in the same call gets a `~1` suffix. Symbol
names lose a KiCad library prefix (`Device:R`); names read from an Altium file are kept whole,
since a colon can be part of them. A footprint name outside Windows-1252 is listed with
`_` for the characters Altium's lists cannot hold, and kept in full in the footprint's record.

Open the project to include project parameters, physical designators from
`.Annotation`, and signal harness connections across sheets. A hidden connector
type still identifies its bundle. A hidden pin's `HiddenNetName` parameter overrides
the pin name for connectivity. For indexed channels the compiled instance
name is the numeric net suffix. The parent sheet symbol retains its drawn caption.
The reader uses PCB placement order only when the full component paths establish
a complete, consistent set of indices for the repeated sheet.

For a renamed harness, the project reader checks the child port, connector
members and project `.Harness` declarations before replacing an unknown sheet
entry type. It reports the replacement and keeps the saved spelling in
`SourceHarnessType`. A conflicting definition or missing declaration file
prevents the replacement.

The reader resolves schematic expressions such as `=Title+', Schematic'` and
PCB special strings such as `'.PartNumber'-'.Revision'` before drawing. Sheet
parameters take precedence over project defaults. Unknown parameters stay visible.
The reader captures the local date and time once per project. For repeatable exports,
pass a fixed `DocumentTime` to `read_any_at` or `read_project_with_time`.

The local clock is behind the default feature `clock`. A caller that supplies the time, or only
writes libraries, can depend on this crate with `default-features = false` and build without
`jiff`: the readers that take no `DocumentTime` then leave date and time fields as written. In
a browser (`wasm32-unknown-unknown`) an application that keeps `clock` must enable jiff's `js`
feature itself; without it `DocumentTime::now` panics there. A library cannot make that choice,
since not every wasm host is a browser.

Test samples in `tests/samples` come from the Apache-2.0 `altium` crate; see `NOTICE.md`.

To serialize a parsed design, depend on `ecad-model` directly with its default
`serde` feature. The reader leaves that feature off.

## Building

Use Rust 1.95 or newer and Python 3.11 or newer. Keep a sibling checkout of
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) so Cargo can
resolve `../pcb-viewer-rust/crates/ecad-model`. Run the following commands from
`altium-tools-rust`. This repository includes its own build script.

### PowerShell

```powershell
python scripts/clean-build.py --preview build --locked
python scripts/clean-build.py build --locked
python scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked
python scripts/clean-build.py test --locked --test input_integrity
python scripts/clean-build.py run --locked --example summary -- tests/samples/simple.PcbDoc
python scripts/test_clean_build.py
```

### Linux and WSL

```sh
python3 scripts/clean-build.py --preview build --locked
python3 scripts/clean-build.py build --locked
python3 scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked
python3 scripts/clean-build.py test --locked --test input_integrity
python3 scripts/clean-build.py run --locked --example summary -- tests/samples/simple.PcbDoc
python3 scripts/test_clean_build.py
```

Every top-level compilation starts with a clean local `target`. The script takes
an exclusive lock before cleanup and keeps it through the last stage. Use
`--preview` to inspect the planned cleanup without modifying files. A literal
`:::` separates Cargo stages sharing one cleanup. The Clippy and test command
above reuses its own intermediates. Separate invocations clean again, even for
identical arguments. Finished outputs remain available until the next invocation.

Use the same script for `check`, `run`, `bench`, examples, release builds
(`build --locked --release`) and WebAssembly
(`check --locked --target wasm32-unknown-unknown` with that Rust target installed).
Plain Cargo and IDE tasks that launch Cargo directly bypass cleanup. Configure
compiling tasks to use this script. Formatting alone can use
`cargo fmt --all --check`.

Inherited Cargo output directory settings are ignored. Only the private local
`target` is cleaned. Keep project files and anything you need to retain outside
it. If cleanup is blocked, wait for other builds to finish and inspect the
reported paths before retrying. Compiling this reader as a dependency never
starts cleanup. A standalone build leaves sibling targets alone.

Keep Altium documents, libraries, examples, expected hashes and `tests/samples` read-only. Run sample comparisons in memory. Discard generated comparison data even when parsing or comparison fails. The
`input_integrity` integration test checks the Altium input hashes after
successful and failed operations.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. This is a clean-room implementation written from file format documentation
and observed file contents; it contains no code from GPL-licensed ECAD libraries.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
