//! Changes or removes an item of a library in place.
//!
//! The caller passes the item as it should be, a changed copy of what the reader gives. What
//! differs from the item in the file is changed in its records; the rest stays byte for byte,
//! including records and streams this crate does not read. A change that the file cannot take in
//! place is refused, or left out and reported.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component as Part, Graphic, Jumper, Pad, PadShape};
use ecad_model::geometry::{Coord, Point, Shape, normalize_degrees};
use ecad_model::layer::Side;
use ecad_model::schematic::{Field, Pin, SchGraphic, SchSymbol};

use super::loss::{self, Loss, Losses};
use super::schlib::{Component, Record};
use super::store::{self, FootprintLibrary, Items, Stored, SymbolLibrary};
use super::update::{blocks, give_roles, models, pascal_text, take_block};
use super::{
    Layers, PACKAGE_DELAY, PACKAGE_LENGTH, PCBLIB_ENTRIES, Parts, SCHLIB_ENTRIES,
    SEPARATORS_IN_NAME, TENT_BOTTOM, TENT_TOP, block, clean, footprint_name, iu, joins_all, kind,
    mil, name_changed, part_kind, pascal, place, put32, schlib, unicode_twins,
};
use crate::compound_writer::{StorageNames, Writer, same_name};
use crate::library::{FOOTPRINTS, LibraryError, SYMBOLS};
use crate::props::{Props, fold, raw_records, to_windows_1252, windows_1252};
use crate::sch::{self, rec};

fn bad_footprints() -> LibraryError {
    LibraryError::WrongFile {
        expected: FOOTPRINTS,
    }
}

fn unsupported<T>(why: impl Into<String>) -> Result<T, LibraryError> {
    Err(LibraryError::Unsupported(why.into()))
}

/// The names a storage that is now `own` can take in `library`.
fn free_names(library: &Writer, own: &str, reserved: &[&'static str]) -> StorageNames {
    let others = library.root_names().filter(|n| *n != own);
    StorageNames::new(others.chain(reserved.iter().copied()))
}

/// Tells whether two items have something in common.
type Same<'a, T> = &'a dyn Fn(&T, &T) -> bool;

type Match = (Option<usize>, Option<usize>);

/// How the items of one list become those of another: pairs of indices. A removed item has no
/// second index, a new one no first. An item with the same number is the same one changed, and
/// so is one at the same place, and then one that `else_same` says is.
fn align<T: PartialEq>(
    before: &[T],
    after: &[T],
    number: impl Fn(&T) -> &str,
    place: impl Fn(&T) -> Point,
    else_same: Same<'_, T>,
) -> Vec<Match> {
    let mut left: Vec<usize> = (0..before.len()).collect();
    let mut free: Vec<usize> = (0..after.len()).collect();
    let mut out = Vec::new();
    let tests: [Same<'_, T>; 4] = [
        &|b, a| b == a,
        &|b, a| number(b) == number(a),
        &|b, a| place(b) == place(a),
        else_same,
    ];
    for test in tests {
        left.retain(|&i| {
            let Some(k) = free.iter().position(|&j| test(&before[i], &after[j])) else {
                return true;
            };
            out.push((Some(i), Some(free.remove(k))));
            false
        });
    }
    out.extend(left.into_iter().map(|i| (Some(i), None)));
    out.extend(free.into_iter().map(|j| (None, Some(j))));
    out
}

fn keep_changes<T: PartialEq>(pairs: &mut Vec<Match>, before: &[T], after: &[T]) {
    pairs.retain(|(i, j)| match (i, j) {
        (Some(i), Some(j)) => before[*i] != after[*j],
        _ => true,
    });
}

fn pin_changes(before: &[Pin], after: &[Pin]) -> Vec<Match> {
    if before == after {
        return Vec::new();
    }
    let mut pairs = align(before, after, |p| &p.number, |p| p.position, &moved_pin);
    keep_changes(&mut pairs, before, after);
    pairs
}

/// The most pairs of drawings that are compared to find those that stay.
const MAX_PAIRS: usize = 1 << 22;

/// For each item of `after`, the place in `before` of the item that it is or was made from, in
/// growing order. Those that stay are as many as can be; one between them was made from the next
/// one there that `same_kind` allows.
fn paired<T: PartialEq>(
    before: &[T],
    after: &[T],
    same_kind: impl Fn(&T, &T) -> bool,
) -> Vec<Option<usize>> {
    let head = before.iter().zip(after).take_while(|(b, a)| b == a).count();
    let (old, new) = (&before[head..], &after[head..]);
    let ends = old.iter().rev().zip(new.iter().rev());
    let tail = ends.take_while(|(b, a)| b == a).count();
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);

    // The longest common part of the rest, by the length of what is common behind each pair.
    let width = new.len() + 1;
    let few = old.len().saturating_mul(new.len()) <= MAX_PAIRS;
    let mut common = vec![0u32; if few { width * (old.len() + 1) } else { 0 }];
    if few {
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                let at = i * width + j;
                common[at] = if old[i] == new[j] {
                    common[at + width + 1] + 1
                } else {
                    common[at + width].max(common[at + 1])
                };
            }
        }
    }
    let mut stay = Vec::new();
    let (mut i, mut j) = (0, 0);
    while few && i < old.len() && j < new.len() {
        let at = i * width + j;
        if old[i] == new[j] {
            stay.push((i, j));
            (i, j) = (i + 1, j + 1);
        } else if common[at + width] >= common[at + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    stay.push((old.len(), new.len()));

    let mut out: Vec<Option<usize>> = (0..head).map(Some).collect();
    let (mut i, mut j) = (0, 0);
    for (next_i, next_j) in stay {
        while j < next_j {
            let made = (i..next_i).find(|&i| same_kind(&old[i], &new[j]));
            i = made.map_or(i, |made| made + 1);
            out.push(made.map(|i| head + i));
            j += 1;
        }
        if next_j < new.len() {
            out.push(Some(head + next_i));
        }
        (i, j) = (next_i + 1, next_j + 1);
    }
    out.extend((before.len() - tail..before.len()).map(Some));
    out
}

/// Whether two pins differ in their numbers and places only: one that was renumbered and moved.
fn moved_pin(a: &Pin, b: &Pin) -> bool {
    let mut a = a.clone();
    a.number.clone_from(&b.number);
    a.position = b.position;
    a == *b
}

// ---------------------------------------------------------------- symbols

/// One record of properties, or a binary one: its kind byte and its bytes. A record of
/// properties is changed with [`Raw::set`] only, which keeps what is known of it.
#[derive(Clone)]
pub(crate) struct Raw {
    pub(crate) kind: u32,
    pub(crate) body: Vec<u8>,
    /// Its `RECORD` and `OwnerIndex`, which are looked at far more often than the rest.
    record: Option<i64>,
    owner: Option<i64>,
}

impl Raw {
    pub(crate) fn new(kind: u32, body: Vec<u8>) -> Self {
        Self::parsed(kind, body).0
    }

    pub(crate) fn parsed(kind: u32, body: Vec<u8>) -> (Self, Props) {
        let mut out = Self {
            kind,
            body,
            record: None,
            owner: None,
        };
        let p = out.props();
        (out.record, out.owner) = (p.int("RECORD"), p.int("OWNERINDEX"));
        (out, p)
    }

    pub(super) fn props(&self) -> Props {
        if self.kind == 0 {
            Props::parse(&self.body)
        } else {
            Props::default()
        }
    }

    /// Sets or, with `None`, removes a property, in both of its spellings.
    pub(crate) fn set(&mut self, key: &str, value: Option<&str>) {
        if key.eq_ignore_ascii_case("OwnerIndex") {
            self.owner = value.and_then(|v| v.parse().ok());
        }
        if key.eq_ignore_ascii_case("RECORD") {
            self.record = value.and_then(|v| v.parse().ok());
        }
        // The record ends at its first NUL. What a file has behind it must not come into force.
        let text = self.body.split(|&b| b == 0).next().unwrap_or_default();
        let twin = format!("%UTF8%{key}");
        let named = |field: &[u8], key: &str| {
            let at = field.iter().position(|&b| b == b'=');
            at.is_some_and(|at| field[..at].eq_ignore_ascii_case(key.as_bytes()))
        };
        let mut new = value.map(|v| Record::default().with(key, v).0);
        let mut out = Vec::new();
        for (field, extra) in schlib::raw_fields(text) {
            if named(field, &twin) {
                continue;
            }
            if named(field, key) {
                out.extend(new.take().unwrap_or_default());
                continue;
            }
            out.push(b'|');
            out.extend_from_slice(field);
            out.extend(std::iter::repeat_n(b'|', extra));
        }
        out.extend(new.unwrap_or_default());
        out.push(0);
        self.body = out;
    }
}

/// The fields of a binary pin record that a change can touch.
struct PinRecord {
    /// Up to the description.
    head: Vec<u8>,
    /// The formal type, the electrical type and the flags.
    kind: [u8; 3],
    /// Length and place of the body end, in 10 mil steps.
    place: [u8; 6],
    color: [u8; 4],
    name: Vec<u8>,
    number: Vec<u8>,
    tail: Vec<u8>,
}

impl PinRecord {
    /// Where the edge marks and the owner are in `head`.
    const EDGES: Range<usize> = 8..12;
    /// Where the description is in `head`, which it ends.
    const DESCRIPTION: usize = 12;

    fn parse(b: &[u8]) -> Option<Self> {
        let described = usize::from(*b.get(12)?);
        let (head, rest) = b.split_at_checked(13 + described)?;
        let (kind, rest) = rest.split_first_chunk::<3>()?;
        let (place, rest) = rest.split_first_chunk::<6>()?;
        let (color, rest) = rest.split_first_chunk::<4>()?;
        let text = |b: &[u8]| -> Option<(Vec<u8>, usize)> {
            let n = usize::from(*b.first()?);
            Some((b.get(1..=n)?.to_vec(), n + 1))
        };
        let (name, n) = text(rest)?;
        let (number, m) = text(&rest[n..])?;
        Some(Self {
            head: head.to_vec(),
            kind: *kind,
            place: *place,
            color: *color,
            name,
            number,
            tail: rest[n + m..].to_vec(),
        })
    }

    fn write(&self) -> Vec<u8> {
        let mut out = self.head.clone();
        out.extend_from_slice(&self.kind);
        out.extend_from_slice(&self.place);
        out.extend_from_slice(&self.color);
        for text in [&self.name, &self.number] {
            out.push(text.len() as u8);
            out.extend_from_slice(text);
        }
        out.extend_from_slice(&self.tail);
        out
    }
}

/// The streams beside a symbol's records that hold more about its pins, by pin ordinal.
const PIN_STREAMS: [&str; 10] = [
    "PinFrac",
    "PinDesc",
    "PinMiscData",
    "PinTextData",
    "PinWideText",
    "PinSymbolLineWidth",
    "PinPackageLength",
    "PinPropagationDelay",
    "PinFunctionData",
    "PinVerticalMarginData",
];

/// Renumbers the entries of a pin stream: `ordinal` gives an entry's new pin, or `None` when it
/// goes, and `edit` its data. `None` when no entry is left.
pub(super) fn renumbered(
    data: &[u8],
    ordinal: impl Fn(usize) -> Option<usize>,
    edit: impl Fn(usize, &[u8]) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut entries = Vec::new();
    let mut header = None;
    for (kind, body) in raw_records(data) {
        // The reader does without the header, so this does too.
        if header.is_none() && entries.is_empty() && body.first() != Some(&0xD0) {
            header = Some(Raw::new(kind, body.to_vec()));
            continue;
        }
        // 0xD0, the ordinal as a short text, and the entry's data.
        let split = body.split_first().filter(|(b, _)| **b == 0xD0);
        let split = split.and_then(|(_, rest)| {
            let n = usize::from(*rest.first()?);
            let text = std::str::from_utf8(rest.get(1..=n)?).ok()?;
            Some((text.trim().parse::<usize>().ok()?, rest.get(n + 1..)?))
        });
        let new = match split {
            Some((old, rest)) => ordinal(old).and_then(|new| {
                let mut out = vec![0xD0];
                out.extend(pascal(&new.to_string()));
                out.extend(edit(old, rest)?);
                Some(out)
            }),
            None => Some(body.to_vec()),
        };
        entries.extend(new.map(|body| Raw::new(kind, body)));
    }
    if entries.is_empty() {
        return None;
    }
    if let Some(mut header) = header {
        header.set("Weight", Some(&entries.len().to_string()));
        entries.insert(0, header);
    }
    Some(joined(&entries))
}

/// The most bytes a pin's long texts inflate to, as the reader reads them.
const MAX_WIDE_TEXT: usize = 1 << 20;

/// An entry of the `PinWideText` stream without the properties `keys`, which the pin's record
/// now holds. `None` when nothing is left.
fn without(entry: &[u8], keys: &[&str]) -> Option<Vec<u8>> {
    let packed = blocks(entry).next()?;
    let data =
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, MAX_WIDE_TEXT).ok()?;
    let text = blocks(&data).next()?;
    let units = text.as_chunks::<2>().0;
    let units: Vec<u16> = units.iter().map(|&u| u16::from_le_bytes(u)).collect();
    let kept: Vec<&[u16]> = units
        .split(|&u| u == u16::from(b'|'))
        .filter(|field| {
            let key = String::from_utf16_lossy(field);
            let key = key.split('=').next().unwrap_or_default();
            !key.trim_end_matches('\0').is_empty()
                && !keys.iter().any(|k| key.eq_ignore_ascii_case(k))
        })
        .collect();
    if kept.is_empty() {
        return None;
    }
    let mut text = Vec::new();
    for field in kept {
        text.extend_from_slice(b"|\0");
        text.extend(field.iter().flat_map(|u| u.to_le_bytes()));
    }
    let mut data = Vec::new();
    block(&mut data, &text);
    let mut out = Vec::new();
    block(
        &mut out,
        &miniz_oxide::deflate::compress_to_vec_zlib(&data, 6),
    );
    Some(out)
}

