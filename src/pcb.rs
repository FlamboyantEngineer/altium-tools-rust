//! Reads `.PcbDoc` boards and `.PcbLib` footprint libraries.
//!
//! A PCB document is an OLE compound file. Property-list streams (`Board6`, `Nets6`,
//! `Components6`, `Polygons6`, `Models`) hold `|KEY=VALUE|` records; primitive streams (`Pads6`,
//! `Tracks6`, `Arcs6`, `Vias6`, `Texts6`, `Fills6`, `ShapeBasedRegions6`, `ComponentBodies6`) hold
//! binary records. Lengths are stored in units of 1/10 000 mil.

use std::collections::HashMap;
use std::io::Read as _;

use ecad_model::board::{
    Board, BoardText, Component, ComponentId, Drill, Graphic, Model3d, ModelFormat, ModelSource,
    NetId, Pad, PadCopper, PadKind, PadShape, TextRole, Track, Via, Zone,
};
use ecad_model::geometry::{
    Contour, Coord, HAlign, PathSegment, Point, Point3, Polygon, Shape, Size, Stroke, Text,
    TextMetrics, TextStyle, VAlign, normalize_degrees,
};
use ecad_model::layer::{
    DEFAULT_BOARD_THICKNESS, Layer, LayerInfo, LayerSpan, Side, StackEntry, StackMaterial,
};
use ecad_model::{Design, Diagnostic, SourceFormat};

use crate::Error;
use crate::binary::{Cursor, utf16_z};
use crate::compound::Compound;
use crate::props::{Props, parse_length, records};

/// Converts Altium internal units (1/10 000 mil) to nanometres.
pub fn units(v: i64) -> Coord {
    crate::props::snap_nm(v as f64 * 2.54)
}

/// Primitive record types in binary streams.
mod kind {
    pub const ARC: u8 = 1;
    pub const PAD: u8 = 2;
    pub const VIA: u8 = 3;
    pub const TRACK: u8 = 4;
    pub const TEXT: u8 = 5;
    pub const FILL: u8 = 6;
    pub const REGION: u8 = 11;
    pub const BODY: u8 = 12;
}

/// Legacy one-byte layer numbers.
mod legacy {
    pub const TOP: u8 = 1;
    pub const BOTTOM: u8 = 32;
    pub const TOP_OVERLAY: u8 = 33;
    pub const BOTTOM_OVERLAY: u8 = 34;
    pub const TOP_PASTE: u8 = 35;
    pub const BOTTOM_PASTE: u8 = 36;
    pub const TOP_SOLDER: u8 = 37;
    pub const BOTTOM_SOLDER: u8 = 38;
    pub const PLANE1: u8 = 39;
    pub const PLANE16: u8 = 54;
    pub const DRILL_GUIDE: u8 = 55;
    pub const KEEP_OUT: u8 = 56;
    pub const MECH1: u8 = 57;
    pub const MECH16: u8 = 72;
    pub const DRILL_DRAWING: u8 = 73;
    pub const MULTI_LAYER: u8 = 74;
}

/// Reads a `.PcbDoc` file.
///
/// # Errors
///
/// Fails when the bytes are not a compound file or have no `Board6` stream.
pub fn read_pcbdoc(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    let cf = Compound::open(bytes).map_err(Error::NotCompound)?;
    let board_props = cf
        .stream("/Board6/Data")
        .ok_or(Error::MissingStream("Board6"))?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    let board_props = records(&board_props).into_iter().next().unwrap_or_default();
    design.source.version = board_props.get("VERSION").map(str::to_owned);
    let mut r = PcbReader::new(&board_props, &mut design.diagnostics);
    r.read_outline(&board_props);

    let read = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    r.wide_strings = wide_strings(&read("WideStrings6"));
    for (i, p) in records(&read("Models")).into_iter().enumerate() {
        let data = cf.stream(&format!("/Models/{i}")).and_then(|z| inflate(&z));
        r.models.insert(p.str("ID").to_owned(), (p, data));
    }
    for p in records(&read("Nets6")) {
        r.board.nets.push(ecad_model::board::Net {
            name: p.str("NAME").to_owned(),
            class: None,
        });
    }
    for p in records(&read("Components6")) {
        r.add_component(&p);
    }
    for p in records(&read("Polygons6")) {
        r.add_polygon(&p);
    }
    let regions = {
        let shape_based = read("ShapeBasedRegions6");
        if shape_based.is_empty() {
            (read("Regions6"), false)
        } else {
            (shape_based, true)
        }
    };
    for name in ["Arcs6", "Pads6", "Vias6", "Tracks6", "Texts6", "Fills6"] {
        let data = read(name);
        r.read_primitives(&data, None, false);
    }
    r.read_primitives(&regions.0, None, regions.1);
    let bodies = {
        let shape_based = read("ShapeBasedComponentBodies6");
        if shape_based.is_empty() {
            read("ComponentBodies6")
        } else {
            shape_based
        }
    };
    r.read_primitives(&bodies, None, true);
    r.finish_texts();
    design.board = Some(r.board);
    Ok(design)
}

