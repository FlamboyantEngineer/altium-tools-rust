//! Single items of libraries: lists, reads, adds, changes and removes them.
//!
//! Every function takes the bytes of a `.SchLib` or `.PcbLib` file. Those that change it return the
//! new bytes, with everything else in the library as it was, and the item as the new library reads,
//! so there is no need to read the library again.
//!
//! | To | Symbols | Footprints |
//! | --- | --- | --- |
//! | List the names | [`symbol_names`] | [`footprint_names`] |
//! | Read one | [`read_symbol`] | [`read_footprint`] |
//! | Tell whether one is still the same | [`symbol_bytes`] | [`footprint_bytes`] |
//! | Add one, or write one anew | [`put_symbol`] | [`put_footprint`] |
//! | Change or rename one in place | [`update_symbol`] | [`update_footprint`] |
//! | Remove one | [`remove_symbol`] | [`remove_footprint`] |
//! | Take one out of a design | [`extract_symbol`] | [`extract_footprint`] |
//!
//! The functions for symbols have the names, order of arguments and errors of those in
//! `kicad_tools::library`. [`crate::write`] tells what the files hold.
//!
//! ```
//! use altium_tools::library::{put_symbol, read_symbol, remove_symbol, symbol_names, update_symbol};
//!
//! let library = std::fs::read("tests/samples/simple.SchLib")?;
//! let mut symbol = read_symbol(&library, "Multipart 1")?;
//! symbol.value = "LM358".into();
//! let changed = update_symbol(&library, "Multipart 1", &symbol)?;
//! assert_eq!(changed.item.value, "LM358");
//!
//! // A new library with this symbol alone.
//! let new = put_symbol(None, &changed.item, false)?;
//! assert_eq!(symbol_names(&new.bytes)?, ["Multipart 1"]);
//! assert!(symbol_names(&remove_symbol(&new.bytes, "Multipart 1")?)?.is_empty());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use ecad_model::Diagnostic;
use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use crate::compound::Compound;
use crate::compound_writer::same_name;
use crate::write::{self, FOOTPRINTS, LibraryOptions, SYMBOLS, SymbolLibraryOptions};
use crate::{pcb, sch};

pub use crate::extract::{ExtractOptions, Extracted, Pick, extract_footprint, extract_symbol};
pub use crate::write::{UpdateError as LibraryError, remove_footprint, remove_symbol};

/// A library with one item added or changed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Changed<T> {
    /// The library file.
    pub bytes: Vec<u8>,
    /// The item as the library's reader gives it.
    pub item: T,
    /// What was left out or changed, as in [`write::Written::diagnostics`].
    pub diagnostics: Vec<Diagnostic>,
}

/// The storage of the item `name`, by its storage and name. Names that differ only in case can stand
/// side by side, so the exact one counts first.
fn storage_of(items: &[(String, String)], name: &str) -> Option<String> {
    let exact = items.iter().find(|(_, own)| own == name);
    let found = exact.or_else(|| items.iter().find(|(_, own)| same_name(own, name)))?;
    Some(found.0.clone())
}

fn open<'a>(library: &'a [u8], what: &'static str) -> Result<Compound<'a>, LibraryError> {
    Compound::open(library).map_err(|_| LibraryError::NotLibrary(what))
}

/// No storage: reading it only tells whether the file is a library of the kind.
const NONE: &str = "";

/// The symbol in `storage`.
fn symbol_in(cf: &Compound<'_>, storage: &str) -> Result<Option<SchSymbol>, LibraryError> {
    let read = sch::read_symbols("", cf, Some(storage));
    let read = read.map_err(|_| LibraryError::NotLibrary(SYMBOLS))?;
    Ok(read.symbols.into_iter().next())
}

/// The footprint in `storage`.
fn footprint_in(cf: &Compound<'_>, storage: &str) -> Result<Option<Board>, LibraryError> {
    let read = pcb::read_footprints("", cf, Some(storage));
    let read = read.map_err(|_| LibraryError::NotLibrary(FOOTPRINTS))?;
    Ok(read.footprints.into_iter().next())
}