pub(super) fn joined<'a>(records: impl IntoIterator<Item = &'a Raw>) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        put32(&mut out, r.body.len() as u32 | r.kind << 24);
        out.extend_from_slice(&r.body);
    }
    out
}

/// What was asked for and does not read back, though nothing above says why.
const DIFFERENT: [Loss; 7] = [
    loss::PINS_DIFFER,
    loss::RECTANGLES_DIFFER,
    loss::DESIGNATOR_DIFFERS,
    loss::VALUE_DIFFERS,
    loss::PROPERTIES_DIFFER,
    loss::FOOTPRINT_DIFFERS,
    loss::FLAGS_DIFFER,
];

/// How far a length can be off that is written in hundred thousandths of 10 mil.
const FINEST: Coord = 2;

/// A record of a symbol. Others point to it by its number in the file, which changes when
/// records come and go, so here they go by `id`.
struct Item {
    raw: Raw,
    id: usize,
    /// The record it belongs to.
    owner: Option<usize>,
    /// The pin it was before, if it was one.
    pin: Option<usize>,
}

/// A symbol's records while they change.
struct Symbol {
    records: Vec<Item>,
    /// How many records the file has, whose ids are their places there, and how many pins.
    read: usize,
    pins: usize,
    next_id: usize,
    /// Pins, by their old ordinal, whose fraction no longer holds.
    moved: Vec<usize>,
    /// Pins, by their old ordinal, and the long text of theirs that no longer holds.
    renamed: Vec<(usize, &'static str)>,
    /// What the file did not take, and how often.
    lost: Losses,
    /// How many pins are not in place or have other texts, and how many were too far out.
    rounded: usize,
    far: usize,
}

impl Symbol {
    fn read(data: &[u8]) -> Self {
        let raws: Vec<Raw> = raw_records(data)
            .map(|(kind, body)| Raw::new(kind, body.to_vec()))
            .collect();
        let read = raws.len();
        let mut pins = 0;
        let items = raws.into_iter().enumerate().map(|(id, raw)| {
            let pin = raw.kind == 1 || raw.record == Some(2);
            pins += usize::from(pin);
            let owner = raw.owner.and_then(|o| usize::try_from(o).ok());
            Item {
                owner: owner.filter(|&o| o < read),
                raw,
                id,
                pin: pin.then(|| pins - 1),
            }
        });
        Self {
            records: items.collect(),
            read,
            pins,
            next_id: read,
            moved: Vec::new(),
            renamed: Vec::new(),
            lost: Losses::default(),
            rounded: 0,
            far: 0,
        }
    }

    /// The records' bytes, each with the number that its owner has now.
    fn finish(&mut self) -> Vec<u8> {
        let places: HashMap<usize, usize> = self
            .records
            .iter()
            .enumerate()
            .map(|(at, r)| (r.id, at))
            .collect();
        let gained = self.records.len() as i64 - self.read as i64;
        for r in &mut self.records {
            let place = match r.owner {
                Some(owner) => places.get(&owner).map(|&at| at as i64),
                // One that points past the records must not reach one of the new ones.
                None => r
                    .raw
                    .owner
                    .filter(|&o| gained > 0 && o >= self.read as i64)
                    .map(|o| o.saturating_add(gained)),
            };
            if let Some(place) = place
                && r.raw.owner != Some(place)
            {
                r.raw.set("OwnerIndex", Some(&place.to_string()));
            }
        }
        joined(self.records.iter().map(|r| &r.raw))
    }

    fn lose(&mut self, what: Loss, n: usize) {
        self.lost.add(what, n);
    }

    fn props(&self, at: usize) -> Props {
        self.records[at].raw.props()
    }

    /// Where the record `id` is now.
    fn at(&self, id: usize) -> Option<usize> {
        self.records.iter().position(|r| r.id == id)
    }

    /// Sets or removes a property of record `at`.
    fn set(&mut self, at: usize, key: &str, value: Option<&str>) {
        self.lose(
            loss::SEPARATORS,
            usize::from(value.is_some_and(|v| schlib::property_value(key, v) != v)),
        );
        self.records[at].raw.set(key, value);
    }

    /// The records that belong to record `at`, of the kind `record`.
    fn children(&self, at: usize, record: i64) -> Vec<usize> {
        let owner = Some(self.records[at].id);
        let owned = |&i: &usize| {
            let r = &self.records[i];
            r.raw.record == Some(record) && r.owner == owner
        };
        (0..self.records.len()).filter(owned).collect()
    }

    /// Adds records at `at` and returns the first one's id; the others follow it. Each comes
    /// with the id of its owner.
    fn insert(
        &mut self,
        at: usize,
        records: impl IntoIterator<Item = (Raw, Option<usize>)>,
    ) -> usize {
        let first = self.next_id;
        let items = (first..).zip(records).map(|(id, (raw, owner))| Item {
            raw,
            id,
            owner,
            pin: None,
        });
        let before = self.records.len();
        self.records.splice(at..at, items);
        self.next_id += self.records.len() - before;
        first
    }

    /// Adds a text record at `at`, which belongs to the record with the id `owner`.
    fn insert_text(&mut self, at: usize, record: Record, owner: Option<usize>) -> usize {
        self.lose(loss::SEPARATORS, record.1);
        let mut body = record.0;
        body.push(0);
        self.insert(at, [(Raw::new(0, body), owner)])
    }

    /// Gives the pin that is record `at` the net it connects to while hidden.
    fn set_hidden_net(&mut self, at: usize, symbol: &str, net: Option<&str>) {
        let own = self.children(at, 41).into_iter().find(|&i| {
            let p = self.props(i);
            p.str("NAME").eq_ignore_ascii_case("HiddenNetName")
        });
        match (own, net) {
            (Some(i), Some(net)) => self.set(i, "Text", Some(net)),
            (Some(i), None) => self.remove(&[i]),
            (None, Some(net)) => {
                let owner = Some(self.records[at].id);
                self.insert_text(at + 1, schlib::hidden_net(symbol, at, net), owner);
            }
            (None, None) => {}
        }
    }

    /// Removes records and those that belong to them.
    fn remove(&mut self, places: &[usize]) {
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        for r in &self.records {
            // Everything belongs to the component, which stays.
            if let Some(owner) = r.owner.filter(|&o| o != 0) {
                children.entry(owner).or_default().push(r.id);
            }
        }
        let mut left: Vec<usize> = places.iter().map(|&at| self.records[at].id).collect();
        let mut gone = HashSet::new();
        while let Some(id) = left.pop() {
            if gone.insert(id) {
                left.extend(children.remove(&id).unwrap_or_default());
            }
        }
        self.records.retain(|r| !gone.contains(&r.id));
    }

    /// Records with `record` as their kind that belong to the symbol itself.
    fn own(&self, record: i64) -> impl DoubleEndedIterator<Item = usize> + '_ {
        (1..self.records.len()).filter(move |&i| {
            let r = &self.records[i].raw;
            r.record == Some(record) && r.owner.unwrap_or(0) == 0
        })
    }

    /// The parameters that the reader gives as the property `key` of `before`, which has the
    /// last one's value. Names that differ in case are two properties, except those that the
    /// reader finds in any case.
    fn parameters(&self, key: &str, before: &SchSymbol) -> Vec<usize> {
        let named = |same: &dyn Fn(&str) -> bool| -> Vec<usize> {
            let mut own: Vec<usize> = self.own(41).collect();
            own.retain(|&i| same(self.props(i).str("NAME")));
            own
        };
        let exact = named(&|name| name == key);
        if !exact.is_empty() {
            return exact;
        }
        let any_case = ["datasheet", "description", "Comment"].contains(&key);
        let mut found = named(&|name| {
            name.eq_ignore_ascii_case(key) && (any_case || !before.properties.contains_key(name))
        });
        found.truncate(1);
        found
    }

    /// Changes the pins of one unit.
    fn change_pins(
        &mut self,
        symbol: &str,
        unit: u32,
        old: &[Pin],
        new: &[Pin],
    ) -> Result<(), LibraryError> {
        // A custom property alone cannot require rewriting a pin or its side streams.
        let mut plain;
        let new = if new.iter().any(|p| p.custom.is_some()) {
            plain = new.to_vec();
            for pin in &mut plain {
                pin.custom = None;
            }
            &plain
        } else {
            new
        };
        let changes = pin_changes(old, new);
        if changes.is_empty() {
            return Ok(());
        }
        // The records of this unit's pins, in the order they were read.
        let mut places = Vec::new();
        for (i, r) in self.records.iter().enumerate() {
            if r.pin.is_none() {
                continue;
            }
            let r = &r.raw;
            // The reader leaves out a pin that is cut off, and here it stays as it is.
            if r.kind == 1 && PinRecord::parse(&r.body).is_none() {
                continue;
            }
            if r.kind != 1 {
                return unsupported("this library stores its pins as text");
            }
            let part = r
                .body
                .get(5..7)
                .map_or(0, |b| i16::from_le_bytes([b[0], b[1]]));
            if r.body.get(7).is_some_and(|&mode| mode != 0) {
                return unsupported(
                    "the symbol has an alternate view, whose pins would no longer agree",
                );
            }
            if part <= 0 || i64::from(part) == i64::from(unit) {
                places.push((i, part <= 0));
            }
        }
        if places.len() != old.len() {
            return unsupported("the symbol's pins could not be matched with the file");
        }
        if changes.iter().any(|(i, _)| i.is_some_and(|i| places[i].1)) {
            return unsupported("a pin that all parts share cannot change");
        }
        let mut removed = Vec::new();
        let mut added = Vec::new();
        let mut nets = Vec::new();
        for (i, j) in changes {
            let written = |p: &Pin| schlib::pin(p, unit, false);
            match (i, j) {
                (Some(i), Some(j)) => {
                    let at = places[i].0;
                    let (was, is) = (&old[i], &new[j]);
                    let bad = || LibraryError::WrongFile { expected: SYMBOLS };
                    let mut o = PinRecord::parse(&self.records[at].raw.body).ok_or_else(bad)?;
                    let b = PinRecord::parse(&written(&old[i]).bytes).ok_or_else(bad)?;
                    let after = written(&new[j]);
                    let a = PinRecord::parse(&after.bytes).ok_or_else(bad)?;
                    for k in PinRecord::EDGES {
                        if b.head[k] != a.head[k] {
                            o.head[k] = a.head[k];
                        }
                    }
                    if b.kind[1] != a.kind[1] {
                        o.kind[1] = a.kind[1];
                    }
                    let foreign = was.electrical != is.electrical && schlib::foreign_type(is);
                    self.lose(loss::PIN_TYPE, usize::from(foreign));
                    let look = |p: &Pin| {
                        (
                            p.name_offset,
                            p.name_size,
                            p.number_size,
                            p.decoration_width,
                        )
                    };
                    self.lose(loss::PIN_LOOK, usize::from(look(was) != look(is)));
                    // Only the flags that differ.
                    o.kind[2] ^= b.kind[2] ^ a.kind[2];
                    if b.color != a.color {
                        o.color = a.color;
                    }
                    let ordinal = self.records[at].pin.unwrap_or_default();
                    let turned = (was.direction - is.direction).abs() > 0.0
                        && schlib::between_quarters(is.direction);
                    self.lose(loss::TURNED, usize::from(turned));
                    // Only what is written can be off.
                    let mut off = false;
                    if was.position != is.position || was.length != is.length || b.place != a.place
                    {
                        o.place = a.place;
                        self.moved.push(ordinal);
                        off |= !after.on_grid;
                        self.far += usize::from(!after.in_reach);
                    }
                    if was.description != is.description {
                        o.head.truncate(PinRecord::DESCRIPTION);
                        o.head.extend(pascal(&is.description));
                        self.renamed.push((ordinal, "DESC"));
                        self.renamed.push((ordinal, "DESCRIPTION"));
                        off |= !super::fits(&is.description);
                    }
                    if was.name != is.name {
                        o.name = a.name;
                        self.renamed.push((ordinal, "NAME"));
                        off |= !super::fits(&is.name);
                    }
                    if was.number != is.number {
                        o.number = a.number;
                        self.renamed.push((ordinal, "DESIG"));
                        self.renamed.push((ordinal, "DESIGNATOR"));
                        off |= !super::fits(&is.number);
                    }
                    if was.hidden_net != is.hidden_net {
                        nets.push((ordinal, is.hidden_net.as_deref()));
                    }
                    self.rounded += usize::from(off);
                    self.records[at].raw.body = o.write();
                }
                (Some(i), None) => removed.push(places[i].0),
                (None, Some(j)) => {
                    let is = &new[j];
                    let body = written(is);
                    self.rounded += usize::from(!body.on_grid || !body.spelled);
                    self.far += usize::from(!body.in_reach);
                    let turned = schlib::between_quarters(is.direction);
                    self.lose(loss::TURNED, usize::from(turned));
                    let mut none = schlib::Fonts::read(&Props::default());
                    let custom = schlib::pin_text(is, false, &mut none).is_some()
                        || is.decoration_width.is_some();
                    self.lose(loss::PIN_LOOK, usize::from(custom));
                    self.lose(loss::PIN_TYPE, usize::from(schlib::foreign_type(is)));
                    added.push((Raw::new(1, body.bytes), is.hidden_net.as_deref()));
                }
                (None, None) => {}
            }
        }
        removed.sort_unstable();
        let removed: Vec<usize> = removed.iter().map(|&at| self.records[at].id).collect();
        // New pins come after the last one, so that the ordinals of the others stay.
        let last = self
            .records
            .iter()
            .rposition(|r| r.pin.is_some() || r.raw.kind == 1);
        let (records, new_nets): (Vec<Raw>, Vec<Option<&str>>) = added.into_iter().unzip();
        let records = records.into_iter().map(|r| (r, None));
        let first = self.insert(last.unwrap_or(0) + 1, records);
        // The next is right behind the net of the one before it.
        for (id, net) in (first..).zip(new_nets) {
            if let (Some(net), Some(at)) = (net, self.at(id)) {
                self.set_hidden_net(at, symbol, Some(net));
            }
        }
        let removed: Vec<usize> = removed.into_iter().filter_map(|id| self.at(id)).collect();
        if !removed.is_empty() {
            self.remove(&removed);
        }
        for (ordinal, net) in nets {
            if let Some(at) = self.records.iter().position(|r| r.pin == Some(ordinal)) {
                self.set_hidden_net(at, symbol, net);
            }
        }
        Ok(())
    }