/// Reads a `.PcbLib` footprint library. Each footprint becomes a board holding one component at
/// the origin.
///
/// # Errors
///
/// Fails when the bytes are not a compound file.
pub fn read_pcblib(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    let cf = Compound::open(bytes).map_err(Error::NotCompound)?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    let library_props = cf
        .stream("/Library/Data")
        .map(|d| records(&d).into_iter().next().unwrap_or_default())
        .unwrap_or_default();
    let mut models = HashMap::new();
    let model_list = cf.stream("/Library/Models/Data").unwrap_or_default();
    for (i, p) in records(&model_list).into_iter().enumerate() {
        let data = cf
            .stream(&format!("/Library/Models/{i}"))
            .and_then(|z| inflate(&z));
        models.insert(p.str("ID").to_owned(), (p, data));
    }
    let storages: Vec<String> = cf
        .root_storages()
        .into_iter()
        .filter(|n| !matches!(n.as_str(), "Library" | "FileVersionInfo"))
        .collect();
    for name in storages {
        let Some(data) = cf.stream(&format!("/{name}/Data")) else {
            continue;
        };
        let wide = cf
            .stream(&format!("/{name}/WideStrings"))
            .unwrap_or_default();
        let params = cf
            .stream(&format!("/{name}/Parameters"))
            .map(|d| records(&d).into_iter().next().unwrap_or_default())
            .unwrap_or_default();
        let mut r = PcbReader::new(&library_props, &mut design.diagnostics);
        r.origin = Point::ZERO;
        r.wide_strings = wide_strings(&wide);
        r.models = models.clone();
        let pattern = params
            .get("PATTERN")
            .map_or_else(|| name.clone(), str::to_owned);
        r.board.components.push(Component {
            footprint: pattern,
            height: params.length("HEIGHT"),
            properties: params
                .get("DESCRIPTION")
                .filter(|d| !d.is_empty())
                .map(|d| ("Description".to_owned(), d.to_owned()))
                .into_iter()
                .collect(),
            ..Component::default()
        });
        r.component_props.push(Props::default());
        let mut c = Cursor::new(&data);
        let header = c.block();
        let skip = header.len() + 4;
        r.read_primitives(&data[skip.min(data.len())..], Some(0), true);
        r.finish_texts();
        design.footprints.push(r.board);
    }
    Ok(design)
}

/// Inflates a zlib stream, as used for embedded 3D models and images.
pub fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// Reads `WideStrings6`: `|ENCODEDTEXT<n>=<utf-16 code units, comma separated>|`.
fn wide_strings(data: &[u8]) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for p in records(data) {
        for (k, v) in p.iter() {
            let Some(idx) = k
                .strip_prefix("ENCODEDTEXT")
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let units: Vec<u16> = v.split(',').filter_map(|c| c.trim().parse().ok()).collect();
            out.insert(idx, String::from_utf16_lossy(&units));
        }
    }
    out
}

struct PolygonInfo {
    layer: Option<Layer>,
    zone: usize,
}

struct PcbReader<'d> {
    board: Board,
    origin: Point,
    legacy_copper: HashMap<u8, Layer>,
    mech: HashMap<u8, Layer>,
    wide_strings: HashMap<u32, String>,
    models: HashMap<String, (Props, Option<Vec<u8>>)>,
    component_props: Vec<Props>,
    polygons: Vec<PolygonInfo>,
    texts_by_component: Vec<(usize, ComponentId, TextRole)>,
    diagnostics: &'d mut Vec<Diagnostic>,
}

impl<'d> PcbReader<'d> {
    fn new(p: &Props, diagnostics: &'d mut Vec<Diagnostic>) -> Self {
        let origin = Point::new(
            p.length("ORIGINX").unwrap_or(0),
            p.length("ORIGINY").unwrap_or(0),
        );
        let mut r = Self {
            board: Board {
                thickness: DEFAULT_BOARD_THICKNESS,
                copper_layer_count: 2,
                ..Board::default()
            },
            origin,
            legacy_copper: HashMap::new(),
            mech: HashMap::new(),
            wide_strings: HashMap::new(),
            models: HashMap::new(),
            component_props: Vec::new(),
            polygons: Vec::new(),
            texts_by_component: Vec::new(),
            diagnostics,
        };
        r.read_stack(p);
        r
    }

    /// Builds the copper order, stack-up and mechanical layer roles from `Board6`.
    fn read_stack(&mut self, p: &Props) {
        let mut copper: Vec<(u8, String, Coord)> = Vec::new();
        let mut stack: Vec<(StackMaterial, Option<u8>, String, Coord)> = Vec::new();
        for i in 0.. {
            let pre = format!("V9_STACK_LAYER{i}_");
            let Some(id) = p.int(&format!("{pre}LAYERID")) else {
                if i > 2 {
                    break;
                }
                continue;
            };
            let name = p.str(&format!("{pre}NAME")).to_owned();
            let (group, index) = ((id >> 16) & 0xFF, id & 0xFFFF);
            match group {
                0 => {
                    let legacy = match index {
                        1 => legacy::TOP,
                        0xFFFF => legacy::BOTTOM,
                        n => (n as u8).saturating_add(legacy::TOP - 1),
                    };
                    let t = p.length(&format!("{pre}COPTHICK")).unwrap_or(0);
                    copper.push((legacy, name.clone(), t));
                    stack.push((StackMaterial::Copper, Some(legacy), name, t));
                }
                1 => {
                    let legacy = (index as u8).saturating_add(legacy::PLANE1 - 1);
                    let t = p.length(&format!("{pre}COPTHICK")).unwrap_or(0);
                    copper.push((legacy, name.clone(), t));
                    stack.push((StackMaterial::Copper, Some(legacy), name, t));
                }
                3 => {
                    let t = p.length(&format!("{pre}DIELHEIGHT")).unwrap_or(0);
                    match index {
                        0xA => stack.push((
                            StackMaterial::SolderMask,
                            Some(legacy::TOP_SOLDER),
                            name,
                            t,
                        )),
                        0xB => stack.push((
                            StackMaterial::SolderMask,
                            Some(legacy::BOTTOM_SOLDER),
                            name,
                            t,
                        )),
                        6 => stack.push((
                            StackMaterial::Silkscreen,
                            Some(legacy::TOP_OVERLAY),
                            name,
                            t,
                        )),
                        7 => stack.push((
                            StackMaterial::Silkscreen,
                            Some(legacy::BOTTOM_OVERLAY),
                            name,
                            t,
                        )),
                        _ => {}
                    }
                }
                4 => {
                    let t = p.length(&format!("{pre}DIELHEIGHT")).unwrap_or(0);
                    stack.push((StackMaterial::Dielectric, None, name, t));
                }
                _ => {}
            }
        }
        if copper.len() >= 2 {
            let n = copper.len();
            self.board.copper_layer_count = n.min(254) as u8;
            for (i, (legacy, name, _)) in copper.iter().enumerate() {
                let layer = if i == 0 {
                    Layer::TOP_COPPER
                } else if i == n - 1 {
                    Layer::BOTTOM_COPPER
                } else {
                    Layer::Copper(i as u8)
                };
                self.legacy_copper.insert(*legacy, layer);
                self.board.layers.push(LayerInfo {
                    layer,
                    name: name.clone(),
                    color: None,
                });
            }
        } else {
            self.legacy_copper.insert(legacy::TOP, Layer::TOP_COPPER);
            self.legacy_copper
                .insert(legacy::BOTTOM, Layer::BOTTOM_COPPER);
        }
        let mut total = 0;
        for (material, legacy, name, t) in stack {
            if matches!(material, StackMaterial::Copper | StackMaterial::Dielectric) {
                total += t;
            }
            let layer = legacy.and_then(|l| self.layer(l));
            self.board.stackup.push(StackEntry {
                layer,
                material,
                thickness: t,
                name,
                color: None,
            });
        }
        if total > 0 {
            self.board.thickness = total;
        }
        // Mechanical layer roles (assembly, courtyard, …) from the layer cache.
        for i in 0..512 {
            let pre = format!("V9_CACHE_LAYER{i}_");
            let Some(id) = p.int(&format!("{pre}LAYERID")) else {
                if i > 200 {
                    break;
                }
                continue;
            };
            if (id >> 16) & 0xFF != 2 {
                continue;
            }
            let n = (id & 0xFFFF) as u8;
            let layer = match p.str(&format!("{pre}MECHKIND")) {
                "AssemblyTop" => Layer::Fabrication(Side::Top),
                "AssemblyBottom" => Layer::Fabrication(Side::Bottom),
                "CourtyardTop" => Layer::Courtyard(Side::Top),
                "CourtyardBottom" => Layer::Courtyard(Side::Bottom),
                "BoardShape" | "BoardOutline" => Layer::BoardOutline,
                _ => Layer::Mechanical(n),
            };
            self.mech.insert(n, layer);
            let name = p.str(&format!("{pre}NAME"));
            if !name.is_empty() && !self.board.layers.iter().any(|l| l.layer == layer) {
                self.board.layers.push(LayerInfo {
                    layer,
                    name: name.to_owned(),
                    color: None,
                });
            }
        }
    }

