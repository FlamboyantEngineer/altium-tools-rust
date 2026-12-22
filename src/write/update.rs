//! Adds one footprint or symbol to a library that exists. Everything else in the library is
//! copied byte for byte, including streams this crate does not read.

use ecad_model::board::Board;
use ecad_model::schematic::SchSymbol;

use super::{LibraryOptions, Written, block, pascal, put32, schlib, storage_name};
use crate::compound::Compound;
use crate::compound_writer::Writer;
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

/// The name `symbol` has in a library: its `lib_id` without a library prefix.
pub fn symbol_name(symbol: &SchSymbol) -> &str {
    schlib::symbol_name(symbol)
}

/// Every stream of a library being changed.
#[derive(Default)]
pub(super) struct Streams(pub(super) Vec<(String, Vec<u8>)>);

impl Streams {
    pub(super) fn read(bytes: &[u8], what: &'static str) -> Result<Self, UpdateError> {
        let cf = Compound::open(bytes).map_err(|_| UpdateError::NotLibrary(what))?;
        cf.stream_paths()
            .into_iter()
            .map(|p| {
                let data = cf.stream(&p).ok_or(UpdateError::NotLibrary(what))?;
                Ok((p, data))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    pub(super) fn get(&self, path: &str) -> Option<&[u8]> {
        self.0
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(path))
            .map(|(_, d)| d.as_slice())
    }

    pub(super) fn set(&mut self, path: &str, data: Vec<u8>) {
        match self
            .0
            .iter_mut()
            .find(|(p, _)| p.eq_ignore_ascii_case(path))
        {
            Some((_, d)) => *d = data,
            None => self.0.push((path.to_owned(), data)),
        }
    }

    /// Removes the streams under `prefix`, which ends in `/`.
    pub(super) fn remove(&mut self, prefix: &str) {
        self.0.retain(|(p, _)| {
            !p.get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        });
    }

    /// Names of the storages at the root.
    pub(super) fn storages(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (p, _) in &self.0 {
            if let Some((head, _)) = p.split_once('/')
                && !out.iter().any(|n| n == head)
            {
                out.push(head.to_owned());
            }
        }
        out
    }

    pub(super) fn finish(self) -> Vec<u8> {
        let mut w = Writer::new();
        for (path, data) in self.0 {
            w.add_stream(&path, data);
        }
        w.finish()
    }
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

/// The text of a Pascal string.
pub(super) fn pascal_text(b: &[u8]) -> String {
    let n = b.first().map_or(0, |&n| usize::from(n));
    crate::props::windows_1252(b.get(1..=n).unwrap_or_default())
}

/// Adds `symbol` to the `.SchLib` library `library`. A symbol of the same name is replaced when
/// `replace` is set.
///
/// # Errors
/// When `library` is not a symbol library, or the name is taken and `replace` is not set.
pub fn add_symbol(
    library: &[u8],
    symbol: &SchSymbol,
    replace: bool,
) -> Result<Written, UpdateError> {
    const WHAT: &str = "Altium symbol library (.SchLib)";
    let mut streams = Streams::read(library, WHAT)?;
    let header = streams
        .get("FileHeader")
        .filter(|h| {
            h.windows(9).any(|w| w == b"Schematic") && h.windows(7).any(|w| w == b"Library")
        })
        .ok_or(UpdateError::NotLibrary(WHAT))?
        .to_vec();
    let name = symbol_name(symbol);
    // A symbol is known by its component record; the storage name may be cut.
    let records = |data: &[u8]| crate::props::raw_records(data).count();
    let mut old = None;
    for storage in streams.storages() {
        let Some(data) = streams.get(&format!("{storage}/Data")) else {
            continue;
        };
        let first = crate::props::raw_records(data).next();
        let found = first.is_some_and(|(_, r)| {
            let p = Props::parse(r);
            p.str("LIBREFERENCE").eq_ignore_ascii_case(name)
        });
        if found {
            old = Some((storage, records(data)));
            break;
        }
    }
    if old.is_some() && !replace {
        return Err(UpdateError::Exists(name.to_owned()));
    }
    let component = schlib::Component::new(symbol);
    let gained = component.records as i64 - old.as_ref().map_or(0, |(_, n)| *n as i64);
    let header = schlib::updated_header(&header, name, symbol, gained)
        .ok_or(UpdateError::NotLibrary(WHAT))?;
    streams.set("FileHeader", header);
    let storage = if let Some((storage, _)) = old {
        streams.remove(&format!("{storage}/"));
        storage
    } else {
        let storage = storage_name(name, &mut streams.storages());
        if storage != name {
            let mut keys: Vec<(String, String)> = Vec::new();
            if let Some(data) = streams.get("SectionKeys") {
                let p = blocks(data).first().map(|b| Props::parse(b));
                let p = p.unwrap_or_default();
                for i in 0..p.int("KEYCOUNT").unwrap_or(0) {
                    keys.push((
                        p.str(&format!("LIBREF{i}")).to_owned(),
                        p.str(&format!("SECTIONKEY{i}")).to_owned(),
                    ));
                }
            }
            keys.push((name.to_owned(), storage.clone()));
            streams.set("SectionKeys", schlib::section_keys(&keys));
        }
        storage
    };
    streams.set(&format!("{storage}/Data"), component.data);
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
pub fn add_footprint(
    library: &[u8],
    footprint: &Board,
    replace: bool,
) -> Result<Written, UpdateError> {
    const WHAT: &str = "Altium footprint library (.PcbLib)";
    let bad = UpdateError::NotLibrary(WHAT);
    let mut streams = Streams::read(library, WHAT)?;
    let single = super::pcblib(std::slice::from_ref(footprint), &LibraryOptions::default());
    let mut new = Streams::read(&single.bytes, WHAT)?;
    let new_storage = new
        .storages()
        .into_iter()
        .find(|s| s != "Library")
        .ok_or(bad.clone())?;

    // Library/Data: the layer setup, then the footprint names.
    let data = streams.get("Library/Data").ok_or(bad.clone())?;
    let setup = blocks(data).first().map_or(0, |b| b.len() + 4);
    let (count, names) = data
        .get(setup..)
        .and_then(|d| d.split_first_chunk::<4>())
        .ok_or(bad.clone())?;
    let count = u32::from_le_bytes(*count);
    let new_data = new.get("Library/Data").ok_or(bad.clone())?;
    let name = blocks(new_data).first().map_or(0, |b| b.len() + 8);
    let name = blocks(&new_data[name..])
        .first()
        .map(|b| pascal_text(b))
        .ok_or(bad.clone())?;
    let listed = blocks(names)
        .into_iter()
        .take(count as usize)
        .any(|b| pascal_text(b).eq_ignore_ascii_case(&name));
    if listed && !replace {
        return Err(UpdateError::Exists(name));
    }

    // Names too long for a storage are listed with the storage they got.
    let mut keys: Vec<(String, String)> = Vec::new();
    if let Some(sk) = streams.get("SectionKeys").and_then(|d| d.get(4..)) {
        for pair in blocks(sk).as_chunks::<2>().0 {
            keys.push((pascal_text(pair[0]), pascal_text(pair[1])));
        }
    }
    let mut storage = None;
    if listed {
        let old = keys
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(&name))
            .map_or_else(|| storage_name(&name, &mut Vec::new()), |(_, s)| s.clone());
        if streams.get(&format!("{old}/Data")).is_none() {
            return Err(bad);
        }
        storage = Some(old);
    } else {
        let mut data = data.to_vec();
        data[setup..setup + 4].copy_from_slice(&(count + 1).to_le_bytes());
        // The names end the stream; anything after them stays there.
        let len: usize = blocks(names)
            .iter()
            .take(count as usize)
            .map(|b| b.len() + 4)
            .sum();
        let mut entry = Vec::new();
        block(&mut entry, &pascal(&name));
        let at = setup + 4 + len;
        data.splice(at..at, entry);
        streams.set("Library/Data", data);
    }

    models(&mut streams, &mut new, storage.as_deref());
    let storage = storage.unwrap_or_else(|| {
        let storage = storage_name(&name, &mut streams.storages());
        if storage != name {
            keys.push((name.clone(), storage.clone()));
            let mut sk = Vec::new();
            put32(&mut sk, keys.len() as u32);
            for (full, storage) in &keys {
                block(&mut sk, &pascal(full));
                block(&mut sk, &pascal(storage));
            }
            streams.set("SectionKeys", sk);
        }
        storage
    });
    contents_list(&mut streams, &new, &name);
    move_storage(&mut streams, new, &new_storage, &storage);
    Ok(Written {
        bytes: streams.finish(),
        diagnostics: single.diagnostics,
    })
}

/// Puts the streams of `new`'s storage `from` at `to`, in place of what is there.
fn move_storage(streams: &mut Streams, new: Streams, from: &str, to: &str) {
    streams.remove(&format!("{to}/"));
    let prefix = format!("{from}/");
    for (path, data) in new.0 {
        if let Some(rest) = path.strip_prefix(&prefix) {
            streams.0.push((format!("{to}/{rest}"), data));
        }
    }
}

/// Brings the footprint's line of the library's table of contents up to date.
fn contents_list(streams: &mut Streams, new: &Streams, name: &str) {
    const PATH: &str = "Library/ComponentParamsTOC/Data";
    let line = new.get(PATH).and_then(|d| blocks(d).first().copied());
    // Libraries of older Altium versions have no table of contents.
    let (Some(old), Some(line)) = (streams.get(PATH), line) else {
        return;
    };
    let old = blocks(old).first().copied().unwrap_or_default();
    let mut out = Vec::new();
    for l in old.split_inclusive(|&b| b == b'\n') {
        let named = Props::parse(&[b"|", l.trim_ascii_end()].concat());
        if !named.str("NAME").eq_ignore_ascii_case(name) {
            out.extend_from_slice(l);
        }
    }
    out.extend_from_slice(line);
    let mut data = Vec::new();
    block(&mut data, &out);
    streams.set(PATH, data);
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

/// Adds the new footprint's models to the library's store, without those only the replaced
/// footprint used. Models are numbered, so the store is written again.
pub(super) fn models(streams: &mut Streams, new: &mut Streams, replaced: Option<&str>) {
    const LIST: &str = "Library/Models/Data";
    let store = |s: &Streams| -> Vec<(Vec<u8>, Vec<u8>)> {
        blocks(s.get(LIST).unwrap_or_default())
            .into_iter()
            .enumerate()
            .filter_map(|(i, record)| {
                let data = s.get(&format!("Library/Models/{i}"))?;
                Some((record.to_vec(), data.to_vec()))
            })
            .collect()
    };
    let mut kept = store(streams);
    if let Some(old) = replaced {
        let own = format!("{old}/Data");
        let used_by_others = |id: &str| {
            streams.0.iter().any(|(p, d)| {
                p.ends_with("/Data")
                    && !p.eq_ignore_ascii_case(&own)
                    && !p.starts_with("Library/")
                    && contains(d, id)
            })
        };
        let data = streams.get(&own).unwrap_or_default();
        kept.retain(|(record, _)| {
            let id = model_id(record);
            !contains(data, &id) || used_by_others(&id)
        });
    }
    // The new footprint's ids come from its name; a copy of an earlier footprint of that name
    // may still use them for its own model, and then the new one needs another id.
    for (record, data) in store(new) {
        let id = model_id(&record);
        let clashes = |id: &str| {
            kept.iter()
                .any(|(r, d)| model_id(r) == id && (*r != record || *d != data))
        };
        let mut fresh = id.clone();
        while clashes(&fresh) {
            fresh = super::guid(&fresh);
        }
        if fresh != id {
            for (_, d) in &mut new.0 {
                replace_all(d, id.as_bytes(), fresh.as_bytes());
            }
        }
    }
    for (record, data) in store(new) {
        if !kept.iter().any(|(r, _)| *r == record) {
            kept.push((record, data));
        }
    }
    streams.remove("Library/Models/");
    let mut list = Vec::new();
    for (i, (record, data)) in kept.iter().enumerate() {
        block(&mut list, record);
        streams.set(&format!("Library/Models/{i}"), data.clone());
    }
    streams.set(
        "Library/Models/Header",
        (kept.len() as u32).to_le_bytes().to_vec(),
    );
    streams.set(LIST, list);
}
