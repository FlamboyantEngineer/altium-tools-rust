# Writing libraries

Entry points: `pcblib` and `schlib` in `altium_tools::write` for new libraries, and `altium_tools::library` for the
items of one. Boards are changed in place, see
[EDIT.md](EDIT.md). Sheets and projects cannot be written.

## AT-WR-1 Result

- **AT-WR-1.1** Writing never fails. `Written::diagnostics` lists what was left out or changed: one warning
  for each kind of loss and item, with the item's name in `items` and the number in `count`. The code tells
  the kind and the effect: `altium.lib.<kind>-not-written` when something is missing from the file, such as
  `altium.lib.pad-not-written`, and `altium.lib.<kind>-approximated` when something near it is written, such as
  a solid line for a dashed one. "Reported" below means such a warning. Changed names have
  `altium.lib.name-changed`, `altium.lib.model-name-changed` and `altium.lib.pad-number-changed`; moved pins
  have `altium.lib.pin-rounded` and `altium.lib.pin-out-of-range`.
- **AT-WR-1.2** Equal input gives equal bytes. Ids come from names; the date of a new footprint library
  is the fixed `2026-01-01`.
- **AT-WR-1.3** Two names are the same when they are equal without regard to case, by the rule of the
  container (AT-CF-1.2).
  Items whose names differ only in case can still stand side by side in a library; then the one
  with the exact name is the one meant. Every function finds an item by this rule.
