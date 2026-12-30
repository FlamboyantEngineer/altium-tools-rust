# Boards (`.PcbDoc`)

Entry points: `read_pcbdoc`, `read_any`, `read_any_with`, and `pcb::read_rules` for the design rules. The result is one `Board` in
`Design::board`. Values such as lengths are in [CONTAINER.md](CONTAINER.md).

## AT-PCB-1 Document

- **AT-PCB-1.1** `/Board6/Data` is required, else `Error::MissingStream("Board6")`. Every other
  stream may be missing and then holds nothing.
- **AT-PCB-1.2** Coordinates are relative to `ORIGINX`, `ORIGINY` of the first `Board6` record.
- **AT-PCB-1.3** `Design::source.version` is `VERSION` of the board record.
- **AT-PCB-1.4** The outline is the vertex list `VX<n>`, `VY<n>` up to the first missing `VX`.
  `KIND<n>=1` starts an arc with centre `CX`, `CY`, radius `R` and angles `SA`, `EA`. An arc whose
  ends lie within 1 µm or whose sweep is under 0.2° becomes straight lines.
- **AT-PCB-1.5** `Nets6` gives nets by index. A net without a name is no net. Names of nets,
  classes, pairs, xSignals, rules and layers come from their `UNICODE__` twin when they have one
  (AT-CF-3.3), so names that look alike in Windows-1252 stay apart.

## AT-PCB-2 Primitive records

- **AT-PCB-2.1** `Arcs6`, `Pads6`, `Vias6`, `Tracks6`, `Texts6` and `Fills6` are read. Regions come
  from `ShapeBasedRegions6`, or from `Regions6` when that is empty. Bodies come from
  `ShapeBasedComponentBodies6`, or from `ComponentBodies6` when that is empty.
- **AT-PCB-2.2** Record types are 1 arc, 2 pad, 3 via, 4 track, 5 text, 6 fill, 11 region, 12 body.
  Reading a stream stops at any other type (`altium.pcb.unknown-record`).
- **AT-PCB-2.3** Reading a stream stops at a record that runs past its end
  (`altium.pcb.truncated-record`). What was read before stays.
- **AT-PCB-2.4** A complete record that is too short for its geometry is skipped and reported: arc 45
  bytes, track 33, fill 29, via 29, pad main block 49, text 25. Later fields are optional.
- **AT-PCB-2.5** A component index of `0xFFFF`, or one past the component list, means a free
  primitive. A net index past the net list means no net.

## AT-PCB-3 Layers and stack-up

- **AT-PCB-3.1** The physical stack comes from `V9_STACK_LAYER<n>_*`, else `LAYER_V8_<n>*`, else the
  chain `LAYER<n>NEXT` from the top layer to the bottom layer. Rows are sorted by index and may have
  gaps.
- **AT-PCB-3.2** The first copper row is `TOP_COPPER`, the last `BOTTOM_COPPER`, those between are
  `Copper(1..)` in physical order. With fewer than two copper rows the board has two layers.
- **AT-PCB-3.3** An internal plane between the outer layers is listed in `negative_planes`.
  Artwork on it removes copper.
- **AT-PCB-3.4** Copper rows with an unknown or repeated id are skipped and reported.
- **AT-PCB-3.5** Coating rows become solder paste, solder mask, coverlay (name or material contains
  `coverlay`) or silkscreen. Dielectric rows become dielectric, adhesive (`ISADHESIVE`) or stiffener
  (`ISSTIFFENER`).
- **AT-PCB-3.6** `Board::thickness` is the sum of copper, dielectric, adhesive, stiffener and solder
  mask rows, or 1.6 mm when the file gives none.
- **AT-PCB-3.7** `DIELCONST` and `DIELLOSSTANGENT` above 0 become the permittivity and loss tangent
  of rows that are not copper. The oldest chain form has no loss tangent.
- **AT-PCB-3.8** Named mechanical layers take their role from `MECHKIND` in `V9_CACHE_LAYER<n>_`:
  assembly becomes `Fabrication`, courtyard `Courtyard`, glue points `Adhesive`, board shape or
  board outline `BoardOutline`. Any other is `Mechanical(n)`. Files without these keys name them in
  the mechanical rows of `LAYER_V8_<n>`, else in the enabled ones of `LAYER57` to `LAYER72`.
