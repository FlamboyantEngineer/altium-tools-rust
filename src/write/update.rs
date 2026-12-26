//! Adds one footprint or symbol to a library that exists. Everything else in the library is
//! copied byte for byte, including streams this crate does not read.

use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use super::edit::{Damage, FOOTPRINTS, Raw, SYMBOLS, primitives};
use super::{
    MECHANICAL, PCBLIB_ENTRIES, Parts, ROLES, Roles, SCHLIB_ENTRIES, Written, block, draws_on,
    footprint_name, pascal, place, schlib,
};
use crate::binary::Cursor;
use crate::compound::Compound;
use crate::compound_writer::{StorageNames, Writer, name_key, same_name};
use crate::props::{Props, raw_records};
use std::collections::HashSet;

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

/// Opens the library `bytes` for changing. A damaged one is refused, since what is lost would be
/// saved as if it had never been there: a container that cannot be read whole, and an item (not
/// one of the entries in `reserved`) whose records are `cut` short.
pub(super) fn open(
    bytes: &[u8],
    what: &'static str,
    reserved: &[&str],
    cut: fn(&Writer, &str) -> bool,
) -> Result<Writer, UpdateError> {
    let writer = Compound::open(bytes).ok().and_then(|cf| cf.to_writer());
    let whole = writer.filter(|w| {
        let mut items = w
            .root_names()
            .filter(|n| !reserved.iter().any(|r| same_name(r, n)));
        !items.any(|n| cut(w, n))
    });
    whole.ok_or(UpdateError::NotLibrary(what))
}

/// Opens a `.SchLib` library for changing.
pub(super) fn open_symbols(bytes: &[u8]) -> Result<Writer, UpdateError> {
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
    open(bytes, SYMBOLS, &SCHLIB_ENTRIES, cut)
}

/// Opens a `.PcbLib` library for changing.
pub(super) fn open_footprints(bytes: &[u8]) -> Result<Writer, UpdateError> {
    let cut = |w: &Writer, item: &str| {
        let stream = |name: &str| w.stream(&format!("{item}/{name}"));
        // The name is in the first record of the parameters.
        let nameless = |d: &[u8]| !d.is_empty() && blocks(d).is_empty();
        stream("Data").is_some_and(|d| matches!(primitives(d), Err(Damage::Cut)))
            || stream("Data").is_some() && stream("Parameters").is_some_and(nameless)
    };
    let mut library = open(bytes, FOOTPRINTS, &PCBLIB_ENTRIES, cut)?;
    // Older releases counted the Pascal length bytes too. Recognise only that exact
    // header, keeping the library id and leaving other versions and extensions alone.
    if let Some(old) = library.stream("FileHeader")
        && let Some((_, id)) = old.split_last_chunk::<8>()
        && id.iter().all(u8::is_ascii_uppercase)
        && old == super::pcb_header(id, 1)
    {
        library.set_stream("FileHeader", super::pcb_header(id, 0));
    }
    Ok(library)
}

