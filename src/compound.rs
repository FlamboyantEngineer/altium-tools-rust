//! A small read-only reader for OLE compound files (MS-CFB), the container of Altium's binary
//! documents.
//!
//! Altium only needs to list the storages under the root and read streams by path, so this
//! covers just that: the header, the sector allocation table (FAT), the mini stream and the
//! directory. Version 3 (512-byte sectors) and version 4 (4096-byte sectors) files are read.

use std::io;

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
        };
        // The FAT's sectors are listed in the header (109 ids) and then in a chain of DIFAT
        // sectors, each ending with the id of the next.
        // A file cannot hold more FAT sectors than sectors; the count comes from the file and must
        // not size an allocation unchecked.
        let fat_sectors = (u32_at(data, 0x2C) as usize).min(data.len() / sector_size);
        let mut fat_ids: Vec<u32> = (0..109).map(|i| u32_at(data, 0x4C + 4 * i)).collect();
        let mut difat = u32_at(data, 0x44);
        let per_difat = sector_size / 4 - 1;
        let mut guard = 0;
        while difat <= MAX_SECTOR && fat_ids.len() < fat_sectors + 109 {
            let s = c.sector(difat)?;
            fat_ids.extend((0..per_difat).map(|i| u32_at(s, 4 * i)));
            difat = u32_at(s, 4 * per_difat);
            guard += 1;
            if guard > data.len() / sector_size {
                return Err(invalid("compound file DIFAT chain loops"));
            }
        }
        let mut fat = Vec::with_capacity(fat_sectors * sector_size / 4);
        for &id in fat_ids.iter().take(fat_sectors) {
            let s = c.sector(id)?;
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
        c.mini_stream = c.chain(mini_start, Some(mini_size))?;
        Ok(c)
    }

    fn sector(&self, id: u32) -> io::Result<&'a [u8]> {
        let start = (id as usize + 1) * self.sector_size;
        // A file's last sector may be cut short; read what is there.
        if id > MAX_SECTOR || start >= self.data.len() {
            return Err(invalid("compound file sector out of range"));
        }
        Ok(&self.data[start..(start + self.sector_size).min(self.data.len())])
    }

    /// Reads a chain of regular sectors, up to `size` bytes when given.
    fn chain(&self, mut id: u32, size: Option<u64>) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let limit = size.map_or(usize::MAX, |s| s as usize);
        let mut steps = 0;
        while id != END && id <= MAX_SECTOR && out.len() < limit {
            out.extend_from_slice(self.sector(id)?);
            id = *self
                .fat
                .get(id as usize)
                .ok_or_else(|| invalid("compound file chain leaves the FAT"))?;
            steps += 1;
            if steps > self.fat.len() {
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
            let start = id as usize * 64;
            let piece = self
                .mini_stream
                .get(start..start + 64)
                .ok_or_else(|| invalid("compound file mini sector out of range"))?;
            out.extend_from_slice(piece);
            id = *self
                .mini_fat
                .get(id as usize)
                .ok_or_else(|| invalid("compound file chain leaves the mini FAT"))?;
            steps += 1;
            if steps > self.mini_fat.len() {
                return Err(invalid("compound file mini chain loops"));
            }
        }
        out.truncate(size);
        Ok(out)
    }

    /// The children of storage `parent`, in directory order (the in-order walk of its
    /// red-black tree).
    fn children(&self, parent: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        let mut id = self.entries.get(parent).map_or(NO_ENTRY, |e| e.child);
        loop {
            while id != NO_ENTRY && (id as usize) < self.entries.len() {
                if stack.len() > self.entries.len() {
                    return out; // A loop in a broken tree.
                }
                stack.push(id as usize);
                id = self.entries[id as usize].left;
            }
            let Some(i) = stack.pop() else {
                return out;
            };
            out.push(i);
            if out.len() > self.entries.len() {
                return out;
            }
            id = self.entries[i].right;
        }
    }

    /// Names of the storages directly under the root, in directory order.
    pub fn root_storages(&self) -> Vec<String> {
        self.children(0)
            .into_iter()
            .filter(|&i| self.entries[i].kind == STORAGE)
            .map(|i| self.entries[i].name.clone())
            .collect()
    }

    /// Reads the stream at `path`, such as `/Board6/Data`. Names match without regard to
    /// case, as in the format.
    pub fn stream(&self, path: &str) -> Option<Vec<u8>> {
        let mut at = 0;
        for name in path.split('/').filter(|n| !n.is_empty()) {
            at = self
                .children(at)
                .into_iter()
                .find(|&i| same_name(&self.entries[i].name, name))?;
        }
        let e = &self.entries[at];
        if e.kind != STREAM {
            return None;
        }
        if e.size < self.mini_cutoff {
            self.mini_chain(e.start, e.size).ok()
        } else {
            self.chain(e.start, Some(e.size)).ok()
        }
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.eq_ignore_ascii_case(b)
        || a.chars()
            .flat_map(char::to_uppercase)
            .eq(b.chars().flat_map(char::to_uppercase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_other_bytes() {
        assert!(Compound::open(b"PK\x03\x04 not a compound file").is_err());
        assert!(Compound::open(&[0u8; 1024]).is_err());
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

    #[test]
    fn names_match_without_case() {
        assert!(same_name("Board6", "BOARD6"));
        assert!(same_name("Données", "DONNÉES"));
        assert!(!same_name("Data", "Date"));
    }
}
