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
  Copper and stack edits require each track, arc and via to belong to its own stream and include its full geometry
  (at least 33, 45 and 31 bytes respectively, including both via layer bytes). Older records can omit later fields.
  For arcs, pads, vias, tracks, fills and both region streams, the four-byte header must count the complete records
  in the data stream. A missing header is allowed for an empty or absent stream.
- **AT-ED-1.4** Ids of parts are `UNIQUEID`, else `SOURCEUNIQUEID`, else the designator; two parts with the same have none.
  Ids of tracks, arcs and vias are their places in the file.
- **AT-ED-1.5** No id has: what is locked, copper of a part or a polygon, a track with its own mask or paste opening or on
  all layers, copper anchored by a dimension or coordinate, and a part that owns polygons, dimensions or coordinates.
  A part also stays fixed when a dimension or coordinate points at one of its pads, tracks, arcs or vias.
- **AT-ED-1.6** A place more than 5.4 m from the file's origin is an error, since Altium's coordinates end there. So is an arc
  that ends where it starts, which Altium takes for a full circle.
- **AT-ED-1.7** `BoardBytes` and `BoardFile` tell beforehand which changes the file cannot take (`Target::unsupported`), with the
  designator of the part or the net and place of the copper, and the reason. `ecad_edit::run` leaves them out and makes the
  rest. An error for such changes names the first five of them in the same words.

## AT-ED-2 Tracks and vias

- **AT-ED-2.1** New tracks and arcs go to the end of `Tracks6` and `Arcs6`, vias to that of `Vias6`. Places and sizes are rounded
  to Altium's 2.54 nm. The number of records in `Header` follows.
- **AT-ED-2.2** New vias are covered by solder mask and have the same land on all layers unless the change has a
  `finish`: then its mask openings and lands by layer are written, and the record is never too short for them (AT-ED-2.5). A blind or buried via is an error
  unless the board has one between the same layers.
- **AT-ED-2.3** Removing a record removes what other streams say about it by `PRIMITIVEINDEX` and counts the later ones down.
  When it has parameters of its own, that is an error. `ViaStructures`, which names no type, is about vias.
- **AT-ED-2.4** New copper goes on signal layers only.
- **AT-ED-2.5** A new record is as long as the longest of its kind in the file, since each version of Altium added fields at the
  end. In a file without one it is as a recent Altium Designer writes it.
- **AT-ED-2.6** New tracks, arcs and vias use the first matching `Nets6` index by the Unicode name that the reader
  displays. Index `0xFFFF` always means no net, even when the table has that many or more entries.
- **AT-ED-2.7** In a board with `PrimitiveGuids`, each 24-byte row holds a little-endian type and index (four bytes each)
  and a 16-byte GUID. Removing arcs (`0x0D01`), vias (`0x0F03`) or tracks (`0x1004`) removes their rows and shifts
  later indices of the same type. Surviving GUIDs, row order, gaps in coverage and unrelated rows are preserved.
  New objects get fresh GUIDs for types already present in the input table, even in a batch that replaces every object
  of a type. The four-byte header counts rows. A malformed table, or duplicate or out-of-range indices of a changed
  type, stops the edit before writing the file.
- **AT-ED-2.8** Dimensions and coordinates have a two-byte kind before each property block. Removing arcs, tracks
  or vias updates the corresponding `REFERENCE<n>PRIM` ordinals, counting every record of that type in the file.
  Objects used as anchors cannot be removed. The kind, anchor points and unrelated references are preserved.
  A truncated block, conflicting object type or invalid ordinal for the affected type stops the removal.
- **AT-ED-2.9** What closes the hole of a new via is a link in `ViaStructures` to the first type of `ViaStructureManager`
  that means the same (AT-PCB-7.5). The list of types is not extended: a via with another protection is written without it, and
  a diagnostic (`altium.pcb.via-protection-not-written`) says so. A removed via comes back as it was, since its type stays.

## AT-ED-3 Parts

- **AT-ED-3.1** A moved part gets a new `X`, `Y` and `ROTATION`; all other properties stay as written.
- **AT-ED-3.2** Its arcs, pads, vias, tracks, texts, fills, regions and 3D bodies are moved and turned with it, in both the plain
  and the shape-based streams. A quarter turn is exact. Floating-point outlines keep fractions of
  an internal unit. A fill's two corners receive the same rounded shift of its centre so its size stays fixed.
- **AT-ED-3.3** A 3D model without a side turns as on that of its part, and one with a single coordinate has the other from its part.

## AT-ED-4 Rules

- **AT-ED-4.1** The rules are those of [AT-PCB-13.8](BOARD.md).
- **AT-ED-4.2** `Changed::diagnostics` names the rules that are not read (`altium.pcb.rule-not-read`, AT-PCB-13.9).

