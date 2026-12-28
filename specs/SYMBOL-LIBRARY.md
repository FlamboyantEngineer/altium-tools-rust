# Symbol libraries (`.SchLib`), reading

Entry points: `read_schlib`, `read_any`. Writing is in [WRITING.md](WRITING.md).

## AT-SYM-1 Library

- **AT-SYM-1.1** Each storage at the root whose `Data` stream starts with a component record is one
  symbol in `Design::symbols`, in the directory order of the file. No stream is required.
- **AT-SYM-1.2** The name is `LIBREFERENCE`, else the storage name. A colon in it is kept.
- **AT-SYM-1.3** `FileHeader` gives the fonts and the version, `Storage` the embedded images.

## AT-SYM-2 Symbols

- **AT-SYM-2.1** Records follow [SCHEMATIC.md](SCHEMATIC.md). A record without an owner belongs to the
  component.
- **AT-SYM-2.2** The symbol shows part 1 at the origin. Parts 2 to 256 are in `other_units`, with pins
  and graphics only. Their texts and images are not kept. Parts left out by a limit are reported
  (`altium.sch.part-limit`), and what cannot be shown is reported for every part, once per record.
- **AT-SYM-2.3** Only the display mode the component record selects is read. The model has no
  place for alternate modes; how many symbols have some is reported once
  (`altium.sch.display-mode`).
- **AT-SYM-2.4** Expressions resolve against the symbol's own fields.

## AT-SYM-3 Pins

- **AT-SYM-3.1** Binary pins hold whole 10 mil units. The `PinFrac` stream adds the fractions of
  position and length. A binary pin cut short before the end of its designator is skipped and
  reported (`altium.sch.unsupported-record`). It still counts for record indices and pin ordinals.
- **AT-SYM-3.2** `PinWideText` overrides the pin name, number and description with their full Unicode
  values. The description uses `DESC`, with `DESCRIPTION` as a fallback.
  The number uses `DESIG`, with `DESIGNATOR` as a fallback. `PinSymbolLineWidth` gives the width
  of the decoration. Neither stream changes the pin's owner or electrical type.
- **AT-SYM-3.3** `PinTextData` gives custom name and number fonts and the name offset.
- **AT-SYM-3.4** Side stream entries for pins that do not exist are skipped. Together the side streams
  of one library may inflate to 64 MiB (`altium.sch.pin-side-stream-limit`).
- **AT-SYM-3.5** An overbar, a backslash after each character, becomes `~{…}` ([AT-SCH-4.6](SCHEMATIC.md)).
