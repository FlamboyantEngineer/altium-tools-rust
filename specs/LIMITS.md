# Errors, limits, diagnostics and features

## AT-LIM-1 Errors

- **AT-LIM-1.1** `read_any` and `read_any_with` choose the reader by file extension, in any case:
  `.PcbDoc`, `.PcbLib`, `.SchDoc`, `.SchDot`, `.SchLib`. A name with another extension or none is
  chosen by the bytes (AT-LIM-1.5). What is none of these is `Error::Unsupported`.
  Projects need `read_project`. `FileKind` has the extensions of all kinds of files.
- **AT-LIM-1.2** `Error::NotCompound` means that the container cannot be opened,
  `Error::MissingStream` that a required stream is missing, `Error::Io` that a project file
  could not be read, with its path. The required streams are `Board6/Data` of a board and `FileHeader`
  of a sheet. A symbol library needs `FileHeader` and a footprint library `Library/Data`, unless there
  are items to read without it. In libraries these streams may be damaged, which is reported. A
  `FileHeader` that says another kind of file, such as a sheet opened as a symbol library, is
  `Error::Unsupported`, and a board or schematic opened as a footprint library is
  `Error::MissingStream`.
- **AT-LIM-1.3** Damage inside a document is reported as a diagnostic where the format allows reading
  on.
- **AT-LIM-1.4** The crate has no `unsafe` code.
- **AT-LIM-1.5** `FileKind::of_bytes` tells the kind from the bytes: the streams of a compound file, the
  sections of a project or annotation file, or the first record of an ASCII document. A sheet template
  is a sheet, a library package is a project, and harness files are not known.
- **AT-LIM-1.6** Boards and libraries saved as ASCII are `Error::Ascii`. ASCII sheets are read.
- **AT-LIM-1.7** `ReadOptions` leaves out 3D models or pictures, or bounds the bytes that each of the two
  unpacks to in one document. A model that is left out keeps its name and place; only what does not
  fit is reported.

## AT-LIM-2 Limits

| Id | Limit | Value | Constant |
| --- | --- | --- | --- |
| **AT-LIM-2.1** | One embedded 3D model, inflated | 256 MiB | `limits::MAX_INFLATED` |
| **AT-LIM-2.2** | One image, inflated | 64 MiB | `sch::MAX_IMAGE` |
| **AT-LIM-2.3** | All images of a document | 256 MiB, or less by AT-LIM-1.7 | `sch::MAX_IMAGES` |
| **AT-LIM-2.4** | Pin side streams of a symbol library | 64 MiB | `sch::MAX_PIN_SIDE_BYTES` |
| **AT-LIM-2.5** | Parts read of a library symbol | 256 | `sch::MAX_LIBRARY_PARTS` |
| **AT-LIM-2.6** | Sheet zones a side | 512 | `sch::MAX_FRAME_ZONES` |
| **AT-LIM-2.7** | Checks of port ends against diagonal wires, per sheet | 4 194 304 | `port_reach::MAX_DIAGONAL_CHECKS` |
| **AT-LIM-2.8** | Repeated channels per sheet | 4096 | `project::MAX_REPEATED_CHANNELS` |
| **AT-LIM-2.9** | Vertices of one region ring | 1 000 000 | in `float_vertices`, `shape_vertices` |
| **AT-LIM-2.10** | xSignals of a board | 100 000 | in `read_xsignals` |
| **AT-LIM-2.11** | Resolved text | 65 536 bytes | `parameters::MAX_TEXT` |
| **AT-LIM-2.12** | Sheet instances | 65 536 | in `ecad-model` |
| **AT-LIM-2.13** | All 3D models of a board or footprint library, inflated | 1 GiB, or as AT-LIM-1.7 says | `ReadOptions::max_embedded` |
| **AT-LIM-2.14** | One board text, and all of a file (counted per layer, with model names); the total again for resolved special strings | 65 536 bytes, 16 MiB | `limits::MAX_TEXT`, `limits::MAX_TEXTS` |
| **AT-LIM-2.15** | Bars of all barcodes of a file | 262 144 | `limits::MAX_BARS` |
| **AT-LIM-2.16** | Substacks of a board, and the layer rows copied into substacks and board regions | 256, 32 MiB | `limits::MAX_SUBSTACKS`, `limits::MAX_STACK_COPIES` |
| **AT-LIM-2.17** | Nets, xSignals and class names listed by the rules, pairs and signals of a board | 4 000 000 | `limits::MAX_NAMED` |
| **AT-LIM-2.18** | Checks of wire ends and pins against directions of diagonal wires, per sheet | 4 194 304 | `junctions::MAX_DIRECTION_CHECKS` |
| **AT-LIM-2.19** | Record bytes repeated for the parts of the symbols of a library | 64 MiB | `sch::MAX_REPEATED_BYTES` |
| **AT-LIM-2.20** | Values read and written to resolve all texts of a document or project | 64 MiB | `parameters::MAX_WORK` |
| **AT-LIM-2.21** | Copied sheet symbols, entries and their drawing items of a project, 256 bytes of text counting as one more | 262 144 | `project::MAX_REPEATED_ITEMS` |
| **AT-LIM-2.22** | Designators for parts of repeated sheets | 1 000 000, and 128 MiB with their paths | `project::MAX_CHANNEL_DESIGNATORS`, `MAX_CHANNEL_DESIGNATOR_BYTES` |
| **AT-LIM-2.23** | One such designator | 4096 bytes | `project::MAX_DESIGNATOR` |
| **AT-LIM-2.24** | Documents of a project whose paths differ in case only | 4 | `project::MAX_SPELLINGS` |
| **AT-LIM-2.25** | The layer stack document of a board, inflated; a larger one is not read | 16 MiB | `limits::MAX_STACK_DOCUMENT` |