- **AT-PCB-3.9** Mechanical layers above 255 are not supported. The layers and what is on them are
  reported.
- **AT-PCB-3.10** Drill guide and drill drawing map to `Drill`. Multi-Layer means every copper layer.
- **AT-PCB-3.11** Layer colours come from the saved 2D view, then the layer's own colour keys, then
  Altium's defaults.
- **AT-PCB-3.12** The surface finish and the 3D colours of copper, solder mask and silkscreen are read
  when the file has them. Finishes that differ per layer (other than in case) give no board finish.
- **AT-PCB-3.13** `DIELTYPE` 1 is a core and 2 a prepreg; without it the type of the layer in the document of the Layer
  Stack Manager (`V9_STACKCUSTOMDATA`) says which. `DIELMATERIAL`, else the document's material, is the substance.
- **AT-PCB-3.14** That document also gives a layer's construction, resin content, frequency, glass transition, maker,
  description and process, further figures by their names, the finish of each side, the plating of holes and the via
  spans. Quantities can use decimal exponents. The document accepts the board units of AT-CF-4.3 and
  `m`, `um`, `µm`, `μm` and `nm`. Non-finite values and lengths of magnitude 1 m or more are ignored.
  A damaged document is left out and the rows still give the stack.
- **AT-PCB-3.15** `MECHPAIR<n>L1` and `L2` are the mechanical layers for the two sides of a part, `Board::layer_pairs`, with the
  role that AT-PCB-3.8 gives them. A layer of an earlier pair, and pairs of two roles, are left out.

## AT-PCB-4 Rigid-flex

- **AT-PCB-4.1** Layer substacks and `BoardRegions` become `stack_regions` with their own layers,
  materials and heights, when there are several substacks or the only one is flexible.
- **AT-PCB-4.2** The first rigid substack, else the first, is the board's `stackup` and thickness.
- **AT-PCB-4.3** With rigid and flexible regions present, their union can replace the outline: only
  when it is one shape and holds every pad, and the drawn outline is missing, has the same area
  within 0.1 %, or has a bounding box over twice as large or as small. Their holes become cut-outs,
  unless a cut-out region already describes the same opening.
- **AT-PCB-4.4** A board region whose layer stack is unknown or incomplete is skipped and reported.

## AT-PCB-5 Components

- **AT-PCB-5.1** A `Components6` record gives position `X`, `Y`, `ROTATION`, side (`LAYER=BOTTOM`),
  footprint `PATTERN`, library `SOURCEFOOTPRINTLIBRARY`, `HEIGHT`, designator `SOURCEDESIGNATOR` and
  value `SOURCECOMMENT`. A height that is not positive is no height.
- **AT-PCB-5.2** Literal text in the designator string on the board replaces the designator. So a
  multi-channel board shows the physical names. A comment string fills an empty value only.
- **AT-PCB-5.3** `uid` is the last part of `SOURCEUNIQUEID`, else `UNIQUEID`.
- **AT-PCB-5.4** Properties are `sourcelibreference`, `sourcecomponentlibrary`, `sourcedescription`,
  `footprintdescription` and `sourcehierarchicalpath`, plus `description` from the part's
  description, else the footprint's.
- **AT-PCB-5.5** The parameters that `PrimitiveParameters` keeps of a part are properties under their own names,
  after those of AT-PCB-5.4: a parameter with the name of one of these, in any case, is left out. The part is
  known by its `UNIQUEID`, or by its number when it has none. Parameters of a variant or of the footprint are not read.
- **AT-PCB-5.6** `id` is the `UNIQUEID` of the part, unless another part has the same.

## AT-PCB-6 Tracks, arcs and fills

- **AT-PCB-6.1** A track or arc on copper becomes a `Track`. On another layer it becomes a `Graphic`.
  One that names a polygon of its own copper layer is poured copper (AT-PCB-9.1), never routing.
- **AT-PCB-6.2** An arc with equal start and end angles is a full circle. A full circle is a
  `Graphic` also on copper, with its net.
