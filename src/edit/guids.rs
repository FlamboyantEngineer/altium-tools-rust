//! A `PcbDoc`'s `PrimitiveGuids` table addresses each object by its index in its own stream.
//! The rows can be in any order, and some objects have no row.

use crate::primitive_guids::Table;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::{Edit, EditError, Kind, damaged, split};

pub(super) const STORAGE: &str = "PrimitiveGuids";

// The upper bytes are part of the type. In particular these are not PcbLib object IDs.
const TYPES: [(u32, Kind); 3] = [
    (0x0D01, Kind::Arc),
    (0x0F03, Kind::Via),
    (0x1004, Kind::Track),
];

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
    let mut table = Table::parse(header.as_deref(), &data).ok_or_else(|| damaged(STORAGE))?;
    let mut rows = table.rows.to_vec();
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
                let row = table
                    .new_row(tag, index)
                    .ok_or_else(|| super::unsupported("cannot allocate a new primitive GUID"))?;
                out.push(row);
            }
        }
        rows = out;
    }
    let more = rows.len() as i64 - table.rows.len() as i64;
    edit.set(&name, rows.into_flattened(), more);
    Ok(())
}