## AT-ED-5 Files

- **AT-ED-5.1** `BoardFile` reads the file again right before it writes. When the design in it changed, the burst is refused; a file
  that was only saved again is no change.
- **AT-ED-5.2** The new file is read back before it takes the place of the old one in one step. Parts, pads and new
  copper have to be where they were planned, and new copper has the planned sizes, layers, nets, lands and mask openings. The old file stays
  beside it (AT-ED-5.7). Editing through a symbolic link changes the target and preserves the link. No unrelated file is overwritten. An existing `<name>.editing`
  blocks the edit, and the error names it: another edit is at work, or one was interrupted. Errors of the disk name the file and give their cause. The kind of error tells a file that changed, is
  read-only or is being edited from a change that the format cannot take. If a lock prevents replacement, the board and any existing backup stay unchanged.
  A failed first edit leaves no backup.
- **AT-ED-5.3** Pours are not filled again. A diagnostic (`altium.pcb.pours-not-filled`) says so when the board has any.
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
- **AT-ED-5.9** With `Keep::Nothing` there is no backup, for a folder that has versions of its own. All else is the same.
- **AT-ED-5.10** The file is replaced and kept by `ecad_edit::file::replace`, which a host can use for a file of any kind.
  `BoardFile` and `change_fields_in_file` are not there on WebAssembly, which has no such files.
- **AT-ED-5.11** `BoardBytes` is a target for a board in memory. It refuses, leaves out and reads back as `BoardFile` does,
  and changes no file. `change_board` reads its result back too.

## AT-ED-6 Fields of schematic parts

`change_fields` sets texts of many parts in the bytes of a `.SchDoc` file; `change_fields_in_file` does it on disk.

- **6.1** Only the records of the changed fields are written, in both spellings when the text is not ASCII. All others stay
  byte for byte. Three pipes separate the UTF-8 spelling from its Windows-1252 twin in names and values.
  A new parameter is hidden and comes at the end, since records name their owner by its place.
  An incomplete record in `FileHeader` stops the edit, including a short final record.
  A parameter with no owner belongs to the sheet even if the first record is a component.
- **6.2** A part is named by its designator or its unique id. The units of one part are changed together. Field names count
  in any case. `Description` is that of the part when it has no such parameter. Unit numbers must be
  distinct as numbers. A missing `CurrentPartId` means unit 1. Naming one unit by id also selects the other
  units of the same annotated part. A repeated id cannot select a part. A placeholder such as `U?`
  selects a single matching component but never groups multiple components.
- **6.3** Each change stands for itself. With `was`, a field that has another text by now stays and is a conflict; a field that
  has the new text already is none. A field that does not exist counts as empty.
- **6.4** A comment such as `=Value` changes the parameter it refers to, unless `was` is that reference.
- **6.5** Designators, locked parameters, parts that share their designator without being units of one, texts with line
  breaks, field names containing `|` and sheets saved as text are not changed. Pipes inside a
  field value are escaped in both spellings.
- **6.6** The file before is kept as in AT-ED-5.7 or not as in AT-ED-5.9, with the same protection as AT-ED-5.2.
  When it was saved between reading and writing, the changes are made
  again on the new one.

## AT-ED-8 Circuit simulation

`read_simulation` lists the simulation models and probes of a `.SchDoc` file. `change_simulation` changes them in its
bytes, `change_simulation_in_file` on disk.

- **8.1** The model of a part is its implementation (`RECORD=45`) with `ModelType=SIM` that is current, otherwise the first. Its
  parameters `Kind`, `SubKind`, `Spice Prefix` and `Netlist` are fields of `PartModel`, the others are in `parameters`. The pins
  are in the order of the nodes of the netlist line, from the pin map. Parts sharing a designator are listed separately
  unless they are distinct units of one annotated part (6.2). `SheetSimulation::part_for` accepts
  any such unit's unique ID. Without an ID, it accepts only a designator that identifies one annotated
  part across the whole sheet, including components without models.
  A literal broken bar in a parameter value stays
  distinct from an escaped pipe. Netlist templates also accept bare broken bars as delimiters.
- **8.2** `SetModel` changes the records of the model that is there and adds what is missing: the list of models, the model,
  its pin map and its parameters, hidden and at the end of the file. Parameters that the new model does not have are
  removed. Without `pins` the pin map stays, and a new model takes the pins in the order of the file. All units of a part get
  the same model, including when named by the id of one unit. The pin map can use pins of every unit.
- **8.3** `AddProbe` adds a probe with the parameters of AT-SCH-7.10, and `SetProbe` and `RemoveProbe` name one by its unique id.
  A probe is not connected to anything but the point that it is on. The id of a removed probe is not
  reassigned within the same batch of changes.
