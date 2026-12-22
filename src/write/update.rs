//! Adds one footprint or symbol to a library that exists. Everything else in the library is
//! copied byte for byte, including streams this crate does not read.

use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use super::{
    PCBLIB_ENTRIES, Parts, SCHLIB_ENTRIES, Written, block, footprint_name, pascal, place, schlib,
};
use crate::binary::Cursor;
use crate::compound::Compound;
use crate::compound_writer::{StorageNames, Writer, same_name};
use crate::props::Props;

/// Why nothing was added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The bytes are not a library of the expected kind, or a damaged one.
    NotLibrary(&'static str),
    /// The library already has an item of this name.
    Exists(String),
    /// The library has no item of this name.
    Missing(String),
    /// The change cannot be made without writing the item anew; holds the reason.
    Unsupported(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLibrary(what) => write!(f, "the file is not a readable {what}"),
            Self::Exists(name) => write!(f, "the library already has an item named {name}"),
            Self::Missing(name) => write!(f, "the library has no item named {name}"),
            Self::Unsupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for UpdateError {}

/// The name `symbol` has in a library: its `lib_id` without a library prefix such as KiCad's
/// `Device:`. A symbol read from an Altium file, known by its `Designator` field, keeps the
/// whole name, since a colon is part of it there.
pub fn symbol_name(symbol: &SchSymbol) -> &str {
    schlib::symbol_name(symbol)
}

/// Opens the library `bytes` for changing.
pub(super) fn open(bytes: &[u8], what: &'static str) -> Result<Writer, UpdateError> {
    Compound::open(bytes)
        .ok()
        .and_then(|cf| cf.to_writer())
        .ok_or(UpdateError::NotLibrary(what))
}

/// The names of every entry at the root of `library`.
pub(super) fn root_names(library: &Writer) -> Vec<String> {
    library.root_names().map(str::to_owned).collect()
}

/// Storage names for a new item of `library`.
fn new_names(library: &Writer, reserved: &[&'static str]) -> StorageNames {
    StorageNames::new(library.root_names().chain(reserved.iter().copied()))
}

/// Splits a run of `u32`-prefixed blocks.
pub(super) fn blocks(mut data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while let Some((len, rest)) = data.split_first_chunk::<4>() {
        let Some((body, rest)) = rest.split_at_checked(u32::from_le_bytes(*len) as usize) else {
            break;
        };
        out.push(body);
        data = rest;
    }
    out
}

/// Appends an item of `per` blocks to the list at `at`: a `u32` count and the items' blocks.
/// What follows the list stays behind it. `None` when the list is damaged.
fn append(data: &mut Vec<u8>, at: usize, per: usize, item: &[&[u8]]) -> Option<()> {
    let (count, list) = data.get(at..)?.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count);
    let listed = blocks(list);
    let listed = listed.get(..(count as usize).checked_mul(per)?)?;
    let end = at + 4 + listed.iter().map(|b| b.len() + 4).sum::<usize>();
    let more = count.checked_add(1)?;
    let mut entry = Vec::new();
    for text in item {
        block(&mut entry, text);
    }
    data.splice(end..end, entry);
    data.splice(at..at + 4, more.to_le_bytes());
    Some(())
}

/// The text of a Pascal string.
pub(super) fn pascal_text(b: &[u8]) -> String {
    Cursor::new(b).pascal_string()
}

/// Adds `symbol` to the `.SchLib` library `library`. A symbol of the same name is replaced when
/// `replace` is set.
///
/// # Errors
/// When `library` is not a symbol library, or the name is taken and `replace` is not set.
///
/// # Examples
///
/// ```
/// use altium_tools::write::{UpdateError, add_symbol};
///
/// let library = std::fs::read("tests/samples/simple.SchLib")?;
/// let mut symbol = altium_tools::read_schlib("", &library)?.symbols[0].clone();
/// assert!(matches!(add_symbol(&library, &symbol, false), Err(UpdateError::Exists(_))));
///
/// symbol.lib_id = "Another".into();
/// let written = add_symbol(&library, &symbol, false)?;
/// let changed = altium_tools::read_schlib("", &written.bytes)?;
/// assert!(changed.symbols.iter().any(|s| s.lib_id == "Another"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn add_symbol(
    library: &[u8],
    symbol: &SchSymbol,
    replace: bool,
) -> Result<Written, UpdateError> {
    const WHAT: &str = "Altium symbol library (.SchLib)";
    let mut streams = open(library, WHAT)?;
    let header = streams
        .stream("FileHeader")
        .filter(|h| {
            h.windows(9).any(|w| w == b"Schematic") && h.windows(7).any(|w| w == b"Library")
        })
        .ok_or(UpdateError::NotLibrary(WHAT))?
        .to_vec();
    let name = &super::clean(symbol_name(symbol));
    // A symbol is known by its component record; the storage name may be cut.
    let records = |data: &[u8]| crate::props::raw_records(data).count();
    let mut old = None;
    for storage in root_names(&streams) {
        let Some(data) = streams.stream(&format!("{storage}/Data")) else {
            continue;
        };
        let first = crate::props::raw_records(data).next();
        let first = first.map(|(_, r)| Props::parse(r)).unwrap_or_default();
        let found = first.str("LIBREFERENCE");
        // Names that differ only in case can stand side by side; the exact one counts first.
        if found == name || old.is_none() && same_name(found, name) {
            old = Some((storage, records(data)));
            if found == name {
                break;
            }
        }
    }
    if old.is_some() && !replace {
        return Err(UpdateError::Exists(name.to_owned()));
    }
    let listed = blocks(&header).first().map(|b| Props::parse(b));
    let mut fonts = schlib::Fonts::read(&listed.unwrap_or_default());
    let component = schlib::Component::new(symbol, name, &mut fonts);
    let gained = component.records as i64 - old.as_ref().map_or(0, |(_, n)| *n as i64);
    let header = schlib::updated_header(&header, symbol, name, name, gained, Some(&fonts))
        .ok_or(UpdateError::NotLibrary(WHAT))?;
    streams.set_stream("FileHeader", header);
    let storage = if let Some((storage, _)) = old {
        streams.clear_storage(&storage);
        storage
    } else {
        let storage = new_names(&streams, &SCHLIB_ENTRIES).give(name);
        if storage != *name {
            let mut keys: Vec<(String, String)> = Vec::new();
            if let Some(data) = streams.stream("SectionKeys") {
                let p = blocks(data).first().map(|b| Props::parse(b));
                let p = p.unwrap_or_default();
                // The count comes from the file; the record cannot list more than its keys.
                for i in 0..p.int("KEYCOUNT").unwrap_or(0).min(p.len() as i64) {
                    if let Some(name) = p.get(&format!("LIBREF{i}")) {
                        let storage = p.str(&format!("SECTIONKEY{i}"));
                        keys.push((name.to_owned(), storage.to_owned()));
                    }
                }
            }
            keys.push((name.to_owned(), storage.clone()));
            streams.set_stream("SectionKeys", schlib::section_keys(&keys));
        }
        storage
    };
    streams.set_stream(&format!("{storage}/Data"), component.data);
    for (stream, data) in component.side {
        streams.set_stream(&format!("{storage}/{stream}"), data);
    }
    Ok(Written {
        bytes: streams.finish(),
        diagnostics: component.diagnostics,
    })
}

/// Adds the footprint `footprint`, a board as [`super::pcblib`] takes, to the `.PcbLib`
/// library `library`. A footprint of the same name is replaced when `replace` is set, with the
/// 3D models only it used.
///
/// # Errors
/// When `library` is not a footprint library, or the name is taken and `replace` is not set.
///
/// # Examples
///
/// ```
/// use altium_tools::write::add_footprint;
///
/// let library = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let mut footprint = altium_tools::read_pcblib("", &library)?.footprints[0].clone();
/// footprint.components[0].footprint = "Another".into();
/// let written = add_footprint(&library, &footprint, false)?;
/// assert_eq!(altium_tools::read_pcblib("", &written.bytes)?.footprints.len(), 14);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn add_footprint(
    library: &[u8],
    footprint: &Board,
    replace: bool,
) -> Result<Written, UpdateError> {
    const WHAT: &str = "Altium footprint library (.PcbLib)";
    let bad = || UpdateError::NotLibrary(WHAT);
    let mut streams = open(library, WHAT)?;
    let name = footprint_name(footprint, 0);

    // Library/Data: the layer setup, then the footprint names.
    let mut data = streams.stream("Library/Data").ok_or_else(bad)?.to_vec();
    let setup = blocks(&data).first().map_or(0, |b| b.len() + 4);
    let is_listed = |data: &[u8], name: &str| {
        let list = data.get(setup + 4..).unwrap_or_default();
        blocks(list)
            .into_iter()
            .any(|b| same_name(&pascal_text(b), name))
    };
    let old = find_footprint(&streams, &name);
    if !replace && (old.is_some() || is_listed(&data, &name)) {
        return Err(UpdateError::Exists(name));
    }
    let (storage, listed) = match old {
        Some(old) => old,
        // Listed, but its storage is missing.
        None if is_listed(&data, &name) => return Err(bad()),
        None => {
            let (storage, listed) = place(&name, &mut new_names(&streams, &PCBLIB_ENTRIES));
            // Names that are not their storage's are listed with it. The other pairs stay as
            // they are, in bytes.
            if storage != listed {
                let mut keys = match streams.stream("SectionKeys") {
                    Some(keys) => keys.to_vec(),
                    None => vec![0; 4],
                };
                append(&mut keys, 0, 2, &[&pascal(&listed), &pascal(&storage)]).ok_or_else(bad)?;
                streams.set_stream("SectionKeys", keys);
            }
            append(&mut data, setup, 1, &[&pascal(&listed)]).ok_or_else(bad)?;
            streams.set_stream("Library/Data", data);
            (storage, listed)
        }
    };

    let mut parts = Parts::new(footprint, &name, (storage, listed), 0);
    models(&mut streams, &mut parts);
    contents_list(&mut streams, &parts);
    streams.clear_storage(&parts.storage);
    parts.store(&mut streams);
    Ok(Written {
        bytes: streams.finish(),
        diagnostics: parts.diagnostics,
    })
}

