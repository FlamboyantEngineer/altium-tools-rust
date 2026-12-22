//! Changes or removes an item of a library in place.
//!
//! The caller passes the item as it should be, a changed copy of what the reader gives. What
//! differs from the item in the file is changed in its records; the rest stays byte for byte,
//! including records and streams this crate does not read.

use std::collections::BTreeMap;
use std::ops::Range;

use ecad_model::Diagnostic;
use ecad_model::board::{Board, ModelSource, Pad, PadShape};
use ecad_model::geometry::{Coord, Point, Shape};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol};

use super::schlib::{self, Component, Record};
use super::update::{Streams, UpdateError, blocks, models, pascal_text};
use super::{LibraryOptions, Written, block, clean, kind, mil, pascal, put32, storage_name};
use crate::props::{Props, raw_records};

const SYMBOLS: &str = "Altium symbol library (.SchLib)";
const FOOTPRINTS: &str = "Altium footprint library (.PcbLib)";

fn unsupported<T>(why: impl Into<String>) -> Result<T, UpdateError> {
    Err(UpdateError::Unsupported(why.into()))
}

/// Tells whether two items have something in common.
type Same<'a, T> = &'a dyn Fn(&T, &T) -> bool;

/// How the items of one list become those of another: pairs of indices. A removed item has no
/// second index, a new one no first. An item with the same number is the same one changed, and
/// so is one at the same place.
fn align<T: PartialEq>(
    before: &[T],
    after: &[T],
    number: impl Fn(&T) -> &str,
    place: impl Fn(&T) -> Point,
) -> Vec<(Option<usize>, Option<usize>)> {
    let mut left: Vec<usize> = (0..before.len()).collect();
    let mut free: Vec<usize> = (0..after.len()).collect();
    let mut out = Vec::new();
    let tests: [Same<'_, T>; 3] = [&|b, a| b == a, &|b, a| number(b) == number(a), &|b, a| {
        place(b) == place(a)
    }];
    for test in tests {
        left.retain(|&i| {
            let Some(k) = free.iter().position(|&j| test(&before[i], &after[j])) else {
                return true;
            };
            out.push((Some(i), Some(free.remove(k))));
            false
        });
    }
    out.retain(|(i, j)| match (i, j) {
        (Some(i), Some(j)) => before[*i] != after[*j],
        _ => true,
    });
    out.extend(left.into_iter().map(|i| (Some(i), None)));
    out.extend(free.into_iter().map(|j| (None, Some(j))));
    out
}

// ---------------------------------------------------------------- symbols

/// One record of a symbol: its kind byte and its bytes.
#[derive(Clone)]
struct Raw {
    kind: u32,
    body: Vec<u8>,
}

impl Raw {
    fn props(&self) -> Props {
        if self.kind == 0 {
            Props::parse(&self.body)
        } else {
            Props::default()
        }
    }

    fn record(&self) -> Option<i64> {
        self.props().int("RECORD")
    }