    /// Maps a legacy layer byte. Multi-layer has no single model layer.
    fn layer(&self, b: u8) -> Option<Layer> {
        Some(match b {
            legacy::TOP..=legacy::BOTTOM | legacy::PLANE1..=legacy::PLANE16 => {
                return self.legacy_copper.get(&b).copied();
            }
            legacy::TOP_OVERLAY => Layer::Silkscreen(Side::Top),
            legacy::BOTTOM_OVERLAY => Layer::Silkscreen(Side::Bottom),
            legacy::TOP_PASTE => Layer::SolderPaste(Side::Top),
            legacy::BOTTOM_PASTE => Layer::SolderPaste(Side::Bottom),
            legacy::TOP_SOLDER => Layer::SolderMask(Side::Top),
            legacy::BOTTOM_SOLDER => Layer::SolderMask(Side::Bottom),
            legacy::DRILL_GUIDE | legacy::DRILL_DRAWING => Layer::Drill,
            legacy::KEEP_OUT => Layer::KeepOut,
            legacy::MECH1..=legacy::MECH16 => {
                let n = b - legacy::MECH1 + 1;
                self.mech.get(&n).copied().unwrap_or(Layer::Mechanical(n))
            }
            _ => return None,
        })
    }

    /// Maps a layer name from a property record (`TOP`, `MID3`, `PLANE1`, `MECHANICAL13`, …).
    fn layer_by_name(&self, name: &str) -> Option<Layer> {
        let n = name.to_ascii_uppercase();
        let num = |prefix: &str| n.strip_prefix(prefix).and_then(|r| r.parse::<u8>().ok());
        let b = match n.as_str() {
            "TOP" => legacy::TOP,
            "BOTTOM" => legacy::BOTTOM,
            "TOPOVERLAY" => legacy::TOP_OVERLAY,
            "BOTTOMOVERLAY" => legacy::BOTTOM_OVERLAY,
            "TOPPASTE" => legacy::TOP_PASTE,
            "BOTTOMPASTE" => legacy::BOTTOM_PASTE,
            "TOPSOLDER" => legacy::TOP_SOLDER,
            "BOTTOMSOLDER" => legacy::BOTTOM_SOLDER,
            "KEEPOUT" => legacy::KEEP_OUT,
            "DRILLGUIDE" => legacy::DRILL_GUIDE,
            "DRILLDRAWING" => legacy::DRILL_DRAWING,
            "MULTILAYER" => legacy::MULTI_LAYER,
            _ => {
                if let Some(k) = num("MID") {
                    k + 1
                } else if let Some(k) = num("PLANE") {
                    legacy::PLANE1 + k - 1
                } else {
                    let k = num("MECHANICAL")?;
                    if k <= 16 {
                        legacy::MECH1 + k - 1
                    } else {
                        return Some(self.mech.get(&k).copied().unwrap_or(Layer::Mechanical(k)));
                    }
                }
            }
        };
        self.layer(b)
    }

    fn pt(&self, x: i32, y: i32) -> Point {
        Point::new(units(i64::from(x)), units(i64::from(y))) - self.origin
    }

    fn mil_pt(&self, p: &Props, kx: &str, ky: &str) -> Point {
        Point::new(p.length(kx).unwrap_or(0), p.length(ky).unwrap_or(0)) - self.origin
    }

    fn read_outline(&mut self, p: &Props) {
        let c = vertex_contour(p, |p, x, y| self.mil_pt(p, x, y), |v| v);
        if !c.is_empty() {
            self.board.outlines.push(c);
        }
    }

