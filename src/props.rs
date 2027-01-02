//! Altium's `|KEY=VALUE|KEY=VALUE` property records and the values found in them.

use std::collections::HashMap;

use ecad_model::geometry::{Color, Coord, NM_PER_MIL, NM_PER_MM};

/// One property record. Keys are stored upper-case; Altium spells them inconsistently.
#[derive(Debug, Clone, Default)]
pub struct Props {
    map: HashMap<String, String>,
}

impl Props {
    /// Parses a record such as `|RECORD=1|X=10|`. Values marked with a `%UTF8%` key prefix
    /// replace their Windows-1252 twin, unless they are not UTF-8.
    pub fn parse(bytes: &[u8]) -> Self {
        Self::parse_with(bytes, windows_1252)
    }

    /// A text schematic with a UTF-8 byte order mark uses UTF-8 even for untagged values.
    pub(crate) fn parse_utf8(bytes: &[u8]) -> Self {
        Self::parse_with(bytes, |value| String::from_utf8_lossy(value).into_owned())
    }

    fn parse_with(bytes: &[u8], decode: fn(&[u8]) -> String) -> Self {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let bytes = &bytes[..end];
        let mut map = HashMap::new();
        let mut utf8 = Vec::new();
        for field in bytes.split(|&b| b == b'|') {
            let Some(eq) = field.iter().position(|&b| b == b'=') else {
                continue;
            };
            let raw = &field[eq + 1..];
            let key = &field[..eq];
            if key.len() >= 6 && key[..6].eq_ignore_ascii_case(b"%UTF8%") {
                utf8.push((upper_latin1(&key[6..]), raw));
            } else {
                map.insert(upper_latin1(key), decode(raw));
            }
        }
        for (k, v) in utf8 {
            // A tool may add the key and leave the value in Windows-1252: then the plain one is
            // the good one.
            if let Ok(text) = std::str::from_utf8(v) {
                // A literal pipe appears as a broken bar in the UTF-8 value
                // and byte 0x8E in its Windows-1252 twin. Require the pair
                // so a real broken bar or a letter Z with caron stays intact.
                let mut value = text.to_owned();
                if text.contains('¦')
                    && let Some(plain) = map.get(&k)
                {
                    let mut twin = plain.chars();
                    value = text
                        .chars()
                        .map(|c| match (c, twin.next()) {
                            ('¦', Some('Ž')) => '|',
                            _ => c,
                        })
                        .collect();
                }
                map.insert(k, value);
            } else {
                map.entry(k)
                    .or_insert_with(|| String::from_utf8_lossy(v).into_owned());
            }
        }
        Self { map }
    }

    /// Sets `key` (upper case) to `value`.
    pub fn set(&mut self, key: &str, value: &str) {
        self.map.insert(key.to_ascii_uppercase(), value.to_owned());
    }

    /// The raw text of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(String::as_str)
    }

    /// The text of `key`, or an empty string.
    pub fn str(&self, key: &str) -> &str {
        self.get(key).unwrap_or("")
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the record has no keys.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Whether `key` is set.
    pub fn has(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    /// A boolean: `T`, `TRUE` (any case) or `1` are true.
    pub fn bool(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("T") || v.eq_ignore_ascii_case("TRUE")
        })
    }

    /// An integer, accepting finite Delphi float spellings.
    pub fn int(&self, key: &str) -> Option<i64> {
        let v = self.get(key)?.trim();
        v.parse().ok().or_else(|| {
            v.parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .map(|f| f.round() as i64)
        })
    }

    /// A float, accepting Delphi's ` 3.15000000000000E+0002` spelling. `NaN` and infinities
    /// are rejected (`None`).
    pub fn float(&self, key: &str) -> Option<f64> {
        self.get(key)?
            .trim()
            .parse()
            .ok()
            .filter(|v: &f64| v.is_finite())
    }

    /// A length such as `12.5mil`, `0.3mm` or a bare number of mils.
    pub fn length(&self, key: &str) -> Option<Coord> {
        parse_length(self.get(key)?)
    }

    /// A Delphi `TColor` (`0x00BBGGRR`).
    pub fn color(&self, key: &str) -> Option<Color> {
        self.int(key).map(bgr)
    }

    /// Iterates over every key and value.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.map.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// Parses `12.5mil`, `0.3mm`, `1in` or a bare number of mils.