    /// Sets or, with `None`, removes a property, in both of its spellings.
    fn set(&mut self, key: &str, value: Option<&str>) {
        let text = self.body.strip_suffix(b"\0").unwrap_or(&self.body);
        let twin = format!("%UTF8%{key}");
        let named = |field: &[u8], key: &str| {
            let at = field.iter().position(|&b| b == b'=');
            at.is_some_and(|at| field[..at].eq_ignore_ascii_case(key.as_bytes()))
        };
        let mut new = value.map(|v| Record::default().with(key, v).0);
        let mut out = Vec::new();
        for field in text.split(|&b| b == b'|').filter(|f| !f.is_empty()) {
            if named(field, &twin) {
                continue;
            }
            if named(field, key) {
                out.extend(new.take().unwrap_or_default());
                continue;
            }
            out.push(b'|');
            out.extend_from_slice(field);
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
const PIN_STREAMS: [&str; 5] = [
    "PinFrac",
    "PinWideText",
    "PinTextData",
    "PinSymbolLineWidth",
    "PinFunctionData",
];

/// Renumbers the entries of a pin stream: `ordinal` gives an entry's new pin, or `None` when it
/// goes. `None` when no entry is left.
fn renumbered(data: &[u8], ordinal: impl Fn(usize) -> Option<usize>) -> Option<Vec<u8>> {
    let mut entries = Vec::new();
    let mut header = None;
    for (kind, body) in raw_records(data) {
        if header.is_none() {
            header = Some(Raw {
                kind,
                body: body.to_vec(),
            });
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
            Some((old, rest)) => ordinal(old).map(|new| {
                let mut out = vec![0xD0];
                out.extend(pascal(&new.to_string()));
                out.extend_from_slice(rest);
                out
            }),
            None => Some(body.to_vec()),
        };
        entries.extend(new.map(|body| Raw { kind, body }));
    }
    let mut header = header?;
    if entries.is_empty() {
        return None;
    }
    header.set("Weight", Some(&entries.len().to_string()));
    entries.insert(0, header);
    Some(joined(&entries))
}

fn joined(records: &[Raw]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        put32(&mut out, r.body.len() as u32 | r.kind << 24);
        out.extend_from_slice(&r.body);
    }
    out
}

/// A symbol's records while they change.
struct Symbol {
    records: Vec<Raw>,
    /// For every record, the pin it was before, if it was one.
    pins: Vec<Option<usize>>,
    /// Pins, by their old ordinal, whose fraction or long name no longer holds.
    moved: Vec<usize>,
    renamed: Vec<usize>,
    /// How many pins could not be written exactly.
    rounded: usize,
}

impl Symbol {
    fn read(data: &[u8]) -> Self {
        let records: Vec<Raw> = raw_records(data)
            .map(|(kind, body)| Raw {
                kind,
                body: body.to_vec(),
            })
            .collect();
        let mut n = 0;
        let pins = records
            .iter()
            .map(|r| {
                let pin = r.kind == 1 || r.record() == Some(2);
                n += usize::from(pin);
                pin.then(|| n - 1)
            })
            .collect();
        Self {
            records,
            pins,
            moved: Vec::new(),
            renamed: Vec::new(),
            rounded: 0,
        }
    }

    /// Points every owner index past `at` to its record's new place.
    fn shift(&mut self, at: usize, by: i64) {
        for r in &mut self.records {
            if let Some(owner) = r.props().int("OWNERINDEX")
                && owner >= at as i64
            {
                r.set("OwnerIndex", Some(&(owner + by).to_string()));
            }
        }
    }

    fn insert(&mut self, at: usize, record: Raw) {
        self.shift(at, 1);
        self.records.insert(at, record);
        self.pins.insert(at, None);
    }

    /// Removes a record and those that belong to it.
    fn remove(&mut self, at: usize) {
        while let Some(child) = (at + 1..self.records.len())
            .find(|&i| at > 0 && self.records[i].props().int("OWNERINDEX") == Some(at as i64))
        {
            self.remove(child);
        }
        self.records.remove(at);
        self.pins.remove(at);
        self.shift(at + 1, -1);
    }

    /// Records with `record` as their kind that belong to the symbol itself.
    fn own(&self, record: i64) -> impl Iterator<Item = usize> + '_ {
        (1..self.records.len()).filter(move |&i| {
            let p = self.records[i].props();
            p.int("RECORD") == Some(record) && p.int("OWNERINDEX").unwrap_or(0) == 0
        })
    }

    fn parameter(&self, name: &str) -> Option<usize> {
        self.own(41).find(|&i| {
            self.records[i]
                .props()
                .str("NAME")
                .eq_ignore_ascii_case(name)
        })
    }

    /// Changes the pins of one unit.
    fn change_pins(&mut self, unit: u32, old: &[Pin], new: &[Pin]) -> Result<(), UpdateError> {
        let changes = align(old, new, |p| &p.number, |p| p.position);
        if changes.is_empty() {
            return Ok(());
        }
        // The records of this unit's pins, in the order they were read.
        let mut places = Vec::new();
        for (i, r) in self.records.iter().enumerate() {
            if self.pins[i].is_none() {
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
        for (i, j) in changes {
            let written = |p: &Pin| schlib::pin(p, unit);
            match (i, j) {
                (Some(i), Some(j)) => {
                    let at = places[i].0;
                    let bad = || UpdateError::NotLibrary(SYMBOLS);
                    let mut o = PinRecord::parse(&self.records[at].body).ok_or_else(bad)?;
                    let b = PinRecord::parse(&written(&old[i]).0).ok_or_else(bad)?;
                    let (after, exact) = written(&new[j]);
                    let a = PinRecord::parse(&after).ok_or_else(bad)?;
                    for k in PinRecord::EDGES {
                        if b.head[k] != a.head[k] {
                            o.head[k] = a.head[k];
                        }
                    }
                    if b.kind[1] != a.kind[1] {
                        o.kind[1] = a.kind[1];
                    }
                    // Only the flags that differ.
                    o.kind[2] ^= b.kind[2] ^ a.kind[2];
                    if b.color != a.color {
                        o.color = a.color;
                    }
                    let ordinal = self.pins[at].unwrap_or_default();
                    if old[i].position != new[j].position
                        || old[i].length != new[j].length
                        || b.place != a.place
                    {
                        o.place = a.place;
                        self.moved.push(ordinal);
                    }
                    if old[i].name != new[j].name {
                        o.name = a.name;
                        self.renamed.push(ordinal);
                    }
                    if b.number != a.number {
                        o.number = a.number;
                    }
                    self.rounded += usize::from(!exact);
                    self.records[at].body = o.write();
                }
                (Some(i), None) => removed.push(places[i].0),
                (None, Some(j)) => {
                    let (body, exact) = written(&new[j]);
                    self.rounded += usize::from(!exact);
                    added.push(Raw { kind: 1, body });
                }
                (None, None) => {}
            }
        }
        // New pins come after the last one, so that the ordinals of the others stay.
        let last = self.pins.iter().rposition(Option::is_some).unwrap_or(0);
        for (k, record) in added.into_iter().enumerate() {
            self.insert(last + 1 + k, record);
        }
        removed.sort_unstable();
        for at in removed.into_iter().rev() {
            self.remove(at);
        }
        Ok(())
    }

    /// Changes the rectangles of one unit.
    fn change_body(
        &mut self,
        unit: u32,
        old: &[SchGraphic],
        new: &[SchGraphic],
    ) -> Result<(), UpdateError> {
        if old.len() != new.len() {
            return unsupported("drawings cannot be added or removed in place");
        }
        for (b, a) in old.iter().zip(new).filter(|(b, a)| b != a) {
            let (
                Shape::Rect { min, max, .. },
                Shape::Rect {
                    min: low,
                    max: high,
                    ..
                },
            ) = (&b.shape, &a.shape)
            else {
                return unsupported("only rectangles can change in place");
            };
            let mut found = false;
            for r in &mut self.records {
                let p = r.props();
                let part = p.int("OWNERPARTID").unwrap_or(-1);
                if p.int("RECORD") != Some(14) || part > 0 && part != i64::from(unit) {
                    continue;
                }
                let point = |key: &str| {
                    let one = |axis: &str| {
                        let key = format!("{key}.{axis}");
                        let part = |k: &str| p.int(k).unwrap_or(0) as f64;
                        let units = part(&key) + part(&format!("{key}_FRAC")) / 100_000.0;
                        crate::props::snap_nm(units * schlib::UNIT as f64)
                    };
                    Point::new(one("X"), one("Y"))
                };
                let (p, q) = (point("LOCATION"), point("CORNER"));
                let corners = |p: Point, q: Point| -> [Coord; 4] {
                    [p.x.min(q.x), p.y.min(q.y), p.x.max(q.x), p.y.max(q.y)]
                };
                if corners(p, q) != corners(*min, *max) {
                    continue;
                }
                if found && part <= 0 {
                    return unsupported("a drawing that all parts share cannot change");
                }
                found = true;
                let moved = |p: Point| {
                    Point::new(
                        if p.x == min.x { low.x } else { high.x },
                        if p.y == min.y { low.y } else { high.y },
                    )
                };
                for (key, p) in [("Location", moved(p)), ("Corner", moved(q))] {
                    let written = Record::default().point(key, p);
                    let written = Props::parse(&written.0);
                    for axis in ["X", "Y", "X_Frac", "Y_Frac"] {
                        let key = format!("{key}.{axis}");
                        r.set(&key, written.get(&key.to_ascii_uppercase()));
                    }
                }
            }
            if !found {
                return unsupported("the body was not found in the file");
            }
            let same = SchGraphic {
                shape: b.shape.clone(),
                ..a.clone()
            };
            if same != *b {
                return unsupported("only the size of a rectangle can change in place");
            }
        }
        Ok(())
    }

    /// Changes the texts: designator, comment, description and parameters.
    fn change_fields(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let designator = self.own(34).next();
        if before.designator != after.designator
            && let Some(i) = designator
        {
            self.records[i].set("Text", Some(&after.designator));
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
            changed.insert("Comment", Some(&after.value));
        }
        for (key, value) in changed {
            if key.eq_ignore_ascii_case("description")
                || key.eq_ignore_ascii_case("componentdescription")
            {
                let value = value.filter(|v| !v.is_empty());
                self.records[0].set("ComponentDescription", value);
                continue;
            }
            match (self.parameter(key), value) {
                (Some(i), Some(value)) => self.records[i].set("Text", Some(value)),
                (Some(i), None) => self.remove(i),
                (None, Some(value)) => {
                    let after_last = self.own(41).chain(self.own(34)).max();
                    let at = after_last.map_or(self.records.len(), |i| i + 1);
                    let mut body = schlib::parameter(schlib::symbol_name(after), key, value).0;
                    body.push(0);
                    self.insert(at, Raw { kind: 0, body });
                }
                (None, None) => {}
            }
        }
    }

    /// Changes the footprint and the simulation model.
    fn change_models(&mut self, before: &SchSymbol, after: &SchSymbol) {
        let of_type = |s: &Self, wanted: &str| {
            let models = (0..s.records.len()).filter(|&i| {
                let p = s.records[i].props();
                p.int("RECORD") == Some(45) && p.str("MODELTYPE").eq_ignore_ascii_case(wanted)
            });
            models.collect::<Vec<_>>()
        };
        let mut only = SchSymbol {
            lib_id: after.lib_id.clone(),
            ..SchSymbol::default()
        };
        if before.footprint != after.footprint {
            let name = after.footprint.as_deref().unwrap_or_default();
            let name = name.rsplit_once(':').map_or(name, |(_, n)| n);
            let all = of_type(self, "PCBLIB");
            let current = |&&i: &&usize| self.records[i].props().bool("ISCURRENT");
            let place = all.iter().find(current).or(all.first()).copied();
            match place {
                Some(i) if name.is_empty() => self.remove(i),
                Some(i) => {
                    let r = &mut self.records[i];
                    r.set("ModelName", Some(name));
                    if r.props().has("MODELDATAFILEENTITY0") {
                        r.set("ModelDatafileEntity0", Some(name));
                    }
                }
                None => only.footprint.clone_from(&after.footprint),
            }
        }
        if after.simulation.is_some() && before.simulation != after.simulation {
            while let Some(&i) = of_type(self, "SIM").first() {
                self.remove(i);
            }
            only.simulation.clone_from(&after.simulation);
        }
        if only.footprint.is_none() && only.simulation.is_none() {
            return;
        }
        let list = (0..self.records.len()).find(|&i| self.records[i].record() == Some(44));
        for (kind, body) in raw_records(&Component::models(&only, list, self.records.len())) {
            self.records.push(Raw {
                kind,
                body: body.to_vec(),
            });
            self.pins.push(None);
        }
    }
}

/// The storage of the symbol called `name`.
fn symbol_storage(streams: &Streams, name: &str) -> Option<String> {
    streams.storages().into_iter().find(|s| {
        let data = streams.get(&format!("{s}/Data"));
        let first = data.and_then(|d| raw_records(d).next());
        first.is_some_and(|(_, r)| Props::parse(r).str("LIBREFERENCE") == name)
    })
}

/// Changes the symbol `name` of the `.SchLib` library `library` into `after`, a changed copy of
/// what [`crate::read_schlib`] reads. Only what differs is written; everything else in the
/// library is copied. A new `lib_id` renames the symbol.
///
/// # Errors
/// When there is no such symbol, the new name is taken, or the change is to a drawing other
/// than pins and rectangles, or to pins that several parts or views of the symbol share.
pub fn update_symbol(
    library: &[u8],
    name: &str,
    after: &SchSymbol,
) -> Result<Written, UpdateError> {
    let bad = || UpdateError::NotLibrary(SYMBOLS);
    let design = crate::read_schlib("", library).map_err(|_| bad())?;
    let missing = || UpdateError::Missing(name.to_owned());
    let before = design.symbols.iter().find(|s| s.lib_id == name);
    let before = before.ok_or_else(missing)?;
    let mut streams = Streams::read(library, SYMBOLS)?;
    let mut storage = symbol_storage(&streams, name).ok_or_else(missing)?;
    let new_name = schlib::symbol_name(after).to_owned();
    let data = format!("{storage}/Data");
    let mut symbol = Symbol::read(streams.get(&data).ok_or_else(bad)?);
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
    // The drawing first: matching it needs the records as they were read.
    for (old, new) in old_units.iter().zip(&new_units) {
        symbol.change_body(old.0, old.2, new.2)?;
    }
    for (old, new) in old_units.iter().zip(&new_units) {
        symbol.change_pins(old.0, old.1, new.1)?;
    }
    symbol.change_fields(before, after);
    symbol.change_models(before, after);
    if new_name != name {
        symbol.records[0].set("LibReference", Some(&new_name));
        if symbol.records[0].props().str("DESIGNITEMID") == name {
            symbol.records[0].set("DesignItemId", Some(&new_name));
        }
    }

    // The streams beside the records follow the pins' new order.
    let is_pin = |i: &usize| symbol.records[*i].kind == 1;
    let order: Vec<Option<usize>> = (0..symbol.records.len())
        .filter(is_pin)
        .map(|i| symbol.pins[i])
        .collect();
    if order.len() != symbol.pins.iter().flatten().count() || count != symbol.records.len() {
        symbol.records[0].set("AllPinCount", Some(&order.len().to_string()));
    }
    let intact = order
        .iter()
        .enumerate()
        .all(|(i, o)| o.is_none_or(|o| o == i))
        && order.iter().flatten().count()
            == Symbol::read(streams.get(&data).ok_or_else(bad)?)
                .pins
                .iter()
                .flatten()
                .count();
    for stream in PIN_STREAMS {
        let path = format!("{storage}/{stream}");
        let gone = match stream {
            "PinFrac" => &symbol.moved[..],
            "PinWideText" => &symbol.renamed[..],
            _ => &[],
        };
        if intact && gone.is_empty() {
            continue;
        }
        let new_ordinal = |old: usize| {
            let place = order.iter().position(|o| *o == Some(old));
            place.filter(|_| !gone.contains(&old))
        };
        let Some(old) = streams.get(&path) else {
            continue;
        };
        match renumbered(old, new_ordinal) {
            Some(new) => streams.set(&path, new),
            None => streams.remove(&path),
        }
    }
    streams.set(&data, joined(&symbol.records));

    let gained = symbol.records.len() as i64 - count as i64;
    let header = streams.get("FileHeader").ok_or_else(bad)?.to_vec();
    let described = SchSymbol {
        properties: [(
            "Description".to_owned(),
            symbol.records[0]
                .props()
                .str("COMPONENTDESCRIPTION")
                .to_owned(),
        )]
        .into(),
        ..after.clone()
    };
    if new_name != name {
        if design
            .symbols
            .iter()
            .any(|s| s.lib_id != name && s.lib_id.eq_ignore_ascii_case(&new_name))
        {
            return Err(UpdateError::Exists(new_name));
        }
        streams.rename(&mut storage, &new_name);
        set_symbol_keys(&mut streams, name, Some((&new_name, &storage)));
    }
    let header = schlib::updated_header(&header, name, &described, gained).ok_or_else(bad)?;
    streams.set("FileHeader", header);

    let mut diagnostics = Vec::new();
    if symbol.rounded > 0 {
        diagnostics.push(Diagnostic::warning(
            "altium.lib.pin-rounded",
            format!(
                "{new_name}: {} pin(s) moved to the 10 mil grid or with characters Altium pins \
                 cannot hold",
                symbol.rounded
            ),
        ));
    }
    Ok(Written {
        bytes: streams.finish(),
        diagnostics,
    })
}

/// Rewrites a symbol library's list of names that are not their storage's: without `old`, and
/// with the new name and storage when they differ.
fn set_symbol_keys(streams: &mut Streams, old: &str, new: Option<(&str, &str)>) {
    let mut keys = Vec::new();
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
    let count = keys.len();
    keys.retain(|(n, _)| n != old);
    let long = new.filter(|(name, storage)| name != storage);
    keys.extend(long.map(|(n, s)| (n.to_owned(), s.to_owned())));
    if keys.is_empty() {
        streams.remove("SectionKeys");
    } else if count != keys.len() || long.is_some() {
        streams.set("SectionKeys", schlib::section_keys(&keys));
    }
}

/// Removes the symbol `name` from the `.SchLib` library `library`.
///
/// # Errors
/// When there is no such symbol.
pub fn remove_symbol(library: &[u8], name: &str) -> Result<Vec<u8>, UpdateError> {
    let bad = || UpdateError::NotLibrary(SYMBOLS);
    let mut streams = Streams::read(library, SYMBOLS)?;
    let storage = symbol_storage(&streams, name);
    let storage = storage.ok_or_else(|| UpdateError::Missing(name.to_owned()))?;
    let data = streams.get(&format!("{storage}/Data")).ok_or_else(bad)?;
    let records = raw_records(data).count() as i64;
    let header = streams.get("FileHeader").ok_or_else(bad)?;
    let header = schlib::shorter_header(header, name, records).ok_or_else(bad)?;
    streams.set("FileHeader", header);
    streams.remove(&format!("{storage}/"));
    set_symbol_keys(&mut streams, name, None);
    Ok(streams.finish())
}

// ---------------------------------------------------------------- footprints

/// One primitive of a footprint: its kind and its blocks.
#[derive(Clone, PartialEq)]
struct Primitive {
    kind: u8,
    blocks: Vec<Vec<u8>>,
}

/// Splits a footprint's `Data` stream into its name and its primitives.
fn primitives(data: &[u8]) -> Option<(Vec<u8>, Vec<Primitive>)> {
    fn one<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (len, rest) = data.split_first_chunk::<4>()?;
        let (body, rest) = rest.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        *data = rest;
        Some(body)
    }
    let mut data = data;
    let name = one(&mut data)?.to_vec();
    let mut out = Vec::new();
    while let Some((&kind, rest)) = data.split_first() {
        data = rest;
        let count = match kind {
            2 => 6,
            5 => 2,
            1 | 3 | 4 | 6 | 11 | 12 => 1,
            _ => return None,
        };
        let blocks = (0..count).map(|_| one(&mut data).map(<[u8]>::to_vec));
        out.push(Primitive {
            kind,
            blocks: blocks.collect::<Option<_>>()?,
        });
    }
    Some((name, out))
}

/// The primitives [`super::pcblib`] writes for a board.
fn written(board: &Board) -> Result<(Vec<Primitive>, Streams, Vec<Diagnostic>), UpdateError> {
    let bad = || UpdateError::NotLibrary(FOOTPRINTS);
    let single = super::pcblib(std::slice::from_ref(board), &LibraryOptions::default());
    let streams = Streams::read(&single.bytes, FOOTPRINTS)?;
    let storage = streams.storages().into_iter().find(|s| s != "Library");
    let data = streams.get(&format!("{}/Data", storage.ok_or_else(bad)?));
    let (_, primitives) = data.and_then(primitives).ok_or_else(bad)?;
    Ok((primitives, streams, single.diagnostics))
}

/// The one record of a pad drawn by one.
fn pad_record(board: &Board, pad: &Pad) -> Result<Primitive, UpdateError> {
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
        for c in &mut alone.components {
            c.models.clear();
        }
        let (mut records, _, _) = written(&alone)?;
        if records.len() == 1 && records[0].kind == kind::PAD {
            return Ok(records.remove(0));
        }
    }
    unsupported(format!(
        "pad {} has a shape that cannot change in place",
        pad.number
    ))
}

/// The fields the writer sets in a pad's geometry block and in its size-and-shape block, as
/// offset, size and count.
const GEOMETRY: [(usize, usize, usize); 9] = [
    (0, 1, 2),
    (13, 4, 9),
    (49, 1, 3),
    (52, 8, 1),
    (60, 1, 1),
    (86, 4, 2),
    (101, 1, 2),
    (62, 1, 1),
    (61, 1, 1),
];
const STACK: [(usize, usize, usize); 9] = [
    (0, 4, 58),
    (232, 1, 31),
    (263, 4, 1),
    (267, 8, 1),
    (275, 4, 64),
    (531, 1, 65),
    (640, 1, 1),
    (641, 4, 2),
    (649, 1, 1),
];

/// Copies into `original` the fields that differ between `before` and `after`.
fn copy_fields(original: &mut [u8], before: &[u8], after: &[u8], fields: &[(usize, usize, usize)]) {
    for &(at, size, count) in fields {
        for k in 0..count {
            let r = at + k * size..at + (k + 1) * size;
            let (Some(b), Some(a)) = (before.get(r.clone()), after.get(r.clone())) else {
                continue;
            };
            if a != b
                && let Some(o) = original.get_mut(r)
            {
                o.copy_from_slice(a);
            }
        }
    }
}

/// Whether a size-and-shape block says no more than the geometry block does.
fn plain_stack(s: &[u8]) -> bool {
    let zero = |r: Range<usize>| s.get(r).is_none_or(|b| b.iter().all(|&b| b == 0));
    zero(262..267) && zero(275..531) && zero(564..596) && s.get(532).is_none_or(|&a| a != 9)
}

fn change_pad(o: &mut Primitive, b: &Primitive, a: &Primitive) -> Result<(), UpdateError> {
    if b.blocks[0] != a.blocks[0] {
        o.blocks[0].clone_from(&a.blocks[0]);
    }
    if o.blocks[4].len() < 61 {
        return unsupported("this library's pads are of an old version");
    }
    copy_fields(&mut o.blocks[4], &b.blocks[4], &a.blocks[4], &GEOMETRY);
    if o.blocks[5].len() >= 596 {
        copy_fields(&mut o.blocks[5], &b.blocks[5], &a.blocks[5], &STACK);
    } else if b.blocks[5] != a.blocks[5] && !plain_stack(&a.blocks[5]) {
        o.blocks[5].clone_from(&a.blocks[5]);
    }
    Ok(())
}

/// Gives the entries of a footprint's id list the new places of their primitives.
fn renumber_ids(data: &[u8], order: &[Option<usize>]) -> (Vec<u8>, u32) {
    let mut kept = Vec::new();
    for (kind, body) in raw_records(data) {
        let mut r = Raw {
            kind,
            body: body.to_vec(),
        };
        let old = r.props().int("PRIMITIVEINDEX");
        let old = old.and_then(|i| usize::try_from(i).ok());
        let Some(new) = old.and_then(|old| order.iter().position(|o| *o == Some(old))) else {
            continue;
        };
        r.set("PRIMITIVEINDEX", Some(&new.to_string()));
        kept.push(r);
    }
    (joined(&kept), kept.len() as u32)
}

/// The names in `Library/Data` and where their list starts.
fn footprint_names(streams: &Streams) -> Option<(usize, Vec<String>, usize)> {
    let data = streams.get("Library/Data")?;
    let setup = blocks(data).first().map_or(0, |b| b.len() + 4);
    let (count, rest) = data.get(setup..)?.split_first_chunk::<4>()?;
    let names = blocks(rest);
    let names = names.get(..u32::from_le_bytes(*count) as usize)?;
    let end = setup + 4 + names.iter().map(|b| b.len() + 4).sum::<usize>();
    Some((setup, names.iter().map(|b| pascal_text(b)).collect(), end))
}

/// Changes a footprint's name in the library's lists, or removes it from them.
fn set_footprint_name(streams: &mut Streams, old: &str, new: Option<(&str, &str)>) -> Option<()> {
    let (setup, names, end) = footprint_names(streams)?;
    let names: Vec<&str> = names
        .iter()
        .filter_map(|n| {
            if n == old {
                new.map(|(name, _)| name)
            } else {
                Some(n)
            }
        })
        .collect();
    let mut data = streams.get("Library/Data")?.to_vec();
    let mut list = Vec::new();
    put32(&mut list, names.len() as u32);
    for n in &names {
        block(&mut list, &pascal(n));
    }
    data.splice(setup..end, list);
    streams.set("Library/Data", data);

    let mut keys: Vec<(String, String)> = Vec::new();
    if let Some(sk) = streams.get("SectionKeys").and_then(|d| d.get(4..)) {
        for pair in blocks(sk).as_chunks::<2>().0 {
            keys.push((pascal_text(pair[0]), pascal_text(pair[1])));
        }
    }
    keys.retain(|(n, _)| n != old);
    keys.extend(
        new.filter(|(name, storage)| name != storage)
            .map(|(n, s)| (n.to_owned(), s.to_owned())),
    );
    if keys.is_empty() {
        streams.remove("SectionKeys");
    } else {
        let mut sk = Vec::new();
        put32(&mut sk, keys.len() as u32);
        for (full, storage) in &keys {
            block(&mut sk, &pascal(full));
            block(&mut sk, &pascal(storage));
        }
        streams.set("SectionKeys", sk);
    }
    Some(())
}

/// Changes the footprint's line of the table of contents, or removes it.
fn set_contents(streams: &mut Streams, old: &str, new: Option<&[(&str, String)]>) {
    const PATH: &str = "Library/ComponentParamsTOC/Data";
    let Some(text) = streams.get(PATH).and_then(|d| blocks(d).first().copied()) else {
        return;
    };
    let mut out = Vec::new();
    for l in text.split_inclusive(|&b| b == b'\n') {
        let line = l.trim_ascii_end();
        if Props::parse(&[b"|", line].concat()).str("NAME") != old {
            out.extend_from_slice(l);
            continue;
        }
        let Some(changes) = new else { continue };
        let mut r = Raw {
            kind: 0,
            body: line.to_vec(),
        };
        for (key, value) in changes {
            r.set(key, Some(value));
        }
        let line = r.body.strip_suffix(b"\0").unwrap_or(&r.body);
        out.extend_from_slice(line.strip_prefix(b"|").unwrap_or(line));
        out.extend_from_slice(&l[l.trim_ascii_end().len()..]);
    }
    let mut data = Vec::new();
    block(&mut data, &out);
    streams.set(PATH, data);
}

/// The footprint called `name` and its storage.
fn footprint_storage(streams: &Streams, name: &str) -> Option<String> {
    streams.storages().into_iter().find(|s| {
        !s.eq_ignore_ascii_case("Library")
            && streams
                .get(&format!("{s}/Data"))
                .and_then(|d| blocks_first(d))
                .is_some_and(|b| pascal_text(b) == name)
    })
}

/// The first block of `data`, without splitting the rest.
fn blocks_first(data: &[u8]) -> Option<&[u8]> {
    let (len, rest) = data.split_first_chunk::<4>()?;
    rest.get(..u32::from_le_bytes(*len) as usize)
}

fn described(b: &Board) -> &str {
    let c = b.components.first();
    let text = c.and_then(|c| {
        let mut keys = ["Description", "description"].iter();
        keys.find_map(|k| c.properties.get(*k))
    });
    text.map_or("", String::as_str)
}

/// Changes the footprint `name` of the `.PcbLib` library `library` into `after`, a changed copy
/// of what [`crate::read_pcblib`] reads: its name, description, height, pads and embedded 3D
/// models. Only what differs is written; everything else in the library is copied.
///
/// # Errors
/// When there is no such footprint, the new name is taken, or something else changed, such as
/// its drawings or the size of a pad with a shape of its own.
pub fn update_footprint(library: &[u8], name: &str, after: &Board) -> Result<Written, UpdateError> {
    let bad = || UpdateError::NotLibrary(FOOTPRINTS);
    let missing = || UpdateError::Missing(name.to_owned());
    let design = crate::read_pcblib("", library).map_err(|_| bad())?;
    let called = |b: &&Board| b.components.first().is_some_and(|c| c.footprint == name);
    let before = design.footprints.iter().find(called).ok_or_else(missing)?;
    let (Some(old), Some(new)) = (before.components.first(), after.components.first()) else {
        return Err(missing());
    };
    if before.graphics != after.graphics || before.texts != after.texts {
        return unsupported("the drawings of an Altium footprint cannot change in place");
    }
    let mut streams = Streams::read(library, FOOTPRINTS)?;
    let mut storage = footprint_storage(&streams, name).ok_or_else(missing)?;
    let data = streams.get(&format!("{storage}/Data")).ok_or_else(bad)?;
    let (mut own_name, mut records) = primitives(data).ok_or_else(bad)?;
    let mut order: Vec<Option<usize>> = (0..records.len()).map(Some).collect();
    let mut diagnostics = Vec::new();

    let pads: Vec<usize> = (0..records.len())
        .filter(|&i| records[i].kind == kind::PAD)
        .collect();
    let changes = align(&before.pads, &after.pads, |p| &p.number, |p| p.position);
    if !changes.is_empty() && pads.len() != before.pads.len() {
        return unsupported("the footprint's pads could not be matched with the file");
    }
    let mut removed = Vec::new();
    for (i, j) in changes {
        match (i, j) {
            (Some(i), Some(j)) => {
                let b = pad_record(before, &before.pads[i])?;
                let a = pad_record(before, &after.pads[j])?;
                change_pad(&mut records[pads[i]], &b, &a)?;
            }
            (Some(i), None) => removed.push(pads[i]),
            (None, Some(j)) => {
                let mut record = pad_record(before, &after.pads[j])?;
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

    if old.models != new.models {
        let only = Board {
            pads: before.pads.clone(),
            graphics: before.graphics.clone(),
            components: vec![new.clone()],
            ..Board::default()
        };
        let embedded =
            |m: &&ecad_model::board::Model3d| matches!(m.source, ModelSource::Embedded { .. });
        let (bodies, mut made, notes) = written(&only)?;
        diagnostics.extend(notes.into_iter().filter(|d| d.message.contains("3D model")));
        let old_models = old.models.iter().filter(embedded).count();
        let holds_model = |r: &Primitive| {
            r.kind == kind::BODY
                && r.blocks[0]
                    .windows(b"MODEL.EMBED=TRUE".len())
                    .any(|w| w.eq_ignore_ascii_case(b"MODEL.EMBED=TRUE"))
        };
        let found: Vec<usize> = (0..records.len())
            .filter(|&i| holds_model(&records[i]))
            .collect();
        if found.len() < old_models {
            return unsupported("the footprint's 3D models could not be matched with the file");
        }
        removed.extend(found);
        models(&mut streams, &mut made, Some(&storage));
        // The ids of the models may have changed to be unique.
        let made_storage = made.storages().into_iter().find(|s| s != "Library");
        let made_data = made.get(&format!("{}/Data", made_storage.ok_or_else(bad)?));
        let (_, made_records) = made_data.and_then(primitives).ok_or_else(bad)?;
        debug_assert_eq!(made_records.len(), bodies.len());
        for r in made_records.into_iter().filter(|r| r.kind == kind::BODY) {
            records.push(r);
            order.push(None);
        }
    }
    removed.sort_unstable();
    for at in removed.into_iter().rev() {
        records.remove(at);
        order.remove(at);
    }

    let new_name = if new.footprint.is_empty() {
        name
    } else {
        &new.footprint
    };
    if new_name != name {
        let (_, names, _) = footprint_names(&streams).ok_or_else(bad)?;
        if names
            .iter()
            .any(|n| n != name && n.eq_ignore_ascii_case(new_name))
        {
            return Err(UpdateError::Exists(new_name.to_owned()));
        }
        own_name = pascal(new_name);
    }
    let mut out = Vec::new();
    block(&mut out, &own_name);
    for r in &records {
        out.push(r.kind);
        for b in &r.blocks {
            block(&mut out, b);
        }
    }
    let kept = order.iter().flatten().copied();
    let untouched = kept.eq(0..order.len());
    streams.set(&format!("{storage}/Data"), out);
    if !untouched {
        let count = records.len() as u32;
        streams.set(&format!("{storage}/Header"), count.to_le_bytes().to_vec());
        for list in [
            "UniqueIDPrimitiveInformation",
            "ExtendedPrimitiveInformation",
        ] {
            let path = format!("{storage}/{list}/Data");
            if let Some(old) = streams.get(&path) {
                // The second list counts each kind on its own.
                let by_kind = list.starts_with("Extended");
                if by_kind && !old.is_empty() {
                    if !pads_removed {
                        continue;
                    }
                    return unsupported(
                        "pads of a footprint with extended pad settings cannot be removed",
                    );
                }
                let (new, count) = renumber_ids(old, &order);
                streams.set(&path, new);
                let header = format!("{storage}/{list}/Header");
                streams.set(&header, count.to_le_bytes().to_vec());
            }
        }
    }

    // The name, description and height, in the footprint and in the library's lists.
    let mut params = Vec::new();
    let mut contents = Vec::new();
    if new_name != name {
        params.push(("PATTERN", clean(new_name)));
        contents.push(("Name", clean(new_name)));
    }
    if described(before) != described(after) {
        params.push(("DESCRIPTION", clean(described(after))));
        contents.push(("Description", clean(described(after))));
    }
    if old.height != new.height {
        let height = mil(new.height.unwrap_or(0));
        contents.push(("Height", height.trim_end_matches("mil").to_owned()));
        params.push(("HEIGHT", height));
    }
    if before.pads.len() != after.pads.len() {
        contents.push(("Pad Count", after.pads.len().to_string()));
    }
    let path = format!("{storage}/Parameters");
    if !params.is_empty()
        && let Some(old) = streams.get(&path)
        && let Some(mut r) = Symbol::read(old).records.into_iter().next()
    {
        for (key, value) in &params {
            r.set(key, Some(value));
        }
        streams.set(&path, joined(&[r]));
    }
    if !contents.is_empty() {
        set_contents(&mut streams, name, Some(&contents));
    }
    if new_name != name {
        streams.rename(&mut storage, new_name);
        set_footprint_name(&mut streams, name, Some((new_name, &storage))).ok_or_else(bad)?;
    }
    Ok(Written {
        bytes: streams.finish(),
        diagnostics,
    })
}

/// Removes the footprint `name` from the `.PcbLib` library `library`, with the 3D models only it
/// used.
///
/// # Errors
/// When there is no such footprint.
pub fn remove_footprint(library: &[u8], name: &str) -> Result<Vec<u8>, UpdateError> {
    let mut streams = Streams::read(library, FOOTPRINTS)?;
    let storage = footprint_storage(&streams, name);
    let storage = storage.ok_or_else(|| UpdateError::Missing(name.to_owned()))?;
    if streams
        .get("Library/Models/Data")
        .is_some_and(|d| !d.is_empty())
    {
        models(&mut streams, &mut Streams::default(), Some(&storage));
    }
    streams.remove(&format!("{storage}/"));
    set_footprint_name(&mut streams, name, None).ok_or(UpdateError::NotLibrary(FOOTPRINTS))?;
    set_contents(&mut streams, name, None);
    Ok(streams.finish())
}

impl Streams {
    /// Moves a storage to the one a new name gets.
    fn rename(&mut self, storage: &mut String, name: &str) {
        let mut taken = self.storages();
        taken.retain(|s| s != storage);
        let new = storage_name(name, &mut taken);
        let prefix = format!("{storage}/");
        for (path, _) in &mut self.0 {
            if let Some(rest) = path.strip_prefix(&prefix) {
                *path = format!("{new}/{rest}");
            }
        }
        *storage = new;
    }
}