    /// The records of the drawings `old` of one unit, as they were read, and whether all parts
    /// share them. Drawings that come from other records, such as the marks of a pin, have none.
    fn drawn(&self, unit: u32, old: &[SchGraphic]) -> Vec<Option<(usize, bool)>> {
        let mode = |p: &Props, key: &str| p.int(key).unwrap_or(0);
        let shown = mode(&self.props(0), "DISPLAYMODE");
        let mut places = vec![None; old.len()];
        let mut next = 0;
        for r in self.records.iter().skip(1) {
            let Some(kind) = r.raw.record.filter(|k| rec::DRAWINGS.contains(k)) else {
                continue;
            };
            let p = r.raw.props();
            let part = p.int("OWNERPARTID").unwrap_or(-1);
            let hidden = mode(&p, "OWNERPARTDISPLAYMODE") != shown;
            if r.raw.owner.unwrap_or(0) != 0 || hidden || part > 0 && part != i64::from(unit) {
                continue;
            }
            // The reader gives them in the order of their records.
            let read = sch::graphic(kind, &p);
            let mut left = places.iter_mut().zip(old).enumerate().skip(next);
            if let Some((k, (place, _))) = left.find(|(_, (_, g))| Some(*g) == read.as_ref()) {
                *place = Some((r.id, part <= 0));
                next = k + 1;
            }
        }
        places
    }

    /// Changes the drawings of one unit, the only one when `alone`.
    fn change_body(
        &mut self,
        unit: u32,
        alone: bool,
        old: &[SchGraphic],
        new: &[SchGraphic],
    ) -> Result<(), LibraryError> {
        if old == new {
            return Ok(());
        }
        let places = self.drawn(unit, old);
        let found = |i: usize| match places.get(i).copied().flatten() {
            None => unsupported(
                "a drawing that belongs to a pin, a text or a sign of Altium's cannot change",
            ),
            Some((_, true)) if !alone => {
                unsupported("a drawing that all parts share cannot change")
            }
            Some((id, _)) => Ok(id),
        };
        let from = paired(old, new, |b, a| {
            std::mem::discriminant(&b.shape) == std::mem::discriminant(&a.shape)
        });
        let kept: HashSet<usize> = from.iter().flatten().copied().collect();
        let mut gone = Vec::new();
        for i in (0..old.len()).filter(|i| !kept.contains(i)) {
            gone.push(found(i)?);
        }
        // What is drawn later covers what is there: each goes behind the one before it.
        let first = places.iter().flatten().next().map(|(id, _)| *id);
        let mut last = None;
        for (a, i) in new.iter().zip(from) {
            let b = i.and_then(|i| old.get(i));
            if b == Some(a) {
                last = i.and_then(|i| places[i]).map(|(id, _)| id).or(last);
                continue;
            }
            let before = i.map(found).transpose()?;
            if let Some((b, at)) = b.zip(before.and_then(|id| self.at(id)))
                && self.resize(at, b, a)
            {
                last = before;
                continue;
            }
            let Some(record) = schlib::graphic(a) else {
                self.lose(loss::INVISIBLE, 1);
                gone.extend(before);
                continue;
            };
            schlib::lost(a, |what, n| self.lose(what, n));
            let record = self.placed(record, unit, before.and_then(|id| self.at(id)));
            let behind = before.or(last).and_then(|id| self.at(id)).map(|at| at + 1);
            let at = behind.or_else(|| self.at(first?)).unwrap_or(1);
            last = Some(self.insert_text(at, record, None));
            gone.extend(before);
        }
        let gone: Vec<usize> = gone.into_iter().filter_map(|id| self.at(id)).collect();
        if !gone.is_empty() {
            self.remove(&gone);
        }
        Ok(())
    }

    /// Gives the record of a drawing its place in the symbol: that of the record `at`, which it
    /// replaces, or a new one.
    fn placed(&self, record: Record, unit: u32, at: Option<usize>) -> Record {
        let old = at.map(|at| self.props(at)).unwrap_or_default();
        let mode = match at {
            Some(_) => old.int("OWNERPARTDISPLAYMODE"),
            None => self.props(0).int("DISPLAYMODE"),
        };
        let index = old.int("INDEXINSHEET").unwrap_or_else(|| {
            let all = self.records.iter();
            let used = all.filter_map(|r| r.raw.props().int("INDEXINSHEET"));
            used.max().unwrap_or(-1).saturating_add(1)
        });
        let made = || {
            let name = self.props(0).str("LIBREFERENCE").to_owned();
            super::unique_id(&format!("{name}/{index}/{}", self.next_id))
        };
        let id = old.get("UNIQUEID").map_or_else(made, str::to_owned);
        let part = old.int("OWNERPARTID").unwrap_or_else(|| unit.into());
        let record = record
            .with("IsNotAccesible", "T")
            .with("IndexInSheet", index)
            .with("OwnerPartId", part)
            .with("UniqueID", id);
        match mode {
            Some(mode) if mode != 0 => record.with("OwnerPartDisplayMode", mode),
            _ => record,
        }
    }

    /// Changes the size of the plain rectangle that is record `at` when that is all that differs.
    /// Everything else in the record stays.
    fn resize(&mut self, at: usize, before: &SchGraphic, after: &SchGraphic) -> bool {
        let Shape::Rect {
            min,
            max,
            corner_radius: 0,
        } = after.shape
        else {
            return false;
        };
        let moved = SchGraphic {
            shape: before.shape.clone(),
            ..after.clone()
        };
        let plain = matches!(
            before.shape,
            Shape::Rect {
                corner_radius: 0,
                ..
            }
        );
        if !plain || moved != *before {
            return false;
        }
        // Its two corners keep their sides.
        let p = self.props(at);
        let (p, q) = (record_point(&p, "LOCATION"), record_point(&p, "CORNER"));
        let (left, low) = (p.x <= q.x, p.y <= q.y);
        let corner = |left: bool, low: bool| {
            Point::new(
                if left { min.x } else { max.x },
                if low { min.y } else { max.y },
            )
        };
        for (key, p) in [
            ("Location", corner(left, low)),
            ("Corner", corner(!left, !low)),
        ] {
            let written = Record::default().point(key, p);
            let written = Props::parse(&written.0);
            for axis in ["X", "Y", "X_Frac", "Y_Frac"] {
                let key = format!("{key}.{axis}");
                let value = written.get(&key.to_ascii_uppercase());
                self.records[at].raw.set(&key, value);
            }
        }
        true
    }

    /// A displayed value can be the result of a plain parameter reference. Follow the
    /// original records, since the reader resolves both fields and properties for display.
    /// Never infer the source of a concatenation or overwrite a separate edit to the source.
    fn value_source(
        &self,
        before: &SchSymbol,
        after: &SchSymbol,
    ) -> Option<(usize, HashSet<String>)> {
        if before.value.starts_with('=') || after.value.is_empty() || after.value.starts_with('=') {
            return None;
        }
        let unique = |name: &str| {
            let mut matches = self.own(41).filter_map(|i| {
                let p = self.props(i);
                (fold(p.str("NAME")) == name).then_some((i, p))
            });
            let found = matches.next()?;
            matches.next().is_none().then_some(found)
        };
        let mut key = "COMMENT".to_owned();
        let mut names = HashSet::new();
        loop {
            let (i, p) = unique(&key)?;
            let name = p.str("NAME");
            let wanted = after.properties.get(name)?;
            if !names.insert(name.to_owned())
                || before.properties.get(name)? != &before.value
                || (wanted != &before.value && wanted != &after.value)
            {
                return None;
            }
            let text = p.str("TEXT");
            let Some(next) = text.strip_prefix('=') else {
                let writable = !matches!(p.int("READONLYSTATE"), Some(2 | 3));
                return (names.len() > 1 && writable && text == before.value).then_some((i, names));
            };
            let next = next.trim();
            if next.is_empty() || next.starts_with('\'') || next.contains('+') {
                return None;
            }
            key = fold(next);
        }
    }

    /// Changes the texts: designator, comment, description and parameters.
    fn change_fields(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let designator = self.own(34).next();
        if before.designator != after.designator
            && let Some(i) = designator
        {
            self.set(i, "Text", Some(&after.designator));
        }
        let mut changed: BTreeMap<&str, Option<&str>> = BTreeMap::new();
        for (key, value) in &after.properties {
            if before.properties.get(key) != Some(value) {
                changed.insert(key, Some(value));
            }
        }
        for key in before.properties.keys() {
            if !after.properties.contains_key(key) {
                changed.insert(key, None);
            }
        }
        if before.value != after.value {
            if let Some((i, linked)) = self.value_source(before, after) {
                // Callers can also mirror the displayed value into the linked properties.
                changed.retain(|name, _| !linked.contains(*name));
                self.set(i, "Text", Some(&after.value));
            } else {
                changed.insert("Comment", Some(&after.value));
            }
        }
        for (key, value) in changed {
            // What the reader takes from the component's own record.
            let own = match key {
                "DESIGNITEMID" => Some("DesignItemId"),
                "SOURCELIBRARYNAME" => Some("SourceLibraryName"),
                "LIBRARYPATH" => Some("LibraryPath"),
                _ => None,
            };
            if let Some(own) = own {
                self.set(0, own, value.or(Some("*")));
                continue;
            }
            let found = self.parameters(key, before);
            // A parameter can be called `Description` too.
            if key.eq_ignore_ascii_case("componentdescription")
                || key == "description"
                || key.eq_ignore_ascii_case("description") && found.is_empty()
            {
                let value = value.filter(|v| !v.is_empty());
                self.set(0, "ComponentDescription", value);
                continue;
            }
            match (found.last(), value) {
                (Some(&i), Some(value)) => self.set(i, "Text", Some(value)),
                (Some(_), None) => {
                    // The reader's own copy of a datasheet that stays.
                    let mut left = after.properties.keys();
                    if key != "datasheet" || !left.any(|k| k.eq_ignore_ascii_case(key)) {
                        self.remove(&found);
                    }
                }
                (None, Some(value)) => {
                    let after_last = self.own(41).chain(self.own(34)).max();
                    let at = after_last.map_or(self.records.len(), |i| i + 1);
                    let name = schlib::symbol_name(after);
                    self.insert_text(at, schlib::parameter(name, key, value), None);
                }
                (None, None) => {}
            }
        }
        self.compare_fields(before, after);
    }

    /// Counts the changes to fields that their properties do not hold.
    fn compare_fields(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let value_of = |s: &SchSymbol, f: &Field| match f.name.as_str() {
            "Designator" => Some(s.designator.clone()),
            "Comment" => Some(s.value.clone()),
            name => s.properties.get(name).cloned(),
        };
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for f in after.fields.iter().filter(|f| !f.name.is_empty()) {
            // Several can share a name; they are in the order of the file.
            let nth = seen.entry(&f.name).or_default();
            let mut old = before.fields.iter().filter(|o| o.name == f.name);
            let old = old.nth(*nth);
            *nth += 1;
            let Some(old) = old else {
                self.lose(loss::FIELD_LOOK, usize::from(f.text.visible));
                continue;
            };
            let mut same_text = f.clone();
            same_text.text.text.clone_from(&old.text.text);
            self.lose(loss::FIELD_LOOK, usize::from(same_text != *old));
            let kept = f.text.text == old.text.text || value_of(after, f) != value_of(before, f);
            self.lose(loss::FIELD_ALONE, usize::from(!kept));
        }
    }