    fn add_component(&mut self, p: &Props) {
        let side = if p.str("LAYER").eq_ignore_ascii_case("BOTTOM") {
            Side::Bottom
        } else {
            Side::Top
        };
        let mut properties = std::collections::BTreeMap::new();
        for key in [
            "SOURCELIBREFERENCE",
            "SOURCECOMPONENTLIBRARY",
            "SOURCEDESCRIPTION",
            "FOOTPRINTDESCRIPTION",
            "SOURCEHIERARCHICALPATH",
        ] {
            if let Some(v) = p.get(key).filter(|v| !v.is_empty()) {
                properties.insert(key.to_ascii_lowercase(), v.to_owned());
            }
        }
        self.board.components.push(Component {
            designator: p.str("SOURCEDESIGNATOR").to_owned(),
            value: p.str("SOURCECOMMENT").to_owned(),
            footprint: p.str("PATTERN").to_owned(),
            library: p.get("SOURCEFOOTPRINTLIBRARY").map(str::to_owned),
            position: self.mil_pt(p, "X", "Y"),
            rotation: p.float("ROTATION").unwrap_or(0.0),
            side,
            properties,
            height: p.length("HEIGHT"),
            uid: p
                .get("SOURCEUNIQUEID")
                .or_else(|| p.get("UNIQUEID"))
                .map(str::to_owned),
            ..Component::default()
        });
        self.component_props.push(p.clone());
    }