- **AT-WR-1.4** A storage name replaces `/`, `\`, `:`, `!` and control characters by `_`, is cut to 31
  UTF-16 units, and gets `~1`, `~2` and so on when it is taken or reserved. `SectionKeys` then
  links the item's name to it.

## AT-WR-2 Footprint libraries

- **AT-WR-2.1** Each `Board` is one footprint. The first component names it: `footprint`, else
  `designator`, else `Footprint <n>`. It also gives height, description and models. A name used
  before in the same call gets a `~1` suffix (`altium.lib.name-changed`). The description is
  the one `ecad_model::fields::description` finds, for symbols after a
  property `COMPONENTDESCRIPTION`: an empty one or KiCad's `~` gives way to `ki_description`.
- **AT-WR-2.2** A name outside Windows-1252 or over 255 characters is listed under its storage name,
  with `_` for characters that do not fit, and kept whole in the footprint's record
  (`altium.lib.name-changed`). Listed names are unique without regard to case: names that fit keep
  theirs, others get a `~1` suffix. Names that map to the same Windows-1252 bytes have separate
  list entries and keep their original Unicode names. Bars and line breaks in a name end a field,
  so they become spaces, reported.
- **AT-WR-2.3** Circle, oval, rectangle, octagon and rounded rectangle pads are native, with hole, slot,
  offset, plating, mask and paste margins, and pin package length and delay. A circle is as wide as
  its longer side. The legacy layer byte and the V7 layer id agree on top, bottom or
  multi-layer for both new pads and changes to the layer or drill. When package data extends the
  geometry block to 202 bytes, the extension length at byte 172 becomes 26. Shape edits set the
  enable byte at 531 with the per-layer shapes and corner radii. A round through pad with a different
  concentric diameter on the bottom alone uses the top, middle and bottom mode.
- **AT-WR-2.4** Chamfered, trapezoid and custom pads become a pad inside the copper, plus regions of the exact
  shape on copper, mask and paste. With a hole in the copper it is a round or oval land around the hole, along
  its slot, with the narrowest ring of the shape less 2 µm, since inner layers have no regions. Else it is a square
  of half the shorter side at most, which is
  moved where the middle of the shape has no copper, by the hole offset for pads with a hole. Its
  own openings add nothing to the exact ones. The place is looked for on 16 lines in each direction,
  with the 4 widest spans of copper on each (`ANCHOR_LINES`, `ANCHOR_SPANS`). A shape without room
  for a square of 10 µm there is left out and reported.
- **AT-WR-2.5** Pads without copper become regions on the mask and paste layers they open, larger or
  smaller by the pad's margins.
- **AT-WR-2.6** A pad without a mask margin gets the rule mode with 4 mil. One without a paste margin
  gets the rule mode with 0. Different paste margins for width and height, as a ratio of the size gives
  them, make the opening a region and the pad's own one closed. A pad that changes in place gets one margin instead,
  reported. The smaller one applies unless it would close an opening left by the two margins. An opening
  already closed on either axis stays closed.
- **AT-WR-2.7** Graphics and tracks are written on all copper layers, where the first inner layer is Mid-Layer 1, silkscreen, paste, mask,
  assembly (mechanical 13 and 14), courtyard (15 and 16) and mechanical 1 to 16. Outlines are tracks
  and arcs, filled shapes regions, Béziers 16 straight pieces. An arc without a sweep is a dot, and
  one of 360° or more a circle, since equal angles are a full turn to Altium.
- **AT-WR-2.8** Zones become regions of their fill, else of their outline. Holes are kept. Arcs in
  regions become straight pieces within 1 µm.
- **AT-WR-2.9** Embedded STEP models are written as 3D bodies with offset, rotation and opacity. The
  body outline is the box around the top assembly drawing, else around the pad positions. A model
  name without a STEP extension gets `.step`, reported, since the extension tells the format. The body is
  on the mechanical layer that has the top assembly role in the library, else on mechanical 13.
  Altium verifies the uncompressed bytes against a 32-bit sum with weights 1, 1, 2, 3, ...
  The model table stores it as signed decimal and the body as unsigned decimal. The signed
  table offset `DZ` is in 1/10,000 mil and agrees with the body's `MODEL.3D.DZ`.
- **AT-WR-2.16** An extruded model is a 3D body with its outline, lower and upper height, colour and opacity.
  Arcs become straight pieces within 1 µm. One with an offset, rotation or scale of its own is left out and
  reported.
- **AT-WR-2.10** Left out or approximated, and reported: items on other layers, copper past
  Mid-Layer 30 or on an internal plane of the library, shapes per layer except AT-WR-2.3 (the top shape is written), ellipses, holes outside
  pads that are plated or end inside the board, holes of pads without copper, board outlines,
  models that are neither embedded STEP nor extruded,
  model scale, a hidden model (written as shown), dash styles (written solid), drawings that clear
  what is under them, net names, the names and models of components after the first, a component
  that is not at the origin, items more than 5.4 m from the origin (Altium's coordinates end
  there), angles that are not numbers (0 is written), and bars and line breaks in the description
  (spaces are written). Paste openings that Altium's pads lack, those of pads with a hole and on
  the far side, become regions.
- **AT-WR-2.11** Designator and comment texts are left out and not reported, since Altium adds them. So
  is a plain text that only shows the designator: one that equals it, `${REFERENCE}`, `%R` or
  `.Designator`.
- **AT-WR-2.12** A new library has a stack of two copper layers, and of the mid layers down to the lowest one a footprint
  uses: copper 1.4 mil, FR-4 12.6 mil between two of them, solder mask 0.4 mil. The stack of a library that is there
  stays as it is. Mechanical 13 to 16 have their assembly or courtyard role when a footprint uses it. A
  drawing on the mechanical layer that holds such a role joins it, reported.
- **AT-WR-2.13** A keep-out never becomes copper. Drawings and zones with `keepout`, and all drawings
  on the Keep-Out layer, are tracks, arcs and regions with Altium's keep-out mark and the
  restriction bits of AT-PCB-10.2, on their own layer or the Keep-Out layer. Altium cannot restrict
  footprints: that part is reported, and a keep-out of nothing else is left out.
- **AT-WR-2.14** In `FileHeader` both lengths of the format name and the library id count only
  text bytes. The intervening version is 5.01. Editing a library with the old writer's exact
  off-by-one counts corrects them while preserving its id. Other headers stay byte for byte.

- **AT-WR-2.15** The table of contents counts only the pad records actually written. Edits to the
  footprint index keep unrelated `SectionKeys` pairs in their original encoding, including older
  NUL-terminated display names. A truncated index cannot be rewritten.
- **AT-WR-2.17** Holes and slots without a pad (`Board::holes`) become unplated pads of the size of the
  hole, open to the mask. A slot of a pad keeps its angle, whatever it is.

- **AT-WR-2.18** A via through the board is a via record with its land, also per copper layer, its hole and
  its mask: tented, or open with a margin around the land. Blind and buried vias are left out and reported, since
  a library has no pairs of layers to drill between. So is the protection of a via (filling, capping, plugging, covering).
- **AT-WR-2.19** A plain text is a text record with its place, angle, height, line width, justification,
  mirroring, and its stroke or TrueType font. `${VALUE}` and `%V` become `.Comment`. A hidden text that repeats a
  property of the footprint, or is empty, is a field and no loss; other hidden texts are left out and
  reported. A stroke text on a filled background is written without the background, reported.
- **AT-WR-2.20** Each jumper group gets a distinct positive pad jumper number in input order.
  Pads must be distinct, written as pads and available to the group. A group with fewer than
  two pads, a repeated, missing or already assigned pad, or no positive number left after 32767
  groups is omitted in full and reported. Wire visibility belongs to the board net.
- **AT-WR-2.21** A cut-out of the board is a region through the board with `ISBOARDCUTOUT`. A drawing of the board's edge
  that such a cut-out or an outline is made of is then not reported; one that closes nothing is.
- **AT-WR-2.22** A part with `net_ties` has the component kind net tie: `COMPONENTKIND=3`, or 4 when the bill of materials
  leaves it out. Altium's net tie joins all pads of the part; groups that do not are reported.
  Another part that the bill of materials leaves out has `COMPONENTKINDVERSION2=5`.

## AT-WR-3 Symbol libraries

- **AT-WR-3.1** The name is `lib_id`. A library prefix (`Device:R`) up to the first colon is removed; that is
  reported unless the symbol's reference field is KiCad's `Reference`. A symbol read from
  an Altium file, known by a reference field called `Designator`, or without a reference field by
  Altium's own properties or a field `Comment`, keeps its colon. An empty name is `Unnamed`,
  reported.
- **AT-WR-3.2** A name used before in the same call gets a `~1` suffix (`altium.lib.name-changed`).
- **AT-WR-3.3** Graphics become the matching records. Bézier curves become polylines, turned ellipses
  polygons of 36 corners. Line widths become the four Altium widths of 2, 10, 30 and 50 mil: under
  6, up to 15 and 30 mil, and above. A shape without an outline has none in the file either. Arcs
  follow AT-WR-2.7. Polylines and polygons list up to 50 points under `LocationCount`. Further
  vertices use `ExtraLocationCount` and continue with `EX51`, `EY51` and their `_Frac` keys.
- **AT-WR-3.4** Pins are binary records on the 10 mil grid with names and numbers in Windows-1252, 255
  bytes at most. A pin that changes is reported (`altium.lib.pin-rounded`). `~{RST}` becomes
  Altium's backslash overbar. The description of a pin is written. Power outputs become power pins. Unspecified, free and
  not-connected pins become passive, which is reported. Pins past 8.3 m from the origin, where
  16-bit places end, are moved there, reported.
- **AT-WR-3.5** A hidden pin on the end of a shown pin is written as shown, with its name and number
  hidden, so that Altium joins the two.
- **AT-WR-3.6** The designator gets a `?` unless it ends in `?` or `*`. The value is the `Comment`
  parameter. Their place and look are those of the fields `Designator` and `Comment`, or `Reference` and
  `Value`, else of the first field with that role, whatever its name. A symbol without
  such fields shows the designator above and the value below its body. Other properties are parameters, except KiCad's `ki_` keys and copies of a value
  written elsewhere. So are fields without a property, and empty ones. Of fields with one name the
  first is written and the others are reported. Non-ASCII values in property records, including
  the header, use Altium's `|%UTF8%Key=value|||Key=value` form. The second value uses Windows-1252.
  Editing another property or renumbering a header entry keeps the separators between spellings.
- **AT-WR-3.7** The footprint is a `PCBLIB` model by name. When a pin has `pad_numbers` other than its
  number, the model holds the pads of all pins. Pins that share a number share their pads; other
  pads, and a map without a footprint, are reported. `alternate_footprints` are further models with the
  same pads, none of them current; without a `footprint` they are reported and left out. A simulation model is a `SIM` model with pin
  map, netlist line and parameters; its text belongs in a file of the project.
- **AT-WR-3.8** Left out and reported: images, text boxes, polygon holes, line breaks in texts, a
  placement that is not at the origin, fields named `Designator` or `Comment` whose value
  differs, `do_not_populate`, line endings, fills of open shapes, dash styles of curves and polygons,
  opacities other than none, half and full, text angles between quarter turns, angles that are not
  numbers, and unsupported separators, which become spaces. Literal pipes in schematic text
  and component descriptions use a broken bar in UTF-8 and byte `0x8E` in Windows-1252.
- **AT-WR-3.9** A text that names a font, or a height other than 1.27 mm, gets a font of the library's
  list with its name, bold, italic and height in whole points. Without a name it is Times New
  Roman. Other texts use font 1, which is Times New Roman of 10 points in a new library.
- **AT-WR-3.10** Lines, polylines and rectangles keep their dash style; dash dot dot becomes dash dot. A
  fill is solid, half transparent (opacity from 25 to 75 %) or none.
- **AT-WR-3.11** A pin's `hidden_net` is its parameter `HiddenNetName`. The `PinTextData` stream holds
  the name and number sizes, as sizes of Times New Roman, and the name offset, and
  `PinSymbolLineWidth` the decoration width. A name offset of 0 is Altium's own unless the symbol
  came from an Altium file, since elsewhere it means a name outside the body.
- **AT-WR-3.12** `exclude_from_bom` and `exclude_from_board` are the component kind: 5 (standard, no BOM),
  1 (mechanical) and 2 (graphical) for both.
- **AT-WR-3.13** New and updated symbols report custom properties of the symbol and pins
  (`altium.lib.custom-property-not-written`). The count includes both instance and library properties
  across all units. These do not become parameters. Empty maps give no warning.

## AT-WR-4 Adding to a library

- **AT-WR-4.1** `put_symbol` and `put_footprint` add one item, or replace the item of the same name when
  `replace` is set. Else a used name is `LibraryError::Exists`.
- **AT-WR-4.2** All other items and unknown streams are copied byte for byte. The library's lists,
  counts, contents and models are brought up to date. A new footprint's assembly and courtyard go
  to the layers that have the role in the library. Only a role no layer has goes to its layer of
  AT-WR-2.12, when that layer is free; else the drawings are written there and the role reported.
- **AT-WR-4.3** Replacing a footprint removes the 3D models that only it used. Rebuilding the
  model table preserves unrelated streams. It refuses a cut table, a mismatched count, a missing
  payload or a stream or storage that a new entry would overwrite. Changes that leave the table
  untouched do not require a rebuild. Resolving a model ID collision changes the new table
  entry and its body reference only. The same text in a pad number or file name stays intact.
- **AT-WR-4.4** A file that is no library of the kind, or damaged so that data would be lost, is
  `LibraryError::WrongFile`. So is every change of a library with an item whose records, or whose
  name, are cut. The input is never changed.
- **AT-WR-4.5** `remove_symbol` and `remove_footprint` take out one item, with its places in the
  library's lists and the 3D models only it used. An unknown name is `LibraryError::Missing`.

## AT-WR-5 Changing an item in place

- **AT-WR-5.1** `update_symbol` and `update_footprint` take the item's name and a changed copy of what the
  reader gives. Only the difference to the file is written. All other bytes of the item stay,
  with records and streams this library does not read. A new name renames the item; a name that
  another item has is `LibraryError::Exists`.
- **AT-WR-5.2** Symbols take changes of the designator, value, properties, description, footprint, pad
  map, simulation model, the flags for BOM and board, drawings (AT-WR-5.13), and pins:
  place, length, name, number, type, decoration, colour, visibility and hidden net. Pins can be
  added and removed. `simulation` of `None` leaves the model in the file, since models are not read.
  For a symbol with a SIM model, changing the order or numbers of existing pins or removing
  them requires a replacement simulation mapping. Appending pins leaves existing numbers intact.
  An edit to the displayed value follows a `Comment` such as `=Part Number` through simple local
  references and changes the source text, keeping the references. The edit goes to `Comment`
  itself for a new expression, an empty value, an ambiguous or unresolved reference, a formula,
  a locked source or a conflicting edit to the source.
- **AT-WR-5.3** Footprints take changes of the name, description (under either key), height, net tie, bill of materials, 3D models,
  graphics (AT-WR-5.14), and pads of a native shape, which can be added and removed. A 3D model that did not change keeps
  its record, whatever its format. Editing the first `Parameters` record keeps any later records.
  Removing primitives updates the footprint count and identity lists even when only the
  last primitives are removed. In existing `PrimitiveGuids` and `UniqueIDPrimitiveInformation`
  tables, surviving primitives keep their IDs. Added primitives receive new GUIDs and added pads
  receive new short IDs. The footprint's own GUID (85) stays separate. Regions (89) and bodies (90)
  use the same mixed record order as pads. Invalid GUID framing or inconsistent indices for
  known primitive types stop structural edits. A cut link record, an out-of-range index or
  a mismatched count in a rewritten ID, via or expansion list also stops the edit.
- **AT-WR-5.4** `LibraryError::Unsupported`, and nothing written: changes to texts, images, tracks,
  zones, vias and holes; parts added or removed; pins and drawings that several parts or display
  modes share; pads with a shape of their own or one per layer; items the file does not match.
  A footprint change that would read back different jumper groups is also refused. The check
  follows the pads when their order in the edited footprint differs from the file. The order of the groups and whether
  their wires are shown do not count. A pin whose record is cut off stays as it is and locks no other.
- **AT-WR-5.5** Reported, with the rest written: the place and look of a field, a
  field's text without its property, a pin's text sizes, name offset and decoration width, "do not
  populate", the placement, other component attributes of a footprint, and what a pad cannot hold.
- **AT-WR-5.6** A pin's long texts in `PinWideText` and its fractions in `PinFrac` go when the pin's
  record gets a new value for them. Changing the pin number clears both `DESIG` and `DESIGNATOR`
  in the wide text. Changing the description clears both `DESC` and `DESCRIPTION`. The other
  settings beside the records follow their pin, also when it gets
  a new number and a new place at once. Removing pins renumbers the surviving entries, including
  descriptions, pair swap IDs, package lengths, propagation delays and vertical margins,
  without changing their compressed payloads. `AllPinCount` follows the number of pins even when
  other changes leave the total record count unchanged.
- **AT-WR-5.7** A pad's fields are written by groups (place, size, hole, margins, openings, number), only
  those that changed. A place counts from what the reader gives, so the offset of a pad without a
  hole stays. The inner layer of a pad is one of the library's own stack. A square hole stays square, and flags the reader does not give stay. A changed
  plating or margin also sets the mode that makes it count.
- **AT-WR-5.8** An item is found by the name the reader gives, also when its record has none. A new name
  is written like that of a new item, but keeps a colon; what changes in it is reported
  (`altium.lib.name-changed`).
- **AT-WR-5.9** Parameters are found by their exact name first, then without regard to case, so names
  that differ only in case stay apart.
- **AT-WR-5.10** With several footprints, `footprint` is the current one. `None` removes that one and
  reports that the next is current. The name of another makes that one current; any other name
  renames the current one. A change of `alternate_footprints` adds and removes the others; with none of either all
  footprints go. Their order stays that of the file, and a wish for another one is reported.
- **AT-WR-5.11** The changed item is read again and compared with what was asked. A name or pads that
  differ without a report are `LibraryError::Unsupported`; other differences are reported.
- **AT-WR-5.12** A record of properties ends at its first NUL (AT-CF-3.1). A record that is written again
  loses what the file has behind it, which no reader sees.

- **AT-WR-5.13** The drawings of a symbol can be added, changed and removed, each on its part. A new one gets
  the record of AT-WR-2 at its place in the order, since what is drawn later covers what is there.
  A changed one keeps its unique id and index; one that only has another size stays as it is but for
  its corners. The marks of a pin, signs and the frames of texts are not drawings of their own and
  cannot change. One that would show nothing is left out and reported.
- **AT-WR-5.14** The graphics of a footprint can be added and removed, and a changed one is written anew.
  New ones come after all others, with the records and layers of AT-WR-3; a layer kind that the
  library does not have yet is set up as for a new footprint. A graphic that the reader gives on
  several layers from one record can only go from all of them. The lists that name primitives by
  their number follow. Rewriting `ExtendedPrimitiveInformation` after a removal uses the new
  index in the mixed `Data` stream, including for settings originally matched by type.

## AT-WR-6 The items of a library

`altium_tools::library` has one function for each thing to do with one item, with the names, results and errors of
those in `kicad_tools::library`.

- **AT-WR-6.1** `symbol_names` and `footprint_names` list the names, `read_symbol` and `read_footprint` read
  one item, as `read_schlib` and `read_pcblib` give it without a file name. The other items are not
  read. The result has the diagnostics of the reader for this item and for the file as a whole, not those of its
  neighbours. Listing names reads the first symbol record or the first footprint `Parameters`
  record without unpacking images or models. A binary pin record cannot name a symbol.
- **AT-WR-6.2** `put_symbol` and `put_footprint` add an item as in AT-WR-4, or make a new library when there
  is none.
- **AT-WR-6.3** Those two, the copies (AT-WR-6.5), `update_symbol` and `update_footprint` (AT-WR-5) return
  `Changed`: the new bytes, the diagnostics, and the item as the new library reads.
- **AT-WR-6.4** `symbol_bytes` and `footprint_bytes` give what the library keeps for one item, byte for byte: they
  change with the item, also where no reader sees it, and not with the others. The files of 3D models,
  which footprints share, are not among them.
- **AT-WR-6.5** `copy_symbol` takes a symbol to another library, or to a new one, as it is stored, with all streams
  and records that this crate does not read. Only this changes: its name in the record and the lists, and the
  numbers of its fonts, also those of its pins, which are the other library's; fonts that library does not have are
  added. Its images are added to the `Storage` stream. Another image of the same name there is `Unsupported`.
- **AT-WR-6.6** `copy_footprint` does so for footprints. Its 3D models are added to the model table under AT-WR-4.3.
  A mechanical layer it draws on that is plain and unused in the other library gets the name and kind it had. One
  that is something else there keeps its number, and is reported (`altium.lib.layer-approximated`).
- **AT-WR-6.7** `SymbolLibrary` and `FootprintLibrary` are open libraries with the same as methods, for many
  items: the file is taken apart and laid out once. The result is that of one call after another. A method that fails
  leaves the library as it was.
- **AT-WR-6.8** A file saved as ASCII is `LibraryError::Ascii`, for these functions and those of AT-WR-7.

## AT-WR-7 Taking items out of a design

- **AT-WR-7.1** `extract_symbol` gives a part of a sheet as a library symbol, with all its parts, at the origin, not
  turned or mirrored. The number of the designator becomes `?`. Footprint, pad map and description stay. The
  display mode is the one on the sheet; others are noted. Images and text frames are left out and noted
  (`altium.lib.image-not-extracted`).
- **AT-WR-7.2** A sheet does not tell which parameters came from the library. Without `keep_fields` the comment
  and all parameters are left out and noted (`altium.lib.fields-not-extracted`). With it they stay as they are written, with expressions such as
  `=Value`. The names of the old library go in both cases.
- **AT-WR-7.3** A part is found by its designator on the sheet, its unique id or its library name. A designator that
  different items have is `Unsupported`, one that no item has `Missing`, another kind of file `WrongFile`, and an item
  without a name `NoName`.
- **AT-WR-7.4** `extract_footprint` gives a part of a board as a footprint at the origin, not turned, on the top side and
  without nets, with its 3D models. Its description is the footprint's. Component variables in plain
  text keep their placeholders so the next placement can supply its own designator and comment.
  Barcodes become fixed artwork with the values from the original placement.
- **AT-WR-7.5** A part on the bottom is turned over with its layers. Mechanical layers change along the pairs of the
  board; those without a pair stay and are noted (`altium.lib.layer-not-changed`). Vias stay vias, with their
  lands by layer, mask openings and protection changing sides. What a library cannot hold of them AT-WR-2.18 reports
  when the footprint is written.
- **AT-WR-7.6** `extract_symbols` and `extract_footprints` take one item of each library name, in the order of the
  file, and read the file once. Each is what the function for one item gives for the name. Parts without a name are
  left out.

## AT-DESKTOP-1 Desktop script generation

- **1.1** The edit feature can generate a DelphiScript unit for a single absolute project,
  schematic, board or library path. It quotes data, rejects unsupported file types and
  control characters and restricts the command line to the named unit and procedure.
  Close and reopen first save the selected design, including open project document edits.
  The host requires the script's success reply and never assumes launch means success.

## Known gaps

- `update_footprint` refuses a footprint with a text that holds the special string for the file's
  name, when the copy was read under a file name: the text then differs.
- Pins of symbols are not written between the 10 mil steps, although Altium can hold them
  (`PinFrac`). This is reported.
