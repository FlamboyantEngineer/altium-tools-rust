//! Writes symbols into an Altium `.SchLib` symbol library.
//!
//! Records follow the layouts [`crate::sch::read_schlib`] parses and the order Altium saves
//! them in. A symbol names its footprint through an implementation record, so Altium finds the
//! footprint by name in the installed or project libraries. A simulation model works the same way: its
//! text goes into an `.mdl` (`.model`) or `.ckt` (`.subckt`) file of that name in the project.
//!
//! Texts that name a font or a size get a font of the library; the others use its first one.
//! Images, text boxes and polygon holes are not written, and symbols are written where they are;
//! each is reported.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use ecad_model::Diagnostic;
use ecad_model::geometry::{
    BBox, Color, Coord, Dash, Fill, FontFamily, HAlign, Point, Shape, Text, TextStyle, VAlign,
};
use ecad_model::schematic::{
    Field, FieldRole, Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, SimModel,
};

use super::loss::{self, Loss, Losses};
use super::{Turn, Written, arc_start, bezier_points, block, clean, puti, turn, unique_id};
use crate::compound_writer::{StorageNames, Writer, same_name};
use crate::props::{Props, to_windows_1252};

/// Options for [`schlib`].
#[derive(Debug, Clone, Default)]
pub struct SymbolLibraryOptions {
    /// Eight capital letters that tell this library from others; made from the symbol names
    /// when empty.
    pub unique_id: String,
}

/// Nanometres in one schematic unit (10 mil).
pub(super) const UNIT: Coord = 254_000;
/// Altium's default body fill and outline (`0x00BBGGRR`), and text colour.
const BODY_FILL: u32 = 0x00B0_FFFF;
const BODY_LINE: u32 = 0x0000_0080;
const TEXT_COLOR: u32 = 0x0080_0000;

/// The default font, which is font 1 of a new library and its system font.
const DEFAULT_FONT: &str = "Times New Roman";
const DEFAULT_POINTS: i64 = 10;
/// Text height that readers give a text whose file names none.
const UNSET_HEIGHT: Coord = 1_270_000;
/// The em of a font of one point: 9 mil (AT-SCH-2.5).
const POINT: f64 = 228_600.0;
/// Where Altium puts a pin name without a margin of its own: 50 mil inside the body.
const NAME_MARGIN: Coord = 1_270_000;

/// The library header of a new library, between its fonts and its component list.
const HEADER: &str = "|UseMBCS=T|IsBOC=T|SheetStyle=9|BorderOn=T|SheetNumberSpaceSize=12|AreaColor=16317695|SnapGridOn=T|SnapGridSize=10|VisibleGridOn=T|VisibleGridSize=10|CustomX=18000|CustomY=18000|UseCustomSheet=T|ReferenceZonesOn=T|Display_Unit=0";

/// Keep any empty fields with the preceding property. In particular, a UTF-8 spelling
/// ends in two extra pipes before its Windows-1252 twin, even when another key changes.
pub(super) fn raw_fields(text: &[u8]) -> impl Iterator<Item = (&[u8], usize)> {
    let mut fields = text
        .split(|&b| b == b'|')
        .skip_while(|f| f.is_empty())
        .peekable();
    std::iter::from_fn(move || {
        let field = fields.next()?;
        let mut extra = 0;
        while fields.next_if(|f| f.is_empty()).is_some() {
            extra += 1;
        }
        Some((field, extra))
    })
}

/// Property text of one record: `|Key=Value…` without the closing NUL. Then how many of its
/// values held characters that end a field, which became spaces.
#[derive(Default)]
pub(super) struct Record(pub(super) Vec<u8>, pub(super) usize);

/// Schematic text and descriptions can store a literal pipe. Names in library
/// indexes and binary pin strings have different encoding rules.
pub(super) fn property_value<'a>(key: &str, value: &'a str) -> Cow<'a, str> {
    if !value
        .bytes()
        .any(|b| matches!(b, b'|' | b'\0' | b'\r' | b'\n'))
    {
        Cow::Borrowed(value)
    } else if key.eq_ignore_ascii_case("Text")
        || key.eq_ignore_ascii_case(COMPONENT_DESCRIPTION)
        || key.starts_with("CompDescr")
    {
        Cow::Owned(value.replace(['\0', '\r', '\n'], " "))
    } else {
        Cow::Owned(clean(value))
    }
}

impl Record {
    fn new(kind: u8) -> Self {
        Self::default().with("RECORD", kind)
    }

    fn hidden_parameter(self, owner: &str, key: &str, value: &str) -> Self {
        self.with("IndexInSheet", -1)
            .with("OwnerPartId", -1)
            .with("Color", TEXT_COLOR)
            .with("FontID", 1)
            .with("IsHidden", "T")
            .with("Text", value)
            .with("Name", key)
            .with("UniqueID", unique_id(&format!("{owner}/{key}")))
    }

    /// Adds a property. Non-ASCII text also gets Altium's UTF-8 form.
    pub(super) fn with(mut self, key: &str, value: impl std::fmt::Display) -> Self {
        let given = value.to_string();
        let value = property_value(key, &given);
        self.1 += usize::from(value != given.as_str());
        let escaped = value.contains('|');
        let twin = escaped || !value.is_ascii();
        if twin {
            self.0.extend_from_slice(b"|%UTF8%");
            self.0.extend_from_slice(key.as_bytes());
            self.0.push(b'=');
            if escaped {
                self.0.extend_from_slice(value.replace('|', "¦").as_bytes());
            } else {
                self.0.extend_from_slice(value.as_bytes());
            }
            self.0.extend_from_slice(b"||");
        }
        self.0.push(b'|');
        self.0.extend_from_slice(key.as_bytes());
        self.0.push(b'=');
        if twin {
            // Altium keeps a bar inside a value as a broken bar, which it saves as 0x8E.
            let bar = |b: u8| if b == b'|' { 0x8E } else { b };
            self.0.extend(to_windows_1252(&value).into_iter().map(bar));
        } else {
            self.0.extend_from_slice(value.as_bytes());
        }
        self
    }

    /// Adds a coordinate in schematic units, with the fraction Altium keeps beside it. Zero is
    /// left out, as Altium does.
    fn length(self, key: &str, nm: Coord) -> Self {
        let (whole, rest) = units_of(nm);
        let mut out = self;
        if whole != 0 {
            out = out.with(key, whole);
        }
        if rest != 0 {
            out = out.with(&format!("{key}_Frac"), rest);
        }
        out
    }

    pub(super) fn point(self, key: &str, p: Point) -> Self {
        self.length(&format!("{key}.X"), p.x)
            .length(&format!("{key}.Y"), p.y)
    }

    /// Adds numbered points: `LocationCount`, `X1`, `Y1`, ….
    fn points(mut self, points: &[Point]) -> Self {
        // Altium continues numbering from EX51/EY51 in a second group.
        let first = points.len().min(50);
        self = self.with("LocationCount", first);
        for (i, p) in points.iter().enumerate() {
            if i == first {
                self = self.with("ExtraLocationCount", points.len() - first);
            }
            let prefix = if i < first { "" } else { "E" };
            self = self
                .length(&format!("{prefix}X{}", i + 1), p.x)
                .length(&format!("{prefix}Y{}", i + 1), p.y);
        }
        self
    }
}

/// A length in schematic units, and what is left of it in hundred thousandths of one.
pub(crate) fn units_of(nm: Coord) -> (i64, i64) {
    let hundred_thousandths = (nm as f64 * 100_000.0 / UNIT as f64).round() as i64;
    (hundred_thousandths / 100_000, hundred_thousandths % 100_000)
}

/// A font of a library.
#[derive(Clone, PartialEq)]
pub(super) struct Font {
    points: i64,
    name: String,
    /// Bold, italic, underlined and struck out, as in [`FONT_MARKS`].
    marks: [bool; 4],
    rotation: i64,
}

const FONT_MARKS: [&str; 4] = ["Bold", "Italic", "Underline", "StrikeOut"];

/// The fonts of a library, which its texts name by number from 1.
#[derive(Clone)]
pub(super) struct Fonts {
    fonts: Vec<Font>,
    /// How many of them the library had before.
    before: usize,
}