/// The record that each of the graphics of the footprint in `storage` comes from, by its place in the
/// footprint's data.
pub(crate) fn graphic_records(library: &[u8], storage: &str) -> Result<Vec<usize>, LibraryError> {
    let cf = open(library, FOOTPRINTS)?;
    let read = pcb::footprints_and_records("", &cf, Some(storage));
    let read = read.map_err(|_| LibraryError::NotLibrary(FOOTPRINTS))?;
    Ok(read.1)
}

/// The first symbol whose name `is` the one wanted.
pub(crate) fn symbol(
    library: &[u8],
    is: impl Fn(&str) -> bool,
) -> Result<Option<SchSymbol>, LibraryError> {
    let cf = open(library, SYMBOLS)?;
    let names = sch::symbol_names(&cf);
    match names.iter().find(|(_, name)| is(name)) {
        Some((storage, _)) => symbol_in(&cf, storage),
        None => Ok(symbol_in(&cf, NONE)?.and(None)),
    }
}

/// The first footprint whose name `is` the one wanted.
pub(crate) fn footprint(
    library: &[u8],
    is: impl Fn(&str) -> bool,
) -> Result<Option<Board>, LibraryError> {
    let cf = open(library, FOOTPRINTS)?;
    let names = pcb::footprint_names(&cf);
    match names.iter().find(|(_, name)| is(name)) {
        Some((storage, _)) => footprint_in(&cf, storage),
        None => Ok(footprint_in(&cf, NONE)?.and(None)),
    }
}

/// The names of the symbols in the `.SchLib` library `library`, in the order of
/// [`read_schlib`](crate::read_schlib).
///
/// # Errors
/// When `library` is not a symbol library.
pub fn symbol_names(library: &[u8]) -> Result<Vec<String>, LibraryError> {
    let cf = open(library, SYMBOLS)?;
    symbol_in(&cf, NONE)?;
    let names = sch::symbol_names(&cf).into_iter();
    Ok(names.map(|(_, name)| name).collect())
}

/// The names of the footprints in the `.PcbLib` library `library`, in the order of
/// [`read_pcblib`](crate::read_pcblib).
///
/// # Errors
/// When `library` is not a footprint library.
pub fn footprint_names(library: &[u8]) -> Result<Vec<String>, LibraryError> {
    let cf = open(library, FOOTPRINTS)?;
    footprint_in(&cf, NONE)?;
    let names = pcb::footprint_names(&cf).into_iter();
    Ok(names.map(|(_, name)| name).collect())
}

/// Reads the symbol `name` of the `.SchLib` library `library` and no other. Without one of exactly
/// this name, it is one whose name differs in case.
///
/// # Errors
/// When `library` is not a symbol library or has no such symbol.
pub fn read_symbol(library: &[u8], name: &str) -> Result<SchSymbol, LibraryError> {
    let cf = open(library, SYMBOLS)?;
    let symbol = match storage_of(&sch::symbol_names(&cf), name) {
        Some(storage) => symbol_in(&cf, &storage)?,
        None => symbol_in(&cf, NONE)?.and(None),
    };
    symbol.ok_or_else(|| LibraryError::Missing(name.to_owned()))
}

/// Reads the footprint `name` of the `.PcbLib` library `library` and no other. Without one of
/// exactly this name, it is one whose name differs in case.
///
/// # Errors
/// When `library` is not a footprint library or has no such footprint.
pub fn read_footprint(library: &[u8], name: &str) -> Result<Board, LibraryError> {
    let cf = open(library, FOOTPRINTS)?;
    let footprint = match storage_of(&pcb::footprint_names(&cf), name) {
        Some(storage) => footprint_in(&cf, &storage)?,
        None => footprint_in(&cf, NONE)?.and(None),
    };
    footprint.ok_or_else(|| LibraryError::Missing(name.to_owned()))
}

/// What the library keeps in `storage`: the path, the length and the contents of each stream.
fn stored(cf: &Compound<'_>, storage: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, contents) in cf.streams_of(storage) {
        out.extend_from_slice(path.as_bytes());
        // One that cannot be read is not the same as an empty one.
        let length = contents.as_ref().map_or(u64::MAX, |c| c.len() as u64);
        out.extend_from_slice(&length.to_le_bytes());
        out.extend(contents.unwrap_or_default());
    }
    out
}

