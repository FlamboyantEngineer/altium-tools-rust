//! The layer stack as Altium's Layer Stack Manager stores it: an XML document in `V9_STACKCUSTOMDATA`, packed with
//! zlib and written as base64. It holds what the property rows of the stack leave out: materials, finishes, via
//! types and plating.

use std::ops::Range;

use ecad_model::geometry::{Color, Coord};
use ecad_model::layer::{StackEntry, StackMaterial};
use ecad_model::stackup::{DielectricKind, SurfaceFinish};

use crate::props::{BOARD_LENGTH_UNITS, snap_nm};

/// The key of the document.
pub(crate) const KEY: &str = "V9_STACKCUSTOMDATA";
/// The type of a surface finish.
pub(crate) const FINISH: &str = "b0827674-798c-4cf8-807c-8e6c2a11c145";

/// A start tag with its attributes.
#[derive(Debug, Clone)]
pub(crate) struct Tag {
    pub(crate) name: String,
    /// Name, value, and where the value is in the text.
    attributes: Vec<(String, String, Range<usize>)>,
    /// The tag itself.
    pub(crate) range: Range<usize>,
    /// It has no content: `<a/>`.
    pub(crate) empty: bool,
}

impl Tag {
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        let found = self.attributes.iter().find(|a| a.0 == name);
        found.map(|a| a.1.as_str())
    }

    /// Where the value of an attribute is.
    #[cfg(feature = "edit")]
    pub(crate) fn place(&self, name: &str) -> Option<Range<usize>> {
        let found = self.attributes.iter().find(|a| a.0 == name);
        found.map(|a| a.2.clone())
    }
}

/// A property of a layer.
#[cfg_attr(
    not(feature = "edit"),
    allow(dead_code, reason = "a writer needs the places")
)]
#[derive(Debug, Clone)]
pub(crate) struct Property {
    pub(crate) name: String,
    pub(crate) value: String,
    /// The whole element.
    pub(crate) range: Range<usize>,
}

/// A layer of the document.
#[cfg_attr(
    not(feature = "edit"),
    allow(dead_code, reason = "a writer needs the places")
)]
#[derive(Debug, Clone)]
pub(crate) struct DocumentLayer {
    pub(crate) tag: Tag,
    /// In lower case and without braces.
    pub(crate) id: String,
    pub(crate) properties: Vec<Property>,
    /// The whole element.
    pub(crate) range: Range<usize>,
    /// The element of the properties, when there is one, and where its content ends.
    pub(crate) list: Option<(Tag, usize)>,
}

impl DocumentLayer {
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        let found = self.properties.iter().find(|p| p.name == name);
        found.map(|p| p.value.as_str()).filter(|v| !v.is_empty())
    }

    pub(crate) fn is_finish(&self) -> bool {
        self.tag.get("TypeId") == Some(FINISH)
    }
}

/// The parts of the document that this crate knows.
#[cfg_attr(
    not(feature = "edit"),
    allow(dead_code, reason = "a writer needs the places")
)]
#[derive(Debug, Clone, Default)]
pub(crate) struct Document {
    pub(crate) text: String,
    /// The start tag of the stack-up with the settings of the whole board.
    pub(crate) stackup: Option<Tag>,
    pub(crate) stacks: Vec<Tag>,
    pub(crate) layers: Vec<DocumentLayer>,
    pub(crate) via_spans: Vec<Tag>,
}