The constants are private. What passes a limit is left out or reported as the area's file says; the
model limit of sheet instances shows each sheet once instead.

## AT-LIM-3 Diagnostics

`Design::diagnostics` (reading) and `Written::diagnostics` (writing) hold them. Codes are stable;
messages are for people. `file`, `items`, `count` and `layer` say what a message is about, where that is known.

| Code | Severity | Meaning |
| --- | --- | --- |
| `altium.pcb.unsupported-record` | info | Items of a kind that is not read, or without complete geometry |
| `altium.pcb.empty-keepout` | info | Keep-outs that restrict nothing were skipped |
| `altium.pcb.approximated-body` | info | Sphere bodies became cylinders, or tilted cylinders were drawn upright |
| `altium.pcb.approximated-hole` | info | Square pad holes became round |
| `altium.pcb.collapsed-opening` | warning | Mask or paste openings shrank to nothing |
| `altium.pcb.custom-mask-shape` | warning | Pad openings of a shape that is not known are read like the copper |
| `altium.pcb.rule-not-read` | warning | `pcb::read_rules` or a change of the board left design rules out |
| `altium.pcb.pad-layer-conflict` | warning | Inconsistent legacy and V7 pad layers in a footprint |
| `altium.pcb.step-checksum` | warning | An embedded STEP checksum differs from the model bytes |
| `altium.pcb.unmapped-layer` | warning | Items on a layer that is not in the stack were skipped |
| `altium.pcb.unknown-record` | warning | Reading a stream stopped at an unknown record type |
| `altium.pcb.truncated-record` | warning | Reading a stream stopped at a cut record |
| `altium.sch.unsupported-record` | warning | Records, or marks of pins, of a kind that is not shown |
| `altium.sch.image-unreadable` | warning | Embedded images are damaged, too large or of another format |
| `altium.sch.image-ambiguous` | warning | Several stored images fit a file name |
| `altium.sch.image-missing` | info, warning | Images are linked, not embedded, or should be embedded and are not there |
| `altium.sch.port-reach-limit` | warning | Limit AT-LIM-2.7 was reached |
| `altium.sch.pin-side-stream-limit` | warning | Limit AT-LIM-2.4 was reached |
| `altium.sch.repeat-limit` | warning | Limit AT-LIM-2.8, 2.21, 2.22 or 2.23 was reached |
| `altium.sch.instance-limit` | error | Limit AT-LIM-2.12 was reached |
| `altium.sch.display-mode` | info | Symbols of a library have alternate display modes, which are not read |
| `altium.project.missing-document` | warning | A document could not be loaded |
| `altium.project.document` | error | A document could not be read |
| `altium.project.extra-board` | info | A further board was not read |
| `altium.project.harness-type` | info | Harness types were taken from the child sheet |
| `altium.project.board-not-listed` | warning | The board that the caller chose is not in the project |
| `altium.lib.<what>-not-written` | warning | Left out when writing (AT-LIM-3.1) |
| `altium.lib.<what>-approximated` | warning | Something near it was written (AT-LIM-3.1) |
| `altium.lib.pin-out-of-range` | warning | Pins off the sheet stop at its edge |
| `altium.lib.pad-number-changed` | warning | Pad numbers were cut or changed when writing |
| `altium.lib.fields-not-extracted` | warning | Comment and parameters of a part stay out of its symbol |
| `altium.lib.image-not-extracted` | warning | Images and text frames of a part stay out of its symbol |
| `altium.lib.layer-not-changed` | warning | Mechanical layers of a part from the bottom side have no counterpart |
| `altium.pcb.pours-not-filled` | warning | Polygon pours are as before a change |
| `altium.pcb.via-protection-not-written` | warning | A new via is written without the filling, plugging or capping of the change |
| `altium.pcb.stackup-not-written` | warning | Figures of a layer have no place in the file |
| `altium.pcb.stackup-not-changed` | warning | The file has to keep a figure of the stack, or its layer stack document lacks the layer |
| `altium.pcb.profiles-not-calculated` | warning | Impedance profiles keep their old widths and figures |
| `altium.pcb.via-spans-not-written` | warning | Via spans of the board file stay as they were |
| `altium.pcb.rules-keep-layer-name` | warning | Design rules name a layer that got another name |
| `altium.lib.name-changed` | warning | A name was changed when writing |
| `altium.lib.model-name-changed` | warning | The file name of a 3D model was changed when writing |
| `altium.lib.pin-rounded` | warning | Pins were moved to the grid or their texts changed |
| `altium.pcb.size-limit` | warning | One of the limits AT-LIM-2.1 and AT-LIM-2.13 to 2.17 was reached: what is past it is left out, or left unresolved (texts, rules, class lists) |
| `altium.container.damaged-stream` | warning | Streams of the file are damaged, cut or hidden behind another of the same name |
| `altium.text.limit` | warning | Limit AT-LIM-2.20 was reached |
| `altium.project.missing-sheet` | warning | Sheet symbols name files that are not in the project |
| `altium.project.variant-part` | info | Variants change parts that the design does not have |
| `altium.project.empty` | warning | The project file has no section of a project |
| `altium.sch.part-limit` | warning | Limit AT-LIM-2.5 or AT-LIM-2.19 was reached |
| `altium.sch.junction-limit` | warning | Limit AT-LIM-2.18 was reached |

- **AT-LIM-3.1** `<what>` of the codes that end in `-not-written`: `alternate-footprint`, `angle`, `attribute`,
  `component`, `do-not-populate`, `drawing`, `field-look`, `field`, `fill`, `footprint-removal`, `hole`, `image`,
  `jumper`, `keepout`, `keepout-rule`, `layer`, `layer-role`, `line-ending`, `model-hidden`, `model`, `model-scale`, `net`,
  `opening`, `out-of-range`, `outline`, `pad-change`, `pad-map`, `pad`, `pin-look`, `placement`, `polygon-hole`,
  `region`, `text-box`, `text`, `via`, `via-protection`. Of those that end in `-approximated`: `angle`, `change`,
  `dash`, `layer`, `line-break`, `opacity`, `pad-layers`, `paste-margin`, `pin-type`, `separator`, `text`.

## AT-LIM-4 Features and targets

- **AT-LIM-4.1** The crate reads no clock and has no feature for one. The caller gives the date and time.
- **AT-LIM-4.2** The crate builds for `wasm32-unknown-unknown`.
- **AT-LIM-4.3** `edit` changes boards in place, see [EDIT.md](EDIT.md). It needs `ecad-edit`.