    fn add_polygon(&mut self, p: &Props) {
        let layer = self.layer_by_name(p.str("LAYER"));
        let net = p
            .int("NET")
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n < self.board.nets.len());
        let outline = vertex_contour(p, |p, x, y| self.mil_pt(p, x, y), |v| v);
        let name: String = p
            .str("NAME")
            .split(',')
            .filter_map(|c| c.trim().parse::<u32>().ok().and_then(char::from_u32))
            .collect();
        let zone = self.board.zones.len();
        if let Some(layer) = layer {
            self.board.zones.push(Zone {
                layer,
                net,
                outline,
                fill: Vec::new(),
                priority: p.int("POURINDEX").unwrap_or(0) as i32,
                keepout: false,
                component: None,
                name: (!name.is_empty()).then_some(name),
            });
        }
        self.polygons.push(PolygonInfo {
            layer,
            zone: if layer.is_some() { zone } else { usize::MAX },
        });
    }

    fn net(&self, n: u16) -> Option<NetId> {
        (n != 0xFFFF && usize::from(n) < self.board.nets.len()).then_some(usize::from(n))
    }

    fn component(&self, c: u16, fixed: Option<ComponentId>) -> Option<ComponentId> {
        fixed.or_else(|| {
            (c != 0xFFFF && usize::from(c) < self.board.components.len()).then_some(usize::from(c))
        })
    }

    /// Reads a stream of binary primitives. `fixed_component` assigns every primitive to one
    /// component (footprint libraries). `shape_based` selects the extended region vertex format.
    fn read_primitives(
        &mut self,
        data: &[u8],
        fixed_component: Option<ComponentId>,
        shape_based: bool,
    ) {
        let mut c = Cursor::new(data);
        while !c.at_end() {
            let t = c.u8();
            let result = match t {
                kind::ARC => {
                    let b = c.block();
                    self.arc(b, fixed_component);
                    true
                }
                kind::TRACK => {
                    let b = c.block();
                    self.track(b, fixed_component);
                    true
                }
                kind::VIA => {
                    let b = c.block();
                    self.via(b);
                    true
                }
                kind::PAD => {
                    let blocks: Vec<&[u8]> = (0..6).map(|_| c.block()).collect();
                    self.pad(&blocks, fixed_component);
                    true
                }
                kind::TEXT => {
                    let b = c.block();
                    let s = c.block();
                    self.text(b, s, fixed_component);
                    true
                }
                kind::FILL => {
                    let b = c.block();
                    self.fill(b, fixed_component);
                    true
                }
                kind::REGION => {
                    let b = c.block();
                    self.region(b, fixed_component, shape_based);
                    true
                }
                kind::BODY => {
                    let b = c.block();
                    self.body(b, fixed_component, shape_based);
                    true
                }
                _ => false,
            };
            if !result {
                self.diagnostics.push(Diagnostic::warning(
                    "altium.pcb.unknown-record",
                    format!(
                        "stopped at unknown primitive type {t} at byte {}",
                        c.pos() - 1
                    ),
                ));
                break;
            }
        }
    }

    fn arc(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let (layer_b, _flags1, flags2) = (c.u8(), c.u8(), c.u8());
        let net = self.net(c.u16());
        c.skip(2);
        let component = self.component(c.u16(), fixed);
        c.skip(4);
        let (x, y) = (c.i32(), c.i32());
        let radius = units(i64::from(c.i32()));
        let (sa, ea) = (c.f64(), c.f64());
        let width = units(i64::from(c.i32()));
        let center = self.pt(x, y);
        let mut sweep = normalize_degrees(ea - sa);
        if sweep == 0.0 {
            sweep = 360.0;
        }
        let shape = if sweep >= 360.0 {
            Shape::Circle { center, radius }
        } else {
            Shape::Arc {
                center,
                radius,
                start_angle: normalize_degrees(sa),
                sweep,
            }
        };
        self.line_like(layer_b, flags2, shape, width, net, component);
    }

    fn track(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let (layer_b, _flags1, flags2) = (c.u8(), c.u8(), c.u8());
        let net = self.net(c.u16());
        c.skip(2);
        let component = self.component(c.u16(), fixed);
        c.skip(4);
        let start = self.pt(c.i32(), c.i32());
        let end = self.pt(c.i32(), c.i32());
        let width = units(i64::from(c.i32()));
        self.line_like(
            layer_b,
            flags2,
            Shape::Line { start, end },
            width,
            net,
            component,
        );
    }

    fn line_like(
        &mut self,
        layer_b: u8,
        flags2: u8,
        shape: Shape,
        width: Coord,
        net: Option<NetId>,
        component: Option<ComponentId>,
    ) {
        let keepout = flags2 == 2;
        let Some(layer) = (if keepout {
            Some(Layer::KeepOut)
        } else {
            self.layer(layer_b)
        }) else {
            return;
        };
        if layer.is_copper() && !matches!(shape, Shape::Circle { .. }) {
            self.board.tracks.push(Track {
                layer,
                width,
                shape,
                net,
                component,
            });
        } else {
            self.board.graphics.push(Graphic {
                clear: false,
                layer,
                shape,
                stroke: Stroke {
                    width,
                    ..Stroke::default()
                },
                filled: false,
                component,
                net,
            });
        }
    }

    fn via(&mut self, b: &[u8]) {
        let mut c = Cursor::new(b);
        let (_layer_b, flags1, _flags2) = (c.u8(), c.u8(), c.u8());
        let net = self.net(c.u16());
        c.skip(8);
        let position = self.pt(c.i32(), c.i32());
        let diameter = units(i64::from(c.i32()));
        let drill = units(i64::from(c.i32()));
        let (from_b, to_b) = (c.u8(), c.u8());
        let span = match (self.layer(from_b), self.layer(to_b)) {
            (Some(from), Some(to)) => LayerSpan { from, to },
            _ => LayerSpan::THROUGH,
        };
        self.board.vias.push(Via {
            position,
            diameter,
            drill,
            span,
            net,
            tented: [flags1 & 0x20 != 0, flags1 & 0x40 != 0],
        });
    }

    fn pad(&mut self, blocks: &[&[u8]], fixed: Option<ComponentId>) {
        let number = Cursor::new(blocks[0]).pascal_string();
        let mut c = Cursor::new(blocks[4]);
        let layer_b = c.u8();
        let (_flags1, _flags2) = (c.u8(), c.u8());
        let net = self.net(c.u16());
        c.skip(2);
        let component = self.component(c.u16(), fixed);
        c.skip(4);
        let position = self.pt(c.i32(), c.i32());
        let mut size_of = || Size::new(units(i64::from(c.i32())), units(i64::from(c.i32())));
        let (top, mid, bottom) = (size_of(), size_of(), size_of());
        let hole = units(i64::from(c.i32()));
        let (top_shape, mid_shape, bottom_shape) = (c.u8(), c.u8(), c.u8());
        let rotation = c.f64();
        let plated = c.u8() != 0;
        c.skip(1);
        let mode = c.u8();
        c.skip(23);
        let paste_manual = units(i64::from(c.i32()));
        let mask_manual = units(i64::from(c.i32()));
        c.skip(7);
        let (paste_mode, mask_mode) = (c.u8(), c.u8());

        // Per-layer sizes, alternate shapes and corner radii (`SizeAndShape` block).
        let mut inner_sizes = Vec::new();
        let mut inner_shapes = Vec::new();
        let mut alt_shapes = [0u8; 32];
        let mut radius_pct = [0u8; 32];
        let mut hole_shape = 0u8;
        let mut slot_length = 0;
        let mut slot_rotation = 0.0;
        let mut hole_offset = Point::ZERO;
        if blocks[5].len() >= 596 {
            let mut s = Cursor::new(blocks[5]);
            let xs: Vec<i32> = (0..29).map(|_| s.i32()).collect();
            let ys: Vec<i32> = (0..29).map(|_| s.i32()).collect();
            inner_sizes = xs
                .iter()
                .zip(&ys)
                .map(|(x, y)| Size::new(units(i64::from(*x)), units(i64::from(*y))))
                .collect();
            inner_shapes = (0..29).map(|_| s.u8()).collect();
            s.skip(1);
            hole_shape = s.u8();
            slot_length = units(i64::from(s.i32()));
            slot_rotation = s.f64();
            let ox: Vec<i32> = (0..32).map(|_| s.i32()).collect();
            let oy: Vec<i32> = (0..32).map(|_| s.i32()).collect();
            hole_offset = Point::new(units(i64::from(ox[0])), units(i64::from(oy[0])));
            s.skip(1);
            alt_shapes.copy_from_slice(&s.bytes(32)[..32]);
            radius_pct.copy_from_slice(&s.bytes(32)[..32]);
        }
        let shape_for = |code: u8, alt: u8, pct: u8, size: Size| -> PadShape {
            if alt == 9 {
                let r = (f64::from(pct) / 100.0 * size.width.min(size.height) as f64 / 2.0).round()
                    as Coord;
                return if pct >= 100 {
                    PadShape::Oval
                } else {
                    PadShape::RoundRect { corner_radius: r }
                };
            }
            match code {
                2 => PadShape::Rect,
                3 => PadShape::Octagon,
                _ => {
                    if size.width == size.height {
                        PadShape::Circle
                    } else {
                        PadShape::Oval
                    }
                }
            }
        };

        let through = layer_b == legacy::MULTI_LAYER;
        let kind = if through {
            if plated {
                PadKind::ThroughHole
            } else {
                PadKind::NonPlated
            }
        } else {
            PadKind::Smd
        };
        let copper = if through {
            LayerSpan::THROUGH
        } else {
            let l = self.layer(layer_b).unwrap_or(Layer::TOP_COPPER);
            LayerSpan { from: l, to: l }
        };
        let side = match copper.from {
            Layer::Copper(u8::MAX) if !through => Side::Bottom,
            _ => Side::Top,
        };
        let shape = shape_for(top_shape, alt_shapes[0], radius_pct[0], top);
        let mut layer_overrides = Vec::new();
        if through && mode >= 1 {
            let bottom_shape = shape_for(bottom_shape, alt_shapes[31], radius_pct[31], bottom);
            if bottom != top || bottom_shape != shape {
                layer_overrides.push((
                    Layer::BOTTOM_COPPER,
                    PadCopper {
                        shape: bottom_shape,
                        size: bottom,
                        offset: Point::ZERO,
                    },
                ));
            }
            for (i, inner) in self
                .board
                .copper_layers()
                .into_iter()
                .filter(|l| !matches!(l, Layer::Copper(0 | u8::MAX)))
                .enumerate()
            {
                let (size, code) = if mode == 2 {
                    (
                        inner_sizes.get(i).copied().unwrap_or(mid),
                        inner_shapes.get(i).copied().unwrap_or(mid_shape),
                    )
                } else {
                    (mid, mid_shape)
                };
                let s = shape_for(
                    code,
                    alt_shapes.get(i + 1).copied().unwrap_or(0),
                    radius_pct.get(i + 1).copied().unwrap_or(0),
                    size,
                );
                if size != top || s != shape {
                    layer_overrides.push((
                        inner,
                        PadCopper {
                            shape: s,
                            size,
                            offset: Point::ZERO,
                        },
                    ));
                }
            }
        }
        // Altium places the pad at its hole; the copper may be offset from it.
        let offset = hole_offset.rotated(Point::ZERO, rotation);
        let drill = (hole > 0 && through).then(|| Drill {
            diameter: hole,
            slot_length: (hole_shape == 2 && slot_length > hole).then_some(slot_length),
            slot_rotation,
            offset: Point::new(-hole_offset.x, -hole_offset.y),
            plated,
        });
        let mut mask = [false; 2];
        let mut paste = [false; 2];
        if through {
            mask = [true, true];
        } else {
            mask[side as usize] = true;
            paste[side as usize] = true;
        }
        self.board.pads.push(Pad {
            component,
            number,
            kind,
            position: position + offset,
            rotation,
            shape,
            size: top,
            layer_overrides,
            copper,
            mask,
            paste,
            mask_margin: (mask_mode == 2).then_some(mask_manual),
            paste_margin: (paste_mode == 2).then_some(paste_manual),
            drill,
            net,
        });
    }

    fn text(&mut self, b: &[u8], s: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let layer_b = c.u8();
        let (_flags1, _flags2) = (c.u8(), c.u8());
        c.skip(4);
        let component = self.component(c.u16(), fixed);
        c.skip(4);
        let position = self.pt(c.i32(), c.i32());
        let height = units(i64::from(c.i32()));
        let _stroke_font = c.u16();
        let rotation = c.f64();
        let mirrored = c.u8() != 0;
        let stroke_width = units(i64::from(c.i32()));
        let is_comment = c.u8() != 0;
        let is_designator = c.u8() != 0;
        c.skip(1);
        let font_kind = c.u8();
        let bold = c.u8() != 0;
        let italic = c.u8() != 0;
        let font_name = utf16_z(c.bytes(64));
        c.seek(110);
        let inverted = c.u8() != 0;
        let inverted_border = units(i64::from(c.i32()));
        let wide_index = c.u32();
        // Since AD 19 each text also stores its autosized box; the glyphs are stretched to
        // fill it, less the pen and any inverted border on both sides.
        let box_width = if b.len() >= 128 {
            c.seek(124);
            units(i64::from(c.i32()))
        } else {
            0
        };
        let Some(layer) = self.layer(layer_b) else {
            return;
        };
        let mut content = self
            .wide_strings
            .get(&wide_index)
            .filter(|w| !w.is_empty() && b.len() >= 119)
            .cloned()
            .unwrap_or_else(|| Cursor::new(s).pascal_string());
        content = content.replace("\r\n", "\n");
        let role = if is_designator {
            TextRole::Designator
        } else if is_comment {
            TextRole::Value
        } else {
            TextRole::Plain
        };
        if role == TextRole::Value
            && let Some(ci) = component
            && !content.is_empty()
            && !content.starts_with(['.', '='])
            && self.board.components[ci].value.is_empty()
        {
            self.board.components[ci].value.clone_from(&content);
        }
        if role == TextRole::Designator
            && let Some(ci) = component
            && !content.is_empty()
            && self.board.components[ci].designator.is_empty()
        {
            self.board.components[ci].designator.clone_from(&content);
        }
        // A TrueType text's height is its whole cell (ascent plus descent); the model keeps
        // the cap height. Altium sets the em at about 0.895 of the cell.
        let height = if font_kind == 1 {
            let f = font_name.to_ascii_lowercase();
            let cap = if f.contains("times")
                || f.contains("roman")
                || f.contains("serif") && !f.contains("sans")
            {
                0.662
            } else {
                0.716
            };
            (height as f64 * 0.895 * cap).round() as Coord
        } else {
            height
        };
        let style = TextStyle {
            height,
            width: 0,
            thickness: if font_kind == 0 { stroke_width } else { 0 },
            font: (font_kind == 1).then_some(font_name),
            bold,
            italic,
            h_align: HAlign::Left,
            v_align: VAlign::Bottom,
            mirrored,
            color: None,
            metrics: TextMetrics::Altium,
            fit_width: if font_kind == 0 && box_width > 0 {
                (box_width - 2 * (stroke_width + if inverted { inverted_border } else { 0 })).max(0)
            } else {
                0
            },
        };
        let visible = match (role, component) {
            (TextRole::Designator, Some(ci)) => self
                .component_props
                .get(ci)
                .is_none_or(|p| !p.has("NAMEON") || p.bool("NAMEON")),
            (TextRole::Value, Some(ci)) => self
                .component_props
                .get(ci)
                .is_none_or(|p| p.bool("COMMENTON")),
            _ => true,
        };
        let idx = self.board.texts.len();
        self.board.texts.push(BoardText {
            layer,
            text: Text {
                text: content,
                position,
                rotation,
                style,
                visible,
            },
            role,
            component,
            knockout: inverted,
        });
        if let Some(ci) = component
            && role != TextRole::Plain
        {
            self.texts_by_component.push((idx, ci, role));
        }
    }

    /// Replaces `.Designator` / `.Comment` placeholders once all components are known.
    fn finish_texts(&mut self) {
        for (idx, ci, role) in std::mem::take(&mut self.texts_by_component) {
            let comp = &self.board.components[ci];
            let replacement = match role {
                TextRole::Designator => comp.designator.clone(),
                TextRole::Value => comp.value.clone(),
                TextRole::Plain => continue,
            };
            let t = &mut self.board.texts[idx].text.text;
            if t.is_empty() || t.starts_with(['.', '=']) {
                *t = replacement;
            }
        }
        for t in &mut self.board.texts {
            if let Some(ci) = t.component {
                let comp = &self.board.components[ci];
                t.text.text = t
                    .text
                    .text
                    .replace(".Designator", &comp.designator)
                    .replace(".Comment", &comp.value);
            }
        }
    }

    fn fill(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let (layer_b, _flags1, flags2) = (c.u8(), c.u8(), c.u8());
        let net = self.net(c.u16());
        c.skip(2);
        let component = self.component(c.u16(), fixed);
        c.skip(4);
        let a = self.pt(c.i32(), c.i32());
        let b2 = self.pt(c.i32(), c.i32());
        let rotation = c.f64();
        let layer = if flags2 == 2 {
            Some(Layer::KeepOut)
        } else {
            self.layer(layer_b)
        };
        let Some(layer) = layer else { return };
        let center = Point::new(i64::midpoint(a.x, b2.x), i64::midpoint(a.y, b2.y));
        let corners: Vec<Point> = [
            Point::new(a.x.min(b2.x), a.y.min(b2.y)),
            Point::new(a.x.max(b2.x), a.y.min(b2.y)),
            Point::new(a.x.max(b2.x), a.y.max(b2.y)),
            Point::new(a.x.min(b2.x), a.y.max(b2.y)),
        ]
        .iter()
        .map(|p| p.rotated(center, rotation))
        .collect();
        self.board.graphics.push(Graphic {
            clear: false,
            layer,
            shape: Shape::Polygon(Polygon::simple(Contour::from_points(&corners))),
            stroke: Stroke::default(),
            filled: true,
            component,
            net,
        });
    }

    /// Reads the common head of region and body records: layer, net, polygon, component, holes
    /// and the property record.
    fn region_head<'b>(
        &self,
        b: &'b [u8],
    ) -> (u8, u8, Option<NetId>, u16, u16, u16, Props, Cursor<'b>) {
        let mut c = Cursor::new(b);
        let layer_b = c.u8();
        let (_flags1, flags2) = (c.u8(), c.u8());
        let net = self.net(c.u16());
        let polygon = c.u16();
        let component = c.u16();
        c.skip(4);
        let holes = c.u16();
        c.skip(3);
        let props = Props::parse(c.block());
        (layer_b, flags2, net, polygon, component, holes, props, c)
    }

    fn region(&mut self, b: &[u8], fixed: Option<ComponentId>, shape_based: bool) {
        let (layer_b, flags2, net, polygon, component, holes, props, mut c) = self.region_head(b);
        let component = self.component(component, fixed);
        let outline = if shape_based {
            shape_vertices(&mut c, |x, y| self.pt(x, y))
        } else {
            float_vertices(&mut c, &|x, y| self.pt(x, y))
        };
        let holes: Vec<Contour> = (0..holes)
            .map(|_| float_vertices(&mut c, &|x, y| self.pt(x, y)))
            .collect();
        let poly = Polygon { outline, holes };
        let kind = props.int("KIND").unwrap_or(0);
        if props.bool("ISBOARDCUTOUT") || kind == 3 {
            self.board.cutouts.push(poly.outline);
            return;
        }
        if kind == 1 || kind == 2 || kind == 4 {
            // Polygon cut-outs, dashed outlines and cavities are design aids, not copper.
            return;
        }
        let keepout = flags2 == 2;
        let layer = if keepout {
            Some(Layer::KeepOut)
        } else {
            self.layer(layer_b)
        };
        let Some(layer) = layer else { return };
        if polygon != 0xFFFF
            && let Some(info) = self.polygons.get(usize::from(polygon))
            && info.zone != usize::MAX
            && info.layer == Some(layer)
        {
            self.board.zones[info.zone].fill.push(poly);
            return;
        }
        if layer.is_copper() {
            self.board.zones.push(Zone {
                layer,
                net,
                outline: poly.outline.clone(),
                fill: vec![poly],
                priority: 0,
                keepout: false,
                component,
                name: None,
            });
        } else {
            self.board.graphics.push(Graphic {
                clear: false,
                layer,
                shape: Shape::Polygon(poly),
                stroke: Stroke::default(),
                filled: true,
                component,
                net,
            });
        }
    }

    fn body(&mut self, b: &[u8], fixed: Option<ComponentId>, shape_based: bool) {
        let (_layer_b, _flags2, _net, _polygon, component, _holes, props, mut c) =
            self.region_head(b);
        let Some(component) = self.component(component, fixed) else {
            return;
        };
        let outline = if shape_based {
            shape_vertices(&mut c, |x, y| self.pt(x, y))
        } else {
            float_vertices(&mut c, &|x, y| self.pt(x, y))
        };
        let comp = &self.board.components[component];
        let opacity = props.float("BODYOPACITY3D").unwrap_or(1.0);
        let color = props.color("BODYCOLOR3D");
        let model_type = props.int("MODEL.MODELTYPE").unwrap_or(0);
        let model = if model_type == 1 {
            let id = props.str("MODELID");
            let (name, data) = match self.models.get(id) {
                Some((mp, data)) => (mp.str("NAME").to_owned(), data.clone()),
                None => (props.str("MODEL.NAME").to_owned(), None),
            };
            let at = self.mil_pt(&props, "MODEL.2D.X", "MODEL.2D.Y");
            let local = (at - comp.position).rotated(Point::ZERO, -comp.rotation);
            let local = if comp.side == Side::Bottom {
                Point::new(-local.x, local.y)
            } else {
                local
            };
            let dz = props.length("MODEL.3D.DZ").unwrap_or(0);
            let source = match data {
                Some(data) => ModelSource::Embedded {
                    name: name.clone(),
                    data,
                },
                None => ModelSource::Path { path: name.clone() },
            };
            Model3d {
                source,
                format: ModelFormat::from_path(&name),
                offset: Point3 {
                    x: local.x,
                    y: local.y,
                    z: dz,
                },
                rotation: [
                    props.float("MODEL.3D.ROTX").unwrap_or(0.0),
                    props.float("MODEL.3D.ROTY").unwrap_or(0.0),
                    props.float("MODEL.3D.ROTZ").unwrap_or(0.0)
                        + props.float("MODEL.2D.ROTATION").unwrap_or(0.0)
                        - comp.rotation,
                ],
                scale: [1.0; 3],
                opacity,
                visible: true,
            }
        } else {
            let standoff = props
                .length("MODEL.EXTRUDED.MINZ")
                .or_else(|| props.length("STANDOFFHEIGHT"))
                .unwrap_or(0);
            let height = props
                .length("MODEL.EXTRUDED.MAXZ")
                .or_else(|| props.length("OVERALLHEIGHT"))
                .unwrap_or(0);
            Model3d {
                source: ModelSource::Extruded {
                    outline,
                    standoff,
                    height,
                    color,
                },
                format: ModelFormat::Extruded,
                offset: Point3::default(),
                rotation: [0.0; 3],
                scale: [1.0; 3],
                opacity,
                visible: true,
            }
        };
        self.board.components[component].models.push(model);
    }
}