/// Lengths outside the full span of the PCB coordinate grid are ignored.
pub fn parse_length(v: &str) -> Option<Coord> {
    // Two signed 32-bit coordinates, each in 1/10 000 mil units, can
    // differ by at most this much. Reject even finite values beyond the
    // grid before rounding can saturate them to i64::MIN or i64::MAX.
    let span = f64::from(u32::MAX) * 2.54;
    parse_length_any(v)
        .filter(|nm| nm.abs() <= span)
        .map(snap_nm)
}

/// Rounds nanometres to a whole coordinate.
///
/// Altium stores lengths on a 1/10 000 mil grid (2.54 nm), so metric values come back a few
/// nanometres off. A value within one grid step of a whole micrometre snaps to it.
pub fn snap_nm(nm: f64) -> Coord {
    let micro = (nm / 1000.0).round() * 1000.0;
    if (nm - micro).abs() < 2.54 {
        micro as Coord
    } else {
        nm.round() as Coord
    }
}

/// Nanometres per unit in board properties and the Layer Stack Manager.
pub(crate) const BOARD_LENGTH_UNITS: [(&str, f64); 3] = [
    ("mil", NM_PER_MIL),
    ("mm", NM_PER_MM),
    ("in", NM_PER_MIL * 1000.0),
];

fn parse_length_any(v: &str) -> Option<f64> {
    let v = v.trim();
    for (unit, nm) in BOARD_LENGTH_UNITS {
        if let Some(n) = strip_suffix_ignore_case(v, unit) {
            return n.trim().parse::<f64>().ok().map(|x| x * nm);
        }
    }
    v.parse::<f64>().ok().map(|x| x * NM_PER_MIL)
}

/// Converts a Delphi `TColor` to RGB.
pub fn bgr(v: i64) -> Color {
    let v = v as u32;
    Color::rgb(
        (v & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
    )
}

fn strip_suffix_ignore_case<'v>(v: &'v str, suffix: &str) -> Option<&'v str> {
    let cut = v.len().checked_sub(suffix.len())?;
    (v.is_char_boundary(cut) && v[cut..].eq_ignore_ascii_case(suffix)).then(|| &v[..cut])
}

/// A key read as Latin-1 and upper-cased (ASCII letters only), in one allocation.
pub(crate) fn upper_latin1(b: &[u8]) -> String {
    if b.is_ascii() {
        return String::from_utf8_lossy(b).to_ascii_uppercase();
    }
    b.iter().map(|&c| c.to_ascii_uppercase() as char).collect()
}

/// What Windows-1252 holds at 0x80 to 0x9F; the other bytes are Latin-1.
const HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// Decodes Windows-1252, Altium's default text encoding.
pub fn windows_1252(b: &[u8]) -> String {
    if b.is_ascii() {
        return String::from_utf8_lossy(b).into_owned();
    }
    b.iter()
        .map(|&c| {
            if (0x80..0xA0).contains(&c) {
                HIGH[(c - 0x80) as usize]
            } else {
                c as char
            }
        })
        .collect()
}

/// The Windows-1252 byte of `c`. Greek mu, which parts lists use for micro, takes the micro
/// sign's.
pub fn windows_1252_byte(c: char) -> Option<u8> {
    match c {
        '\0'..='\u{7f}' | '\u{a0}'..='\u{ff}' => Some(c as u8),
        '\u{3bc}' => Some(0xB5),
        _ => HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i as u8),
    }
}

/// `text` in Windows-1252, with `?` for what it does not hold.
pub fn to_windows_1252(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return text.as_bytes().to_vec();
    }
    text.chars()
        .map(|c| windows_1252_byte(c).unwrap_or(b'?'))
        .collect()
}

/// `text` in upper case, by the rule of the container's names: only characters with a one-to-one
/// upper-case form change. Two names of parameters or files with one result are one name.
pub(crate) fn fold(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(one), None) if c <= '\u{ffff}' && one <= '\u{ffff}' => one,
                _ => c,
            }
        })
        .collect()
}

/// Splits a stream of `u32` length-prefixed property records.
pub fn records(data: &[u8]) -> Vec<Props> {
    raw_records(data)
        .map(|(_, body)| Props::parse(body))
        .collect()
}