- **AT-PCB-6.3** A fill becomes a filled polygon `Graphic`, turned about its centre.
- **AT-PCB-6.4** On Multi-Layer the item is repeated on every copper layer.
- **AT-PCB-6.5** The solder mask and paste expansions of tracks, arcs, fills and regions
  (`ExtendedPrimitiveInformation`, mode `Manual` or `Rule`) become filled or stroked openings on the
  mask and paste layers. One that shrinks to nothing is dropped
  (`altium.pcb.collapsed-opening`).
  In a board, `Rule` without a stored `_MANUAL` value follows the highest-priority enabled
  `All`, `IsTrack`, `IsArc`, `IsFill` or `IsRegion` rule that applies to the object.
  An explicit value, including zero, is preserved. If the winning scope or priority is
  ambiguous, the winning rule is tented or side-dependent, or no rule matches, the
  missing value remains zero. Footprint libraries do not inherit board rules.

## AT-PCB-7 Vias

- **AT-PCB-7.1** A via has a position, diameter, hole and layer span. Layer bytes 0 and 0 mean
  through. A span that does not name two different copper layers is skipped and reported.
- **AT-PCB-7.2** Diameters that differ per layer become `layer_diameters`.
- **AT-PCB-7.3** A side is covered by solder mask when its tenting flag is set, when the via does not
  reach it, or when the opening is no wider than the hole. Else the opening is the land, or the
  hole, plus twice the expansion.
- **AT-PCB-7.4** A via with a manual expansion says itself whether it is measured from the hole.
  Otherwise the enabled `SolderMaskExpansion` rule for `All` or `IsVia` with the lowest priority
  number decides.
- **AT-PCB-7.5** `ViaStructures` gives a via a record of `ViaStructureManager`, whose `STRUCTURETYPE` 1 to 12 is
  an IPC-4761 type, Ia to VII. It becomes the via's `protection`; the mask stays that of 7.3. For the one-sided
  types IIa, IIIa, IVa and VIa, the `SIDE<n>` of the covering or plugging feature names the side. In a
  footprint library, the two are streams of the footprint that begin with a record count, and the index of
  a via counts the footprint's records of every type.
- **AT-PCB-7.6** A via of a part has its `component`, and in a footprint library that of the footprint.

## AT-PCB-8 Pads

- **AT-PCB-8.1** A pad on Multi-Layer is `ThroughHole`, or `NonPlated` when not plated. Any other is
  `Smd` on its layer; a hole it names is left out and reported.
- **AT-PCB-8.2** Shapes are circle or oval, rectangle, octagon and rounded rectangle. A corner radius
  of 100 % is an oval; below that the radius is the percentage of half the shorter side.
  Alternate shape 9 rounds a legacy round face. It also rounds a rectangular face if byte 531
  enables the table or all 32 entries give a shape code (1, 2, 3 or 9). A sparse table with the
  flag clear leaves rectangular faces unchanged.
- **AT-PCB-8.3** `position` is the centre of the copper. The hole keeps its offset in `drill`.
- **AT-PCB-8.4** Pad stacks (top, middle, bottom, and full stacks) become `layer_overrides` for each
  copper layer that differs from the top.
- **AT-PCB-8.5** Round and slotted holes are read. A slot counts when it is longer than its width.
  Square holes are read as round ones of the same width, since the model has no other, and reported
  once per file (`altium.pcb.approximated-hole`).
- **AT-PCB-8.6** Mask and paste expansions of mode 1 (rule) or 2 (manual) are the pad's margins. Else
  the document default applies, and for the mask of a complete record 4 mil.
- **AT-PCB-8.7** Tenting flags, or a margin that closes the opening, clear `mask`. Through pads have
  no paste.
- **AT-PCB-8.8** Pin package length and delay become `die`.
- **AT-PCB-8.9** A pad on a layer that is not copper becomes filled graphics there. A mechanical layer above 16 comes
  from the V7 layer id.
