//! Writes symbols into an Altium `.SchLib` symbol library.
//!
//! Records follow the layouts [`crate::sch::read_schlib`] parses and the order Altium saves
//! them in. A symbol names its footprint through an implementation record, so Altium finds the
//! footprint by name in the installed or project libraries. A simulation model works the same way: its
//! text goes into an `.mdl` (`.model`) or `.ckt` (`.subckt`) file of that name in the project.

use std::fmt::Write as _;

use ecad_model::Diagnostic;
use ecad_model::geometry::{Color, Coord, Fill, HAlign, Point, Shape, TextStyle, VAlign};
use ecad_model::schematic::{Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, SimModel};

use super::{Written, bezier_points, block, puti, storage_name};
use crate::compound_writer::Writer;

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
        self.0.extend(windows_1252(&value).0.into_iter().map(bar));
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

fn clean(value: &str) -> String {
    value.replace(['|', '\0', '\r', '\n'], " ")
}

/// `text` in Windows-1252, and whether every character has a place there.
fn windows_1252(text: &str) -> (Vec<u8>, bool) {
    let mut all = true;
    let bytes = text
        .chars()
        .map(|c| match c {
            '\0'..='\u{7f}' | '\u{a0}'..='\u{ff}' => c as u8,
            // Greek mu and the ohm and kelvin signs' lookalikes that parts lists use.
            '\u{3bc}' => 0xB5,
            '€' => 0x80,
            '…' => 0x85,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            '™' => 0x99,
            _ => {
                all = false;
                b'?'
            }
        })
        .collect();
    (bytes, all)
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

/// An id of eight capital letters, the same for the same `seed`.
fn unique_id(seed: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    (0..8)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h = (h / 26) ^ (h << 40);
            c
        })
        .collect()
}

/// The name a symbol gets in a library: without a KiCad library prefix.
pub(super) fn symbol_name(s: &SchSymbol) -> &str {
    s.lib_id
        .rsplit_once(':')
        .map_or(s.lib_id.as_str(), |(_, n)| n)
}

fn description(s: &SchSymbol) -> &str {
    ["Description", "description"]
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
}

impl Component {
    pub fn new(symbol: &SchSymbol) -> Self {
        let mut out = Self {
            data: Vec::new(),
            records: 0,
            diagnostics: Vec::new(),
        };
        out.write(symbol);
        out
    }

    /// The records of the footprint and the simulation model of `symbol`, to follow the
    /// `records` of a symbol whose list of models is record `list`, or which has none.
    pub fn models(symbol: &SchSymbol, list: Option<usize>, records: usize) -> Vec<u8> {
        let mut out = Self {
            data: Vec::new(),
            records,
            diagnostics: Vec::new(),
        };
        out.implementations(symbol, list);
        out.data
    }

    fn text(&mut self, r: Record) {
        let mut bytes = r.0;
        bytes.push(0);
        block(&mut self.data, &bytes);
        self.records += 1;
    }

