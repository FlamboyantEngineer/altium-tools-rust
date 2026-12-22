# Footprint libraries (`.PcbLib`), reading

Entry points: `read_pcblib`, `read_any`. Writing is in [WRITING.md](WRITING.md).

## AT-FPL-1 Library

- **AT-FPL-1.1** Each storage at the root with a `Data` stream is one footprint, except `Library` and
  `FileVersionInfo`. No stream is required, so a compound file without footprints gives an empty
  design.
- **AT-FPL-1.2** Each footprint is one `Board` in `Design::footprints`, in the directory order of the
  file. The file's own list order is not used.
- **AT-FPL-1.3** `Library/Data` gives the layer stack, colours and mechanical layer roles, which every
  footprint shares. Diagnostics about it come once, after those of the footprints.
- **AT-FPL-1.4** The board has exactly one component, at the origin, unturned and on the top side,
  which owns every primitive that can have an owner.

## AT-FPL-2 Footprint

- **AT-FPL-2.1** The name is `PATTERN` of the `Parameters` stream (`UNICODE__PATTERN` first), else the
  storage name.
- **AT-FPL-2.2** `HEIGHT` is the component height. A description is in both the `Description` and
  `description` properties.
- **AT-FPL-2.3** Primitives follow [BOARD.md](BOARD.md), with region and body vertices as plain pairs.
  Records in `Data` count per type for the mask and paste expansions.
- **AT-FPL-2.4** Long and Unicode texts come from the `WideStrings` stream (`ENCODEDTEXT<n>`).
- **AT-FPL-2.5** Placeholders such as `.Designator` stay as written. Only `.Layer_Name`, `.PCB_File_Name` and
  `.PCB_File_Name_No_Path` are resolved.
- **AT-FPL-2.6** 3D models come from `Library/Models`. Footprints that use one model share its bytes.

## Known gaps

- Integrated libraries (`.IntLib`) are not supported.