    /// Changes whether the part is on the board and in the bill of materials.
    fn change_kind(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let flags = |s: &SchSymbol| (s.exclude_from_bom, s.exclude_from_board);
        if flags(before) != flags(after) {
            for (key, kind) in schlib::component_kind(after) {
                let kind = kind.map(|k| k.to_string());
                self.set(0, key, kind.as_deref());
            }
        }
        self.lose(
            loss::UNPOPULATED,
            usize::from(before.do_not_populate != after.do_not_populate),
        );
        let placed = |s: &SchSymbol| (s.position, s.rotation, s.mirror_x, s.mirror_y);
        self.lose(
            loss::SYMBOL_MOVED,
            usize::from(placed(before) != placed(after)),
        );
    }

    /// The models of a type.
    fn models(&self, wanted: &str) -> Vec<usize> {
        let models = (0..self.records.len()).filter(|&i| {
            self.records[i].raw.record == Some(45)
                && self.props(i).str("MODELTYPE").eq_ignore_ascii_case(wanted)
        });
        models.collect()
    }

    /// The footprint model that counts: the current one, else the first.
    fn footprint_model(&self) -> Option<usize> {
        let models = self.models("PCBLIB");
        let named = |i: &usize| !matches!(self.props(*i).str("MODELNAME").trim(), "" | "*");
        // As the reader takes them: the last current one that has a name.
        let current = |i: &&usize| named(i) && self.props(**i).bool("ISCURRENT");
        let mut any = models.iter();
        let first = any.clone().find(|i| named(i)).or(models.first());
        any.rfind(current).or(first).copied()
    }

    /// Writes the pin to pad map of the footprint again when it changed, or when another
    /// footprint is current now.
    fn change_map(&mut self, before: &SchSymbol, after: &SchSymbol, switched: bool) {
        let map = schlib::pin_map(after);
        if schlib::pads_of_pins(before).ne(schlib::pads_of_pins(after)) {
            self.lose(loss::MAP_SHARED, schlib::conflicting_maps(after, &map));
        }
        if !switched && schlib::pin_map(before) == map {
            return;
        }
        let mapped = map.iter().any(|(pin, pads)| pads[..] != [*pin]);
        let Some(model) = self.footprint_model() else {
            self.lose(loss::MAP_ALONE, usize::from(mapped));
            return;
        };
        let list = self.children(model, 46).first().copied();
        let rows = list.map_or_else(Vec::new, |list| self.children(list, 47));
        if rows.is_empty() && !mapped {
            return;
        }
        let list = if let Some(list) = list {
            self.records[list].id
        } else {
            let owner = Some(self.records[model].id);
            let list = Record::default()
                .with("RECORD", 46)
                .with("OwnerIndex", model);
            self.insert_text(model + 1, list, owner)
        };
        if !rows.is_empty() {
            self.remove(&rows);
        }
        let Some(at) = self.at(list) else { return };
        let mut changed = 0;
        let rows: Vec<_> = map
            .iter()
            .map(|(pin, pads)| {
                let mut row = schlib::map_row(at, pin, pads);
                changed += row.1;
                row.0.push(0);
                (Raw::new(0, row.0), Some(list))
            })
            .collect();
        self.insert(at + 1, rows);
        self.lose(loss::SEPARATORS, changed);
    }

    /// Removes the footprints other than the current one that `after` no longer has, and gives those that it has more.
    /// `added` is a current one that the symbol will get.
    fn change_other_footprints<'a>(
        &mut self,
        before: &SchSymbol,
        after: &'a SchSymbol,
        added: &'a str,
    ) -> Vec<&'a str> {
        if before.alternate_footprints == after.alternate_footprints {
            return Vec::new();
        }
        let current = self.footprint_model();
        let name = |s: &Self, i: usize| s.props(i).str("MODELNAME").to_owned();
        let own = current.map_or_else(|| added.to_owned(), |i| name(self, i));
        let mut wanted: Vec<&str> = if owns_colons(before) {
            let all = after.alternate_footprints.iter().map(String::as_str);
            all.collect()
        } else {
            schlib::other_footprints(after, "")
        };
        wanted.retain(|name| *name != own);
        if own.is_empty() {
            self.lose(loss::FOOTPRINTS_ALONE, wanted.len());
            wanted.clear();
        }
        let models = self.models("PCBLIB").into_iter();
        let others: Vec<_> = models
            .filter(|i| Some(*i) != current)
            .map(|i| (i, name(self, i)))
            .collect();
        let gone = others.iter().filter(|(_, name)| !wanted.contains(&&**name));
        let gone: Vec<_> = gone.map(|(i, _)| *i).collect();
        wanted.retain(|name| others.iter().all(|(_, there)| there != name));
        if !gone.is_empty() {
            self.remove(&gone);
        }
        wanted
    }

    /// Changes the footprints and the simulation model.
    fn change_models(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let mut only = SchSymbol {
            lib_id: after.lib_id.clone(),
            ..SchSymbol::default()
        };
        // The name of a footprint that the symbol has no model for yet.
        let mut added = "";
        let mut switched = false;
        if before.footprint != after.footprint {
            let name = after.footprint.as_deref().unwrap_or_default();
            let name = if owns_colons(before) {
                name
            } else {
                schlib::bare(after, name)
            };
            let models = self.models("PCBLIB");
            let current = self.footprint_model();
            let wanted = models
                .iter()
                .copied()
                .find(|&i| Some(i) != current && self.props(i).str("MODELNAME") == name);
            match (current, wanted) {
                (Some(_), _) if name.is_empty() && after.alternate_footprints.is_empty() => {
                    self.remove(&models);
                }
                (Some(i), _) if name.is_empty() => {
                    self.remove(&[i]);
                    self.lose(loss::OTHER_FOOTPRINTS, models.len() - 1);
                }
                (Some(_), Some(wanted)) => {
                    for i in models {
                        if i != wanted && self.props(i).bool("ISCURRENT") {
                            self.set(i, "IsCurrent", None);
                        }
                    }
                    self.set(wanted, "IsCurrent", Some("T"));
                    switched = true;
                }
                (Some(i), None) => {
                    self.set(i, "ModelName", Some(name));
                    if self.props(i).has("MODELDATAFILEENTITY0") {
                        self.set(i, "ModelDatafileEntity0", Some(name));
                    }
                }
                // With its pins, for the map.
                (None, _) => {
                    added = name;
                    only.pins.clone_from(&after.pins);
                    only.other_units.clone_from(&after.other_units);
                }
            }
        }
        if added.is_empty() {
            self.change_map(before, after, switched);
        }
        if after.simulation.is_some() && before.simulation != after.simulation {
            let old = self.models("SIM");
            if !old.is_empty() {
                self.remove(&old);
            }
            only.simulation.clone_from(&after.simulation);
        }
        let others = self.change_other_footprints(before, after, added);
        if added.is_empty() && others.is_empty() && only.simulation.is_none() {
            return;
        }
        if !others.is_empty() {
            only.pins.clone_from(&after.pins);
            only.other_units.clone_from(&after.other_units);
        }
        let count = self.records.len();
        let list = (0..count).find(|&i| self.records[i].raw.record == Some(44));
        let (data, changed) = Component::models(&only, added, &others, list, count);
        self.lose(loss::SEPARATORS, changed);
        let records: Vec<_> = raw_records(&data)
            .map(|(kind, body)| {
                let raw = Raw::new(kind, body.to_vec());
                let owner = raw.owner.and_then(|o| usize::try_from(o).ok());
                let owner = owner.map(|o| match self.records.get(o) {
                    Some(r) => r.id,
                    None => self.next_id + (o - count),
                });
                (raw, owner)
            })
            .collect();
        self.insert(count, records);
    }

    /// Compares what the changed symbol reads as, `got`, with what was asked for, and counts
    /// what differs unless it is counted already.
    fn compare(&mut self, before: &SchSymbol, after: &SchSymbol, got: &SchSymbol) {
        let [pins, body, designator, value, property, footprint, flags] = DIFFERENT;
        let known = |kinds: &[Loss]| self.lost.has(kinds);
        let texts = known(&[loss::SEPARATORS]);
        // A text such as `=Value` follows another one.
        let follows = self.records.iter().any(|r| {
            matches!(r.raw.record, Some(34 | 41)) && r.raw.props().str("TEXT").starts_with('=')
        });
        let mut different = Vec::new();

        let maps = known(&[loss::MAP_SHARED, loss::MAP_ALONE]) || texts || got.footprint.is_none();
        let explained = self.rounded + self.far > 0
            || texts
            || known(&[loss::TURNED, loss::PIN_TYPE, loss::PIN_LOOK]);
        let units = |s: &SchSymbol| -> Vec<Vec<Pin>> {
            let own = std::iter::once(&s.pins).chain(s.other_units.iter().map(|u| &u.pins));
            own.map(|pins| pins.iter().map(|p| schlib::as_read(p, !maps)).collect())
                .collect()
        };
        if !explained {
            let (want, got) = (units(after), units(got));
            let n: usize = want
                .iter()
                .zip(&got)
                .map(|(w, g)| pin_changes(g, w).len())
                .sum();
            different.push((pins, n + usize::from(want.len() != got.len())));
        }
        // Other drawings can be the symbols of a pin, which go where the pin goes.
        let rects = |s: &SchSymbol| -> Vec<[Coord; 4]> {
            let others = s.other_units.iter().flat_map(|u| &u.graphics);
            let all = s.graphics.iter().chain(others).map(|g| &g.shape);
            let sides = all.filter_map(|s| match s {
                Shape::Rect {
                    min,
                    max,
                    corner_radius: 0,
                } => Some([min.x, min.y, max.x, max.y]),
                _ => None,
            });
            sides.collect()
        };
        let (want, is) = (rects(after), rects(got));
        let near = |(a, b): (&[Coord; 4], &[Coord; 4])| {
            a.iter().zip(b).all(|(a, b)| (a - b).abs() <= FINEST)
        };
        let same = want.len() == is.len() && want.iter().zip(&is).all(near);
        different.push((body, usize::from(!same)));
        if !texts {
            let changed = |b: &str, a: &str, g: &str| a != g && (a != b || !follows);
            let n = changed(&before.designator, &after.designator, &got.designator);
            different.push((designator, usize::from(n)));
            let n = changed(&before.value, &after.value, &got.value);
            different.push((value, usize::from(n)));
            let mut n = 0;
            let keys = before.properties.keys().chain(after.properties.keys());
            for key in keys.collect::<BTreeSet<_>>() {
                let of = |s: &SchSymbol| s.properties.get(key).cloned();
                let (b, a) = (of(before), of(after));
                // Altium has one description, which the reader gives in lower case.
                let g = if key.eq_ignore_ascii_case("description") {
                    let mut all = got.properties.iter();
                    let same = |(k, v): &(&String, &String)| {
                        k.eq_ignore_ascii_case(key) && Some(*v) == a.as_ref()
                    };
                    all.find(same).map(|(_, v)| v.clone()).or_else(|| of(got))
                } else {
                    of(got)
                };
                // The reader's own copies, and what the component's record holds, where empty
                // is not there.
                let copy = ["datasheet", "description"].contains(&key.as_str());
                let own = copy
                    || [
                        "COMPONENTDESCRIPTION",
                        "DESIGNITEMID",
                        "SOURCELIBRARYNAME",
                        "LIBRARYPATH",
                    ]
                    .contains(&key.as_str())
                    || key.eq_ignore_ascii_case("description");
                let empty = |v: &Option<String>| {
                    own && v.as_deref().is_none_or(|v| v.is_empty() || v == "*")
                };
                let wrong = a != g && !(empty(&a) && empty(&g));
                n += usize::from(wrong && (a != b || !own && !follows));
            }
            different.push((property, n));
            let none = |s: &SchSymbol| s.footprint.clone().filter(|f| !f.is_empty());
            let kept = none(after).is_none_or(|a| {
                let bare = schlib::bare(after, &a);
                none(got).is_some_and(|g| g == a || g == bare)
            });
            let others = |s: &SchSymbol| -> Vec<String> {
                let own = none(got).unwrap_or_default();
                let names = schlib::other_footprints(s, &own).into_iter();
                names.map(str::to_owned).collect()
            };
            let kept = kept
                && (before.alternate_footprints == after.alternate_footprints
                    || known(&[loss::FOOTPRINTS_ALONE])
                    || others(after) == others(got));
            different.push((footprint, usize::from(!kept)));
        }
        let of = |s: &SchSymbol| (s.exclude_from_bom, s.exclude_from_board);
        different.push((flags, usize::from(of(after) != of(got))));
        for (what, n) in different {
            self.lose(what, n);
        }
    }
}

/// A point of a text record.
fn record_point(p: &Props, key: &str) -> Point {
    let one = |axis: &str| {
        let key = format!("{key}.{axis}");
        let part = |k: &str| p.int(k).unwrap_or(0) as f64;
        let units = part(&key) + part(&format!("{key}_FRAC")) / 100_000.0;
        crate::props::snap_nm(units * schlib::UNIT as f64)
    };
    Point::new(one("X"), one("Y"))
}

/// Whether the names of a symbol in an Altium library are known to have colons of their own.
fn owns_colons(s: &SchSymbol) -> bool {
    s.lib_id.contains(':') || s.footprint.as_deref().is_some_and(|f| f.contains(':'))
}

