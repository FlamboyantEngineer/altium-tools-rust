//! The vias and texts of a footprint, in the records that Altium Designer writes for them.

use std::fmt::Write as _;

use ecad_model::board::{BoardText, Via, ViaMask};
use ecad_model::geometry::{Coord, FontFamily, HAlign, Point, VAlign, normalize_degrees};
use ecad_model::layer::Layer;
use ecad_model::lettering::stroke_width;

use super::{FLAGS, Footprint, TENT_BOTTOM, TENT_TOP, block, finite, hex, iu, kind, loss, pascal};

/// Where a via or a text has its net and its place.
const NET: usize = 3;
const PLACE: usize = 13;

/// A tented via with the same land on all layers, as saved by Altium Designer; places, sizes, layers and net are
/// overwritten.
const VIA: &str = concat!(
    "4a6c00ffffffffffffffffffff00000000000000000000000000000000",
    "0120",
    "00a08601000400a0860100400d0300400d030000000000000000000000000000000000020000000000000000",
);
/// What follows the 32 lands by layer.
const VIA_TAIL: &str = concat!(
    "0f000301000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "00000000002a00000000452c4187be495344ba7c27bb448f2b1ce0cd2c96514be54bbe5b32b41ddc97c5ffffff7f",
    "ffffff7f00000000001e00000009000000000000000000000001",
);

/// A tented via through `layers`, which are two layer bytes. `net` is 0xFFFF without one.
pub(crate) fn via_record(
    at: Point,
    diameter: i64,
    drill: i64,
    layers: [u8; 2],
    net: u16,
) -> Vec<u8> {
    let mut out = hex(VIA);
    out[NET..NET + 2].copy_from_slice(&net.to_le_bytes());
    for (i, value) in [at.x, at.y, diameter, drill].into_iter().enumerate() {
        let place = PLACE + 4 * i;
        out[place..place + 4].copy_from_slice(&iu(value).to_le_bytes());
    }
    out[29..31].copy_from_slice(&layers);
    for _ in 0..32 {
        out.extend_from_slice(&iu(diameter).to_le_bytes());
    }
    out.extend(hex(VIA_TAIL));
    out
}

/// Where a via has the mask expansion of its front, the marks that it is its own and starts at the hole, the
/// kind of its lands, their diameters by layer, and the mark and the expansion of its back.
const FRONT_MASK: usize = 54;
const OWN_MASK: usize = 66;
const MASK_FROM_HOLE: usize = 67;
const LAND_MODE: usize = 74;
const LANDS: usize = 75;
const LINKED_MASK: usize = 241;
const BACK_MASK: usize = 242;
/// Each layer has a land of its own.
const BY_LAYER: u8 = 2;
/// Older versions end the record of a via before here.
#[cfg(feature = "edit")]
pub(crate) const VIA_FINISH_END: usize = BACK_MASK + 4;

/// Writes the mask openings of a via and the lands that differ from the others in its record. `lands` are those on the
/// top and the bottom, `None` where the via does not reach: the mask has no opening there. `by_layer` has the place of
/// each layer, 0 for the top and 31 for the bottom, with its land.
pub(crate) fn finish_via(
    record: &mut [u8],
    mask: [ViaMask; 2],
    lands: [Option<Coord>; 2],
    by_layer: impl IntoIterator<Item = (usize, Coord)>,
) {
    record[OWN_MASK] |= 2;
    record[MASK_FROM_HOLE] = 0;
    record[LINKED_MASK] = 0;
    let sides = [(TENT_TOP, FRONT_MASK), (TENT_BOTTOM, BACK_MASK)];
    for ((mask, land), (tent, at)) in mask.into_iter().zip(lands).zip(sides) {
        match (mask, land) {
            (ViaMask::Open { diameter }, Some(land)) => {
                record[1] &= !tent;
                put(record, at, iu((diameter - land) / 2));
            }
            (ViaMask::Open { .. } | ViaMask::Covered, _) => record[1] |= tent,
        }
    }
    for (index, diameter) in by_layer {
        record[LAND_MODE] = BY_LAYER;
        put(record, LANDS + 4 * index, iu(diameter));
    }
}

/// Whether [`finish_via`] wrote something in a record that an older version has no place for.
#[cfg(feature = "edit")]
pub(crate) fn has_finish(record: &[u8]) -> bool {
    let tented = record[1] & (TENT_TOP | TENT_BOTTOM) == TENT_TOP | TENT_BOTTOM;
    !tented || record[LAND_MODE] != 0
}