/// The symbol `name` as the `.SchLib` library `library` keeps it. The bytes differ when anything in
/// the symbol changed, also what this crate does not read, and stay when another symbol did: to tell
/// later whether the symbol is still the same. The name is found as by [`read_symbol`].
///
/// # Errors
/// As [`read_symbol`].
pub fn symbol_bytes(library: &[u8], name: &str) -> Result<Vec<u8>, LibraryError> {
    let cf = open(library, SYMBOLS)?;
    symbol_in(&cf, NONE)?;
    let storage = storage_of(&sch::symbol_names(&cf), name);
    let storage = storage.ok_or_else(|| LibraryError::Missing(name.to_owned()))?;
    Ok(stored(&cf, &storage))
}

/// The footprint `name` as the `.PcbLib` library `library` keeps it, like [`symbol_bytes`]. The files
/// of its 3D models are not among them: the library keeps those for all footprints together.
///
/// # Errors
/// As [`read_footprint`].
pub fn footprint_bytes(library: &[u8], name: &str) -> Result<Vec<u8>, LibraryError> {
    let cf = open(library, FOOTPRINTS)?;
    footprint_in(&cf, NONE)?;
    let storage = storage_of(&pcb::footprint_names(&cf), name);
    let storage = storage.ok_or_else(|| LibraryError::Missing(name.to_owned()))?;
    Ok(stored(&cf, &storage))
}

/// Adds `symbol` to the `.SchLib` library `library`, or to a new library when there is none. A
/// symbol of the same name is replaced when `replace` is set.
///
/// # Errors
/// As [`write::add_symbol`].
pub fn put_symbol(
    library: Option<&[u8]>,
    symbol: &SchSymbol,
    replace: bool,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let written = match library {
        Some(library) => write::add_symbol(library, symbol, replace)?,
        None => write::schlib(
            std::slice::from_ref(symbol),
            &SymbolLibraryOptions::default(),
        ),
    };
    let name = write::clean(write::symbol_name(symbol));
    Ok(Changed {
        item: read_symbol(&written.bytes, &name)?,
        bytes: written.bytes,
        diagnostics: written.diagnostics,
    })
}

/// Adds `footprint`, a board as [`write::pcblib`] takes, to the `.PcbLib` library `library`, or to a
/// new library when there is none, which gets the name of its file from `options`. A footprint of
/// the same name is replaced when `replace` is set.
///
/// # Errors
/// As [`write::add_footprint`].
///
/// # Examples
///
/// ```
/// use altium_tools::library::{LibraryError, put_footprint, read_footprint};
/// use altium_tools::write::LibraryOptions;
///
/// let library = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let chip = read_footprint(&library, "CAPC1608X09L")?;
/// let options = LibraryOptions { file_name: "new.PcbLib".into() };
/// let new = put_footprint(None, &chip, &options, false)?;
/// assert_eq!(new.item.pads.len(), 2);
///
/// let again = put_footprint(Some(&new.bytes), &chip, &options, false);
/// assert!(matches!(again, Err(LibraryError::Exists(name)) if name == "CAPC1608X09L"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn put_footprint(
    library: Option<&[u8]>,
    footprint: &Board,
    options: &LibraryOptions,
    replace: bool,
) -> Result<Changed<Board>, LibraryError> {
    let written = match library {
        Some(library) => write::add_footprint(library, footprint, replace)?,
        None => write::pcblib(std::slice::from_ref(footprint), options),
    };
    let name = write::footprint_name(footprint, 0);
    Ok(Changed {
        item: read_footprint(&written.bytes, &name)?,
        bytes: written.bytes,
        diagnostics: written.diagnostics,
    })
}

/// Changes the symbol `name` as [`write::update_symbol`] does, and gives it back.
///
/// # Errors
/// As [`write::update_symbol`].
pub fn update_symbol(
    library: &[u8],
    name: &str,
    after: &SchSymbol,
) -> Result<Changed<SchSymbol>, LibraryError> {
    write::changed_symbol(library, name, after)
}

/// Changes the footprint `name` as [`write::update_footprint`] does, and gives it back.
///
/// # Errors
/// As [`write::update_footprint`].
pub fn update_footprint(
    library: &[u8],
    name: &str,
    after: &Board,
) -> Result<Changed<Board>, LibraryError> {
    write::changed_footprint(library, name, after)
}