/// The storage of the footprint `name` and what the library's lists call it. Names that differ
/// only in case can stand side by side, so the exact one counts first.
pub(super) fn find_footprint(library: &Writer, name: &str) -> Option<(String, String)> {
    let keys: Vec<String> = library
        .stream("SectionKeys")
        .and_then(|d| d.get(4..))
        .map(|d| blocks(d).into_iter().map(pascal_text).collect())
        .unwrap_or_default();
    let long_name = |storage: &str| {
        let mut pairs = keys.as_chunks::<2>().0.iter();
        pairs.find_map(|[name, key]| same_name(key, storage).then(|| name.clone()))
    };
    let mut found = None;
    for storage in root_names(library) {
        // The footprint's own record has the full name, as the lists may not.
        if PCBLIB_ENTRIES.iter().any(|n| same_name(n, &storage))
            || library.stream(&format!("{storage}/Data")).is_none()
        {
            continue;
        }
        let record = library.stream(&format!("{storage}/Parameters"));
        let record = record.and_then(|d| blocks(d).first().copied());
        let record = record.map(Props::parse).unwrap_or_default();
        let listed = record.get("PATTERN").filter(|n| !n.is_empty());
        let listed = match listed {
            Some(listed) => listed.to_owned(),
            None => long_name(&storage).unwrap_or_else(|| storage.clone()),
        };
        let full = crate::pcb::unicode_value(&record, "PATTERN").filter(|n| !n.is_empty());
        let full = full.as_deref().unwrap_or(&listed);
        if full == name {
            return Some((storage, listed));
        }
        if found.is_none() && same_name(full, name) {
            found = Some((storage, listed));
        }
    }
    found
}

