# Altium file compatibility review

## Repeat the file checks

Run the example from the library checkout. Pass the sample directory and, optionally, one
or more local files or example directories.

```powershell
python ../pcb-dev.py altium run --locked --example verify_files -- tests/samples
```

The example reads supported design files and checks project document lists. For each
nonempty library it passes the first item through the edit API without changes, then
reads the entire result and compares the parsed items. All changes stay in memory.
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
