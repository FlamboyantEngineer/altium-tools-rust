//! Gives a board another layer stack.
//!
//! Altium keeps the stack several times: rows for the present version, a cache with a row for every layer that can be, rows for
//! versions 8 and up, a chain of copper layers for the oldest ones, and the document of the Layer Stack Manager. All of
//! them that a file has are changed alike.

use ecad_model::geometry::{Color, Coord};
use ecad_model::layer::{Layer, StackEntry, StackMaterial};
use ecad_model::stackup::{
    DielectricKind, FinishSupport, LayerField, Lost, StackLayer, Stackup, StackupSupport,
    SurfaceFinish,
};
use ecad_model::{Board, Diagnostic};

use super::{Edit, EditError, damaged, open, read, split_properties, unsupported};
use crate::pcb::StackPlace;
use crate::pcb::stack_document::{
    self, CORE_TYPE, Document, DocumentLayer, FINISH, PREPREG_TYPE, plain_id,
};
use crate::props::{Props, parse_length, to_windows_1252, upper_latin1, windows_1252};
use crate::write::{guid, mil};

/// A board file with another layer stack.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StackupChanged {
    /// The bytes of the file.
    pub bytes: Vec<u8>,
    /// The stack as the file reads now.
    pub stack: Stackup,
    /// The figures of materials that were given and are not in the file.
    pub lost: Vec<Lost>,
    /// What the file has no place for, and what to do in Altium Designer.
    pub diagnostics: Vec<Diagnostic>,
}

const NOT_WRITTEN: &str = "altium.pcb.stackup-not-written";

/// The document adds the same material properties to each kind of layer.
macro_rules! with_material {
    ($($field:ident),*) => {
        &[
            LayerField::Name,
            LayerField::Thickness,
            LayerField::Substance,
            $(LayerField::$field,)*
            LayerField::Manufacturer,
            LayerField::Description,
            LayerField::Construction,
            LayerField::Process,
            LayerField::ResinPercent,
            LayerField::FrequencyHz,
            LayerField::GlassTransitionC,
        ]
    }
}

const DIELECTRIC_ROW: &[LayerField] = &[
    LayerField::Name,
    LayerField::Thickness,
    LayerField::Substance,
    LayerField::DielectricConstant,
    LayerField::LossTangent,
    LayerField::Kind,
];
/// Coatings do not distinguish core from prepreg.
const COATING_ROW: &[LayerField] = DIELECTRIC_ROW.split_last().expect("ends in Kind").1;

/// What a `.PcbDoc` file of a current Altium Designer stores of a stack. [`change_stackup`] writes nothing else. Files that
/// were last saved by an old one store less: see [`stackup_support`].
pub const STACKUP: StackupSupport = StackupSupport {
    most_copper: 32,
    movable: &[StackMaterial::Copper, StackMaterial::Dielectric],
    copper: with_material!(),
    dielectric: with_material!(DielectricConstant, LossTangent, Kind),
    mask: with_material!(DielectricConstant, LossTangent),
    print: COATING_ROW,
    finish: FinishSupport::Sides,
    hole_plating: true,
    other_plating: false,
    build: false,
};

/// What the `.PcbDoc` file in `bytes` can store of a stack: [`STACKUP`], or less when it has no document of the Layer
/// Stack Manager.
///
/// # Errors
/// When the file cannot be read or its board is damaged.
pub fn stackup_support(bytes: &[u8]) -> Result<StackupSupport, EditError> {
    let cf = open(bytes)?;
    let data = cf.stream("/Board6/Data").unwrap_or_default();
    let records = split_properties(&data).ok_or_else(|| damaged("Board6"))?;
    let (_, record) = records.first().ok_or_else(|| damaged("Board6"))?;
    let mut properties = Props::parse(record);
    crate::pcb::prefer_unicode(&mut properties);
    if properties.has(stack_document::KEY) {
        return Ok(STACKUP);
    }
    Ok(StackupSupport {
        copper: &[LayerField::Name, LayerField::Thickness],
        dielectric: DIELECTRIC_ROW,
        mask: COATING_ROW,
        finish: FinishSupport::Nothing,
        hole_plating: false,
        ..STACKUP
    })
}

/// The bottom layer in the chain of the oldest files.
const BOTTOM: usize = 32;
const SIGNAL: i64 = 0x0100_0000;
const DIELECTRIC: i64 = 0x0104_0000;

/// The fields of a property record in their order. What is not set keeps its bytes.
struct Fields {
    parts: Vec<Field>,
    /// The NUL at the end, when there is one, and what follows.
    tail: Vec<u8>,
}

#[derive(Clone)]
struct Field {
    /// In upper case, with `%UTF8%` when the file has that.
    key: String,
    bytes: Vec<u8>,
}

impl Field {
    fn new(bytes: &[u8]) -> Self {
        let end = bytes.iter().position(|b| *b == b'=').unwrap_or(0);
        let key = upper_latin1(&bytes[..end]);
        Self {
            key,
            bytes: bytes.to_vec(),
        }
    }

    fn made(key: &str, value: &str) -> Self {
        let mut bytes = key.as_bytes().to_vec();
        bytes.push(b'=');
        bytes.extend(to_windows_1252(value));
        Self {
            key: key.to_ascii_uppercase(),
            bytes,
        }
    }

    fn value(&self) -> String {
        let start = self.bytes.iter().position(|b| *b == b'=');
        windows_1252(start.map_or(&[], |s| &self.bytes[s + 1..]))
    }

    /// Both the UTF-8 and the numbered Unicode spelling belong to the same field.
    fn plain_key(&self) -> &str {
        let key = self.key.strip_prefix("%UTF8%").unwrap_or(&self.key);
        key.strip_prefix("UNICODE__").unwrap_or(key)
    }

    /// Takes the line end off. The board's record has lines, each with a `RECORD=Board` of its own, and what ends one is
    /// at the end of its last value.
    fn take_line_end(&mut self) -> Vec<u8> {
        let end = self
            .bytes
            .iter()
            .rposition(|b| !matches!(b, b'\r' | b'\n'))
            .map_or(0, |i| i + 1);
        self.bytes.split_off(end)
    }

    /// The same field in another row: `from` is the start of its key now.
    fn moved(&self, from: &str, to: &str) -> Self {
        let prefix = self.key.len() - self.plain_key().len();
        let mut bytes = self.bytes[..prefix].to_vec();
        bytes.extend_from_slice(to.as_bytes());
        bytes.extend_from_slice(self.bytes.get(prefix + from.len()..).unwrap_or_default());
        Self::new(&bytes)
    }
}

