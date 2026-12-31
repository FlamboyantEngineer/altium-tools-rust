//! The records of a board's streams, as bytes.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::pcb::kind;
use crate::props::{Props, raw_records, to_windows_1252};

/// Where a primitive's block has its net, its component and its first coordinates.
pub(super) const NET: usize = 3;
pub(super) const COMPONENT: usize = 7;
pub(super) const PLACE: usize = 13;

/// The copper records that can be added and removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Arc,
    Track,
    Via,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Arc, Self::Track, Self::Via];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Arc => "arc",
            Self::Track => "track",
            Self::Via => "via",
        }
    }

    pub(super) fn stream(self) -> &'static str {
        match self {
            Self::Arc => "Arcs6",
            Self::Track => "Tracks6",
            Self::Via => "Vias6",
        }
    }

    pub(super) fn byte(self) -> u8 {
        match self {
            Self::Arc => kind::ARC,
            Self::Track => kind::TRACK,
            Self::Via => kind::VIA,
        }
    }

    /// The bytes up to the last field that a record needs.
    pub(super) fn shortest(self) -> usize {
        match self {
            Self::Arc => crate::pcb::ARC_GEOMETRY,
            Self::Track => crate::pcb::TRACK_GEOMETRY,
            Self::Via => crate::pcb::VIA_GEOMETRY + 2,
        }
    }

    pub(super) fn of_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    pub(super) fn of_stream(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.stream() == name)
    }
}

/// A primitive record: all of it, and the block with its place.
pub(super) struct Record {
    pub(super) kind: u8,
    pub(super) all: Range<usize>,
    pub(super) main: Range<usize>,
}

/// Splits a stream of primitives. `None` when it is damaged.
pub(super) fn split(data: &[u8]) -> Option<Vec<Record>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let start = at;
        let kind = data[at];
        at += 1;
        let (blocks, main) = match kind {
            kind::ARC | kind::VIA | kind::TRACK | kind::FILL | kind::REGION | kind::BODY => (1, 0),
            kind::PAD => (6, 4),
            kind::TEXT => (2, 0),
            _ => return None,
        };
        let mut place = 0..0;
        for block in 0..blocks {
            let length = data.get(at..)?.first_chunk::<4>()?;
            let length = u32::from_le_bytes(*length) as usize;
            let range = at + 4..(at + 4).checked_add(length)?;
            data.get(range.clone())?;
            at = range.end;
            if block == main {
                place = range;
            }
        }
        out.push(Record {
            kind,
            all: start..at,
            main: place,
        });
    }
    Some(out)
}

/// Splits a stream of property records, as [`raw_records`] does. `None` when it is damaged.
pub(super) fn split_properties(data: &[u8]) -> Option<Vec<(u32, &[u8])>> {
    let records: Vec<_> = raw_records(data).collect();
    let mut at = 0;
    for (_, record) in &records {
        let length = data.get(at..)?.first_chunk::<4>()?;
        // The last one is cut where the data ends.
        if (u32::from_le_bytes(*length) & 0x00FF_FFFF) as usize != record.len() {
            return None;
        }
        at += 4 + record.len();
    }
    (at == data.len()).then_some(records)
}

/// Unlike polygons, each dimension and coordinate has a two-byte kind before its property block.
pub(super) fn markers(data: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut cursor = crate::binary::Cursor::new(data);
    let mut rows = Vec::new();
    while cursor.remaining() >= 6 {
        rows.push((cursor.u16(), cursor.block()));
    }
    (cursor.pos() == data.len()).then_some(rows)
}

/// A dimension's `REFERENCE<n>PRIM` points into the complete stream of that object type,
/// including graphic objects. Read only keys present, regardless of `REFERENCES_COUNT`.
pub(super) fn anchors(p: &Props) -> Option<Vec<(&str, &'static str, usize)>> {
    let mut found = Vec::new();
    for (key, value) in p.iter() {
        let Some(base) = key.strip_suffix("PRIM") else {
            continue;
        };
        let Some(number) = base.strip_prefix("REFERENCE") else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let object = p.int(&format!("{base}OBJECTID"));
        let name = p.str(&format!("{base}OBJECTSTRING")).trim();
        let by_id = Kind::ALL
            .into_iter()
            .find(|k| Some(i64::from(k.byte())) == object)
            .map(Kind::stream)
            .or((object == Some(2)).then_some("Pads6"));
        let by_name = Kind::ALL
            .into_iter()
            .find(|k| k.id().eq_ignore_ascii_case(name))
            .map(Kind::stream)
            .or(name.eq_ignore_ascii_case("Pad").then_some("Pads6"));
        let Some(kind) = by_id.or(by_name) else {
            continue;
        };
        if (object.is_some() && by_id != Some(kind)) || (!name.is_empty() && by_name != Some(kind))
        {
            return None;
        }
        let index = value.trim().parse::<i64>().ok()?;
        if index != -1 {
            found.push((key, kind, usize::try_from(index).ok()?));
        }
    }
    Some(found)
}

