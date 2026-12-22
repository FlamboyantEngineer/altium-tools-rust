# Writing libraries

Entry points in `altium_tools::write`: `pcblib`, `schlib`, `add_footprint`, `add_symbol`,
`symbol_name`. Boards, sheets and projects cannot be written.

## AT-WR-1 Result

- **AT-WR-1.1** Writing never fails. `Written::diagnostics` lists what was left out or changed.
- **AT-WR-1.2** Equal input gives equal bytes. Ids come from names; the date of a new footprint library
  is the fixed `2026-01-01`.
- **AT-WR-1.3** Two names are the same when they are equal without regard to case, by the rule of the
  container (AT-CF-1.2).
  Items whose names differ only in case can still stand side by side in a library; then the one
  with the exact name is the one meant.
- **AT-WR-1.4** A storage name replaces `/`, `\`, `:`, `!` and control characters by `_`, is cut to 31
  UTF-16 units, and gets `~1`, `~2` and so on when it is taken or reserved. `SectionKeys` then
  links the item's name to it.

## AT-WR-2 Footprint libraries

- **AT-WR-2.1** Each `Board` is one footprint. The first component names it: `footprint`, else
  `designator`, else `Footprint <n>`. It also gives height, description and models. A name used
  before in the same call gets a `~1` suffix (`altium.lib.name-changed`).
- **AT-WR-2.2** A name outside Windows-1252 or over 255 characters is listed under its storage name,
  with `_` for characters that do not fit, and kept whole in the footprint's record
  (`altium.lib.name-changed`).
- **AT-WR-2.3** Circle, oval, rectangle, octagon and rounded rectangle pads are native, with hole, slot,
  offset, plating, mask and paste margins, and pin package length and delay.
- **AT-WR-2.4** Chamfered, trapezoid and custom pads become a square pad of half the shorter side plus
  regions of the exact shape on copper, mask and paste.
- **AT-WR-2.5** Pads without copper become regions on the mask and paste layers they open.
- **AT-WR-2.6** A pad without a mask margin gets the rule mode with 4 mil. One without a paste margin
  gets the rule mode with 0. Different paste margins for width and height become the smaller one,
  reported.
- **AT-WR-2.7** Graphics and tracks are written on both outer copper layers, silkscreen, paste, mask,
  assembly (mechanical 13 and 14), courtyard (15 and 16) and mechanical 1 to 16. Outlines are tracks
  and arcs, filled shapes regions, Béziers 16 straight pieces.
- **AT-WR-2.8** Zones become regions of their fill, else of their outline. Holes are kept. Arcs in
  regions become straight pieces within 1 µm.
- **AT-WR-2.9** Embedded STEP models are written as 3D bodies with offset, rotation and opacity. The
  body outline is the box around the top assembly drawing, else around the pad positions.
- **AT-WR-2.10** Left out and reported (`altium.lib.not-written`): items on other layers, pads on inner
  layers, shapes per layer (the top shape is written), ellipses, vias, plain texts, holes outside
  pads, holes of pads without copper, board outlines and cut-outs, models that are not embedded STEP,
  model scale, a hidden model (written as shown), dash styles (written solid), drawings that clear
  what is under them, net names, the names and models of components after the first, and a component
  that is not at the origin.
- **AT-WR-2.11** Designator and comment texts are left out and not reported, since Altium adds them.
- **AT-WR-2.12** A new library has a two-layer stack: copper 1.4 mil, FR-4 12.6 mil, solder mask
  0.4 mil. Mechanical 13 to 16 have their assembly or courtyard role when a footprint uses it.
- **AT-WR-2.13** A keep-out never becomes copper. Drawings and zones with `keepout`, and all drawings
  on the Keep-Out layer, are tracks, arcs and regions with Altium's keep-out mark and the
  restriction bits of AT-PCB-10.2, on their own layer or the Keep-Out layer. Altium cannot restrict
  footprints: that part is reported, and a keep-out of nothing else is left out.

## AT-WR-3 Symbol libraries

- **AT-WR-3.1** The name is `lib_id`. A KiCad library prefix (`Device:R`) is removed. A symbol read from
  an Altium file, known by a reference field called `Designator`, keeps its colon. An empty name
  is `Unnamed`.
- **AT-WR-3.2** A name used before in the same call gets a `~1` suffix (`altium.lib.name-changed`).
- **AT-WR-3.3** Graphics become the matching records. Bézier curves become polylines, turned ellipses
  polygons of 36 corners. Line widths become the four Altium widths: up to 0, 15 and 30 mil, and
  above.
- **AT-WR-3.4** Pins are binary records on the 10 mil grid with names and numbers in Windows-1252, 255
  bytes at most. A pin that changes is reported (`altium.lib.pin-rounded`). `~{RST}` becomes
  Altium's backslash overbar.
- **AT-WR-3.5** A hidden pin on the end of a shown pin is written as shown, with its name and number
  hidden, so that Altium joins the two.
- **AT-WR-3.6** The designator gets a `?` unless it ends in `?` or `*`. The value is the `Comment`
  parameter. Other properties are parameters, except KiCad's `ki_` keys and copies of a value
  written elsewhere.
- **AT-WR-3.7** The footprint is a `PCBLIB` model by name. A simulation model is a `SIM` model with pin
  map, netlist line and parameters; its text belongs in a file of the project.
- **AT-WR-3.8** Left out and reported: images, text boxes, polygon holes, line breaks in texts, a
  placement that is not at the origin, and fields named `Designator` or `Comment` whose value
  differs.
- **AT-WR-3.9** Every text uses Times New Roman, 10 points.

## AT-WR-4 Adding to a library

- **AT-WR-4.1** `add_symbol` and `add_footprint` add one item, or replace the item of the same name when
  `replace` is set. Else a used name is `UpdateError::Exists`.
- **AT-WR-4.2** All other items and unknown streams are copied byte for byte. The library's lists,
  counts, contents and models are brought up to date.
- **AT-WR-4.3** Replacing a footprint removes the 3D models that only it used.
- **AT-WR-4.4** A file that is no library of the kind, or damaged so that data would be lost, is
  `UpdateError::NotLibrary`. The input is never changed.
- **AT-WR-4.5** There is no call to remove or rename an item.

## Known gaps

Not written, and not reported:

- Symbols: a line at Altium's smallest width (2 mil) is written as the next one (10 mil). Dash styles, `hidden_net`, `pad_numbers`, text fonts and sizes, custom pin text sizes, fill
  opacity, and the flags for BOM, board and not fitted are lost.
