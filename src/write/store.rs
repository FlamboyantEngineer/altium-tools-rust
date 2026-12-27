//! Open libraries: what they hold, and what adding, changing and removing items needs of them.

use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use super::edit::{Damage, primitives};
use super::schlib::Fonts;
use super::update::{blocks, contains, model_id};
use super::{LibraryOptions, PCBLIB_ENTRIES, SCHLIB_ENTRIES, SymbolLibraryOptions};
use crate::compound::Compound;
use crate::compound_writer::{Writer, name_key, same_name};
use crate::library::{FOOTPRINTS, LibraryError, Read, SYMBOLS};
use crate::props::{Props, raw_records};
use crate::{pcb, sch};

/// An item of a library.
#[derive(Debug, Clone)]
pub(super) struct Stored {
    pub(super) storage: String,
    /// What the library's lists call it.
    pub(super) listed: String,
    /// Its name, as the reader gives it.
    pub(super) name: String,
}

impl Stored {
    /// A symbol, whose name is the same in the lists.
    pub(super) fn new(storage: String, name: String) -> Self {
        Self {
            storage,
            listed: name.clone(),
            name,
        }
    }
}

/// The items of a library, in the order in which the reader gives them.
#[derive(Debug, Clone, Default)]
pub(super) struct Items(Vec<Stored>);

impl Items {
    fn new(mut items: Vec<Stored>) -> Self {
        items.sort_by_cached_key(|item| name_key(&item.storage));
        Self(items)
    }

    /// The item called `name`. Names that differ only in case can stand side by side, so the exact one counts
    /// first.
    pub(super) fn find(&self, name: &str) -> Option<&Stored> {
        let exact = self.0.iter().find(|item| item.name == name);
        exact.or_else(|| self.0.iter().find(|item| same_name(&item.name, name)))
    }

    /// [`Items::find`], or the error that there is none.
    pub(super) fn get(&self, name: &str) -> Result<Stored, LibraryError> {
        let found = self.find(name).cloned();
        found.ok_or_else(|| LibraryError::Missing(name.to_owned()))
    }

    /// Puts `item` in the place of what `storage` held, or beside the others.
    pub(super) fn set(&mut self, storage: &str, item: Stored) {
        self.remove(storage);
        let key = name_key(&item.storage);
        let at = self
            .0
            .partition_point(|other| name_key(&other.storage) < key);
        self.0.insert(at, item);
    }

    pub(super) fn remove(&mut self, storage: &str) {
        self.0.retain(|item| item.storage != storage);
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Stored> {
        self.0.iter()
    }

    fn names(&self) -> Vec<String> {
        self.0.iter().map(|item| item.name.clone()).collect()
    }
}

/// A `.SchLib` library in memory, for more than one change: it is taken apart once, not for each item. A method
/// that fails leaves the library as it was. The functions of [`crate::library`] do the same with one item of a file.
///
/// # Examples
///
/// ```
/// use altium_tools::library::SymbolLibrary;
///
/// let bytes = std::fs::read("tests/samples/simple.SchLib")?;
/// let mut library = SymbolLibrary::open(&bytes)?;
/// let mut symbol = library.read("Multipart 1")?.item;
/// for n in 1..=3 {
///     symbol.lib_id = format!("Copy {n}");
///     library.put(&symbol, false)?;
/// }
/// library.remove("Multipart 1")?;
/// assert!(library.names().contains(&"Copy 3".to_owned()));
/// let bytes = library.finish();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct SymbolLibrary {
    pub(super) file: Writer,
    pub(super) items: Items,
    /// For a library that is new and still empty.
    pub(super) new: Option<SymbolLibraryOptions>,
    /// The fonts of the header, once a symbol needed them.
    pub(super) fonts: Option<Fonts>,
}

/// A `.PcbLib` library in memory, like [`SymbolLibrary`].
///
/// # Examples
///
/// ```
/// use altium_tools::library::FootprintLibrary;
/// use altium_tools::write::LibraryOptions;
///
/// let bytes = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let source = FootprintLibrary::open(&bytes)?;
/// let options = LibraryOptions { file_name: "some.PcbLib".into() };
/// let mut library = FootprintLibrary::new(&options);
/// for name in source.names() {
///     library.copy(&source, &name, &name, false)?;
/// }
/// assert_eq!(library.names(), source.names());
/// let bytes = library.finish();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct FootprintLibrary {
    pub(super) file: Writer,
    pub(super) items: Items,
    /// For a library that is new and still empty.
    pub(super) new: Option<LibraryOptions>,
}

impl std::fmt::Debug for SymbolLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SymbolLibrary").field(&self.items).finish()
    }
}

impl std::fmt::Debug for FootprintLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let items = &self.items;
        f.debug_tuple("FootprintLibrary").field(items).finish()
    }
}