impl Fields {
    fn new(record: &[u8]) -> Self {
        let end = record.iter().position(|b| *b == 0).unwrap_or(record.len());
        let (text, tail) = record.split_at(end);
        Self {
            parts: text.split(|b| *b == b'|').map(Field::new).collect(),
            tail: tail.to_vec(),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let parts: Vec<&[u8]> = self.parts.iter().map(|f| f.bytes.as_slice()).collect();
        let mut out = parts.join(&b'|');
        out.extend_from_slice(&self.tail);
        out
    }

    /// Resolve repeated keys and both kinds of Unicode twins as the board reader does.
    fn properties(&self, include: impl Fn(&str) -> bool) -> Props {
        let fields: Vec<_> = self
            .parts
            .iter()
            .filter(|field| include(field.plain_key()))
            .map(|field| field.bytes.as_slice())
            .collect();
        let mut props = Props::parse(&fields.join(&b'|'));
        crate::pcb::prefer_unicode(&mut props);
        props
    }

    fn get(&self, key: &str) -> Option<String> {
        let mut matches = self.parts.iter().rev().filter(|f| f.plain_key() == key);
        let last = matches.next()?;
        if last.key == key && matches.all(|f| f.key == key) {
            return Some(last.value());
        }
        self.properties(|k| k == key).get(key).map(str::to_owned)
    }

    /// Sets a field, after those with the same start `row` when it is new.
    fn set(&mut self, row: &str, name: &str, value: &str) {
        let key = format!("{row}{name}");
        let twin = format!("%UTF8%{key}");
        self.discard(|f| f.key != key && f.plain_key() == key);
        let plain = Field::made(&key, value);
        let wide_needed = !value.is_ascii() && windows_1252(&plain.bytes[key.len() + 1..]) != value;
        let mut made = vec![plain];
        if wide_needed {
            let mut wide = Field::made(&twin, "");
            wide.bytes.extend_from_slice(value.as_bytes());
            made.push(wide);
        }
        let own = self.parts.iter().rposition(|f| f.key == key);
        let last = own.or_else(|| {
            self.parts
                .iter()
                .rposition(|f| Family::has(f.plain_key(), row))
        });
        // The line ends after the new fields then.
        let end = last.map(|i| self.parts[i].take_line_end());
        if let (Some(end), Some(field)) = (end, made.last_mut()) {
            field.bytes.extend(end);
        }
        let at = last.map_or(self.parts.len(), |i| i + 1);
        self.parts.splice(own.unwrap_or(at)..at, made);
    }

    /// Takes fields out. The line that one of them ended ends with the field before it.
    fn discard(&mut self, gone: impl Fn(&Field) -> bool) {
        if !self.parts.iter().any(&gone) {
            return;
        }
        let mut kept: Vec<Field> = Vec::with_capacity(self.parts.len());
        for mut field in std::mem::take(&mut self.parts) {
            if !gone(&field) {
                kept.push(field);
            } else if let Some(last) = kept.last_mut() {
                let (end, before) = (field.take_line_end(), last.take_line_end());
                last.bytes
                    .extend(if before.is_empty() { end } else { before });
            }
        }
        self.parts = kept;
    }

    fn remove(&mut self, row: &str, name: &str) {
        let key = format!("{row}{name}");
        self.discard(|f| f.plain_key() == key);
    }

    /// Sets a length unless it is the same already, in the unit of the file.
    fn set_length(&mut self, row: &str, name: &str, value: Coord) {
        let old = self.get(&format!("{row}{name}"));
        let before = old.as_deref().and_then(parse_length);
        if before != Some(value) {
            // Only the document can use units beyond those accepted by a board row.
            self.set(row, name, &length_text(value, before.and(old.as_deref())));
        }
    }

    /// One pass for all the rows in this family. Keys for absent rows stay where they were.
    fn replace_rows(&mut self, family: &Family, rows: &[(usize, i64)], order: Vec<Vec<Field>>) {
        let mut first = None;
        let mut kept = 0;
        self.parts.retain(|field| {
            if let Some(index) = field.plain_key().strip_prefix(family.prefix) {
                let digits =
                    index.len() - index.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                let number = &index[..digits];
                if !(digits > 1 && number.starts_with('0'))
                    && let Ok(n) = number.parse::<usize>()
                    && rows.binary_search_by_key(&n, |&(i, _)| i).is_ok()
                {
                    first.get_or_insert(kept);
                    return false;
                }
            }
            kept += 1;
            true
        });
        let at = first.unwrap_or(self.parts.len());
        self.parts.splice(at..at, order.into_iter().flatten());
    }
}

/// Keys that hold one row of the stack each.
struct Family {
    prefix: &'static str,
    separator: &'static str,
}

const PRESENT: Family = Family {
    prefix: "V9_STACK_LAYER",
    separator: "_",
};
const CACHE: Family = Family {
    prefix: "V9_CACHE_LAYER",
    separator: "_",
};
const EIGHT: Family = Family {
    prefix: "LAYER_V8_",
    separator: "",
};

impl Family {
    fn rows(&self, ids: &Props) -> Vec<(usize, i64)> {
        crate::pcb::layer_rows(ids, self.prefix, &format!("{}LAYERID", self.separator))
    }

    fn row(&self, index: usize) -> String {
        format!("{}{index}{}", self.prefix, self.separator)
    }

    /// Whether a key belongs to the row whose keys begin with `start`, and not to one with a longer number.
    fn has(key: &str, start: &str) -> bool {
        let rest = key.strip_prefix(start);
        rest.is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_digit()))
    }
}

fn length_text(value: Coord, like: Option<&str>) -> String {
    match like.and_then(stack_document::length_parts) {
        Some((_, unit, scale)) if !unit.is_empty() && !unit.eq_ignore_ascii_case("mil") => {
            format!("{}{unit}", value as f64 / scale)
        }
        _ => mil(value),
    }
}

/// A figure with at least three decimals, as Altium writes it.
fn figure(value: f64) -> String {
    let short = format!("{value:.3}");
    if short.parse() == Ok(value) {
        short
    } else {
        format!("{value}")
    }
}

/// The name of the material, unless the file has none for it.
fn is_dielectric(e: &StackEntry) -> bool {
    matches!(
        e.material,
        StackMaterial::Dielectric | StackMaterial::Adhesive | StackMaterial::Stiffener
    )
}

fn kind_number(kind: Option<DielectricKind>) -> &'static str {
    match kind {
        Some(DielectricKind::Core) => "1",
        Some(DielectricKind::Prepreg) => "2",
        None => "0",
    }
}

