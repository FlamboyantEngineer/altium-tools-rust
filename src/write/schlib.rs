//! Writes symbols into an Altium `.SchLib` symbol library.
//!
//! Records follow the layouts [`crate::sch::read_schlib`] parses and the order Altium saves
//! them in. A symbol names its footprint through an implementation record, so Altium finds the
//! footprint by name in the installed or project libraries. A simulation model works the same way: its
//! text goes into an `.mdl` (`.model`) or `.ckt` (`.subckt`) file of that name in the project.
//!
//! Every text uses the library's first font. Images, text boxes and polygon holes are not
//! written, and symbols are written where they are; each is reported.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use ecad_model::Diagnostic;
use ecad_model::geometry::{Color, Coord, Fill, HAlign, Point, Shape, Text, TextStyle, VAlign};
use ecad_model::schematic::{
    FieldRole, Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, SimModel,
};

use super::{Written, bezier_points, block, clean, puti, spelled, unique_id};
use crate::compound_writer::{StorageNames, Writer, same_name};
use crate::props::to_windows_1252;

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

/// The library header of a new library, up to its component list. Font 1 is the system font,
/// which pins and the texts written here use.
const HEADER: &str = "|MinorVersion=9|FontIdCount=1|Size1=10|FontName1=Times New Roman|UseMBCS=T|IsBOC=T|SheetStyle=9|BorderOn=T|SheetNumberSpaceSize=12|AreaColor=16317695|SnapGridOn=T|SnapGridSize=10|VisibleGridOn=T|VisibleGridSize=10|CustomX=18000|CustomY=18000|UseCustomSheet=T|ReferenceZonesOn=T|Display_Unit=0";

/// Property text of one record: `|Key=Value…` without the closing NUL.
#[derive(Default)]
pub(super) struct Record(pub(super) Vec<u8>);

impl Record {
    fn new(kind: u8) -> Self {
        Self::default().with("RECORD", kind)
    }

    /// Adds a property. Text outside Windows-1252 also gets Altium's UTF-8 form.
    pub(super) fn with(mut self, key: &str, value: impl std::fmt::Display) -> Self {
        let value = clean(&value.to_string());
        if !value.is_ascii() {
            self.0.extend_from_slice(b"|%UTF8%");
            self.0.extend_from_slice(key.as_bytes());
            self.0.push(b'=');
            self.0.extend_from_slice(value.as_bytes());
        }
        self.0.push(b'|');
        self.0.extend_from_slice(key.as_bytes());
        self.0.push(b'=');
        // Altium keeps a bar inside a value as a broken bar, which it saves as 0x8E.
        let bar = |b: u8| if b == 0xA6 { 0x8E } else { b };
        self.0.extend(to_windows_1252(&value).into_iter().map(bar));
        self
    }

    /// Adds a coordinate in schematic units, with the fraction Altium keeps beside it. Zero is
    /// left out, as Altium does.
    fn length(self, key: &str, nm: Coord) -> Self {
        let hundred_thousandths = (nm as f64 * 100_000.0 / UNIT as f64).round() as i64;
        let (whole, rest) = (hundred_thousandths / 100_000, hundred_thousandths % 100_000);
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
        self = self.with("LocationCount", points.len());
        for (i, p) in points.iter().enumerate() {
            self = self
                .length(&format!("X{}", i + 1), p.x)
                .length(&format!("Y{}", i + 1), p.y);
        }
        self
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

/// Whether `s` was read from an Altium file: that reader calls the designator field
/// `Designator`, KiCad's calls it `Reference`.
fn from_altium(s: &SchSymbol) -> bool {
    let mut fields = s.fields.iter();
    fields
        .find(|f| f.role == FieldRole::Reference)
        .is_some_and(|f| f.name == "Designator")
}

/// `name` without a KiCad library prefix. In Altium's own names a colon is a character like
/// any other.
pub(super) fn bare<'a>(s: &SchSymbol, name: &'a str) -> &'a str {
    match name.rsplit_once(':') {
        Some((_, rest)) if !from_altium(s) => rest,
        _ => name,
    }
}

