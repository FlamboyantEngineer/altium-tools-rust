# Specifications

Each file specifies one area: what the library accepts, how it maps into
[`ecad-model`](https://github.com/FlamboyantEngineer/pcb-viewer-rust), what it leaves out and what
it reports. A requirement has an id, `AT-<AREA>-<n>.<m>`. A behaviour change updates its
requirement and its tests in the same pull request.

| File | Area | Main tests |
| --- | --- | --- |
| [CONTAINER.md](CONTAINER.md) | Compound files, property records, binary records, values | unit tests in `src/compound.rs`, `src/props.rs`, `src/binary.rs` |
| [BOARD.md](BOARD.md) | Boards (`.PcbDoc`) | `tests/pcb.rs`, `tests/board_records.rs`, `tests/placement.rs`, unit tests in `src/pcb/` |
| [FOOTPRINT-LIBRARY.md](FOOTPRINT-LIBRARY.md) | Footprint libraries (`.PcbLib`), reading | `tests/pcb.rs`, `tests/board_records.rs` |
| [SCHEMATIC.md](SCHEMATIC.md) | Schematic sheets (`.SchDoc`, `.SchDot`) | `tests/sch.rs`, `tests/sch_records.rs`, `tests/sch_artwork.rs` |
| [SYMBOL-LIBRARY.md](SYMBOL-LIBRARY.md) | Symbol libraries (`.SchLib`), reading | `tests/sch.rs`, `tests/saved_schematic.rs`, `tests/sch_records.rs` |
| [PROJECT.md](PROJECT.md) | Projects (`.PrjPcb`): documents, variants, channels, net naming; finding designs | unit tests in `src/project.rs`, `tests/designs.rs`, `tests/project_documents.rs`, `tests/saved_schematic.rs` |
| [TEXT.md](TEXT.md) | Expressions and special strings | unit tests in `src/parameters.rs`, `tests/sch_records.rs` |
| [WRITING.md](WRITING.md) | Writing libraries, and adding, changing and removing items, taking items out of designs | `tests/write_pcblib.rs`, `tests/libraries.rs`, `tests/library_updates.rs`, `tests/library_edit.rs`, `tests/library_drawings.rs`, `tests/library_items.rs`, `tests/library_losses.rs`, `tests/extract.rs` |
| [EDIT.md](EDIT.md) | Changing boards and fields, simulation models and probes of a schematic in place (feature `edit`) | `tests/edit.rs`, `tests/edit_fields.rs`, `tests/edit_simulation.rs`, unit tests in `src/edit/` |
| [LIMITS.md](LIMITS.md) | Errors, limits, diagnostics, features | `tests/sch_records.rs`, `tests/board_records.rs`, `tests/library_updates.rs`, `tests/project_documents.rs` |

## Conventions

- Lengths in the model are whole nanometres (`Coord`, `i64`). The y axis points up and angles are
  degrees counter-clockwise, on boards and sheets alike.
- `KEY` in capitals is a property key of the file. Keys match without regard to ASCII case.
- A missing key has the value the requirement names. Where none is named, a missing number is 0, a
  missing text is empty and a missing flag is false.
- "Reported" means a `Diagnostic` with the code in [LIMITS.md](LIMITS.md). "Skipped" means that
  the item is not in the model.
- "Not supported" means that the file may hold it and the library does not read or write it.