impl Fonts {
    /// The fonts a library's header lists.
    pub fn read(header: &Props) -> Self {
        // The count comes from the file; the header cannot list more than its keys.
        let count = header.int("FONTIDCOUNT").unwrap_or(0);
        let fonts: Vec<_> = (1..=count.clamp(0, header.len() as i64))
            .map(|i| Font {
                points: header.int(&format!("SIZE{i}")).unwrap_or(DEFAULT_POINTS),
                name: header.str(&format!("FONTNAME{i}")).to_owned(),
                marks: FONT_MARKS
                    .map(|key| header.bool(&format!("{}{i}", key.to_ascii_uppercase()))),
                rotation: header.int(&format!("ROTATION{i}")).unwrap_or(0),
            })
            .collect();
        let before = fonts.len();
        let mut out = Self { fonts, before };
        if before == 0 {
            out.number(DEFAULT_POINTS, DEFAULT_FONT, false, false);
        }
        out
    }

    fn number(&mut self, points: i64, name: &str, bold: bool, italic: bool) -> usize {
        self.number_of(&Font {
            points,
            name: name.to_owned(),
            marks: [bold, italic, false, false],
            rotation: 0,
        })
    }

    /// The number of `font`, which the library gets when it does not have it.
    pub fn number_of(&mut self, font: &Font) -> usize {
        let same = |f: &Font| {
            f.name.eq_ignore_ascii_case(&font.name)
                && (f.points, f.marks, f.rotation) == (font.points, font.marks, font.rotation)
        };
        let at = self.fonts.iter().position(same);
        at.unwrap_or_else(|| {
            self.fonts.push(font.clone());
            self.fonts.len() - 1
        }) + 1
    }

    /// The font with this number.
    pub fn get(&self, number: usize) -> Option<&Font> {
        self.fonts.get(number.checked_sub(1)?)
    }

    /// The font for a text whose capitals are `height` tall. A text that names neither a font
    /// nor a size keeps the first one.
    fn of(&mut self, name: Option<&str>, height: Coord, bold: bool, italic: bool) -> usize {
        // Altium has no stroke font on sheets.
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty() && FontFamily::from_name(n) != FontFamily::Stroke);
        let sized = height > 0 && height != UNSET_HEIGHT;
        if name.is_none() && !sized && !bold && !italic {
            return 1;
        }
        let name = name.unwrap_or(DEFAULT_FONT);
        let points = if height > 0 {
            let em = height as f64 / FontFamily::from_name(name).cap_ratio();
            ((em / POINT).round() as i64).clamp(1, i64::from(i16::MAX))
        } else {
            DEFAULT_POINTS
        };
        self.number(points, &clean(name), bold, italic)
    }

    /// The same fonts, when the header has them all.
    pub fn written(mut self) -> Self {
        self.before = self.fonts.len();
        self
    }

    /// Adds the header's keys: the count, and the fonts the library did not have.
    fn write(&self, mut r: Record) -> Record {
        r = r.with("FontIdCount", self.fonts.len());
        for (i, font) in self.fonts.iter().enumerate().skip(self.before) {
            let i = i + 1;
            r = r
                .with(&format!("Size{i}"), font.points)
                .with(&format!("FontName{i}"), &font.name);
            for (key, set) in FONT_MARKS.iter().zip(font.marks) {
                if set {
                    r = r.with(&format!("{key}{i}"), "T");
                }
            }
            if font.rotation != 0 {
                r = r.with(&format!("Rotation{i}"), font.rotation);
            }
        }
        r
    }
}

/// Altium marks an overbar with a backslash after each character; the model uses `~{…}`.
fn overbar(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find("~{") {
        out.push_str(&rest[..start]);
        let inner = &rest[start + 2..];
        let end = inner.find('}').unwrap_or(inner.len());
        for c in inner[..end].chars() {
            out.push(c);
            out.push('\\');
        }
        rest = inner.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// The field with the designator or the value: by the name that Altium or KiCad has for it, and else, for a symbol of
/// another tool, by its role.
fn main_field(s: &SchSymbol, role: FieldRole) -> Option<&Field> {
    let altium = from_altium(s);
    let name = match (role == FieldRole::Reference, altium) {
        (true, true) => "Designator",
        (true, false) => "Reference",
        (false, true) => "Comment",
        (false, false) => "Value",
    };
    let named = s.fields.iter().find(|f| f.name == name);
    named.or_else(|| s.fields.iter().find(|f| f.role == role && !altium))
}

/// Whether `s` was read from an Altium file: that reader calls the designator field
/// `Designator`, KiCad's calls it `Reference`. A symbol without either is known by what only the
/// Altium reader makes: the properties of the component record and the field `Comment`.
fn from_altium(s: &SchSymbol) -> bool {
    let mut fields = s.fields.iter();
    let reference = fields.find(|f| f.role == FieldRole::Reference);
    reference.map_or_else(
        || {
            [
                COMPONENT_DESCRIPTION,
                "DESIGNITEMID",
                "SOURCELIBRARYNAME",
                "LIBRARYPATH",
            ]
            .iter()
            .any(|key| s.properties.contains_key(*key))
                || s.fields.iter().any(|f| f.name == "Comment")
        },
        |f| f.name == "Designator",
    )
}

/// `name` without a KiCad library prefix. In Altium's own names a colon is a character like
/// any other.
pub(super) fn bare<'a>(s: &SchSymbol, name: &'a str) -> &'a str {
    match name.split_once(':') {
        Some((_, rest)) if !from_altium(s) => rest,
        _ => name,
    }
}

/// The report of a prefix that [`bare`] takes off the name of a symbol that is not known to be KiCad's, where it can
/// be part of the name.
fn prefix_note(s: &SchSymbol) -> Option<Diagnostic> {
    let name = bare(s, &s.lib_id);
    let prefix = s.lib_id.strip_suffix(name)?.strip_suffix(':')?;
    let field = main_field(s, FieldRole::Reference);
    if field.is_some_and(|f| f.name == "Reference") {
        return None;
    }
    let text = format!("{name}: {prefix}: before the name is left out, as the name of a library");
    Some(Diagnostic::warning("altium.lib.name-changed", text).about(name))
}

/// The name a symbol gets in a library.
pub(super) fn symbol_name(s: &SchSymbol) -> &str {
    or_unnamed(bare(s, &s.lib_id))
}

/// `name`, or the one of a symbol without a name: a storage and the lists need one.
pub(super) fn or_unnamed(name: &str) -> &str {
    if name.is_empty() { "Unnamed" } else { name }
}

/// The report of what the library's name for a symbol, `name`, does not keep of the name
/// `given`.
pub(super) fn name_note(given: &str, name: &str) -> Option<Diagnostic> {
    let what = if given.is_empty() {
        "a symbol without a name gets this one"
    } else if clean(given) != given {
        super::SEPARATORS_IN_NAME
    } else {
        return None;
    };
    Some(Diagnostic::warning("altium.lib.name-changed", format!("{name}: {what}")).about(name))
}

/// The reports of pins that are not where, or not called what, they should.
pub(super) fn pin_notes(name: &str, rounded: usize, far: usize) -> Vec<Diagnostic> {
    [
        (
            "altium.lib.pin-rounded",
            rounded,
            "pin(s) moved to the 10 mil grid or with characters Altium pins cannot hold",
        ),
        (
            "altium.lib.pin-out-of-range",
            far,
            "pin(s) moved to 8.3 m from the origin, where Altium's sheets end",
        ),
    ]
    .into_iter()
    .filter(|(_, n, _)| *n > 0)
    .map(|(code, n, what)| {
        Diagnostic::warning(code, format!("{name}: {n} {what}"))
            .about(name)
            .times(u32::try_from(n).unwrap_or(u32::MAX))
    })
    .collect()
}

/// The description in Altium's component record.
const COMPONENT_DESCRIPTION: &str = "COMPONENTDESCRIPTION";

fn description(s: &SchSymbol) -> &str {
    let own = s.properties.get(COMPONENT_DESCRIPTION);
    own.map_or_else(|| s.description(), String::as_str)
}

/// One symbol as its `Data` stream.
pub(super) struct Component {
    pub data: Vec<u8>,
    /// Records in `data`.
    pub records: usize,
    pub diagnostics: Vec<Diagnostic>,
    /// The streams beside `data` that hold more about its pins.
    pub side: Vec<(&'static str, Vec<u8>)>,
    /// What was left out, and how often.
    lost: Losses,
}

impl Component {
    /// Writes `symbol` under `name`, with the library's `fonts`.
    pub fn new(symbol: &SchSymbol, name: &str, fonts: &mut Fonts) -> Self {
        let mut out = Self {
            data: Vec::new(),
            records: 0,
            diagnostics: Vec::new(),
            side: Vec::new(),
            lost: Losses::default(),
        };
        out.write(symbol, name, fonts);
        let given = bare(symbol, &symbol.lib_id);
        out.diagnostics.extend(prefix_note(symbol));
        out.diagnostics.extend(name_note(given, name));
        out.diagnostics.extend(out.lost.diagnostics(name));
        out
    }

