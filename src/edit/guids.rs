//! A `PcbDoc`'s `PrimitiveGuids` table addresses each object by its index in its own stream.
//! The rows can be in any order, and some objects have no row.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{BuildHasher, RandomState};

use super::{Edit, EditError, Kind, damaged, split};

pub(super) const STORAGE: &str = "PrimitiveGuids";
const SIZE: usize = 24;

// The upper bytes are part of the type. In particular these are not PcbLib object IDs.
const TYPES: [(u32, Kind); 3] = [
    (0x0D01, Kind::Arc),
    (0x0F03, Kind::Via),
    (0x1004, Kind::Track),
];

/// A fresh object identity, including when an ordinal from an earlier edit gets used again.
/// These are local identifiers. Check against all old IDs, including those just removed.
fn fresh(
    state: &RandomState,
    tag: u32,
    index: u32,
    used: &mut HashSet<[u8; 16]>,
) -> Result<[u8; 16], EditError> {
    for attempt in 0..=used.len() {
        let mut id = [0; 16];
        for (half, bytes) in id.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            bytes.copy_from_slice(&state.hash_one((tag, index, attempt, half)).to_le_bytes());
        }
        // The first three fields of a Windows GUID are little endian.
        id[7] = (id[7] & 0x0F) | 0x40;
        id[8] = (id[8] & 0x3F) | 0x80;
        if used.insert(id) {
            return Ok(id);
        }
    }
    Err(super::unsupported("cannot allocate a new primitive GUID"))
}

/// Apply removals and additions together. A replacement can leave the count unchanged
/// but must never inherit the deleted object's GUID.
pub(super) fn update(
    edit: &mut Edit<'_>,
    gone: &BTreeMap<Kind, BTreeSet<usize>>,
    new: &BTreeMap<Kind, Vec<Vec<u8>>>,
) -> Result<(), EditError> {
    if gone.is_empty() && new.is_empty() {
        return Ok(());
    }
    let Some(name) = edit
        .cf
        .root_storages()
        .into_iter()
        .find(|s| s.eq_ignore_ascii_case(STORAGE))
    else {
        return Ok(());
    };
    let header = edit.cf.stream("/PrimitiveGuids/Header");
    let data = edit
        .cf
        .stream("/PrimitiveGuids/Data")
        .ok_or_else(|| damaged(STORAGE))?;
    let (rows, tail) = data.as_chunks::<SIZE>();
    let count = u32::try_from(rows.len()).map_err(|_| damaged(STORAGE))?;
    if !tail.is_empty() || header.as_deref() != Some(count.to_le_bytes().as_slice()) {
        return Err(damaged(STORAGE));
    }
    // Plain and shape-based versions of regions and bodies can share a GUID.
    let mut used: HashSet<[u8; 16]> = rows
        .iter()
        .map(|row| std::array::from_fn(|i| row[8 + i]))
        .collect();
    let state = RandomState::new();
    let mut rows = rows.to_vec();
    for (tag, kind) in TYPES {
        let removed: Vec<_> = gone.get(&kind).into_iter().flatten().copied().collect();
        let added = new.get(&kind).map_or(0, Vec::len);
        if removed.is_empty() && added == 0 {
            continue;
        }
        let stream = kind.stream();
        let original = edit
            .cf
            .stream(&format!("/{stream}/Data"))
            .unwrap_or_default();
        let total = split(&original).ok_or_else(|| damaged(stream))?.len();
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(rows.len());
        for mut row in rows {
            if row[..4] == tag.to_le_bytes() {
                let index = u32::from_le_bytes([row[4], row[5], row[6], row[7]]) as usize;
                if index >= total || !seen.insert(index) {
                    return Err(damaged(STORAGE));
                }
                let Err(before) = removed.binary_search(&index) else {
                    continue;
                };
                row[4..8].copy_from_slice(&((index - before) as u32).to_le_bytes());
            }
            out.push(row);
        }
        // Follow the file's convention. Keep gaps, and never start a new type of GUID.
        if !seen.is_empty() {
            let first = total
                .checked_sub(removed.len())
                .ok_or_else(|| damaged(stream))?;
            let end = first.checked_add(added).ok_or_else(|| damaged(stream))?;
            for index in first..end {
                let index = u32::try_from(index).map_err(|_| damaged(stream))?;
                let mut row = [0; SIZE];
                row[..4].copy_from_slice(&tag.to_le_bytes());
                row[4..8].copy_from_slice(&index.to_le_bytes());
                row[8..].copy_from_slice(&fresh(&state, tag, index, &mut used)?);
                out.push(row);
            }
        }
        rows = out;
    }
    let more = rows.len() as i64 - i64::from(count);
    edit.set(&name, rows.into_flattened(), more);
    Ok(())
}
