//! A small writer for OLE compound files (MS-CFB version 3, 512-byte sectors), the container
//! of Altium's binary documents. It is the counterpart of [`crate::compound`]: streams are added
//! by path, storages are created on the way, and [`Writer::finish`] lays the file out. An
//! existing file becomes a writer with [`crate::compound::Compound::to_writer`].
//!
//! Streams under 4096 bytes go to the mini stream, as the format requires. Siblings form a
//! balanced binary tree in the format's name order, coloured so that it is a valid red-black
//! tree (only the deepest, incomplete level is red).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const SECTOR: usize = 512;
const MINI_SECTOR: usize = 64;
const MINI_CUTOFF: usize = 4096;
const DIR_ENTRY_LEN: usize = 128;
/// FAT entries per sector, and DIFAT entries per DIFAT sector (the last holds the next link).
const PER_SECTOR: usize = SECTOR / 4;
const HEADER_DIFAT: usize = 109;

const FREE: u32 = 0xFFFF_FFFF;
const END: u32 = 0xFFFF_FFFE;
const FAT_SECT: u32 = 0xFFFF_FFFD;
const DIFAT_SECT: u32 = 0xFFFF_FFFC;
const NO_ENTRY: u32 = 0xFFFF_FFFF;

const STORAGE: u8 = 1;
const STREAM: u8 = 2;
const ROOT: u8 = 5;
const RED: u8 = 0;
const BLACK: u8 = 1;

/// Bytes of a directory entry from its class id to its times: class id, state bits, created,
/// modified. They are copied from file to file and mean nothing here.
pub(crate) const META_LEN: usize = 36;
/// Most UTF-16 code units in an entry's name.
const MAX_NAME: usize = 31;

#[derive(Clone)]
struct Node {
    name: String,
    kind: u8,
    meta: [u8; META_LEN],
    children: Vec<usize>,
    /// Shared between copies of a writer, which can hold large models.
    data: Arc<Vec<u8>>,
}

/// What the format compares names by: the length in UTF-16 code units, then the units in upper
/// case. Two names with one key are one entry, and siblings are ordered by it.
pub(crate) type NameKey = (usize, Vec<u16>);

/// The [`NameKey`] of `name`. Only one-to-one upper-case forms count, as in the format.
pub(crate) fn name_key(name: &str) -> NameKey {
    // Each ASCII byte is already one UTF-16 unit, including after case folding.
    if name.is_ascii() {
        let key = name
            .bytes()
            .map(|b| u16::from(b.to_ascii_uppercase()))
            .collect();
        return (name.len(), key);
    }
    let up = |c: u16| {
        let mut upper = char::from_u32(u32::from(c))?.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(one), None) => u16::try_from(u32::from(one)).ok(),
            _ => None,
        }
    };
    let key: Vec<u16> = name.encode_utf16().map(|c| up(c).unwrap_or(c)).collect();
    (key.len(), key)
}

/// Whether two names are the same without regard to case, by the rule of the container. Items
/// are compared by it too, so that no two of them can want one storage.
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    name_key(a) == name_key(b)
}

/// Hands out storage names that differ from each other and from the format's own entries.
pub(crate) struct StorageNames {
    used: HashSet<NameKey>,
    /// Distinct names can lose their last two units to the same suffix.
    next: HashMap<NameKey, usize>,
}

impl StorageNames {
    /// Starts with the names in `reserved` in use.
    pub(crate) fn new<'a>(reserved: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            used: reserved.into_iter().map(name_key).collect(),
            next: HashMap::new(),
        }
    }

    /// A storage name for the item `name`: without the characters compound files reserve, cut
    /// to the format's length, and with a `~1` suffix when that is taken.
    pub(crate) fn give(&mut self, name: &str) -> String {
        let base: String = cut_name(name, MAX_NAME)
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '!' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        if self.used.insert(name_key(&base)) {
            return base;
        }
        // After ~1 fits, every later suffix keeps the same prefix or a shorter one.
        let prefix = name_key(cut_name(&base, MAX_NAME - 2));
        let next = self.next.entry(prefix).or_insert(1);
        loop {
            let suffix = format!("~{next}");
            *next += 1;
            let candidate = format!("{}{suffix}", cut_name(&base, MAX_NAME - suffix.len()));
            if self.used.insert(name_key(&candidate)) {
                return candidate;
            }
        }
    }
}