/// A text of Altium Designer in its stroke font and without a frame; the rest is overwritten.
const TEXT: &str = concat!(
    "000c00ffffffffffffffffffff0000000000000000000000000100000000000000000000a08601000000000000004100",
    "7200690061006c0000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000000000000300000000a037a000200b20",
    "00400d0300400d0300000000000001010041007200690061006c00000080808080808080808080808080808080808080",
    "8080808080808080808080808080550480faab1202000000808080808080808080010000000000000000008000000080",
    "010000000000000000000000",
);
/// Where a text has what this crate writes.
const TEXT_HEIGHT: usize = 21;
const TEXT_ROTATION: usize = 27;
const TEXT_MIRRORED: usize = 35;
const TEXT_PEN: usize = 36;
const TEXT_FONT: usize = 43;
const TEXT_BOLD: usize = 44;
const TEXT_ITALIC: usize = 45;
const TEXT_FONT_NAME: std::ops::Range<usize> = 46..110;
const TEXT_INVERTED: usize = 110;
const TEXT_INVERTED_BORDER: usize = 111;
const TEXT_WIDE: usize = 115;
const TEXT_BOX: usize = 124;
const TEXT_JUSTIFIED: usize = 132;
const TEXT_BORDER: usize = 133;
const TEXT_FONT_AGAIN: usize = 160;
const TEXT_LAYER_ID: usize = 226;
const TEXT_FRAMED: usize = 230;
const TEXT_OWN_BORDER: usize = 231;
const TEXT_PLACE_AGAIN: usize = 244;

/// The em of a TrueType font in the height of its cell, which Altium stores.
const EM_IN_CELL: f64 = 0.895;
/// The distance of two lines of the stroke font in heights of its capitals.
const LINE_PITCH: f64 = 1.61;
/// About how wide TrueType letters are beside those of the stroke font.
const TRUETYPE_WIDTH: f64 = 0.8;

