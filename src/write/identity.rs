//! A footprint numbers all primitives in Data order, including drawings and component bodies.
//! The GUID type for a region or a body differs from its record byte.

use std::collections::HashSet;
use std::hash::BuildHasher;

use super::edit::Primitive;
use super::{block, kind, unique_id};
use crate::compound_writer::Writer;
use crate::primitive_guids::Table;
use crate::props::{Props, raw_records};

fn tag(kind: u8) -> u32 {
    match kind {
        kind::REGION => 89,
        kind::BODY => 90,
        other => u32::from(other),
    }
}

/// Keep gaps in sparse tables. A footprint's own row (85) and unknown types have
/// no known position in Data. Keep those rows in place, including their index.
pub(super) fn remap(
    streams: &mut Writer,
    storage: &str,
    kinds: &[u8],
    places: &[Option<u32>],
    order: &[Option<usize>],
    records: &[Primitive],
) -> Option<()> {
    let path = format!("{storage}/PrimitiveGuids");
    if !streams.is_storage(&path) {
        return Some(());
    }
    let header = format!("{path}/Header");
    let data = format!("{path}/Data");
    let mut table = Table::parse(streams.stream(&header), streams.stream(&data)?)?;
    let mut kept = Vec::with_capacity(table.rows.len());
    let mut seen = HashSet::new();
    for mut row in table.rows.iter().copied() {
        let id = u32::from_le_bytes(row[..4].try_into().ok()?);
        if matches!(id, 1..=6 | 89 | 90) {
            let old = u32::from_le_bytes(row[4..8].try_into().ok()?) as usize;
            if tag(*kinds.get(old)?) != id || !seen.insert(old) {
                return None;
            }
            let Some(index) = places[old] else { continue };
            row[4..8].copy_from_slice(&index.to_le_bytes());
        }
        kept.push(row);
    }
    for (i, (old, record)) in order.iter().zip(records).enumerate() {
        if old.is_none() {
            kept.push(table.new_row(tag(record.kind), u32::try_from(i).ok()?)?);
        }
    }
    let count = u32::try_from(kept.len()).ok()?;
    streams.set_stream(&header, count.to_le_bytes().to_vec());
    streams.set_stream(&data, kept.into_flattened());
    Some(())
}

/// A library with short pad IDs needs one for each added pad, even if a
/// removed pad occupied its position. Reserve the removed IDs as well.
pub(super) fn add_pad_ids(
    original: &[u8],
    order: &[Option<usize>],
    records: &[Primitive],
    (mut out, mut count): (Vec<u8>, u32),
) -> Option<(Vec<u8>, u32)> {
    let mut used: HashSet<_> = raw_records(original)
        .map(|(_, body)| Props::parse(body).str("UNIQUEID").to_owned())
        .collect();
    for (i, (old, record)) in order.iter().zip(records).enumerate() {
        if old.is_some() || record.kind != kind::PAD {
            continue;
        }
        let id = (0..=used.len()).find_map(|attempt| {
            let seed = used.hasher().hash_one((i, attempt));
            let id = unique_id(&seed.to_string());
            used.insert(id.clone()).then_some(id)
        })?;
        let row = format!("|PRIMITIVEINDEX={i}|PRIMITIVEOBJECTID=Pad|UNIQUEID={id}\0");
        block(&mut out, row.as_bytes());
        count = count.checked_add(1)?;
    }
    Some((out, count))
}
