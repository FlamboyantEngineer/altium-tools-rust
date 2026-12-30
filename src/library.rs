//! The items of libraries: lists, reads, adds, copies, changes and removes them.
//!
//! The functions here take the bytes of a `.SchLib` or `.PcbLib` file and do one thing to one item. Those that
//! change it return the new bytes, with everything else in the library as it was, and the item as the new
//! library reads, so there is no need to read the library again. [`SymbolLibrary`] and
//! [`FootprintLibrary`] do the same to an open library, for more than one item.
//!
//! | To | Symbols | Footprints |
//! | --- | --- | --- |
//! | List the names | [`symbol_names`] | [`footprint_names`] |
//! | Read one | [`read_symbol`] | [`read_footprint`] |
//! | Tell whether one is still the same | [`symbol_bytes`] | [`footprint_bytes`] |
//! | Add one, or write one anew | [`put_symbol`] | [`put_footprint`] |
//! | Copy one from another library as it is | [`copy_symbol`] | [`copy_footprint`] |
//! | Change or rename one in place | [`update_symbol`] | [`update_footprint`] |
//! | Remove one | [`remove_symbol`] | [`remove_footprint`] |
//! | Take one out of a design | [`extract_symbol`] | [`extract_footprint`] |
//! | Take all out of a design | [`extract_symbols`] | [`extract_footprints`] |
//!
//! The functions have the names, results and errors of those in `kicad_tools::library`.
//! [`crate::write`] tells what the files hold. An item is found by its exact name first, and then by one
//! that differs in case.
//!
//! ```
//! use altium_tools::library::{put_symbol, read_symbol, remove_symbol, symbol_names, update_symbol};
//!
//! let library = std::fs::read("tests/samples/simple.SchLib")?;
//! let mut symbol = read_symbol(&library, "Multipart 1")?.item;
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
use crate::write::{self, LibraryOptions, SymbolLibraryOptions};
use crate::{Error, pcb, sch};

pub use crate::extract::{
    ExtractOptions, Extracted, Pick, extract_footprint, extract_footprints, extract_symbol,
    extract_symbols,
};
pub use crate::write::{FootprintLibrary, SymbolLibrary};

pub(crate) const SYMBOLS: &str = "Altium symbol library (.SchLib)";
pub(crate) const FOOTPRINTS: &str = "Altium footprint library (.PcbLib)";

/// An item of a library, and what its reader reports.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Read<T> {
    /// The item, as the reader of the whole library gives it.
    pub item: T,
    /// What could not be read of the item, and what is wrong with the file as a whole. Problems of the
    /// other items are not among them.
    pub diagnostics: Vec<Diagnostic>,
}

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

/// Why an item of a library, or of a design, was not read, added or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LibraryError {
    /// The bytes are not a file of the expected kind, or a damaged one.
    WrongFile {
        /// What the file should be, such as `Altium symbol library (.SchLib)`.
        expected: &'static str,
    },
    /// The file was saved as ASCII. Altium Designer can save it in the binary format.
    Ascii {
        /// What the file should be, as in [`WrongFile`](Self::WrongFile).
        expected: &'static str,
    },
    /// The item has no name, and a library needs one.
    NoName,
    /// The library already has an item of this name.
    Exists(String),
    /// The file has no item of this name.
    Missing(String),
    /// The change cannot be made without writing the item anew; holds the reason.
    Unsupported(String),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongFile { expected } => write!(f, "the file is not a readable {expected}"),
            Self::Ascii { expected } => write!(
                f,
                "the {expected} was saved as ASCII; save it as a binary file in Altium Designer"
            ),
            Self::NoName => f.write_str("the item has no name"),
            Self::Exists(name) => write!(f, "the library already has an item named {name}"),
            Self::Missing(name) => write!(f, "the library has no item named {name}"),
            Self::Unsupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for LibraryError {}

/// The storage of the item `name`, by its storage and name. Names that differ only in case can stand
/// side by side, so the exact one counts first.
fn storage_of(
    items: impl Iterator<Item = (String, String)>,
    name: &str,
) -> Result<String, LibraryError> {
    let mut fallback = None;
    for (storage, own) in items {
        if own == name {
            return Ok(storage);
        }
        if fallback.is_none() && same_name(&own, name) {
            fallback = Some(storage);
        }
    }
    fallback.ok_or_else(|| LibraryError::Missing(name.to_owned()))
}

/// Opens the container of a file that should be `expected`.
pub(crate) fn open_container<'a>(
    bytes: &'a [u8],
    expected: &'static str,
) -> Result<Compound<'a>, LibraryError> {
    crate::open_compound(bytes).map_err(|e| match e {
        Error::Ascii => LibraryError::Ascii { expected },
        _ => LibraryError::WrongFile { expected },
    })
}

