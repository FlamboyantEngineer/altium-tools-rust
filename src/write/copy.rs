//! Copies items from one library to another as they are, with what this crate does not read. Only what names
//! something outside the item is changed: fonts, images, 3D models, layers and the item's own name.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::Diagnostic;

use super::edit::{Raw, joined, primitives, renumbered, set_parameters};
use super::loss::{self, Losses};
use super::schlib::{self, Fonts};
use super::store::{FootprintLibrary, Stored, SymbolLibrary};
use super::update::{
    blocks, contains, contents_list, draws_byte, give_layer, mechanical_rows, model_id, models,
    set_setup,
};
use super::{Model, block, clean, contents_line, kind, name_changed, pascal, unique_id};
use crate::compound_writer::Writer;
use crate::library::{FOOTPRINTS, LibraryError, SYMBOLS};
use crate::props::{Props, fold, raw_records};
use crate::sch::rec;

/// The name for a copy, and the report of what it cannot keep of the one asked for.
fn copied_name(name: &str) -> Result<(String, Vec<String>), LibraryError> {
    let clean = clean(name).trim().to_owned();
    if clean.is_empty() {
        return Err(LibraryError::NoName);
    }
    let changed = clean != name.trim();
    let changes = changed.then(|| super::SEPARATORS_IN_NAME.to_owned());
    Ok((clean, changes.into_iter().collect()))
}

/// The bytes of a pin's text settings with other font numbers: for its name and then for its number, a byte of
/// flags, a margin when bit 0 is set, and a font and a colour when bit 4 is.
fn with_fonts(settings: &[u8], number: &mut impl FnMut(usize) -> usize) -> Option<Vec<u8>> {
    let mut out = settings.to_vec();
    let mut at = 0;
    for _ in 0..2 {
        let flags = *settings.get(at)?;
        at += if flags & 1 != 0 { 5 } else { 1 };
        if flags & 0x10 != 0 {
            let bytes = out.get_mut(at..at + 2)?;
            let font = u16::from_le_bytes([bytes[0], bytes[1]]);
            let font = u16::try_from(number(font.into())).ok()?;
            bytes.copy_from_slice(&font.to_le_bytes());
            at += 6;
        }
    }
    Some(out)
}

/// The most bytes a pin's text settings inflate to, as the reader reads them.
const MAX_SETTINGS: usize = 64;

/// The name of an image in the `Storage` of a library, by which records find it.
fn image_name(entry: &[u8]) -> Option<String> {
    let (_, rest) = entry.split_first().filter(|(b, _)| **b == 0xD0)?;
    let name = super::update::pascal_text(rest);
    Some(fold(&name.replace('\\', "/")))
}

/// The `Storage` of `into` with the images of `from` that `names` tells. `None` when it needs none of them.
fn with_images(
    from: &Writer,
    into: &Writer,
    names: &BTreeSet<String>,
) -> Result<Option<Vec<u8>>, LibraryError> {
    let file = |name: &str| name.rsplit('/').next().unwrap_or(name).to_owned();
    let files: BTreeSet<String> = names.iter().map(|n| file(n)).collect();
    let stored = |library: &Writer| -> Vec<Raw> {
        let data = library.stream("Storage").unwrap_or_default();
        let entries = raw_records(data).map(|(kind, body)| Raw::new(kind, body.to_vec()));
        entries.collect()
    };
    let mut entries = stored(into);
    let count = entries.len();
    for entry in stored(from) {
        // A record can name an image by its path or by its file alone.
        let Some(name) = image_name(&entry.body).filter(|n| files.contains(&file(n))) else {
            continue;
        };
        let same = entries
            .iter()
            .find(|e| image_name(&e.body).as_deref() == Some(&name));
        match same {
            None => entries.push(entry),
            Some(there) if there.body == entry.body => {}
            Some(_) => {
                return Err(LibraryError::Unsupported(format!(
                    "the library has another image named {name}"
                )));
            }
        }
    }
    if entries.len() == count {
        return Ok(None);
    }
    if entries
        .first()
        .is_none_or(|e| image_name(&e.body).is_some())
    {
        entries.insert(0, Raw::new(0, b"|HEADER=Icon storage\0".to_vec()));
    }
    let images = entries.len() - 1;
    if let Some(header) = entries.first_mut() {
        header.set("Weight", Some(&images.to_string()));
    }
    Ok(Some(joined(&entries)))
}

