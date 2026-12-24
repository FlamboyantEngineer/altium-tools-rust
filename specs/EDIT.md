# Changing boards

`altium_tools::edit`, with the feature `edit`: changes of a `.PcbDoc` board in place. How changes are planned and merged with
a board that changed meanwhile is specified by `ecad-edit` in pcb-viewer-rust.

On Windows 11 24H2, the file tests exercised edits on copies of saved boards and a Windows
sharing lock. This crate read the edited boards back. KiCad's Altium importer has also read
files from this crate. Altium Designer 26.3 opened two edited boards and an edited sheet and
showed them as planned. Repouring, rule checks and saving there still need verification.

## AT-ED-1 Result

- **AT-ED-1.1** Streams that no change is about stay byte for byte, and so do all records that no change is about.
- **AT-ED-1.2** `Changed::added` has the ids of the new tracks and vias for the new bytes.
- **AT-ED-1.3** All changes are made or none. A board with a damaged stream of parts, nets or copper is not read for a
  change, since new copper would short what is missing. With any other damage in its container (AT-CF-1.9) the change is
  refused, since writing the file again would lose data. The file on disk then stays as it is, and nothing is put beside it.
- **AT-ED-1.4** Ids of parts are `UNIQUEID`, else `SOURCEUNIQUEID`, else the designator; two parts with the same have none.
  Ids of tracks, arcs and vias are their places in the file.
- **AT-ED-1.5** No id has: what is locked, copper of a part or a polygon, a track with its own mask or paste opening or on
  all layers, and a part that owns polygons, dimensions or coordinates.
- **AT-ED-1.6** A place more than 5.4 m from the file's origin is an error, since Altium's coordinates end there. So is an arc
  that ends where it starts, which Altium takes for a full circle.
- **AT-ED-1.7** `BoardFile` tells beforehand which changes the file cannot take (`Target::unsupported`), with the
  designator of the part or the net and place of the copper, and the reason. `ecad_edit::run` leaves them out and makes the
  rest. An error for such changes names the first five of them in the same words.

## AT-ED-2 Tracks and vias

- **AT-ED-2.1** New tracks and arcs go to the end of `Tracks6` and `Arcs6`, vias to that of `Vias6`. Places and sizes are rounded
  to Altium's 2.54 nm. The number of records in `Header` follows.
- **AT-ED-2.2** New vias are covered by solder mask and have the same land on all layers. A blind or buried via is an error
  unless the board has one between the same layers.
- **AT-ED-2.3** Removing a record removes what other streams say about it by `PRIMITIVEINDEX` and counts the later ones down.
  When it has parameters of its own, that is an error. `ViaStructures`, which names no type, is about vias.
- **AT-ED-2.4** New copper goes on signal layers only.
- **AT-ED-2.5** A new record is as long as the longest of its kind in the file, since each version of Altium added fields at the
  end. In a file without one it is as a recent Altium Designer writes it.

## AT-ED-3 Parts

- **AT-ED-3.1** A moved part gets a new `X`, `Y` and `ROTATION`; all other properties stay as written.
- **AT-ED-3.2** Its arcs, pads, vias, tracks, texts, fills, regions and 3D bodies are moved and turned with it, in both the plain
  and the shape-based streams. A quarter turn is exact.
- **AT-ED-3.3** A 3D model without a side turns as on that of its part, and one with a single coordinate has the other from its part.

## AT-ED-4 Rules

- **AT-ED-4.1** Clearance, width, via size, hole to hole and board outline clearance come from the enabled rules for all nets, or for
  one `InNetClass('…')`, in any case; `All Nets` is all of them. Hole to hole and board outline distances are only read for
  all nets. The lowest `PRIORITY` wins. Without a rule the defaults of `ecad-edit` count.
- **AT-ED-4.2** Such rules with other scopes or for a class that no net has, and clearances by kind of object, are not read. `Changed::notes` names them.

## AT-ED-5 Files

- **AT-ED-5.1** `BoardFile` reads the file again right before it writes. When the design in it changed, the burst is refused; a file
  that was only saved again is no change.
- **AT-ED-5.2** The new file is read back before it takes the place of the old one in one step. Parts, pads and new
  copper have to be where they were planned, and new copper has the planned sizes, layers and nets. The old file stays
  beside it (AT-ED-5.7). Editing through a symbolic link changes the target and preserves the link. No unrelated file is overwritten. An existing `<name>.editing`
  blocks the edit, and the error names it: another edit is at work, or one was interrupted. If a lock prevents replacement, the board and any existing backup stay unchanged.
  A failed first edit leaves no backup.
- **AT-ED-5.3** Pours are not filled again. A note says so when the board has any.
- **AT-ED-5.4** Changes in Altium Designer that are not saved are not seen, and Altium has to load the file again.
- **AT-ED-5.5** Texts that print the time or the date are read as written, such as `.Print_Time`, so that the clock is no change.
- **AT-ED-5.6** `BoardFile` keeps the board it read or wrote last and does not read it again while the file has the same
  bytes: a burst on a board that was just read reads the written file once more, to check it, and nothing else.
  `Target::written` gives the board that it wrote.
- **AT-ED-5.7** The backup is the file as the user left it: `<name>.bak`, or `<name>.2.bak` and so on when that name
  is taken. No backup is ever replaced. Edits in a row, also by other `BoardFile`s and functions of the same
  program, have the one from before the first; a version that has a backup with the same bytes gets no second one.
  `BoardFile::backup` and `FieldsChanged::backup` say which it is. After a restart the program takes its earlier work for
  the user's, so there is one more backup.
- **AT-ED-5.8** The new file is on the disk before it gets its name, and the backup is the old file itself under a second
  name, or a copy that is on the disk where the file system has no second names. A power cut leaves the old or the new
  board, and the backup.

## AT-ED-6 Fields of schematic parts

`change_fields` sets texts of many parts in the bytes of a `.SchDoc` file; `change_fields_in_file` does it on disk.

- **6.1** Only the records of the changed fields are written, in both spellings when the text is not ASCII. All others stay
  byte for byte. A new parameter is hidden and comes at the end, since records name their owner by its place.
- **6.2** A part is named by its designator or its unique id. The units of one part are changed together. Field names count
  in any case; `Description` is that of the part when it has no such parameter.
- **6.3** Each change stands for itself. With `was`, a field that has another text by now stays and is a conflict; a field that
  has the new text already is none. A field that does not exist counts as empty.
- **6.4** A comment such as `=Value` changes the parameter it refers to, unless `was` is that reference.
- **6.5** Designators, locked parameters, parts that share their designator without being units of one, texts with line
  breaks or `|`, and sheets saved as text are not changed.
- **6.6** The file before is kept as in AT-ED-5.7, with the same protection as AT-ED-5.2.
  When it was saved between reading and writing, the changes are made
  again on the new one.
