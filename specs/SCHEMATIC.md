# Schematic sheets (`.SchDoc`, `.SchDot`)

Entry points: `read_schdoc`, `read_any`, `read_any_with`. The result is a `Schematic` with one `Sheet`.

## AT-SCH-1 Document

- **AT-SCH-1.1** A binary sheet needs the `/FileHeader` stream, else
  `Error::MissingStream("FileHeader")`. The `Additional` stream adds records and `Storage` holds
  embedded images.
- **AT-SCH-1.2** A file that starts with `|HEADER=`, after an optional UTF-8 byte order mark, is a text
  schematic with one record per line. A later `HEADER` line starts an additional section.
- **AT-SCH-1.3** `OWNERINDEX` counts records after the header. In an additional section it counts from
  that section when `OWNERINDEXADDITIONALLIST` is set.
- **AT-SCH-1.4** The version is what follows the last `Version ` in the header.
- **AT-SCH-1.5** A lone sheet uses Altium's default net options ([AT-PRJ-3.3](PROJECT.md)).

## AT-SCH-2 Sheet

- **AT-SCH-2.1** The paper size comes from `SHEETSTYLE` 0 to 17 (A4, A3, A2, A1, A0, A, B, C, D, E,
  Letter, Legal, Tabloid, OrCAD A to E). An unknown style is A4. `USECUSTOMSHEET` uses `CUSTOMX` and
  `CUSTOMY`, by default 11.5 × 7.6 in. `WORKSPACEORIENTATION=1` swaps the sides.
- **AT-SCH-2.2** The border shows when `BORDERON` is set, the standard title block when
  `TITLEBLOCKON` is. Altium leaves a false flag out.
- **AT-SCH-2.3** Zones are one per 3500 mil, at least 4, or the custom counts, and at most 512 a side.
- **AT-SCH-2.4** Parameters without an owner, or owned by the sheet record, go to `title_block` under
  their own name. A shown one with a location is also a text, and so is a shown one of a sheet symbol,
  a port or a template. A location at zero may lack a key.
- **AT-SCH-2.5** A font of N points has an em of N × 9 mil. The model holds the capital height: em ×
  the family's cap ratio.
- **AT-SCH-2.6** Altium omits values of zero, so a missing colour is black.

## AT-SCH-3 Components

- **AT-SCH-3.1** Only the current part (`CURRENTPARTID`) and display mode are read. Records of part 0
  or below belong to every part. The designator and parameters show in every mode.
- **AT-SCH-3.2** Symbol graphics and pins are in sheet coordinates. Position, rotation and mirroring
  describe how the part was placed.
- **AT-SCH-3.3** `unit_count` is `PARTCOUNT` − 1.
- **AT-SCH-3.4** Kinds graphical, net tie without BOM and standard without BOM set
  `exclude_from_bom`. Mechanical and graphical set `exclude_from_board`.
- **AT-SCH-3.5** The footprint is the current `PCBLIB` model, else the first. Its pin map becomes
  `pad_numbers` where it differs from the pin number. A map row that lacks a pad is ignored whole.
  The other `PCBLIB` models are `alternate_footprints`, in the order of the file.
- **AT-SCH-3.6** Simulation and other models are not read.
- **AT-SCH-3.7** Texts, text frames, notes and images inside a symbol are kept with it.

## AT-SCH-4 Pins

- **AT-SCH-4.1** `position` is the electrical end, `direction` points from there to the body.
- **AT-SCH-4.2** Electrical types are input, bidirectional, output, open collector, passive, tri-state,
  open emitter and power. A missing type is input.
- **AT-SCH-4.3** Dot, clock, active-low input and output marks and the non-logic cross are the pin's
  `decoration`. Other inside and outside symbols are graphics.
- **AT-SCH-4.4** The parameter `HiddenNetName` of a hidden pin is its `hidden_net`.
- **AT-SCH-4.5** Custom fonts give the name and number size and custom positions the name offset.
  Other custom pin text settings (colour, rotation, number offset) are not supported.
- **AT-SCH-4.6** An overbar of a pin name (a backslash after each barred character) becomes `~{…}`;
  a name with braces stays as written. Labels, ports and power ports keep Altium's spelling. A
  hidden power pin whose name changes this way keeps the written name in `hidden_net`.
- **AT-SCH-4.7** The inside and outside symbols of a hidden pin are not drawn.
- **AT-SCH-4.8** The description of a pin is its `description`.