    /// The records of the footprint `footprint`, the other footprints and the simulation model of `symbol`,
    /// to follow the `records` of a symbol whose list of models is record `list`, or which has none. Also
    /// counts the values with characters that end a field.
    pub fn models(
        symbol: &SchSymbol,
        footprint: &str,
        others: &[&str],
        list: Option<usize>,
        records: usize,
    ) -> (Vec<u8>, usize) {
        let mut out = Self {
            data: Vec::new(),
            records,
            diagnostics: Vec::new(),
            side: Vec::new(),
            lost: Losses::default(),
        };
        out.implementations(symbol, footprint, others, symbol_name(symbol), list);
        let changed = out.lost.count(loss::SEPARATORS);
        (out.data, changed)
    }

    fn skip(&mut self, what: Loss, n: usize) {
        self.lost.add(what, n);
    }

    fn text(&mut self, r: Record) {
        self.skip(loss::SEPARATORS, r.1);
        let mut bytes = r.0;
        bytes.push(0);
        block(&mut self.data, &bytes);
        self.records += 1;
    }

    fn write(&mut self, s: &SchSymbol, name: &str, fonts: &mut Fonts) {
        self.skip(loss::CUSTOM_PROPERTIES, custom_properties(s));
        self.skip(loss::UNPOPULATED, usize::from(s.do_not_populate));
        self.skip(loss::IMAGES, s.images.len());
        self.skip(loss::TEXT_BOXES, s.text_boxes.len());
        let turned = s.rotation.rem_euclid(360.0) != 0.0 || s.mirror_x || s.mirror_y;
        self.skip(
            loss::SYMBOL_PLACED,
            usize::from(turned || s.position != Point::ZERO),
        );
        let mut units = vec![(s.unit.max(1), &s.graphics, &s.pins)];
        units.extend(s.other_units.iter().map(|u| (u.unit, &u.graphics, &u.pins)));
        units.sort_by_key(|u| u.0);
        let parts = units.last().map_or(1, |u| u.0);
        let pins: usize = units.iter().map(|u| u.2.len()).sum();
        let mut r = Record::new(1).with("LibReference", name);
        if !description(s).is_empty() {
            r = r.with("ComponentDescription", description(s));
        }
        if let Some(id) = s.properties.get("DESIGNITEMID") {
            r = r.with("DesignItemId", id);
        }
        for (key, kind) in component_kind(s) {
            if let Some(kind) = kind {
                r = r.with(key, kind);
            }
        }
        self.text(
            r.with("PartCount", parts + 1)
                .with("DisplayModeCount", 1)
                .with("IndexInSheet", -1)
                .with("OwnerPartId", -1)
                .with("CurrentPartId", 1)
                .with("LibraryPath", "*")
                .with("SourceLibraryName", "*")
                .with("SheetPartFileName", "*")
                .with("TargetFileName", "*")
                .with("UniqueID", unique_id(name))
                .with("AreaColor", BODY_FILL)
                .with("Color", BODY_LINE)
                .with("PartIDLocked", "T")
                .with("AllPinCount", pins),
        );
        let mut index = 0;
        let (mut rounded, mut far) = (0, 0);
        let mut ordinal = 0;
        let (mut pin_texts, mut pin_lines) = (Vec::new(), Vec::new());
        let altium = from_altium(s);
        for (unit, graphics, pins) in units {
            let mut drawings: Vec<Record> = graphics.iter().filter_map(graphic).collect();
            for g in graphics {
                lost(g, |what, n| self.skip(what, n));
            }
            if unit == s.unit.max(1) {
                // Texts of the body are fields without a name.
                let texts = s.fields.iter().filter(|f| f.name.is_empty());
                for t in texts.map(|f| &f.text).filter(|t| t.visible) {
                    self.skip(loss::LINE_BREAKS, t.text.matches('\n').count());
                    let text = t.text.replace('\n', " ");
                    drawings.push(placed(Record::new(4), t, fonts).with("Text", text));
                }
            }
            for r in drawings {
                let id = unique_id(&format!("{name}/{index}"));
                let r = r
                    .with("IsNotAccesible", "T")
                    .with("IndexInSheet", index)
                    .with("OwnerPartId", unit)
                    .with("UniqueID", id);
                self.text(r);
                index += 1;
            }
            let visible = std::cell::LazyCell::new(|| {
                pins.iter()
                    .filter(|p| !p.hidden)
                    .map(|p| p.position)
                    .collect::<HashSet<_>>()
            });
            for p in pins {
                // Altium joins pins whose ends meet, but leaves a hidden one unconnected
                // unless it names a net. A pin under another is written visible, with only
                // its name and number hidden.
                let joined = p.hidden && p.hidden_net.is_none() && visible.contains(&p.position);
                let written = pin(p, unit, joined);
                let record = &written.bytes;
                let own = self.records;
                // The record kind sits in the length's top byte: 1 is a binary pin.
                super::put32(&mut self.data, record.len() as u32 | 1 << 24);
                self.data.extend_from_slice(record);
                self.records += 1;
                rounded += usize::from(!written.on_grid || !written.spelled);
                far += usize::from(!written.in_reach);
                self.skip(loss::TURNED, usize::from(between_quarters(p.direction)));
                index += 1;
                self.skip(loss::PIN_TYPE, usize::from(foreign_type(p)));
                if let Some(net) = &p.hidden_net {
                    self.text(hidden_net(name, own, net));
                }
                if let Some(data) = pin_text(p, altium, fonts) {
                    pin_texts.push((ordinal, data));
                }
                if let Some(width) = p.decoration_width {
                    let text = format!("|SYMBOL_LINEWIDTH={}", width_code(width));
                    let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                    let mut data = Vec::new();
                    block(&mut data, &utf16);
                    pin_lines.push((ordinal, data));
                }
                ordinal += 1;
            }
        }
        for (stream, entries) in [
            ("PinTextData", pin_texts),
            ("PinSymbolLineWidth", pin_lines),
        ] {
            if !entries.is_empty() {
                self.side.push((stream, side_stream(stream, &entries)));
            }
        }
        self.diagnostics.extend(pin_notes(name, rounded, far));
        self.fields(s, name, fonts);
        let map = pin_map(s);
        let mapped = map.iter().any(|(pin, pads)| pads[..] != [*pin]);
        let footprint = s.footprint.as_deref().unwrap_or_default();
        self.skip(loss::MAP_ALONE, usize::from(mapped && footprint.is_empty()));
        self.skip(loss::MAP_SHARED, conflicting_maps(s, &map));
        let footprint = bare(s, footprint);
        let mut others = other_footprints(s, footprint);
        if footprint.is_empty() {
            self.skip(loss::FOOTPRINTS_ALONE, others.len());
            others.clear();
        }
        self.implementations(s, footprint, &others, name, None);
    }

