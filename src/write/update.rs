//! Adds one footprint or symbol to a library that exists. Everything else in the library is
//! copied byte for byte, including streams this crate does not read.

use std::collections::HashSet;

use ecad_model::Diagnostic;
use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use super::edit::{Raw, primitive_data, primitives, set_symbol_keys};
use super::store::{self, FootprintLibrary, Stored, SymbolLibrary};
use super::{
    Layers, MECHANICAL, Model, PCBLIB_ENTRIES, Parts, ROLES, SCHLIB_ENTRIES, block, draws_on,
    footprint_name, pascal, place, schlib,
};
use crate::binary::Cursor;
use crate::compound_writer::{StorageNames, Writer, same_name};
use crate::library::{FOOTPRINTS, LibraryError, SYMBOLS};
use crate::props::{Props, raw_records, to_windows_1252};

/// The name `symbol` has in a library: its `lib_id` without a library prefix such as KiCad's
/// `Device:`. A symbol read from an Altium file, known by its `Designator` field, keeps the
/// whole name, since a colon is part of it there.
pub fn symbol_name(symbol: &SchSymbol) -> &str {
    schlib::symbol_name(symbol)
}

/// Storage names for a new item of `library`.
fn new_names(library: &Writer, reserved: &[&'static str]) -> StorageNames {
    StorageNames::new(library.root_names().chain(reserved.iter().copied()))
}

/// Unlike the document reader, the writer must distinguish cut blocks from complete ones.
pub(super) fn take_block<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, rest) = data.split_first_chunk::<4>()?;
    let (body, rest) = rest.split_at_checked(u32::from_le_bytes(*len) as usize)?;
    *data = rest;
    Some(body)
}

/// Complete `u32`-prefixed blocks, stopping at the first incomplete one.
pub(super) fn blocks(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || take_block(&mut data))
}

/// Appends an item of `per` blocks to the list at `at`: a `u32` count and the items' blocks.
/// What follows the list stays behind it. `None` when the list is damaged.
fn append(data: &mut Vec<u8>, at: usize, per: usize, item: &[&[u8]]) -> Option<()> {
    let (count, mut list) = data.get(at..)?.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count);
    for _ in 0..(count as usize).checked_mul(per)? {
        take_block(&mut list)?;
    }
    let end = data.len() - list.len();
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

impl SymbolLibrary {
    /// Adds `symbol`. A symbol of the same name is replaced when `replace` is set. Gives back what was left out or
    /// changed, as in [`super::Written::diagnostics`].
    ///
    /// # Errors
    /// When the name is taken and `replace` is not set.
    pub fn put(
        &mut self,
        symbol: &SchSymbol,
        replace: bool,
    ) -> Result<Vec<Diagnostic>, LibraryError> {
        let bad = || LibraryError::WrongFile { expected: SYMBOLS };
        let name = super::clean(symbol_name(symbol));
        if let Some(options) = self.new.take() {
            let (file, diagnostics) = schlib::schlib_file(std::slice::from_ref(symbol), &options);
            self.file = file;
            self.items = store::symbols(&self.file);
            return Ok(diagnostics);
        }
        let old = self.items.find(&name).cloned();
        if old.is_some() && !replace {
            return Err(LibraryError::Exists(name));
        }
        // Nothing changes before all of it is known to succeed.
        let header = self
            .file
            .stream("FileHeader")
            .filter(|h| {
                h.windows(9).any(|w| w == b"Schematic") && h.windows(7).any(|w| w == b"Library")
            })
            .ok_or_else(bad)?;
        let mut fonts = self.known_fonts(header);
        let component = schlib::Component::new(symbol, &name, &mut fonts);
        let records = old.as_ref().map_or(0, |old| self.records(&old.storage));
        let gained = component.records as i64 - records;
        let entry = schlib::Entry::of(symbol, &name);
        let header =
            schlib::updated_header(header, &entry, &name, gained, Some(&fonts)).ok_or_else(bad)?;
        self.file.set_stream("FileHeader", header);
        self.fonts = Some(fonts.written());
        let storage = if let Some(old) = old {
            self.file.clear_storage(&old.storage);
            old.storage
        } else {
            self.storage_for(&name)
        };
        self.file
            .set_stream(&format!("{storage}/Data"), component.data);
        for (stream, data) in component.side {
            self.file.set_stream(&format!("{storage}/{stream}"), data);
        }
        self.items.set(&storage.clone(), Stored::new(storage, name));
        Ok(component.diagnostics)
    }