/// Builds a compound file in memory. A copy shares the bytes of the streams.
#[derive(Clone)]
pub(crate) struct Writer {
    /// The root first. Entries that were cleared stay, without a parent.
    nodes: Vec<Node>,
    /// Each entry under its parent, by name.
    index: HashMap<(usize, NameKey), usize>,
}

impl Writer {
    /// The root storage's number.
    pub(crate) const ROOT: usize = 0;

    pub(crate) fn new() -> Self {
        Self {
            nodes: vec![Node {
                name: "Root Entry".to_owned(),
                kind: ROOT,
                meta: [0; META_LEN],
                children: Vec::new(),
                data: Arc::default(),
            }],
            index: HashMap::new(),
        }
    }

    /// Adds a storage, or a stream when there is `data`, under `parent` and returns its number.
    /// `None` when `parent` has an entry of this name.
    pub(crate) fn add(
        &mut self,
        parent: usize,
        name: &str,
        meta: [u8; META_LEN],
        data: Option<Arc<Vec<u8>>>,
    ) -> Option<usize> {
        let name = cut_name(name, MAX_NAME);
        let id = self.nodes.len();
        match self.index.entry((parent, name_key(name))) {
            std::collections::hash_map::Entry::Occupied(_) => return None,
            std::collections::hash_map::Entry::Vacant(slot) => slot.insert(id),
        };
        self.nodes.push(Node {
            name: name.to_owned(),
            kind: if data.is_some() { STREAM } else { STORAGE },
            meta,
            children: Vec::new(),
            data: data.unwrap_or_default(),
        });
        self.nodes[parent].children.push(id);
        Some(id)
    }

    /// Sets the class id, state bits and times of the root storage.
    pub(crate) fn set_root_meta(&mut self, meta: [u8; META_LEN]) {
        self.nodes[Self::ROOT].meta = meta;
    }

    fn find(&self, path: &str) -> Option<usize> {
        path.split('/').try_fold(Self::ROOT, |at, part| {
            self.index.get(&(at, name_key(part))).copied()
        })
    }

    /// Whether there is a storage or a stream at `path`.
    pub(crate) fn has(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    /// A storage in the way of a new stream must keep all of its children.
    pub(crate) fn is_storage(&self, path: &str) -> bool {
        self.find(path)
            .is_some_and(|i| self.nodes[i].kind == STORAGE)
    }

    /// The bytes of the stream at `path`, such as `Library/Models/Data`.
    pub(crate) fn stream(&self, path: &str) -> Option<&[u8]> {
        let node = &self.nodes[self.find(path)?];
        (node.kind == STREAM).then_some(node.data.as_slice())
    }

    /// The stream at `path`, shared with this writer.
    pub(crate) fn shared(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        let node = &self.nodes[self.find(path)?];
        (node.kind == STREAM).then(|| Arc::clone(&node.data))
    }

    /// Names of the entries at the root.
    pub(crate) fn root_names(&self) -> impl Iterator<Item = &str> {
        let root = &self.nodes[Self::ROOT];
        root.children.iter().map(|&c| self.nodes[c].name.as_str())
    }

    /// A writer that holds only these entries of the root, with everything in them.
    pub(crate) fn part(&self, roots: &[&str]) -> Self {
        let mut out = Self::new();
        let own = roots.iter().filter_map(|n| self.find(n));
        let mut left: Vec<(usize, usize)> = own.map(|at| (at, Self::ROOT)).collect();
        while let Some((at, to)) = left.pop() {
            let node = &self.nodes[at];
            let data = (node.kind == STREAM).then(|| Arc::clone(&node.data));
            if let Some(new) = out.add(to, &node.name, node.meta, data) {
                left.extend(node.children.iter().map(|&c| (c, new)));
            }
        }
        out
    }

    /// Adds the stream at `path`, which is new: two items must never share one.
    pub(crate) fn add_stream(&mut self, path: &str, data: impl Into<Arc<Vec<u8>>>) {
        debug_assert!(self.find(path).is_none(), "{path} is written twice");
        self.set_stream(path, data);
    }

    /// Adds the stream at `path`, or replaces it.
    pub(crate) fn set_stream(&mut self, path: &str, data: impl Into<Arc<Vec<u8>>>) {
        let data = data.into();
        let mut at = Self::ROOT;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let kind = if parts.peek().is_some() {
                STORAGE
            } else {
                STREAM
            };
            let found = self.index.get(&(at, name_key(part))).copied();
            let added = || (kind == STREAM).then(Arc::default);
            let Some(entry) = found.or_else(|| self.add(at, part, [0; META_LEN], added())) else {
                return;
            };
            at = entry;
            // A damaged library can hold a stream where a storage belongs, or the reverse.
            if self.nodes[at].kind != kind {
                self.clear(at);
                self.nodes[at].kind = kind;
            }
        }
        self.nodes[at].data = data;
    }