/// Count down surviving anchors without changing points, other object types or the kind prefix.
pub(super) fn renumber_markers(
    data: &[u8],
    kind: Kind,
    total: usize,
    gone: &BTreeSet<usize>,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let removed: Vec<_> = gone.iter().copied().collect();
    for (prefix, record) in markers(data)? {
        let p = Props::parse(record);
        let mut record = record.to_vec();
        for (key, target, index) in anchors(&p)? {
            if kind.stream() != target {
                continue;
            }
            if index >= total {
                return None;
            }
            let before = removed.binary_search(&index).err()?;
            if before != 0 {
                record = set_property(&record, key, &(index - before).to_string());
            }
        }
        out.extend_from_slice(&prefix.to_le_bytes());
        out.extend_from_slice(&u32::try_from(record.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&record);
    }
    Some(out)
}

/// The stream without some of its records.
pub(super) fn without(data: &[u8], records: &[Record], gone: &BTreeSet<usize>) -> Vec<u8> {
    let kept = records
        .iter()
        .enumerate()
        .filter(|(i, _)| !gone.contains(i));
    kept.flat_map(|(_, r)| &data[r.all.clone()])
        .copied()
        .collect()
}

/// Leaves out of a stream of property records what is about removed primitives and counts the others down. Gives the
/// data and how many records it has more. `None` when it is damaged, or a removed one is followed by records of its own.
pub(super) fn renumber(
    storage: &str,
    data: &[u8],
    kind: Kind,
    gone: &BTreeSet<usize>,
) -> Option<(Vec<u8>, i64)> {
    let mut out = Vec::with_capacity(data.len());
    let mut more = 0;
    for (flags, record) in split_properties(data)? {
        let p = Props::parse(record);
        let index = p
            .int("PRIMITIVEINDEX")
            .and_then(|i| usize::try_from(i).ok());
        let mut record = record.to_vec();
        if let Some(index) = index.filter(|_| about(storage, &p) == Some(kind)) {
            if gone.contains(&index) {
                if p.int("COUNT").is_some_and(|n| n > 0) {
                    return None;
                }
                more -= 1;
                continue;
            }
            let before = gone.range(..index).count();
            if before > 0 {
                record = set_property(&record, "PRIMITIVEINDEX", &(index - before).to_string());
            }
        }
        out.extend_from_slice(&(record.len() as u32 | flags << 24).to_le_bytes());
        out.extend_from_slice(&record);
    }
    Some((out, more))
}

/// What kind of copper a record of `storage` is about. `ViaStructures` is about vias only and names no type.
fn about(storage: &str, record: &Props) -> Option<Kind> {
    let name = record.str("PRIMITIVEOBJECTID").trim();
    if name.is_empty() && storage.eq_ignore_ascii_case("ViaStructures") {
        return Some(Kind::Via);
    }
    let mut kinds = Kind::ALL.into_iter();
    kinds.find(|kind| name.eq_ignore_ascii_case(kind.id()))
}

/// The copper that a stream of property records has parameters for: such a record says how many
/// follow it, and they do not say whose they are.
pub(super) fn with_parameters(storage: &str, data: &[u8]) -> Vec<(Kind, usize)> {
    if !names_primitives(data) {
        return Vec::new();
    }
    let owner = |(_, record): (u32, &[u8])| {
        let p = Props::parse(record);
        let kind = about(storage, &p)?;
        let index = usize::try_from(p.int("PRIMITIVEINDEX")?).ok()?;
        p.int("COUNT")
            .is_some_and(|n| n > 0)
            .then_some((kind, index))
    };
    raw_records(data).filter_map(owner).collect()
}

/// Whether the records of a stream name primitives by their type and number.
pub(super) fn names_primitives(data: &[u8]) -> bool {
    data.windows(15).any(|w| w == b"PRIMITIVEINDEX=")
}

/// Sets one property of a record `|KEY=value|KEY=value` with or without a NUL at the end. All others stay as
/// they are.
pub(super) fn set_property(record: &[u8], key: &str, value: &str) -> Vec<u8> {
    let end = record.iter().position(|b| *b == 0).unwrap_or(record.len());
    let (text, rest) = record.split_at(end);
    let mut out = Vec::with_capacity(record.len() + 8);
    let mut found = false;
    for (i, part) in text.split(|b| *b == b'|').enumerate() {
        if i > 0 {
            out.push(b'|');
        }
        let name = part.iter().position(|b| *b == b'=').map(|n| &part[..n]);
        // A reader takes the first or the last of two: set all.
        if name.is_some_and(|n| n.trim_ascii().eq_ignore_ascii_case(key.as_bytes())) {
            found = true;
            out.extend_from_slice(&part[..=name.map_or(0, <[u8]>::len)]);
            out.extend(to_windows_1252(value));
        } else {
            out.extend_from_slice(part);
        }
    }
    if !found {
        out.extend(to_windows_1252(&format!("|{key}={value}")));
    }
    out.extend_from_slice(rest);
    out
}

/// A number as Altium writes it for angles: ` 9.00000000000000E+0001`.
pub(super) fn exponent(value: f64) -> String {
    let text = format!("{value:.14E}");
    let (digits, power) = text.split_once('E').unwrap_or((&text, "0"));
    let power: i32 = power.parse().unwrap_or(0);
    let sign = if power < 0 { '-' } else { '+' };
    let space = if digits.starts_with('-') { "" } else { " " };
    format!("{space}{digits}E{sign}{:04}", power.abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AT-ED-3.1
    #[test]
    fn properties_are_set_in_place() {
        let record = b"|LAYER=TOP|X=1mil|SOURCEX=2|Y=\0";
        assert_eq!(
            set_property(record, "X", "3mil"),
            b"|LAYER=TOP|X=3mil|SOURCEX=2|Y=\0"
        );
        assert_eq!(
            set_property(record, "Y", "4mil"),
            b"|LAYER=TOP|X=1mil|SOURCEX=2|Y=4mil\0"
        );
        assert_eq!(set_property(b"A=1", "B", "2"), b"A=1|B=2");
        assert_eq!(exponent(90.0), " 9.00000000000000E+0001");
        assert_eq!(exponent(0.0), " 0.00000000000000E+0000");
        assert_eq!(exponent(0.5), " 5.00000000000000E-0001");
    }

    /// AT-ED-2.3
    #[test]
    fn records_about_removed_primitives_go_too() {
        let record = |index: usize, kind: &str, more: &str| {
            let text =
                format!("|PRIMITIVEINDEX={index}|PRIMITIVEOBJECTID={kind}|A={index}{more}\0");
            let mut out = (text.len() as u32).to_le_bytes().to_vec();
            out.extend(text.bytes());
            out
        };
        let data = [
            record(1, "Track", ""),
            record(1, "Pad", ""),
            record(3, "Track", ""),
        ]
        .concat();
        let (out, more) = renumber(
            "UniqueIDPrimitiveInformation",
            &data,
            Kind::Track,
            &BTreeSet::from([1]),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        assert_eq!(more, -1);
        assert!(text.contains("|PRIMITIVEINDEX=1|PRIMITIVEOBJECTID=Pad|A=1"));
        assert!(text.contains("|PRIMITIVEINDEX=2|PRIMITIVEOBJECTID=Track|A=3"));
        let data = record(1, "Track", "|COUNT=2");
        assert!(renumber("Other", &data, Kind::Track, &BTreeSet::from([1])).is_none());
        assert_eq!(with_parameters("Other", &data), [(Kind::Track, 1)]);
        let link = |via: usize, kind: usize| {
            let text = format!("|PRIMITIVEINDEX={via}|VIASTRUCTUREINDEX={kind}\0");
            let mut out = (text.len() as u32).to_le_bytes().to_vec();
            out.extend(text.bytes());
            out
        };
        let data = [link(0, 0), link(1, 1), link(2, 0)].concat();
        let gone = BTreeSet::from([1]);
        let vias = renumber("ViaStructures", &data, Kind::Via, &gone).unwrap();
        assert_eq!(vias, ([link(0, 0), link(1, 0)].concat(), -1));
        let tracks = renumber("ViaStructures", &data, Kind::Track, &gone).unwrap();
        assert_eq!(tracks, (data, 0));
        let more = b"|PRIMITIVEINDEX=2|COUNT=1\0";
        let data = [&(more.len() as u32).to_le_bytes()[..], more].concat();
        let owners = |storage: &str| with_parameters(storage, &data);
        assert_eq!(owners("ViaStructures"), [(Kind::Via, 2)]);
        assert_eq!(owners("Other"), []);
    }
}