/// The name a symbol gets in a library.
pub(super) fn symbol_name(s: &SchSymbol) -> &str {
    let name = bare(s, &s.lib_id);
    // A storage and the lists need a name.
    if name.is_empty() { "Unnamed" } else { name }
}

/// The description in Altium's component record.
const COMPONENT_DESCRIPTION: &str = "COMPONENTDESCRIPTION";

fn description(s: &SchSymbol) -> &str {
    [COMPONENT_DESCRIPTION, "Description", "description"]
        .iter()
        .find_map(|k| s.properties.get(*k))
        .map_or("", String::as_str)
}

/// One symbol as its `Data` stream.
pub(super) struct Component {
    pub data: Vec<u8>,
    /// Records in `data`.
    pub records: usize,
    pub diagnostics: Vec<Diagnostic>,
    /// What was left out, and how often.
    skipped: BTreeMap<&'static str, usize>,
}

impl Component {
    /// Writes `symbol` under `name`.
    pub fn new(symbol: &SchSymbol, name: &str) -> Self {
        let mut out = Self {
            data: Vec::new(),
            records: 0,
            diagnostics: Vec::new(),
            skipped: BTreeMap::new(),
        };
        out.write(symbol, name);
        for (what, n) in &out.skipped {
            out.diagnostics.push(Diagnostic::warning(
                "altium.lib.not-written",
                format!("{name}: {n} {what} not written"),
            ));
        }
        out
    }

    /// The records of the footprint and the simulation model of `symbol`, to follow the
    /// `records` of a symbol whose list of models is record `list`, or which has none.
    pub fn models(symbol: &SchSymbol, list: Option<usize>, records: usize) -> Vec<u8> {
        let mut out = Self {
            data: Vec::new(),
            records,
            diagnostics: Vec::new(),
            skipped: BTreeMap::new(),
        };
        out.implementations(symbol, symbol_name(symbol), list);
        out.data
    }

    fn skip(&mut self, what: &'static str, n: usize) {
        if n > 0 {
            *self.skipped.entry(what).or_default() += n;
        }
    }

    fn text(&mut self, r: Record) {
        let mut bytes = r.0;
        bytes.push(0);
        block(&mut self.data, &bytes);
        self.records += 1;
    }

