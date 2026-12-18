//! Little-endian readers for Altium's binary primitive streams.

/// A cursor over a byte slice. Reads past the end return zero rather than failing, so a short
/// record from an older Altium version degrades to defaults.
#[derive(Debug, Clone)]
pub struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    /// Starts at the beginning of `data`.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Current offset.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Moves to an absolute offset.
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos;
    }

    /// Bytes left.
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Skips `n` bytes.
    pub fn skip(&mut self, n: usize) {
        // Lengths come from the file; on 32-bit targets `pos + n` can overflow.
        self.pos = self.pos.saturating_add(n);
    }

    /// Reads `n` bytes, or fewer at the end.
    pub fn bytes(&mut self, n: usize) -> &'a [u8] {
        let start = self.pos.min(self.data.len());
        let end = self.pos.saturating_add(n).min(self.data.len());
        self.pos = self.pos.saturating_add(n);
        &self.data[start..end]
    }

    fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        let b = self.bytes(N);
        out[..b.len()].copy_from_slice(b);
        out
    }

    /// Reads a byte.
    pub fn u8(&mut self) -> u8 {
        self.array::<1>()[0]
    }

    /// Reads a `u16`.
    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.array())
    }

    /// Reads a `u32`.
    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }

    /// Reads an `i32`.
    pub fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.array())
    }

    /// Reads an `f64`. `NaN` and infinities read as `0.0`, like bytes past the end.
    pub fn f64(&mut self) -> f64 {
        let v = f64::from_le_bytes(self.array());
        if v.is_finite() { v } else { 0.0 }
    }

    /// Reads a `u32` length followed by that many bytes.
    pub fn block(&mut self) -> &'a [u8] {
        let len = self.u32() as usize;
        self.bytes(len)
    }

    /// Reads a one-byte length followed by Windows-1252 text.
    pub fn pascal_string(&mut self) -> String {
        let len = self.u8() as usize;
        crate::props::windows_1252(self.bytes(len))
    }

    /// Whether the cursor is at or past the end.
    pub fn at_end(&self) -> bool {
        self.pos >= self.data.len()
    }
}

/// Decodes a UTF-16LE buffer up to the first NUL.
pub fn utf16_z(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::Cursor;

    #[test]
    fn non_finite_doubles_read_as_zero() {
        let mut bytes = Vec::new();
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 2.5] {
            bytes.extend(v.to_le_bytes());
        }
        let mut c = Cursor::new(&bytes);
        let got: Vec<f64> = (0..4).map(|_| c.f64()).collect();
        assert_eq!(got, [0.0, 0.0, 0.0, 2.5]);
    }

    /// AL6: lengths near `usize::MAX` (any `u32` on 32-bit targets) saturate, never overflow.
    #[test]
    fn huge_lengths_saturate() {
        let bytes = [1u8, 2, 3, 4, 5, 6];
        let mut c = Cursor::new(&bytes);
        c.skip(5);
        assert_eq!(c.bytes(usize::MAX - 2), [6]);
        let rest = c.bytes(4);
        assert!(rest.is_empty(), "{rest:?}");
        c.skip(usize::MAX);
        assert_eq!(c.remaining(), 0);
    }
}