/// Opens a library for reading alone, for which it can be damaged.
fn open_symbols(library: &[u8]) -> Result<Compound<'_>, LibraryError> {
    let cf = open_container(library, SYMBOLS)?;
    write::expect_symbols(&cf)?;
    Ok(cf)
}

fn open_footprints(library: &[u8]) -> Result<Compound<'_>, LibraryError> {
    let cf = open_container(library, FOOTPRINTS)?;
    write::expect_footprints(&cf)?;
    Ok(cf)
}

/// The names of the symbols in the `.SchLib` library `library`, in the order of
/// [`read_schlib`](crate::read_schlib).
///
/// # Errors
/// When `library` is not a symbol library.
pub fn symbol_names(library: &[u8]) -> Result<Vec<String>, LibraryError> {
    let cf = open_symbols(library)?;
    let names = sch::symbol_names(&cf);
    Ok(names.map(|(_, name)| name).collect())
}

/// The names of the footprints in the `.PcbLib` library `library`, in the order of
/// [`read_pcblib`](crate::read_pcblib).
///
/// # Errors
/// When `library` is not a footprint library.
pub fn footprint_names(library: &[u8]) -> Result<Vec<String>, LibraryError> {
    let cf = open_footprints(library)?;
    let names = pcb::footprint_names(&cf);
    Ok(names.map(|(_, name)| name).collect())
}

/// Reads the symbol `name` of the `.SchLib` library `library` and no other. Without one of exactly
/// this name, it is one whose name differs in case.
///
/// # Errors
/// When `library` is not a symbol library or has no such symbol.
pub fn read_symbol(library: &[u8], name: &str) -> Result<Read<SchSymbol>, LibraryError> {
    let cf = open_symbols(library)?;
    let storage = storage_of(sch::symbol_names(&cf), name)?;
    write::symbol_in(&cf, &storage)?.ok_or_else(|| LibraryError::Missing(name.to_owned()))
}

/// Reads the footprint `name` of the `.PcbLib` library `library` and no other. Without one of
/// exactly this name, it is one whose name differs in case.
///
/// # Errors
/// When `library` is not a footprint library or has no such footprint.
pub fn read_footprint(library: &[u8], name: &str) -> Result<Read<Board>, LibraryError> {
    let cf = open_footprints(library)?;
    let storage = storage_of(pcb::footprint_names(&cf), name)?;
    write::footprint_in(&cf, &storage)?.ok_or_else(|| LibraryError::Missing(name.to_owned()))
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
    let cf = open_symbols(library)?;
    let storage = storage_of(sch::symbol_names(&cf), name)?;
    Ok(stored(&cf, &storage))
}

/// The footprint `name` as the `.PcbLib` library `library` keeps it, like [`symbol_bytes`]. The files
/// of its 3D models are not among them: the library keeps those for all footprints together.
///
/// # Errors
/// As [`read_footprint`].
pub fn footprint_bytes(library: &[u8], name: &str) -> Result<Vec<u8>, LibraryError> {
    let cf = open_footprints(library)?;
    let storage = storage_of(pcb::footprint_names(&cf), name)?;
    Ok(stored(&cf, &storage))
}

impl SymbolLibrary {
    /// The library file, with its symbol `name`.
    fn with(
        self,
        name: &str,
        diagnostics: Vec<Diagnostic>,
    ) -> Result<Changed<SchSymbol>, LibraryError> {
        Ok(Changed {
            item: self.read(name)?.item,
            bytes: self.finish(),
            diagnostics,
        })
    }
}

impl FootprintLibrary {
    /// The library file, with its footprint `name`.
    fn with(
        self,
        name: &str,
        diagnostics: Vec<Diagnostic>,
    ) -> Result<Changed<Board>, LibraryError> {
        Ok(Changed {
            item: self.read(name)?.item,
            bytes: self.finish(),
            diagnostics,
        })
    }
}

/// Adds `symbol` to the `.SchLib` library `library`, or to a new library when there is none. A
/// symbol of the same name is replaced when `replace` is set.
///
/// # Errors
/// When `library` is not a symbol library, or the name is taken and `replace` is not set.
pub fn put_symbol(
    library: Option<&[u8]>,
    symbol: &SchSymbol,
    replace: bool,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let mut library = match library {
        Some(library) => SymbolLibrary::open(library)?,
        None => SymbolLibrary::new(&SymbolLibraryOptions::default()),
    };
    let diagnostics = library.put(symbol, replace)?;
    library.with(&write::clean(write::symbol_name(symbol)), diagnostics)
}

