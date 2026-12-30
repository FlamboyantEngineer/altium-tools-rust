//! A small read-only reader for OLE compound files (MS-CFB), the container of Altium's binary
//! documents.
//!
//! Altium only needs to list the storages under the root and read streams by path, so this
//! covers just that: the header, the sector allocation table (FAT), the mini stream and the
//! directory. Version 3 (512-byte sectors) and version 4 (4096-byte sectors) files are read.

use std::collections::{HashMap, HashSet};
use std::io;

use ecad_model::Diagnostic;

use crate::compound_writer::{META_LEN, NameKey, Writer, name_key};

const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// End of a sector chain, and "no entry" in the directory tree.
const END: u32 = 0xFFFF_FFFE;
const NO_ENTRY: u32 = 0xFFFF_FFFF;
/// Sector ids above this are markers (free, end of chain, FAT, DIFAT), not sectors.
const MAX_SECTOR: u32 = 0xFFFF_FFFA;
const DIR_ENTRY_LEN: usize = 128;
const STORAGE: u8 = 1;
const STREAM: u8 = 2;
const ROOT: u8 = 5;

/// One directory entry.
#[derive(Debug, Clone)]
struct Entry {
    name: String,
    kind: u8,
    /// Class id, state bits and times, kept for files that are written again.
    meta: [u8; META_LEN],
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

/// An opened compound file, borrowing the file's bytes.
#[derive(Debug)]
pub struct Compound<'a> {
    data: &'a [u8],
    sector_size: usize,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    mini_stream: Vec<u8>,
    mini_cutoff: u64,
    entries: Vec<Entry>,
    /// Each storage's children in directory order.
    children: HashMap<usize, Vec<usize>>,
    /// Each entry under its parent storage, by name: lookups are by name without
    /// case, and a library holds thousands of storages, so a scan per lookup is quadratic.
    index: HashMap<(usize, NameKey), usize>,
    /// What each entry's sector chain gives, found once when the file is opened.
    states: Vec<State>,
    /// Entries that no path reaches: another entry of their storage has the name, or it holds a
    /// slash, which the format forbids.
    hidden: Vec<usize>,
    /// Storages whose list of entries is broken, so that some of theirs are missing.
    broken: Vec<usize>,
}

/// What the sector chain of a stream gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Every byte the directory declares. Also what is not a stream.
    Whole,
    /// The end is missing with the end of the file.
    Cut,
    /// Not the declared bytes: the chain leaves its table, loops, ends early, or runs into
    /// sectors that another entry owns. A valid file never shares sectors, and reading a
    /// shared chain once per entry would let a small file expand without bound (many footprints
    /// pointing at one large stream).
    Unreadable,
}

/// The code of the warning about damaged streams.
pub const DAMAGED: &str = "altium.container.damaged-stream";

/// Names for a message: the first few, and how many there are.
#[derive(Default)]
pub struct Listed {
    shown: Vec<String>,
    count: usize,
}

impl Listed {
    /// Names shown, and characters of each, so that a damaged file does not flood the message.
    const SHOWN: usize = 8;
    const LENGTH: usize = 80;