    /// The fonts that `header` lists.
    pub(super) fn known_fonts(&self, header: &[u8]) -> schlib::Fonts {
        self.fonts.clone().unwrap_or_else(|| {
            let listed = blocks(header).next().map(Props::parse);
            schlib::Fonts::read(&listed.unwrap_or_default())
        })
    }

    /// How many records the symbol in `storage` has.
    pub(super) fn records(&self, storage: &str) -> i64 {
        let data = self.file.stream(&format!("{storage}/Data"));
        raw_records(data.unwrap_or_default()).count() as i64
    }

    /// The storage for a new symbol. One that is not called like the symbol is listed.
    pub(super) fn storage_for(&mut self, name: &str) -> String {
        // Most names are free, which one look tells.
        let own = StorageNames::new(SCHLIB_ENTRIES).give(name);
        let storage = if self.file.has(&own) {
            new_names(&self.file, &SCHLIB_ENTRIES).give(name)
        } else {
            own
        };
        if storage != *name {
            set_symbol_keys(&mut self.file, name, Some((name, &storage)));
        }
        storage
    }
}

/// Where a new footprint goes in the lists of a library.
pub(super) struct Slot {
    pub(super) storage: String,
    pub(super) listed: String,
    /// `Library/Data` and `SectionKeys` as they will be; the latter only when it changes.
    data: Vec<u8>,
    keys: Option<Vec<u8>>,
}

impl FootprintLibrary {
    /// Adds `footprint`, a board as [`super::pcblib`] takes. A footprint of the same name is replaced when `replace`
    /// is set, with the 3D models only it used. Gives back what was left out or changed, as in
    /// [`super::Written::diagnostics`].
    ///
    /// # Errors
    /// When the name is taken and `replace` is not set, or the library's lists are damaged.
    pub fn put(
        &mut self,
        footprint: &Board,
        replace: bool,
    ) -> Result<Vec<Diagnostic>, LibraryError> {
        if let Some(options) = &self.new {
            let (file, diagnostics) = super::pcblib_file(std::slice::from_ref(footprint), options);
            self.file = file;
            self.items = store::footprints(&self.file);
            self.new = None;
            return Ok(diagnostics);
        }
        let name = footprint_name(footprint, 0);
        let old = self.items.find(&name).cloned();
        let own = old.as_ref().map(|old| old.storage.as_str());
        let data = self.file.stream("Library/Data").ok_or_else(bad)?;
        let mut data = data.to_vec();
        let roles = give_roles(&mut data, footprint, &self.file, own);
        let slot = self.slot(&name, old, data, replace)?;
        let own = (slot.storage.clone(), slot.listed.clone());
        let mut parts = Parts::new(footprint, &name, own, 0, roles);
        // The last thing that can fail.
        models(
            &mut self.file,
            &parts.storage,
            &mut parts.models,
            &mut parts.data,
        )?;
        self.take(slot, name);
        contents_list(&mut self.file, &parts.listed, &parts.contents);
        self.file.clear_storage(&parts.storage);
        parts.store(&mut self.file);
        Ok(parts.diagnostics)
    }

    /// The place for the footprint `name`: that of the `old` one of this name, or a new one. `data` is the
    /// library's `Library/Data`.
    pub(super) fn slot(
        &self,
        name: &str,
        old: Option<Stored>,
        mut data: Vec<u8>,
        replace: bool,
    ) -> Result<Slot, LibraryError> {
        let setup = blocks(&data).next().map_or(0, |b| b.len() + 4);
        let list = blocks(data.get(setup + 4..).unwrap_or_default());
        let list: HashSet<String> = list.map(pascal_text).collect();
        // The lists can have the name for another footprint, whose own they cannot spell.
        let is_listed = list.iter().any(|listed| same_name(listed, name))
            && !self.items.iter().any(|item| same_name(&item.listed, name));
        if !replace && (old.is_some() || is_listed) {
            return Err(LibraryError::Exists(name.to_owned()));
        }
        if let Some(old) = old {
            return Ok(Slot {
                storage: old.storage,
                listed: old.listed,
                data,
                keys: None,
            });
        }
        // Listed, but its storage is missing.
        if is_listed {
            return Err(bad());
        }
        let mut names = new_names(&self.file, &PCBLIB_ENTRIES);
        let (storage, listed) = place(name, &mut names, |n| list.contains(n));
        // Names that are not their storage's are listed with it. The other pairs stay as
        // they are, in bytes.
        let mut keys = None;
        if storage != listed {
            let stored = self.file.stream("SectionKeys");
            let mut pairs = stored.map_or_else(|| vec![0; 4], <[u8]>::to_vec);
            append(&mut pairs, 0, 2, &[&pascal(&listed), &pascal(&storage)]).ok_or_else(bad)?;
            keys = Some(pairs);
        }
        append(&mut data, setup, 1, &[&pascal(&listed)]).ok_or_else(bad)?;
        Ok(Slot {
            storage,
            listed,
            data,
            keys,
        })
    }

