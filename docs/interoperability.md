# Altium file compatibility review

## Repeat the file checks

Run the example from the library checkout. Pass the sample directory and, optionally, one
or more local files or example directories.

```powershell
python ../pcb-dev.py altium run --locked --example verify_files -- tests/samples
```

The example reads supported design files and checks project document lists. A project
with recognized sections but no documents is counted separately. For each
nonempty library it passes the first item through the edit API without changes, then
reads the entire result and compares the parsed items. In each nonempty footprint library it
also adds and removes a silkscreen line and compares the reopened library. All changes stay in memory.
The command returns an error on a read failure or a changed comparison. Diagnostics
are counted separately because a file can contain features the model cannot represent.

### Native file results

On Windows, the checked-in samples and the installed Altium example projects provided
113 files. All parsed. Nine library comparisons passed. The readers reported three
unsupported PCB record diagnostics and four schematic display mode diagnostics.
These counts describe this collection. The checks do not establish full rendering,
electrical equivalence or manufacturing output.

| Input | Files | Additional evidence |
| --- | ---: | --- |
| PcbDoc | 7 | Independent stream checks counted 79,438 tracks, 1,065 arcs and 5,280 vias. Record types and counts agreed with their streams. |
| SchDoc | 85 | The owner indices of 47,108 pins and 1,584 designators resolved to components. All 4,225 footprint implementation records named a model. |
| PcbLib | 5 | Native STEP metadata provided signed and unsigned checksum cases. Library edits preserved the parsed footprints. |
| SchLib | 4 | Library edits preserved the parsed symbols. Synthetic cases exercise extra pin streams missing from these examples. |
| PrjPcb | 12 | Each project listed documents. This checks the project index only. |

