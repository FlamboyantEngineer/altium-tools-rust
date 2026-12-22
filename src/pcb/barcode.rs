//! Barcode texts (font type 2): Code 39 and Code 128 (code set B) bar patterns, laid out as
//! filled rectangles in the text's own frame (AP5-2).

/// The bars of an encoded barcode, in module units from its left edge.
#[derive(Debug, Clone, PartialEq)]
pub struct Modules {
    /// `[start, end)` of each bar.
    pub bars: Vec<(f64, f64)>,
    /// Total width, spaces included.
    pub total: f64,
}

impl Modules {
    /// Lays out elements of alternating bar and space widths, starting with a bar.
    fn push_elements(&mut self, widths: impl IntoIterator<Item = f64>) {
        for (i, width) in widths.into_iter().enumerate() {
            if i % 2 == 0 {
                self.bars.push((self.total, self.total + width));
            }
            self.total += width;
        }
    }
}

/// Code 39 characters and their nine elements (bar, space, …, bar), `1` wide, `0` narrow.
const CODE39: [(char, &str); 44] = [
    ('0', "000110100"),
    ('1', "100100001"),
    ('2', "001100001"),
    ('3', "101100000"),
    ('4', "000110001"),
    ('5', "100110000"),
    ('6', "001110000"),
    ('7', "000100101"),
    ('8', "100100100"),
    ('9', "001100100"),
    ('A', "100001001"),
    ('B', "001001001"),
    ('C', "101001000"),
    ('D', "000011001"),
    ('E', "100011000"),
    ('F', "001011000"),
    ('G', "000001101"),
    ('H', "100001100"),
    ('I', "001001100"),
    ('J', "000011100"),
    ('K', "100000011"),
    ('L', "001000011"),
    ('M', "101000010"),
    ('N', "000010011"),
    ('O', "100010010"),
    ('P', "001010010"),
    ('Q', "000000111"),
    ('R', "100000110"),
    ('S', "001000110"),
    ('T', "000010110"),
    ('U', "110000001"),
    ('V', "011000001"),
    ('W', "111000000"),
    ('X', "010010001"),
    ('Y', "110010000"),
    ('Z', "011010000"),
    ('-', "010000101"),
    ('.', "110000100"),
    (' ', "011000100"),
    ('$', "010101000"),
    ('/', "010100010"),
    ('+', "010001010"),
    ('%', "000101010"),
    ('*', "010010100"),
];

/// Width of a wide Code 39 element in narrow modules.
const CODE39_WIDE: f64 = 3.0;

/// Code 39 of `text` between `*` start and stop characters, with a narrow gap between
/// characters. `None` when a character has no Code 39 pattern (lower case, `*`) or the text is
/// empty.
pub fn code39(text: &str) -> Option<Modules> {
    if text.is_empty() || text.contains('*') {
        return None;
    }
    let mut out = Modules {
        bars: Vec::new(),
        total: 0.0,
    };
    let chars: Vec<char> = std::iter::once('*')
        .chain(text.chars())
        .chain(std::iter::once('*'))
        .collect();
    for (i, ch) in chars.iter().enumerate() {
        let (_, pattern) = CODE39.iter().find(|(c, _)| c == ch)?;
        if i > 0 {
            out.total += 1.0;
        }
        out.push_elements(
            pattern
                .bytes()
                .map(|e| if e == b'1' { CODE39_WIDE } else { 1.0 }),
        );
    }
    Some(out)
}

/// Code 128 symbol values 0 to 106 as element widths (bar, space, …); 106 is the stop
/// pattern with its final bar.
const CODE128: [&str; 107] = [
    "212222", "222122", "222221", "121223", "121322", "131222", "122213", "122312", "132212",
    "221213", "221312", "231212", "112232", "122132", "122231", "113222", "123122", "123221",
    "223211", "221132", "221231", "213212", "223112", "312131", "311222", "321122", "321221",
    "312212", "322112", "322211", "212123", "212321", "232121", "111323", "131123", "131321",
    "112313", "132113", "132311", "211313", "231113", "231311", "112133", "112331", "132131",
    "113123", "113321", "133121", "313121", "211331", "231131", "213113", "213311", "213131",
    "311123", "311321", "331121", "312113", "312311", "332111", "314111", "221411", "431111",
    "111224", "111422", "121124", "121421", "141122", "141221", "112214", "112412", "122114",
    "122411", "142112", "142211", "241211", "221114", "413111", "241112", "134111", "111242",
    "121142", "121241", "114212", "124112", "124211", "411212", "421112", "421211", "212141",
    "214121", "412121", "111143", "111341", "131141", "114113", "114311", "411113", "411311",
    "113141", "114131", "311141", "411131", "211412", "211214", "211232", "2331112",
];

const CODE128_START_B: usize = 104;
const CODE128_STOP: usize = 106;

/// Code 128 of `text` in code set B (printable ASCII): start B, the characters, the modulo-103
/// check symbol and the stop pattern. `None` for an empty text or a character outside
/// `' '..='\u{7f}'`.
pub fn code128(text: &str) -> Option<Modules> {
    let mut out = Modules {
        bars: Vec::new(),
        total: 0.0,
    };
    for v in code128_values(text)? {
        out.push_elements(CODE128[v].bytes().map(|e| f64::from(e - b'0')));
    }
    Some(out)
}