## AT-SCH-5 Connections

- **AT-SCH-5.1** Wires, buses, bus entries, signal harnesses and harness connectors are read with
  exact ends: sums of parts are rounded once.
- **AT-SCH-5.2** Net labels are `Local` labels. Power ports are `Power` labels and off-sheet
  connectors `Global` labels.
- **AT-SCH-5.3** Ports are `Global` labels at the end a wire, bus, harness, pin, harness connector,
  sheet entry or power port touches within 1 µm. When both ends are touched, a hidden second label
  joins the far end.
- **AT-SCH-5.4** The port type gives the arrows: output, input, both, or a plain box. The port style
  is not used for them.
- **AT-SCH-5.5** Stored junctions are read. The reader adds those Altium draws on its own: where three
  or more wire ends and shown pins meet, or an end or a pin meets the middle of a wire; buses likewise, without pins. A plain
  crossing has none.
- **AT-SCH-5.6** An active No-ERC mark that suppresses everything is a `no_connects` point. Any other
  is a `Directive` label with the parameter `NoErc`. A missing `ISACTIVE` or `SUPPRESSALL` is false,
  except in a record of an old version: without either key and without a list of what is suppressed,
  both are true; `SUPPRESSALL` is also true when only `ISACTIVE` is there.
- **AT-SCH-5.7** Parameter sets are `Directive` labels with their parameters. Of several parameters
  with one name (in any case) the first keeps it and the others get a number: `Rule`, `Rule 2`,
  `Rule 3`. The same holds for compile masks and blankets.

## AT-SCH-6 Sheet symbols

- **AT-SCH-6.1** A sheet symbol has a name, file name, size, unique id and entries. Entries are
  `SheetPin` labels on its edge.
- **AT-SCH-6.2** Missing or repeated unique ids are replaced, so that each symbol has its own path.
- **AT-SCH-6.3** Device sheets set `device_sheet`.
- **AT-SCH-6.4** Drawings and texts that a sheet symbol owns are not shown and reported.

## AT-SCH-7 Drawings

- **AT-SCH-7.1** Lines, polylines, polygons, rectangles, rounded rectangles, ellipses, pie charts,
  arcs, elliptical arcs and Béziers become graphics. Pie charts, elliptical arcs and joined Béziers
  are made of straight pieces (48 per arc, 16 per curve).
- **AT-SCH-7.2** Line widths 0 to 3 are 2, 10, 30 and 50 mil, for buses 10, 30, 50 and 70 mil. The bus
  widths are estimates.
- **AT-SCH-7.3** A solid fill that is also transparent has half opacity.
- **AT-SCH-7.4** A text frame that wraps becomes a text box, one that does not a plain text and a
  rectangle. `~1` is a line break, `~2` a bar and `~~` a tilde.
- **AT-SCH-7.5** Images are embedded PNG, JPEG, GIF or BMP files as stored. A linked image that is not
  embedded is reported, and so is a name that fits several images. The name is looked up in UTF-8 and
  then as the system's code page spells it. Data of another format is kept as
  `application/octet-stream` and reported.
- **AT-SCH-7.6** IEEE symbols are drawn as strokes. And, Or, Xor, Inverter, Delay, the group brackets
  and Input/Output have no shape: they are not supported and reported, also as the inside or outside
  symbol of a pin.
- **AT-SCH-7.7** Compile masks and blankets become `areas`, hyperlinks become `hyperlinks`.
- **AT-SCH-7.8** Outlines (wires, buses, harnesses, polylines, polygons, Béziers, areas) have
  `LOCATIONCOUNT` vertices, at most 50 as Altium writes them, and `EXTRALOCATIONCOUNT` more, numbered
  on as `EX51`, `EY51`.
- **AT-SCH-7.9** Vertices of a Bézier after its last whole curve, or all when there are two or three, are
  joined by straight lines. One with fewer than two is reported.
- **AT-SCH-7.10** `RECORD=210` is a probe of the circuit simulation and becomes a `SimProbe`. Its parameter `SimulationProbe`
  says what it measures: `V`, `I`, `P`, or `VD+` and `VD-` for the sides of a difference. The name is that of its parameter
  `ProbeName`, otherwise its own. The colour is the one of its curve. Known from published sheets and Altium's
  documentation; no file with a probe was at hand.

## Known gaps

- Record kinds not named here are reported as `altium.sch.unsupported-record`.