impl SymbolLibrary {
    /// Changes the symbol `name` into `after`, a changed copy of what the reader gives. Only what differs is
    /// written; everything else in the library stays as it is. A new `lib_id` renames the symbol. Gives back the
    /// changes that the file does not take, such as the place of a field.
    ///
    /// # Errors
    /// When there is no such symbol, the new name is taken, or the change is to a text or an image, or
    /// to pins and drawings that several parts or views of the symbol share.
    pub fn update(
        &mut self,
        name: &str,
        after: &SchSymbol,
    ) -> Result<Vec<Diagnostic>, LibraryError> {
        self.change(name, after).map(|(_, diagnostics)| diagnostics)
    }

    /// As [`Self::update`], with the name that the symbol has now.
    pub(crate) fn change(
        &mut self,
        name: &str,
        after: &SchSymbol,
    ) -> Result<(String, Vec<Diagnostic>), LibraryError> {
        let mut file = self.file.clone();
        let item = self.items.get(name)?;
        let old = item.storage.clone();
        let (item, diagnostics) = changed_symbol(&mut file, &self.items, item, after)?;
        let name = item.name.clone();
        self.items.set(&old, item);
        self.file = file;
        Ok((name, diagnostics))
    }

    /// Removes the symbol `name`.
    ///
    /// # Errors
    /// When there is no such symbol.
    pub fn remove(&mut self, name: &str) -> Result<(), LibraryError> {
        let bad = || LibraryError::WrongFile { expected: SYMBOLS };
        let item = self.items.get(name)?;
        let records = self.records(&item.storage);
        let header = self.file.stream("FileHeader").ok_or_else(bad)?;
        let header = schlib::shorter_header(header, &item.name, records).ok_or_else(bad)?;
        self.file.set_stream("FileHeader", header);
        self.file.remove(&item.storage);
        set_symbol_keys(&mut self.file, &item.name, None);
        self.items.remove(&item.storage);
        Ok(())
    }
}

/// Changes the symbol `item` of `streams`. Gives its new storage and name, and the report.
fn changed_symbol(
    streams: &mut Writer,
    items: &Items,
    item: Stored,
    after: &SchSymbol,
) -> Result<(Stored, Vec<Diagnostic>), LibraryError> {
    let bad = || LibraryError::WrongFile { expected: SYMBOLS };
    let Stored {
        mut storage, name, ..
    } = item;
    let name = name.as_str();
    let read = store::read_stored_symbol(streams, &storage)?;
    let before = &read
        .ok_or_else(|| LibraryError::Missing(name.to_owned()))?
        .item;
    // The name in the file is Altium's own, whatever it looks like.
    let given = if after.lib_id == name || owns_colons(before) {
        &after.lib_id
    } else {
        schlib::bare(after, &after.lib_id)
    };
    let new_name = if after.lib_id == name {
        name.to_owned()
    } else {
        clean(schlib::or_unnamed(given))
    };
    let data = format!("{storage}/Data");
    let mut symbol = Symbol::read(streams.stream(&data).ok_or_else(bad)?);
    symbol.lose(loss::CUSTOM_PROPERTIES, schlib::custom_properties(after));
    let count = symbol.records.len();

    let mut old_units = vec![(before.unit.max(1), &before.pins, &before.graphics)];
    old_units.extend(
        before
            .other_units
            .iter()
            .map(|u| (u.unit, &u.pins, &u.graphics)),
    );
    let mut new_units = vec![(after.unit.max(1), &after.pins, &after.graphics)];
    new_units.extend(
        after
            .other_units
            .iter()
            .map(|u| (u.unit, &u.pins, &u.graphics)),
    );
    if old_units
        .iter()
        .map(|u| u.0)
        .ne(new_units.iter().map(|u| u.0))
    {
        return unsupported("parts cannot be added or removed in place");
    }
    // The model reader leaves SIM connections in their native records. Keeping
    // them across a renumber or removal could silently connect the wrong pin.
    if after.simulation.is_none()
        && !symbol.models("SIM").is_empty()
        && old_units.iter().zip(&new_units).any(|(old, new)| {
            old.1.len() > new.1.len() || old.1.iter().zip(new.1).any(|(a, b)| a.number != b.number)
        })
    {
        return unsupported(
            "supply a simulation mapping when removing or renumbering pins of a symbol with a SIM model",
        );
    }
    let drawn = |s: &SchSymbol| -> Vec<Field> {
        let texts = s.fields.iter().filter(|f| f.name.is_empty());
        texts.cloned().collect()
    };
    if before.images != after.images
        || before.text_boxes != after.text_boxes
        || drawn(before) != drawn(after)
    {
        return unsupported("the texts and images of a symbol cannot change in place");
    }
    // The drawing first: matching it needs the records as they were read.
    let alone = old_units.len() == 1;
    for (old, new) in old_units.iter().zip(&new_units) {
        symbol.change_body(old.0, alone, old.2, new.2)?;
    }
    for (old, new) in old_units.iter().zip(&new_units) {
        symbol.change_pins(&new_name, old.0, old.1, new.1)?;
    }
    symbol.change_fields(before, after);
    symbol.change_kind(before, after);
    symbol.change_models(before, after);
    if new_name != name {
        symbol.set(0, "LibReference", Some(&new_name));
        if symbol.props(0).str("DESIGNITEMID") == name {
            symbol.set(0, "DesignItemId", Some(&new_name));
        }
    }

    // The streams beside the records follow the pins' new order.
    let pins = symbol
        .records
        .iter()
        .filter(|r| r.pin.is_some() || r.raw.kind == 1);
    let order: Vec<Option<usize>> = pins.map(|r| r.pin).collect();
    let kept = order.iter().flatten().count();
    if order.len() != symbol.pins {
        symbol.set(0, "AllPinCount", Some(&order.len().to_string()));
    }
    let mut placed = order.iter().enumerate();
    let intact = kept == symbol.pins && placed.all(|(i, o)| o.is_none_or(|o| o == i));
    let ordinals: HashMap<usize, usize> = order
        .iter()
        .enumerate()
        .filter_map(|(new, old)| Some(((*old)?, new)))
        .collect();
    for stream in PIN_STREAMS {
        let path = format!("{storage}/{stream}");
        let gone: HashSet<usize> = match stream {
            "PinFrac" => symbol.moved.iter().copied().collect(),
            _ => HashSet::new(),
        };
        let texts = stream == "PinWideText" && !symbol.renamed.is_empty();
        if intact && gone.is_empty() && !texts {
            continue;
        }
        let new_ordinal = |old: usize| {
            let place = ordinals.get(&old).copied();
            place.filter(|_| !gone.contains(&old))
        };
        let Some(old) = streams.stream(&path) else {
            continue;
        };
        let edit = |old: usize, entry: &[u8]| {
            let own = symbol.renamed.iter().filter(|(i, _)| texts && *i == old);
            let keys: Vec<&str> = own.map(|(_, key)| *key).collect();
            if keys.is_empty() {
                Some(entry.to_vec())
            } else {
                without(entry, &keys)
            }
        };
        match renumbered(old, new_ordinal, edit) {
            Some(new) => streams.set_stream(&path, new),
            None => streams.remove(&path),
        }
    }
    let written = symbol.finish();
    streams.set_stream(&data, written);

    let gained = symbol.records.len() as i64 - count as i64;
    let header = streams.stream("FileHeader").ok_or_else(bad)?.to_vec();
    let component = symbol.props(0);
    let entry = schlib::Entry {
        description: component.str("COMPONENTDESCRIPTION"),
        ..schlib::Entry::of(after, &new_name)
    };
    if new_name != name {
        let taken = |other: &Stored| {
            other.storage != storage && other.name != name && same_name(&other.name, &new_name)
        };
        if items.iter().any(taken) {
            return Err(LibraryError::Exists(new_name));
        }
        let new = free_names(streams, &storage, &SCHLIB_ENTRIES).give(&new_name);
        streams.rename(&storage, &new);
        storage = new;
        set_symbol_keys(streams, name, Some((&new_name, &storage)));
    }
    let header = schlib::updated_header(&header, &entry, name, gained, None).ok_or_else(bad)?;
    streams.set_stream("FileHeader", header);

    // What the symbol reads as now has to be what was asked for.
    let read = store::read_stored_symbol(streams, &storage)?;
    let got = read.ok_or_else(bad)?.item;
    if got.lib_id != new_name {
        return unsupported("the symbol cannot be renamed in place");
    }
    symbol.compare(before, after, &got);

    let mut diagnostics: Vec<_> = symbol.lost.diagnostics(&new_name).collect();
    diagnostics.extend(schlib::pin_notes(&new_name, symbol.rounded, symbol.far));
    if after.lib_id != name {
        diagnostics.extend(schlib::name_note(given, &new_name));
    }
    Ok((Stored::new(storage, new_name), diagnostics))
}

/// Rewrites a symbol library's list of names that are not their storage's: without `old`, and
/// with the new name and storage when they differ.
pub(super) fn set_symbol_keys(streams: &mut Writer, old: &str, new: Option<(&str, &str)>) {
    let mut keys = Vec::new();
    if let Some(data) = streams.stream("SectionKeys") {
        let p = blocks(data).next().map(Props::parse);
        let p = p.unwrap_or_default();
        // The count comes from the file; the record cannot list more than its keys.
        for i in 0..p.int("KEYCOUNT").unwrap_or(0).min(p.len() as i64) {
            if let Some(name) = p.get(&format!("LIBREF{i}")) {
                let storage = p.str(&format!("SECTIONKEY{i}"));
                keys.push((name.to_owned(), storage.to_owned()));
            }
        }
    }
    let count = keys.len();
    keys.retain(|(n, _)| n != old);
    let long = new.filter(|(name, storage)| name != storage);
    keys.extend(long.map(|(n, s)| (n.to_owned(), s.to_owned())));
    if keys.is_empty() {
        streams.remove("SectionKeys");
    } else if count != keys.len() || long.is_some() {
        streams.set_stream("SectionKeys", schlib::section_keys(&keys));
    }
}

// ---------------------------------------------------------------- footprints

/// One primitive of a footprint: its kind and its blocks.
#[derive(Clone, PartialEq)]
pub(super) struct Primitive {
    pub(super) kind: u8,
    pub(super) blocks: Vec<Vec<u8>>,
}

/// Why the primitives of a footprint cannot be told apart.
pub(super) enum Damage {
    /// One of a kind this crate does not know.
    Unknown,
    /// One runs past the end of the data.
    Cut,
}

/// Splits a footprint's `Data` stream into its name and its primitives.
pub(super) fn primitives(data: &[u8]) -> Result<(Vec<u8>, Vec<Primitive>), Damage> {
    let mut data = data;
    let name = take_block(&mut data).ok_or(Damage::Cut)?.to_vec();
    let mut out = Vec::new();
    while let Some((&kind, rest)) = data.split_first() {
        data = rest;
        let count = match kind {
            2 => 6,
            5 => 2,
            1 | 3 | 4 | 6 | 11 | 12 => 1,
            _ => return Err(Damage::Unknown),
        };
        let blocks = (0..count).map(|_| take_block(&mut data).map(<[u8]>::to_vec));
        out.push(Primitive {
            kind,
            blocks: blocks.collect::<Option<_>>().ok_or(Damage::Cut)?,
        });
    }
    Ok((name, out))
}

/// A footprint's `Data` stream of these primitives.
pub(super) fn primitive_data(name: &[u8], records: &[Primitive]) -> Vec<u8> {
    let mut out = Vec::new();
    block(&mut out, name);
    for r in records {
        out.push(r.kind);
        for b in &r.blocks {
            block(&mut out, b);
        }
    }
    out
}

/// The margin for both axes of a pad that has two, which a pad alone cannot hold: the smaller one, unless that
/// closes an opening that the two leave.
fn one_paste_margin(pad: &Pad) -> Option<Coord> {
    let side = [Side::Top, Side::Bottom]
        .into_iter()
        .find(|&side| pad.has_paste(side))?;
    let (x, y) = pad.paste_margins(&pad.surface_geometry(side));
    if x == y {
        return None;
    }
    let (w, h) = (pad.size.width, pad.size.height);
    let open = |length: Coord, margin: Coord| length.saturating_add(margin.saturating_mul(2)) > 0;
    let small = x.min(y);
    Some(if !open(w.min(h), small) && open(w, x) && open(h, y) {
        x.max(y)
    } else {
        small
    })
}

/// The one record of a pad drawn by one, and what it cannot hold.
fn pad_record(
    board: &Board,
    pad: &Pad,
    layers: Layers,
) -> Result<(Primitive, Vec<Diagnostic>), LibraryError> {
    let plain = !matches!(
        pad.shape,
        PadShape::Custom { .. } | PadShape::Chamfered { .. } | PadShape::Trapezoid { .. }
    );
    if plain && pad.layer_overrides.is_empty() {
        let alone = Board {
            pads: vec![pad.clone()],
            components: board.components.iter().take(1).cloned().collect(),
            ..Board::default()
        };
        let mut alone = alone;
        let mut lost = Losses::default();
        if let Some(margin) = one_paste_margin(pad) {
            (alone.pads[0].paste_margin, alone.pads[0].paste_margin_ratio) = (Some(margin), None);
            lost.add(loss::PASTE_MARGINS, 1);
        }
        for c in &mut alone.components {
            c.models.clear();
        }
        let name = footprint_name(&alone, 0);
        let made = Parts::new(&alone, &name, (name.clone(), name.clone()), 0, layers);
        let (_, records) = primitives(&made.data).map_err(|_| bad_footprints())?;
        let mut records = records.into_iter();
        if let Some(own) = records.next().filter(|r| r.kind == kind::PAD) {
            let mut notes = made.diagnostics;
            // A new library has regions for these.
            let openings = records.len();
            lost.add(loss::OPENINGS, openings);
            notes.extend(lost.diagnostics(&name));
            return Ok((own, notes));
        }
    }
    unsupported(format!(
        "pad {} has a shape that cannot change in place",
        pad.number
    ))
}