- **AT-PCB-8.10** Pads of one component with the same jumper number, other than 0, are a `Jumper`. Altium Designer draws its
  wire as a curved line, and not when the net has `JUMPERSVISIBLE` off. A pad needs both bytes
  of the signed jumper number (offsets 110 and 111) to join a group.
- **AT-PCB-8.11** `CustomMaskShapes` gives a pad paste or mask openings of their own shape and size, around the centre
  of its copper. Such an opening is a filled `Graphic` on the paste or mask layer with the part and net of the pad, and
  `paste` or `mask` is off on that side. One like the copper stays the pad's own, with the margin 0. A shape
  that is not known, or that the file does not give, is read like the copper and reported
  (`altium.pcb.custom-mask-shape`).
- **AT-PCB-8.12** `id` of a pad comes from `UniqueIDPrimitiveInformation`, unless another pad has the same.
- **AT-PCB-8.13** A pad that is a fabrication test point on top (0x80 of the first flag byte) or at the bottom (0x01 of the
  second) is a `Test` land in `Board::fabrication`. The model keeps no side, so a through pad is one on both. No flag proves
  nothing: test points for assembly are not read. The file has no word for BGA and thermal pads.

## AT-PCB-9 Regions, polygons and planes

- **AT-PCB-9.1** A `Polygons6` record becomes a `Zone` with net, name and outline. Its poured regions
  become the zone's `fill`, and so do the outlines of the tracks and arcs of a hatched pour (an arc
  tighter than its pen is a `Graphic` with the net). The priority is inverted, so that the polygon poured first has the
  highest.
- **AT-PCB-9.2** Region kind 0 on copper is its own zone with its shape as fill. On a plane or another
  layer it is a filled graphic. Kind 1 (polygon cut-out) is ignored, since the fill already leaves it
  out. Kind 2 is a dashed outline 0.1 mm wide. Kind 3, or `ISBOARDCUTOUT`, is a board cut-out.
  Kind 4 (cavity) is not supported and reported. The dimension line leaves out the text, by its advances in the stroke font,
  and `TEXTGAP` (default 10 mil) at either end. The text stands at `TEXT1ANGLE`, or without it at `ANGLE`.
- **AT-PCB-9.3** A region that lacks a vertex or a hole is skipped whole and reported.
- **AT-PCB-9.4** Region arcs are kept as arcs in outlines. Holes are straight segments.
- **AT-PCB-9.5** A plane without split-plane polygons gets a zone over each outline with the net of
  `PLANE<n>NETNAME`.
- **AT-PCB-9.6** `Board::plane_clearance` is `CLEARANCE` of the enabled `PlaneClearance` rule for `All` with the lowest
  priority number. Rules for some nets only are not looked at.

- **AT-PCB-9.7** `settings` of a polygon on copper has what its record states: `REMOVEDEAD` removes islands, else in a solid pour
  `REMOVEISLANDSBYAREA` removes those below `AREATHRESHOLD`, else they stay. `NECKWIDTHTHRESHOLD` of a solid pour with
  `REMOVENECKS` is the least width. The clearance and the way pads are joined are `None`: they are rules of the board, not of the polygon. A
  split plane has no settings.

## AT-PCB-10 Keep-outs

- **AT-PCB-10.1** Items marked as keep-out, and all items on the Keep-Out layer, are keep-outs.
  Tracks and arcs become graphics with `keepout`; fills and regions become keep-out zones.
- **AT-PCB-10.2** Restriction bits are 0x01 vias, 0x02 tracks, 0x04 pours, 0x08 and 0x10 pads (both
  needed). A record without them restricts all of these. Placement of footprints is never
  restricted.
- **AT-PCB-10.3** A keep-out with no restriction is skipped (`altium.pcb.empty-keepout`), except on
  the Keep-Out layer, where it restricts everything.

## AT-PCB-11 Texts

- **AT-PCB-11.1** Content comes from `WideStrings6` when present, else from the record. Special strings
  resolve as in [TEXT.md](TEXT.md).
- **AT-PCB-11.2** Stroke text keeps its height, pen and the width of Altium's saved box. TrueType text
  has the font name, bold, italic, and a capital height of cell height × 0.895 × the font family's
  cap ratio.
