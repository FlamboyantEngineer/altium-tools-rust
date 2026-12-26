//! Board and footprint GUIDs share the same row framing, but use different object IDs and indices.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};

const SIZE: usize = 24;

pub(crate) struct Table<'a> {
    pub(crate) rows: &'a [[u8; SIZE]],
    used: HashSet<[u8; 16]>,
    state: RandomState,
}

impl<'a> Table<'a> {
    pub(crate) fn parse(header: Option<&[u8]>, data: &'a [u8]) -> Option<Self> {
        let (rows, tail) = data.as_chunks::<SIZE>();
        let count = u32::try_from(rows.len()).ok()?;
        if !tail.is_empty() || header? != count.to_le_bytes() {
            return None;
        }
        // Plain and shape-based versions of regions and bodies can share a GUID.
        let used = rows
            .iter()
            .map(|row| std::array::from_fn(|i| row[8 + i]))
            .collect();
        Some(Self {
            rows,
            used,
            state: RandomState::new(),
        })
    }

    /// Reserve the original IDs, including those of objects removed by this edit.
    pub(crate) fn new_row(&mut self, tag: u32, index: u32) -> Option<[u8; SIZE]> {
        for attempt in 0..=self.used.len() {
            let mut id = [0; 16];
            for (half, bytes) in id.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                bytes.copy_from_slice(
                    &self
                        .state
                        .hash_one((tag, index, attempt, half))
                        .to_le_bytes(),
                );
            }
            // The first three fields of a Windows GUID are little endian.
            id[7] = (id[7] & 0x0F) | 0x40;
            id[8] = (id[8] & 0x3F) | 0x80;
            if self.used.insert(id) {
                let mut row = [0; SIZE];
                row[..4].copy_from_slice(&tag.to_le_bytes());
                row[4..8].copy_from_slice(&index.to_le_bytes());
                row[8..].copy_from_slice(&id);
                return Some(row);
            }
        }
        None
    }
}