- **8.4** Each change stands for itself. A part or probe that is not there, a pin that the part does not have and a text that a
  record cannot hold are conflicts.
- **8.5** Records name their owner by its place. After a removal the owners of the records behind it are numbered again,
  including references in `Additional` that point into `FileHeader` (AT-SCH-1.3). A removal is refused if the
  additional records are damaged or would lose their owner. Local owner numbers in `Additional` and all other
  records stay byte for byte.
- **8.6** What is written was read back by this library only. Altium Designer has not opened it yet.
- **8.7** `PartModel::of` gives the model that a library symbol would have, such as one of a SPICE file. A node without a
  pin has an empty place among the pins and no row in the pin map. When the map exists, the numbered nodes in the
  netlist template also keep trailing open nodes in place, even when the map has no rows. Only a missing map implies
  the component's pin order. Changing parameters alone preserves the map.

## AT-ED-7 Layer stack

`change_stackup` gives a `.PcbDoc` board another layer stack; `BoardFile::change_stackup` does it on disk. The stack is
`Board::stack` of the same file with changes, and each layer says which one it was.

- **AT-ED-7.1** Names, thicknesses, core or prepreg, materials, permittivity and loss tangent change in every form of the
  stack that the file has: `V9_STACK_LAYER`, `V9_CACHE_LAYER`, `LAYER_V8_`, the chain `LAYER<n>` with the insulation
  between two copper layers as one figure, and the document of the Layer Stack Manager. Values that are the same stay as they are
  written, and so does the rest of the file. The same stack gives the same bytes. Row numbers,
  decimal layer ids and repeated properties follow the same rules as the reader (AT-CF-3.1 and AT-CF-4.2).
- **AT-ED-7.2** Board lengths keep the unit of the file, mil, mm or in. Text that is not in Windows-1252 also gets its `%UTF8%` twin.
  A `UNICODE__` twin follows its layer when it moves and is removed when its field is changed.
  The board's record has lines, each with its own `RECORD=Board`. The carriage return after the last value of a line, such as
  `LAYER5DIELMATERIAL`, stays when that value changes.
- **AT-ED-7.3** The document also takes the construction, resin content, frequency, glass transition, maker, description
  and process of a layer, the finish of each side and the plating of holes. A material that was a reference to a library
  becomes plain text. The weight of copper follows its thickness. The layer, finish and hole plating thicknesses
  keep their units from AT-PCB-3.14, including when written with a decimal exponent. A rename updates the XML name
  even when the layer has no name attribute or gains its first properties in the same edit. Changing core or prepreg
  changes only the layer's `TypeId` attribute. The first finish before the first copper layer is the top finish and
  the first one after it is the bottom finish. What the document has besides stays.
- **AT-ED-7.4** Copper layers, cores and prepregs can be added. New copper is a signal layer with a free id, so that what is on
  the board stays on its layer. The chain and the numbers in the names of via spans follow. A stack that
  is not the same from both sides is no longer marked as symmetric.
- **AT-ED-7.5** Refused, with the reason: copper with items on it or that a drill pair, via span or impedance profile
  uses is removed; other kinds of layers are added or coatings removed; layers change places; layers of a board with several
  substacks or from before the version 8 rows are added or removed; adding a cache row beyond the last representable index;
  more than 32 copper layers; new names and materials with `|`, a NUL or a line end; and
  what `Stackup::check_change` refuses. Nothing is changed then.
- **AT-ED-7.6** Diagnostics say what is not written since the file has no place for it, that impedance profiles keep their old
  widths, that polygons have to be repoured, and that rules which name a renamed layer keep the old name.
  This applies even when the same edit adds or removes layers. Diagnostics also name what
  still reads back as it was: a dielectric in the document is always core or prepreg, and the plating of holes is not cleared.
  `StackupChanged::stack` is the stack as the file reads now, and `lost` has the figures of materials that are not in it.
- **AT-ED-7.7** The result is read back and compared before it is given. On disk, AT-ED-5.7 and AT-ED-5.8 hold, and a file
  whose stack is no longer the expected one is refused.
- **AT-ED-7.9** `STACKUP` says what a file with the document of the Layer Stack Manager can store, by the material of the
  layer, and `stackup_support` what a given file can: without the document only names, thicknesses, and the material,
  permittivity, loss tangent and kind of what is not copper. A file reads back with that and without the rest. A layer that the
  document does not list, as it can be with coatings, keeps no further properties; a diagnostic names it.
- **AT-ED-7.8** KiCad 11's Altium importer opened the changed files with the planned layers. Altium Designer has not been tried.