/// The text of a value or an attribute without entities.
fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        // Do not scan the rest of the document for each unterminated entity.
        let Some(end) = after.bytes().take(10).position(|b| b == b';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..end];
        let known = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let code = entity.strip_prefix('#');
                let code = code.and_then(|c| match c.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => c.parse().ok(),
                });
                code.and_then(char::from_u32)
            }
        };
        if let Some(c) = known {
            out.push(c);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// A tag of the text: a start tag, or the name in an end tag.
enum Mark {
    Start(Tag),
    End(String, Range<usize>),
}

/// The next tag at or after `at`. Comments, declarations and processing instructions are passed over.
fn next_tag(text: &str, mut at: usize) -> Option<Mark> {
    loop {
        let start = at + text.get(at..)?.find('<')?;
        let rest = &text[start + 1..];
        if rest.starts_with("!--") {
            at = start + rest.find("-->")? + 4;
            continue;
        }
        if rest.starts_with(['!', '?']) {
            at = start + rest.find('>')? + 2;
            continue;
        }
        if let Some(name) = rest.strip_prefix('/') {
            let end = name.find('>')?;
            let range = start..start + end + 3;
            return Some(Mark::End(name[..end].trim().to_owned(), range));
        }
        let bytes = text.as_bytes();
        let name_end = rest.find(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>'))?;
        let name = rest[..name_end].to_owned();
        let mut i = start + 1 + name_end;
        let mut attributes = Vec::new();
        loop {
            while bytes.get(i)?.is_ascii_whitespace() {
                i += 1;
            }
            let empty = text[i..].starts_with("/>");
            if empty || bytes.get(i) == Some(&b'>') {
                let end = i + if empty { 2 } else { 1 };
                return Some(Mark::Start(Tag {
                    name,
                    attributes,
                    range: start..end,
                    empty,
                }));
            }
            let equals = i + text[i..].find('=')?;
            let key = text[i..equals].trim().to_owned();
            let open = equals + 1 + text[equals + 1..].find(['"', '\''])?;
            let quote = char::from(*bytes.get(open)?);
            let close = open + 1 + text[open + 1..].find(quote)?;
            let value = unescape(&text[open + 1..close]);
            attributes.push((key, value, open + 1..close));
            i = close + 1;
        }
    }
}

impl Document {
    /// Unpacks the value of [`KEY`].
    pub(crate) fn unpack(value: &str) -> Option<Self> {
        let bytes = super::inflate(&from_base64(value)?)?;
        Self::parse(String::from_utf8(bytes).ok()?)
    }

    /// Packs the document again.
    #[cfg(feature = "edit")]
    pub(crate) fn pack(text: &str) -> String {
        to_base64(&miniz_oxide::deflate::compress_to_vec_zlib(
            text.as_bytes(),
            6,
        ))
    }

    pub(crate) fn parse(text: String) -> Option<Self> {
        let mut out = Self::default();
        let mut open: Option<DocumentLayer> = None;
        let mut property: Option<Tag> = None;
        let mut at = 0;
        while let Some(mark) = next_tag(&text, at) {
            match mark {
                Mark::Start(tag) => {
                    at = tag.range.end;
                    match (tag.name.as_str(), &mut open) {
                        ("Layer", None) if tag.get("TypeId").is_some() => {
                            let id = tag.get("Id").unwrap_or("").to_ascii_lowercase();
                            let layer = DocumentLayer {
                                id,
                                properties: Vec::new(),
                                range: tag.range.clone(),
                                list: None,
                                tag,
                            };
                            if layer.tag.empty {
                                out.layers.push(layer);
                            } else {
                                open = Some(layer);
                            }
                        }
                        ("Properties", Some(layer)) => {
                            let end = tag.range.end;
                            layer.list = Some((tag, end));
                        }
                        ("Property", Some(_)) if !tag.empty => property = Some(tag),
                        ("Stackup", None) => out.stackup = Some(tag),
                        ("Stack", None) => out.stacks.push(tag),
                        ("ViaSpan", None) => out.via_spans.push(tag),
                        _ => {}
                    }
                }
                Mark::End(name, range) => {
                    at = range.end;
                    match (name.as_str(), &mut open) {
                        ("Property", Some(layer)) => {
                            if let Some(tag) = property.take() {
                                layer.properties.push(Property {
                                    name: tag.get("Name").unwrap_or("").to_owned(),
                                    value: unescape(&text[tag.range.end..range.start]),
                                    range: tag.range.start..range.end,
                                });
                            }
                        }
                        ("Properties", Some(layer)) => {
                            if let Some((_, end)) = &mut layer.list {
                                *end = range.start;
                            }
                        }
                        ("Layer", Some(layer)) => {
                            layer.range.end = range.end;
                            out.layers.extend(open.take());
                        }
                        _ => {}
                    }
                }
            }
        }
        out.text = text;
        out.stackup.is_some().then_some(out)
    }

    /// The layer with the id of a row, `{GUID}`.
    pub(crate) fn layer(&self, guid: &str) -> Option<&DocumentLayer> {
        let id = plain_id(guid);
        self.layers.iter().find(|l| !id.is_empty() && l.id == id)
    }

    /// The finish on top and at the bottom.
    pub(crate) fn finishes(&self) -> [Option<SurfaceFinish>; 2] {
        let mut out = [None, None];
        let first = self.first_copper();
        for (i, layer) in self.layers.iter().enumerate() {
            if layer.is_finish() {
                let side = usize::from(first.is_some_and(|f| i > f));
                out[side].get_or_insert_with(|| finish(layer));
            }
        }
        out
    }

    fn first_copper(&self) -> Option<usize> {
        const COPPER: [&str; 2] = [
            "f4eccd87-2cfb-4f37-be50-4f3a272b4d01",
            "f59fab94-c5ed-467d-94cd-f60a323c5d5b",
        ];
        let copper = |l: &DocumentLayer| COPPER.map(Some).contains(&l.tag.get("TypeId"));
        self.layers.iter().position(copper)
    }

    /// The thickness of the copper in plated holes.
    pub(crate) fn hole_wall(&self) -> Option<Coord> {
        let text = self.stackup.as_ref()?.get("ViaPlatingThickness")?;
        length(text).filter(|t| *t > 0)
    }

    /// Whether the document has impedance profiles, whose track widths follow from the layers.
    #[cfg(feature = "edit")]
    pub(crate) fn has_profiles(&self) -> bool {
        self.text.contains("<ImpedanceProfile ")
    }
}

/// A row's id as the document writes it.
pub(crate) fn plain_id(guid: &str) -> String {
    guid.trim_matches(['{', '}', ' ']).to_ascii_lowercase()
}

/// A value that can be a reference `guid:name` to a library of materials.
pub(crate) fn referred(value: &str) -> &str {
    match value.split_once(':') {
        Some((id, name)) if id.len() == 36 && id.matches('-').count() == 4 => name,
        _ => value,
    }
}

fn finish(layer: &DocumentLayer) -> SurfaceFinish {
    let text = |name| layer.get(name).map_or("", referred).to_owned();
    SurfaceFinish {
        name: text("Process"),
        material: text("Material"),
        thickness: layer.get("Thickness").and_then(length),
        color: layer.get("Material.Color").and_then(color),
    }
}

/// A number with its unit.
fn quantity(text: &str) -> Option<(f64, &str)> {
    let text = text.trim();
    let digits = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'E' | 'e');
    let end = text.find(|c| !digits(c)).unwrap_or(text.len());
    let value: f64 = text[..end].parse().ok()?;
    value.is_finite().then(|| (value, text[end..].trim()))
}

/// A length, the unit as written, and the nanometres per unit.
pub(crate) fn length_parts(text: &str) -> Option<(f64, &str, f64)> {
    let (value, unit) = quantity(text)?;
    let scale = match unit {
        "um" | "µm" | "μm" => 1e3,
        "nm" => 1.0,
        "m" => 1e9,
        "" => ecad_model::geometry::NM_PER_MIL,
        _ => BOARD_LENGTH_UNITS
            .into_iter()
            .find_map(|(name, scale)| unit.eq_ignore_ascii_case(name).then_some(scale))?,
    };
    Some((value, unit, scale))
}

pub(crate) fn length(text: &str) -> Option<Coord> {
    let (value, _, scale) = length_parts(text)?;
    let nm = snap_nm(value * scale);
    (nm.unsigned_abs() < 1_000_000_000).then_some(nm)
}

pub(crate) fn percent(text: &str) -> Option<f64> {
    quantity(text).map(|(v, _)| v)
}

pub(crate) fn frequency(text: &str) -> Option<f64> {
    let (value, unit) = quantity(text)?;
    let factor = match unit {
        "GHz" => 1e9,
        "MHz" => 1e6,
        "kHz" | "KHz" => 1e3,
        "Hz" | "" => 1.0,
        _ => return None,
    };
    let hz = value * factor;
    hz.is_finite().then_some(hz)
}

pub(crate) fn celsius(text: &str) -> Option<f64> {
    let (value, unit) = quantity(text)?;
    let value = match unit {
        "C" | "°C" | "" => value,
        "F" | "°F" => (value - 32.0) / 1.8,
        "K" => value - 273.15,
        _ => return None,
    };
    // Whole degrees come back whole from the other scale.
    let degrees = (value * 1e6).round() / 1e6;
    degrees.is_finite().then_some(degrees)
}

/// `#AARRGGBB`.
pub(crate) fn color(text: &str) -> Option<Color> {
    let hex = text.trim().strip_prefix('#').filter(|h| h.len() == 8)?;
    let [a, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some(Color::rgba(r, g, b, a))
}

/// Properties that other fields hold, or that say nothing about the material.
const KNOWN: [&str; 10] = [
    "Thickness",
    "DielectricConstant",
    "LossTangent",
    "Material",
    "Material.Color",
    "Weight",
    "ComponentPlacement",
    "CopperOrientation",
    "CoverlayExpansion",
    "IsLocked",
];

/// The types of the insulating layers.
pub(crate) const CORE_TYPE: &str = "136c62ef-1fa6-4897-ae71-7e797b632b92";
pub(crate) const PREPREG_TYPE: &str = "1a79611a-039d-4d40-a204-53c26c50f8b5";

/// Adds to a row of the stack what the document knows about it.
pub(crate) fn describe(entry: &mut StackEntry, layer: &DocumentLayer) {
    if entry.substance.is_empty() {
        layer
            .get("Material")
            .map_or("", referred)
            .clone_into(&mut entry.substance);
    }
    if entry.kind.is_none() && entry.material == StackMaterial::Dielectric {
        entry.kind = match layer.tag.get("TypeId") {
            Some(CORE_TYPE) => Some(DielectricKind::Core),
            Some(PREPREG_TYPE) => Some(DielectricKind::Prepreg),
            _ => None,
        };
    }
    if entry.color.is_none() && entry.material == StackMaterial::SolderMask {
        entry.color = layer.get("Material.Color").and_then(color);
    }
    let p = &mut entry.properties;
    for property in &layer.properties {
        let value = property.value.trim();
        let text = || Some(referred(value).to_owned());
        if value.is_empty() {
            continue;
        }
        match property.name.as_str() {
            "Material.Constructions" => p.construction = text(),
            "Material.Manufacturer" => p.manufacturer = text(),
            "Material.Description" | "MaterialDescription" => p.description = text(),
            "Process" => p.process = text(),
            "Material.Resin" => p.resin_percent = percent(value),
            "Material.Frequency" => p.frequency_hz = frequency(value),
            "Material.GlassTransTemp" => p.glass_transition_c = celsius(value),
            name if KNOWN.contains(&name) => {}
            name => {
                p.other.insert(name.to_owned(), value.to_owned());
            }
        }
    }
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0_u32, 0);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

#[cfg(feature = "edit")]
fn to_base64(data: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            if i <= chunk.len() {
                let digit = (bits >> (18 - 6 * i)) & 63;
                out.push(char::from(DIGITS[digit as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_have_units() {
        assert_eq!(length("0.0175mm"), Some(17_500));
        assert_eq!(length("1mil"), Some(25_400));
        for unit in ["um", "µm", "μm"] {
            assert_eq!(length(&format!("4{unit}")), Some(4_000));
        }
        assert_eq!(length("1e-3 IN"), Some(25_400));
        assert_eq!(length("0.25 Mm"), Some(250_000));
        assert_eq!(length("1"), Some(25_400));
        assert_eq!(length("1miles"), None);
        assert_eq!(celsius("356F"), Some(180.0));
        assert_eq!(frequency("2.5GHz"), Some(2.5e9));
        assert_eq!(percent("48%"), Some(48.0));
        assert_eq!(length("Infinity"), None);
    }

    /// AT-PCB-3.14
    #[test]
    fn stack_quantities_preserve_exponents_and_reject_overflow() {
        assert_eq!(length("4e-6m"), Some(4_000));
        assert_eq!(frequency("2.5E+3 MHz"), Some(2.5e9));
        assert_eq!(percent("4.8e1%"), Some(48.0));
        assert_eq!(length("-10000000000m"), None);
        assert_eq!(length("10000000000m"), None);
        assert_eq!(frequency("1e307GHz"), None);
        assert_eq!(celsius("1e307C"), None);
        assert_eq!(percent("1e999%"), None);
    }

    #[test]
    fn only_short_terminated_entities_are_decoded() {
        let text = "&&&&&&&&&&&&界界界界&amp; &#x20ac; &unknown; &";
        assert_eq!(unescape(text), "&&&&&&&&&&&&界界界界& € &unknown; &");
    }

    #[test]
    fn a_damaged_document_ends_quietly() {
        let good = r#"<S><Stackup A="1"><Layer Id="A" TypeId="t"><Properties><Property Name="P">a &amp; b</Property></Properties></Layer></Stackup></S>"#;
        let read = Document::parse(good.to_owned()).unwrap();
        assert_eq!(read.layers[0].get("P"), Some("a & b"));
        for end in 0..good.len() {
            let part = Document::parse(good[..end].to_owned());
            assert!(part.is_none_or(|d| d.layers.len() <= 1));
        }
        assert!(Document::unpack("not base64!").is_none());
    }
}