/// The symbols of a library: each one's storage, and its name as the reader gives it.
pub(super) fn symbol_items(library: &Writer) -> impl Iterator<Item = (&str, String)> {
    library.root_names().filter_map(|storage| {
        let data = library.stream(&format!("{storage}/Data"))?;
        let (_, first) = raw_records(data).next()?;
        let first = Props::parse(first);
        let name = first.str("LIBREFERENCE");
        // One without a name in its record is called like its storage.
        let name = if name.is_empty() { storage } else { name };
        (first.int("RECORD") == Some(1)).then(|| (storage, name.to_owned()))
    })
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
    let mut streams = open_symbols(library)?;
    let header = streams
        .stream("FileHeader")
        .filter(|h| {
            h.windows(9).any(|w| w == b"Schematic") && h.windows(7).any(|w| w == b"Library")
        })
        .ok_or(UpdateError::NotLibrary(SYMBOLS))?
        .to_vec();
    let name = &super::clean(symbol_name(symbol));
    let mut old = None;
    for (storage, found) in symbol_items(&streams) {
        // Names that differ only in case can stand side by side; the exact one counts first.
        if found == *name || old.is_none() && same_name(&found, name) {
            old = Some(storage.to_owned());
            if found == *name {
                break;
            }
        }
    }
    let old = old.map(|storage| {
        let data = streams.stream(&format!("{storage}/Data"));
        let records = raw_records(data.unwrap_or_default()).count();
        (storage, records)
    });
    if old.is_some() && !replace {
        return Err(UpdateError::Exists(name.to_owned()));
    }
    let listed = blocks(&header).first().map(|b| Props::parse(b));
    let mut fonts = schlib::Fonts::read(&listed.unwrap_or_default());
    let component = schlib::Component::new(symbol, name, &mut fonts);
    let gained = component.records as i64 - old.as_ref().map_or(0, |(_, n)| *n as i64);
    let header = schlib::updated_header(&header, symbol, name, name, gained, Some(&fonts))
        .ok_or(UpdateError::NotLibrary(SYMBOLS))?;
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
    let bad = || UpdateError::NotLibrary(FOOTPRINTS);
    let mut streams = open_footprints(library)?;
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
    // The lists can have the name for another footprint, whose own they cannot spell.
    let others = footprints(&streams);
    let is_listed =
        |data: &[u8]| is_listed(data, &name) && !others.iter().any(|o| same_name(&o.listed, &name));
    if !replace && (old.is_some() || is_listed(&data)) {
        return Err(UpdateError::Exists(name));
    }
    let own = old.as_ref().map(|(storage, _)| storage.as_str());
    let roles = give_roles(&mut data, footprint, &streams, own);
    let setup = blocks(&data).first().map_or(0, |b| b.len() + 4);
    streams.set_stream("Library/Data", data.clone());
    let (storage, listed) = match old {
        Some(old) => old,
        // Listed, but its storage is missing.
        None if is_listed(&data) => return Err(bad()),
        None => {
            let list = blocks(data.get(setup + 4..).unwrap_or_default());
            let list: HashSet<String> = list.into_iter().map(pascal_text).collect();
            let mut names = new_names(&streams, &PCBLIB_ENTRIES);
            let (storage, listed) = place(&name, &mut names, |n| list.contains(n));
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

    let mut parts = Parts::new(footprint, &name, (storage, listed), 0, roles);
    models(&mut streams, &mut parts)?;
    contents_list(&mut streams, &parts);
    streams.clear_storage(&parts.storage);
    parts.store(&mut streams);
    Ok(Written {
        bytes: streams.finish(),
        diagnostics: parts.diagnostics,
    })
}

/// The mechanical layers a library has for assembly and courtyard drawings, by the setup record
/// at the start of its `Library/Data`. A role that `footprint` needs and no layer has goes to the
/// layer that has it in a new library, unless a footprint other than the one in storage `own`
/// draws there.
pub(super) fn give_roles(
    data: &mut Vec<u8>,
    footprint: &Board,
    library: &Writer,
    own: Option<&str>,
) -> Roles {
    let mut roles = Roles::default();
    let Some(setup) = blocks(data).first().map(|b| b.to_vec()) else {
        return roles;
    };
    let props = Props::parse(&setup);
    let mut layers = Vec::new();
    for (key, _) in props.iter() {
        let row = key.strip_prefix("V9_CACHE_LAYER");
        let Some(row) = row.and_then(|k| k.strip_suffix("_LAYERID")) else {
            continue;
        };
        let id = props
            .int(key)
            .unwrap_or(0)
            .saturating_sub(MECHANICAL.into());
        if let Some(n) = u8::try_from(id).ok().filter(|n| (1..=16).contains(n))
            && let Ok(row) = row.parse::<usize>()
        {
            layers.push((n, format!("V9_CACHE_LAYER{row}_")));
        }
    }
    layers.sort();
    let kind = |row: &str| props.str(&format!("{row}MECHKIND"));
    let mut record = Raw::new(0, setup.clone());
    for (i, (layer, n, role, name)) in ROLES.into_iter().enumerate() {
        roles.0[i] = layers
            .iter()
            .find(|(_, row)| kind(row) == role)
            .map(|(n, _)| *n);
        let free = |row: &str| kind(row).is_empty() && !draws_byte(library, own, 56 + n);
        if roles.0[i].is_none()
            && draws_on(footprint, layer)
            && !draws_on(footprint, ecad_model::layer::Layer::Mechanical(n))
            && let Some((_, row)) = layers.iter().find(|(m, _)| *m == n)
            && free(row)
        {
            let plain = format!("Mechanical {n}");
            for key in [format!("{row}NAME"), format!("LAYER{}NAME", 56 + n)] {
                if props.str(&key) == plain {
                    record.set(&key, Some(name));
                }
            }
            record.set(&format!("{row}MECHKIND"), Some(role));
            record.set(&format!("{row}MECHENABLED"), Some("TRUE"));
            roles.0[i] = Some(n);
        }
    }
    if record.body != setup && Props::parse(&record.body).len() >= props.len() {
        let rest = data.split_off(4 + setup.len());
        data.clear();
        block(data, &record.body);
        data.extend(rest);
    }
    roles
}

/// Whether a footprint of `library` other than the one in storage `own` has something but 3D
/// bodies on the layer with this byte. One that cannot be told counts.
fn draws_byte(library: &Writer, own: Option<&str>, layer: u8) -> bool {
    library.root_names().any(|n| {
        if own == Some(n) || PCBLIB_ENTRIES.iter().any(|e| same_name(e, n)) {
            return false;
        }
        let Some(data) = library.stream(&format!("{n}/Data")) else {
            return false;
        };
        primitives(data).map_or(true, |(_, items)| {
            items.iter().any(|p| {
                let shape = if p.kind == super::kind::PAD { 4 } else { 0 };
                p.kind != super::kind::BODY && p.blocks[shape].first() == Some(&layer)
            })
        })
    })
}

/// A footprint of a library.
struct InLibrary {
    storage: String,
    /// What the library's lists call it.
    listed: String,
    /// Its name, as the reader gives it.
    name: String,
}

/// The footprints of a library.
fn footprints(library: &Writer) -> Vec<InLibrary> {
    let keys = crate::pcb::section_names(library.stream("SectionKeys").unwrap_or_default());
    let mut out = Vec::new();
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
        let name = crate::pcb::unicode_value(&record, "PATTERN").filter(|n| !n.is_empty());
        let listed = record
            .get("PATTERN")
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| keys.get(&name_key(&storage)).cloned())
            .unwrap_or_else(|| storage.clone());
        let name = name.unwrap_or_else(|| listed.clone());
        out.push(InLibrary {
            storage,
            listed,
            name,
        });
    }
    out
}