    /// Puts everything in the root's storage `old` of `from` into the storage `new`, which loses what it had.
    pub(crate) fn copy_storage(&mut self, from: &Self, old: &str, new: &str) {
        let Some(source) = from.find(old) else { return };
        self.clear_storage(new);
        let there = self.find(new);
        let Some(to) = there.or_else(|| self.add(Self::ROOT, new, from.nodes[source].meta, None))
        else {
            return;
        };
        let mut left = vec![(source, to)];
        while let Some((at, to)) = left.pop() {
            for &child in &from.nodes[at].children {
                let node = &from.nodes[child];
                let data = (node.kind == STREAM).then(|| Arc::clone(&node.data));
                if let Some(copy) = self.add(to, &node.name, node.meta, data) {
                    left.push((child, copy));
                }
            }
        }
    }

    /// Removes everything in the storage at `path`, which itself stays.
    pub(crate) fn clear_storage(&mut self, path: &str) {
        if let Some(at) = self.find(path) {
            self.clear(at);
        }
    }

    /// Removes the entry at `path` with everything in it.
    pub(crate) fn remove(&mut self, path: &str) {
        let Some(at) = self.find(path) else { return };
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = if parent.is_empty() {
            Some(Self::ROOT)
        } else {
            self.find(parent)
        };
        let Some(parent) = parent.filter(|_| at != Self::ROOT) else {
            return;
        };
        self.clear(at);
        self.index.remove(&(parent, name_key(name)));
        self.nodes[parent].children.retain(|&c| c != at);
    }

    /// Gives the root's entry `old` the name `new`, which no other entry has.
    pub(crate) fn rename(&mut self, old: &str, new: &str) {
        let Some(at) = self.index.remove(&(Self::ROOT, name_key(old))) else {
            return;
        };
        debug_assert!(self.find(new).is_none(), "{new} is taken");
        self.index.insert((Self::ROOT, name_key(new)), at);
        self.nodes[at].name = new.to_owned();
    }

    fn clear(&mut self, at: usize) {
        self.nodes[at].data = Arc::default();
        for c in std::mem::take(&mut self.nodes[at].children) {
            let key = name_key(&self.nodes[c].name);
            self.index.remove(&(at, key));
            self.nodes[c].data = Arc::default();
        }
    }