    /// Lists the footprint `name` in its place.
    pub(super) fn take(&mut self, slot: Slot, name: String) {
        self.file.set_stream("Library/Data", slot.data);
        if let Some(keys) = slot.keys {
            self.file.set_stream("SectionKeys", keys);
        }
        let item = Stored {
            storage: slot.storage.clone(),
            listed: slot.listed,
            name,
        };
        self.items.set(&slot.storage, item);
    }
}

fn bad() -> LibraryError {
    LibraryError::WrongFile {
        expected: FOOTPRINTS,
    }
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
) -> Layers {
    let mut out = Layers::default();
    let Some(setup) = blocks(data).next().map(<[u8]>::to_vec) else {
        return out;
    };
    let props = Props::parse(&setup);
    out.inner = crate::pcb::library_mid_layers(&props);
    let layers = mechanical_rows(&props);
    let kind = |row: &str| props.str(&format!("{row}MECHKIND"));
    let mut record = Raw::new(0, setup.clone());
    for (i, (layer, n, role, name)) in ROLES.into_iter().enumerate() {
        out.roles[i] = layers
            .iter()
            .find(|(_, row)| kind(row) == role)
            .map(|(n, _)| *n);
        let free = |row: &str| kind(row).is_empty() && !draws_byte(library, own, 56 + n);
        if out.roles[i].is_none()
            && draws_on(footprint, layer)
            && !draws_on(footprint, ecad_model::layer::Layer::Mechanical(n))
            && let Some((_, row)) = layers.iter().find(|(m, _)| *m == n)
            && free(row)
        {
            give_layer(&mut record, &props, (n, row), name, role);
            out.roles[i] = Some(n);
        }
    }
    if record.body != setup && Props::parse(&record.body).len() >= props.len() {
        set_setup(data, &setup, &record.body);
    }
    out
}

/// Puts another setup record in the place of the one at the start of `data`.
pub(super) fn set_setup(data: &mut Vec<u8>, old: &[u8], new: &[u8]) {
    let rest = data.split_off(4 + old.len());
    data.clear();
    block(data, new);
    data.extend(rest);
}

/// The mechanical layers 1 to 16 of a setup record, each with the start of its keys.
pub(super) fn mechanical_rows(props: &Props) -> Vec<(u8, String)> {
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
    layers
}

/// Gives the plain mechanical layer `n` a name and a kind.
pub(super) fn give_layer(
    record: &mut Raw,
    props: &Props,
    (n, row): (u8, &str),
    name: &str,
    kind: &str,
) {
    for key in [format!("{row}NAME"), format!("LAYER{}NAME", 56 + n)] {
        if props.str(&key) == format!("Mechanical {n}") {
            record.set(&key, Some(name));
        }
    }
    if !kind.is_empty() {
        record.set(&format!("{row}MECHKIND"), Some(kind));
    }
    record.set(&format!("{row}MECHENABLED"), Some("TRUE"));
}