impl SymbolLibrary {
    /// Copies the symbol `name` of the library `from` as it is, with what this crate does not read, and calls it
    /// `new_name`. A symbol of that name is replaced when `replace` is set. Its fonts and images come along.
    ///
    /// # Errors
    /// When there is no such symbol, the new name is empty, or it is taken and `replace` is not set; when this
    /// library has another image of the same name.
    pub fn copy(
        &mut self,
        from: &Self,
        name: &str,
        new_name: &str,
        replace: bool,
    ) -> Result<Vec<Diagnostic>, LibraryError> {
        let bad = || LibraryError::WrongFile { expected: SYMBOLS };
        let item = from.items.get(name)?;
        let (new_name, changes) = copied_name(new_name)?;
        let old = self.items.find(&new_name).cloned();
        if old.is_some() && !replace {
            return Err(LibraryError::Exists(new_name));
        }
        if let Some(mut options) = self.new.take() {
            if options.unique_id.is_empty() {
                options.unique_id = unique_id(&new_name);
            }
            self.file = Self::new(&options).file;
        }

        // The records, with the fonts of this library.
        let their_header = from.file.stream("FileHeader").ok_or_else(bad)?;
        let theirs = from.known_fonts(their_header);
        let header = self.file.stream("FileHeader").ok_or_else(bad)?;
        let mut fonts = self.known_fonts(header);
        let mut number = |old: usize| renumber(&theirs, &mut fonts, old);
        let path = |stream: &str| format!("{}/{stream}", item.storage);
        let data = from.file.stream(&path("Data")).ok_or_else(bad)?;
        let mut records: Vec<Raw> = raw_records(data)
            .map(|(kind, body)| Raw::new(kind, body.to_vec()))
            .collect();
        let mut images = BTreeSet::new();
        for record in &mut records {
            let props = record.props();
            if props.int("RECORD") == Some(rec::IMAGE) {
                images.insert(fold(&props.str("FILENAME").replace('\\', "/")));
            }
            for (key, _) in props.iter().filter(|(key, _)| key.ends_with("FONTID")) {
                let Some(old) = props.int(key).and_then(|n| usize::try_from(n).ok()) else {
                    continue;
                };
                let new = number(old);
                if new != old {
                    record.set(&record.spelling(key), Some(&new.to_string()));
                }
            }
        }
        let first = records.first_mut().ok_or_else(bad)?;
        let part = first.props();
        first.set("LibReference", Some(&new_name));
        if part.str("DESIGNITEMID") == item.name {
            first.set("DesignItemId", Some(&new_name));
        }
        let settings = from.file.stream(&path("PinTextData")).and_then(|stream| {
            let numbers = std::cell::RefCell::new(number);
            renumbered(stream, Some, |_, entry| {
                let changed = blocks(entry).first().and_then(|packed| {
                    let limit = MAX_SETTINGS;
                    let inflated =
                        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, limit);
                    let old = inflated.ok()?;
                    let new = with_fonts(&old, &mut *numbers.borrow_mut())?;
                    (new != old).then(|| miniz_oxide::deflate::compress_to_vec_zlib(&new, 6))
                });
                let mut out = Vec::new();
                match changed {
                    Some(packed) => block(&mut out, &packed),
                    None => out.extend_from_slice(entry),
                }
                Some(out)
            })
        });

