# Third-party material

The library itself is licensed under MIT or Apache-2.0, at your option. This file lists what
comes from others.

## Files in this repository

The files below come from the test files of the [`altium`](https://github.com/pluots/altium)
crate. They are Copyright 2022 Trevor Gross and licensed under the Apache License, Version 2.0;
the text of that license is in [LICENSE-APACHE](LICENSE-APACHE). They are unchanged.

- `tests/samples/simple.PcbDoc`
- `tests/samples/simple.SchDoc`
- `tests/samples/Simple.PcbLib`
- `tests/samples/simple.SchLib`
- `tests/samples/simple-proj.PrjPcb`

Two things are derived from them, under the same license:

- The pictures in `docs/images` are drawings of these files. Their text is drawn with the
  Liberation fonts (SIL Open Font License 1.1); no font file is included.
- The constants `PAD_GEOMETRY` and `PAD_STACK_TAIL` in `src/write.rs` are the default bytes of a
  pad record in `Simple.PcbLib`.

## Dependencies

Cargo fetches these when it builds; none of their source is in this repository. The versions are
in `Cargo.lock`.

| Crate | License | Used for |
| --- | --- | --- |
| [`ecad-model`](https://github.com/FlamboyantEngineer/pcb-viewer-rust) | MIT OR Apache-2.0 | The design model |
| [`miniz_oxide`](https://github.com/Frommi/miniz_oxide), [`adler2`](https://github.com/oyvindln/adler2) | MIT OR Apache-2.0 (among others) | Compressed models, images and shapes |
| [`i_overlay`](https://github.com/iShape-Rust/iOverlay) | MIT OR Apache-2.0 | Joining and comparing outlines |
| [`i_float`](https://github.com/iShape-Rust/iFloat), [`i_key_sort`](https://github.com/iShape-Rust/iKeySort), [`i_shape`](https://github.com/iShape-Rust/i_shape), [`i_tree`](https://github.com/iShape-Rust/iTree), [`libm`](https://github.com/rust-lang/compiler-builtins) | MIT | Used by `i_overlay` |
| [`jiff`](https://github.com/BurntSushi/jiff), `jiff-core` | Unlicense OR MIT | The local date and time, only with the feature `clock` |
| [`cfb`](https://github.com/mdsteele/rust-cfb) | MIT | Tests only |

## Where facts about the file formats come from

The names and meaning of the fields of `ViaStructureManager` and `ViaStructures` were looked up in the Python package
[`altium-monkey`](https://pypi.org/project/altium-monkey/) (AGPL-3.0). None of its code is in this repository.
