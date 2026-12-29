# Projects (`.PrjPcb`)

Entry points: `read_project` (from disk), `project::read_project_from` (from any source of files),
`project::open_project` (also tells the documents and the project file), `project::project_documents`
(only tells the documents), `parse_prjpcb` and `project::parse_prjpcb_bytes` (the project file alone),
`project::library_sources` (the libraries it lists) and `project::add_documents` (lists more documents).

## AT-PRJ-1 Project file

- **AT-PRJ-1.1** The file is INI text in UTF-16 with a byte order mark, UTF-8, or else Windows-1252.
  Section and key names match without regard to case. With a UTF-8 mark, bytes that are not UTF-8
  become replacement characters. Several `[Design]` sections count as one, and the last value of
  a key wins. A file without any section named here is reported (`altium.project.empty`).
- **AT-PRJ-1.2** `[Document<n>]` and `[DeviceSheet<n>]` name documents by `DocumentPath`, as written.
  Paths that mean the same file count once. Paths that differ in case only are listed once by the
  parser; the project reader loads up to 4 spellings of one, and keeps each that loads with other
  contents as a document of its own. Only spellings of that same path are compared. A sheet
  with the same contents under an unrelated name is a separate document.
- **AT-PRJ-1.3** `[Parameter<n>]` gives project parameters.
- **AT-PRJ-1.4** `[Design]` gives the net scope (`HierarchyMode`), net naming options, the channel
  designator format and the room separator.
- **AT-PRJ-1.5** Unknown sections and keys are ignored.

