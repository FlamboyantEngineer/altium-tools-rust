# Expressions and special strings

Altium prints computed text: `=Title` on sheets, `.Designator` on boards.

## AT-TXT-1 Schematic expressions

- **AT-TXT-1.1** Text that starts with `=` is an expression: parameter names and `'quoted'` text joined
  with `+`. A doubled apostrophe inside quotes is one apostrophe. Names match without regard to
  case, by the rule of [AT-CF-1.2](CONTAINER.md).
- **AT-TXT-1.2** An expression with an unknown or empty name, a syntax error or a loop stays as
  written, whole.
- **AT-TXT-1.3** Values nest up to 16 levels and 512 lookups per text, and give at most 65 536 bytes.
  All texts of a document, or of a project, together may read and write 64 MiB of values. The
  rest stay as written and are reported once (`altium.text.limit`).
- **AT-TXT-1.4** A component field looks in the component's own fields, then the sheet, then the
  project. A sheet value of `*` (not set) gives way to a project value.
- **AT-TXT-1.5** `DocumentName` and `DocumentFullPathAndName` come from the file name.
  `CurrentDate`, `CurrentTime`, `Print_Date` and `Print_Time` come from the `DocumentTime`.
- **AT-TXT-1.6** `Item`, `ItemRevision` and `ItemAndRevision` without a value print
  `Item not interpreted` and so on, as Altium does.
- **AT-TXT-1.7** Resolved values of `Title`, `Revision`, `Date`, `CompanyName`, `SheetNumber` and
  `SheetTotal` are also stored under `title`, `revision`, `date`, `company`, `sheet_number` and
  `sheet_count` in the title block, unless blank or `*`.
- **AT-TXT-1.7** Resolved values of `Title`, `Revision`, `Date`, `CompanyName`, `SheetNumber`,
  `SheetTotal`, `DocumentNumber` and `DrawnBy` are also stored under `title`, `revision`, `date`,
  `company`, `sheet_number`, `sheet_count`, `document_number` and `drawn_by` in the title block,
  unless blank or `*`.
- **AT-TXT-1.8** A parameter shown with its name on a sheet (`SHOWNAME`) reads `Name: Value`, with the
  resolved value. The value of a parameter set's parameter looks in the set first. An expression the
  document cannot resolve alone stays without the name: a project may still resolve it.
- **AT-TXT-1.7** Resolved values of `Title`, `Revision`, `Date`, `CompanyName`, `SheetNumber`,
  `SheetTotal`, `DocumentNumber` and `DrawnBy` are also stored under `title`, `revision`, `date`,
  `company`, `sheet_number`, `sheet_count`, `document_number` and `drawn_by` in the title block,
  unless blank or `*`.

## AT-TXT-2 Component values

- **AT-TXT-2.1** `SchSymbol::value` is the resolved `Comment`, else `Value`.
- **AT-TXT-2.2** The property `description` comes from `COMPONENTDESCRIPTION`. The property
  `datasheet` comes from a datasheet parameter, else the first component link whose description
  contains `datasheet`. `*` and blanks do not count.

## AT-TXT-3 Board special strings

- **AT-TXT-3.1** Text that is `.Name`, and every `'.Name'` inside other text, is replaced by the
  component's designator or comment, the layer name, the board file name, or a project parameter
  (`.Print_Date` and `.Print_Time` included). An unknown name stays as written.
- **AT-TXT-3.2** Empty designator and comment strings show the component's designator and value.
- **AT-TXT-3.3** Expressions that start with `=` also resolve, against project parameters.

## AT-TXT-4 Clock

- **AT-TXT-4.1** `DocumentTime::now` formats local time as `M/D/YYYY` and `H:MM:SS AM`. A project uses
  one snapshot for all its documents.
- **AT-TXT-4.2** Without the `clock` feature, readers that take no `DocumentTime` leave date and time
  fields as written.