A separate application check used Altium Designer 26.3 on temporary copies of a five-footprint
library. Before correction, the application reported five empty models and classified all
74 drilled pads as single-layer. After correction it loaded all five STEP models and reported
74 multilayer plated pads with 1 mm drills. A fresh export passed the same checks. Altium
exported solid geometry from every model using [IPCB_Model.ExportToStep](https://docs.developer.altium.com/ad-sdk-docs/reference/pcb/IPCB_Model/).
The original STEP bytes survived decompression unchanged.

## Findings and coverage

- **Footprints.** [AltiumSharp's layer writer](https://github.com/issus/AltiumSharp/blob/master/src/OriginalCircuit.Altium/Serialization/Writers/PcbLibWriter.cs#L1183)
  and [altium-cli's pad reader](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/pcblib/primitives/pad.rs#L92-L104)
  both identify the extended layer field. The writer keeps it in sync with the legacy
  layer. Conflicting IDs and incorrect STEP checksums now warn on import while retaining
  geometry for recovery. See [footprint reading](../specs/FOOTPRINT-LIBRARY.md) and [writing](../specs/WRITING.md).
- **Library indexes.** Use [section mappings](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/pcblib/mod.rs#L990-L1015)
  as a fallback when the pattern is missing. Keep [older NUL-terminated names](https://github.com/issus/AltiumSharp/blob/master/src/OriginalCircuit.Altium/Serialization/Readers/PcbLibReader.cs#L205-L224)
  during unrelated edits. Count emitted pads. Check the [model index](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/pcblib/library.rs#L273-L338)
  before renumbering, and keep unknown sibling streams.
- **Schematic pins.** [AltiumSharp](https://github.com/issus/AltiumSharp/blob/master/src/OriginalCircuit.Altium/Serialization/SchPinSideStreams.cs)
  and [altium-cli](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/schlib.rs#L1019-L1036)
  describe pin data keyed by ordinal. Removing a pin must carry the surviving pin's
  compressed data to the new ordinal. The wide-text designator alias `DESIG` must also
  follow renumbering. See [symbol reading](../specs/SYMBOL-LIBRARY.md).
- **Board editing.** Use the same [Unicode property](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/param_collection.rs#L545-L584)
  for reading and assigning net names. Two distinct nets can share a lossy fallback.
  Reserve index `0xFFFF` for no net. Refuse copper or stack edits when a track, arc or
  via has missing geometry or belongs to a different stream. Tests include valid short
  legacy records and controlled malformed inputs. See [editing limits](../specs/EDIT.md).

## Second pass with independent fixtures

The second pass added the CAD files from [AltiumSharp at 544728d](https://github.com/issus/AltiumSharp/tree/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/TestData)
and its blank templates. The combined collection has 362 files. It includes generated
examples and templates as well as designs saved by Altium. All 16 boards, 94 sheets,
98 footprint libraries, 141 symbol libraries and 13 project indexes parsed. One project
was a valid empty template. The checker recorded eight unsupported PCB record diagnostics,
four schematic display mode diagnostics and one approximated hole.

The 239 libraries passed both comparisons. The checker also adds a component with a name
longer than a compound storage name, reads it by that name, removes it and compares the
remaining parsed contents. This checks the library indexes and other components. It does
not establish that fresh exports reproduce every source record.

The optional tests used temporary copies and exercised 3,440 field changes on 1,720 parts
across the 94 sheets. Board checks covered 976 editable placements out of 1,629 components,
copper rerouting on ten boards with eligible tracks and stackup changes on all 16 boards.
The multi-stack board retained the restriction on adding layers. The three blank PCB
templates use `FREESECT` on empty streams. The comparison helper retains these entries
without following a sector pointer when there are no bytes to read.

| Area | Evidence and change |
| --- | --- |
| Embedded STEP | All 245 sampled PcbLib body references agreed with their model-table offsets, including 129 nonzero offsets. The writer now stores signed [DZ in the table](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/pcblib/library.rs#L276-L312). Board placements can differ from their shared model. |
| Pad shapes and package data | The [extension length](https://github.com/issus/AltiumSharp/blob/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/src/OriginalCircuit.Altium/Serialization/Writers/PcbLibWriter.cs#L1185-L1195) must grow from 18 to 26 when a 194-byte record grows to 202 bytes. All 2,261 sampled 202-byte pads had that length. An edit to a rounded rectangle must enable its [alternate shapes](https://github.com/issus/AltiumSharp/blob/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/src/OriginalCircuit.Altium/Serialization/Readers/PcbLibReader.cs#L1419-L1425). |
| Schematic values | All 206 sampled SchLib UTF-8 pairs used three separators. Older sheets also used one. The reader accepts both. The writer follows the [paired spellings](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/param_collection.rs#L187-L229) and preserves literal pipes in text. |
| Long drawings | The [split after vertex 50](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/param_collection.rs#L132-L180) occurs on long wires in the installed Arria10 example. Tests check both new and edited library drawings at the boundary, including fractional coordinates. |
| PCB copper | Ten boards contained 19,539 [primitive identity records](https://github.com/issus/AltiumSharp/blob/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/src/OriginalCircuit.Altium/Serialization/PcbIdentityReconciler.cs#L100-L139). Edits now keep the GUID of each surviving track, arc and via attached to its new index. |
| Mask openings | In the Mini PC board, 511 fills specify rule mode without a stored expansion. Their enabled rule gives 1.5748 mil solder expansion. For unambiguous [board rules](https://www.altium.com/documentation/altium-designer/pcb/design-rule-types/mask), the reader uses [rule priority](https://www.altium.com/documentation/altium-designer/pcb/defining-scoping-managing-design-rules) and respects explicit zero. |

### Open questions from the second pass

- Embedded panel arrays, alternative schematic display modes and square drills are still
  incomplete. Check these in Altium before relying on rendered geometry.
- On a full symbol rebuild, resolved references such as `=Value` may be written as fixed
  text. Prefer in-place edits to preserve untouched parameter expressions.
- Both [altium-cli](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/pcblib/primitives/pad.rs) and [KiCad](https://github.com/KiCad/kicad-source-mirror/blob/master/pcbnew/pcb_io/altium/altium_parser_pcb.cpp#L1219-L1225)
  interpret pad extension bytes, but disagree on where the propagation delay belongs.
  The framing fix leaves the existing KiCad-compatible field placement unchanged. The
  sampled pads do not establish a new layout for nonzero delays.
- A stored expansion wins over inference. No rule value is inferred for a higher-priority
  unresolved scope, incompatible sides or tenting. This is not a general Altium rule engine.

## Third pass on edits and cross-references

The 362-file collection above and temporary copies of 210 local footprint libraries
gave 572 inputs. All 449 library item insertions and removals, 449 unchanged edits and
308 drawing round trips preserved the parsed items. The 13 project checks covered their
indexes only. Diagnostics remained for nine unsupported board records, four schematic
display modes and one approximated hole. These checks ran in memory. No native application
reopen was performed for this pass.

- [AltiumSharp's footprint identities](https://github.com/issus/AltiumSharp/blob/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/src/OriginalCircuit.Altium/Serialization/PcbFootprintIdentity.cs#L24-L44)
  and [altium-cli's expansion checks](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/pcblib/sidecar.rs#L352-L378)
  both use the mixed footprint record order. In 50 local libraries with GUID tables, 2,500
  primitive rows matched that order. Five native mask records pointed at regions by absolute
  index. The regression suite checks deletion of a preceding line, deletion of the last pad,
  a sparse table, a replacement pad and a truncated list. Edits keep the footprint's own
  GUID separate from the primitives. A new library without an identity table still omits it.
- [Dimensions and coordinates](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/prefixed_param_stream.rs#L1-L29)
  have a two-byte prefix per record. All 13 track references examined in the native dimensions
  matched endpoints of the indicated tracks. Removing an earlier track must update those
  ordinals. Moves that would leave an associated dimension behind are refused. The coordinate
  ownership, via and arc cases use constructed records. A separate check of 70 native sections
  confirmed their four-byte headers count whole records.
- Both [AltiumSharp](https://github.com/issus/AltiumSharp/blob/544728d4aad1cc7fc4a484b49e4baeae5622e0b8/src/OriginalCircuit.Altium/Serialization/Writers/SchLibWriter.cs#L1241-L1269)
  and [altium-cli](https://github.com/akiselev/altium-cli/blob/18062d6ce5404fbf022fbd4e9b97f5d5550584c0/crates/altium-format/src/schlib/snapshot/children.rs#L1206-L1225)
  write the stored parameter text. When a symbol's displayed value comes from a simple,
  unambiguous local reference such as `=Part Number`, in-place value edits now change the
  underlying parameter. The [writing spec](../specs/WRITING.md#at-wr-5-changing-an-item-in-place)
  describes cases where the edit applies to the comment itself.
- Additional tests cover two Unicode names with the same Windows-1252 spelling, a second
  metadata record after the footprint parameters and an embedded STEP model whose generated
  ID also occurs in an unrelated pad number and filename.

## Remaining limits

- The [integrated library format](https://github.com/akiselev/altium-cli/blob/master/crates/altium-format/src/intlib.rs)
  packages libraries alongside other data. An installed simulation IntLib contained a
  compressed SchLib with 218 symbol records. Direct IntLib reading and writing remain unsupported.
- The reference implementations disagree about via mask flags. The native examples did
  not isolate the setting. A documented before-and-after pair from Altium is needed to
  distinguish it from adjacent fields. Existing via mask behavior is unchanged.
- New symbol exports still report rounding to the 10 mil pin grid and substitutions for
  text the binary pin format cannot store. Reading and preserving pin side streams during edits
  does not implement every side stream for new symbols.
- Board and schematic writing covers the [supported edits](../specs/EDIT.md).
  The native application check above covers footprint libraries only. The other results
  come from structural checks and in-memory comparisons.