fn put(record: &mut [u8], at: usize, value: i32) {
    record[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// The text as Altium shows it, whose variable for the value of the part has another name.
fn in_altium(text: &str) -> String {
    let shows_value = ["${VALUE}", "%V"]
        .iter()
        .any(|v| v.eq_ignore_ascii_case(text.trim()));
    if shows_value {
        ".Comment".to_owned()
    } else {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    }
}

/// The `WideStrings` stream of a footprint with these texts.
pub(super) fn wide_strings(texts: &[String]) -> Vec<u8> {
    let mut all = String::new();
    for (i, text) in texts.iter().enumerate() {
        let units: Vec<String> = text.encode_utf16().map(|u| u.to_string()).collect();
        let _ = write!(all, "|ENCODEDTEXT{i}={}", units.join(","));
    }
    all.push('\0');
    let mut out = Vec::new();
    block(&mut out, all.as_bytes());
    out
}

impl Footprint<'_> {
    pub(super) fn via(&mut self, via: &Via) {
        // The two ends can be written in either order.
        let ends = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].map(|layer| via.diameter_on(layer));
        let [Some(top), Some(bottom)] = ends else {
            self.skip(loss::VIA_BLIND);
            return;
        };
        let half = Point::new(via.diameter / 2, via.diameter / 2);
        if self.too_far(&[via.position - half, via.position + half]) {
            return;
        }
        if !via.protection.is_none() {
            self.skip(loss::VIA_PROTECTION);
        }
        let mut r = via_record(via.position, via.diameter, via.drill, [1, 32], 0xFFFF);
        r[1] = FLAGS;
        let by_layer = via.layer_diameters.iter().filter_map(|&(layer, diameter)| {
            let index = match layer {
                Layer::BOTTOM_COPPER => 31,
                Layer::Copper(n @ 0..=30) => usize::from(n),
                _ => return None,
            };
            Some((index, diameter))
        });
        finish_via(&mut r, via.mask, [Some(top), Some(bottom)], by_layer);
        self.data.push(kind::VIA);
        block(&mut self.data, &r);
        self.count += 1;
    }

    pub(super) fn text(&mut self, t: &BoardText) {
        let Some(on) = self.on(t.layer, None).filter(|_| t.layer != Layer::KeepOut) else {
            self.skip(loss::TEXT_LAYER);
            return;
        };
        let text = in_altium(&t.text.text);
        let style = &t.text.style;
        let height = style.height.max(1);
        let font = style.font.as_deref().map(str::trim);
        let font = font.filter(|f| !f.is_empty() && FontFamily::from_name(f) != FontFamily::Stroke);
        let rotation = finite(t.text.rotation);
        let pen = if style.thickness > 0 {
            style.thickness
        } else {
            height * 15 / 100
        };

        // Altium's texts start at their lower left.
        let wide = if style.width > 0 { style.width } else { height };
        let width = if style.fit_width > 0 {
            style.fit_width
        } else {
            let wide = wide as f64 * if font.is_some() { TRUETYPE_WIDTH } else { 1.0 };
            (stroke_width(&text) * wide).round() as Coord
        };
        let lines = text.matches('\n').count();
        let pitch = LINE_PITCH * style.effective_line_spacing();
        let tall = height + (lines as f64 * pitch * height as f64).round() as Coord;
        let mut place = t.text.position;
        if t.frame.is_none() {
            let along = match style.h_align {
                HAlign::Left => 0,
                HAlign::Center => width / 2,
                HAlign::Right => width,
            };
            let up = match style.v_align {
                VAlign::Bottom => 0,
                VAlign::Middle => tall / 2,
                VAlign::Top => tall,
            };
            let along = if style.mirrored { -along } else { along };
            place = place - Point::new(along, up).rotated(Point::ZERO, rotation);
            if font.is_some() && along != 0 || lines > 0 && (along, up) != (0, 0) {
                self.skip(loss::TEXT_PLACE);
            }
        }
        if self.too_far(&[place]) {
            return;
        }
        self.layer_kept(t.layer);

        let mut r = hex(TEXT);
        r[0] = on.layer;
        put(&mut r, TEXT_LAYER_ID, on.id.cast_signed());
        for at in [PLACE, TEXT_PLACE_AGAIN] {
            put(&mut r, at, iu(place.x));
            put(&mut r, at + 4, iu(place.y));
        }
        let angle = normalize_degrees(rotation).to_le_bytes();
        r[TEXT_ROTATION..TEXT_ROTATION + 8].copy_from_slice(&angle);
        r[TEXT_MIRRORED] = u8::from(style.mirrored);
        put(&mut r, TEXT_PEN, iu(pen));
        r[TEXT_BOLD] = u8::from(style.bold);
        r[TEXT_ITALIC] = u8::from(style.italic);
        let mut cell = height;
        if let Some(font) = font {
            cell = (height as f64 / (EM_IN_CELL * FontFamily::from_name(font).cap_ratio())).round()
                as Coord;
            r[TEXT_FONT] = 1;
            r[TEXT_FONT_AGAIN] = 1;
            let name = &mut r[TEXT_FONT_NAME];
            name.fill(0);
            // The last two bytes end the name.
            let units = font.encode_utf16().flat_map(u16::to_le_bytes);
            for (to, from) in name.iter_mut().zip(units).take(62) {
                *to = from;
            }
        }
        put(&mut r, TEXT_HEIGHT, iu(cell));
        let border = t.frame.map_or(0, |f| f.border);
        if t.knockout && font.is_some() {
            r[TEXT_INVERTED] = 1;
            put(&mut r, TEXT_INVERTED_BORDER, iu(border));
        } else if t.knockout {
            self.skip(loss::TEXT_KNOCKOUT);
        }
        if let Some(frame) = t.frame {
            let across = match frame.horizontal {
                HAlign::Left => 0,
                HAlign::Center => 1,
                HAlign::Right => 2,
            };
            let down = match frame.vertical {
                VAlign::Top => 1,
                VAlign::Middle => 2,
                VAlign::Bottom => 3,
            };
            r[TEXT_JUSTIFIED] = 3 * across + down;
            r[TEXT_FRAMED] = 1;
            r[TEXT_OWN_BORDER] = 1;
            put(&mut r, TEXT_BORDER, iu(border));
            put(&mut r, TEXT_BOX, iu(frame.size.width));
            put(&mut r, TEXT_BOX + 4, iu(frame.size.height));
        } else {
            // The letters are stretched to fill the box, less the pen on both sides.
            put(&mut r, TEXT_BOX, iu(width + 2 * pen));
            put(&mut r, TEXT_BOX + 4, iu(tall));
        }
        put(&mut r, TEXT_WIDE, self.texts.len() as i32);
        self.data.push(kind::TEXT);
        block(&mut self.data, &r);
        block(&mut self.data, &pascal(&text));
        self.texts.push(text);
        self.count += 1;
    }
}