/// Opens the library `bytes` for changing. A damaged one is refused, since what is lost would be
/// saved as if it had never been there: a container that cannot be read whole, and an item (not
/// one of the entries in `reserved`) whose records are `cut` short.
fn open(
    cf: &Compound<'_>,
    what: &'static str,
    reserved: &[&str],
    cut: fn(&Writer, &str) -> bool,
) -> Result<Writer, LibraryError> {
    let whole = cf.to_writer().filter(|w| {
        let mut items = w
            .root_names()
            .filter(|n| !reserved.iter().any(|r| same_name(r, n)));
        !items.any(|n| cut(w, n))
    });
    whole.ok_or(LibraryError::WrongFile { expected: what })
}

/// No storage: reading it only tells whether the file is a library of the kind.
const NONE: &str = "";

/// The symbol in `storage`, with the reader's report of it.
pub(crate) fn symbol_in(
    cf: &Compound<'_>,
    storage: &str,
) -> Result<Option<Read<SchSymbol>>, LibraryError> {
    let read = sch::read_symbols("", cf, Some(storage));
    let read = read.map_err(|_| LibraryError::WrongFile { expected: SYMBOLS })?;
    let diagnostics = read.diagnostics;
    let item = read.symbols.into_iter().next();
    Ok(item.map(|item| Read { item, diagnostics }))
}

/// The footprint in `storage`, with the reader's report of it.
pub(crate) fn footprint_in(
    cf: &Compound<'_>,
    storage: &str,
) -> Result<Option<Read<Board>>, LibraryError> {
    let read = pcb::read_footprints("", cf, Some(storage));
    let read = read.map_err(|_| LibraryError::WrongFile {
        expected: FOOTPRINTS,
    })?;
    let diagnostics = read.diagnostics;
    let item = read.footprints.into_iter().next();
    Ok(item.map(|item| Read { item, diagnostics }))
}

/// Fails when the file is not a symbol library.
pub(crate) fn expect_symbols(cf: &Compound<'_>) -> Result<(), LibraryError> {
    symbol_in(cf, NONE).map(drop)
}

/// Fails when the file is not a footprint library.
pub(crate) fn expect_footprints(cf: &Compound<'_>) -> Result<(), LibraryError> {
    footprint_in(cf, NONE).map(drop)
}

/// The symbols of a library.
pub(super) fn symbols(library: &Writer) -> Items {
    let named = |storage: &str| {
        let data = library.stream(&format!("{storage}/Data"))?;
        let (_, first) = raw_records(data).next()?;
        let first = Props::parse(first);
        let name = first.str("LIBREFERENCE");
        // One without a name in its record is called like its storage.
        let name = if name.is_empty() { storage } else { name };
        (first.int("RECORD") == Some(sch::rec::COMPONENT))
            .then(|| Stored::new(storage.to_owned(), name.to_owned()))
    };
    Items::new(library.root_names().filter_map(named).collect())
}

/// The footprints of a library.
pub(super) fn footprints(library: &Writer) -> Items {
    let keys = pcb::section_names(library.stream("SectionKeys").unwrap_or_default());
    let mut out = Vec::new();
    for storage in library.root_names() {
        // The footprint's own record has the full name, as the lists may not.
        if PCBLIB_ENTRIES.iter().any(|n| same_name(n, storage))
            || library.stream(&format!("{storage}/Data")).is_none()
        {
            continue;
        }
        let record = library.stream(&format!("{storage}/Parameters"));
        let record = record.and_then(|d| blocks(d).first().copied());
        let record = record.map(Props::parse).unwrap_or_default();
        let name = pcb::unicode_value(&record, "PATTERN").filter(|n| !n.is_empty());
        let listed = record
            .get("PATTERN")
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| keys.get(&name_key(storage)).cloned())
            .unwrap_or_else(|| storage.to_owned());
        let name = name.unwrap_or_else(|| listed.clone());
        out.push(Stored {
            storage: storage.to_owned(),
            listed,
            name,
        });
    }
    Items::new(out)
}

/// Reads one symbol of an open library.
pub(super) fn read_stored_symbol(
    file: &Writer,
    storage: &str,
) -> Result<Option<Read<SchSymbol>>, LibraryError> {
    let alone = file.part(&["FileHeader", "Storage", storage]).finish();
    let wrong = LibraryError::WrongFile { expected: SYMBOLS };
    symbol_in(&Compound::open(&alone).map_err(|_| wrong)?, storage)
}

/// Reads one footprint of an open library.
pub(super) fn read_stored_footprint(
    file: &Writer,
    storage: &str,
) -> Result<Option<Read<Board>>, LibraryError> {
    let alone = lone_footprint(file, storage);
    let wrong = LibraryError::WrongFile {
        expected: FOOTPRINTS,
    };
    footprint_in(&Compound::open(&alone).map_err(|_| wrong)?, storage)
}

/// The record that each of the graphics of the footprint in `storage` comes from, by its place in the
/// footprint's data.
pub(super) fn graphic_records(file: &Writer, storage: &str) -> Result<Vec<usize>, LibraryError> {
    let wrong = || LibraryError::WrongFile {
        expected: FOOTPRINTS,
    };
    let alone = lone_footprint(file, storage);
    let cf = Compound::open(&alone).map_err(|_| wrong())?;
    let read = pcb::footprints_and_records("", &cf, Some(storage)).map_err(|_| wrong())?;
    Ok(read.1)
}