    fn write(&mut self, s: &SchSymbol, name: &str) {
        self.skip("image(s)", s.images.len());
        self.skip("text box(es)", s.text_boxes.len());
        let turned = s.rotation.rem_euclid(360.0) != 0.0 || s.mirror_x || s.mirror_y;
        self.skip(
            "placement(s) other than the origin (items stay where they are)",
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
        let mut rounded = 0;
        for (unit, graphics, pins) in units {
            let mut drawings: Vec<Record> = graphics.iter().map(graphic).collect();
            for g in graphics {
                if let Shape::Polygon(p) = &g.shape {
                    self.skip("polygon hole(s)", p.holes.len());
                }
            }
            if unit == s.unit.max(1) {
                // Texts of the body are fields without a name.
                let texts = s.fields.iter().filter(|f| f.name.is_empty());
                for t in texts.map(|f| &f.text).filter(|t| t.visible) {
                    self.skip("line break(s) in texts", t.text.matches('\n').count());
                    drawings.push(placed(Record::new(4), t).with("Text", &t.text));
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
            for p in pins {
                // Altium joins pins whose ends meet, but leaves a hidden one unconnected
                // unless it names a net. A pin under another is written visible, with only
                // its name and number hidden.
                let joined = p.hidden
                    && p.hidden_net.is_none()
                    && pins.iter().any(|q| !q.hidden && q.position == p.position);
                let shown = Pin {
                    hidden: false,
                    show_name: false,
                    show_number: false,
                    ..p.clone()
                };
                let (record, exact) = pin(if joined { &shown } else { p }, unit);
                // The record kind sits in the length's top byte: 1 is a binary pin.
                super::put32(&mut self.data, record.len() as u32 | 1 << 24);
                self.data.extend_from_slice(&record);
                self.records += 1;
                rounded += usize::from(!exact);
                index += 1;
            }
        }
        if rounded > 0 {
            self.diagnostics.push(Diagnostic::warning(
                "altium.lib.pin-rounded",
                format!(
                    "{name}: {rounded} pin(s) moved to the 10 mil grid or with characters \
                     Altium pins cannot hold"
                ),
            ));
        }
        self.fields(s, name);
        self.implementations(s, name, None);
    }

    fn fields(&mut self, s: &SchSymbol, name: &str) {
        let field = |key: &str| s.fields.iter().find(|f| f.name == key).map(|f| &f.text);
        let place = |r: Record, key: &str| {
            let r = r.with("IndexInSheet", -1).with("OwnerPartId", -1);
            match field(key) {
                Some(t) if t.visible => placed(r, t),
                Some(t) => placed(r, t).with("IsHidden", "T"),
                None => r
                    .with("Color", TEXT_COLOR)
                    .with("FontID", 1)
                    .with("IsHidden", "T"),
            }
        };
        let altium = from_altium(s);
        let (reference, value) = if altium {
            ("Designator", "Comment")
        } else {
            ("Reference", "Value")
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
                "Description" => !s.properties.contains_key(COMPONENT_DESCRIPTION),
                "Reference" | "Value" | "Footprint" => !altium,
                // The ki_ keys are KiCad's own.
                _ => key.starts_with("ki_"),
            };
            if known || value.is_empty() {
                continue;
            }
            // Altium has one of each, written above.
            let own = [("Designator", &s.designator), ("Comment", &s.value)];
            if let Some((_, written)) = own.iter().find(|(n, _)| key.eq_ignore_ascii_case(n)) {
                let what = "field(s) with a name Altium reserves (Designator, Comment)";
                self.skip(what, usize::from(*written != value));
                continue;
            }
            self.text(
                place(Record::new(41), key)
                    .with("Text", value)
                    .with("Name", key)
                    .with("UniqueID", unique_id(&format!("{name}/{key}"))),
            );
        }
    }

    /// The list of models: the footprint and the simulation model, each current for its type.
    fn implementations(&mut self, s: &SchSymbol, name: &str, list: Option<usize>) {
        let list = list.unwrap_or_else(|| {
            self.text(Record::new(44));
            self.records - 1
        });
        if let Some(footprint) = s.footprint.as_deref().filter(|f| !f.is_empty()) {
            let footprint = bare(s, footprint);
            let own = self.records;
            self.text(
                Record::new(45)
                    .with("OwnerIndex", list)
                    .with("IndexInSheet", -1)
                    .with("ModelName", footprint)
                    .with("ModelType", "PCBLIB")
                    .with("DatafileCount", 1)
                    .with("ModelDatafileEntity0", footprint)
                    .with("ModelDatafileKind0", "PCBLib")
                    .with("IsCurrent", "T")
                    .with("UniqueID", unique_id(&format!("{name}/footprint"))),
            );
            self.text(Record::new(46).with("OwnerIndex", own));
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
        self.text(
            Record::new(45)
                .with("OwnerIndex", list)
                .with("IndexInSheet", -1)
                .with("Description", &m.description)
                .with("ModelName", name)
                .with("ModelType", "SIM")
                .with("IsCurrent", "T")
                .with("UniqueID", unique_id(&format!("{symbol}/simulation"))),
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
            netlist.push_str(" #¦PARAMS:¦");
        }
        for (k, _) in named {
            let _ = write!(netlist, " ?{k}¦{k}=@{k}¦");
        }
        let mut all = vec![
            ("Kind", kind),
            ("SubKind", sub_kind),
            ("Spice Prefix", prefix),
            ("Netlist", netlist.as_str()),
        ];
        all.extend(params);
        for (key, value) in all {
            self.text(
                Record::new(41)
                    .with("OwnerIndex", parameters)
                    .with("IndexInSheet", -1)
                    .with("OwnerPartId", -1)
                    .with("Color", TEXT_COLOR)
                    .with("FontID", 1)
                    .with("IsHidden", "T")
                    .with("Text", value)
                    .with("Name", key)
                    .with("UniqueID", unique_id(&format!("{symbol}/simulation/{key}"))),
            );
        }
    }
}

/// A new hidden parameter of `symbol`.
pub(super) fn parameter(symbol: &str, key: &str, value: &str) -> Record {
    Record::new(41)
        .with("IndexInSheet", -1)
        .with("OwnerPartId", -1)
        .with("Color", TEXT_COLOR)
        .with("FontID", 1)
        .with("IsHidden", "T")
        .with("Text", value)
        .with("Name", key)
        .with("UniqueID", unique_id(&format!("{symbol}/{key}")))
}

/// Altium's SPICE prefix, model kind and sub-kind of a model type.
fn simulation_kind(kind: &str) -> (&'static str, &'static str, &'static str) {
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

/// Adds the place and look of a text.
fn placed(r: Record, t: &Text) -> Record {
    let r = r.point("Location", t.position);
    let r = match justification(&t.style) {
        0 => r,
        j => r.with("Justification", j),
    };
    let r = match (t.rotation.rem_euclid(360.0) / 90.0).round() as u8 % 4 {
        0 => r,
        quarter => r.with("Orientation", quarter),
    };
    r.with("Color", t.style.color.map_or(TEXT_COLOR, color))
        .with("FontID", 1)
}

fn color(c: Color) -> u32 {
    u32::from(c.b) << 16 | u32::from(c.g) << 8 | u32::from(c.r)
}

/// The record of one body graphic, without its place in the symbol.
fn graphic(g: &SchGraphic) -> Record {
    let line = g.stroke.color.map_or(BODY_LINE, color);
    let style = |r: Record| {
        // Altium's line widths: smallest, small, medium and large.
        let r = match g.stroke.width {
            w if w <= 0 => r,
            w if w <= 381_000 => r.with("LineWidth", 1),
            w if w <= 762_000 => r.with("LineWidth", 2),
            _ => r.with("LineWidth", 3),
        };
        r.with("Color", line)
    };
    let area = |r: Record| match g.fill {
        Fill::None => style(r),
        Fill::Background => style(r).with("AreaColor", BODY_FILL).with("IsSolid", "T"),
        Fill::Outline => style(r).with("AreaColor", line).with("IsSolid", "T"),
        Fill::Color(c) => style(r).with("AreaColor", color(c)).with("IsSolid", "T"),
    };
    let polyline = |points: &[Point]| style(Record::new(6)).points(points);
    let arc = |center: Point, radius: Coord, from: f64, to: f64| {
        style(Record::new(12))
            .point("Location", center)
            .length("Radius", radius)
            .with("StartAngle", format!("{from:.3}"))
            .with("EndAngle", format!("{to:.3}"))
    };
    match &g.shape {
        Shape::Line { start, end } => style(Record::new(13))
            .point("Location", *start)
            .point("Corner", *end),
        Shape::Polyline { points } => {
            let closed = points.len() > 3 && points.first() == points.last();
            if closed && !matches!(g.fill, Fill::None) {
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
                area(Record::new(14))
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
            // Altium arcs run counter-clockwise.
            let from = start_angle + sweep.min(0.0);
            let normal = ecad_model::geometry::normalize_degrees;
            arc(*center, *radius, normal(from), normal(from + sweep.abs()))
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
    }
}

/// The binary pin record, and whether it holds the pin exactly.
pub(super) fn pin(p: &Pin, unit: u32) -> (Vec<u8>, bool) {
    let outward = (p.direction + 180.0).rem_euclid(360.0);
    let quarter = (outward / 90.0).round() as u8 % 4;
    let mut exact = p.position.x % UNIT == 0 && p.position.y % UNIT == 0 && p.length % UNIT == 0;
    let grid = |v: Coord| (v as f64 / UNIT as f64).round() as i64;
    let length = grid(p.length).max(0);
    // Altium places a pin by its end at the body.
    let (dx, dy) = [(1, 0), (0, 1), (-1, 0), (0, -1)][usize::from(quarter)];
    let x = grid(p.position.x) - dx * length;
    let y = grid(p.position.y) - dy * length;
    // The record holds 16-bit numbers; a pin past the sheet's reach stops at the edge.
    let place = [length, x, y].map(|v| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
    exact &= place.map(i64::from) == [length, x, y];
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
    let flags = quarter
        | if p.hidden { 0x04 } else { 0 }
        | if p.show_name { 0x08 } else { 0 }
        | if p.show_number { 0x10 } else { 0 }
        | 0x20;
    let mut out = Vec::new();
    puti(&mut out, 2);
    out.push(0);
    out.extend_from_slice(&(unit as u16).to_le_bytes());
    out.extend_from_slice(&[0, inner_edge, outer_edge, 0, outer]);
    // No description, then a byte Altium always sets.
    out.extend_from_slice(&[0, 1, electrical, flags]);
    for v in place {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&p.color.map_or(0, color).to_le_bytes());
    for text in [overbar(&p.name), p.number.clone()] {
        let mut bytes = to_windows_1252(&clean(&text));
        exact &= spelled(&text) && bytes.len() <= 255;
        bytes.truncate(255);
        out.push(bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
    // An empty swap id for the part and pin.
    out.extend_from_slice(b"\0\x03|&|\0");
    (out, exact)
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
    let mut cf = Writer::new();
    let mut diagnostics = Vec::new();
    let mut taken = StorageNames::new(super::SCHLIB_ENTRIES);
    let mut keys = Vec::new();
    let mut list = Record::default().with("CompCount", symbols.len());
    // Altium counts the header too.
    let mut weight = 1;
    // Every name asked for, with the suffix to try when it is asked for again.
    let names = symbols.iter().map(|s| clean(symbol_name(s)));
    let mut used: HashMap<String, usize> = names.clone().map(|n| (n, 0)).collect();
    for (i, (s, wanted)) in symbols.iter().zip(names).enumerate() {
        let mut n = used.get(&wanted).copied().unwrap_or(0);
        let mut name = wanted.clone();
        while n > 0 && used.contains_key(&name) {
            name = format!("{wanted}~{n}");
            n += 1;
        }
        used.insert(name.clone(), 1);
        used.insert(wanted.clone(), n.max(1));
        if name != wanted {
            diagnostics.push(Diagnostic::warning(
                "altium.lib.name-changed",
                format!("{wanted}: another symbol of this name is written as {name}"),
            ));
        }
        let storage = taken.give(&name);
        let c = Component::new(s, &name);
        weight += c.records;
        list = entry(list, i, s, &name);
        diagnostics.extend(c.diagnostics);
        cf.add_stream(&format!("{storage}/Data"), c.data);
        if storage != name {
            keys.push((name, storage));
        }
    }
    let id = if options.unique_id.is_empty() {
        unique_id(&taken.given.join("/"))
    } else {
        options.unique_id.clone()
    };
    let mut header = Record::default()
        .with(
            "HEADER",
            "Protel for Windows - Schematic Library Editor Binary File Version 5.0",
        )
        .with("Weight", weight)
        .with("UniqueID", id)
        .0;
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
    Written {
        bytes: cf.finish(),
        diagnostics,
    }
}

/// Adds symbol number `i`, called `name`, to a header's component list.
fn entry(r: Record, i: usize, s: &SchSymbol, name: &str) -> Record {
    let r = r.with(&format!("LibRef{i}"), name);
    let r = match description(s) {
        "" => r,
        d => r.with(&format!("CompDescr{i}"), d),
    };
    let parts = s.other_units.iter().map(|u| u.unit).max().unwrap_or(1);
    r.with(&format!("PartCount{i}"), parts.max(s.unit) + 1)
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

/// The library header `old` with `symbol` added to its component list as `name`, or in the
/// place of the entry called `old_name`. `records` is how many records the library gained.
pub(super) fn updated_header(
    old: &[u8],
    symbol: &SchSymbol,
    name: &str,
    old_name: &str,
    records: i64,
) -> Option<Vec<u8>> {
    let len = u32::from_le_bytes(old.get(..4)?.try_into().ok()?) as usize;
    let text = old.get(4..4 + len)?;
    let rest = &old[4 + len..];
    let text = text.strip_suffix(b"\0").unwrap_or(text);
    let props: Vec<(&[u8], &[u8])> = text
        .split(|&b| b == b'|')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let at = p.iter().position(|&b| b == b'=').unwrap_or(p.len());
            (&p[..at], p.get(at + 1..).unwrap_or_default())
        })
        .collect();
    let number = |key: &str| {
        props
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key.as_bytes()))
            .and_then(|(_, v)| std::str::from_utf8(v).ok()?.trim().parse::<i64>().ok())
    };
    let count = usize::try_from(number("CompCount").unwrap_or(0)).ok()?;
    count.checked_add(1)?;
    let parsed = crate::props::Props::parse(text);
    // The count comes from the file; the record cannot list more than its keys.
    let place = (0..count.min(parsed.len()))
        .find(|i| same_name(parsed.str(&format!("LIBREF{i}")), old_name))
        .unwrap_or(count);
    // The keys rewritten below, in both spellings.
    let mut dropped = vec!["CompCount".to_owned(), "Weight".to_owned()];
    for key in ["LibRef", "CompDescr", "PartCount"] {
        dropped.push(format!("{key}{place}"));
        dropped.push(format!("%UTF8%{key}{place}"));
    }
    let mut out = Record::default();
    for (key, value) in &props {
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
            out.0.push(b'=');
            out.0.extend_from_slice(value);
        }
    }
    if number("CompCount").is_none() {
        out = out.with("CompCount", count.max(place + 1));
    }
    out = entry(out, place, symbol, name);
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
        put_names(&mut bytes, &rest[4..], |n| {
            Some(if n == old_name { name.to_owned() } else { n })
        });
    } else {
        super::put32(&mut bytes, listed.checked_add(1)?);
        bytes.extend_from_slice(&rest[4..]);
        block(&mut bytes, &super::pascal(name));
    }
    Some(bytes)
}

/// Writes the names after a header's text, each as `keep` gives it.
fn put_names(out: &mut Vec<u8>, names: &[u8], keep: impl Fn(String) -> Option<String>) {
    let mut list = Vec::new();
    let mut count = 0;
    for b in super::update::blocks(names) {
        if let Some(n) = keep(super::update::pascal_text(b)) {
            block(&mut list, &super::pascal(&n));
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
    let parsed = crate::props::Props::parse(text);
    let count = usize::try_from(parsed.int("COMPCOUNT")?).ok()?;
    let place = (0..count.min(parsed.len())).find(|i| parsed.str(&format!("LIBREF{i}")) == name)?;
    let mut out = Record::default();
    for field in text
        .split(|&b| b == b'|' || b == 0)
        .filter(|f| !f.is_empty())
    {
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
            let weight = parsed.int("WEIGHT").unwrap_or(0) - records;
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
    }
    out.0.push(0);
    let mut bytes = Vec::new();
    block(&mut bytes, &out.0);
    if let Some(names) = rest.get(4..) {
        put_names(&mut bytes, names, |n| (n != name).then_some(n));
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