    fn fields(&mut self, s: &SchSymbol, name: &str, fonts: &mut Fonts) {
        let field = |key: &str| s.fields.iter().find(|f| f.name == key);
        let mut place = |r: Record, field: Option<&Field>| {
            let r = r.with("IndexInSheet", -1).with("OwnerPartId", -1);
            match field {
                Some(Field {
                    text, show_name, ..
                }) => {
                    let mut r = placed(r, text, fonts);
                    if !text.visible {
                        r = r.with("IsHidden", "T");
                    }
                    if *show_name {
                        r = r.with("ShowName", "T");
                    }
                    r
                }
                None => r
                    .with("Color", TEXT_COLOR)
                    .with("FontID", 1)
                    .with("IsHidden", "T"),
            }
        };
        let altium = from_altium(s);
        // Without a field of its own each text is shown beside the body.
        let [above, below] = beside_body(s);
        let made = |role: FieldRole, at: Point| Field {
            name: String::new(),
            text: Text::new(String::new(), at),
            role,
            show_name: false,
        };
        let own = [(FieldRole::Reference, above), (FieldRole::Value, below)]
            .map(|(role, at)| (main_field(s, role), made(role, at)));
        let [reference, value] = own.each_ref().map(|(own, made)| Some(own.unwrap_or(made)));
        let written_above = |f: &str| {
            let mut found = own.iter().filter_map(|(own, _)| *own);
            found.any(|own| own.name == f)
        };
        // `*` is Altium's "not set".
        let designator = if s.designator.ends_with(['?', '*']) {
            s.designator.clone()
        } else {
            format!("{}?", s.designator)
        };
        self.text(
            place(Record::new(34), reference)
                .with("Text", designator)
                .with("Name", "Designator")
                .with("ReadOnlyState", 1)
                .with("UniqueID", unique_id(&format!("{name}/Designator"))),
        );
        self.text(
            place(Record::new(41), value)
                .with("Text", &s.value)
                .with("Name", "Comment")
                .with("UniqueID", unique_id(&format!("{name}/Comment"))),
        );
        // A parameter of an Altium symbol can be called `Description` beside its own one.
        let described = s.properties.contains_key(COMPONENT_DESCRIPTION)
            || altium && s.properties.contains_key("description");
        for (key, value) in &s.properties {
            let same_elsewhere = || s.properties.iter().any(|(k, v)| k != key && v == value);
            let known = match key.as_str() {
                // What the Altium reader takes from the component record, and the canonical
                // copies readers make.
                COMPONENT_DESCRIPTION
                | "description"
                | "DESIGNITEMID"
                | "SOURCELIBRARYNAME"
                | "LIBRARYPATH" => true,
                "datasheet" => same_elsewhere(),
                "Description" => !described,
                "Reference" | "Value" | "Footprint" => !altium,
                _ if written_above(key) => true,
                // The ki_ keys are KiCad's own.
                _ => key.starts_with("ki_"),
            };
            // KiCad gives every symbol these, set or not.
            let standard = ["Datasheet", "Description", "Footprint"];
            let unset = || !altium && (field(key).is_none() || standard.contains(&key.as_str()));
            if known || value.is_empty() && unset() {
                continue;
            }
            // Altium has one of each, written above.
            let own = [("Designator", &s.designator), ("Comment", &s.value)];
            if let Some((_, written)) = own.iter().find(|(n, _)| key.eq_ignore_ascii_case(n)) {
                let what = loss::FIELD_RESERVED;
                self.skip(what, usize::from(*written != value));
                continue;
            }
            self.text(
                place(Record::new(41), field(key))
                    .with("Text", value)
                    .with("Name", key)
                    .with("UniqueID", unique_id(&format!("{name}/{key}"))),
            );
        }
        // Fields that no property has.
        let mut seen = HashSet::new();
        for f in s.fields.iter().filter(|f| !f.name.is_empty()) {
            let key = f.name.as_str();
            if !seen.insert(key) {
                self.skip(loss::FIELD_REPEATED, 1);
                continue;
            }
            let known = match key {
                "Reference" | "Value" | "Footprint" | "Datasheet" | "Description" => {
                    !altium
                        && (key != "Datasheet" && key != "Description" || f.text.text.is_empty())
                }
                _ => written_above(key) || key.starts_with("ki_"),
            };
            if known || s.properties.contains_key(key) {
                continue;
            }
            let own = [("Designator", &s.designator), ("Comment", &s.value)];
            if let Some((_, written)) = own.iter().find(|(n, _)| key.eq_ignore_ascii_case(n)) {
                let what = loss::FIELD_RESERVED;
                self.skip(what, usize::from(**written != f.text.text));
                continue;
            }
            self.text(
                place(Record::new(41), field(key))
                    .with("Text", &f.text.text)
                    .with("Name", key)
                    .with("UniqueID", unique_id(&format!("{name}/{key}"))),
            );
        }
        let written = |f: &&Field| f.text.visible || !f.name.is_empty();
        let turned = s.fields.iter().filter(written);
        let turned = turned.filter(|f| between_quarters(f.text.rotation)).count();
        self.skip(loss::TURNED, turned);
    }

    /// The list of models: the footprint and the simulation model, each current for its type, and the
    /// `others` that the footprint can be exchanged for, with the same pads.
    fn implementations(
        &mut self,
        s: &SchSymbol,
        footprint: &str,
        others: &[&str],
        name: &str,
        list: Option<usize>,
    ) {
        let list = list.unwrap_or_else(|| {
            self.text(Record::new(44));
            self.records - 1
        });
        let current = Some(footprint).filter(|f| !f.is_empty());
        for model in current.into_iter().chain(others.iter().copied()) {
            let own = self.records;
            let mut record = Record::new(45)
                .with("OwnerIndex", list)
                .with("IndexInSheet", -1)
                .with("ModelName", model)
                .with("ModelType", "PCBLIB")
                .with("DatafileCount", 1)
                .with("ModelDatafileEntity0", model)
                .with("ModelDatafileKind0", "PCBLib");
            let id = if Some(model) == current {
                record = record.with("IsCurrent", "T");
                format!("{name}/footprint")
            } else {
                format!("{name}/footprint/{model}")
            };
            self.text(record.with("UniqueID", unique_id(&id)));
            let list = self.records;
            self.text(Record::new(46).with("OwnerIndex", own));
            let map = pin_map(s);
            if map.iter().any(|(pin, pads)| pads[..] != [*pin]) {
                for (pin, pads) in &map {
                    self.text(map_row(list, pin, pads));
                }
            }
            self.text(Record::new(48).with("OwnerIndex", own));
        }
        if let Some(m) = &s.simulation {
            self.simulation(m, list, name);
        }
    }