/// A library file with this footprint and the 3D models it uses.
pub(super) fn lone_footprint(file: &Writer, storage: &str) -> Vec<u8> {
    let mut alone = file.part(&["Library", "SectionKeys", storage]);
    let own = file.stream(&format!("{storage}/Data")).unwrap_or_default();
    let table = file.stream("Library/Models/Data").unwrap_or_default();
    for (i, record) in blocks(table).into_iter().enumerate() {
        if !contains(own, &model_id(record)) {
            alone.remove(&format!("Library/Models/{i}"));
        }
    }
    alone.finish()
}

impl SymbolLibrary {
    /// A new library without symbols.
    pub fn new(options: &SymbolLibraryOptions) -> Self {
        let (file, _) = super::schlib::schlib_file(&[], options);
        Self {
            file,
            items: Items::default(),
            new: Some(options.clone()),
            fonts: None,
        }
    }

    /// Opens the `.SchLib` library `library`.
    ///
    /// # Errors
    /// When it is not a symbol library, or is damaged.
    pub fn open(library: &[u8]) -> Result<Self, LibraryError> {
        let wrong = LibraryError::WrongFile { expected: SYMBOLS };
        let cf = Compound::open(library).map_err(|_| wrong)?;
        expect_symbols(&cf)?;
        let cut = |w: &Writer, item: &str| {
            let mut data = w.stream(&format!("{item}/Data")).unwrap_or_default();
            while let Some((head, rest)) = data.split_first_chunk::<4>() {
                // The top byte is the record's kind.
                let len = u32::from_le_bytes(*head) & 0x00FF_FFFF;
                let Some(rest) = rest.get(len as usize..) else {
                    return true;
                };
                data = rest;
            }
            !data.is_empty()
        };
        let file = open(&cf, SYMBOLS, &SCHLIB_ENTRIES, cut)?;
        Ok(Self {
            items: symbols(&file),
            file,
            new: None,
            fonts: None,
        })
    }

    /// The names of the symbols, in the order of [`read_schlib`](crate::read_schlib).
    pub fn names(&self) -> Vec<String> {
        self.items.names()
    }

    /// Reads the symbol `name`, as [`read_symbol`](crate::library::read_symbol) does.
    ///
    /// # Errors
    /// When there is no such symbol.
    pub fn read(&self, name: &str) -> Result<Read<SchSymbol>, LibraryError> {
        let item = self.items.get(name)?;
        read_stored_symbol(&self.file, &item.storage)?.ok_or(LibraryError::Missing(item.name))
    }

    /// The library file.
    pub fn finish(self) -> Vec<u8> {
        self.file.finish()
    }
}

impl FootprintLibrary {
    /// A new library without footprints.
    pub fn new(options: &LibraryOptions) -> Self {
        let (file, _) = super::pcblib_file(&[], options);
        Self {
            file,
            items: Items::default(),
            new: Some(options.clone()),
        }
    }

    /// Opens the `.PcbLib` library `library`.
    ///
    /// # Errors
    /// When it is not a footprint library, or is damaged.
    pub fn open(library: &[u8]) -> Result<Self, LibraryError> {
        let wrong = LibraryError::WrongFile {
            expected: FOOTPRINTS,
        };
        let cf = Compound::open(library).map_err(|_| wrong)?;
        expect_footprints(&cf)?;
        let cut = |w: &Writer, item: &str| {
            let stream = |name: &str| w.stream(&format!("{item}/{name}"));
            // The name is in the first record of the parameters.
            let nameless = |d: &[u8]| !d.is_empty() && blocks(d).is_empty();
            stream("Data").is_some_and(|d| matches!(primitives(d), Err(Damage::Cut)))
                || stream("Data").is_some() && stream("Parameters").is_some_and(nameless)
        };
        let mut file = open(&cf, FOOTPRINTS, &PCBLIB_ENTRIES, cut)?;
        // Older releases counted the Pascal length bytes too. Recognise only that exact
        // header, keeping the library id and leaving other versions and extensions alone.
        if let Some(old) = file.stream("FileHeader")
            && let Some((_, id)) = old.split_last_chunk::<8>()
            && id.iter().all(u8::is_ascii_uppercase)
            && old == super::pcb_header(id, 1)
        {
            let header = super::pcb_header(id, 0);
            file.set_stream("FileHeader", header);
        }
        Ok(Self {
            items: footprints(&file),
            file,
            new: None,
        })
    }

    /// The names of the footprints, in the order of [`read_pcblib`](crate::read_pcblib).
    pub fn names(&self) -> Vec<String> {
        self.items.names()
    }

    /// Reads the footprint `name`, as [`read_footprint`](crate::library::read_footprint) does.
    ///
    /// # Errors
    /// When there is no such footprint.
    pub fn read(&self, name: &str) -> Result<Read<Board>, LibraryError> {
        let item = self.items.get(name)?;
        read_stored_footprint(&self.file, &item.storage)?.ok_or(LibraryError::Missing(item.name))
    }

    /// The library file.
    pub fn finish(self) -> Vec<u8> {
        self.file.finish()
    }
}