/// Whether a footprint of `library` other than the one in storage `own` has something but 3D
/// bodies on the layer with this byte. One that cannot be told counts.
pub(super) fn draws_byte(library: &Writer, own: Option<&str>, layer: u8) -> bool {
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

/// Brings the footprint's line of the library's table of contents up to date. The list is text
/// that ends in a NUL.
pub(super) fn contents_list(library: &mut Writer, listed: &str, line: &[u8]) {
    const PATH: &str = "Library/ComponentParamsTOC/Data";
    // Libraries of older Altium versions have no table of contents.
    let Some(old) = library.stream(PATH) else {
        return;
    };
    let text = blocks(old).next().unwrap_or_default();
    let tail = old.get(4 + text.len()..).unwrap_or_default().to_vec();
    let text: Vec<u8> = text.iter().copied().filter(|&b| b != 0).collect();
    let spelled = to_windows_1252(listed);
    let mut out = Vec::new();
    for line in text.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Only a line with these bytes can be the footprint's.
        let named = || Props::parse(&[b"|", line].concat());
        let own =
            line.windows(spelled.len()).any(|w| w == spelled) && named().str("NAME") == listed;
        if !line.is_empty() && !own {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(line);
    out.push(0);
    let mut data = Vec::new();
    block(&mut data, &out);
    data.extend(tail);
    library.set_stream(PATH, data);
}

/// The id in a model record, such as `{0B98D05C-…}`.
pub(super) fn model_id(record: &[u8]) -> String {
    Props::parse(&[b"|", record].concat()).str("ID").to_owned()
}

pub(super) fn contains(data: &[u8], text: &str) -> bool {
    !text.is_empty() && data.windows(text.len()).any(|w| w == text.as_bytes())
}

/// Changes the id of a model, in its record or in that of a body. No other field can hold this text, since no
/// value can have a bar.
fn replace_model_id(record: &mut [u8], key: &str, from: &str, to: &str) {
    let field = format!("|{key}={from}|");
    for at in 0..record.len().saturating_sub(field.len() - 1) {
        if record[at..].starts_with(field.as_bytes()) {
            let start = at + key.len() + 2;
            record[start..start + from.len()].copy_from_slice(to.as_bytes());
        }
    }
}

/// Changes the id of a model in the bodies that show it. A pad number can contain even the entire field, so only
/// the bodies are looked at.
fn replace_in_bodies(data: &mut Vec<u8>, from: &str, to: &str) -> Result<(), LibraryError> {
    let (name, mut records) = primitives(data).map_err(|_| bad())?;
    for body in records.iter_mut().filter(|r| r.kind == super::kind::BODY) {
        for block in &mut body.blocks {
            replace_model_id(block, "MODELID", from, to);
        }
    }
    *data = primitive_data(&name, &records);
    Ok(())
}

/// Adds the models `new` of the footprint in `storage`, whose records will be `data`, to the library's store, without
/// those only the footprint it replaces used. Models are numbered, so the store is written again.
pub(super) fn models(
    library: &mut Writer,
    storage: &str,
    new: &mut Vec<Model>,
    data: &mut Vec<u8>,
) -> Result<(), LibraryError> {
    const STORE: &str = "Library/Models";
    const HEADER: &str = "Library/Models/Header";
    let list = format!("{STORE}/Data");
    let table = library.stream(&list).unwrap_or_default();
    let rows: Vec<_> = blocks(table).collect();
    let mut kept: Vec<Model> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, record)| {
            let data = library.shared(&format!("{STORE}/{i}"))?;
            Some((record.to_vec(), data))
        })
        .collect();
    let before = kept.len();
    if let Some(replaced) = library.stream(&format!("{storage}/Data")) {
        let used_by_others = |id: &str| {
            library.root_names().any(|n| {
                !same_name(n, storage)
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
    if new.is_empty() && kept.len() == before {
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
        return Err(bad());
    }
    // The new footprint's ids come from its name; a copy of an earlier footprint of that name
    // may still use them for its own model, and then the new one needs another id.
    for (record, payload) in &mut *new {
        let id = model_id(record);
        let mut fresh = id.clone();
        while kept
            .iter()
            .any(|(r, d)| model_id(r) == fresh && (r != record || d != payload))
        {
            fresh = super::guid(&fresh);
        }
        if fresh != id {
            // The first field of a record has no bar before it.
            let mut whole = [b"|", &record[..]].concat();
            replace_model_id(&mut whole, "ID", &id, &fresh);
            *record = whole.split_off(1);
            replace_in_bodies(data, &id, &fresh)?;
        }
    }
    for (record, payload) in std::mem::take(new) {
        if !kept.iter().any(|(r, _)| *r == record) {
            kept.push((record, payload));
        }
    }
    // Only the numbered payloads belong to this table. Preserve other streams, and
    // never overwrite a numbered stream that the old index did not account for.
    let path = |i| format!("{STORE}/{i}");
    if (before..kept.len())
        .any(|i| library.stream(&path(i)).is_some() || library.is_storage(&path(i)))
    {
        return Err(bad());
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
