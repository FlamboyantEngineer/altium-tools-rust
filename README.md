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

Test samples in `tests/samples` come from the Apache-2.0 `altium` crate; see `NOTICE.md`.

## Building

The format-neutral model lives in
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) (`crates/ecad-model`).
pcb-viewer-rust uses SHA-256 git objects, which Cargo cannot fetch as a git dependency, so
the readers use the model from a sibling checkout:

```text
work/
├── pcb-viewer-rust/      # ecad-model, ecad-project, ecad-svg, pcb-scene3d
├── kicad-tools-rust/
├── altium-tools-rust/
└── gerbers-tools-rust/
```

```sh
cargo test
cargo clippy --all-targets
```

Once the crates are published to crates.io the path dependency can become a version
dependency.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. This is a clean-room implementation written from file format documentation
and observed file contents; it contains no code from GPL-licensed ECAD libraries.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