/// Writes what differs between `old` and `new` into a row.
fn change_row(fields: &mut Fields, row: &str, old: Option<&StackEntry>, new: &StackEntry) {
    let changed = |same: &dyn Fn(&StackEntry) -> bool| !old.is_some_and(same);
    if changed(&|o| o.name == new.name) {
        fields.set(row, "NAME", &new.name);
    }
    if new.material == StackMaterial::Copper {
        if changed(&|o| o.thickness == new.thickness) {
            fields.set_length(row, "COPTHICK", new.thickness);
        }
        return;
    }
    if changed(&|o| o.thickness == new.thickness) {
        fields.set_length(row, "DIELHEIGHT", new.thickness);
    }
    if is_dielectric(new) && changed(&|o| o.kind == new.kind) {
        fields.set(row, "DIELTYPE", kind_number(new.kind));
    }
    if changed(&|o| o.substance == new.substance) {
        fields.set(row, "DIELMATERIAL", &new.substance);
    }
    for (name, value, same) in [
        (
            "DIELCONST",
            new.dielectric_constant,
            old.is_some_and(|o| o.dielectric_constant == new.dielectric_constant),
        ),
        (
            "DIELLOSSTANGENT",
            new.loss_tangent,
            old.is_some_and(|o| o.loss_tangent == new.loss_tangent),
        ),
    ] {
        match value {
            _ if same => {}
            Some(value) => fields.set(row, name, &figure(value)),
            None => fields.remove(row, name),
        }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const PERCENT: &str = "Altium.Data.Dimensional.RelativePercentValue, Altium.Data.Dimensional, Version=1.0.0.0, Culture=neutral, PublicKeyToken=51600b9dd346ed18";
const TINT: &str = "System.Windows.Media.Color, PresentationCore, Version=4.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35";

/// Changes to the properties of one layer of the document: name, type and value.
type Properties = Vec<(&'static str, &'static str, Option<String>)>;

fn tint(c: Color) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", c.a, c.r, c.g, c.b)
}

/// The properties of a layer in the document that change. `like` gives the units.
fn property_changes(
    old: Option<&StackEntry>,
    new: &StackEntry,
    like: Option<&DocumentLayer>,
) -> Properties {
    let unit = |name: &str, unit: &str| {
        let text = like.and_then(|l| l.get(name));
        text.is_some_and(|t| t.trim_end().ends_with(unit))
    };
    let mut out = Properties::new();
    let changed = |same: &dyn Fn(&StackEntry) -> bool| !old.is_some_and(same);
    if changed(&|o| o.thickness == new.thickness) {
        let old_length = like.and_then(|l| l.get("Thickness"));
        let text = length_text(new.thickness, old_length);
        out.push(("Thickness", "LengthValue", Some(text)));
        if let Some(ounces) = new.copper_ounces() {
            let (kind, text) = if unit("Weight", "g") {
                let grams = format!("{:.5}", ounces * 28.349_52);
                (
                    "MassValue",
                    format!("{}g", grams.trim_end_matches('0').trim_end_matches('.')),
                )
            } else {
                // The names of foils are rounded: 35 µm is one ounce.
                let ounces = format!("{:.2}", (ounces * 20.0).round() / 20.0);
                (
                    "String",
                    format!("{}oz", ounces.trim_end_matches('0').trim_end_matches('.')),
                )
            };
            out.push(("Weight", kind, Some(text)));
        }
    }
    if changed(&|o| o.substance == new.substance) {
        let name = Some(new.substance.clone()).filter(|s| !s.is_empty());
        out.push(("Material", "String", name));
    }
    if new.material != StackMaterial::Copper {
        for (name, value, same) in [
            (
                "DielectricConstant",
                new.dielectric_constant,
                old.is_some_and(|o| o.dielectric_constant == new.dielectric_constant),
            ),
            (
                "LossTangent",
                new.loss_tangent,
                old.is_some_and(|o| o.loss_tangent == new.loss_tangent),
            ),
        ] {
            if !same {
                out.push((name, "DimensionlessValue", value.map(|v| v.to_string())));
            }
        }
    }
    let p = &new.properties;
    let before = old.map(|o| o.properties.clone()).unwrap_or_default();
    // Two versions of Altium spell this one differently.
    let description = if like.is_some_and(|l| l.get("MaterialDescription").is_some()) {
        "MaterialDescription"
    } else {
        "Material.Description"
    };
    for (name, old, new) in [
        (
            "Material.Constructions",
            &before.construction,
            &p.construction,
        ),
        (
            "Material.Manufacturer",
            &before.manufacturer,
            &p.manufacturer,
        ),
        (description, &before.description, &p.description),
        ("Process", &before.process, &p.process),
    ] {
        if old != new {
            out.push((name, "String", new.clone()));
        }
    }
    if before.resin_percent != p.resin_percent {
        let text = p.resin_percent.map(|v| format!("{v}%"));
        out.push(("Material.Resin", PERCENT, text));
    }
    if before.frequency_hz != p.frequency_hz {
        let text = p.frequency_hz.map(|v| format!("{}GHz", v / 1e9));
        out.push(("Material.Frequency", "FrequencyValue", text));
    }
    if before.glass_transition_c != p.glass_transition_c {
        let fahrenheit = unit("Material.GlassTransTemp", "F");
        let text = p.glass_transition_c.map(|v| {
            if fahrenheit {
                format!("{}F", ((v * 1.8 + 32.0) * 1e4).round() / 1e4)
            } else {
                format!("{v}C")
            }
        });
        out.push(("Material.GlassTransTemp", "TemperatureValue", text));
    }
    out
}

fn property_text((name, kind, value): &(&str, &str, String)) -> String {
    format!(
        "<Property Name=\"{name}\" Type=\"{kind}\">{}</Property>",
        escape(value)
    )
}

const INDENT: &str = "\n            ";

/// The text of a layer of the document with other properties and another name.
fn layer_text(
    text: &str,
    layer: &DocumentLayer,
    name: Option<&str>,
    changes: Properties,
) -> String {
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    if let (Some(name), Some(place)) = (name, layer.tag.place("Name")) {
        edits.push((place, escape(name)));
    }
    let mut added = String::new();
    for (key, kind, value) in changes {
        let there = layer.properties.iter().find(|p| p.name == key);
        match (there, value) {
            (Some(p), Some(value)) => {
                // A reference to a library stops being one; every other type stays.
                let old = text[p.range.clone()].split("Type=\"").nth(1);
                let old = old.and_then(|t| t.split('"').next());
                let kind = old.filter(|t| *t != "EntityReference").unwrap_or(kind);
                edits.push((p.range.clone(), property_text(&(key, kind, value))));
            }
            (Some(p), None) => {
                // The blanks before it go too.
                let head = text[..p.range.start].trim_end().len();
                edits.push((head..p.range.end, String::new()));
            }
            (None, Some(value)) => {
                added.push_str(INDENT);
                added.push_str("  ");
                added.push_str(&property_text(&(key, kind, value)));
            }
            (None, None) => {}
        }
    }
    if !added.is_empty() {
        match &layer.list {
            Some((tag, end)) if !tag.empty => {
                let at = text[..*end].trim_end().len();
                edits.push((at..at, added));
            }
            Some((tag, _)) => edits.push((
                tag.range.clone(),
                format!("<Properties>{added}{INDENT}</Properties>"),
            )),
            None if layer.tag.empty => {
                let tag = &text[layer.tag.range.clone()];
                let open = tag.trim_end_matches("/>").trim_end();
                return format!(
                    "{open}>{INDENT}<Properties>{added}{INDENT}</Properties>\n          </Layer>"
                );
            }
            None => {
                let at = layer.tag.range.end;
                let list = format!("{INDENT}<Properties>{added}{INDENT}</Properties>");
                edits.push((at..at, list));
            }
        }
    }
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out = String::new();
    let mut at = layer.range.start;
    for (range, new) in edits {
        out.push_str(&text[at..range.start]);
        out.push_str(&new);
        at = range.end;
    }
    out.push_str(&text[at..layer.range.end]);
    out
}

fn new_layer_text(id: &str, kind: &str, name: &str, properties: Properties) -> String {
    let mut out = format!(
        "<Layer Id=\"{}\" TypeId=\"{kind}\" Name=\"{}\" IsShared=\"True\">{INDENT}<Properties>",
        plain_id(id),
        escape(name)
    );
    for (key, kind, value) in properties {
        if let Some(value) = value {
            out.push_str(INDENT);
            out.push_str("  ");
            out.push_str(&property_text(&(key, kind, value)));
        }
    }
    out.push_str(INDENT);
    out.push_str("</Properties>\n          </Layer>");
    out
}

const COPPER_TYPE: &str = "f4eccd87-2cfb-4f37-be50-4f3a272b4d01";

fn type_of(e: &StackEntry) -> &'static str {
    match (e.material, e.kind) {
        (StackMaterial::Copper, _) => COPPER_TYPE,
        (_, Some(DielectricKind::Core)) => CORE_TYPE,
        _ => PREPREG_TYPE,
    }
}

/// A layer of the new stack with where it is in the file.
struct Planned<'a> {
    layer: &'a StackLayer,
    old: Option<&'a StackEntry>,
    place: StackPlace,
    /// The id that the row and the document share, `{GUID}`.
    guid: String,
}

struct Change<'a> {
    old: &'a Stackup,
    new: &'a Stackup,
    places: &'a [Option<StackPlace>],
    fields: Fields,
    layer_ids: Props,
    diagnostics: Vec<Diagnostic>,
    /// Layers are added, removed or moved.
    structure: bool,
}