/// Reads `KIND<n>`, `VX<n>`, `VY<n>`, `CX<n>`, `CY<n>`, `R<n>`, `SA<n>`, `EA<n>` vertex lists
/// used by board outlines and polygon pours.
fn vertex_contour(
    p: &Props,
    pt: impl Fn(&Props, &str, &str) -> Point,
    _id: impl Fn(Point) -> Point,
) -> Contour {
    let mut verts = Vec::new();
    for i in 0.. {
        if !p.has(&format!("VX{i}")) {
            break;
        }
        let v = pt(p, &format!("VX{i}"), &format!("VY{i}"));
        let arc = (p.int(&format!("KIND{i}")) == Some(1)).then(|| {
            (
                pt(p, &format!("CX{i}"), &format!("CY{i}")),
                p.length(&format!("R{i}")).unwrap_or(0),
                p.float(&format!("SA{i}")).unwrap_or(0.0),
                p.float(&format!("EA{i}")).unwrap_or(0.0),
            )
        });
        verts.push((v, arc));
    }
    build_contour(&verts)
}

/// An arc that starts at a contour vertex: `(center, radius, start, end)`, angles in degrees.
pub type VertexArc = (Point, Coord, f64, f64);

/// Builds a contour from vertices that may each start an arc `(center, radius, start, end)`.
/// The arc's end nearest the vertex is entered first.
pub fn build_contour(verts: &[(Point, Option<VertexArc>)]) -> Contour {
    let mut points: Vec<PathSegment> = Vec::new();
    let mut start: Option<Point> = None;
    let mut cursor = Point::ZERO;
    let push_line = |to: Point,
                     points: &mut Vec<PathSegment>,
                     start: &mut Option<Point>,
                     cursor: &mut Point| {
        if start.is_none() {
            *start = Some(to);
        } else if *cursor != to {
            points.push(PathSegment::Line { to });
        }
        *cursor = to;
    };
    for (v, arc) in verts {
        match arc {
            Some((center, radius, sa, ea)) if *radius > 0 => {
                let at = |deg: f64| {
                    let (s, c) = deg.to_radians().sin_cos();
                    Point::from_f64(
                        center.x as f64 + *radius as f64 * c,
                        center.y as f64 + *radius as f64 * s,
                    )
                };
                let (a, b) = (at(*sa), at(*ea));
                let mut sweep = normalize_degrees(ea - sa);
                if sweep == 0.0 {
                    sweep = 360.0;
                }
                let (from, to, sweep) = if v.distance(a) <= v.distance(b) {
                    (a, b, sweep)
                } else {
                    (b, a, -sweep)
                };
                push_line(from, &mut points, &mut start, &mut cursor);
                points.push(PathSegment::Arc {
                    center: *center,
                    to,
                    sweep,
                });
                cursor = to;
            }
            _ => push_line(*v, &mut points, &mut start, &mut cursor),
        }
    }
    let Some(start) = start else {
        return Contour::default();
    };
    if let Some(PathSegment::Line { to }) = points.last()
        && *to == start
    {
        points.pop();
    }
    if cursor != start || points.is_empty() {
        points.push(PathSegment::Line { to: start });
    }
    Contour {
        start,
        segments: points,
    }
}