/// The storage of the footprint `name` and what the library's lists call it. Names that differ
/// only in case can stand side by side, so the exact one counts first.
pub(super) fn find_footprint(library: &Writer, name: &str) -> Option<(String, String)> {
    let mut items = footprints(library);
    let tests: [&dyn Fn(&InLibrary) -> bool; 2] =
        [&|f| f.name == name, &|f| same_name(&f.name, name)];
    let at = tests.iter().find_map(|t| items.iter().position(t))?;
    let found = items.swap_remove(at);
    Some((found.storage, found.listed))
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

/// Change only the generated GUID field. A pad number can contain even the entire
/// field, so search from the end: Parts writes the model bodies after all pads.
/// Model names cannot contain field separators.
fn replace_model_id(data: &mut [u8], key: &str, from: &str, to: &str) -> Result<(), UpdateError> {
    let field = format!("|{key}={from}|");
    let at = data
        .windows(field.len())
        .rposition(|w| w == field.as_bytes())
        .ok_or(UpdateError::NotLibrary(FOOTPRINTS))?;
    let start = at + key.len() + 2;
    data[start..start + from.len()].copy_from_slice(to.as_bytes());
    Ok(())
}

/// Adds the new footprint's models to the library's store, without those only the footprint it
/// replaces used. Models are numbered, so the store is written again.
pub(super) fn models(library: &mut Writer, parts: &mut Parts) -> Result<(), UpdateError> {
    const STORE: &str = "Library/Models";
    const HEADER: &str = "Library/Models/Header";
    let list = format!("{STORE}/Data");
    let table = library.stream(&list).unwrap_or_default();
    let rows = blocks(table);
    let mut kept: Vec<(Vec<u8>, Vec<u8>)> = rows
        .iter()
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
        return Ok(());
    }
    // A rebuild would lose a truncated record or renumber a model across a missing payload.
    let size = rows.iter().map(|row| row.len() + 4).sum::<usize>();
    let count = (before as u32).to_le_bytes();
    if size != table.len()
        || before != rows.len()
        || library.stream(STORE).is_some()
        || library.is_storage(HEADER)
        || library.is_storage(&list)
        || library.stream(HEADER).is_some_and(|header| header != count)
    {
        return Err(UpdateError::NotLibrary(FOOTPRINTS));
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
            replace_model_id(record, "ID", &id, &fresh)?;
            replace_model_id(&mut parts.data, "MODELID", &id, &fresh)?;
        }
    }
    for model in std::mem::take(&mut parts.models) {
        if !kept.iter().any(|(r, _)| *r == model.0) {
            kept.push(model);
        }
    }
    // Only the numbered payloads belong to this table. Preserve other streams, and
    // never overwrite a numbered stream that the old index did not account for.
    let path = |i| format!("{STORE}/{i}");
    if (before..kept.len())
        .any(|i| library.stream(&path(i)).is_some() || library.is_storage(&path(i)))
    {
        return Err(UpdateError::NotLibrary(FOOTPRINTS));
    }
    for i in kept.len()..before {
        library.remove(&path(i));
    }
    let count = (kept.len() as u32).to_le_bytes().to_vec();
    library.set_stream(HEADER, count);
    let mut records = Vec::new();
    for (i, (record, data)) in kept.into_iter().enumerate() {
        block(&mut records, &record);
        library.set_stream(&path(i), data);
    }
    library.set_stream(&list, records);
    Ok(())
}