/// The Code 128 symbol values of `text`, start B to stop.
fn code128_values(text: &str) -> Option<Vec<usize>> {
    if text.is_empty() {
        return None;
    }
    let mut values = vec![CODE128_START_B];
    for ch in text.chars() {
        let code = u32::from(ch);
        if !(32..=127).contains(&code) {
            return None;
        }
        values.push((code - 32) as usize);
    }
    let check = values
        .iter()
        .enumerate()
        .map(|(i, v)| i.max(1) * v)
        .sum::<usize>()
        % 103;
    values.push(check);
    values.push(CODE128_STOP);
    Some(values)
}

/// A rectangle ring `[x0, x1] × [y0, y1]`, counter-clockwise.
fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

/// The filled polygons (outline ring first, then holes) of a barcode `size` wide and high in
/// the text frame (x along the text, y up, origin at the frame corner). The bars fill the frame
/// less `margin` on each side. Inverted, one polygon fills the frame with the bars as holes.
pub fn polygons(
    modules: &Modules,
    size: (i64, i64),
    margin: (i64, i64),
    inverted: bool,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    let (w, h) = (size.0 as f64, size.1 as f64);
    // A margin that leaves no room for the bars is ignored.
    let mx = (margin.0 as f64).clamp(0.0, w / 2.0);
    let my = (margin.1 as f64).clamp(0.0, h / 2.0);
    let (mx, my) = (
        if w - 2.0 * mx > 0.0 { mx } else { 0.0 },
        if h - 2.0 * my > 0.0 { my } else { 0.0 },
    );
    let scale = (w - 2.0 * mx) / modules.total.max(1.0);
    let bars = modules
        .bars
        .iter()
        .map(|&(a, b)| rect(mx + a * scale, my, mx + b * scale, h - my));
    if inverted {
        let mut rings = vec![rect(0.0, 0.0, w, h)];
        rings.extend(bars);
        vec![rings]
    } else {
        bars.map(|ring| vec![ring]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code39_patterns_have_three_wide_elements_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (ch, pattern) in CODE39 {
            assert_eq!(pattern.len(), 9, "{ch}");
            let wide_spaces = pattern.bytes().skip(1).step_by(2).filter(|&b| b == b'1');
            let wide = pattern.bytes().filter(|&b| b == b'1').count();
            assert_eq!(wide, 3, "{ch}");
            // `$ / + %` have three wide spaces, the others one.
            let spaces = wide_spaces.count();
            assert_eq!(spaces, if "$/+%".contains(ch) { 3 } else { 1 }, "{ch}");
            assert!(seen.insert(pattern), "{ch}");
        }
    }

    #[test]
    fn code128_patterns_are_eleven_modules_with_even_bars() {
        let mut seen = std::collections::HashSet::new();
        for (v, pattern) in CODE128.iter().enumerate() {
            let widths: Vec<u32> = pattern.bytes().map(|b| u32::from(b - b'0')).collect();
            let bars: u32 = widths.iter().step_by(2).sum();
            let total: u32 = widths.iter().sum();
            assert_eq!(total, if v == CODE128_STOP { 13 } else { 11 }, "{v}");
            assert_eq!(bars % 2, 0, "{v}");
            assert!(seen.insert(pattern), "{v}");
        }
    }

    #[test]
    fn encodings_have_the_expected_widths() {
        // `*A*`: three characters of 6 narrow + 3 wide modules (15) and two gaps.
        let m = code39("A").unwrap();
        assert!((m.total - 47.0).abs() < 1e-9, "{m:?}");
        assert_eq!(m.bars.len(), 15);
        assert_eq!(code39("a"), None);
        // Start, two characters, check and stop: 4 × 11 + 13 modules.
        let m = code128("Hi").unwrap();
        assert!((m.total - 57.0).abs() < 1e-9, "{m:?}");
        assert_eq!(m.bars.len(), 4 * 3 + 4);
        assert_eq!(code128("é"), None);
        // "PJJ123C": 104 + 48·1 + 42·2 + 42·3 + 17·4 + 18·5 + 19·6 + 35·7 = 879 ≡ 55 (mod 103).
        let values = code128_values("PJJ123C").unwrap();
        assert_eq!(values[0], 104);
        assert_eq!(values[values.len() - 2], 55);
        assert_eq!(values[values.len() - 1], 106);
    }

    #[test]
    fn inverted_barcodes_fill_the_frame_with_open_bars() {
        let m = Modules {
            bars: vec![(0.0, 1.0), (2.0, 3.0)],
            total: 3.0,
        };
        let plain = polygons(&m, (330, 100), (15, 10), false);
        assert_eq!(plain.len(), 2);
        let near =
            |[ax, ay]: [f64; 2], [bx, by]: [f64; 2]| (ax - bx).abs() + (ay - by).abs() < 1e-9;
        assert!(near(plain[1][0][0], [215.0, 10.0]), "{plain:?}");
        assert!(near(plain[1][0][2], [315.0, 90.0]), "{plain:?}");
        let inverted = polygons(&m, (330, 100), (15, 10), true);
        assert_eq!(inverted.len(), 1);
        assert_eq!(inverted[0].len(), 3);
        assert!(near(inverted[0][0][2], [330.0, 100.0]), "{inverted:?}");
    }
}