    /// Counts a name and shows it when there is room and it is not shown yet.
    pub fn add(&mut self, name: impl FnOnce() -> String) {
        self.count += 1;
        if self.shown.len() < Self::SHOWN {
            let name: String = name().chars().take(Self::LENGTH).collect();
            if !self.shown.contains(&name) {
                self.shown.push(name);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// `diagnostic` about these names, with how many there are.
    pub fn note(&self, mut diagnostic: Diagnostic) -> Diagnostic {
        diagnostic.items.extend_from_slice(&self.shown);
        diagnostic.times(crate::count(self.count))
    }
}

impl std::fmt::Display for Listed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown.join(", "))?;
        match self.count - self.shown.len() {
            0 => Ok(()),
            more => write!(f, " and {more} more"),
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl<'a> Compound<'a> {
    /// Opens a compound file.
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::InvalidData`] when the bytes are not a compound file or
    /// its tables are broken.
    pub fn open(data: &'a [u8]) -> io::Result<Self> {
        if data.len() < 512 || data[..8] != SIGNATURE {
            return Err(invalid("not a compound file (bad signature)"));
        }
        let sector_size = match u16_at(data, 0x1E) {
            9 => 512,
            12 => 4096,
            _ => return Err(invalid("unsupported compound file sector size")),
        };
        let mut c = Compound {
            data,
            sector_size,
            fat: Vec::new(),
            mini_fat: Vec::new(),
            mini_stream: Vec::new(),
            mini_cutoff: u64::from(u32_at(data, 0x38)),
            entries: Vec::new(),
            children: HashMap::new(),
            index: HashMap::new(),
            states: Vec::new(),
            hidden: Vec::new(),
            broken: Vec::new(),
        };
        // The FAT's sectors are listed in the header (109 ids) and then in a chain of DIFAT
        // sectors, each ending with the id of the next.
        // A file cannot hold more FAT sectors than sectors; the count comes from the file and must
        // not size an allocation unchecked.
        let fat_sectors = u32_at(data, 0x2C) as usize;
        if fat_sectors > data.len() / sector_size {
            return Err(invalid("compound file FAT larger than file"));
        }
        let mut fat_ids: Vec<u32> = (0..109).map(|i| u32_at(data, 0x4C + 4 * i)).collect();
        let mut difat = u32_at(data, 0x44);
        let per_difat = sector_size / 4 - 1;
        let mut seen = HashSet::new();
        while fat_ids.len() < fat_sectors {
            if !seen.insert(difat) {
                return Err(invalid("compound file DIFAT chain loops"));
            }
            let s = c.table_sector(difat)?;
            fat_ids.extend((0..per_difat).map(|i| u32_at(s, 4 * i)));
            difat = u32_at(s, 4 * per_difat);
        }
        let mut fat = Vec::with_capacity(fat_sectors * sector_size / 4);
        for &id in fat_ids.iter().take(fat_sectors) {
            let s = c.table_sector(id)?;
            fat.extend(s.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)));
        }
        c.fat = fat;
        let dir = c.chain(u32_at(data, 0x30), None)?;
        c.entries = dir
            .as_chunks::<DIR_ENTRY_LEN>()
            .0
            .iter()
            .map(|e| {
                let name_len = (u16_at(e, 64) as usize).min(64);
                let units: Vec<u16> = e[..name_len]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|u| u16::from_le_bytes(*u))
                    .take_while(|&u| u != 0)
                    .collect();
                let size = if sector_size == 512 {
                    // Version 3 files may leave junk in the high half.
                    u64::from(u32_at(e, 120))
                } else {
                    u64::from(u32_at(e, 120)) | u64::from(u32_at(e, 124)) << 32
                };
                Entry {
                    name: String::from_utf16_lossy(&units),
                    kind: e[66],
                    meta: std::array::from_fn(|i| e[80 + i]),
                    left: u32_at(e, 68),
                    right: u32_at(e, 72),
                    child: u32_at(e, 76),
                    start: u32_at(e, 116),
                    size,
                }
            })
            .collect();
        let root = c
            .entries
            .first()
            .filter(|e| e.kind == ROOT)
            .ok_or_else(|| invalid("compound file has no root entry"))?;
        let (mini_start, mini_size) = (root.start, root.size);
        let mini_fat_bytes = c.chain(u32_at(data, 0x3C), None)?;
        c.mini_fat = mini_fat_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        c.mini_stream = c.mini_sectors(mini_start, mini_size)?;
        c.build_index();
        let tables = fat_ids.into_iter().take(fat_sectors).chain(seen);
        c.check_chains(u32_at(data, 0x30), u32_at(data, 0x3C), tables)?;
        Ok(c)
    }

    /// The mini stream, which holds the small streams. A chain that comes back to one of its
    /// sectors ends there: what follows would be other streams' bytes. The small streams that
    /// need more are then unreadable, and the rest are not.
    fn mini_sectors(&self, start: u32, size: u64) -> io::Result<Vec<u8>> {
        let mut seen = vec![false; self.fat.len()];
        let mut id = start;
        let mut distinct = 0u64;
        while id != END
            && id <= MAX_SECTOR
            && let Some(seen) = seen.get_mut(id as usize)
            && !std::mem::replace(seen, true)
        {
            distinct += self.sector_size as u64;
            id = self.fat[id as usize];
        }
        let looped = seen.get(id as usize) == Some(&true);
        self.chain(start, Some(if looped { size.min(distinct) } else { size }))
    }

    /// Walks the chain of every reachable stream once and notes what it gives. A chain that
    /// reaches a sector already owned by another entry (or by the directory, the mini FAT or
    /// the mini stream) is unreadable: the first owner in directory index order keeps the
    /// sector. This walks table entries only, so its cost is linear in the number of sectors.
    fn check_chains(
        &mut self,
        directory: u32,
        mini_fat: u32,
        tables: impl Iterator<Item = u32>,
    ) -> io::Result<()> {
        let mut used = vec![false; self.data.len() / self.sector_size];
        let mut mini_used = vec![false; self.mini_stream.len() / 64];
        // Each of these FAT and DIFAT sectors passed table_sector. Its table marker alone
        // cannot stop a stream ending on it, since the last link is never followed.
        for id in tables {
            used[id as usize] = true;
        }
        let mut regular = |start, limit| {
            let have = |id| self.sector(id).ok().map(<[u8]>::len);
            walk_owned(&mut used, &self.fat, start, limit, self.sector_size, have)
        };
        regular(directory, u64::MAX);
        regular(mini_fat, u64::MAX);
        // mini_sectors already stopped at any loop. Its remaining bytes back all small
        // streams, so an overlap here could expose table bytes as their contents.
        if let Some(root) = self.entries.first()
            && regular(root.start, self.mini_stream.len() as u64) != State::Whole
        {
            return Err(invalid(
                "compound file mini stream overlaps the directory or allocation tables",
            ));
        }
        let mut states = vec![State::Whole; self.entries.len()];
        let mut reachable = vec![false; self.entries.len()];
        for &i in self.index.values() {
            reachable[i] = true;
        }
        for (i, e) in self.entries.iter().enumerate() {
            if !reachable[i] || e.kind != STREAM {
                continue;
            }
            states[i] = if e.size < self.mini_cutoff {
                walk_owned(&mut mini_used, &self.mini_fat, e.start, e.size, 64, |_| {
                    Some(64)
                })
            } else {
                regular(e.start, e.size)
            };
        }
        self.states = states;
        Ok(())
    }

    fn sector(&self, id: u32) -> io::Result<&'a [u8]> {
        // Checked: on 32-bit targets a large id overflows `usize`.
        let start = (id <= MAX_SECTOR)
            .then(|| (id as usize).checked_add(1)?.checked_mul(self.sector_size))
            .flatten()
            .filter(|&start| start < self.data.len())
            .ok_or_else(|| invalid("compound file sector out of range"))?;
        // A file's last sector may be cut short; read what is there.
        Ok(&self.data[start..start.saturating_add(self.sector_size).min(self.data.len())])
    }

    /// Allocation tables use fixed offsets. A short sector would shift FAT entries or leave
    /// the final DIFAT link outside the slice.
    fn table_sector(&self, id: u32) -> io::Result<&'a [u8]> {
        let sector = self.sector(id)?;
        if sector.len() != self.sector_size {
            return Err(invalid("truncated compound file allocation table"));
        }
        Ok(sector)
    }

    /// Reads a chain of regular sectors, up to `size` bytes when given.
    fn chain(&self, mut id: u32, size: Option<u64>) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let limit = size
            .and_then(|s| usize::try_from(s).ok())
            .unwrap_or(usize::MAX);
        let mut steps = 0;
        while id != END && id <= MAX_SECTOR && out.len() < limit {
            out.extend_from_slice(self.sector(id)?);
            id = *self
                .fat
                .get(id as usize)
                .ok_or_else(|| invalid("compound file chain leaves the FAT"))?;
            steps += 1;
            // A valid chain visits each sector of the file at most once; bounding by the FAT's
            // length instead would let a loop collect ~1000× the file before it is noticed.
            if steps > self.data.len() / self.sector_size + 1 {
                return Err(invalid("compound file chain loops"));
            }
        }
        out.truncate(limit);
        Ok(out)
    }

    /// Reads a chain of 64-byte mini sectors from the mini stream.
    fn mini_chain(&self, mut id: u32, size: u64) -> io::Result<Vec<u8>> {
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let mut out = Vec::with_capacity(size.min(self.mini_stream.len()));
        let mut steps = 0;
        while id != END && id <= MAX_SECTOR && out.len() < size {
            // Index whole mini sectors so a large id cannot wrap a byte offset on wasm32.
            let piece = self
                .mini_stream
                .as_chunks::<64>()
                .0
                .get(id as usize)
                .ok_or_else(|| invalid("compound file mini sector out of range"))?;
            out.extend_from_slice(piece);
            id = *self
                .mini_fat
                .get(id as usize)
                .ok_or_else(|| invalid("compound file chain leaves the mini FAT"))?;
            steps += 1;
            if steps > self.mini_stream.len() / 64 + 1 {
                return Err(invalid("compound file mini chain loops"));
            }
        }
        out.truncate(size);
        Ok(out)
    }

    /// The children of storage `parent`, in directory order (the in-order walk of its
    /// red-black tree). An entry already in `seen` ends that branch: in a valid file each
    /// entry has one parent, and in a broken one this keeps all walks together linear. Also
    /// tells whether every link led to a storage or stream of its own.
    fn walk_children(&self, parent: usize, seen: &mut [bool]) -> (Vec<usize>, bool) {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        let mut whole = true;
        let mut id = self.entries.get(parent).map_or(NO_ENTRY, |e| e.child);
        loop {
            while id != NO_ENTRY {
                let Some(entry) = self
                    .entries
                    .get(id as usize)
                    .filter(|_| !std::mem::replace(&mut seen[id as usize], true))
                else {
                    whole = false;
                    break;
                };
                whole &= matches!(entry.kind, STORAGE | STREAM);
                stack.push(id as usize);
                id = entry.left;
            }
            let Some(i) = stack.pop() else {
                return (out, whole);
            };
            out.push(i);
            id = self.entries[i].right;
        }
    }

    /// Indexes every entry reachable from the root under its parent and name.
    fn build_index(&mut self) {
        let mut seen = vec![false; self.entries.len()];
        seen[0] = true;
        let mut index = HashMap::new();
        let mut storages = vec![0];
        while let Some(parent) = storages.pop() {
            let (children, whole) = self.walk_children(parent, &mut seen);
            if !whole {
                self.broken.push(parent);
            }
            for &i in &children {
                // The first entry of a name in directory order wins.
                let name = &self.entries[i].name;
                let first = *index.entry((parent, name_key(name))).or_insert(i);
                if first != i || name.contains('/') {
                    self.hidden.push(i);
                }
                if self.entries[i].kind == STORAGE {
                    storages.push(i);
                }
            }
            self.children.insert(parent, children);
        }
        self.index = index;
    }

    /// Names of the storages directly under the root, in directory order. Each can be read by
    /// its name: a second storage of one name would answer with the streams of the first, once
    /// per entry, so it is left out and [`Compound::damage`] tells.
    pub fn root_storages(&self) -> impl Iterator<Item = &str> {
        let hidden: HashSet<usize> = self.hidden.iter().copied().collect();
        let root = self.children.get(&0).map_or(&[][..], Vec::as_slice);
        root.iter()
            .copied()
            .filter(move |i| self.entries[*i].kind == STORAGE && !hidden.contains(i))
            .map(move |i| self.entries[i].name.as_str())
    }

    /// A library can lose its header and still have readable items in its root storages.
    pub fn has_item_data(&self) -> bool {
        self.root_storages()
            .any(|name| self.has(&format!("/{name}/Data")))
    }

    /// A writer that holds everything in this file: every storage and stream, with the class
    /// ids and times of the storages. `None` when a stream cannot be read in full, a storage's
    /// list of entries is broken or two entries of one storage have the same name, since writing the rest would lose data, and writing
    /// what a damaged stream gives would make the damage look like good data.
    pub fn to_writer(&self) -> Option<Writer> {
        if !self.broken.is_empty() {
            return None;
        }
        let mut out = Writer::new();
        out.set_root_meta(self.entries.first()?.meta);
        let mut storages = vec![(0, Writer::ROOT)];
        while let Some((from, to)) = storages.pop() {
            for &i in self.children.get(&from)? {
                let e = &self.entries[i];
                match e.kind {
                    STORAGE => storages.push((i, out.add(to, &e.name, e.meta, None)?)),
                    STREAM => {
                        if self.states.get(i) != Some(&State::Whole) {
                            return None;
                        }
                        out.add(to, &e.name, e.meta, Some(self.read(i)?.into()))?;
                    }
                    _ => {}
                }
            }
        }
        Some(out)
    }

    /// Whether the file has an entry at `path`, readable or not.
    pub fn has(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    fn find(&self, path: &str) -> Option<usize> {
        let mut at = 0;
        for name in path.split('/').filter(|n| !n.is_empty()) {
            at = *self.index.get(&(at, name_key(name)))?;
        }
        Some(at)
    }

    /// What is wrong with the streams and storages of the file, as one warning that names them.
    /// [`Compound::stream`] answers `None` both for a stream that is absent, which is normal,
    /// and for one that is damaged; this tells them apart.
    pub fn damage(&self) -> Option<Diagnostic> {
        if self.hidden.is_empty()
            && self.broken.is_empty()
            && self.states.iter().all(|state| *state == State::Whole)
        {
            return None;
        }
        let mut parents = vec![0; self.entries.len()];
        for (&parent, children) in &self.children {
            for &child in children {
                parents[child] = parent;
            }
        }
        // The walk that built the tree reaches each entry once, so parents have no cycle.
        let path = |mut i: usize| {
            let mut parts = vec![self.entries[i].name.as_str()];
            while parents[i] != 0 && parts.len() < 8 {
                i = parents[i];
                parts.push(&self.entries[i].name);
            }
            parts.reverse();
            parts.join("/")
        };
        let mut unreadable = Listed::default();
        let mut cut = Listed::default();
        for (i, state) in self.states.iter().enumerate() {
            match state {
                State::Whole => {}
                State::Cut => cut.add(|| path(i)),
                State::Unreadable => unreadable.add(|| path(i)),
            }
        }
        let mut hidden = Listed::default();
        for &i in &self.hidden {
            hidden.add(|| path(i));
        }
        let mut broken = Listed::default();
        for &i in &self.broken {
            broken.add(|| path(i));
        }
        let lists = [&broken, &unreadable, &cut, &hidden];
        let items: Vec<String> = lists.iter().flat_map(|l| l.shown.iter().cloned()).collect();
        let found = lists.iter().map(|list| list.count).sum();
        let parts: Vec<String> = [
            (broken, "missing from the storage(s)"),
            (unreadable, "damaged and not read"),
            (cut, "cut short by the end of the file"),
            (
                hidden,
                "not read because their name is used twice or is not valid",
            ),
        ]
        .into_iter()
        .filter(|(list, _)| !list.is_empty())
        .map(|(list, what)| format!("{what}: {list}"))
        .collect();
        (!parts.is_empty()).then(|| {
            let text = format!("Parts of the file are {}", parts.join("; "));
            let mut note = Diagnostic::warning(DAMAGED, text).times(crate::count(found));
            note.items = items;
            note
        })
    }

    /// Reads the stream at `path`, such as `/Board6/Data`. Names match without regard to
    /// case, as in the format. `None` when it is absent or damaged, see [`Compound::damage`].
    pub fn stream(&self, path: &str) -> Option<Vec<u8>> {
        self.read(self.find(path)?)
    }

    /// Every stream below the storage `name` with its path from there, in directory order. One that
    /// is damaged has no contents.
    pub fn streams_of(&self, name: &str) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut open: Vec<(usize, String)> = self
            .find(name)
            .map(|i| (i, String::new()))
            .into_iter()
            .collect();
        while let Some((at, path)) = open.pop() {
            for &i in self.children.get(&at).into_iter().flatten() {
                let entry = &self.entries[i];
                let path = format!("{path}/{}", entry.name);
                match entry.kind {
                    STORAGE => open.push((i, path)),
                    STREAM => out.push((path, self.read(i))),
                    _ => {}
                }
            }
        }
        out
    }

    /// Reads the stream of directory entry `at`.
    fn read(&self, at: usize) -> Option<Vec<u8>> {
        let e = &self.entries[at];
        if e.kind != STREAM || self.states.get(at) == Some(&State::Unreadable) {
            return None;
        }
        if e.size < self.mini_cutoff {
            self.mini_chain(e.start, e.size).ok()
        } else {
            self.chain(e.start, Some(e.size)).ok()
        }
    }
}

/// Marks the sectors of the chain from `id`, up to `limit` bytes of `sector_len`-byte sectors,
/// and returns what the chain gives. `have` is how many bytes of a sector the file
/// holds: the last one may be cut short.
fn walk_owned(
    used: &mut [bool],
    table: &[u32],
    mut id: u32,
    limit: u64,
    sector_len: usize,
    have: impl Fn(u32) -> Option<usize>,
) -> State {
    let mut needed = limit;
    while needed > 0 {
        // The end of the chain, a free sector or another marker before `limit` bytes.
        if id > MAX_SECTOR {
            return State::Unreadable;
        }
        let (Some(slot), Some(have)) = (used.get_mut(id as usize), have(id)) else {
            return State::Unreadable;
        };
        // Its own sector again, or that of another.
        if std::mem::replace(slot, true) {
            return State::Unreadable;
        }
        if have < sector_len && (have as u64) < needed {
            return if needed <= sector_len as u64 {
                State::Cut
            } else {
                State::Unreadable
            };
        }
        needed = needed.saturating_sub(sector_len as u64);
        if needed == 0 {
            break;
        }
        let Some(&next) = table.get(id as usize) else {
            return State::Unreadable;
        };
        id = next;
    }
    State::Whole
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compound_writer::same_name;

    #[test]
    fn refuses_other_bytes() {
        assert!(Compound::open(b"PK\x03\x04 not a compound file").is_err());
        assert!(Compound::open(&[0u8; 1024]).is_err());
    }

    #[test]
    fn truncated_allocation_tables_are_rejected() {
        // 109 FAT ids fit in the header. A 110th needs a DIFAT sector, truncated here
        // before its trailing link. Regular FAT sectors must also be complete.
        for (shift, count, at) in [(9u16, 110u32, 0x44), (12, 1, 0x4C)] {
            let mut bytes = vec![0; ((count as usize) << shift) + 7];
            bytes[..8].copy_from_slice(&SIGNATURE);
            bytes[0x1E..0x20].copy_from_slice(&shift.to_le_bytes());
            bytes[0x2C..0x30].copy_from_slice(&count.to_le_bytes());
            bytes[at..at + 4].copy_from_slice(&(count - 1).to_le_bytes());
            let err = Compound::open(&bytes).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains("truncated"), "{err}");
        }
    }

    /// Header fields that size allocations come from the file; corrupt values must give an error
    /// or a parse, never an allocation failure (which aborts the process).
    #[test]
    fn corrupt_header_counts_do_not_abort() {
        let original = std::fs::read("tests/samples/simple.PcbDoc").unwrap();
        for (at, value) in [
            (0x2C, 0xFFFF_FFF0_u32),
            (0x2C, 0x3200_0000),
            (0x38, 0xFFFF_FFFF),
            (0x38, 0),
        ] {
            let mut bytes = original.clone();
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            if let Ok(c) = Compound::open(&bytes) {
                let _ = c.stream("/Board6/Data");
            }
        }
        // Huge stream sizes in directory entries are bounded by the data actually present.
        let c = Compound::open(&original).unwrap();
        let _ = c.mini_chain(0, u64::MAX);
    }

    /// AL5: a looping chain stops once it has visited more sectors than the file holds, not
    /// after as many steps as the FAT has entries (which can be ~1000× the file).
    #[test]
    fn looping_chains_stop_at_the_file_size() {
        let data = vec![0u8; 4 * 512];
        let c = Compound {
            data: &data,
            sector_size: 512,
            // Every sector is followed by sector 0; this FAT claims far more sectors than the
            // file has, so a FAT-length bound would collect 2 GiB.
            fat: vec![0; 4 << 20],
            mini_fat: vec![0; 4 << 20],
            mini_stream: vec![0; 64 * 4],
            mini_cutoff: 4096,
            entries: Vec::new(),
            children: HashMap::new(),
            index: HashMap::new(),
            states: Vec::new(),
            hidden: Vec::new(),
            broken: Vec::new(),
        };
        assert!(c.chain(0, None).is_err());
        assert!(c.mini_chain(0, u64::MAX).is_err());
        // Ids past the end, including ones that overflow a 32-bit `usize`, are refused.
        assert!(c.sector(MAX_SECTOR).is_err());
        assert!(c.mini_chain(MAX_SECTOR, 64).is_err());
        assert!(c.mini_chain(0x0400_0000, 64).is_err());
        assert!(c.sector(4).is_err());
        assert_eq!(c.sector(2).unwrap().len(), 512);
    }

    /// These synthetic files give each entry a unique name. Include the UTF-16 terminator
    /// so a longer name with the same prefix cannot be selected.
    #[track_caller]
    fn entry_offset(bytes: &[u8], name: &str, kind: u8) -> usize {
        let units: Vec<u8> = name
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let (entries, _) = bytes[512..].as_chunks::<DIR_ENTRY_LEN>();
        let index = entries
            .iter()
            .position(|entry| entry[66] == kind && entry.starts_with(&units))
            .unwrap();
        512 + index * DIR_ENTRY_LEN
    }

    #[track_caller]
    fn stream_offset(bytes: &[u8], name: &str, size: u32) -> usize {
        let at = entry_offset(bytes, name, STREAM);
        assert_eq!(u32_at(bytes, at + 120), size, "{name}");
        at
    }

    fn repoint(bytes: &mut [u8], name: &str, size: u32, start: u32, new_size: u32) {
        let at = stream_offset(bytes, name, size);
        bytes[at + 116..at + 120].copy_from_slice(&start.to_le_bytes());
        bytes[at + 120..at + 124].copy_from_slice(&new_size.to_le_bytes());
    }

    fn start_of(bytes: &[u8], name: &str, size: u32) -> u32 {
        u32_at(bytes, stream_offset(bytes, name, size) + 116)
    }

    /// AP6-1: two directory entries pointing at one chain would let a small file hand out the
    /// same bytes once per entry. The first owner reads (as often as asked); the other is absent.
    /// Both the regular sectors and the mini stream are covered.
    #[test]
    fn streams_sharing_a_sector_chain_are_refused() {
        use std::io::Write as _;
        for (len, label) in [(8000_usize, "regular"), (300, "mini")] {
            let mut cf = cfb::CompoundFile::create(io::Cursor::new(Vec::new())).unwrap();
            for (name, n) in [("/A", len), ("/B", len + 64), ("/C", len + 128)] {
                cf.create_stream(name)
                    .unwrap()
                    .write_all(&vec![name.as_bytes()[1]; n])
                    .unwrap();
            }
            let mut bytes = cf.into_inner().into_inner();
            let size = len as u32;
            let start = start_of(&bytes, "A", size);
            repoint(&mut bytes, "B", size + 64, start, size);
            let c = Compound::open(&bytes).unwrap();
            assert_eq!(c.stream("/A"), Some(vec![b'A'; len]), "{label}");
            assert_eq!(
                c.stream("/A"),
                Some(vec![b'A'; len]),
                "{label}: second read"
            );
            assert_eq!(c.stream("/B"), None, "{label}");
            assert_eq!(c.stream("/C"), Some(vec![b'C'; len + 128]), "{label}");
        }
    }

    /// AT-CF-1.5, AT-CF-1.8. A 4 KiB stream can occupy one sector of a version 4 file.
    #[test]
    fn a_stream_cannot_use_the_allocation_table_as_its_last_sector() {
        use std::io::Write as _;
        let mut cf =
            cfb::CompoundFile::create_with_version(cfb::Version::V4, io::Cursor::new(Vec::new()))
                .unwrap();
        cf.create_stream("/A")
            .unwrap()
            .write_all(&[7; 4096])
            .unwrap();
        let mut bytes = cf.into_inner().into_inner();
        let fat = u32_at(&bytes, 0x4C);
        repoint(&mut bytes, "A", 4096, fat, 4096);
        let c = Compound::open(&bytes).unwrap();
        assert_eq!(c.stream("/A"), None);
        assert_eq!(c.damage().unwrap().items, ["A"]);
        assert!(c.to_writer().is_none());
    }

    #[test]
    fn streams_are_found_by_nested_path_without_case() {
        let bytes = std::fs::read("tests/samples/simple.PcbDoc").unwrap();
        let c = Compound::open(&bytes).unwrap();
        assert_eq!(c.stream("/board6/DATA"), c.stream("/Board6/Data"));
        assert!(c.stream("/Board6/Data").is_some());
        assert!(c.stream("/Board6").is_none());
        assert!(c.stream("/Nope/Data").is_none());
        assert!(c.root_storages().any(|n| n == "Board6"));
    }

    #[test]
    fn only_the_first_root_storage_of_each_name_is_listed() {
        let mut file = new_v3();
        for name in ["/Z", "/A/Nested", "/B"] {
            file.create_storage_all(name).unwrap();
        }
        file.create_stream("/B/Data").unwrap();
        let mut bytes = file.into_inner().into_inner();
        assert!(Compound::open(&bytes).unwrap().has_item_data());
        // The writer cannot create a case-insensitive duplicate.
        let at = entry_offset(&bytes, "B", STORAGE);
        bytes[at] = b'a';
        let file = Compound::open(&bytes).unwrap();
        assert_eq!(file.root_storages().collect::<Vec<_>>(), ["A", "Z"]);
        assert!(!file.has_item_data());
        assert!(file.damage().is_some());
    }

    #[test]
    fn names_match_without_case() {
        assert!(same_name("Board6", "BOARD6"));
        assert!(same_name("Données", "DONNÉES"));
        assert!(!same_name("Data", "Date"));
    }

    /// The file offset of the table entry of the first sector of the stream `name` of `size`
    /// bytes, for a version 3 file whose tables are listed in the header.
    fn first_link(bytes: &[u8], name: &str, size: u32) -> usize {
        let start = start_of(bytes, name, size) as usize;
        let fat =
            |id: usize| (u32_at(bytes, 0x4C + 4 * (id / 128)) as usize + 1) * 512 + 4 * (id % 128);
        if size >= 4096 {
            return fat(start);
        }
        let mut sector = u32_at(bytes, 0x3C) as usize;
        for _ in 0..start / 128 {
            sector = u32_at(bytes, fat(sector)) as usize;
        }
        (sector + 1) * 512 + 4 * (start % 128)
    }

    /// An empty file with 512-byte sectors, as Altium writes.
    fn new_v3() -> cfb::CompoundFile<io::Cursor<Vec<u8>>> {
        let file = io::Cursor::new(Vec::new());
        cfb::CompoundFile::create_with_version(cfb::Version::V3, file).unwrap()
    }

    /// AC8-1, AC8-2: a chain that leaves the table, loops or ends early gives no bytes, is named
    /// by `damage`, and stops the file from being written again.
    #[test]
    fn broken_chains_are_refused_and_named() {
        use std::io::Write as _;
        for size in [8000_u32, 300] {
            let mut cf = new_v3();
            cf.create_storage("/S").unwrap();
            for (name, n) in [("/S/A", size), ("/B", size + 1)] {
                cf.create_stream(name)
                    .unwrap()
                    .write_all(&vec![7; n as usize])
                    .unwrap();
            }
            let good = cf.into_inner().into_inner();
            let c = Compound::open(&good).unwrap();
            assert_eq!(c.damage(), None);
            assert!(c.to_writer().is_some());
            let at = first_link(&good, "A", size);
            let itself = start_of(&good, "A", size);
            for link in [0x00FF_FFF0, itself, END, NO_ENTRY] {
                let mut bytes = good.clone();
                bytes[at..at + 4].copy_from_slice(&link.to_le_bytes());
                let c = Compound::open(&bytes).unwrap();
                assert!(c.stream("/S/A").is_none(), "{size} {link:x}");
                assert_eq!(c.stream("/B").map(|b| b.len()), Some(size as usize + 1));
                let damage = c.damage().unwrap();
                assert_eq!(damage.code, DAMAGED);
                assert!(damage.message.ends_with(": S/A"), "{}", damage.message);
                assert!(c.to_writer().is_none(), "{size} {link:x}");
            }
        }
    }

    /// AT-CF-1.3: a stream that ends with a cut file reads, but is not written again as whole.
    #[test]
    fn a_cut_last_sector_reads_and_is_reported() {
        use std::io::Write as _;
        let mut cf = new_v3();
        cf.create_stream("/A")
            .unwrap()
            .write_all(&[7; 5 * 1024])
            .unwrap();
        let mut bytes = cf.into_inner().into_inner();
        let last = (start_of(&bytes, "A", 5 * 1024) as usize + 10) * 512;
        assert_eq!(bytes.len(), last + 512, "the stream ends the file");
        bytes.truncate(last + 100);
        let c = Compound::open(&bytes).unwrap();
        assert_eq!(c.stream("/A").map(|b| b.len()), Some(9 * 512 + 100));
        assert!(c.damage().unwrap().message.contains("cut short"));
        assert!(c.to_writer().is_none());
    }

    /// AT-CF-1.4, AT-CF-1.5: the sectors behind small streams cannot contain tables.
    #[test]
    fn the_mini_stream_cannot_start_on_the_allocation_table() {
        use std::io::Write as _;
        let mut cf = new_v3();
        cf.create_stream("/A").unwrap().write_all(&[7; 64]).unwrap();
        let mut bytes = cf.into_inner().into_inner();
        let root = (u32_at(&bytes, 0x30) as usize + 1) * 512;
        let fat = u32_at(&bytes, 0x4C);
        bytes[root + 116..root + 120].copy_from_slice(&fat.to_le_bytes());
        assert_eq!(
            Compound::open(&bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    /// A mini stream whose chain comes back to its start does not repeat its first sectors.
    #[test]
    fn a_looping_mini_stream_ends_at_the_loop() {
        use std::io::Write as _;
        let mut cf = new_v3();
        for (name, fill) in [("/A", b'A'), ("/B", b'B')] {
            cf.create_stream(name)
                .unwrap()
                .write_all(&[fill; 512])
                .unwrap();
        }
        let mut bytes = cf.into_inner().into_inner();
        let root = (u32_at(&bytes, 0x30) as usize + 1) * 512;
        let start = u32_at(&bytes, root + 116);
        let at = (u32_at(&bytes, 0x4C) as usize + 1) * 512 + 4 * start as usize;
        bytes[at..at + 4].copy_from_slice(&start.to_le_bytes());
        let c = Compound::open(&bytes).unwrap();
        assert_eq!(c.stream("/A"), Some(vec![b'A'; 512]));
        assert!(c.stream("/B").is_none());
        assert!(c.damage().unwrap().message.ends_with(": B"));
    }

    /// AT-CF-1.9: a directory link that leaves the directory, comes back or leads to an empty
    /// entry hides what is behind it.
    #[test]
    fn a_broken_directory_link_is_reported_and_not_written_again() {
        use std::io::Write as _;
        let mut cf = new_v3();
        cf.create_storage("/S").unwrap();
        for name in ["/S/A", "/S/B", "/S/C"] {
            cf.create_stream(name).unwrap().write_all(b"x").unwrap();
        }
        let good = cf.into_inner().into_inner();
        let entry = |name| entry_offset(&good, name, STREAM);
        let storage = entry_offset(&good, "S", STORAGE);
        let own = u32_at(&good, storage + 76);
        for (at, link) in [
            (storage + 76, 0x00FF_FFF0),
            (storage + 76, 0),
            (entry("A") + 68, own),
            (entry("C") + 72, 77),
        ] {
            let mut bytes = good.clone();
            bytes[at..at + 4].copy_from_slice(&link.to_le_bytes());
            let c = Compound::open(&bytes).unwrap();
            let damage = c.damage().expect("a report");
            assert!(
                damage.message.contains("storage(s): S"),
                "{}",
                damage.message
            );
            assert!(c.to_writer().is_none(), "{at} {link:x}");
        }
        // An entry of no known kind.
        let mut bytes = good.clone();
        bytes[entry("B") + 66] = 0;
        let c = Compound::open(&bytes).unwrap();
        assert!(c.damage().is_some());
        assert!(c.to_writer().is_none());
    }
}