    /// Lays out the file.
    pub(crate) fn finish(self) -> Vec<u8> {
        let mut nodes = self.nodes;
        // Directory ids in depth-first order, the root first.
        let mut order = Vec::with_capacity(nodes.len());
        let mut stack = vec![0usize];
        while let Some(n) = stack.pop() {
            order.push(n);
            for &c in nodes[n].children.iter().rev() {
                stack.push(c);
            }
        }
        let mut id_of = vec![0u32; nodes.len()];
        for (i, &n) in order.iter().enumerate() {
            id_of[n] = i as u32;
        }
        let mut left = vec![NO_ENTRY; nodes.len()];
        let mut right = vec![NO_ENTRY; nodes.len()];
        let mut child = vec![NO_ENTRY; nodes.len()];
        let mut color = vec![BLACK; nodes.len()];
        // Directory ids are fixed. Sort the child lists in place using the keys
        // already computed when adding the entries.
        let mut keys = vec![None; nodes.len()];
        for ((_, key), &id) in &self.index {
            keys[id] = Some(key);
        }
        for (n, node) in nodes.iter_mut().enumerate() {
            if node.children.is_empty() {
                continue;
            }
            let sorted = &mut node.children;
            sorted.sort_unstable_by_key(|&c| keys[c]);
            let depth = usize::BITS - sorted.len().leading_zeros();
            let full = sorted.len() + 1 == 1 << depth;
            let mut tree = Tree {
                left: &mut left,
                right: &mut right,
                color: &mut color,
                red_depth: if full { u32::MAX } else { depth - 1 },
            };
            let root = tree.build(sorted, 0);
            child[n] = root.map_or(NO_ENTRY, |r| id_of[r]);
        }

        // The tree links node indices; the file holds directory ids.
        for link in left.iter_mut().chain(&mut right) {
            if *link != NO_ENTRY {
                *link = id_of[*link as usize];
            }
        }

        // Stream placement: small streams in the mini stream, the rest in sectors.
        let mut mini_stream = Vec::new();
        let mut mini_fat: Vec<u32> = Vec::new();
        let mut start = vec![END; nodes.len()];
        let mut big: Vec<usize> = Vec::new();
        for &n in &order {
            let node = &nodes[n];
            if node.kind != STREAM || node.data.is_empty() {
                continue;
            }
            if node.data.len() < MINI_CUTOFF {
                let first = mini_fat.len();
                let count = node.data.len().div_ceil(MINI_SECTOR);
                for i in 0..count {
                    mini_fat.push(if i + 1 == count {
                        END
                    } else {
                        (first + i + 1) as u32
                    });
                }
                start[n] = first as u32;
                mini_stream.extend_from_slice(&node.data);
                mini_stream.resize(mini_fat.len() * MINI_SECTOR, 0);
            } else {
                big.push(n);
            }
        }
        let sectors = |len: usize| len.div_ceil(SECTOR);
        let dir_sectors = sectors(order.len() * DIR_ENTRY_LEN);
        let mini_fat_sectors = sectors(mini_fat.len() * 4);
        let mini_stream_sectors = sectors(mini_stream.len());
        let data_sectors: usize = big.iter().map(|&n| sectors(nodes[n].data.len())).sum();
        let used = dir_sectors + mini_fat_sectors + mini_stream_sectors + data_sectors;
        let (mut fat_sectors, mut difat_sectors) = (0, 0);
        loop {
            let need = (used + fat_sectors + difat_sectors).div_ceil(PER_SECTOR);
            let difat = need.saturating_sub(HEADER_DIFAT).div_ceil(PER_SECTOR - 1);
            if need == fat_sectors && difat == difat_sectors {
                break;
            }
            (fat_sectors, difat_sectors) = (need, difat);
        }
        let total = used + fat_sectors + difat_sectors;
        let mut fat = vec![FREE; fat_sectors * PER_SECTOR];
        let mut next = 0usize;
        let mut chain = |fat: &mut Vec<u32>, count: usize| -> u32 {
            if count == 0 {
                return END;
            }
            let first = next;
            for i in 0..count {
                fat[first + i] = if i + 1 == count {
                    END
                } else {
                    (first + i + 1) as u32
                };
            }
            next += count;
            first as u32
        };
        let dir_start = chain(&mut fat, dir_sectors);
        let mini_fat_start = chain(&mut fat, mini_fat_sectors);
        let mini_stream_start = chain(&mut fat, mini_stream_sectors);
        for &n in &big {
            start[n] = chain(&mut fat, sectors(nodes[n].data.len()));
        }
        let fat_ids: Vec<u32> = (used..used + fat_sectors).map(|s| s as u32).collect();
        let difat_ids: Vec<u32> = (used + fat_sectors..total).map(|s| s as u32).collect();
        for &s in &fat_ids {
            fat[s as usize] = FAT_SECT;
        }
        for &s in &difat_ids {
            fat[s as usize] = DIFAT_SECT;
        }

        let mut out = Vec::with_capacity(SECTOR * (total + 1));
        // Header.
        out.extend_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        out.extend_from_slice(&[0; 16]);
        put16(&mut out, 0x003E);
        put16(&mut out, 3);
        put16(&mut out, 0xFFFE);
        put16(&mut out, 9);
        put16(&mut out, 6);
        out.extend_from_slice(&[0; 6]);
        put32(&mut out, 0); // directory sectors: always 0 in version 3
        put32(&mut out, fat_sectors as u32);
        put32(&mut out, dir_start);
        put32(&mut out, 0);
        put32(&mut out, MINI_CUTOFF as u32);
        put32(&mut out, mini_fat_start);
        put32(&mut out, mini_fat_sectors as u32);
        put32(&mut out, difat_ids.first().copied().unwrap_or(END));
        put32(&mut out, difat_sectors as u32);
        for i in 0..HEADER_DIFAT {
            put32(&mut out, fat_ids.get(i).copied().unwrap_or(FREE));
        }
        debug_assert_eq!(out.len(), SECTOR);

        // Directory.
        let mut dir = Vec::with_capacity(dir_sectors * SECTOR);
        for &n in &order {
            let node = &nodes[n];
            let name: Vec<u16> = node.name.encode_utf16().collect();
            let mut name_bytes = [0u8; 64];
            for (i, c) in name.iter().enumerate() {
                name_bytes[2 * i..2 * i + 2].copy_from_slice(&c.to_le_bytes());
            }
            dir.extend_from_slice(&name_bytes);
            put16(&mut dir, ((name.len() + 1) * 2) as u16);
            dir.push(node.kind);
            dir.push(if n == 0 { BLACK } else { color[n] });
            put32(&mut dir, if n == 0 { NO_ENTRY } else { left[n] });
            put32(&mut dir, if n == 0 { NO_ENTRY } else { right[n] });
            put32(&mut dir, child[n]);
            dir.extend_from_slice(&node.meta);
            let (first, size) = match node.kind {
                ROOT if !mini_stream.is_empty() => (mini_stream_start, mini_stream.len()),
                STREAM => (start[n], node.data.len()),
                _ => (if node.kind == STORAGE { 0 } else { END }, 0),
            };
            put32(&mut dir, first);
            put32(&mut dir, size as u32);
            put32(&mut dir, 0);
        }
        // Unused entries in the last directory sector.
        while dir.len() < dir_sectors * SECTOR {
            dir.extend_from_slice(&[0; 64]);
            put16(&mut dir, 0);
            dir.push(0);
            dir.push(RED);
            put32(&mut dir, NO_ENTRY);
            put32(&mut dir, NO_ENTRY);
            put32(&mut dir, NO_ENTRY);
            dir.extend_from_slice(&[0; DIR_ENTRY_LEN - 80]);
        }
        let push_sectors = |out: &mut Vec<u8>, data: &[u8]| {
            out.extend_from_slice(data);
            let pad = data.len().div_ceil(SECTOR) * SECTOR - data.len();
            out.resize(out.len() + pad, 0);
        };
        push_sectors(&mut out, &dir);
        let mut mf = Vec::with_capacity(mini_fat.len() * 4);
        for v in &mini_fat {
            put32(&mut mf, *v);
        }
        if !mf.is_empty() {
            mf.resize(mini_fat_sectors * SECTOR, 0xFF);
        }
        push_sectors(&mut out, &mf);
        push_sectors(&mut out, &mini_stream);
        for &n in &big {
            push_sectors(&mut out, &nodes[n].data);
        }
        for v in &fat {
            put32(&mut out, *v);
        }
        for (i, _) in difat_ids.iter().enumerate() {
            let from = HEADER_DIFAT + i * (PER_SECTOR - 1);
            for k in 0..PER_SECTOR - 1 {
                put32(&mut out, fat_ids.get(from + k).copied().unwrap_or(FREE));
            }
            put32(&mut out, difat_ids.get(i + 1).copied().unwrap_or(END));
        }
        debug_assert_eq!(out.len(), SECTOR * (total + 1));
        out
    }
}