        // The lists. Nothing of this library changes before all of it is known to succeed.
        let gone = old.as_ref().map_or(0, |old| self.records(&old.storage));
        let gained = records.len() as i64 - gone;
        let parts = part.int("PARTCOUNT").unwrap_or(2).max(2) - 1;
        let entry = schlib::Entry {
            name: &new_name,
            description: part.str("COMPONENTDESCRIPTION"),
            parts: u32::try_from(parts).unwrap_or(1),
        };
        let header = self.file.stream("FileHeader").ok_or_else(bad)?;
        let header = schlib::updated_header(header, &entry, &new_name, gained, Some(&fonts))
            .ok_or_else(bad)?;
        let pictures = with_images(&from.file, &self.file, &images)?;
        self.file.set_stream("FileHeader", header);
        self.fonts = Some(fonts.written());
        if let Some(pictures) = pictures {
            self.file.set_stream("Storage", pictures);
        }
        let storage = match old {
            Some(old) => old.storage,
            None => self.storage_for(&new_name),
        };
        self.file.copy_storage(&from.file, &item.storage, &storage);
        self.file
            .set_stream(&format!("{storage}/Data"), joined(&records));
        if let Some(settings) = settings {
            self.file
                .set_stream(&format!("{storage}/PinTextData"), settings);
        }
        self.items
            .set(&storage.clone(), Stored::new(storage, new_name.clone()));
        Ok(name_changed(&new_name, &changes).into_iter().collect())
    }
}

/// The number that the font `old` of one library has in another. A number without a font stays.
fn renumber(theirs: &Fonts, ours: &mut Fonts, old: usize) -> usize {
    theirs.get(old).map_or(old, |font| ours.number_of(font))
}

impl Raw {
    /// How the record writes the property `key`, which [`Props`] has in capitals.
    fn spelling(&self, key: &str) -> String {
        let fields = schlib::raw_fields(&self.body).filter_map(|(field, _)| {
            let at = field.iter().position(|&b| b == b'=')?;
            std::str::from_utf8(&field[..at]).ok()
        });
        let mut same = fields.filter(|k| k.eq_ignore_ascii_case(key));
        same.next().unwrap_or(key).to_owned()
    }
}

/// The mechanical layers of a library by number: the start of the keys of each, its name and its kind.
fn mechanical_layers(props: &Props) -> BTreeMap<u8, (String, String, String)> {
    let rows = mechanical_rows(props).into_iter();
    let rows = rows.map(|(n, row)| {
        let text = |key: &str| props.str(&format!("{row}{key}")).to_owned();
        let name = Some(text("NAME")).filter(|name| !name.is_empty());
        let name = name.unwrap_or_else(|| format!("Mechanical {n}"));
        let kind = text("MECHKIND");
        (n, (row, name, kind))
    });
    rows.collect()
}

impl FootprintLibrary {
    /// Copies the footprint `name` of the library `from` as it is, with what this crate does not read, and calls it
    /// `new_name`. A footprint of that name is replaced when `replace` is set. Its 3D models come along. A plain
    /// mechanical layer that no other footprint draws on gets the name and the kind it has in `from`; layers that
    /// this library uses for something else are reported.
    ///
    /// # Errors
    /// When there is no such footprint, the new name is empty, or it is taken and `replace` is not set; when the
    /// lists of a library are damaged.
    pub fn copy(
        &mut self,
        from: &Self,
        name: &str,
        new_name: &str,
        replace: bool,
    ) -> Result<Vec<Diagnostic>, LibraryError> {
        let bad = || LibraryError::WrongFile {
            expected: FOOTPRINTS,
        };
        let item = from.items.get(name)?;
        let source = from.read(&item.name)?.item;
        let (new_name, mut changes) = copied_name(new_name)?;
        if self.new.take().is_some() {
            let id = unique_id(&new_name);
            self.file
                .set_stream("FileHeader", super::pcb_header(id.as_bytes(), 0));
        }
        let old = self.items.find(&new_name).cloned();
        let own = from.file.stream(&format!("{}/Data", item.storage));
        let own = own.ok_or_else(bad)?;

        let mut lost = Losses::default();
        let lists = self.file.stream("Library/Data").ok_or_else(bad)?;
        let mut lists = lists.to_vec();
        let place = old.as_ref().map(|old| old.storage.as_str());
        let others = self.take_layers(from, own, place, &mut lists);
        lost.add(loss::LAYER_USED, others);
        let slot = self.slot(&new_name, old, lists, replace)?;
        let (storage, listed) = (slot.storage.clone(), slot.listed.clone());

        let head = blocks(own).first().ok_or_else(bad)?.len() + 4;
        let mut data = Vec::new();
        block(&mut data, &pascal(&listed));
        data.extend_from_slice(&own[head..]);
        let table = from.file.stream("Library/Models/Data").unwrap_or_default();
        let mut used: Vec<Model> = Vec::new();
        for (i, record) in blocks(table).into_iter().enumerate() {
            if contains(own, &model_id(record)) {
                let payload = from.file.shared(&format!("Library/Models/{i}"));
                used.push((record.to_vec(), payload.ok_or_else(bad)?));
            }
        }
        // The last thing that can fail.
        models(&mut self.file, &storage, &mut used, &mut data)?;

        self.take(slot, new_name.clone());
        self.file.copy_storage(&from.file, &item.storage, &storage);
        self.file.set_stream(&format!("{storage}/Data"), data);
        let parameters = format!("{storage}/Parameters");
        if self.file.stream(&parameters).is_none_or(<[u8]>::is_empty) {
            let empty = joined(&[Raw::new(0, vec![0])]);
            self.file.set_stream(&parameters, empty);
        }
        set_parameters(
            &mut self.file,
            &storage,
            &[("PATTERN", listed.clone())],
            &[("PATTERN", &listed, &new_name)],
        );
        let part = source.components.first();
        let height = part.and_then(|c| c.height).unwrap_or(0);
        let description = clean(part.map_or("", |c| c.description()));
        let line = contents_line(&listed, source.pads.len(), height, &description);
        contents_list(&mut self.file, &listed, &line);

        if listed != new_name {
            changes.push(format!("the library lists this footprint as {listed}"));
        }
        let mut diagnostics: Vec<_> = lost.diagnostics(&new_name).collect();
        diagnostics.extend(name_changed(&new_name, &changes));
        Ok(diagnostics)
    }