/// Fields of a pad that belong together, as block, offset and size. When one changed, all are
/// written, since the file can hold the others in another way than this crate writes them: a
/// surface pad saved by Altium is marked as not plated, and a margin can be the default one.
type Group = &'static [(usize, usize, usize)];
const GROUPS: [Group; 5] = [
    // Layer, hole, plating; then the hole's shape, slot and offsets from the copper.
    &[
        (4, 0, 1),
        (4, 45, 4),
        (4, 60, 1),
        (4, super::PAD_LAYER_ID.start, 4),
        (5, 262, 269),
    ],
    // Sizes, shapes and the kind of pad stack; sizes, shapes and corners by layer.
    &[
        (4, 21, 24),
        (4, 49, 3),
        (4, 62, 1),
        (5, 0, 261),
        // The enable byte precedes the 32 alternate shapes and 32 radii.
        (5, 531, 65),
        (5, 640, 10),
    ],
    // Paste and mask expansion, each with its mode.
    &[(4, 86, 4), (4, 101, 1)],
    &[(4, 90, 4), (4, 102, 1)],
    &[(4, PACKAGE_LENGTH.start, 4), (4, PACKAGE_DELAY.start, 8)],
];
/// Where a pad's place, rotation and flags are in its geometry block, and in its
/// size-and-shape block the shape of the hole and the offsets of the copper by layer, first
/// all of X.
const PLACE: usize = 13;
const ROTATION: Range<usize> = 52..60;
const HOLE: usize = 45;
const STACK_MODE: usize = 62;
const PAD_FLAGS: usize = 1;
const HOLE_SHAPE: usize = 262;
const OFFSETS: [usize; 2] = [275, 403];

fn int(data: &[u8], at: usize) -> i32 {
    data.get(at..)
        .and_then(|d| d.first_chunk::<4>())
        .map_or(0, |b| i32::from_le_bytes(*b))
}

/// Whether a size-and-shape block says no more than the geometry block does.
fn plain_stack(s: &[u8]) -> bool {
    let zero = |r: Range<usize>| s.get(r).is_none_or(|b| b.iter().all(|&b| b == 0));
    zero(262..267) && zero(275..531) && zero(564..596) && s.get(532).is_none_or(|&a| a != 9)
}

/// Changes the record `o` of a pad into `pad`, by what differs between the records this crate
/// makes of the pad as it was, `b`, and as it should be, `a`.
fn change_pad(
    o: &mut Primitive,
    b: &Primitive,
    a: &Primitive,
    pad: &Pad,
) -> Result<(), LibraryError> {
    if b.blocks[0] != a.blocks[0] {
        o.blocks[0].clone_from(&a.blocks[0]);
    }
    if o.blocks[4].len() < 61 {
        return unsupported("this library's pads are of an old version");
    }
    let mut both = [b.clone(), a.clone()];
    let [old, new] = &mut both;
    if old.blocks[4].len() != new.blocks[4].len() {
        // One of them has a pin package length, for which older records have no room.
        let end = old.blocks[4].len().max(new.blocks[4].len());
        for g in [old, new] {
            g.blocks[4].resize(end, 0);
        }
        let own = &mut o.blocks[4];
        if own.len() < end {
            // The declared extension can be followed by separate thermal records.
            // Growing it over them would turn those records into package data.
            if own.len() > 176 && int(own, 172) != (own.len() - 176) as i32 {
                return unsupported("cannot extend a pad with extra records after its header");
            }
            super::extend_pad_geometry(own);
        }
    }
    let [old, new] = &both;
    let by_layer = o.blocks[5].len() >= 596;
    if !by_layer && old.blocks[5] != new.blocks[5] && !plain_stack(&new.blocks[5]) {
        o.blocks[5].clone_from(&new.blocks[5]);
    }
    // A square hole reads as a round one, and stays square when it only gets another size.
    let round =
        |p: &Primitive| p.blocks[5].get(HOLE_SHAPE) == Some(&0) && int(&p.blocks[4], HOLE) > 0;
    let square = by_layer && o.blocks[5][HOLE_SHAPE] == 1 && round(old) && round(new);
    for group in GROUPS {
        let field = |p: &Primitive, (block, at, size): (usize, usize, usize)| {
            p.blocks[block].get(at..at + size).map(<[u8]>::to_vec)
        };
        if group.iter().all(|&f| field(old, f) == field(new, f)) {
            continue;
        }
        for &(block, at, size) in group {
            if block == 5 && !by_layer {
                continue;
            }
            // Some versions end the blocks earlier.
            let to = o.blocks[block].get_mut(at..at + size);
            if let (Some(to), Some(from)) = (to, field(new, (block, at, size))) {
                to.copy_from_slice(&from);
            }
        }
    }
    if square {
        o.blocks[5][HOLE_SHAPE] = 1;
    }
    let tents = TENT_TOP | TENT_BOTTOM;
    let turned = old.blocks[4][ROTATION] != new.blocks[4][ROTATION];
    let flags = [old, new].map(|p| p.blocks[4][PAD_FLAGS] & tents);
    let own = &mut o.blocks[4];
    if flags[0] != flags[1] {
        own[PAD_FLAGS] = own[PAD_FLAGS] & !tents | flags[1];
    }
    if turned {
        own[ROTATION].copy_from_slice(&new.blocks[4][ROTATION]);
    }

    // The record holds the hole's place, or that of a surface pad before its copper is offset;
    // the model holds the copper's.
    let rotation = own[ROTATION].first_chunk::<8>();
    let rotation = normalize_degrees(rotation.map_or(0.0, |b| f64::from_le_bytes(*b)));
    let face = match (own.get(STACK_MODE).copied().unwrap_or(0), own[0]) {
        (0, _) | (_, 1 | 74) => 0,
        (_, 32) => 31,
        (1, _) => 1,
        (_, layer) => usize::from(layer).clamp(1, 32) - 1,
    };
    let units = |data: &[u8], at: usize| crate::pcb::units(i64::from(int(data, at)));
    let offset = if o.blocks[5].len() >= 596 {
        let [x, y] = OFFSETS.map(|at| units(&o.blocks[5], at + 4 * face));
        Point::new(x, y).rotated(Point::ZERO, rotation)
    } else {
        Point::ZERO
    };
    let own = &mut o.blocks[4];
    if Point::new(units(own, PLACE), units(own, PLACE + 4)) + offset != pad.position {
        let place = pad.position - offset;
        own[PLACE..PLACE + 4].copy_from_slice(&iu(place.x).to_le_bytes());
        own[PLACE + 4..PLACE + 8].copy_from_slice(&iu(place.y).to_le_bytes());
    }
    Ok(())
}

/// Whether two lengths are the same in Altium's units of 2.54 nm, after a rounding or two.
fn near(a: Coord, b: Coord) -> bool {
    a.abs_diff(b) <= 5
}

/// Whether two directions of a slot are the same: it has no beginning, so half a turn is none.
fn same_line(a: f64, b: f64) -> bool {
    let apart = normalize_degrees(a - b) % 180.0;
    apart.min(180.0 - apart) < 1e-6
}

/// Whether the pad `got` of the file is where `want` should be, and connects the same.
fn same_place(got: &Pad, want: &Pad) -> bool {
    let holes = match (&got.drill, &want.drill) {
        (None, None) => true,
        (Some(g), Some(w)) => {
            near(g.diameter, w.diameter)
                && near(g.offset.x, w.offset.x)
                && near(g.offset.y, w.offset.y)
                && near(g.slot_length.unwrap_or(0), w.slot_length.unwrap_or(0))
                && (w.slot_length.is_none() || same_line(g.slot_rotation, w.slot_rotation))
        }
        _ => false,
    };
    let turned = normalize_degrees(got.rotation - want.rotation);
    near(got.position.x, want.position.x)
        && near(got.position.y, want.position.y)
        && turned.min(360.0 - turned) < 1e-6
        && (got.kind, got.copper) == (want.kind, want.copper)
        && holes
}

/// Whether the pad `got` of the file looks like `want`.
fn same_look(got: &Pad, want: &Pad) -> bool {
    let side = want.size.width.max(want.size.height);
    let short = want.size.width.min(want.size.height);
    let (size, shape) = match (&got.shape, &want.shape) {
        (PadShape::Circle, PadShape::Circle) => ([side, side], true),
        // The file has whole percents of half the shorter side.
        (PadShape::RoundRect { corner_radius: g }, PadShape::RoundRect { corner_radius: w }) => (
            [want.size.width, want.size.height],
            g.abs_diff((*w).min(short / 2)) <= short.unsigned_abs() / 200 + 5,
        ),
        // Ends of the same scale.
        (PadShape::Oval | PadShape::Circle, PadShape::Oval) => {
            ([want.size.width, want.size.height], true)
        }
        (PadShape::Oval, PadShape::RoundRect { corner_radius }) => (
            [want.size.width, want.size.height],
            *corner_radius * 200 >= short * 99,
        ),
        (PadShape::Rect, PadShape::RoundRect { corner_radius }) => (
            [want.size.width, want.size.height],
            *corner_radius * 200 <= short,
        ),
        (g, w) => ([want.size.width, want.size.height], g == w),
    };
    let paste = |p: &Pad| {
        let shown = p.paste[0] || p.paste[1];
        shown.then(|| p.paste_margin.unwrap_or(0))
    };
    let mask = |p: &Pad| (p.mask[0] || p.mask[1]).then_some(p.mask_margin).flatten();
    let margin = |g: Option<Coord>, w: Option<Coord>| match (g, w) {
        (Some(g), Some(w)) => near(g, w),
        // Without one, the rule of the library or board decides.
        (_, None) => true,
        (None, Some(_)) => false,
    };
    shape
        && near(got.size.width, size[0])
        && near(got.size.height, size[1])
        && got.number == want.number
        && got.mask == want.mask
        && got.paste == want.paste
        && margin(paste(got), paste(want))
        && margin(mask(got), mask(want))
}

/// Keep IDs and settings on their original primitives. Read complete records only:
/// the display reader tolerates a cut final block, but an edit must not rewrite one.
fn renumber_links(
    mut data: &[u8],
    header: Option<&[u8]>,
    kinds: &[u8],
    places: &[Option<u32>],
    extended: bool,
) -> Option<(Vec<u8>, u32)> {
    let mut by_kind: HashMap<u8, Vec<usize>> = HashMap::new();
    let mut out = Vec::with_capacity(data.len());
    let mut original = 0u32;
    let mut count = 0u32;
    while !data.is_empty() {
        let (size, tail) = data.split_first_chunk::<4>()?;
        let (body, rest) = tail.split_at_checked(u32::from_le_bytes(*size) as usize)?;
        data = rest;
        original += 1;
        let p = Props::parse(body);
        let old = usize::try_from(p.int("PRIMITIVEINDEX")?).ok()?;
        let mut at = old;
        if extended {
            let kind = match p
                .str("PRIMITIVEOBJECTID")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "arc" => kind::ARC,
                "pad" => kind::PAD,
                "via" => kind::VIA,
                "track" => kind::TRACK,
                "text" => kind::TEXT,
                "fill" => kind::FILL,
                "region" => kind::REGION,
                "componentbody" => kind::BODY,
                _ => return None,
            };
            // Only fall back to per-kind numbering when the absolute index cannot match.
            if kinds.get(old) != Some(&kind) {
                let positions = by_kind.entry(kind).or_insert_with(|| {
                    kinds
                        .iter()
                        .enumerate()
                        .filter_map(|(i, &k)| (kind == k).then_some(i))
                        .collect()
                });
                at = *positions.get(old)?;
            }
        }
        if let Some(new) = *places.get(at)? {
            if new as usize == old {
                block(&mut out, body);
            } else {
                let mut r = Raw::new(0, body.to_vec());
                r.set("PRIMITIVEINDEX", Some(&new.to_string()));
                block(&mut out, &r.body);
            }
            count += 1;
        }
    }
    if header.is_some_and(|n| n != original.to_le_bytes()) {
        return None;
    }
    Some((out, count))
}

/// Whether `board` has what `start` has besides pads, graphics and models, and adds to it at the end
/// only.
fn starts_with(board: &Board, start: &Board) -> bool {
    board.texts.starts_with(&start.texts)
        && board.tracks.starts_with(&start.tracks)
        && board.zones.starts_with(&start.zones)
        && board.vias.starts_with(&start.vias)
        && board.holes.starts_with(&start.holes)
        && board.outlines.starts_with(&start.outlines)
        && board.cutouts.starts_with(&start.cutouts)
}

/// The places of the drawings that go, and those that are new. One that changed is both.
fn drawings_changed<'a>(
    before: &[Graphic],
    after: &'a [Graphic],
) -> (Vec<usize>, Vec<&'a Graphic>) {
    let from = paired(before, after, |_, _| false);
    let kept: HashSet<usize> = from.iter().flatten().copied().collect();
    let gone = (0..before.len()).filter(|i| !kept.contains(i)).collect();
    let fresh = after.iter().zip(from).filter(|(_, i)| i.is_none());
    (gone, fresh.map(|(g, _)| g).collect())
}