/// Splits a stream of records, each behind a `u32` whose low 24 bits are its length and whose
/// high byte is its kind (0 for text properties; schematic libraries use 1 for binary pins).
/// A record that runs past the end is cut there.
pub(crate) fn raw_records(data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let head = data.get(i..i + 4)?;
        let head = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let start = i + 4;
        let end = start
            .saturating_add((head & 0x00FF_FFFF) as usize)
            .min(data.len());
        i = end;
        Some((head >> 24, &data[start..end]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_records_and_values() {
        let p = Props::parse(
            b"|RECORD=1|X=1574.8031mil|Rot= 3.15000000000000E+0002|On=T|Color=128\0junk",
        );
        assert_eq!(p.int("RECORD"), Some(1));
        assert_eq!(p.length("X"), Some(40_000_000));
        assert_eq!(p.float("ROT"), Some(315.0));
        assert!(p.bool("ON"));
        assert_eq!(p.color("COLOR"), Some(Color::rgb(128, 0, 0)));
    }

    #[test]
    fn integer_fields_ignore_non_finite_values() {
        let p = Props::parse(b"|A=NaN|B=-inf|C=1e399|D=1.5E+0001|");
        for key in ["A", "B", "C"] {
            assert_eq!(p.int(key), None);
        }
        assert_eq!(p.int("D"), Some(15));
    }

    #[test]
    fn spellings_of_booleans_lengths_and_keys() {
        let p = Props::parse(
            b"|a=T|B= true |c=1|D=t|E=F|F=false|G=0|H=yes|len1=12.5MIL|len2= 0.3 mm |len3=1In|len4= 10 |len5=2.54Mm|len6=x mil|len7=mm|Key=\x80\xe9|",
        );
        for (key, want) in [
            ("A", true),
            ("B", true),
            ("C", true),
            ("D", true),
            ("E", false),
            ("F", false),
            ("G", false),
            ("H", false),
            ("MISSING", false),
        ] {
            assert_eq!(p.bool(key), want, "{key}");
        }
        assert_eq!(p.length("LEN1"), Some(317_500));
        assert_eq!(p.length("LEN2"), Some(300_000));
        assert_eq!(p.length("LEN3"), Some(25_400_000));
        assert_eq!(p.length("LEN4"), Some(254_000));
        assert_eq!(p.length("LEN5"), Some(2_540_000));
        assert_eq!(p.length("LEN6"), None);
        assert_eq!(p.length("LEN7"), None);
        assert_eq!(p.str("KEY"), "\u{20ac}\u{e9}");
        assert!(p.get("key").is_none());
        let mut keys: Vec<&str> = p.iter().map(|(k, _)| k).collect();
        keys.sort_unstable();
        assert_eq!(keys.len(), 16);
        assert_eq!(keys[0], "A");
    }

    #[test]
    fn utf8_twin_wins_in_any_case_and_order() {
        let p = Props::parse("|%utf8%Text=°C|Text=\u{b0}C|NAME=a|%UTF8%name=é".as_bytes());
        assert_eq!(p.str("TEXT"), "°C");
        assert_eq!(p.str("NAME"), "é");
        let mut q = Props::default();
        q.set("owner", "3");
        assert_eq!(q.int("OWNER"), Some(3));
    }

    #[test]
    fn a_twin_that_is_not_utf8_leaves_the_plain_value() {
        let p = Props::parse(b"|TEXT=caf\xe9|%UTF8%TEXT=caf\xe9|%UTF8%NAME=caf\xe9|");
        assert_eq!(p.str("TEXT"), "caf\u{e9}");
        assert_eq!(p.str("NAME"), "caf\u{fffd}");
    }

    #[test]
    fn names_fold_one_to_one() {
        assert_eq!(fold("Révision étage"), "RÉVISION ÉTAGE");
        assert_eq!(fold("straße"), "STRAßE");
    }

    #[test]
    fn windows_1252_encodes_everything_it_decodes() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(to_windows_1252(&windows_1252(&all)), all);
        assert_eq!(to_windows_1252("Ω\u{3bc}"), [b'?', 0xB5]);
    }

    #[test]
    fn utf8_twin_wins() {
        let p = Props::parse("|%UTF8%Text=°C|Text=\u{b0}C".as_bytes());
        assert_eq!(p.str("TEXT"), "°C");
    }
}