fn float_vertices(c: &mut Cursor<'_>, pt: &dyn Fn(i32, i32) -> Point) -> Contour {
    let n = c.u32() as usize;
    let pts: Vec<Point> = (0..n.min(1_000_000))
        .map(|_| pt(c.f64().round() as i32, c.f64().round() as i32))
        .collect();
    Contour::from_points(&pts)
}

fn shape_vertices(c: &mut Cursor<'_>, pt: impl Fn(i32, i32) -> Point) -> Contour {
    let n = c.u32() as usize;
    let mut verts = Vec::with_capacity(n);
    for _ in 0..=n.min(1_000_000) {
        if c.remaining() < 37 {
            break;
        }
        let round = c.u8() != 0;
        let v = pt(c.i32(), c.i32());
        let center = pt(c.i32(), c.i32());
        let radius = units(i64::from(c.i32()));
        let (sa, ea) = (c.f64(), c.f64());
        verts.push((v, round.then_some((center, radius, sa, ea))));
    }
    build_contour(&verts)
}

#[allow(dead_code)]
fn length_or(p: &Props, key: &str, default: Coord) -> Coord {
    p.get(key).and_then(parse_length).unwrap_or(default)
}

#[cfg(test)]
mod inflate_tests {
    use super::inflate;

    /// `zlib.compress(b"Altium embedded model " * 20, 9)`.
    const Z: [u8; 35] = [
        120, 218, 115, 204, 41, 201, 44, 205, 85, 72, 205, 77, 74, 77, 73, 73, 77, 81, 200, 205,
        79, 73, 205, 81, 112, 28, 21, 29, 228, 162, 0, 127, 10, 160, 141,
    ];

    #[test]
    fn inflates_zlib_and_reports_broken_streams() {
        let want = b"Altium embedded model ".repeat(20);
        assert_eq!(inflate(&Z).as_deref(), Some(&want[..]));
        // Bytes after the end of the stream are ignored.
        let mut trailing = Z.to_vec();
        trailing.extend_from_slice(b"junk");
        assert_eq!(inflate(&trailing).as_deref(), Some(&want[..]));
        let mut bad_sum = Z;
        bad_sum[34] ^= 1;
        assert_eq!(inflate(&bad_sum), None, "bad checksum");
        assert_eq!(inflate(&Z[..20]), None, "truncated");
        assert_eq!(inflate(b"not zlib at all"), None);
        assert_eq!(inflate(&[]), None, "empty input");
    }
}