    /// A simulation model: its pin map and the parameters Altium builds the netlist line from.
    /// It names no file, so Altium looks for the model in the project and its libraries.
    fn simulation(&mut self, m: &SimModel, list: usize, symbol: &str) {
        let own = self.records;
        let (prefix, kind, sub_kind) = simulation_kind(&m.kind);
        let name = if m.name.is_empty() { sub_kind } else { &m.name };
        let simulation = format!("{symbol}/simulation");
        self.text(
            Record::new(45)
                .with("OwnerIndex", list)
                .with("IndexInSheet", -1)
                .with("Description", &m.description)
                .with("ModelName", name)
                .with("ModelType", "SIM")
                .with("IsCurrent", "T")
                .with("UniqueID", unique_id(&simulation)),
        );
        let map = self.records;
        self.text(Record::new(46).with("OwnerIndex", own));
        for (i, node) in m.nodes.iter().enumerate() {
            if let Some(pin) = &node.pin {
                self.text(
                    Record::new(47)
                        .with("OwnerIndex", map)
                        .with("DesIntf", pin)
                        .with("DesImpCount", 1)
                        .with("DesImp0", i + 1),
                );
            }
        }
        let parameters = self.records;
        self.text(Record::new(48).with("OwnerIndex", own));
        let (netlist, params) = netlist_line(m);
        let fixed = [
            ("Kind", kind),
            ("SubKind", sub_kind),
            ("Spice Prefix", prefix),
            ("Netlist", netlist.as_str()),
        ];
        for (key, value) in fixed.into_iter().chain(params) {
            self.text(
                Record::new(41)
                    .with("OwnerIndex", parameters)
                    .hidden_parameter(&simulation, key, value),
            );
        }
    }
}

/// The other footprints of a symbol whose own is `current`, each once, by their names in Altium.
pub(super) fn other_footprints<'a>(s: &'a SchSymbol, current: &'a str) -> Vec<&'a str> {
    let mut known = HashSet::from(["", "*", current]);
    let names = s.alternate_footprints.iter();
    let names = names.map(|name| bare(s, name));
    names.filter(|name| known.insert(name.trim())).collect()
}

/// Where the designator and the value of a symbol go that has no place for them: above and below its first part.
fn beside_body(s: &SchSymbol) -> [Point; 2] {
    let mut body = BBox::default();
    for g in &s.graphics {
        body.union(&g.shape.bbox());
    }
    for pin in &s.pins {
        body.include(pin.position);
    }
    if body.is_empty() {
        body.include(Point::ZERO);
    }
    let grid = |v: Coord| (v as f64 / UNIT as f64).round() as Coord * UNIT;
    let x = grid(body.min.x);
    [
        Point::new(x, grid(body.max.y) + 5 * UNIT),
        Point::new(x, grid(body.min.y) - 15 * UNIT),
    ]
}

/// The pads of every pin number of a symbol, a complete map as Altium keeps it. Pins of several
/// parts can share a number; the first one counts.
pub(super) fn pin_map(s: &SchSymbol) -> Vec<(&str, Vec<&str>)> {
    let mut seen = HashSet::new();
    all_pins(s)
        .filter(|p| !p.number.trim().is_empty() && seen.insert(p.number.trim()))
        .map(|p| (p.number.trim(), pads(p)))
        .collect()
}

fn all_pins(s: &SchSymbol) -> impl Iterator<Item = &Pin> {
    s.pins
        .iter()
        .chain(s.other_units.iter().flat_map(|u| &u.pins))
}

/// Custom properties of the instance and its library source have no equivalent among Altium fields.
pub(super) fn custom_properties(s: &SchSymbol) -> usize {
    std::iter::once(s.custom.as_deref())
        .chain(all_pins(s).map(|p| p.custom.as_deref()))
        .flatten()
        .map(|c| c.own.len() + c.library.len())
        .sum()
}

/// The pads of every pin.
pub(super) fn pads_of_pins(s: &SchSymbol) -> impl Iterator<Item = (&str, Vec<&str>)> {
    all_pins(s).map(|p| (p.number.trim(), pads(p)))
}

/// `p` as the reader gives a pin that was written so, for comparing: without the looks that a
/// report covers, and with its pads when they are `mapped`.
pub(super) fn as_read(p: &Pin, mapped: bool) -> Pin {
    let direction = (p.direction / 90.0).round().rem_euclid(4.0) * 90.0;
    let pad_numbers = if mapped && pads(p)[..] != [p.number.trim()] {
        pads(p).into_iter().map(str::to_owned).collect()
    } else {
        Vec::new()
    };
    Pin {
        direction,
        pad_numbers,
        electrical: match p.electrical {
            PinElectrical::PowerOut => PinElectrical::PowerIn,
            e => e,
        },
        decoration: match p.decoration {
            PinDecoration::FallingEdgeClock => PinDecoration::InvertedClock,
            d => d,
        },
        color: Some(
            p.color
                .map_or(Color::rgb(0, 0, 0), |c| Color::rgb(c.r, c.g, c.b)),
        ),
        name_offset: 0,
        name_size: 0,
        number_size: 0,
        decoration_width: None,
        stack: None,
        custom: None,
        ..p.clone()
    }
}

/// The pads a pin goes to, by its own number when it names none.
fn pads(p: &Pin) -> Vec<&str> {
    let pads = p.pad_numbers.iter().map(|n| n.trim());
    let pads: Vec<&str> = pads.filter(|n| !n.is_empty()).collect();
    if pads.is_empty() {
        vec![p.number.trim()]
    } else {
        pads
    }
}

/// How many pins go to other pads than the map says for their number.
pub(super) fn conflicting_maps(s: &SchSymbol, map: &[(&str, Vec<&str>)]) -> usize {
    let map: HashMap<&str, &Vec<&str>> = map.iter().map(|(n, pads)| (*n, pads)).collect();
    let pins = all_pins(s);
    pins.filter(|p| map.get(p.number.trim()).is_some_and(|m| **m != pads(p)))
        .count()
}

/// The record that sends a pin to `pads`, in the map that is record `owner`.
pub(super) fn map_row(owner: usize, pin: &str, pads: &[&str]) -> Record {
    let r = Record::new(47)
        .with("OwnerIndex", owner)
        .with("DesIntf", pin)
        .with("DesImpCount", pads.len());
    let pads = pads.iter().enumerate();
    pads.fold(r, |r, (i, pad)| r.with(&format!("DesImp{i}"), pad))
}

/// The parameter that names the net of a hidden pin, which is record `pin` of `symbol`.
pub(super) fn hidden_net(symbol: &str, pin: usize, net: &str) -> Record {
    parameter(&format!("{symbol}/{pin}"), "HiddenNetName", net).with("OwnerIndex", pin)
}

/// The keys of Altium's component kind, and the one that says whether `s` is on the board and
/// in the bill of materials. Kinds that old versions do not know have a newer key.
pub(super) fn component_kind(s: &SchSymbol) -> [(&'static str, Option<u8>); 3] {
    let (old, new) = match (s.exclude_from_bom, s.exclude_from_board) {
        (false, false) => (None, None),
        (false, true) => (Some(1), None),
        (true, true) => (Some(2), None),
        (true, false) => (None, Some(5)),
    };
    [
        ("ComponentKind", old),
        ("ComponentKindVersion2", new),
        ("ComponentKindVersion3", None),
    ]
}

/// The fonts and the name margin of a pin that are not Altium's own, as an entry of the
/// `PinTextData` stream: for the name and then the number, a flag byte, the margin (1/100 000
/// unit) with bit 0, and the font with four bytes of colour with bit 4.
pub(super) fn pin_text(p: &Pin, altium: bool, fonts: &mut Fonts) -> Option<Vec<u8>> {
    // In other tools zero means a name outside the body, which Altium does not have.
    let margin =
        (p.name_offset != NAME_MARGIN && (altium || p.name_offset != 0)).then_some(p.name_offset);
    let mut out = Vec::new();
    for (size, margin) in [(p.name_size, margin), (p.number_size, None)] {
        let font = Some(fonts.of(None, size, false, false)).filter(|&f| f != 1);
        out.push(u8::from(margin.is_some()) | if font.is_some() { 0x10 } else { 0 });
        if let Some(nm) = margin {
            let v = (nm as f64 * 100_000.0 / UNIT as f64).round();
            puti(&mut out, v as i32);
        }
        if let Some(font) = font {
            out.extend_from_slice(&u16::try_from(font).unwrap_or(1).to_le_bytes());
            out.extend_from_slice(&[0; 4]);
        }
    }
    (out != [0, 0]).then_some(out)
}

/// A stream beside a symbol's records: a header, and for a pin's ordinal its data, inflated.
fn side_stream(name: &str, entries: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let header = Record::default()
        .with("HEADER", name)
        .with("Weight", entries.len());
    block(&mut out, &[&header.0[..], b"\0"].concat());
    for (ordinal, data) in entries {
        let mut entry = vec![0xD0];
        entry.extend(super::pascal(&ordinal.to_string()));
        block(
            &mut entry,
            &miniz_oxide::deflate::compress_to_vec_zlib(data, 6),
        );
        super::put32(&mut out, entry.len() as u32 | 1 << 24);
        out.extend(entry);
    }
    out
}

/// A new hidden parameter of `symbol`.
pub(super) fn parameter(symbol: &str, key: &str, value: &str) -> Record {
    Record::new(41).hidden_parameter(symbol, key, value)
}

/// The template of the netlist line of a model, and the parameters that it takes.
pub(crate) fn netlist_line(m: &SimModel) -> (String, Vec<(&str, &str)>) {
    let (prefix, ..) = simulation_kind(&m.kind);
    let mut netlist = "@DESIGNATOR".to_owned();
    for i in 1..=m.nodes.len() {
        let _ = write!(netlist, " %{i}");
    }
    // A plain element's first parameter is its value; it has no model to name.
    let mut params: Vec<(&str, &str)> = m
        .params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if m.name.is_empty() {
        if let Some(first) = params.first_mut() {
            first.0 = "Value";
            netlist.push_str(" @VALUE");
        }
    } else {
        netlist.push_str(" @MODEL");
    }
    let named = &params[usize::from(m.name.is_empty() && !params.is_empty())..];
    // `?P|…|` stands for its text when P is set. Altium keeps the bars as broken bars, since
    // a bar ends a field.
    if prefix == "X" && !named.is_empty() {
        netlist.push_str(" #|PARAMS:|");
    }
    for (k, _) in named {
        let _ = write!(netlist, " ?{k}|{k}=@{k}|");
    }
    (netlist, params)
}

/// Altium's SPICE prefix, model kind and sub-kind of a model type.
pub(crate) fn simulation_kind(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind.to_ascii_uppercase().as_str() {
        "D" => ("D", "General", "Diode"),
        "R" | "RES" => ("R", "General", "Resistor"),
        "C" | "CAP" => ("C", "General", "Capacitor"),
        "L" | "IND" => ("L", "General", "Inductor"),
        "NPN" | "PNP" => ("Q", "Transistor", "BJT"),
        "NJF" | "PJF" => ("J", "Transistor", "JFET"),
        "NMOS" | "PMOS" | "VDMOS" => ("M", "Transistor", "MOSFET"),
        "NMF" | "PMF" | "NHFET" | "PHFET" => ("Z", "Transistor", "MESFET"),
        "SW" | "VSWITCH" => ("S", "Switch", "Voltage Controlled Switch"),
        _ => ("X", "General", "Spice Subcircuit"),
    }
}

/// Altium's nine text anchors, from the bottom left row by row.
fn justification(s: &TextStyle) -> u8 {
    let h = match s.h_align {
        HAlign::Left => 0,
        HAlign::Center => 1,
        HAlign::Right => 2,
    };
    let v = match s.v_align {
        VAlign::Bottom => 0,
        VAlign::Middle => 1,
        VAlign::Top => 2,
    };
    h + 3 * v
}

/// Whether an angle is none of the four Altium has for texts and pins.
pub(super) fn between_quarters(degrees: f64) -> bool {
    let past = degrees.rem_euclid(90.0);
    past.is_nan() || past.min(90.0 - past) > 1e-6
}

/// Adds the place and look of a text.
fn placed(r: Record, t: &Text, fonts: &mut Fonts) -> Record {
    let r = r.point("Location", t.position);
    let r = match justification(&t.style) {
        0 => r,
        j => r.with("Justification", j),
    };
    let r = match (t.rotation.rem_euclid(360.0) / 90.0).round() as u8 % 4 {
        0 => r,
        quarter => r.with("Orientation", quarter),
    };
    let s = &t.style;
    let font = fonts.of(s.font.as_deref(), s.height, s.bold, s.italic);
    r.with("Color", s.color.map_or(TEXT_COLOR, color))
        .with("FontID", font)
}

pub(super) fn color(c: Color) -> u32 {
    u32::from(c.b) << 16 | u32::from(c.g) << 8 | u32::from(c.r)
}

/// The opacity of a fill Altium calls transparent.
const HALF: u8 = 128;

/// Altium's line widths: smallest (2 mil), small, medium and large (10, 30 and 50 mil).
fn width_code(width: Coord) -> u8 {
    match width {
        w if w < 152_400 => 0,
        w if w <= 381_000 => 1,
        w if w <= 762_000 => 2,
        _ => 3,
    }
}

fn closed(points: &[Point]) -> bool {
    points.len() > 3 && points.first() == points.last()
}

/// Counts what the record of `g` cannot hold.
pub(super) fn lost(g: &SchGraphic, mut skip: impl FnMut(Loss, usize)) {
    if let Shape::Polygon(p) = &g.shape {
        skip(loss::POLYGON_HOLES, p.holes.len());
    }
    if let Shape::Arc {
        start_angle, sweep, ..
    } = g.shape
    {
        let lost = !start_angle.is_finite() || !sweep.is_finite();
        skip(loss::ARC_ANGLE, usize::from(lost));
    }
    let filled = !matches!(g.fill, Fill::None);
    let open = match &g.shape {
        Shape::Line { .. } | Shape::Arc { .. } | Shape::Bezier { .. } => true,
        Shape::Polyline { points } => !closed(points),
        _ => false,
    };
    skip(loss::OPEN_FILL, usize::from(filled && open));
    let straight = match &g.shape {
        Shape::Line { .. } | Shape::Bezier { .. } => true,
        Shape::Polyline { points } => !(filled && closed(points)),
        Shape::Rect { corner_radius, .. } => *corner_radius <= 0,
        _ => false,
    };
    let dashed = g.stroke.dash != Dash::Solid && !g.stroke.is_none();
    skip(loss::CURVE_DASH, usize::from(dashed && !straight));
    skip(loss::LINE_ENDINGS, usize::from(g.stroke.has_endings()));
    if let Fill::Color(c) = g.fill {
        let kept = matches!(c.a, 0 | HALF | 255);
        skip(loss::OPACITY, usize::from(!kept));
    }
}

/// The record of one body graphic, without its place in the symbol. `None` for one that shows
/// nothing: without outline and fill, or with an angle that is not a number.
pub(super) fn graphic(g: &SchGraphic) -> Option<Record> {
    let mut line = g.stroke.color.map_or(BODY_LINE, color);
    if g.stroke.is_none() {
        // Altium draws every outline. One in the colour of the fill does not show.
        let open = match &g.shape {
            Shape::Line { .. } | Shape::Arc { .. } | Shape::Bezier { .. } => true,
            Shape::Polyline { points } => !closed(points),
            _ => false,
        };
        match g.fill {
            Fill::Background if !open => line = BODY_FILL,
            Fill::Color(c) if !open && c.a >= HALF / 2 => line = color(c),
            Fill::Outline if !open => {}
            _ => return None,
        }
    }
    let style = |r: Record| {
        let r = match width_code(g.stroke.width) {
            0 => r,
            code => r.with("LineWidth", code),
        };
        r.with("Color", line)
    };
    // The newer key also knows dash and dot.
    let dashed = |r: Record| match g.stroke.dash {
        Dash::Solid => r,
        Dash::Dash => r.with("LineStyle", 1).with("LineStyleExt", 1),
        Dash::Dot => r.with("LineStyle", 2).with("LineStyleExt", 2),
        Dash::DashDot | Dash::DashDotDot => r.with("LineStyleExt", 3),
    };
    let area = |r: Record| match g.fill {
        Fill::None => style(r),
        Fill::Background => style(r).with("AreaColor", BODY_FILL).with("IsSolid", "T"),
        Fill::Outline => style(r).with("AreaColor", line).with("IsSolid", "T"),
        Fill::Color(c) if c.a < HALF / 2 => style(r),
        Fill::Color(c) => {
            let r = style(r).with("AreaColor", color(c)).with("IsSolid", "T");
            if c.a < HALF + HALF / 2 {
                r.with("Transparent", "T")
            } else {
                r
            }
        }
    };
    let polyline = |points: &[Point]| dashed(style(Record::new(6))).points(points);
    let arc = |center: Point, radius: Coord, from: f64, to: f64| {
        style(Record::new(12))
            .point("Location", center)
            .length("Radius", radius)
            .with("StartAngle", format!("{from:.3}"))
            .with("EndAngle", format!("{to:.3}"))
    };
    let straight = |start: Point, end: Point| {
        dashed(style(Record::new(13)))
            .point("Location", start)
            .point("Corner", end)
    };
    Some(match &g.shape {
        Shape::Line { start, end } => straight(*start, *end),
        Shape::Polyline { points } => {
            if closed(points) && !matches!(g.fill, Fill::None) {
                area(Record::new(7)).points(&points[..points.len() - 1])
            } else {
                polyline(points)
            }
        }
        Shape::Polygon(p) => {
            let points = p.outline.flatten(1_000.0);
            area(Record::new(7)).points(&points)
        }
        Shape::Rect {
            min,
            max,
            corner_radius,
        } => {
            let r = if *corner_radius > 0 {
                area(Record::new(10))
                    .length("CornerXRadius", *corner_radius)
                    .length("CornerYRadius", *corner_radius)
            } else {
                dashed(area(Record::new(14)))
            };
            r.point("Location", *min).point("Corner", *max)
        }
        Shape::Circle { center, radius } => {
            if matches!(g.fill, Fill::None) {
                arc(*center, *radius, 0.0, 360.0)
            } else {
                area(Record::new(8))
                    .point("Location", *center)
                    .length("Radius", *radius)
                    .length("SecondaryRadius", *radius)
            }
        }
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            // The record holds thousandths of a degree.
            match turn(*start_angle, *sweep, |a| (a * 1000.0).round() / 1000.0)? {
                Turn::Part(from, to) => arc(*center, *radius, from, to),
                Turn::Full => arc(*center, *radius, 0.0, 360.0),
                Turn::Point => {
                    let at = arc_start(*center, *radius, *start_angle);
                    straight(at, at)
                }
            }
        }
        Shape::Ellipse {
            center,
            radius_x,
            radius_y,
            rotation,
        } => {
            if rotation.rem_euclid(180.0) == 0.0 {
                area(Record::new(8))
                    .point("Location", *center)
                    .length("Radius", *radius_x)
                    .length("SecondaryRadius", *radius_y)
            } else {
                let points: Vec<Point> = (0..36)
                    .map(|i| {
                        let (s, c) = f64::from(i * 10).to_radians().sin_cos();
                        let p = Point::from_f64(*radius_x as f64 * c, *radius_y as f64 * s);
                        p.rotated(Point::ZERO, *rotation) + *center
                    })
                    .collect();
                area(Record::new(7)).points(&points)
            }
        }
        Shape::Bezier { points } => polyline(&bezier_points(points)),
    })
}

/// Whether Altium has no electrical type like the pin's.
pub(super) fn foreign_type(p: &Pin) -> bool {
    use PinElectrical::{Free, NoConnect, Unspecified};
    matches!(p.electrical, Unspecified | NoConnect | Free)
}

/// A binary pin record, and what it holds exactly.
pub(super) struct PinBytes {
    pub bytes: Vec<u8>,
    /// Its place and length are whole steps of 10 mil.
    pub on_grid: bool,
    /// Its place is within Altium's 16-bit numbers.
    pub in_reach: bool,
    /// The record can spell its name and number.
    pub spelled: bool,
}

pub(super) fn pin(p: &Pin, unit: u32, joined: bool) -> PinBytes {
    let outward = (p.direction + 180.0).rem_euclid(360.0);
    let quarter = (outward / 90.0).round() as u8 % 4;
    let on_grid = p.position.x % UNIT == 0 && p.position.y % UNIT == 0 && p.length % UNIT == 0;
    let grid = |v: Coord| (v as f64 / UNIT as f64).round() as i64;
    let length = grid(p.length).max(0);
    // Altium places a pin by its end at the body.
    let (dx, dy) = [(1, 0), (0, 1), (-1, 0), (0, -1)][usize::from(quarter)];
    let x = grid(p.position.x) - dx * length;
    let y = grid(p.position.y) - dy * length;
    // The record holds 16-bit numbers; a pin past the sheet's reach stops at the edge.
    let place = [length, x, y].map(|v| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
    let in_reach = place.map(i64::from) == [length, x, y];
    let mut spelled = true;
    let (inner_edge, outer_edge, outer) = match p.decoration {
        PinDecoration::Line => (0, 0, 0),
        PinDecoration::Inverted => (0, 1, 0),
        PinDecoration::Clock => (3, 0, 0),
        PinDecoration::InvertedClock | PinDecoration::FallingEdgeClock => (3, 1, 0),
        PinDecoration::InputLow => (0, 4, 0),
        PinDecoration::ClockLow => (3, 4, 0),
        PinDecoration::OutputLow => (0, 17, 0),
        PinDecoration::NonLogic => (0, 0, 6),
    };
    let electrical = match p.electrical {
        PinElectrical::Input => 0,
        PinElectrical::Bidirectional => 1,
        PinElectrical::Output => 2,
        PinElectrical::OpenCollector => 3,
        PinElectrical::TriState => 5,
        PinElectrical::OpenEmitter => 6,
        PinElectrical::PowerIn | PinElectrical::PowerOut => 7,
        _ => 4,
    };
    let mut flags = quarter | 0x20;
    if !joined {
        flags |= if p.hidden { 0x04 } else { 0 }
            | if p.show_name { 0x08 } else { 0 }
            | if p.show_number { 0x10 } else { 0 };
    }
    let mut out = Vec::new();
    puti(&mut out, 2);
    out.push(0);
    out.extend_from_slice(&(unit as u16).to_le_bytes());
    out.extend_from_slice(&[0, inner_edge, outer_edge, 0, outer]);
    spelled &= super::fits(&p.description);
    out.extend(super::pascal(&p.description));
    // Altium always sets the first byte.
    out.extend_from_slice(&[1, electrical, flags]);
    for v in place {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&p.color.map_or(0, color).to_le_bytes());
    let name = overbar(&p.name);
    for text in [name.as_str(), &p.number] {
        let mut bytes = to_windows_1252(text);
        spelled &= super::fits(text);
        bytes.truncate(255);
        out.push(bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
    // An empty swap id for the part and pin.
    out.extend_from_slice(b"\0\x03|&|\0");
    PinBytes {
        bytes: out,
        on_grid,
        in_reach,
        spelled,
    }
}

/// Writes a library of `symbols`, each as [`crate::sch::read_schlib`] reads it: at the origin,
/// showing its first unit, the others in `other_units`. The library knows symbols by name, so
/// a symbol named like an earlier one gets a `~1` suffix, which is reported.
///
/// # Examples
///
/// ```
/// use altium_tools::write::{SymbolLibraryOptions, schlib};
///
/// let bytes = std::fs::read("tests/samples/simple.SchLib")?;
/// let library = altium_tools::read_schlib("simple.SchLib", &bytes)?;
/// let written = schlib(&library.symbols, &SymbolLibraryOptions::default());
/// let copy = altium_tools::read_schlib("copy.SchLib", &written.bytes)?;
/// assert_eq!(copy.symbols.len(), library.symbols.len());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn schlib(symbols: &[SchSymbol], options: &SymbolLibraryOptions) -> Written {
    let (file, diagnostics) = schlib_file(symbols, options);
    Written {
        bytes: file.finish(),
        diagnostics,
    }
}

/// [`schlib`] before the file is laid out.
pub(super) fn schlib_file(
    symbols: &[SchSymbol],
    options: &SymbolLibraryOptions,
) -> (Writer, Vec<Diagnostic>) {
    let mut cf = Writer::new();
    let mut diagnostics = Vec::new();
    let mut taken = StorageNames::new(super::SCHLIB_ENTRIES);
    let mut keys = Vec::new();
    let mut list = Record::default().with("CompCount", symbols.len());
    // Altium counts the header too.
    let mut weight = 1;
    let names = symbols.iter().map(|s| clean(symbol_name(s))).collect();
    let names = super::unique_names(names, "symbol", &mut diagnostics);
    let mut fonts = Fonts::read(&Props::default());
    for (i, (s, name)) in symbols.iter().zip(names).enumerate() {
        let storage = taken.give(&name);
        let c = Component::new(s, &name, &mut fonts);
        weight += c.records;
        list = Entry::of(s, &name).listed(list, i);
        diagnostics.extend(c.diagnostics);
        cf.add_stream(&format!("{storage}/Data"), c.data);
        for (stream, data) in c.side {
            cf.add_stream(&format!("{storage}/{stream}"), data);
        }
        if storage != name {
            keys.push((name, storage));
        }
    }
    let id = if options.unique_id.is_empty() {
        unique_id(&cf.root_names().collect::<Vec<_>>().join("/"))
    } else {
        options.unique_id.clone()
    };
    let header = Record::default()
        .with(
            "HEADER",
            "Protel for Windows - Schematic Library Editor Binary File Version 5.0",
        )
        .with("Weight", weight)
        .with("UniqueID", id)
        .with("MinorVersion", 9);
    let mut header = fonts.write(header).0;
    header.extend_from_slice(HEADER.as_bytes());
    header.extend_from_slice(&list.0);
    header.push(0);
    let mut file_header = Vec::new();
    block(&mut file_header, &header);
    cf.add_stream("FileHeader", file_header);
    let mut storage = Vec::new();
    block(&mut storage, b"|HEADER=Icon storage\0");
    cf.add_stream("Storage", storage);
    if !keys.is_empty() {
        cf.add_stream("SectionKeys", section_keys(&keys));
    }
    (cf, diagnostics)
}

/// What a library's header lists of a symbol.
pub(super) struct Entry<'a> {
    pub(super) name: &'a str,
    pub(super) description: &'a str,
    pub(super) parts: u32,
}

impl<'a> Entry<'a> {
    pub(super) fn of(s: &'a SchSymbol, name: &'a str) -> Self {
        let parts = s.other_units.iter().map(|u| u.unit).max().unwrap_or(1);
        Self {
            name,
            description: description(s),
            parts: parts.max(s.unit),
        }
    }

    /// Adds it to a header's component list as number `i`.
    fn listed(&self, r: Record, i: usize) -> Record {
        let r = r.with(&format!("LibRef{i}"), self.name);
        let r = match self.description {
            "" => r,
            d => r.with(&format!("CompDescr{i}"), d),
        };
        r.with(&format!("PartCount{i}"), self.parts + 1)
    }
}

/// The `SectionKeys` stream: storage names of symbols whose own name cannot be one.
pub(super) fn section_keys(keys: &[(String, String)]) -> Vec<u8> {
    let mut r = Record::default().with("KeyCount", keys.len());
    for (i, (name, storage)) in keys.iter().enumerate() {
        r = r
            .with(&format!("LibRef{i}"), name)
            .with(&format!("SectionKey{i}"), storage);
    }
    r.0.push(0);
    let mut out = Vec::new();
    block(&mut out, &r.0);
    out
}

/// The library header `old` with `entry` added to its component list, or in the
/// place of the entry called `old_name`. `records` is how many records the library gained, and
/// `fonts` its fonts with the new ones.
pub(super) fn updated_header(
    old: &[u8],
    entry: &Entry<'_>,
    old_name: &str,
    records: i64,
    fonts: Option<&Fonts>,
) -> Option<Vec<u8>> {
    let name = entry.name;
    let len = u32::from_le_bytes(old.get(..4)?.try_into().ok()?) as usize;
    let text = old.get(4..4 + len)?;
    let rest = &old[4 + len..];
    // The record ends at its first NUL. What a file has behind it must not come into force.
    let text = text.split(|&b| b == 0).next().unwrap_or_default();
    let props: Vec<_> = raw_fields(text)
        .map(|(field, extra)| {
            let at = field.iter().position(|&b| b == b'=').unwrap_or(field.len());
            (&field[..at], &field[at..], extra)
        })
        .collect();
    let number = |key: &str| {
        let (_, value, _) = props
            .iter()
            .find(|(k, ..)| k.eq_ignore_ascii_case(key.as_bytes()))?;
        std::str::from_utf8(value.strip_prefix(b"=")?)
            .ok()?
            .trim()
            .parse::<i64>()
            .ok()
    };
    let count = usize::try_from(number("CompCount").unwrap_or(0)).ok()?;
    count.checked_add(1)?;
    // The names of a large library take long to parse. One of plain letters stands in its field as it is.
    let is_listed = !old_name.is_ascii()
        || props.iter().any(|(_, value, _)| {
            let value = value.strip_prefix(b"=").unwrap_or(value);
            value.eq_ignore_ascii_case(old_name.as_bytes())
        });
    let place = is_listed.then(|| {
        let parsed = Props::parse(text);
        // The count comes from the file; the record cannot list more than its keys.
        let listed = |i: &usize| parsed.str(&format!("LIBREF{i}"));
        let mut places = 0..count.min(parsed.len());
        // Names that differ only in case can stand side by side.
        let exact = places.clone().find(|i| listed(i) == old_name);
        exact.or_else(|| places.find(|i| same_name(listed(i), old_name)))
    });
    let place = place.flatten().unwrap_or(count);
    // The keys rewritten below, in both spellings.
    let mut dropped = vec!["CompCount".to_owned(), "Weight".to_owned()];
    for key in ["LibRef", "CompDescr", "PartCount"] {
        dropped.push(format!("{key}{place}"));
        dropped.push(format!("%UTF8%{key}{place}"));
    }
    let fonts = fonts.filter(|f| f.fonts.len() > f.before);
    if fonts.is_some() {
        dropped.push("FontIdCount".to_owned());
    }
    let mut out = Record::default();
    for &(key, value, extra) in &props {
        if key.eq_ignore_ascii_case(b"Weight") {
            let weight = number("Weight").unwrap_or(0).saturating_add(records);
            out = out.with("Weight", weight.max(0));
        } else if key.eq_ignore_ascii_case(b"CompCount") {
            out = out.with("CompCount", count.max(place + 1));
        } else if !dropped
            .iter()
            .any(|d| key.eq_ignore_ascii_case(d.as_bytes()))
        {
            out.0.push(b'|');
            out.0.extend_from_slice(key);
            out.0.extend_from_slice(value);
            out.0.extend(std::iter::repeat_n(b'|', extra));
        }
    }
    if number("CompCount").is_none() {
        out = out.with("CompCount", count.max(place + 1));
    }
    if let Some(fonts) = fonts {
        out = fonts.write(out);
    }
    out = entry.listed(out, place);
    out.0.push(0);
    let mut bytes = Vec::new();
    block(&mut bytes, &out.0);
    if rest.is_empty() {
        return Some(bytes);
    }
    // Some versions repeat the names after the text: a count and one block each.
    let listed = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
    if place < count && name == old_name {
        bytes.extend_from_slice(rest);
    } else if place < count {
        put_names(&mut bytes, &rest[4..], (count, place), old_name, Some(name));
    } else {
        super::put32(&mut bytes, listed.checked_add(1)?);
        bytes.extend_from_slice(&rest[4..]);
        block(&mut bytes, &super::pascal(name));
    }
    Some(bytes)
}

/// Writes the names after a header's text, with `new` in place of the entry of the symbol
/// `old`, or without it. The text lists it at `place` of `count`.
fn put_names(
    out: &mut Vec<u8>,
    names: &[u8],
    (count, place): (usize, usize),
    old: &str,
    new: Option<&str>,
) {
    let names: Vec<_> = super::update::blocks(names).collect();
    // The list spells names in Windows-1252, up to 255 bytes.
    let old = super::pascal(old);
    let at = if names.len() == count && names.get(place).is_some_and(|n| **n == old[..]) {
        Some(place)
    } else {
        names.iter().position(|n| **n == old[..])
    };
    let mut list = Vec::new();
    let mut count = 0;
    let new = new.map(super::pascal);
    for (i, name) in names.into_iter().enumerate() {
        let name = if Some(i) == at {
            new.as_deref()
        } else {
            Some(name)
        };
        if let Some(name) = name {
            block(&mut list, name);
            count += 1;
        }
    }
    super::put32(out, count);
    out.extend_from_slice(&list);
}

/// The library header `old` without the symbol called `name`, which had `records` records.
pub(super) fn shorter_header(old: &[u8], name: &str, records: i64) -> Option<Vec<u8>> {
    let len = u32::from_le_bytes(old.get(..4)?.try_into().ok()?) as usize;
    let text = old.get(4..4 + len)?;
    let rest = &old[4 + len..];
    // As in `updated_header`.
    let text = text.split(|&b| b == 0).next().unwrap_or_default();
    let parsed = Props::parse(text);
    let count = usize::try_from(parsed.int("COMPCOUNT")?).ok()?;
    let place = (0..count.min(parsed.len())).find(|i| parsed.str(&format!("LIBREF{i}")) == name)?;
    let mut out = Record::default();
    for (field, extra) in raw_fields(text) {
        let at = field.iter().position(|&b| b == b'=').unwrap_or(field.len());
        let (key, value) = field.split_at(at);
        // The numbered keys of the symbols after it move down.
        let digits = key.iter().rev().take_while(|b| b.is_ascii_digit()).count();
        let (stem, number) = key.split_at(key.len() - digits);
        let bare = stem.strip_prefix(b"%UTF8%").unwrap_or(stem);
        let listed = [&b"LibRef"[..], b"CompDescr", b"PartCount"]
            .iter()
            .any(|k| bare.eq_ignore_ascii_case(k));
        let number: Option<usize> = std::str::from_utf8(number)
            .ok()
            .and_then(|n| n.parse().ok());
        if key.eq_ignore_ascii_case(b"Weight") {
            let weight = parsed.int("WEIGHT").unwrap_or(0).saturating_sub(records);
            out = out.with("Weight", weight.max(0));
            continue;
        }
        if key.eq_ignore_ascii_case(b"CompCount") {
            out = out.with("CompCount", count - 1);
            continue;
        }
        out.0.push(b'|');
        match number.filter(|_| listed) {
            Some(n) if n == place => {
                out.0.pop();
                continue;
            }
            Some(n) if n > place => {
                out.0.extend_from_slice(stem);
                out.0.extend_from_slice((n - 1).to_string().as_bytes());
            }
            _ => out.0.extend_from_slice(key),
        }
        out.0.extend_from_slice(value);
        out.0.extend(std::iter::repeat_n(b'|', extra));
    }
    out.0.push(0);
    let mut bytes = Vec::new();
    block(&mut bytes, &out.0);
    if let Some(names) = rest.get(4..) {
        put_names(&mut bytes, names, (count, place), name, None);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overbars_use_altium_backslashes() {
        assert_eq!(overbar("~{RST}"), "R\\S\\T\\");
        assert_eq!(overbar("EN/~{FLT}_1"), "EN/F\\L\\T\\_1");
        assert_eq!(overbar("A~{B"), "AB\\");
    }

    #[test]
    fn unique_ids_are_eight_letters() {
        let a = unique_id("a");
        assert_eq!(a.len(), 8);
        assert!(a.bytes().all(|b| b.is_ascii_uppercase()), "{a}");
        assert_ne!(a, unique_id("b"));
    }
}