/// A name cut to `most` UTF-16 code units.
fn cut_name(name: &str, most: usize) -> &str {
    // UTF-8 uses at least one byte per UTF-16 unit.
    if name.len() <= most {
        return name;
    }
    if name.as_bytes()[..most].is_ascii() {
        return &name[..most];
    }
    let mut units = 0;
    for (index, c) in name.char_indices() {
        units += c.len_utf16();
        if units > most {
            return &name[..index];
        }
    }
    name
}

struct Tree<'a> {
    left: &'a mut [u32],
    right: &'a mut [u32],
    color: &'a mut [u8],
    red_depth: u32,
}

impl Tree<'_> {
    /// Links `sorted` (node indices) into a balanced tree and returns its root. Links hold node
    /// indices here; [`Writer::finish`] turns them into directory ids.
    fn build(&mut self, sorted: &[usize], depth: u32) -> Option<usize> {
        if sorted.is_empty() {
            return None;
        }
        let mid = sorted.len() / 2;
        let n = sorted[mid];
        self.color[n] = if depth == self.red_depth { RED } else { BLACK };
        let l = self.build(&sorted[..mid], depth + 1);
        let r = self.build(&sorted[mid + 1..], depth + 1);
        self.left[n] = l.map_or(NO_ENTRY, |v| v as u32);
        self.right[n] = r.map_or(NO_ENTRY, |v| v as u32);
        Some(n)
    }
}

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