- **AT-PCB-11.3** Inverted TrueType text is `knockout`. Text frames keep size, border and
  justification.
- **AT-PCB-11.4** Text on Multi-Layer is repeated on every copper layer.
- **AT-PCB-11.5** Barcodes become filled bars: Code 39 (capitals, digits and `-. $/+%`) or Code 128
  set B. Special strings resolve first (AT-PCB-11.1), and AT-PCB-5.2 and AT-PCB-11.6 hold for
  barcodes too. Text that the code cannot hold is skipped and reported.
- **AT-PCB-11.6** Designator and comment strings follow the component's visibility: designators show
  unless `NAMEON` is off, comments hide unless `COMMENTON` is on.

## AT-PCB-12 Dimensions and 3D bodies

- **AT-PCB-12.1** Linear dimensions become lines, open arrow heads and a text. Other kinds are not
  supported and reported.
- **AT-PCB-12.2** Embedded models become `ModelSource::Embedded`. One without readable data becomes
  a `ModelSource::Path` with its file name.
- **AT-PCB-12.3** Offset and rotation are in the component's own frame. A body projected on the other
  side hangs through the board by its thickness. An extruded one then has negative heights, from
  the far face away from the board.
- **AT-PCB-12.4** Extruded bodies and cylinders become `Extruded` with outline, standoff, height and
  colour. A sphere becomes the cylinder around it, and a cylinder tilted by `MODEL.3D.ROTX` or
  `ROTY` is drawn upright (both `altium.pcb.approximated-body`). An extruded body without its
  points is skipped and reported.
- **AT-PCB-12.5** Bodies without a component are not supported and reported.

## AT-PCB-13 Rules and signals

- **AT-PCB-13.1** `classes` of a net are its net classes that are not superclasses, in the order of the file, and
  `class` is the first of them.
- **AT-PCB-13.2** Differential pairs, xSignals and their classes are read. A pair whose nets are not on
  the board is dropped.
- **AT-PCB-13.3** `Length` rules give `min` and `max`, `MatchedLengths` rules a `tolerance`. Matched
  rules that only check within pairs are skew rules.
- **AT-PCB-13.4** A rule scope resolves to nets and xSignals when it is one call with one quoted name:
  `InNet`, `InNetClass`, `InDifferentialPair`, `InDifferentialPairClass`, `InxSignal`,
  `InxSignalClass`. Other scopes keep their text and resolve to nothing.
- **AT-PCB-13.5** Routed lengths are not measured: `Board::update_lengths` does it.
- **AT-PCB-13.6** Reading a board leaves the other design rules out and does not report them.
- **AT-PCB-13.7** `COLOR` of a net is the colour of its connection lines and `VISIBLE` whether they are shown:
  `Board::net_display`. The file holds no such lines unless a From-To was made; `ecad_model::ratsnest` works them out.

- **AT-PCB-13.8** `pcb::read_rules` gives the sizes and distances that new copper has to keep. Clearance, width, via
  size, the width and gap of differential pairs, hole to hole and board outline clearance come from the enabled rules for all nets, or for one
  `InNetClass('…')`, in any case; `All Nets` is all of them. Hole to hole and board outline distances are only
  read for all nets. The lowest `PRIORITY` wins. Without a rule the defaults of `ecad_model::rules` count. A net in
  several classes with rules takes the first class in the order of the file, not the rule with the lowest priority.
  A rule for pairs counts with its preferred gap and the preferred width of the top layer, for all layers.
- **AT-PCB-13.9** Such rules with other scopes or for a class that no net has, and clearances by kind of object,
  are not read and reported by their names (`altium.pcb.rule-not-read`).

## Known gaps

- Mask and paste shapes of pads in a footprint library are not known to be in a stream of their own. A pad there that
  should have one is read as AT-PCB-8.11 says.
- From-Tos and net topologies are not read. Missing connections follow the shortest way.
- That `VISIBLE` of a net means its connection lines was concluded from the name. No sample has it off.
- Coordinate markers, embedded board arrays and embedded objects are reported, not read.
- Test points that are vias, and those for assembly, are not read.
- Hole tolerances, thermal reliefs, rooms and unions are not read and not reported.