- **AT-PRJ-1.6** `add_documents` lists more documents in a project or library package (`.LibPkg`). The bytes so far stay,
  and each new document gets a section at the end with the number after the highest one, its path with `\` and in the encoding
  of the file: that of its byte order mark, else UTF-8 when the file is that, else Windows-1252. A document that is listed by
  AT-PRJ-1.2 is not added again. Nothing is added when a path is empty, has spaces around it or a line end, or has a
  character that the encoding lacks, or when the file has text and no section of a project.
  Adding a new document fails with `TooMany` if the highest section number is already 4,294,967,295 or greater.

## AT-PRJ-2 Documents

- **AT-PRJ-2.1** Documents ending in `.SchDoc`, `.SchDot`, `.PcbDoc`, `.Annotation` and `.Harness` are
  read. Others are ignored, libraries included.
- **AT-PRJ-2.2** The loader gets paths with `/` separators and `.` and `..` resolved. Paths on a drive
  or share stay absolute.
- **AT-PRJ-2.3** `read_project` tries a path as written and then, for relative paths, without regard
  to case, by the rule of [AT-CF-1.2](CONTAINER.md). Of several matches the exact one comes first;
  a folder that does not lead to the file gives way to the next one.
- **AT-PRJ-2.4** A document that is not there or that the source cannot give is reported (`altium.project.missing-document`), one
  that does not parse too (`altium.project.document`). The rest of the project is still read.
- **AT-PRJ-2.5** The first board that can be read is `Design::board`. Later ones are reported
  (`altium.project.extra-board`) and not loaded, whether they are there or not.
- **AT-PRJ-2.6** The first sheet that no sheet symbol places becomes the first sheet of the schematic.
- **AT-PRJ-2.7** A sheet symbol finds its child by revision folder, by path relative to its sheet, by
  path from the project, then by a base name that is unique in the project. Each path matches as
  spelled, else without regard to case when one document has it.
- **AT-PRJ-2.8** Reading a project fails only when the project file itself cannot be read
  (`Error::Io` with its path).
- **AT-PRJ-2.9** A sheet symbol can name several files with `;` between them. Each one becomes a sheet
  symbol of its own with the same entries; the first keeps the drawing. A text that is one
  document's name as a whole is not split. The limits of AT-PRJ-4.2 count.
- **AT-PRJ-2.10** Sheet symbols that name a file which is not among the documents are reported once,
  with the names (`altium.project.missing-sheet`).
- **AT-PRJ-2.11** Every diagnostic about one document has the path of the document in `file`.
- **AT-PRJ-2.12** `Sheet::file_name` is the path of the document as `ProjectDocuments` lists it, and so is
  `SheetSymbol::file_name` where the symbol places one of them. The name that the symbol shows stays in
  its `file_text`.

## AT-PRJ-3 Net naming

- **AT-PRJ-3.1** Scopes are 0 automatic, 1 flat, 2 hierarchical, 3 global, 4 strict hierarchical.
  Automatic is hierarchical when a sheet symbol has entries, else flat when there are ports, else
  global. `OpenedProject::net_scope` is the scope used.
- **AT-PRJ-3.2** In the hierarchical scopes, ports of a placed sheet are `Hierarchical` labels. In
  strict hierarchical, power ports are `Local`. In global, named net labels are `Global`, except
  harness groups `{…}`.
- **AT-PRJ-3.3** By default a net label names a net ahead of a power port, ports do not name nets, and
  the name on the lower sheet level wins. `PowerPortNamesTakePriority`, `AllowPortNetNames` and
  `NameNetsHierarchically` turn these around.

## AT-PRJ-4 Channels

- **AT-PRJ-4.1** A sheet placed more than once has one instance per placement.
- **AT-PRJ-4.2** A sheet symbol named `Repeat(Name, First, Last)` becomes one symbol per index, up to
  1024 per symbol and 4096 per sheet, while all copies of the project hold at most 262 144 sheet
  symbols, entries and drawing items of entries (`altium.sch.repeat-limit`). The entry `Repeat(Port)` joins
  the parent net `Port<i>`.
- **AT-PRJ-4.3** Designators per instance follow the format, by default `$Component_$RoomName`.
  Fields are `$Component`, `$ComponentPrefix`, `$ComponentIndex`, `$RoomName`, `$ChannelPrefix`,
  `$ChannelIndex` and `$ChannelAlpha`. Nested rooms join with `_` or the project's separator.
  Past 1 000 000 designators, 128 MiB of them, or 4096 bytes in one, the rest of the parts keep
  the designator of the sheet (`altium.sch.repeat-limit`).
- **AT-PRJ-4.4** With `$Component_$ChannelIndex` the instance is named by its index. The index comes
  from the placed board when that gives each instance of the sheet a different one, else from the
  order of the instances.
- **AT-PRJ-4.5** An `.Annotation` document gives physical designators by unique id path, which replace
  the computed ones.

## AT-PRJ-5 Harness types

- **AT-PRJ-5.1** A sheet entry with an unknown harness type takes the type of the child port when a
  `.Harness` file declares that type and the child's connector has the same members. The saved type
  stays in `SourceHarnessType` (`altium.project.harness-type`).
- **AT-PRJ-5.2** Conflicting declarations, or a `.Harness` file that does not load, prevent this.

## AT-PRJ-6 Variants

- **AT-PRJ-6.1** Each `[ProjectVariant<n>]` is a `Variant` named by its description, else its section
  name. A section without a number is not a variant.
- **AT-PRJ-6.2** `Variation<n>` with `Kind=1` marks a part as not fitted. An alternate part gives
  library reference, library, footprint and other fields, for kinds 0 and 2.
- **AT-PRJ-6.3** `ParamVariation<n>` with `ParamDesignator<n>` gives parameter values of a part.
- **AT-PRJ-6.4** Parts are known by the `Designator` as written; the `UniqueId` path is not used. When all
  sheets and the board were read, parts that no designator of the design matches are reported
  once (`altium.project.variant-part`).

## AT-PRJ-7 Files of a project

- **AT-PRJ-7.1** `open_project` gives the design with `ProjectDocuments`: the file that became the board,
  the other boards, sheets, annotation and harness files, libraries, the documents that are not
  there, and those that could not be read.
- **AT-PRJ-7.2** `project_documents` gives the same lists without reading a document. The caller says
  which files are there and what it calls them; two spellings with one such name are one file. Which
  documents are damaged only reading tells, so its board is the first one that is there.
- **AT-PRJ-7.3** `ProjectOptions::board` chooses the board. With `None` no board is loaded: the one in the
  lists is the first one listed, and variants are not compared with the parts. With `Named` it is the
  board with that path, with `/` or `\` and in any case; the others are not reported. A path that no
  board of the project has is reported (`altium.project.board-not-listed`), and no board is read.
- **AT-PRJ-7.4** Files come from an `ecad_model::files::SourceFiles`. One that lends its bytes is not
  copied, but for documents that are listed in several spellings.
- **AT-PRJ-7.5** The source is asked for paths that start with the folder of the project file, if it has
  one. `ProjectDocuments`, `Diagnostic::file` and `Loaded` have the same paths. `Loaded` lists all files that
  were read and those that were not there.
- **AT-PRJ-7.6** `SourceInfo::board_file` of a project's design is the file that became the board, by its path in
  `ProjectDocuments`.
- **AT-PRJ-7.7** `OpenedProject::project` is the parsed project file, with its parameters and the paths as
  written.

## AT-PRJ-8 Finding designs

- **AT-PRJ-8.1** `find_designs` looks through a list of paths and gives each design as an
  `ecad_model::files::FoundDesign`, projects first, then in the order of the paths. It reads only project files.
- **AT-PRJ-8.2** A project covers its first board, its sheets, and its annotation and harness files. A document that no
  project covers stands for itself, and so do further boards of a project and all libraries.
- **AT-PRJ-8.3** A document is found in another case than the project writes it, and with `..` in its path.
- **AT-PRJ-8.4** Sheet templates, library packages and files of other programs are left out. A project that cannot be read is found
  without documents.
- **AT-PRJ-8.5** `open_design` opens what was found, with the reader for its file. It asks the source for the paths of the list, and the
  design and its diagnostics have the same paths, also where the project spells them in another case.

## Known gaps

- Project groups, output jobs, constraints and the list of libraries are not read.
