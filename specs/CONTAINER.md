# Container, records and values

Altium's binary documents are OLE compound files (MS-CFB) that hold streams of records.

## AT-CF-1 Reading compound files

- **AT-CF-1.1** Sector sizes of 512 and 4096 bytes are read. Any other size, a file under 512
  bytes, a wrong signature or a missing root entry is `Error::NotCompound`.
- **AT-CF-1.2** Names match without regard to case, by the rule of the format: UTF-16 units compared
  after a one-to-one upper-case mapping. The first entry of a name in directory order wins.
- **AT-CF-1.3** A stream under the header's cutoff (4096 bytes in practice) is read from the mini
  stream, a larger one from the regular sectors. The last sector of a file may be cut short.
- **AT-CF-1.4** A stream whose sector chain leaves the allocation table, loops, or ends before the
  declared size gives no bytes, and is reported by name (`altium.container.damaged-stream`). So is
  one that the end of the file cuts, which gives the bytes that are there.
  A broken chain of the directory, the mini stream or the tables fails the whole file. This
  includes a mini stream sharing sectors with the directory or an allocation table. A mini
  stream whose chain loops ends where it loops.
- **AT-CF-1.5** A stream that shares a sector with an earlier entry, the directory, the mini stream
  or an allocation table gives no bytes and is reported in the same way. This includes a stream
  whose final sector is a FAT or DIFAT sector.
- **AT-CF-1.6** A FAT that claims more sectors than the file has fails before memory is reserved.
- **AT-CF-1.7** An entry with the name of an earlier one of its storage, or with a `/` in its name, is
  not read and is reported with the same code. So one storage is not read once per entry.
- **AT-CF-1.8** A library or board with a stream that is damaged or cut, with a broken list of
  entries, or with two entries of one name in a storage, is not changed or added to: writing it
  again would hide the damage.
- **AT-CF-1.9** A directory link that leaves the directory, comes to an entry again or leads to one that
  is no storage or stream ends its branch. The storage is reported with the same code.

## AT-CF-2 Writing compound files

- **AT-CF-2.1** The output is version 3 with 512-byte sectors. Streams under 4096 bytes go to the
  mini stream.
- **AT-CF-2.2** Entry names hold at most 31 UTF-16 units.
- **AT-CF-2.3** The class ids, state bits and times of storages and streams that came from a file are
  written back. New entries have zeros there.

## AT-CF-3 Property records

- **AT-CF-3.1** A property record is `|KEY=VALUE|KEY=VALUE`. It ends at the first NUL. A field
  without `=` is ignored. The last value of a repeated key wins.
- **AT-CF-3.2** Values are Windows-1252. A `%UTF8%KEY` twin holds UTF-8 and replaces the plain value,
  in any order. A twin that is not UTF-8 counts only when there is no plain value.
  In a text schematic with a UTF-8 byte order mark every value is UTF-8.
  A broken bar in the UTF-8 value paired with byte `0x8E` at the same character position
  in its Windows-1252 twin denotes a literal pipe.
- **AT-CF-3.3** Text on boards and in footprints can have a `UNICODE__KEY` twin: UTF-16 code units,
  or single code points, in decimal with commas between. It wins over the plain value. A twin with
  an invalid number or a broken surrogate pair is ignored.
- **AT-CF-3.4** A stream of property records holds each one behind a `u32`: the low 24 bits are the
  length, the high byte is the kind (0 text, 1 binary pin). A record past the end is cut there.

## AT-CF-4 Values

- **AT-CF-4.1** A flag is true for `T`, `TRUE` (any case) and `1`, else false.
- **AT-CF-4.2** An integer may be written as a decimal fraction, which is rounded. `NaN` and
  infinities read as missing.
- **AT-CF-4.3** A board length is a number with `mil`, `mm` or `in` (any case), or a bare number of
  mils. A length beyond the 32-bit coordinate grid (about 10.9 m) reads as missing.
- **AT-CF-4.4** Binary board coordinates are `i32` in 1/10 000 mil (2.54 nm).
- **AT-CF-4.5** Schematic lengths are whole units of 10 mil with an optional `KEY_FRAC` in 1/100 000
  unit, held to the 32-bit range.
- **AT-CF-4.6** Every length within 2.54 nm of a whole micrometre becomes that micrometre, else it
  rounds to the nanometre. So metric sizes come back exact.
- **AT-CF-4.7** A colour is a decimal `0x00BBGGRR`.
- **AT-CF-4.8** Binary records are little-endian. A read past the end gives 0 and a non-finite `f64`
  reads as 0. Records too short for their geometry are skipped ([AT-PCB-2.4](BOARD.md)).

## AT-CF-5 Compressed data

- **AT-CF-5.1** 3D models, images and pin side streams are zlib streams. A stream that is damaged or
  passes its limit ([LIMITS.md](LIMITS.md)) gives no data.