impl<'a> Change<'a> {
    /// The layers with their ids. New ones take ids that the stack does not use.
    fn plan(&self) -> Result<Vec<Option<Planned<'a>>>, EditError> {
        let family = if PRESENT.rows(&self.layer_ids).is_empty() {
            &EIGHT
        } else {
            &PRESENT
        };
        let cache = CACHE.rows(&self.layer_ids);
        let mut taken: Vec<i64> = self.places.iter().flatten().map(|p| p.id).collect();
        let mut out = Vec::new();
        for (n, layer) in self.new.layers.iter().enumerate() {
            if let Some(was) = layer.was {
                let place = self.places.get(was).copied().flatten();
                out.push(place.map(|place| Planned {
                    layer,
                    old: self.old.layers.get(was).map(|l| &l.entry),
                    guid: if place.id < 0 {
                        String::new()
                    } else {
                        let key = format!("{}ID", family.row(place.index));
                        self.fields.get(&key).unwrap_or_default()
                    },
                    place,
                }));
                continue;
            }
            let ids = if layer.entry.material == StackMaterial::Copper {
                SIGNAL + 2..=SIGNAL + 31
            } else {
                DIELECTRIC + 1..=DIELECTRIC + 255
            };
            let mut free = ids.into_iter().filter(|id| !taken.contains(id));
            let id = free
                .next()
                .ok_or_else(|| unsupported("the board has no room for another layer"))?;
            taken.push(id);
            let cached = cache.iter().find(|(_, c)| *c == id);
            let known = cached.and_then(|(i, _)| self.fields.get(&format!("{}ID", CACHE.row(*i))));
            out.push(Some(Planned {
                layer,
                old: None,
                place: StackPlace { index: n, id },
                guid: known.unwrap_or_else(|| {
                    guid(&format!("stack layer {id} {}", self.old.layers.len()))
                }),
            }));
        }
        Ok(out)
    }

    /// Changes the rows in place when no layer comes, goes or moves.
    fn change_rows(&mut self, planned: &[Option<Planned<'_>>]) {
        for family in [&PRESENT, &CACHE, &EIGHT] {
            let rows = family.rows(&self.layer_ids);
            for layer in planned.iter().flatten() {
                for (index, id) in &rows {
                    if *id == layer.place.id {
                        let row = family.row(*index);
                        change_row(&mut self.fields, &row, layer.old, &layer.layer.entry);
                    }
                }
            }
        }
    }

    /// Writes the rows of the stack again in their new order.
    fn move_rows(&mut self, planned: &[Option<Planned<'_>>]) -> Result<(), EditError> {
        // The cache has a row for each layer that was ever used; its order means nothing.
        let mut rows = CACHE.rows(&self.layer_ids);
        if !rows.is_empty() {
            for new in planned.iter().flatten().filter(|p| p.old.is_none()) {
                if rows.iter().any(|(_, id)| *id == new.place.id) {
                    continue;
                }
                let like = Self::like(planned, new, &rows);
                if let Some(like) = like {
                    let next =
                        rows.last()
                            .and_then(|(i, _)| i.checked_add(1))
                            .ok_or_else(|| {
                                unsupported("the layer cache has no room for another row")
                            })?;
                    let row = self.copy_row(&CACHE, like, next);
                    let last = self
                        .fields
                        .parts
                        .iter()
                        .rposition(|f| f.plain_key().starts_with(CACHE.prefix));
                    let at = last.map_or(self.fields.parts.len(), |i| i + 1);
                    self.fields.parts.splice(at..at, row);
                    rows.push((next, new.place.id));
                    self.name_row(&CACHE.row(next), new);
                }
            }
        }
        for family in [&PRESENT, &EIGHT] {
            let rows = family.rows(&self.layer_ids);
            if rows.is_empty() {
                continue;
            }
            // Rows of version 8 go on with mechanical and other layers after the stack.
            let in_stack = |id: i64| self.places.iter().flatten().any(|p| p.id == id);
            let others: Vec<usize> = rows
                .iter()
                .filter(|(_, id)| !in_stack(*id))
                .map(|(i, _)| *i)
                .collect();
            let mut order: Vec<Vec<Field>> = Vec::new();
            let mut news = Vec::new();
            for (n, layer) in planned.iter().flatten().enumerate() {
                let own = rows
                    .iter()
                    .find(|(_, id)| *id == layer.place.id && layer.old.is_some());
                let source = own
                    .map(|(i, _)| *i)
                    .or_else(|| Self::like(planned, layer, &rows));
                if let Some(source) = source {
                    order.push(self.copy_row(family, source, n));
                    if layer.old.is_none() {
                        news.push((n, layer));
                    }
                }
            }
            for other in others {
                order.push(self.copy_row(family, other, order.len()));
            }
            self.fields.replace_rows(family, &rows, order);
            for (n, layer) in news {
                self.name_row(&family.row(n), layer);
            }
        }
        Ok(())
    }

    /// The row of the nearest layer of the same kind, as a pattern for a new one.
    fn like(
        planned: &[Option<Planned<'_>>],
        new: &Planned<'_>,
        rows: &[(usize, i64)],
    ) -> Option<usize> {
        let copper = new.layer.entry.material == StackMaterial::Copper;
        let same = planned.iter().flatten().filter(|p| {
            p.old.is_some()
                && (p.layer.entry.material == StackMaterial::Copper) == copper
                && (copper || is_dielectric(&p.layer.entry))
        });
        // An inner signal layer has all that a new one needs.
        let inner = |p: &&Planned<'_>| p.layer.entry.layer.is_none_or(|l| l.side().is_none());
        let id = same.min_by_key(|p| (!inner(p), p.place.id))?.place.id;
        rows.iter().find(|(_, i)| *i == id).map(|(i, _)| *i)
    }

    fn copy_row(&self, family: &Family, from: usize, to: usize) -> Vec<Field> {
        let start = format!("{}{from}", family.prefix);
        let new = format!("{}{to}", family.prefix);
        let row = self
            .fields
            .parts
            .iter()
            .filter(|f| Family::has(f.plain_key(), &start));
        row.map(|f| f.moved(&start, &new)).collect()
    }

    /// Turns the copy of another row into that of a new layer.
    fn name_row(&mut self, row: &str, new: &Planned<'_>) {
        let entry = &new.layer.entry;
        self.fields.set(row, "ID", &new.guid);
        self.fields.set(row, "LAYERID", &new.place.id.to_string());
        for part in &mut self.fields.parts {
            if Family::has(part.plain_key(), row) && part.key.ends_with("USEDBYPRIMS") {
                let end = part.take_line_end();
                *part = Field::made(part.plain_key(), "FALSE");
                part.bytes.extend(end);
            }
        }
        if entry.material == StackMaterial::Copper {
            self.fields.remove(row, "PULLBACKDISTANCE");
            self.fields.set(row, "COMPONENTPLACEMENT", "0");
        }
        change_row(&mut self.fields, row, None, entry);
    }

    /// The chain of the oldest files, which newer ones keep up to date: each copper layer has the ones above and
    /// below it and all of the insulation down to the next.
    fn change_chain(&mut self, planned: &[Option<Planned<'_>>]) {
        if self.fields.get("LAYER1NEXT").is_none() {
            return;
        }
        let byte = |p: &Planned<'_>| match (p.place.id >> 16 & 0xFF, p.place.id & 0xFFFF) {
            _ if p.place.id < 0 => p.place.index,
            (_, 0xFFFF) => BOTTOM,
            (1, n) => 38 + n as usize,
            (_, n) => n as usize,
        };
        let stack: Vec<&Planned<'_>> = planned.iter().flatten().collect();
        let copper: Vec<usize> = (0..stack.len())
            .filter(|&i| stack[i].layer.entry.material == StackMaterial::Copper)
            .collect();
        if self.structure {
            let gone = self
                .old
                .copper()
                .into_iter()
                .filter(|&i| !self.new.layers.iter().any(|l| l.was == Some(i)));
            for old in gone.filter_map(|i| self.places.get(i).copied().flatten()) {
                let n = if old.id >> 16 & 0xFF == 1 {
                    38 + (old.id & 0xFFFF)
                } else {
                    old.id & 0xFFFF
                };
                let row = format!("LAYER{n}");
                self.fields.set(&row, "PREV", "0");
                self.fields.set(&row, "NEXT", "0");
            }
        }
        let bytes: Vec<usize> = copper.iter().map(|&i| byte(stack[i])).collect();
        for (n, &i) in copper.iter().enumerate() {
            let row = format!("LAYER{}", bytes[n]);
            let (old, entry) = (stack[i].old, &stack[i].layer.entry);
            if self.structure {
                let near = |n: Option<usize>| n.and_then(|n| bytes.get(n)).copied().unwrap_or(0);
                for (name, value) in [
                    ("PREV", near(n.checked_sub(1))),
                    ("NEXT", near(Some(n + 1))),
                ] {
                    if self.fields.get(&format!("{row}{name}")) != Some(value.to_string()) {
                        self.fields.set(&row, name, &value.to_string());
                    }
                }
            }
            change_row(&mut self.fields, &row, old, entry);
            let Some(&below) = copper.get(n + 1) else {
                continue;
            };
            let gap: Vec<&Planned<'_>> = stack[i + 1..below]
                .iter()
                .copied()
                .filter(|p| is_dielectric(&p.layer.entry))
                .collect();
            let Some(first) = gap.first() else { continue };
            // One entry stands for all of the insulation, with the figures of its first layer.
            let sum = |entries: &mut dyn Iterator<Item = &StackEntry>| {
                entries.map(|e| e.thickness).sum::<Coord>()
            };
            let entry = StackEntry {
                thickness: sum(&mut gap.iter().map(|p| &p.layer.entry)),
                name: String::new(),
                ..first.layer.entry.clone()
            };
            let before = first
                .old
                .filter(|_| gap.iter().all(|p| p.old.is_some()) && !self.structure);
            let before = before.map(|old| StackEntry {
                thickness: sum(&mut gap.iter().filter_map(|p| p.old)),
                name: String::new(),
                ..old.clone()
            });
            let unnamed = before.unwrap_or_else(|| StackEntry {
                // The chain has no names of dielectrics.
                name: String::new(),
                thickness: -1,
                ..StackEntry::default()
            });
            change_row(&mut self.fields, &row, Some(&unnamed), &entry);
        }
        for (side, layer) in [
            ("TOP", ecad_model::layer::Side::Top),
            ("BOTTOM", ecad_model::layer::Side::Bottom),
        ] {
            let mask = planned.iter().flatten().find(|p| {
                p.layer.entry.layer == Some(Layer::SolderMask(layer))
                    && p.old != Some(&p.layer.entry)
            });
            let Some(mask) = mask.filter(|_| self.fields.get(&format!("{side}HEIGHT")).is_some())
            else {
                continue;
            };
            let entry = &mask.layer.entry;
            self.fields.set_length(side, "HEIGHT", entry.thickness);
            if let Some(value) = entry.dielectric_constant {
                self.fields.set(side, "CONST", &figure(value));
            }
            self.fields.set(side, "MATERIAL", &entry.substance);
        }
    }

    /// Changes the document of the Layer Stack Manager.
    fn change_document(&mut self, planned: &[Option<Planned<'_>>]) -> Result<(), EditError> {
        let Some(packed) = self.fields.get(stack_document::KEY) else {
            self.note_what_only_the_document_has();
            return Ok(());
        };
        let document = Document::unpack(&packed)
            .ok_or_else(|| damaged("the document of the Layer Stack Manager"))?;
        let text = &document.text;
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        let own = |p: &Planned<'_>| document.layer(&p.guid);
        let finishes: Vec<&DocumentLayer> =
            document.layers.iter().filter(|l| l.is_finish()).collect();
        let finish_texts = self.finish_texts(&document, &finishes);
        let shown = |p: &Planned<'_>| -> Option<String> {
            let entry = &p.layer.entry;
            let mut out = match own(p) {
                Some(layer) => {
                    let name = p
                        .old
                        .is_none_or(|o| o.name != entry.name)
                        .then_some(entry.name.as_str());
                    layer_text(
                        text,
                        layer,
                        name,
                        property_changes(p.old, entry, Some(layer)),
                    )
                }
                None if p.old.is_none() => {
                    let like = document
                        .layers
                        .iter()
                        .find(|l| l.tag.get("TypeId") == Some(COPPER_TYPE));
                    new_layer_text(
                        &p.guid,
                        type_of(entry),
                        &entry.name,
                        property_changes(None, entry, like),
                    )
                }
                None => return None,
            };
            if p.old.is_some_and(|o| o.kind != entry.kind) && entry.kind.is_some() {
                for old in [CORE_TYPE, PREPREG_TYPE] {
                    out = out.replacen(old, type_of(entry), 1);
                }
            }
            Some(out)
        };
        if self.structure {
            if document.stacks.len() > 1 {
                return Err(unsupported(
                    "layers of a board with several stacks are added and removed in Altium only",
                ));
            }
            self.check_references(&document)?;
            let rows: Vec<&Planned<'_>> = planned.iter().flatten().collect();
            let is_copper = |p: &&Planned<'_>| p.layer.entry.material == StackMaterial::Copper;
            let first = rows.iter().position(is_copper);
            let last = rows.iter().rposition(is_copper);
            let mut parts = Vec::new();
            for (n, row) in rows.iter().enumerate() {
                if Some(n) == first {
                    parts.extend(finish_texts[0].clone());
                }
                parts.extend(shown(row));
                if Some(n) == last {
                    parts.extend(finish_texts[1].clone());
                }
            }
            if let (Some(from), Some(to)) = (document.layers.first(), document.layers.last()) {
                edits.push((from.range.start..to.range.end, parts.join("\n          ")));
            }
            Self::name_spans(&document, planned, &mut edits);
        } else {
            for row in planned.iter().flatten() {
                if let (Some(layer), Some(new)) = (own(row), shown(row)) {
                    edits.push((layer.range.clone(), new));
                }
            }
            Self::place_finishes(&document, &finishes, finish_texts, &mut edits);
        }
        if let Some(stackup) = &document.stackup {
            self.change_plating(stackup, &mut edits);
        }
        // Altium keeps the halves of a symmetric stack alike.
        for stack in &document.stacks {
            if let Some(place) = stack.place("IsSymmetric").filter(|_| !self.new.symmetric()) {
                edits.push((place, "False".to_owned()));
            }
        }
        edits.retain(|(range, new)| text[range.clone()] != **new);
        if edits.is_empty() {
            return Ok(());
        }
        edits.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (range, new) in edits {
            if range.start < at {
                return Err(damaged("the document of the Layer Stack Manager"));
            }
            out.push_str(&text[at..range.start]);
            out.push_str(&new);
            at = range.end;
        }
        out.push_str(&text[at..]);
        if text.contains("\r\n") {
            out = out.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        self.fields
            .set(stack_document::KEY, "", &Document::pack(&out));
        let of = |s: &Stackup| -> Vec<(Coord, Option<f64>)> {
            s.layers
                .iter()
                .map(|l| (l.entry.thickness, l.entry.dielectric_constant))
                .collect()
        };
        if document.has_profiles() && of(self.old) != of(self.new) {
            self.diagnostics.push(Diagnostic::warning(
                "altium.pcb.profiles-not-calculated",
                "The impedance profiles still have the track widths for the stack as it was: calculate them again in the \
                 Layer Stack Manager.",
            ));
        }
        Ok(())
    }

    /// Refuses to remove a layer that a via span or an impedance profile refers to.
    fn check_references(&self, document: &Document) -> Result<(), EditError> {
        for (was, layer) in self.old.layers.iter().enumerate() {
            if self.new.layers.iter().any(|l| l.was == Some(was)) {
                continue;
            }
            let Some(place) = self.places.get(was).copied().flatten() else {
                continue;
            };
            let id = [&PRESENT, &EIGHT].into_iter().find_map(|family| {
                let rows = family.rows(&self.layer_ids);
                let index = rows.iter().find(|(_, id)| *id == place.id)?.0;
                self.fields.get(&format!("{}ID", family.row(index)))
            });
            let id = plain_id(&id.unwrap_or_default());
            if !id.is_empty() && document.text.to_ascii_lowercase().matches(&id).count() > 1 {
                return Err(unsupported(format!(
                    "a via span or an impedance profile of the Layer Stack Manager uses {}: remove that first",
                    layer.entry.name
                )));
            }
        }
        Ok(())
    }

    /// Via spans are named by the numbers of their layers, such as `Thru 1:4`.
    fn name_spans(
        document: &Document,
        planned: &[Option<Planned<'_>>],
        edits: &mut Vec<(std::ops::Range<usize>, String)>,
    ) {
        let copper: Vec<String> = planned
            .iter()
            .flatten()
            .filter(|p| p.layer.entry.material == StackMaterial::Copper)
            .map(|p| plain_id(&p.guid))
            .collect();
        for span in &document.via_spans {
            let number = |name: &str| {
                let id = plain_id(span.get(name)?);
                copper.iter().position(|c| *c == id).map(|n| n + 1)
            };
            let ends = number("StartLayerId").zip(number("StopLayerId"));
            let name = span.get("AutoName").and_then(|n| n.rsplit_once(' '));
            if let (Some((from, to)), Some((word, _)), Some(place)) =
                (ends, name, span.place("AutoName"))
            {
                edits.push((place, escape(&format!("{word} {from}:{to}"))));
            }
        }
    }

    /// The texts of the finish layers as they should be.
    fn finish_texts(&self, document: &Document, there: &[&DocumentLayer]) -> [Option<String>; 2] {
        let known = document.finishes();
        let mut left = there.iter();
        let layers = [0, 1].map(|side| known[side].as_ref().and_then(|_| left.next().copied()));
        [0, 1].map(|side| {
            let new = self.new.finish[side].as_ref()?;
            let old = known[side].as_ref();
            if old == Some(new) || self.new.finish[side] == self.old.finish[side] {
                return layers[side].map(|l| document.text[l.range.clone()].to_owned());
            }
            let changes = finish_changes(old, new, layers[side]);
            Some(if let Some(layer) = layers[side] {
                layer_text(&document.text, layer, None, changes)
            } else {
                let word = ["Top", "Bottom"][side];
                let id = guid(&format!("{word} finish {}", document.text.len()));
                new_layer_text(&id, FINISH, &format!("{word} Surface Finish"), changes)
            })
        })
    }

    fn place_finishes(
        document: &Document,
        there: &[&DocumentLayer],
        texts: [Option<String>; 2],
        edits: &mut Vec<(std::ops::Range<usize>, String)>,
    ) {
        let known = document.finishes();
        let mut left = there.iter();
        let copper = |l: &&DocumentLayer| {
            let kind = l.tag.get("TypeId");
            kind == Some(COPPER_TYPE) || kind == Some("f59fab94-c5ed-467d-94cd-f60a323c5d5b")
        };
        let ends = [
            document.layers.iter().find(copper).map(|l| l.range.start),
            document.layers.iter().rfind(copper).map(|l| l.range.end),
        ];
        for (side, text) in texts.into_iter().enumerate() {
            let layer = known[side].as_ref().and_then(|_| left.next());
            match (layer, text) {
                (Some(layer), Some(text)) => edits.push((layer.range.clone(), text)),
                (Some(layer), None) => {
                    let head = document.text[..layer.range.start].trim_end().len();
                    edits.push((head..layer.range.end, String::new()));
                }
                (None, Some(text)) => {
                    if let Some(at) = ends[side] {
                        let text = if side == 0 {
                            format!("{text}\n          ")
                        } else {
                            format!("\n          {text}")
                        };
                        edits.push((at..at, text));
                    }
                }
                (None, None) => {}
            }
        }
    }

    fn change_plating(
        &self,
        stackup: &stack_document::Tag,
        edits: &mut Vec<(std::ops::Range<usize>, String)>,
    ) {
        const NAME: &str = "ViaPlatingThickness";
        let wall = self.new.plating.hole_wall;
        if wall == self.old.plating.hole_wall {
            return;
        }
        let Some(wall) = wall else { return };
        let text = length_text(wall, stackup.get(NAME));
        if let Some(place) = stackup.place(NAME) {
            edits.push((place, text));
        } else {
            let at = stackup.range.start + "<Stackup".len();
            edits.push((at..at, format!(" {NAME}=\"{text}\"")));
        }
    }

    fn note_what_only_the_document_has(&mut self) {
        let plain = |s: &Stackup| -> Vec<_> {
            let layers = s.layers.iter();
            layers.map(|l| l.entry.properties.clone()).collect()
        };
        let materials = |s: &Stackup| -> Vec<_> {
            let layers = s
                .layers
                .iter()
                .filter(|l| l.entry.material == StackMaterial::Copper);
            layers.map(|l| l.entry.substance.clone()).collect()
        };
        let mut lost = Vec::new();
        if self.new.finish != self.old.finish {
            lost.push("the surface finish");
        }
        if self.new.plating.hole_wall != self.old.plating.hole_wall {
            lost.push("the plating of holes");
        }
        if !self.structure && plain(self.new) != plain(self.old)
            || self
                .new
                .layers
                .iter()
                .any(|l| l.was.is_none() && !l.entry.properties.is_empty())
        {
            lost.push("the further properties of materials");
        }
        if !self.structure && materials(self.new) != materials(self.old) {
            lost.push("the material of copper");
        }
        if !lost.is_empty() {
            let text = format!(
                "This file is from an Altium version that does not store {}: not written. Save the board with a current one first.",
                lost.join(", ")
            );
            self.diagnostics
                .push(Diagnostic::warning(NOT_WRITTEN, text));
        }
    }

    /// Notes what no version of the file holds.
    fn note_losses(&mut self) {
        let mut lost = Vec::new();
        for layer in &self.new.layers {
            let old = layer
                .was
                .and_then(|w| self.old.layers.get(w))
                .map(|l| l.entry.clone());
            let old = old.unwrap_or_default();
            let new = &layer.entry;
            let mut names: Vec<String> = Vec::new();
            let before = old.properties.figures();
            for figure in new.properties.figures() {
                let stored = ["Resin content", "Frequency", "Glass transition"].contains(&figure.0);
                if !stored && !before.contains(&figure) {
                    names.push(figure.0.to_lowercase());
                }
            }
            let (a, b) = (&old.properties, &new.properties);
            for (name, differs) in [
                ("dielectric model", a.dielectric_model != b.dielectric_model),
                ("flammability", a.flammability != b.flammability),
                ("other properties", a.other != b.other),
                (
                    "locked thickness",
                    old.thickness_locked != new.thickness_locked,
                ),
                ("color", layer.was.is_some() && old.color != new.color),
            ] {
                if differs {
                    names.push(name.to_owned());
                }
            }
            if !names.is_empty() {
                lost.push(format!("{} of {}", names.join(", "), new.name));
            }
        }
        if !lost.is_empty() {
            let text = format!(
                "Not written, because Altium's stack has no place for it: {}.",
                lost.join("; ")
            );
            self.diagnostics
                .push(Diagnostic::warning(NOT_WRITTEN, text));
        }
        let (a, b) = (&self.old.plating, &self.new.plating);
        if (a.cap, a.edge, a.fill) != (b.cap, b.edge, b.fill) || self.old.build != self.new.build {
            let text = "Not written, because an Altium board does not store it: plating of caps and edges, the fill of holes, \
                        impedance control, edge connectors and edge plating.";
            self.diagnostics
                .push(Diagnostic::warning(NOT_WRITTEN, text));
        }
        if self.old.via_spans != self.new.via_spans {
            self.diagnostics.push(Diagnostic::warning(
                "altium.pcb.via-spans-not-written",
                "Via types are changed in the Layer Stack Manager.",
            ));
        }
    }
}

fn finish_changes(
    old: Option<&SurfaceFinish>,
    new: &SurfaceFinish,
    like: Option<&DocumentLayer>,
) -> Properties {
    let mut out = Properties::new();
    let text = |s: &str| Some(s.to_owned()).filter(|s| !s.is_empty());
    if old.map(|o| &o.material) != Some(&new.material) {
        out.push(("Material", "String", text(&new.material)));
    }
    if old.map(|o| &o.name) != Some(&new.name) {
        out.push(("Process", "String", text(&new.name)));
    }
    if old.map(|o| o.thickness) != Some(new.thickness) {
        let old_length = like.and_then(|l| l.get("Thickness"));
        let text = new.thickness.map(|t| length_text(t, old_length));
        out.push(("Thickness", "LengthValue", text));
    }
    if old.map(|o| o.color) != Some(new.color) {
        out.push(("Material.Color", TINT, new.color.map(tint)));
    }
    out
}

/// Checks what Altium's stack asks beside [`Stackup::check_change`], when layers are added or removed.
fn check_structure(
    board: &Board,
    old: &Stackup,
    new: &Stackup,
    places: &[Option<StackPlace>],
    fields: &Fields,
) -> Result<(), EditError> {
    let stacks = |f: &Field| {
        let key = f
            .key
            .strip_prefix("V9_SUBSTACK")
            .or_else(|| f.key.strip_prefix("LAYERSUBSTACK_V8_"));
        key.is_some_and(|k| {
            k.trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start_matches('_')
                == "ID"
        })
    };
    let v9 = fields
        .parts
        .iter()
        .filter(|f| stacks(f) && f.key.starts_with("V9_"))
        .count();
    let v8 = fields
        .parts
        .iter()
        .filter(|f| stacks(f) && f.key.starts_with("LAYERSUB"))
        .count();
    if v9.max(v8) > 1 {
        return Err(unsupported(
            "layers of a board with several stacks are added and removed in Altium only",
        ));
    }
    if places.iter().flatten().any(|p| p.id < 0) {
        return Err(unsupported(
            "this file is from an Altium version before 2013: save it with a current one before layers are added or removed",
        ));
    }
    let mut why = Vec::new();
    let coating = |e: &StackEntry| e.material != StackMaterial::Copper && !is_dielectric(e);
    for l in &new.layers {
        let e = &l.entry;
        if l.was.is_some() {
            continue;
        }
        if !matches!(
            e.material,
            StackMaterial::Copper | StackMaterial::Dielectric
        ) {
            why.push(format!(
                "{} cannot be added here: only copper, cores and prepregs can",
                e.name
            ));
        }
    }
    for (was, l) in old.layers.iter().enumerate() {
        if new.layers.iter().any(|n| n.was == Some(was)) {
            continue;
        }
        if coating(&l.entry) {
            why.push(format!(
                "{} cannot be removed: Altium has it on every board",
                l.entry.name
            ));
        }
        let Some(layer) = l
            .entry
            .layer
            .filter(|_| l.entry.material == StackMaterial::Copper)
        else {
            continue;
        };
        let used = board.items_on_copper(layer);
        if used > 0 {
            let items = if used == 1 { "item is" } else { "items are" };
            why.push(format!(
                "{} cannot be removed: {used} {items} on it. Move or delete them first",
                l.entry.name
            ));
        }
    }
    // The rows keep their ids, so the order of what stays is the one thing that cannot change.
    let kept: Vec<usize> = new.layers.iter().filter_map(|l| l.was).collect();
    if !kept.is_sorted() {
        why.push("Layers cannot change places".to_owned());
    }
    // A pair of drill layers is named by the words of the oldest files.
    let pairs: Vec<String> = fields
        .parts
        .iter()
        .filter(|f| {
            f.key.starts_with("LAYERPAIR") && (f.key.ends_with("LOW") || f.key.ends_with("HIGH"))
        })
        .map(|f| f.value().trim().to_ascii_uppercase())
        .collect();
    for (was, place) in places.iter().enumerate() {
        let gone = !new.layers.iter().any(|n| n.was == Some(was));
        let word = place.map(|p| match (p.id >> 16 & 0xFF, p.id & 0xFFFF) {
            (0, n) => format!("MID{}", n - 1),
            (1, n) => format!("PLANE{n}"),
            _ => String::new(),
        });
        let named =
            |w: &String| !w.is_empty() && pairs.iter().any(|p| p == w || p.ends_with(w.as_str()));
        if gone && word.as_ref().is_some_and(named) {
            why.push(format!(
                "{} cannot be removed: a drill pair uses it",
                old.layers[was].entry.name
            ));
        }
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(unsupported(why.join(". ")))
    }
}

fn copper_names(stack: &Stackup) -> impl Iterator<Item = &str> {
    stack
        .layers
        .iter()
        .filter(|l| l.was.is_some() && l.entry.material == StackMaterial::Copper)
        .map(|l| l.entry.name.as_str())
}

/// Gives the board of a `.PcbDoc` file the layer stack `new`, which is a changed [`Board::stack`] of the same file.
///
/// Thicknesses, materials and names change in place. Copper layers, cores and prepregs can be added, and removed when nothing
/// is on them; new copper is a signal layer. Tracks and pads stay on their layers. Everything else in the file
/// stays as it is, byte for byte.
///
/// # Errors
/// When the file is damaged, the stack cannot be built or cannot be written. Nothing is changed then.
pub fn change_stackup(
    file_name: &str,
    bytes: &[u8],
    new: &Stackup,
) -> Result<StackupChanged, EditError> {
    let cf = open(bytes)?;
    // Missing copper can make a layer look safe to remove.
    super::unbroken(&cf)?;
    let (snapshot, places) = read(file_name, &cf).map_err(EditError::Read)?;
    let old = snapshot.board.stack();
    let mut new = new.clone();
    new.renumber();
    let mut why = new.check_change(&old).err().unwrap_or_default();
    why.extend(STACKUP.issues(&new));
    if !why.is_empty() {
        let why: Vec<String> = why.into_iter().map(|issue| issue.text).collect();
        return Err(unsupported(why.join(". ")));
    }
    if old.assumed {
        return Err(unsupported(
            "the file has no layer stack that can be changed",
        ));
    }
    check_texts(&old, &new)?;
    let mut edit = Edit {
        cf: &cf,
        streams: std::collections::BTreeMap::new(),
    };
    let data = edit.get("Board6");
    let records = split_properties(&data).ok_or_else(|| damaged("Board6"))?;
    let (kind, record) = records.first().copied().ok_or_else(|| damaged("Board6"))?;
    let fields = Fields::new(record);
    let structure = new
        .layers
        .iter()
        .map(|l| l.was)
        .ne((0..old.layers.len()).map(Some));
    if structure {
        check_structure(&snapshot.board, &old, &new, &places.stack, &fields)?;
    }
    let mut change = Change {
        old: &old,
        new: &new,
        places: &places.stack,
        layer_ids: fields.properties(|key| key.ends_with("LAYERID")),
        fields,
        diagnostics: Vec::new(),
        structure,
    };
    let planned = change.plan()?;
    for (layer, planned) in new.layers.iter().zip(&planned) {
        let before = layer.was.and_then(|w| old.layers.get(w));
        if planned.is_none() && before.is_some_and(|b| b.entry != layer.entry) {
            return Err(unsupported(format!(
                "the file has only a color for {:?}, and no row that could be changed",
                layer.entry.layer.map_or_else(String::new, Layer::key)
            )));
        }
    }
    // The document looks at the rows as they were.
    change.change_document(&planned)?;
    change.change_rows(&planned);
    if structure {
        change.move_rows(&planned)?;
    }
    change.change_chain(&planned);
    change.note_losses();
    let mut diagnostics = std::mem::take(&mut change.diagnostics);
    if !structure && copper_names(&old).ne(copper_names(&new)) {
        diagnostics.push(Diagnostic::warning(
            "altium.pcb.rules-keep-layer-name",
            "Design rules that name a renamed layer keep the old name: look at them.",
        ));
    }
    let pours = snapshot.board.zones.iter().any(|z| z.keepout.is_none());
    if structure && pours {
        diagnostics.push(Diagnostic::warning(
            "altium.pcb.pours-not-filled",
            "Copper layers changed: repour the polygons in Altium Designer.",
        ));
    }

    let described = change.fields.get(stack_document::KEY).is_some();
    let changed = change.fields.bytes();
    if changed == record {
        let lost = new.lost_in(&old);
        diagnostics.extend(unwritten(&old, &new, described));
        diagnostics.extend(undescribed(&lost, &new, described));
        return Ok(StackupChanged {
            bytes: bytes.to_vec(),
            stack: old,
            lost,
            diagnostics,
        });
    }
    let record = changed;
    let length = u32::try_from(record.len()).unwrap_or(u32::MAX);
    if length > 0x00FF_FFFF {
        return Err(damaged("Board6"));
    }
    let mut out = (length | kind << 24).to_le_bytes().to_vec();
    out.extend_from_slice(&record);
    // What follows the first record stays.
    out.extend_from_slice(data.get(4 + records[0].1.len()..).unwrap_or_default());
    edit.set("Board6", out, 0);
    let bytes = edit.finish()?;
    let stack = verify(file_name, &bytes, &new, &snapshot.board)?;
    let lost = new.lost_in(&stack);
    diagnostics.extend(unwritten(&stack, &new, described));
    diagnostics.extend(undescribed(&lost, &new, described));
    Ok(StackupChanged {
        bytes,
        stack,
        lost,
        diagnostics,
    })
}

/// Refuses new names and materials with what separates the fields of a record: the rest would be read as other fields.
fn check_texts(old: &Stackup, new: &Stackup) -> Result<(), EditError> {
    for layer in &new.layers {
        let before = layer.was.and_then(|w| old.layers.get(w)).map(|l| &l.entry);
        let entry = &layer.entry;
        for (what, text, same) in [
            (
                "name",
                &entry.name,
                before.is_some_and(|b| b.name == entry.name),
            ),
            (
                "material",
                &entry.substance,
                before.is_some_and(|b| b.substance == entry.substance),
            ),
        ] {
            if !same && text.contains(['|', '\0', '\r', '\n']) {
                return Err(unsupported(format!(
                    "the {what} {text:?} has a character that separates fields in Altium's files: leave out | and line ends"
                )));
            }
        }
    }
    Ok(())
}

/// Notes what is still as it was in the file although it should have changed. The Layer Stack Manager has no layer
/// that is neither core nor prepreg, for one. `described` says that the file has its document.
fn unwritten(got: &Stackup, new: &Stackup, described: bool) -> Option<Diagnostic> {
    let mut lost = Vec::new();
    for (a, b) in got.layers.iter().zip(&new.layers) {
        let (a, b) = (&a.entry, &b.entry);
        // Without the document this is in a note already.
        let material = described || b.material != StackMaterial::Copper;
        let tangent = |e: &StackEntry| e.loss_tangent.filter(|v| *v > 0.0);
        for (what, differs) in [
            ("core or prepreg", a.kind != b.kind && is_dielectric(b)),
            (
                "material",
                material && a.substance.trim() != b.substance.trim(),
            ),
            (
                "dielectric constant",
                a.dielectric_constant != b.dielectric_constant,
            ),
            ("loss tangent", tangent(a) != tangent(b)),
        ] {
            if differs {
                lost.push(format!("{what} of {}", b.name));
            }
        }
    }
    let (a, b) = (got.plating.hole_wall, new.plating.hole_wall);
    let same = a == b || a.zip(b).is_some_and(|(a, b)| (a - b).abs() <= 3);
    if described && !same {
        lost.push("plating of holes".to_owned());
    }
    (!lost.is_empty()).then(|| {
        let text = format!(
            "Not changed, because the file has to say something here: {}. Look at them in the Layer Stack Manager.",
            lost.join("; ")
        );
        Diagnostic::warning("altium.pcb.stackup-not-changed", text)
    })
}

/// Tells which layers lost figures that the document could have: it does not list every coating. Without a document
/// there is a note already.
fn undescribed(lost: &[Lost], new: &Stackup, described: bool) -> Option<Diagnostic> {
    let layers = lost.iter().filter(|lost| {
        let p = &lost.properties;
        let texts = [&p.manufacturer, &p.description, &p.construction, &p.process];
        let figures = [p.resin_percent, p.frequency_hz, p.glass_transition_c];
        texts.iter().any(|t| t.is_some()) || figures.iter().any(Option::is_some)
    });
    let names: Vec<&str> = layers
        .filter_map(|lost| new.layers.get(lost.layer))
        .map(|l| l.entry.name.as_str())
        .collect();
    (described && !names.is_empty()).then(|| {
        let text = format!(
            "Not written, because the document of the Layer Stack Manager does not have these layers: the further properties of {}.",
            names.join(", ")
        );
        Diagnostic::warning(NOT_WRITTEN, text)
    })
}

/// Reads the result again and gives its stack, which must be the new one. The board must hold what it did.
fn verify(file_name: &str, bytes: &[u8], new: &Stackup, old: &Board) -> Result<Stackup, EditError> {
    let cf = open(bytes)?;
    let (snapshot, _) = read(file_name, &cf).map_err(EditError::Read)?;
    let got = snapshot.board.stack();
    let same = got.layers.len() == new.layers.len()
        && got.layers.iter().zip(&new.layers).all(|(a, b)| {
            let (a, b) = (&a.entry, &b.entry);
            // Altium's lengths have steps of 2.54 nm.
            (a.thickness - b.thickness).abs() <= 3
                && a.material == b.material
                && a.name == b.name
                // Copper has none in the file.
                && (a.dielectric_constant == b.dielectric_constant
                    || b.material == StackMaterial::Copper)
                && (b.layer.is_none() || a.layer == b.layer)
        });
    let count = |b: &Board| {
        let items = [b.tracks.len(), b.vias.len(), b.pads.len(), b.zones.len()];
        (items, b.graphics.len(), b.components.len())
    };
    if same && count(&snapshot.board) == count(old) {
        Ok(got)
    } else {
        Err(unsupported(
            "the changed file does not read back as planned; the board is as before",
        ))
    }
}