/// The records of the drawings `gone`, where `of_graphics` has the record of every drawing.
fn drawing_records(
    records: &[Primitive],
    of_graphics: &[usize],
    gone: &[usize],
) -> Result<Vec<usize>, LibraryError> {
    let mut out: Vec<usize> = Vec::new();
    for &i in gone {
        let record = of_graphics.get(i).copied();
        let own = record.and_then(|at| records.get(at));
        let drawn = own
            .is_some_and(|r| [kind::ARC, kind::TRACK, kind::FILL, kind::REGION].contains(&r.kind));
        let Some(at) = record.filter(|_| drawn) else {
            return unsupported("a drawing that belongs to a pad or a text cannot change in place");
        };
        out.push(at);
    }
    out.sort_unstable();
    out.dedup();
    let all: HashSet<usize> = gone.iter().copied().collect();
    let shared = |(i, at): (usize, &usize)| !all.contains(&i) && out.binary_search(at).is_ok();
    if of_graphics.iter().enumerate().any(shared) {
        return unsupported(
            "a drawing that is on several layers, or has openings in the mask or paste, can only \
             change on all of them",
        );
    }
    Ok(out)
}

/// The names in `Library/Data` and where their list starts.
fn footprint_names(streams: &Writer) -> Option<(usize, Vec<String>, usize)> {
    let data = streams.stream("Library/Data")?;
    let setup = blocks(data).next().map_or(0, |b| b.len() + 4);
    let (count, mut rest) = data.get(setup..)?.split_first_chunk::<4>()?;
    let mut names = Vec::new();
    for _ in 0..u32::from_le_bytes(*count) {
        names.push(pascal_text(take_block(&mut rest)?));
    }
    Some((setup, names, data.len() - rest.len()))
}

/// Changes the name of the footprint in `storage` in the library's lists, or removes it from
/// them. Libraries of older versions of this crate can list two footprints under one name; one
/// entry is this one's.
fn set_footprint_name(
    streams: &mut Writer,
    storage: &str,
    old: &str,
    new: Option<(&str, &str)>,
) -> Option<()> {
    let (setup, mut names, end) = footprint_names(streams)?;
    if let Some(at) = names.iter().position(|n| n == old) {
        match new {
            Some((name, _)) => name.clone_into(&mut names[at]),
            None => {
                names.remove(at);
            }
        }
    }
    let mut data = streams.stream("Library/Data")?.to_vec();
    let mut list = Vec::new();
    put32(&mut list, names.len() as u32);
    for n in &names {
        block(&mut list, &pascal(n));
    }
    data.splice(setup..end, list);
    streams.set_stream("Library/Data", data);

    // Keep unrelated pairs in their original encoding, including older display names.
    let data = streams.stream("SectionKeys").unwrap_or(&[0; 4]);
    let mut c = crate::binary::Cursor::new(data);
    let mut sk = vec![0; 4];
    let mut count = 0u32;
    for _ in 0..c.u32() {
        let at = c.pos();
        let name = crate::pcb::section_name(c.block());
        let key = pascal_text(c.block());
        let pair = data.get(at..c.pos())?;
        if name != old || !same_name(&key, storage) {
            sk.extend_from_slice(pair);
            count += 1;
        }
    }
    if let Some((name, key)) = new.filter(|(name, key)| name != key) {
        block(&mut sk, &pascal(name));
        block(&mut sk, &pascal(key));
        count += 1;
    }
    sk.extend_from_slice(data.get(c.pos()..)?);
    if sk.len() == 4 {
        streams.remove("SectionKeys");
    } else {
        sk[..4].copy_from_slice(&count.to_le_bytes());
        streams.set_stream("SectionKeys", sk);
    }
    Some(())
}

/// Changes the `Parameters` of the footprint in `storage`, with the [`unicode_twins`] of what Windows-1252 cannot
/// spell.
pub(super) fn set_parameters(
    streams: &mut Writer,
    storage: &str,
    params: &[(&str, String)],
    twins: &[(&str, &str, &str)],
) {
    let path = format!("{storage}/Parameters");
    let original = streams.stream(&path).unwrap_or_default();
    let first = raw_records(original).next();
    if !params.is_empty()
        && let Some((kind, body)) = first
    {
        let mut r = Raw::new(kind, body.to_vec());
        for (key, value) in params {
            r.set(key, Some(value));
            r.set(&format!("UNICODE__{key}"), None);
            if *key == "COMPONENTKIND" {
                // Kinds of newer versions, which readers prefer.
                r.set("COMPONENTKINDVERSION2", None);
                r.set("COMPONENTKINDVERSION3", None);
            }
        }
        for (key, value) in unicode_twins(twins) {
            r.set(&key, Some(&value));
        }
        let mut updated = joined(&[r]);
        updated.extend_from_slice(&original[4 + body.len()..]);
        streams.set_stream(&path, updated);
    }
}

/// Changes the footprint's line of the table of contents, or removes it.
fn set_contents(streams: &mut Writer, old: &str, new: Option<&[(&str, String)]>) {
    const PATH: &str = "Library/ComponentParamsTOC/Data";
    let Some(old_data) = streams.stream(PATH) else {
        return;
    };
    let Some(text) = blocks(old_data).next() else {
        return;
    };
    let tail = old_data.get(4 + text.len()..).unwrap_or_default();
    // The list ends in a NUL, which belongs to no line.
    let nuls = text.iter().rev().take_while(|&&b| b == 0).count();
    let (text, end) = text.split_at(text.len() - nuls);
    let mut out = Vec::new();
    let mut found = false;
    for l in text.split_inclusive(|&b| b == b'\n') {
        let line = l.trim_ascii_end();
        if found || Props::parse(&[b"|", line].concat()).str("NAME") != old {
            out.extend_from_slice(l);
            continue;
        }
        found = true;
        let Some(changes) = new else { continue };
        let mut r = Raw::new(0, line.to_vec());
        for (key, value) in changes {
            r.set(key, Some(value));
        }
        let line = r.body.strip_suffix(b"\0").unwrap_or(&r.body);
        out.extend_from_slice(line.strip_prefix(b"|").unwrap_or(line));
        out.extend_from_slice(&l[l.trim_ascii_end().len()..]);
    }
    out.extend_from_slice(end);
    let mut data = Vec::new();
    block(&mut data, &out);
    data.extend_from_slice(tail);
    streams.set_stream(PATH, data);
}

/// The keys under which readers give a footprint's description.
const DESCRIPTIONS: [&str; 2] = ["Description", "description"];

/// The new description when either key has another text than before.
fn new_description<'a>(before: &Part, after: &'a Part) -> Option<&'a str> {
    let mut keys = DESCRIPTIONS.iter();
    let key = keys.find(|k| before.properties.get(**k) != after.properties.get(**k))?;
    Some(after.properties.get(*key).map_or("", String::as_str))
}

/// Whether the parts differ in something that a footprint in a library does not hold.
fn other_attributes(before: &Part, after: &Part) -> bool {
    let mut same = after.clone();
    same.footprint.clone_from(&before.footprint);
    same.height = before.height;
    same.net_ties.clone_from(&before.net_ties);
    same.exclude_from_bom = before.exclude_from_bom;
    same.models.clone_from(&before.models);
    for key in DESCRIPTIONS {
        same.properties.remove(key);
        if let Some(text) = before.properties.get(key) {
            same.properties.insert(key.to_owned(), text.clone());
        }
    }
    same != *before
}

/// The id of the embedded model a 3D body shows.
fn body_model(body: &Primitive) -> String {
    let props = body.blocks[0].get(18..).unwrap_or_default();
    let props = blocks(props).next().map(Props::parse);
    props.unwrap_or_default().str("MODELID").to_owned()
}

impl FootprintLibrary {
    /// Changes the footprint `name` into `after`, a changed copy of what the reader gives: its name, description,
    /// height, pads, graphics and embedded 3D models. Only what differs is written; everything else in the
    /// library stays as it is. New graphics come after the others, as [`super::pcblib`] writes them: a
    /// polyline is one track for each side. Gives back the changes that a footprint does not hold, such as a
    /// designator.
    ///
    /// # Errors
    /// When there is no such footprint, the new name is taken, or something else changed, such as
    /// its texts or the size of a pad with a shape of its own.
    pub fn update(&mut self, name: &str, after: &Board) -> Result<Vec<Diagnostic>, LibraryError> {
        self.change(name, after).map(|(_, diagnostics)| diagnostics)
    }

    /// As [`Self::update`], with the name that the footprint has now.
    pub(crate) fn change(
        &mut self,
        name: &str,
        after: &Board,
    ) -> Result<(String, Vec<Diagnostic>), LibraryError> {
        let mut file = self.file.clone();
        let item = self.items.get(name)?;
        let old = item.storage.clone();
        let (item, diagnostics) = changed_footprint(&mut file, &self.items, item, after)?;
        let name = item.name.clone();
        self.items.set(&old, item);
        self.file = file;
        Ok((name, diagnostics))
    }

    /// Removes the footprint `name`, with the 3D models only it used.
    ///
    /// # Errors
    /// When there is no such footprint, or the library's lists are damaged.
    pub fn remove(&mut self, name: &str) -> Result<(), LibraryError> {
        let Stored {
            storage, listed, ..
        } = self.items.get(name)?;
        let mut file = self.file.clone();
        // Nothing takes the place of its models.
        let own = (storage.clone(), listed.clone());
        let nothing = Board::default();
        let mut parts = Parts::new(&nothing, name, own, 0, Layers::default());
        models(&mut file, &storage, &mut parts.models, &mut parts.data)?;
        file.remove(&storage);
        set_footprint_name(&mut file, &storage, &listed, None).ok_or_else(bad_footprints)?;
        set_contents(&mut file, &listed, None);
        self.items.remove(&storage);
        self.file = file;
        Ok(())
    }
}

/// The file keeps the surviving pads in record order and appends new pads. Even an
/// unchanged pad can have a different index in the caller's list of jumper endpoints.
fn jumpers_in_file_order(
    before: &Board,
    after: &Board,
    pairs: &[Match],
) -> Result<Vec<Jumper>, LibraryError> {
    if after.jumpers.is_empty() {
        return Ok(Vec::new());
    }
    let mut order = vec![None; before.pads.len()];
    for &(old, new) in pairs {
        if let Some(i) = old {
            order[i] = new;
        } else {
            order.push(new);
        }
    }
    let mut places = vec![0; after.pads.len()];
    for (place, j) in order.into_iter().flatten().enumerate() {
        places[j] = place;
    }
    let mut groups = after.jumpers.clone();
    for group in &mut groups {
        for pad in &mut group.pads {
            let Some(&place) = places.get(*pad) else {
                return unsupported("a jumper refers to a missing pad");
            };
            *pad = place;
        }
        group.pads.sort_unstable();
    }
    Ok(groups)
}