/// Adds `footprint`, a board as [`write::pcblib`] takes, to the `.PcbLib` library `library`, or to a
/// new library when there is none, which gets the name of its file from `options`. A footprint of
/// the same name is replaced when `replace` is set, with the 3D models only it used.
///
/// # Errors
/// When `library` is not a footprint library, or the name is taken and `replace` is not set.
///
/// # Examples
///
/// ```
/// use altium_tools::library::{LibraryError, put_footprint, read_footprint};
/// use altium_tools::write::LibraryOptions;
///
/// let library = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let chip = read_footprint(&library, "CAPC1608X09L")?.item;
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
    let mut library = match library {
        Some(library) => FootprintLibrary::open(library)?,
        None => FootprintLibrary::new(options),
    };
    let diagnostics = library.put(footprint, replace)?;
    library.with(&write::footprint_name(footprint, 0), diagnostics)
}

/// An item to copy, for [`copy_symbol`] and [`copy_footprint`].
#[derive(Debug, Clone, Copy)]
pub struct ItemCopy<'a> {
    /// The library that has it.
    pub from: &'a [u8],
    /// Its name there.
    pub name: &'a str,
    /// The library to add it to, which may be the same. `None` for a new one.
    pub into: Option<&'a [u8]>,
    /// Its name in that library.
    pub new_name: &'a str,
}

/// Copies a symbol as it is in its library, with what this crate does not read, as [`SymbolLibrary::copy`] does. A
/// symbol of the new name is replaced when `replace` is set.
///
/// # Errors
/// When a file is not a symbol library, and as [`SymbolLibrary::copy`].
pub fn copy_symbol(copy: &ItemCopy<'_>, replace: bool) -> Result<Changed<SchSymbol>, LibraryError> {
    let from = SymbolLibrary::open(copy.from)?;
    let mut into = match copy.into {
        Some(library) => SymbolLibrary::open(library)?,
        None => SymbolLibrary::new(&SymbolLibraryOptions::default()),
    };
    let diagnostics = into.copy(&from, copy.name, copy.new_name, replace)?;
    into.with(write::clean(copy.new_name).trim(), diagnostics)
}

/// Copies a footprint as it is in its library, with what this crate does not read, as [`FootprintLibrary::copy`]
/// does. A footprint of the new name is replaced when `replace` is set.
///
/// # Errors
/// When a file is not a footprint library, and as [`FootprintLibrary::copy`].
///
/// # Examples
///
/// ```
/// use altium_tools::library::{ItemCopy, copy_footprint};
///
/// let library = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let copy = ItemCopy {
///     from: &library,
///     name: "SQFP50P800X800X300_HS-33T300X300",
///     into: None,
///     new_name: "SQFP",
/// };
/// let copied = copy_footprint(&copy, false)?;
/// assert_eq!(copied.item.vias.len(), 9);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn copy_footprint(copy: &ItemCopy<'_>, replace: bool) -> Result<Changed<Board>, LibraryError> {
    let from = FootprintLibrary::open(copy.from)?;
    let mut into = match copy.into {
        Some(library) => FootprintLibrary::open(library)?,
        None => FootprintLibrary::new(&LibraryOptions::default()),
    };
    let diagnostics = into.copy(&from, copy.name, copy.new_name, replace)?;
    into.with(write::clean(copy.new_name).trim(), diagnostics)
}

/// Changes the symbol `name` of the `.SchLib` library `library` as [`SymbolLibrary::update`] does, and gives it
/// back.
///
/// # Errors
/// When `library` is not a symbol library, and as [`SymbolLibrary::update`].
pub fn update_symbol(
    library: &[u8],
    name: &str,
    after: &SchSymbol,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let mut library = SymbolLibrary::open(library)?;
    let (name, diagnostics) = library.change(name, after)?;
    library.with(&name, diagnostics)
}

/// Changes the footprint `name` of the `.PcbLib` library `library` as [`FootprintLibrary::update`] does, and
/// gives it back.
///
/// # Errors
/// When `library` is not a footprint library, and as [`FootprintLibrary::update`].
pub fn update_footprint(
    library: &[u8],
    name: &str,
    after: &Board,
) -> Result<Changed<Board>, LibraryError> {
    let mut library = FootprintLibrary::open(library)?;
    let (name, diagnostics) = library.change(name, after)?;
    library.with(&name, diagnostics)
}

/// Removes the symbol `name` from the `.SchLib` library `library`.
///
/// # Errors
/// When `library` is not a symbol library or has no such symbol.
pub fn remove_symbol(library: &[u8], name: &str) -> Result<Vec<u8>, LibraryError> {
    let mut library = SymbolLibrary::open(library)?;
    library.remove(name)?;
    Ok(library.finish())
}

/// Removes the footprint `name` from the `.PcbLib` library `library`, with the 3D models only it
/// used.
///
/// # Errors
/// When `library` is not a footprint library or has no such footprint.
pub fn remove_footprint(library: &[u8], name: &str) -> Result<Vec<u8>, LibraryError> {
    let mut library = FootprintLibrary::open(library)?;
    library.remove(name)?;
    Ok(library.finish())
}