    /// Gives the plain mechanical layers of this library, by its `Library/Data`, the name and kind of those that the
    /// footprint with the records `drawn` uses in `from`, unless a footprint other than the one in storage `own`
    /// draws there. Counts the layers that are something else here.
    fn take_layers(
        &self,
        from: &Self,
        drawn: &[u8],
        own: Option<&str>,
        lists: &mut Vec<u8>,
    ) -> usize {
        let setup = |data: &[u8]| blocks(data).first().map(|b| b.to_vec());
        let their_lists = from.file.stream("Library/Data").unwrap_or_default();
        let (Some(theirs), Some(ours)) = (setup(their_lists), setup(lists)) else {
            return 0;
        };
        let props = Props::parse(&ours);
        let theirs = mechanical_layers(&Props::parse(&theirs));
        let mut layers = mechanical_layers(&props);
        let used: BTreeSet<u8> = primitives(drawn).map_or_else(
            |_| BTreeSet::new(),
            |(_, records)| {
                let shape = |k: u8| if k == kind::PAD { 4 } else { 0 };
                let bytes = records.iter().map(|r| r.blocks[shape(r.kind)].first());
                bytes
                    .filter_map(|b| b?.checked_sub(56))
                    .filter(|n| (1..=16).contains(n))
                    .collect()
            },
        );
        let mut record = Raw::new(0, ours.clone());
        let mut others = 0;
        for n in used {
            let plain = format!("Mechanical {n}");
            let there = theirs.get(&n);
            let (name, kind) = there.map_or((plain.as_str(), ""), |(_, name, kind)| (name, kind));
            let Some((row, own_name, own_kind)) = layers.get(&n).cloned() else {
                others += usize::from(name != plain || !kind.is_empty());
                continue;
            };
            if own_name == name && own_kind == kind {
                continue;
            }
            let is_plain = own_name == plain && own_kind.is_empty();
            let taken = !kind.is_empty() && layers.values().any(|(.., other)| other == kind);
            if is_plain && !taken && !draws_byte(&self.file, own, 56 + n) {
                give_layer(&mut record, &props, (n, &row), name, kind);
                layers.insert(n, (row, name.to_owned(), kind.to_owned()));
            } else {
                others += 1;
            }
        }
        if record.body != ours && Props::parse(&record.body).len() >= props.len() {
            set_setup(lists, &ours, &record.body);
        }
        others
    }
}