/// Changes the footprint `item` of `streams`. Gives its new storage and names, and the report.
fn changed_footprint(
    streams: &mut Writer,
    items: &Items,
    item: Stored,
    after: &Board,
) -> Result<(Stored, Vec<Diagnostic>), LibraryError> {
    let bad = bad_footprints;
    let Stored {
        mut storage,
        mut listed,
        name,
    } = item;
    let name = name.as_str();
    let missing = || LibraryError::Missing(name.to_owned());
    let read = store::read_stored_footprint(streams, &storage)?;
    let before = &read.ok_or_else(missing)?.item;
    let (Some(old), Some(new)) = (before.components.first(), after.components.first()) else {
        return Err(missing());
    };
    if !starts_with(after, before) || !starts_with(before, after) {
        return unsupported(
            "the texts, tracks, zones, vias, holes and outlines of an Altium footprint cannot \
             change in place",
        );
    }
    let data = streams.stream(&format!("{storage}/Data")).ok_or_else(bad)?;
    let (mut own_name, mut records) = primitives(data).map_err(|_| bad())?;
    let kinds: Vec<u8> = records.iter().map(|r| r.kind).collect();
    let mut order: Vec<Option<usize>> = (0..records.len()).map(Some).collect();
    // For every record, the pad it should be, and whether something is reported about that.
    let mut asked: Vec<Option<(usize, bool)>> = vec![None; records.len()];
    let mut diagnostics = Vec::new();
    let mut lost = Losses::default();
    if other_attributes(old, new) || before.components[1..] != after.components[1..] {
        lost.add(loss::ATTRIBUTES, 1);
    }

    let pads: Vec<usize> = (0..records.len())
        .filter(|&i| records[i].kind == kind::PAD)
        .collect();
    let mut changes = align(
        &before.pads,
        &after.pads,
        |p| &p.number,
        |p| p.position,
        &|_, _| false,
    );
    let jumpers = jumpers_in_file_order(before, after, &changes)?;
    let layers = Layers::in_library(streams.stream("Library/Data").unwrap_or_default());
    keep_changes(&mut changes, &before.pads, &after.pads);
    if !changes.is_empty() && pads.len() != before.pads.len() {
        return unsupported("the footprint's pads could not be matched with the file");
    }
    let mut removed = Vec::new();
    for (i, j) in changes {
        match (i, j) {
            (Some(i), Some(j)) => {
                let (b, known) = pad_record(before, &before.pads[i], layers)?;
                let (a, mut notes) = pad_record(before, &after.pads[j], layers)?;
                notes.retain(|d| !known.contains(d));
                if b == a && notes.is_empty() {
                    lost.add(loss::PAD_NO_PLACE, 1);
                }
                asked[pads[i]] = Some((j, !notes.is_empty() || b == a));
                diagnostics.extend(notes);
                change_pad(&mut records[pads[i]], &b, &a, &after.pads[j])?;
            }
            (Some(i), None) => removed.push(pads[i]),
            (None, Some(j)) => {
                let (mut record, notes) = pad_record(before, &after.pads[j], layers)?;
                asked.push(Some((j, !notes.is_empty())));
                diagnostics.extend(notes);
                // Its id comes from the footprint's name and has to be one of its own.
                let id = super::guid(&format!("{name}/pad/{}/{j}", records.len()));
                let id = super::hex(&id.replace(['{', '}', '-'], ""));
                record.blocks[4][126..142].copy_from_slice(&id);
                records.push(record);
                order.push(None);
            }
            (None, None) => {}
        }
    }

    let pads_removed = !removed.is_empty();
    let drawings = if before.graphics == after.graphics {
        None
    } else {
        let (gone, fresh) = drawings_changed(&before.graphics, &after.graphics);
        let of_graphics = store::graphic_records(streams, &storage)?;
        let gone = drawing_records(&records, &of_graphics, &gone)?;
        removed.extend(&gone);
        // Its layers can need a role that no layer of the library has yet.
        let mut lists = streams.stream("Library/Data").ok_or_else(bad)?.to_vec();
        let roles = give_roles(&mut lists, after, streams, Some(&storage));
        streams.set_stream("Library/Data", lists);
        let only = Board {
            graphics: fresh.iter().map(|&g| g.clone()).collect(),
            components: vec![Part {
                footprint: name.to_owned(),
                ..Part::default()
            }],
            ..Board::default()
        };
        let own = (storage.clone(), listed.clone());
        let made = Parts::new(&only, name, own, 0, roles);
        diagnostics.extend(made.diagnostics);
        let (_, made) = primitives(&made.data).map_err(|_| bad())?;
        let added = made.len();
        order.extend(made.iter().map(|_| None));
        asked.extend(made.iter().map(|_| None));
        records.extend(made);
        Some((fresh.len(), added))
    };

    let mut models_noted = false;
    if old.models != new.models {
        // The reader makes one model of each body, in order.
        let bodies: Vec<usize> = (0..records.len())
            .filter(|&i| records[i].kind == kind::BODY)
            .collect();
        if bodies.len() != old.models.len() {
            return unsupported("the footprint's 3D models could not be matched with the file");
        }
        let mut fresh = new.models.clone();
        let (mut kept_ids, mut gone) = (Vec::new(), Vec::new());
        for (&body, model) in bodies.iter().zip(&old.models) {
            if let Some(same) = fresh.iter().position(|m| m == model) {
                fresh.remove(same);
                kept_ids.push(body_model(&records[body]));
            } else {
                gone.push(body);
            }
        }
        let part = Part {
            models: fresh,
            ..new.clone()
        };
        let mut lists = streams.stream("Library/Data").ok_or_else(bad)?.to_vec();
        // Bodies go beside the assembly drawing. This only reads which layer has that.
        let roles = give_roles(&mut lists, &Board::default(), streams, Some(&storage));
        let own = (storage.clone(), listed.clone());
        let mut made = Parts::of_models(before, &part, name, own, roles);
        models_noted = !made.diagnostics.is_empty();
        diagnostics.append(&mut made.diagnostics);
        // The store loses what the removed bodies showed and no other body shows. This is
        // the footprint's data only until its records are written below.
        let unused = gone
            .iter()
            .filter(|&&i| !kept_ids.contains(&body_model(&records[i])));
        let unused: Vec<u8> = unused
            .flat_map(|&i| records[i].blocks[0].iter().copied())
            .collect();
        streams.set_stream(&format!("{storage}/Data"), unused);
        removed.extend(gone);
        // This can change the ids of the models, to be unique.
        models(streams, &storage, &mut made.models, &mut made.data)?;
        let (_, made_records) = primitives(&made.data).map_err(|_| bad())?;
        for r in made_records.into_iter().filter(|r| r.kind == kind::BODY) {
            records.push(r);
            order.push(None);
            asked.push(None);
        }
    }
    let removed_any = !removed.is_empty();
    removed.sort_unstable();
    for at in removed.into_iter().rev() {
        records.remove(at);
        order.remove(at);
        asked.remove(at);
    }

    let mut name_notes = Vec::new();
    let new_name = &if new.footprint == name {
        name.to_owned()
    } else if new.footprint.is_empty() {
        name_notes.push("a footprint needs a name, so it keeps this one".to_owned());
        name.to_owned()
    } else {
        let new_name = clean(&new.footprint);
        if new_name != new.footprint {
            name_notes.push(SEPARATORS_IN_NAME.to_owned());
        }
        new_name
    };
    let old_listed = listed.clone();
    let mut new_storage = storage.clone();
    if new_name != name {
        if items
            .find(new_name)
            .is_some_and(|other| other.storage != storage)
        {
            return Err(LibraryError::Exists(new_name.clone()));
        }
        let mut names = free_names(streams, &storage, &PCBLIB_ENTRIES);
        let (_, mut others, _) = footprint_names(streams).ok_or_else(bad)?;
        if let Some(own) = others.iter().position(|n| *n == listed) {
            others.remove(own);
        }
        let others: HashSet<String> = others.into_iter().collect();
        (new_storage, listed) = place(new_name, &mut names, |n| others.contains(n));
        if listed != *new_name {
            name_notes.push(format!("the library lists this footprint as {listed}"));
        }
        own_name = pascal(&listed);
    }
    let out = primitive_data(&own_name, &records);
    // A removed suffix leaves the surviving indices unchanged, but changes the count.
    let untouched = order.iter().copied().eq((0..kinds.len()).map(Some));
    streams.set_stream(&format!("{storage}/Data"), out);
    if !untouched {
        let count = records.len() as u32;
        streams.set_stream(&format!("{storage}/Header"), count.to_le_bytes().to_vec());
        let mut places = vec![None; kinds.len()];
        for (new, old) in order.iter().enumerate() {
            if let Some(old) = *old {
                places[old] = Some(new as u32);
            }
        }
        if super::identity::remap(streams, &storage, &kinds, &places, &order, &records).is_none() {
            return unsupported("the footprint's PrimitiveGuids table does not match its records");
        }
        let path = format!("{storage}/ViaStructures");
        if let Some(links) = streams.stream(&path).filter(|s| !s.is_empty()) {
            let (header, links) = links.split_at_checked(4).ok_or_else(bad)?;
            let (links, count) =
                renumber_links(links, Some(header), &kinds, &places, false).ok_or_else(bad)?;
            let mut new = count.to_le_bytes().to_vec();
            new.extend(links);
            streams.set_stream(&path, new);
        }
        for list in [
            "UniqueIDPrimitiveInformation",
            "ExtendedPrimitiveInformation",
        ] {
            let path = format!("{storage}/{list}/Data");
            if let Some(old) = streams.stream(&path) {
                let extended = list.starts_with("Extended");
                if extended && !old.is_empty() && pads_removed {
                    return unsupported(
                        "pads of a footprint with extended pad settings cannot be removed",
                    );
                }
                if extended && !removed_any {
                    continue;
                }
                let header = format!("{storage}/{list}/Header");
                let matched =
                    renumber_links(old, streams.stream(&header), &kinds, &places, extended);
                let renumbered = if extended {
                    matched
                } else {
                    matched
                        .and_then(|rows| super::identity::add_pad_ids(old, &order, &records, rows))
                };
                let Some((new, count)) = renumbered else {
                    return unsupported("footprint settings cannot be matched to their primitives");
                };
                streams.set_stream(&path, new);
                streams.set_stream(&header, count.to_le_bytes().to_vec());
            }
        }
    }

    // The name, description and height, in the footprint and in the library's lists.
    let mut params = Vec::new();
    let mut contents = Vec::new();
    let mut twins = Vec::new();
    if new_name != name {
        params.push(("PATTERN", listed.clone()));
        contents.push(("Name", listed.clone()));
        twins.push(("PATTERN", listed.as_str(), new_name.as_str()));
    }
    let described = new_description(old, new);
    let text = clean(described.unwrap_or_default());
    if described.is_some_and(|d| d != text) {
        lost.add(loss::DESCRIPTION, 1);
    }
    let plain = windows_1252(&to_windows_1252(&text));
    if described.is_some() {
        params.push(("DESCRIPTION", plain.clone()));
        contents.push(("Description", plain.clone()));
        twins.push(("DESCRIPTION", &plain, &text));
    }
    if old.height != new.height {
        let height = mil(new.height.unwrap_or(0));
        contents.push(("Height", height.trim_end_matches("mil").to_owned()));
        params.push(("HEIGHT", height));
    }
    if part_kind(old) != part_kind(new) {
        // A footprint that is no net tie any more is a standard one. The newer key counts first.
        params.push(("COMPONENTKIND", "0".to_owned()));
        params.extend(part_kind(new).map(|(key, kind)| (key, kind.to_string())));
    }
    if old.net_ties != new.net_ties && !joins_all(new, &after.pads) {
        lost.add(loss::NET_TIES, 1);
    }
    if before.pads.len() != after.pads.len() {
        contents.push(("Pad Count", after.pads.len().to_string()));
    }
    set_parameters(streams, &storage, &params, &twins);
    if !contents.is_empty() {
        set_contents(streams, &old_listed, Some(&contents));
    }
    if new_name != name {
        streams.rename(&storage, &new_storage);
        let new = Some((listed.as_str(), new_storage.as_str()));
        set_footprint_name(streams, &storage, &old_listed, new).ok_or_else(bad)?;
        storage = new_storage;
    }

    // What the footprint reads as now has to be what was asked for.
    let read = store::read_stored_footprint(streams, &storage)?;
    let got = read.ok_or_else(bad)?.item;
    let part = got.components.first().ok_or_else(bad)?;
    // Whether a wire is shown is not in a library.
    let groups = |jumpers: &[Jumper]| -> BTreeSet<Vec<usize>> {
        jumpers.iter().map(|jumper| jumper.pads.clone()).collect()
    };
    if groups(&got.jumpers) != groups(&jumpers) {
        return unsupported("the footprint's jumper connections would read back differently");
    }
    if part.footprint != *new_name {
        return unsupported("the footprint cannot be renamed in place");
    }
    if let Some((fresh, added)) = drawings {
        let from = paired(&before.graphics, &after.graphics, |_, _| false);
        let kept = from
            .iter()
            .flatten()
            .filter_map(|&i| before.graphics.get(i));
        let mut there = got.graphics.iter();
        if !starts_with(&got, before)
            || !kept.eq(there.by_ref().take(from.iter().flatten().count()))
        {
            return unsupported("the footprint's other drawings would read back differently");
        }
        let read = there.count()
            + (got.tracks.len() - before.tracks.len())
            + (got.zones.len() - before.zones.len());
        if fresh > 0 && added > 0 && read == 0 {
            lost.add(loss::DRAWINGS_GONE, fresh);
        }
    }
    let places = records.iter().zip(&asked);
    let places: Vec<_> = places.filter(|(r, _)| r.kind == kind::PAD).collect();
    if asked.iter().any(Option::is_some) && places.len() != got.pads.len() {
        return unsupported("the footprint's pads read back differently");
    }
    for ((_, asked), got) in places.into_iter().zip(&got.pads) {
        let Some((j, noted)) = *asked else { continue };
        let want = &after.pads[j];
        // What else a reported change did not keep stands in its report.
        let there = near(got.position.x, want.position.x) && near(got.position.y, want.position.y);
        if !(same_place(got, want) || noted && there) {
            return unsupported(format!(
                "pad {} cannot change in place: the file would hold it differently",
                want.number
            ));
        }
        if !noted && !same_look(got, want) {
            lost.add(loss::PADS_DIFFER, 1);
        }
    }
    if !near(part.height.unwrap_or(0), new.height.unwrap_or(0)) {
        lost.add(loss::HEIGHT_DIFFERS, 1);
    }
    if part.models.len() != new.models.len() && !models_noted {
        lost.add(loss::MODELS_DIFFER, 1);
    }

    diagnostics.extend(lost.diagnostics(new_name));
    diagnostics.extend(name_changed(new_name, &name_notes));
    let item = Stored {
        storage,
        listed,
        name: new_name.clone(),
    };
    Ok((item, diagnostics))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_pin_text_loses_only_what_changed() {
        let entry = |text: &str| {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let (mut data, mut out) = (Vec::new(), Vec::new());
            block(&mut data, &utf16);
            block(
                &mut out,
                &miniz_oxide::deflate::compress_to_vec_zlib(&data, 6),
            );
            out
        };
        let both = entry("|NAME=Ω|DESCRIPTION=d");
        assert_eq!(without(&both, &["NAME"]), Some(entry("|DESCRIPTION=d")));
        assert_eq!(without(&both, &["NAME", "DESCRIPTION"]), None);
        assert_eq!(without(&both, &["DESIGNATOR"]), Some(both));
        assert_eq!(without(b"damaged", &["NAME"]), None);
    }
}