    fn write(&mut self, s: &SchSymbol) {
        let name = symbol_name(s);
        let mut units = vec![(s.unit.max(1), &s.graphics, &s.pins)];
        units.extend(s.other_units.iter().map(|u| (u.unit, &u.graphics, &u.pins)));
        units.sort_by_key(|u| u.0);
        let parts = units.last().map_or(1, |u| u.0);
        let pins: usize = units.iter().map(|u| u.2.len()).sum();
        let mut r = Record::new(1).with("LibReference", name);
        if !description(s).is_empty() {
            r = r.with("ComponentDescription", description(s));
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
            for g in graphics {
                for r in graphic(g) {
                    let id = unique_id(&format!("{name}/{index}"));
                    let r = r
                        .with("IsNotAccesible", "T")
                        .with("IndexInSheet", index)
                        .with("OwnerPartId", unit)
                        .with("UniqueID", id);
                    self.text(r);
                    index += 1;
                }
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
        self.fields(s);
        self.implementations(s, None);
    }

    fn fields(&mut self, s: &SchSymbol) {
        let name = symbol_name(s);
        let field = |key: &str| s.fields.iter().find(|f| f.name == key).map(|f| &f.text);
        let place = |r: Record, key: &str| {
            let r = r
                .with("IndexInSheet", -1)
                .with("OwnerPartId", -1)
                .with("Color", TEXT_COLOR)
                .with("FontID", 1);
            match field(key) {
                Some(t) => {
                    let r = r.point("Location", t.position);
                    let r = match justification(&t.style) {
                        0 => r,
                        j => r.with("Justification", j),
                    };
                    if t.visible {
                        r
                    } else {
                        r.with("IsHidden", "T")
                    }
                }
                None => r.with("IsHidden", "T"),
            }
        };
        let designator = if s.designator.ends_with('?') {
            s.designator.clone()
        } else {
            format!("{}?", s.designator)
        };
        self.text(
            place(Record::new(34), "Reference")
                .with("Text", designator)
                .with("Name", "Designator")
                .with("ReadOnlyState", 1)
                .with("UniqueID", unique_id(&format!("{name}/Designator"))),
        );
        self.text(
            place(Record::new(41), "Value")
                .with("Text", &s.value)
                .with("Name", "Comment")
                .with("UniqueID", unique_id(&format!("{name}/Comment"))),
        );
        for (key, value) in &s.properties {
            // The description is part of the component record; the ki_ keys are KiCad's own.
            if value.is_empty()
                || matches!(
                    key.as_str(),
                    "Reference" | "Value" | "Footprint" | "Description" | "description"
                )
                || key.starts_with("ki_")
            {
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
    fn implementations(&mut self, s: &SchSymbol, list: Option<usize>) {
        let list = list.unwrap_or_else(|| {
            self.text(Record::new(44));
            self.records - 1
        });
        if let Some(footprint) = s.footprint.as_deref().filter(|f| !f.is_empty()) {
            let footprint = footprint.rsplit_once(':').map_or(footprint, |(_, n)| n);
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
                    .with(
                        "UniqueID",
                        unique_id(&format!("{}/footprint", symbol_name(s))),
                    ),
            );
            self.text(Record::new(46).with("OwnerIndex", own));
            self.text(Record::new(48).with("OwnerIndex", own));
        }
        if let Some(m) = &s.simulation {
            self.simulation(m, list, symbol_name(s));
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

fn color(c: Color) -> u32 {
    u32::from(c.b) << 16 | u32::from(c.g) << 8 | u32::from(c.r)
}

/// The records of one body graphic, without their place in the symbol.
fn graphic(g: &SchGraphic) -> Vec<Record> {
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
    vec![match &g.shape {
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
    }]
}

/// The binary pin record, and whether it holds the pin exactly.
pub(super) fn pin(p: &Pin, unit: u32) -> (Vec<u8>, bool) {
    let outward = (p.direction + 180.0).rem_euclid(360.0);
    let quarter = (outward / 90.0).round() as u8 % 4;
    let mut exact = p.position.x % UNIT == 0 && p.position.y % UNIT == 0 && p.length % UNIT == 0;
    let grid = |v: Coord| (v as f64 / UNIT as f64).round() as i16;
    let length = grid(p.length).max(0);
    // Altium places a pin by its end at the body.
    let (dx, dy) = [(1, 0), (0, 1), (-1, 0), (0, -1)][usize::from(quarter)];
    let x = grid(p.position.x) - dx * length;
    let y = grid(p.position.y) - dy * length;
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
    for v in [length, x, y] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&p.color.map_or(0, color).to_le_bytes());
    for text in [overbar(&p.name), p.number.clone()] {
        let (mut bytes, all) = windows_1252(&clean(&text));
        exact &= all && bytes.len() <= 255;
        bytes.truncate(255);
        out.push(bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
    // An empty swap id for the part and pin.
    out.extend_from_slice(b"\0\x03|&|\0");
    (out, exact)
}

/// Writes a library of `symbols`, each as [`crate::sch::read_schlib`] reads it: at the origin,
/// showing its first unit, the others in `other_units`.
pub fn schlib(symbols: &[SchSymbol], options: &SymbolLibraryOptions) -> Written {
    let mut cf = Writer::new();
    let mut diagnostics = Vec::new();
    let mut taken = Vec::new();
    let mut keys = Vec::new();
    let mut list = Record::default().with("CompCount", symbols.len());
    let mut weight = 0;
    for (i, s) in symbols.iter().enumerate() {
        let name = symbol_name(s);
        let storage = storage_name(name, &mut taken);
        let c = Component::new(s);
        weight += c.records;
        list = entry(list, i, s);
        diagnostics.extend(c.diagnostics);
        cf.add_stream(&format!("{storage}/Data"), c.data);
        if storage != name {
            keys.push((name.to_owned(), storage));
        }
    }
    let id = if options.unique_id.is_empty() {
        unique_id(&taken.join("/"))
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

/// Adds symbol number `i` to a header's component list.
fn entry(r: Record, i: usize, s: &SchSymbol) -> Record {
    let r = r.with(&format!("LibRef{i}"), symbol_name(s));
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

/// The library header `old` with `symbol` added to its component list, or in the place of the
/// entry called `name`. `records` is how many records the library gained.
pub(super) fn updated_header(
    old: &[u8],
    name: &str,
    symbol: &SchSymbol,
    records: i64,
) -> Option<Vec<u8>> {
    let len = u32::from_le_bytes(old.get(..4)?.try_into().ok()?) as usize;
    let text = old.get(4..4 + len)?;
    let rest = &old[4 + len..];
    let text = text.strip_suffix(b"\0").unwrap_or(text);
    let new_name = symbol_name(symbol);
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
    let parsed = crate::props::Props::parse(text);
    let place = (0..count)
        .find(|i| parsed.str(&format!("LIBREF{i}")).eq_ignore_ascii_case(name))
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
            let weight = number("Weight").unwrap_or(0) + records;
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
    out = entry(out, place, symbol);
    out.0.push(0);
    let mut bytes = Vec::new();
    block(&mut bytes, &out.0);
    if rest.is_empty() {
        return Some(bytes);
    }
    // Some versions repeat the names after the text: a count and one block each.
    let listed = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
    if place < count && name == new_name {
        bytes.extend_from_slice(rest);
    } else if place < count {
        put_names(&mut bytes, &rest[4..], |n| {
            Some(if n == name { new_name.to_owned() } else { n })
        });
    } else {
        super::put32(&mut bytes, listed + 1);
        bytes.extend_from_slice(&rest[4..]);
        block(&mut bytes, &super::pascal(new_name));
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
    let place = (0..count).find(|i| parsed.str(&format!("LIBREF{i}")) == name)?;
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