/// Brings the footprint's line of the library's table of contents up to date. The list is text
/// that ends in a NUL.
fn contents_list(library: &mut Writer, parts: &Parts) {
    const PATH: &str = "Library/ComponentParamsTOC/Data";
    // Libraries of older Altium versions have no table of contents.
    let Some(old) = library.stream(PATH) else {
        return;
    };
    let text = blocks(old).first().copied().unwrap_or_default();
    let tail = old.get(4 + text.len()..).unwrap_or_default().to_vec();
    let text: Vec<u8> = text.iter().copied().filter(|&b| b != 0).collect();
    let mut out = Vec::new();
    for line in text.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let named = Props::parse(&[b"|", line].concat());
        if !line.is_empty() && named.str("NAME") != parts.listed {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(&parts.contents);
    out.push(0);
    let mut data = Vec::new();
    block(&mut data, &out);
    data.extend(tail);
    library.set_stream(PATH, data);
}

/// The id in a model record, such as `{0B98D05C-…}`.
fn model_id(record: &[u8]) -> String {
    Props::parse(&[b"|", record].concat()).str("ID").to_owned()
}

fn contains(data: &[u8], text: &str) -> bool {
    !text.is_empty() && data.windows(text.len()).any(|w| w == text.as_bytes())
}

/// Replaces `from` by `to`, of the same length.
fn replace_all(data: &mut [u8], from: &[u8], to: &[u8]) {
    let mut at = 0;
    while let Some(i) = data[at..].windows(from.len()).position(|w| w == from) {
        data[at + i..at + i + from.len()].copy_from_slice(to);
        at += i + from.len();
    }
}

/// Adds the new footprint's models to the library's store, without those only the footprint it
/// replaces used. Models are numbered, so the store is written again.
pub(super) fn models(library: &mut Writer, parts: &mut Parts) {
    const STORE: &str = "Library/Models";
    let list = format!("{STORE}/Data");
    let mut kept: Vec<(Vec<u8>, Vec<u8>)> = blocks(library.stream(&list).unwrap_or_default())
        .into_iter()
        .enumerate()
        .filter_map(|(i, record)| {
            let data = library.stream(&format!("{STORE}/{i}"))?;
            Some((record.to_vec(), data.to_vec()))
        })
        .collect();
    let before = kept.len();
    if let Some(replaced) = library.stream(&format!("{}/Data", parts.storage)) {
        let used_by_others = |id: &str| {
            library.root_names().any(|n| {
                !same_name(n, &parts.storage)
                    && library
                        .stream(&format!("{n}/Data"))
                        .is_some_and(|d| !same_name(n, "Library") && contains(d, id))
            })
        };
        kept.retain(|(record, _)| {
            let id = model_id(record);
            !contains(replaced, &id) || used_by_others(&id)
        });
    }
    if parts.models.is_empty() && kept.len() == before {
        return;
    }
    // The new footprint's ids come from its name; a copy of an earlier footprint of that name
    // may still use them for its own model, and then the new one needs another id.
    for (record, data) in &mut parts.models {
        let id = model_id(record);
        let mut fresh = id.clone();
        while kept
            .iter()
            .any(|(r, d)| model_id(r) == fresh && (r != record || d != data))
        {
            fresh = super::guid(&fresh);
        }
        if fresh != id {
            replace_all(record, id.as_bytes(), fresh.as_bytes());
            replace_all(&mut parts.data, id.as_bytes(), fresh.as_bytes());
        }
    }
    for model in std::mem::take(&mut parts.models) {
        if !kept.iter().any(|(r, _)| *r == model.0) {
            kept.push(model);
        }
    }
    library.clear_storage(STORE);
    let count = (kept.len() as u32).to_le_bytes().to_vec();
    library.set_stream(&format!("{STORE}/Header"), count);
    let mut records = Vec::new();
    for (i, (record, data)) in kept.into_iter().enumerate() {
        block(&mut records, &record);
        library.set_stream(&format!("{STORE}/{i}"), data);
    }
    library.set_stream(&list, records);
}
