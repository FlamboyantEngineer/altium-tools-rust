//! Writes Altium libraries: footprints into a `.PcbLib` ([`pcblib`]) and symbols into a
//! `.SchLib` ([`schlib`]), and adds one to a library that exists ([`add_footprint`],
//! [`add_symbol`]).
//!
//! Each [`Board`] given to [`pcblib`] is one footprint, laid out the way the KiCad and Altium
//! readers produce footprints: one [`Component`](ecad_model::board::Component) at the origin
//! that owns every pad and graphic. What is written:
//!
//! - Pads: round, rectangular, octagonal and rounded-rectangle pads natively. Chamfered,
//!   trapezoid and custom pads become a small rectangular pad inside the shape plus copper,
//!   solder-mask and paste regions of the exact shape (Altium's usual "custom pad" build).
//!   Pads with no copper (separate paste apertures) become paste regions.
//! - Lines, arcs, circles, rectangles, polylines and polygons on silkscreen, assembly
//!   (mechanical 13/14), courtyard (mechanical 15/16), paste, mask and other mechanical layers:
//!   outlines as tracks and arcs, filled shapes as regions.
//! - Keep-outs, drawn or as zones: tracks, arcs and regions with Altium's keep-out flag and
//!   restrictions, never as copper.
//! - Embedded STEP models as 3D bodies on mechanical 13 whose outline is the assembly outline
//!   (or the box around the pads' positions).
//!
//! The designator and comment texts are not written (and not reported): Altium adds them from
//! the component. Every other item kind that is left out is reported once per footprint in the
//! returned diagnostics.
//!
//! Altium lists footprints in Windows-1252. A name outside it is listed with `_` for the
//! characters that do not fit, which is reported, and kept in full in the footprint's own
//! record.
//!
//! Records follow the layouts the reader in [`crate::pcb`] parses; bytes the reader does not
//! interpret (thermal-relief defaults, pad-stack tails) are copied from a pad saved by Altium
//! (the `Simple.PcbLib` sample of the Apache-2.0 `altium` crate, see `tests/samples/NOTICE.md`).

mod edit;
mod schlib;
mod update;

#[cfg(feature = "edit")]
pub(crate) use edit::Raw;
pub use edit::{remove_footprint, remove_symbol, update_footprint, update_symbol};
pub use schlib::{SymbolLibraryOptions, schlib};
pub use update::{UpdateError, add_footprint, add_symbol, symbol_name};

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, Graphic, KeepOut, Model3d, ModelFormat, ModelSource, Pad, PadCopper, PadKind, PadShape,
    TextRole,
};
use ecad_model::geometry::{BBox, Contour, Coord, Dash, Point, Polygon, Shape, normalize_degrees};
use ecad_model::layer::{Layer, LayerSpan, Side};

use crate::compound_writer::{StorageNames, Writer};
use crate::props::{to_windows_1252, windows_1252, windows_1252_byte};

/// Root entries of a `.PcbLib` that are not footprints.
const PCBLIB_ENTRIES: [&str; 4] = ["Library", "FileHeader", "SectionKeys", "FileVersionInfo"];
/// Root entries of a `.SchLib` that are not symbols.
const SCHLIB_ENTRIES: [&str; 3] = ["FileHeader", "Storage", "SectionKeys"];

/// Options for [`pcblib`].
#[derive(Debug, Clone, Default)]
pub struct LibraryOptions {
    /// File name stored in the library header, such as `parts.PcbLib`.
    pub file_name: String,
}

/// The written library and what could not be written.
#[derive(Debug, Clone)]
pub struct Written {
    /// The library file.
    pub bytes: Vec<u8>,
    /// One warning per kind of item that was left out or approximated, in the codes
    /// `altium.lib.not-written`, `altium.lib.name-changed` and `altium.lib.pin-rounded`.
    pub diagnostics: Vec<Diagnostic>,
}

/// Altium internal units (1/10 000 mil) from nanometres.
pub(crate) fn iu(nm: Coord) -> i32 {
    (nm as f64 / 2.54)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// A length as Altium writes it in property text, such as `35.4331mil`.
pub(crate) fn mil(nm: Coord) -> String {
    let v = nm as f64 / 25_400.0;
    let mut s = format!("{v:.4}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" {
        s = "0".to_owned();
    }
    format!("{s}mil")
}

/// A property value without the record separators.
fn clean(value: &str) -> String {
    value.replace(['|', '\0', '\r', '\n'], " ")
}

/// `UNICODE__` twins, which readers prefer, of the properties written as something else than
/// their full value: `(key, written, full)`. They hold UTF-16 code units with commas between,
/// and `UNICODE=EXISTS` announces them.
fn unicode_twins(props: &[(&str, &str, &str)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = props
        .iter()
        .filter(|(_, written, full)| windows_1252(&to_windows_1252(written)) != *full)
        .map(|(k, _, full)| {
            let units: Vec<String> = full.encode_utf16().map(|u| u.to_string()).collect();
            (format!("UNICODE__{k}"), units.join(","))
        })
        .collect();
    if !out.is_empty() {
        out.insert(0, ("UNICODE".to_owned(), "EXISTS".to_owned()));
    }
    out
}

/// The FNV-1a hash of `seed`, which the ids are made from.
fn hash(seed: &str) -> u64 {
    seed.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// An id of eight capital letters, the same for the same `seed`.
pub(crate) fn unique_id(seed: &str) -> String {
    let mut h = hash(seed);
    (0..8)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h = (h / 26) ^ (h << 40);
            c
        })
        .collect()
}

/// A deterministic GUID-shaped id from text (Altium only needs ids to be unique in the file).
fn guid(seed: &str) -> String {
    let mut h = hash(seed);
    let mut next = || {
        h = h.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = h;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let (a, b) = (next(), next());
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:04X}-{:012X}}}",
        a >> 32,
        (a >> 16) & 0xFFFF,
        a & 0xFFFF,
        b >> 48,
        b & 0xFFFF_FFFF_FFFF
    )
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn puti(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// A length-prefixed block.
fn block(out: &mut Vec<u8>, data: &[u8]) {
    put32(out, data.len() as u32);
    out.extend_from_slice(data);
}

/// A Pascal string: one length byte and up to 255 bytes of text.
fn pascal(text: &str) -> Vec<u8> {
    let mut bytes = to_windows_1252(&clean(text));
    bytes.truncate(255);
    let mut out = vec![bytes.len() as u8];
    out.extend_from_slice(&bytes);
    out
}

/// A property record: `|K=V|K=V` and a terminating NUL, length prefixed.
fn props_block<K: AsRef<str>>(out: &mut Vec<u8>, props: &[(K, String)], leading_bar: bool) {
    let mut s = String::new();
    for (i, (k, v)) in props.iter().enumerate() {
        if leading_bar || i > 0 {
            s.push('|');
        }
        let _ = write!(s, "{}={v}", k.as_ref());
    }
    let mut data = to_windows_1252(&s);
    data.push(0);
    block(out, &data);
}

/// Layer ids of one model layer: the legacy byte and the V7 id.
fn layer_ids(layer: Layer) -> Option<(u8, u32)> {
    const MECH: u32 = 0x0102_0000;
    let mech = |n: u8| (56 + n, MECH + u32::from(n));
    Some(match layer {
        Layer::TOP_COPPER => (1, 0x0100_0001),
        Layer::BOTTOM_COPPER => (32, 0x0100_FFFF),
        Layer::Silkscreen(Side::Top) => (33, 0x0103_0006),
        Layer::Silkscreen(Side::Bottom) => (34, 0x0103_0007),
        Layer::SolderPaste(Side::Top) => (35, 0x0103_0008),
        Layer::SolderPaste(Side::Bottom) => (36, 0x0103_0009),
        Layer::SolderMask(Side::Top) => (37, 0x0103_000A),
        Layer::SolderMask(Side::Bottom) => (38, 0x0103_000B),
        Layer::KeepOut => (56, 0x0103_000D),
        Layer::Fabrication(Side::Top) => mech(13),
        Layer::Fabrication(Side::Bottom) => mech(14),
        Layer::Courtyard(Side::Top) => mech(15),
        Layer::Courtyard(Side::Bottom) => mech(16),
        Layer::Mechanical(n @ 1..=16) => mech(n),
        _ => return None,
    })
}

/// The V7 layer name used in region and body properties.
fn layer_name(layer: Layer) -> Option<String> {
    let (legacy, _) = layer_ids(layer)?;
    Some(match legacy {
        1 => "TOP".to_owned(),
        32 => "BOTTOM".to_owned(),
        33 => "TOPOVERLAY".to_owned(),
        34 => "BOTTOMOVERLAY".to_owned(),
        35 => "TOPPASTE".to_owned(),
        36 => "BOTTOMPASTE".to_owned(),
        37 => "TOPSOLDER".to_owned(),
        38 => "BOTTOMSOLDER".to_owned(),
        56 => "KEEPOUT".to_owned(),
        n => format!("MECHANICAL{}", n - 56),
    })
}

/// Where a primitive goes, and what it restricts when it is a keep-out.
#[derive(Clone, Copy)]
struct On {
    /// The legacy layer byte.
    layer: u8,
    /// The V7 layer id.
    id: u32,
    /// Altium's restriction bits (AT-PCB-10.2).
    keepout: Option<u8>,
}

impl On {
    fn new(layer: Layer, keepout: Option<u8>) -> Option<Self> {
        let (layer, id) = layer_ids(layer)?;
        Some(Self { layer, id, keepout })
    }
}

/// The first 13 bytes of every primitive: layer, flags, the keep-out mark, no net, no polygon,
/// no component, and four unused bytes.
fn head(out: &mut Vec<u8>, layer: u8, keepout: bool) {
    out.extend_from_slice(&[layer, FLAGS, if keepout { 2 } else { 0 }]);
    out.extend_from_slice(&[0xFF; 10]);
}

/// A track's block: `layer` and `id` are the layer's byte and V7 id, `keepout` its restriction bits.
pub(crate) fn track_record(
    layer: u8,
    id: u32,
    keepout: Option<u8>,
    a: Point,
    b: Point,
    width: Coord,
) -> Vec<u8> {
    let mut r = Vec::with_capacity(49);
    head(&mut r, layer, keepout.is_some());
    for v in [a.x, a.y, b.x, b.y, width] {
        puti(&mut r, iu(v));
    }
    r.extend_from_slice(&[0; 8]);
    put32(&mut r, id);
    r.extend_from_slice(&[keepout.unwrap_or(0), 0, 0, 0]);
    r
}

/// An arc's block, from one angle counterclockwise to the other. The rest is as in [`track_record`].
pub(crate) fn arc_record(
    layer: u8,
    id: u32,
    keepout: Option<u8>,
    center: Point,
    radius: Coord,
    angles: [f64; 2],
    width: Coord,
) -> Vec<u8> {
    let mut r = Vec::with_capacity(60);
    head(&mut r, layer, keepout.is_some());
    for v in [center.x, center.y, radius] {
        puti(&mut r, iu(v));
    }
    for angle in angles {
        r.extend_from_slice(&angle.to_le_bytes());
    }
    puti(&mut r, iu(width));
    r.extend_from_slice(&[0; 7]);
    put32(&mut r, id);
    r.extend_from_slice(&[keepout.unwrap_or(0), 0, 0, 0]);
    r
}

/// Flags Altium sets on library primitives (unlocked, selectable).
const FLAGS: u8 = 0x0C;
/// Pad flags: solder mask tented on the top and the bottom.
const TENT_TOP: u8 = 0x20;
const TENT_BOTTOM: u8 = 0x40;

mod kind {
    pub const ARC: u8 = 1;
    pub const PAD: u8 = 2;
    pub const TRACK: u8 = 4;
    pub const REGION: u8 = 11;
    pub const BODY: u8 = 12;
}

/// A pad geometry block saved by Altium; fields the writer sets are overwritten.
const PAD_GEOMETRY: &str = "010c00ffffffffffffffffffff5c8b030000000000d50b050087340400d50b050087340400d50b0500873404000000000001010100000000008056400100000000000000a08601000400a0860100400d0300400d030000000000409c0000000000000000000101010000000000000000000001000001000000409c000000dfad45bb7f04a04da2a69719e1019a317763603e27e4dd4cabe5ec7caf5cd0a200000000ffffff7fffffff7f000112000000000000000000000001030000000000000000";
/// The tail of a pad's size-and-shape block after the corner radii (bytes 596 to 651).
const PAD_STACK_TAIL: &str = "0000000000000000000000000000000000000000000000000000000000000000010000000f0000000400800109d50b0500873404001900";

/// Where a pad geometry block holds the pin package length (internal units) and delay (seconds).
const PACKAGE_LENGTH: std::ops::Range<usize> = 158..162;
const PACKAGE_DELAY: std::ops::Range<usize> = 194..202;

pub(crate) fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0))
        .collect()
}

/// Collects what one footprint writes.
struct Footprint<'a> {
    board: &'a Board,
    data: Vec<u8>,
    count: u32,
    skipped: BTreeMap<&'static str, usize>,
    /// Pad numbers and model names with characters that were replaced.
    changed: usize,
    name: &'a str,
}

impl Footprint<'_> {
    fn skip(&mut self, what: &'static str) {
        *self.skipped.entry(what).or_default() += 1;
    }

    fn track(&mut self, on: On, a: Point, b: Point, width: Coord) {
        self.data.push(kind::TRACK);
        let r = track_record(on.layer, on.id, on.keepout, a, b, width);
        block(&mut self.data, &r);
        self.count += 1;
    }

    fn arc(&mut self, on: On, center: Point, radius: Coord, start: f64, end: f64, width: Coord) {
        self.data.push(kind::ARC);
        let angles = [start, end];
        let r = arc_record(on.layer, on.id, on.keepout, center, radius, angles, width);
        block(&mut self.data, &r);
        self.count += 1;
    }

    /// A contour drawn as tracks and arcs.
    fn outline(&mut self, on: On, contour: &Contour, width: Coord) {
        let mut at = contour.start;
        for seg in &contour.segments {
            match *seg {
                ecad_model::geometry::PathSegment::Line { to } => {
                    self.track(on, at, to, width);
                    at = to;
                }
                ecad_model::geometry::PathSegment::Arc { center, to, sweep } => {
                    let radius = at.distance(center).round() as Coord;
                    let a = normalize_degrees(at.angle_from(center));
                    // Altium arcs run counter-clockwise from start to end.
                    let (s, e) = if sweep >= 0.0 {
                        (a, normalize_degrees(a + sweep))
                    } else {
                        (normalize_degrees(a + sweep), a)
                    };
                    self.arc(on, center, radius, s, e, width);
                    at = to;
                }
            }
        }
    }

    /// A filled region.
    fn region(&mut self, layer: Layer, polygon: &Polygon, keepout: Option<u8>) {
        let (Some(on), Some(name)) = (On::new(layer, keepout), layer_name(layer)) else {
            self.skip("region(s) on layers Altium libraries have no slot for");
            return;
        };
        let Ok(holes) = u16::try_from(polygon.holes.len()) else {
            self.skip("region(s) with more than 65535 holes");
            return;
        };
        self.data.push(kind::REGION);
        let mut r = Vec::new();
        head(&mut r, on.layer, keepout.is_some());
        r.push(0);
        r.extend_from_slice(&holes.to_le_bytes());
        r.extend_from_slice(&[0; 2]);
        let mut props = vec![
            ("V7_LAYER", name),
            ("NAME", " ".to_owned()),
            ("KIND", "0".to_owned()),
            ("SUBPOLYINDEX", "-1".to_owned()),
            ("UNIONINDEX", "0".to_owned()),
            ("ARCRESOLUTION", "0.5mil".to_owned()),
            ("ISSHAPEBASED", "FALSE".to_owned()),
            ("CAVITYHEIGHT", "0mil".to_owned()),
        ];
        props.extend(keepout.map(|bits| ("KEEPOUTRESTRICTIONS", bits.to_string())));
        props_block(&mut r, &props, false);
        for ring in std::iter::once(&polygon.outline).chain(&polygon.holes) {
            vertices(&mut r, &ring.flatten(1_000.0));
        }
        block(&mut self.data, &r);
        self.count += 1;
    }

    /// Altium's restriction bits for a keep-out (AT-PCB-10.2), or `None` when it restricts
    /// nothing Altium knows. What is lost is counted.
    fn restrictions(&mut self, k: KeepOut) -> Option<u8> {
        if k.footprints {
            self.skip("restriction(s) of footprints in keep-outs");
        }
        let bits = [
            (k.vias, 0x01),
            (k.tracks, 0x02),
            (k.pours, 0x04),
            (k.pads, 0x18),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(0, |all, (_, bit)| all | bit);
        if bits == 0 && !k.footprints {
            self.skip("keep-out(s) that restrict nothing");
        }
        (bits != 0).then_some(bits)
    }

    fn graphic(&mut self, g: &Graphic) {
        if g.clear {
            self.skip("graphic(s) that clear what is under them");
            return;
        }
        // Everything on the Keep-Out layer is one.
        let rule = g.keepout.or((g.layer == Layer::KeepOut).then_some(KeepOut {
            footprints: false,
            ..KeepOut::ALL
        }));
        let keepout = match rule.map(|k| self.restrictions(k)) {
            Some(None) => return,
            Some(bits) => bits,
            None => None,
        };
        let Some(on) = On::new(g.layer, keepout) else {
            self.skip("graphic(s) on layers Altium libraries have no slot for");
            return;
        };
        if g.stroke.dash != Dash::Solid {
            self.skip("dash style(s) (drawn as solid lines)");
        }
        self.draw(g, on);
    }

    fn draw(&mut self, g: &Graphic, on: On) {
        let width = g.stroke.width.max(0);
        let area = match &g.shape {
            _ if !g.filled => None,
            Shape::Polygon(p) => Some(p.clone()),
            Shape::Circle { center, radius } => {
                Some(Polygon::simple(Contour::circle(*center, *radius)))
            }
            Shape::Rect {
                min,
                max,
                corner_radius,
            } => Some(Polygon::simple(Contour::rounded_rect(
                *min,
                *max,
                *corner_radius,
            ))),
            _ => None,
        };
        if let Some(area) = area {
            self.region(g.layer, &area, on.keepout);
            if width > 0 {
                // The outline stroke widens the filled shape by half its width.
                let mut unfilled = g.clone();
                unfilled.filled = false;
                self.draw(&unfilled, on);
            }
            return;
        }
        if g.stroke.width < 0 {
            return;
        }
        match &g.shape {
            Shape::Line { start, end } => self.track(on, *start, *end, width),
            Shape::Arc {
                center,
                radius,
                start_angle,
                sweep,
            } => {
                let (s, e) = if *sweep >= 0.0 {
                    (*start_angle, start_angle + sweep)
                } else {
                    (start_angle + sweep, *start_angle)
                };
                self.arc(
                    on,
                    *center,
                    *radius,
                    normalize_degrees(s),
                    normalize_degrees(e),
                    width,
                );
            }
            Shape::Circle { center, radius } => {
                self.arc(on, *center, *radius, 0.0, 360.0, width);
            }
            Shape::Rect {
                min,
                max,
                corner_radius,
            } => self.outline(
                on,
                &Contour::rounded_rect(*min, *max, *corner_radius),
                width,
            ),
            Shape::Polyline { points } => {
                for pair in points.windows(2) {
                    self.track(on, pair[0], pair[1], width);
                }
            }
            Shape::Polygon(p) => {
                self.outline(on, &p.outline, width);
                for hole in &p.holes {
                    self.outline(on, hole, width);
                }
            }
            Shape::Ellipse { .. } => self.skip("ellipse(s)"),
            Shape::Bezier { points } => {
                for pair in bezier_points(points).windows(2) {
                    self.track(on, pair[0], pair[1], width);
                }
            }
        }
    }

    fn pad(&mut self, pad: &Pad, index: usize) {
        let through = matches!(pad.kind, PadKind::ThroughHole | PadKind::NonPlated);
        if pad.drill.is_some() && !(through && pad.copper.is_some()) {
            self.skip("hole(s) of pads without copper or on one side");
        }
        let Some(copper) = pad.copper else {
            // A paste (or mask) aperture without copper.
            let face = PadCopper {
                shape: pad.shape.clone(),
                size: pad.size,
                offset: Point::ZERO,
            };
            for polygon in pad.placed_polygons(&face, 0) {
                if pad.paste[0] {
                    self.region(Layer::SolderPaste(Side::Top), &polygon, None);
                }
                if pad.paste[1] {
                    self.region(Layer::SolderPaste(Side::Bottom), &polygon, None);
                }
                if pad.mask[0] {
                    self.region(Layer::SolderMask(Side::Top), &polygon, None);
                }
                if pad.mask[1] {
                    self.region(Layer::SolderMask(Side::Bottom), &polygon, None);
                }
            }
            return;
        };
        let layer = if through {
            74
        } else if copper.from == Layer::BOTTOM_COPPER {
            32
        } else if copper.from == Layer::TOP_COPPER {
            1
        } else {
            self.skip("pad(s) on inner layers");
            return;
        };
        if through && copper != LayerSpan::THROUGH {
            self.skip("through pad(s) with copper on some layers only (written on all)");
        }
        if !pad.layer_overrides.is_empty() {
            self.skip("pad(s) with a different shape per layer (top shape written)");
        }
        // Native shapes; others are drawn as regions around a small rectangular pad.
        let min_side = pad.size.width.min(pad.size.height).max(1);
        let (code, alt, pct, size, custom) = match &pad.shape {
            PadShape::Circle | PadShape::Oval => (1u8, 1u8, 0u8, pad.size, false),
            PadShape::Rect => (2, 2, 0, pad.size, false),
            PadShape::Octagon => (3, 3, 0, pad.size, false),
            PadShape::RoundRect { corner_radius } => {
                let pct = ((*corner_radius as f64 * 2.0 / min_side as f64) * 100.0).round();
                if pct <= 0.0 {
                    (2, 2, 0, pad.size, false)
                } else {
                    (1, 9, pct.clamp(1.0, 100.0) as u8, pad.size, false)
                }
            }
            PadShape::Chamfered { .. } | PadShape::Trapezoid { .. } | PadShape::Custom { .. } => {
                let side = min_side / 2;
                (2, 2, 0, ecad_model::geometry::Size::new(side, side), true)
            }
        };
        let drill = pad.drill.as_ref().filter(|_| through);
        // Altium places the pad at its hole; the copper may be offset from it.
        let hole_offset = drill.map_or(Point::ZERO, |d| d.offset);
        let at = pad.position + hole_offset.rotated(Point::ZERO, pad.rotation);
        let copper_offset = Point::new(-hole_offset.x, -hole_offset.y);

        let mut g = hex(PAD_GEOMETRY);
        g[0] = layer;
        g[1] = FLAGS
            | if pad.mask[0] || !copper.contains(Layer::TOP_COPPER) {
                0
            } else {
                TENT_TOP
            }
            | if pad.mask[1] || !copper.contains(Layer::BOTTOM_COPPER) {
                0
            } else {
                TENT_BOTTOM
            };
        let mut set = |at: usize, v: i32| g[at..at + 4].copy_from_slice(&v.to_le_bytes());
        set(13, iu(at.x));
        set(17, iu(at.y));
        for face in [21, 29, 37] {
            set(face, iu(size.width));
            set(face + 4, iu(size.height));
        }
        set(45, drill.map_or(0, |d| iu(d.diameter)));
        let hidden_paste = iu(pad.size.width.max(pad.size.height)).saturating_neg();
        let face = PadCopper {
            shape: pad.shape.clone(),
            size: pad.size,
            offset: Point::ZERO,
        };
        let (paste_x, paste_y) = pad.paste_margins(&face);
        let (paste_mode, paste) = if custom || (!through && !pad.paste[0] && !pad.paste[1]) {
            (2u8, hidden_paste)
        } else if pad.paste_margin.is_none() && (paste_x, paste_y) == (0, 0) {
            (1, 0)
        } else {
            // Altium has one margin for both axes. The smaller one never adds paste.
            if paste_x != paste_y {
                self.skip("different paste margin(s) for width and height (smaller one used)");
            }
            (2, iu(paste_x.min(paste_y)))
        };
        let (mask_mode, mask) = pad.mask_margin.map_or((1, 40_000), |m| (2, iu(m)));
        set(86, paste);
        set(90, mask);
        g[49..52].fill(code);
        g[52..60].copy_from_slice(&normalize_degrees(pad.rotation).to_le_bytes());
        g[60] = u8::from(pad.kind != PadKind::NonPlated);
        g[62] = 0;
        g[101] = paste_mode;
        g[102] = mask_mode;
        let id = guid(&format!("{}/pad/{index}", self.name));
        let id = hex(&id.replace(['{', '}', '-'], ""));
        g[126..142].copy_from_slice(&id);
        if let Some(die) = &pad.die {
            // Where the reader finds the pin package length and delay (AT-PCB-8.8).
            g.resize(PACKAGE_DELAY.end, 0);
            g[PACKAGE_LENGTH].copy_from_slice(&iu(die.length).to_le_bytes());
            let seconds = die.delay_ps.unwrap_or(0.0) * 1e-12;
            g[PACKAGE_DELAY].copy_from_slice(&seconds.to_le_bytes());
        }

        let mut s = Vec::with_capacity(651);
        for _ in 0..29 {
            puti(&mut s, iu(size.width));
        }
        for _ in 0..29 {
            puti(&mut s, iu(size.height));
        }
        s.extend_from_slice(&[code; 29]);
        s.push(0);
        let slot = drill.and_then(|d| d.slot_length);
        s.push(if slot.is_some() { 2 } else { 0 });
        puti(&mut s, slot.map_or(0, iu));
        s.extend_from_slice(&drill.map_or(0.0, |d| d.slot_rotation).to_le_bytes());
        for _ in 0..32 {
            puti(&mut s, iu(copper_offset.x));
        }
        for _ in 0..32 {
            puti(&mut s, iu(copper_offset.y));
        }
        s.push(1);
        s.extend_from_slice(&[alt; 32]);
        s.extend_from_slice(&[pct; 32]);
        let mut tail = hex(PAD_STACK_TAIL);
        tail[44] = alt;
        tail[45..49].copy_from_slice(&iu(size.width).to_le_bytes());
        tail[49..53].copy_from_slice(&iu(size.height).to_le_bytes());
        tail[53] = pct;
        s.extend_from_slice(&tail);
        debug_assert_eq!(s.len(), 651);

        self.data.push(kind::PAD);
        self.changed += usize::from(!fits(&pad.number));
        block(&mut self.data, &pascal(&pad.number));
        block(&mut self.data, &[0]);
        block(&mut self.data, &pascal("|&|0"));
        block(&mut self.data, &[0]);
        block(&mut self.data, &g);
        block(&mut self.data, &s);
        self.count += 1;

        if custom {
            let sides: Vec<Side> = [Side::Top, Side::Bottom]
                .into_iter()
                .filter(|s| {
                    copper.contains(match s {
                        Side::Top => Layer::TOP_COPPER,
                        Side::Bottom => Layer::BOTTOM_COPPER,
                    })
                })
                .collect();
            for side in sides {
                let i = usize::from(side == Side::Bottom);
                let foil = if side == Side::Top {
                    Layer::TOP_COPPER
                } else {
                    Layer::BOTTOM_COPPER
                };
                for p in pad.placed_polygons(&face, 0) {
                    self.region(foil, &p, None);
                }
                if pad.mask[i] {
                    for p in pad.placed_polygons(&face, pad.mask_margin.unwrap_or(0)) {
                        self.region(Layer::SolderMask(side), &p, None);
                    }
                }
                if pad.paste[i] && !through {
                    for p in pad.placed_polygons_per_axis(&face, paste_x, paste_y) {
                        self.region(Layer::SolderPaste(side), &p, None);
                    }
                }
            }
        }
    }

    /// A 3D body holding an embedded STEP model.
    fn body(&mut self, model: &Model3d, id: &str, name: &str, checksum: i32, height: Coord) {
        let fab: Vec<&Graphic> = self
            .board
            .graphics
            .iter()
            .filter(|g| g.layer == Layer::Fabrication(Side::Top))
            .collect();
        let mut bbox = BBox::default();
        for g in &fab {
            bbox.union(&g.shape.bbox());
        }
        if bbox.is_empty() {
            for p in &self.board.pads {
                bbox.include(p.position);
            }
        }
        let outline = if bbox.is_empty() {
            vec![Point::ZERO]
        } else {
            vec![
                bbox.min,
                Point::new(bbox.max.x, bbox.min.y),
                bbox.max,
                Point::new(bbox.min.x, bbox.max.y),
            ]
        };
        self.data.push(kind::BODY);
        let mut r = Vec::new();
        head(&mut r, 69, false);
        r.push(0);
        r.extend_from_slice(&[0; 4]);
        let f3 = |v: f64| format!("{:.3}", normalize_degrees(v));
        props_block(
            &mut r,
            &[
                ("V7_LAYER", "MECHANICAL13".to_owned()),
                ("NAME", " ".to_owned()),
                ("KIND", "0".to_owned()),
                ("SUBPOLYINDEX", "-1".to_owned()),
                ("UNIONINDEX", "0".to_owned()),
                ("ARCRESOLUTION", "0.5mil".to_owned()),
                ("ISSHAPEBASED", "FALSE".to_owned()),
                ("CAVITYHEIGHT", "0mil".to_owned()),
                ("STANDOFFHEIGHT", "0mil".to_owned()),
                ("OVERALLHEIGHT", mil(height)),
                ("BODYPROJECTION", "0".to_owned()),
                ("ARCRESOLUTION", "0.5mil".to_owned()),
                ("BODYCOLOR3D", "8421504".to_owned()),
                (
                    "BODYOPACITY3D",
                    format!("{:.3}", model.opacity.clamp(0.0, 1.0)),
                ),
                ("IDENTIFIER", String::new()),
                ("TEXTURE", String::new()),
                ("TEXTURECENTERX", "0mil".to_owned()),
                ("TEXTURECENTERY", "0mil".to_owned()),
                ("TEXTURESIZEX", "0mil".to_owned()),
                ("TEXTURESIZEY", "0mil".to_owned()),
                ("TEXTUREROTATION", " 0.00000000000000E+0000".to_owned()),
                ("MODELID", id.to_owned()),
                ("MODEL.CHECKSUM", checksum.to_string()),
                ("MODEL.EMBED", "TRUE".to_owned()),
                ("MODEL.NAME", clean(name)),
                ("MODEL.2D.X", mil(model.offset.x)),
                ("MODEL.2D.Y", mil(model.offset.y)),
                ("MODEL.2D.ROTATION", "0.000".to_owned()),
                ("MODEL.3D.ROTX", f3(model.rotation[0])),
                ("MODEL.3D.ROTY", f3(model.rotation[1])),
                ("MODEL.3D.ROTZ", f3(model.rotation[2])),
                ("MODEL.3D.DZ", mil(model.offset.z)),
                ("MODEL.MODELTYPE", "1".to_owned()),
                ("MODEL.MODELSOURCE", "Undefined".to_owned()),
            ],
            false,
        );
        vertices(&mut r, &outline);
        block(&mut self.data, &r);
        self.count += 1;
    }
}

fn bezier_points(p: &[Point; 4]) -> Vec<Point> {
    (0..=16)
        .map(|i| {
            let t = f64::from(i) / 16.0;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let x: f64 = p.iter().zip(w).map(|(q, w)| q.x as f64 * w).sum();
            let y: f64 = p.iter().zip(w).map(|(q, w)| q.y as f64 * w).sum();
            Point::from_f64(x, y)
        })
        .collect()
}

/// A vertex list: count, then `f64` x and y pairs in internal units. A closing vertex that
/// repeats the first is dropped.
fn vertices(out: &mut Vec<u8>, points: &[Point]) {
    let mut pts = points;
    if pts.len() > 1 && pts.first() == pts.last() {
        pts = &pts[..pts.len() - 1];
    }
    put32(out, pts.len() as u32);
    for p in pts {
        out.extend_from_slice(&f64::from(iu(p.x)).to_le_bytes());
        out.extend_from_slice(&f64::from(iu(p.y)).to_le_bytes());
    }
}

/// Whether Windows-1252 can spell `text`.
fn spelled(text: &str) -> bool {
    text.chars().all(|c| windows_1252_byte(c).is_some())
}

/// Whether Altium's lists can hold `name`: Windows-1252, and at most 255 bytes of it.
fn fits(name: &str) -> bool {
    spelled(name) && name.chars().count() <= 255
}

/// The checksum Altium stores beside an embedded model. Altium's own algorithm is not
/// documented; this is a stable 32-bit sum of the bytes, which readers do not check.
fn model_checksum(data: &[u8]) -> i32 {
    data.iter()
        .fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(u32::from(b))) as i32
}

/// The library's layer setup: a two-layer stack and the mechanical layers footprints use
/// (13/14 assembly, 15/16 courtyard).
fn library_props(file_name: &str) -> Vec<(&'static str, String)> {
    vec![
        ("FILENAME", clean(file_name)),
        ("KIND", "Protel_Advanced_PCB_Library".to_owned()),
        ("VERSION", "3.00".to_owned()),
        ("DATE", "2026-01-01".to_owned()),
        ("TIME", "00:00:00".to_owned()),
        ("V9_MASTERSTACK_STYLE", "0".to_owned()),
        ("V9_MASTERSTACK_ID", guid("masterstack")),
        ("V9_MASTERSTACK_NAME", "Master layer stack".to_owned()),
        ("V9_MASTERSTACK_SHOWTOPDIELECTRIC", "FALSE".to_owned()),
        ("V9_MASTERSTACK_SHOWBOTTOMDIELECTRIC", "FALSE".to_owned()),
        ("V9_MASTERSTACK_ISFLEX", "FALSE".to_owned()),
    ]
}

/// `V9_STACK_LAYER<n>_*` and `V9_CACHE_LAYER<n>_*` keys, which are built at run time.
/// `roles` says which of mechanical 13 to 16 carry assembly and courtyard drawings; the others
/// stay plain mechanical layers.
fn layer_keys(roles: [bool; 4]) -> String {
    struct L {
        name: &'static str,
        id: u32,
        extra: &'static str,
    }
    let mask = "|DIELTYPE=3|DIELCONST=3.500|DIELHEIGHT=0.4mil|DIELMATERIAL=Solder Resist|COVERLAY_EXPANSION=0mil";
    let stack = [
        L {
            name: "Top Paste",
            id: 0x0103_0008,
            extra: "",
        },
        L {
            name: "Top Overlay",
            id: 0x0103_0006,
            extra: "",
        },
        L {
            name: "Top Solder",
            id: 0x0103_000A,
            extra: mask,
        },
        L {
            name: "Top Layer",
            id: 0x0100_0001,
            extra: "|COPTHICK=1.4mil|COMPONENTPLACEMENT=1",
        },
        L {
            name: "Dielectric 1",
            id: 0x0104_0001,
            extra: "|DIELTYPE=0|DIELCONST=4.800|DIELHEIGHT=12.6mil|DIELMATERIAL=FR-4",
        },
        L {
            name: "Bottom Layer",
            id: 0x0100_FFFF,
            extra: "|COPTHICK=1.4mil|COMPONENTPLACEMENT=2",
        },
        L {
            name: "Bottom Solder",
            id: 0x0103_000B,
            extra: mask,
        },
        L {
            name: "Bottom Overlay",
            id: 0x0103_0007,
            extra: "",
        },
        L {
            name: "Bottom Paste",
            id: 0x0103_0009,
            extra: "",
        },
    ];
    let mut s = String::new();
    for (i, l) in stack.iter().enumerate() {
        let extra = l.extra.replace('|', &format!("|V9_STACK_LAYER{i}_"));
        let _ = write!(
            s,
            "|V9_STACK_LAYER{i}_ID={}|V9_STACK_LAYER{i}_NAME={}|V9_STACK_LAYER{i}_LAYERID={}|V9_STACK_LAYER{i}_USEDBYPRIMS=TRUE{extra}",
            guid(l.name),
            l.name,
            l.id
        );
    }
    let mut cache: Vec<(String, u32, String)> = stack
        .iter()
        .map(|l| (l.name.to_owned(), l.id, l.extra.to_owned()))
        .collect();
    cache.push(("Multi-Layer".to_owned(), 0x0103_000F, String::new()));
    cache.push(("Keep-Out Layer".to_owned(), 0x0103_000D, String::new()));
    for n in 1..=16u32 {
        let (name, kind) = mech_role(n, roles);
        let enabled = if n >= 13 { "TRUE" } else { "FALSE" };
        cache.push((
            name,
            0x0102_0000 + n,
            format!("|MECHENABLED={enabled}{kind}"),
        ));
    }
    for (i, (name, id, extra)) in cache.iter().enumerate() {
        let extra = extra.replace('|', &format!("|V9_CACHE_LAYER{i}_"));
        let _ = write!(
            s,
            "|V9_CACHE_LAYER{i}_ID={}|V9_CACHE_LAYER{i}_NAME={name}|V9_CACHE_LAYER{i}_LAYERID={id}|V9_CACHE_LAYER{i}_USEDBYPRIMS=TRUE{extra}",
            guid(&format!("cache {name} {id}"))
        );
    }
    // The legacy two-layer chain and mechanical pairs.
    s.push_str(
        "|LAYER1NAME=Top Layer|LAYER1PREV=0|LAYER1NEXT=32|LAYER1MECHENABLED=FALSE|LAYER1COPTHICK=1.4mil\
         |LAYER1DIELTYPE=0|LAYER1DIELCONST=4.800|LAYER1DIELHEIGHT=12.6mil|LAYER1DIELMATERIAL=FR-4\
         |LAYER32NAME=Bottom Layer|LAYER32PREV=1|LAYER32NEXT=0|LAYER32MECHENABLED=FALSE|LAYER32COPTHICK=1.4mil\
         |MECHPAIR0L1=MECHANICAL13|MECHPAIR0L2=MECHANICAL14|MECHPAIR1L1=MECHANICAL15|MECHPAIR1L2=MECHANICAL16",
    );
    for n in 1..=16 {
        let _ = write!(
            s,
            "|LAYER{}NAME={}|LAYER{}MECHENABLED={}",
            56 + n,
            mech_role(n, roles).0,
            56 + n,
            if n >= 13 { "TRUE" } else { "FALSE" }
        );
    }
    s
}

/// The name and `MECHKIND` of mechanical layer `n`.
fn mech_role(n: u32, roles: [bool; 4]) -> (String, &'static str) {
    let role = (13..=16).contains(&n) && roles[(n - 13) as usize];
    match n {
        13 if role => ("Top Assembly".to_owned(), "|MECHKIND=AssemblyTop"),
        14 if role => ("Bottom Assembly".to_owned(), "|MECHKIND=AssemblyBottom"),
        15 if role => ("Top Courtyard".to_owned(), "|MECHKIND=CourtyardTop"),
        16 if role => ("Bottom Courtyard".to_owned(), "|MECHKIND=CourtyardBottom"),
        _ => (format!("Mechanical {n}"), ""),
    }
}

/// One footprint as the streams and list entries a library holds for it.
struct Parts {
    storage: String,
    /// The name in the library's lists; the same as in the footprint's records unless
    /// Windows-1252 cannot spell it.
    listed: String,
    /// Records of the `Data` stream.
    count: u32,
    data: Vec<u8>,
    parameters: Vec<u8>,
    /// The line in the library's table of contents.
    contents: Vec<u8>,
    /// Record and zlib stream of each embedded model.
    models: Vec<(Vec<u8>, Vec<u8>)>,
    diagnostics: Vec<Diagnostic>,
}

/// The name of the footprint `board` holds, which is number `index` of its library.
fn footprint_name(board: &Board, index: usize) -> String {
    let name = board.components.first().map(|c| {
        if c.footprint.is_empty() {
            &c.designator
        } else {
            &c.footprint
        }
    });
    match name.filter(|n| !n.is_empty()) {
        Some(name) => clean(name),
        None => format!("Footprint {}", index + 1),
    }
}

/// The names of a new library's items, in order, with a `~1` suffix for one that is the same as
/// an earlier one, since the library knows items by name. Each change is reported.
fn unique_names(wanted: Vec<String>, what: &str, diagnostics: &mut Vec<Diagnostic>) -> Vec<String> {
    // Every name asked for, with the suffix to try when it is asked for again.
    let mut used: HashMap<String, usize> = wanted.iter().map(|n| (n.clone(), 0)).collect();
    let mut out = Vec::with_capacity(wanted.len());
    for wanted in wanted {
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
                format!("{wanted}: another {what} of this name is written as {name}"),
            ));
        }
        out.push(name);
    }
    out
}

/// Where the footprint `name` goes and what the library's lists call it. A name they cannot
/// hold is listed under its storage's name, which is unique and spelled in Windows-1252.
fn place(name: &str, names: &mut StorageNames) -> (String, String) {
    if fits(name) {
        return (names.give(name), name.to_owned());
    }
    let plain: String = name
        .chars()
        .map(|c| {
            if windows_1252_byte(c).is_some() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let storage = names.give(&plain);
    (storage.clone(), storage)
}

impl Parts {
    /// Writes the footprint `name`. `first_model` counts the library's models before it.
    fn new(
        board: &Board,
        name: &str,
        (storage, listed): (String, String),
        first_model: usize,
    ) -> Self {
        let component = board.components.first();
        let mut diagnostics = Vec::new();
        let mut models = Vec::new();
        let mut fp = Footprint {
            board,
            data: Vec::new(),
            count: 0,
            skipped: BTreeMap::new(),
            changed: 0,
            name,
        };
        block(&mut fp.data, &pascal(&listed));
        for (i, pad) in board.pads.iter().enumerate() {
            fp.pad(pad, i);
        }
        for g in &board.graphics {
            fp.graphic(g);
        }
        for t in &board.tracks {
            fp.graphic(&Graphic {
                layer: t.layer,
                shape: t.shape.clone(),
                stroke: ecad_model::geometry::Stroke {
                    width: t.width,
                    ..ecad_model::geometry::Stroke::default()
                },
                filled: false,
                component: t.component,
                net: None,
                clear: false,
                keepout: None,
            });
        }
        for z in &board.zones {
            let area = || Polygon {
                outline: z.outline.clone(),
                holes: z.holes.clone(),
            };
            if let Some(rule) = z.keepout {
                if let Some(bits) = fp.restrictions(rule) {
                    fp.region(z.layer, &area(), Some(bits));
                }
                continue;
            }
            if z.fill.is_empty() {
                fp.region(z.layer, &area(), None);
            }
            for p in &z.fill {
                fp.region(z.layer, p, None);
            }
        }
        let nets = board.pads.iter().map(|p| p.net);
        let nets = nets.chain(board.tracks.iter().map(|t| t.net));
        let nets = nets.chain(board.zones.iter().map(|z| z.net));
        let nets = nets.chain(board.graphics.iter().map(|g| g.net));
        let texts = board.texts.iter().filter(|t| t.role == TextRole::Plain);
        for (what, n) in [
            ("via(s)", board.vias.len()),
            ("text(s)", texts.count()),
            ("hole(s) outside pads", board.holes.len()),
            ("net name(s) of items", nets.flatten().count()),
            (
                "component(s) after the first (their names and models)",
                board.components.len().saturating_sub(1),
            ),
            (
                "board outline(s) or cut-out(s)",
                board.outlines.len() + board.cutouts.len(),
            ),
        ] {
            if n > 0 {
                fp.skipped.insert(what, n);
            }
        }
        if component.is_some_and(|c| {
            c.position != Point::ZERO
                || normalize_degrees(c.rotation) != 0.0
                || c.side == Side::Bottom
        }) {
            fp.skip("component placement(s) other than the origin (items stay where they are)");
        }
        let height = component.and_then(|c| c.height).unwrap_or(0);
        for model in component.map_or(&[][..], |c| &c.models[..]) {
            let (
                ModelSource::Embedded {
                    name: model_name,
                    data,
                },
                ModelFormat::Step,
            ) = (&model.source, model.format)
            else {
                fp.skip("3D model(s) that are not embedded STEP files");
                continue;
            };
            if model.scale.iter().any(|&s| (s - 1.0).abs() > 1e-9) {
                fp.skip("3D model scale(s) (written at full size)");
            }
            if !model.visible {
                fp.skip("hidden state(s) of 3D models (written as shown)");
            }
            let id = guid(&format!("{name}/model/{}", first_model + models.len()));
            let checksum = model_checksum(data);
            let file = if model_name.is_empty() {
                format!("{name}.step")
            } else {
                clean(model_name)
            };
            fp.changed += usize::from(!spelled(&file));
            fp.body(model, &id, &file, checksum, height.max(1));
            let [x, y, z] = model.rotation.map(normalize_degrees);
            let mut record = to_windows_1252(&format!(
                "EMBED=TRUE|MODELSOURCE=Undefined|ID={id}|ROTX={x:.3}|ROTY={y:.3}|ROTZ={z:.3}|DZ=0|CHECKSUM={checksum}|NAME={file}"
            ));
            record.push(0);
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
            models.push((record, packed));
        }
        for (what, n) in &fp.skipped {
            diagnostics.push(Diagnostic::warning(
                "altium.lib.not-written",
                format!("{name}: {n} {what} not written"),
            ));
        }
        if listed != name || fp.changed > 0 {
            let mut message = format!("{name}: ");
            if listed != name {
                let _ = write!(message, "the library lists this footprint as {listed}");
            }
            if fp.changed > 0 {
                let separator = if listed == name { "" } else { "; " };
                let _ = write!(
                    message,
                    "{separator}{} pad number(s) or model name(s) shortened or with replaced characters",
                    fp.changed
                );
            }
            diagnostics.push(Diagnostic::warning("altium.lib.name-changed", message));
        }
        let description = component
            .and_then(|c| {
                c.properties
                    .get("Description")
                    .or_else(|| c.properties.get("description"))
            })
            .map(|d| clean(d))
            .unwrap_or_default();
        let contents = to_windows_1252(&format!(
            "Name={listed}|Pad Count={}|Height={}|Description={description}\r\n",
            board.pads.iter().filter(|p| p.copper.is_some()).count(),
            mil(height).trim_end_matches("mil")
        ));
        let mut parameters = vec![
            ("PATTERN".to_owned(), listed.clone()),
            ("HEIGHT".to_owned(), mil(height)),
            ("DESCRIPTION".to_owned(), description.clone()),
            ("ITEMGUID".to_owned(), String::new()),
            ("REVISIONGUID".to_owned(), String::new()),
        ];
        parameters.extend(unicode_twins(&[
            ("PATTERN", &listed, name),
            ("DESCRIPTION", &description, &description),
        ]));
        let mut params = Vec::new();
        props_block(&mut params, &parameters, true);
        Self {
            storage,
            listed,
            count: fp.count,
            data: fp.data,
            parameters: params,
            contents,
            models,
            diagnostics,
        }
    }

    /// Puts the footprint's own streams into its storage.
    fn store(&mut self, cf: &mut Writer) {
        let storage = &self.storage;
        for (stream, data) in [
            ("Header", self.count.to_le_bytes().to_vec()),
            ("Data", std::mem::take(&mut self.data)),
            ("Parameters", std::mem::take(&mut self.parameters)),
            ("WideStrings", vec![1, 0, 0, 0, 0]),
        ] {
            cf.add_stream(&format!("{storage}/{stream}"), data);
        }
    }
}

/// Writes `footprints` into a `.PcbLib`. Each board holds one footprint, as the readers make
/// them; its first component names it ([`Component::footprint`], else the designator) and gives
/// its height and description. The library knows footprints by name, so one named like an
/// earlier one gets a `~1` suffix, which is reported.
///
/// # Examples
///
/// ```
/// use altium_tools::write::{LibraryOptions, pcblib};
///
/// let bytes = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let library = altium_tools::read_pcblib("Simple.PcbLib", &bytes)?;
/// let options = LibraryOptions { file_name: "copy.PcbLib".into() };
/// let written = pcblib(&library.footprints, &options);
///
/// let copy = altium_tools::read_pcblib("copy.PcbLib", &written.bytes)?;
/// assert_eq!(copy.footprints.len(), library.footprints.len());
/// // Texts and vias of footprints are left out, and reported.
/// assert!(written.diagnostics.iter().all(|d| d.code == "altium.lib.not-written"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// [`Component::footprint`]: ecad_model::board::Component::footprint
pub fn pcblib(footprints: &[Board], options: &LibraryOptions) -> Written {
    let mut cf = Writer::new();
    let mut diagnostics = Vec::new();
    let mut names = StorageNames::new(PCBLIB_ENTRIES);
    let mut listed: Vec<String> = Vec::new();
    let mut contents = Vec::new();
    let mut models = Vec::new();
    let mut section_keys: Vec<(String, String)> = Vec::new();

    let wanted = footprints.iter().enumerate();
    let wanted = wanted.map(|(i, board)| footprint_name(board, i)).collect();
    let wanted = unique_names(wanted, "footprint", &mut diagnostics);
    for (board, name) in footprints.iter().zip(wanted) {
        let place = place(&name, &mut names);
        let mut parts = Parts::new(board, &name, place, models.len());
        parts.store(&mut cf);
        if parts.storage != parts.listed {
            section_keys.push((parts.listed.clone(), parts.storage));
        }
        listed.push(parts.listed);
        contents.extend(parts.contents);
        models.extend(parts.models);
        diagnostics.extend(parts.diagnostics);
    }

    // File header: format name, version 5.01, eight-character id.
    let mut fh = Vec::new();
    block(&mut fh, &pascal("PCB 6.0 Binary Library File"));
    fh.extend_from_slice(&5.01f64.to_le_bytes());
    // The id that tells this library from others, made from its names.
    block(&mut fh, &pascal(&unique_id(&listed.join("/"))));
    cf.add_stream("FileHeader", fh);

    let mut data = Vec::new();
    let mut text = String::new();
    for (k, v) in library_props(&options.file_name) {
        let _ = write!(text, "|{k}={v}");
    }
    let uses = |layer: Layer| {
        footprints
            .iter()
            .any(|b| b.graphics.iter().any(|g| g.layer == layer))
    };
    text.push_str(&layer_keys([
        uses(Layer::Fabrication(Side::Top)),
        uses(Layer::Fabrication(Side::Bottom)),
        uses(Layer::Courtyard(Side::Top)),
        uses(Layer::Courtyard(Side::Bottom)),
    ]));
    let mut bytes = to_windows_1252(&text);
    bytes.push(0);
    block(&mut data, &bytes);
    put32(&mut data, listed.len() as u32);
    for n in &listed {
        block(&mut data, &pascal(n));
    }
    cf.add_stream("Library/Header", 1u32.to_le_bytes().to_vec());
    cf.add_stream("Library/Data", data);

    let mut toc_data = Vec::new();
    contents.push(0);
    block(&mut toc_data, &contents);
    cf.add_stream(
        "Library/ComponentParamsTOC/Header",
        1u32.to_le_bytes().to_vec(),
    );
    cf.add_stream("Library/ComponentParamsTOC/Data", toc_data);

    let mut model_data = Vec::new();
    cf.add_stream(
        "Library/Models/Header",
        (models.len() as u32).to_le_bytes().to_vec(),
    );
    for (i, (record, packed)) in models.into_iter().enumerate() {
        block(&mut model_data, &record);
        cf.add_stream(&format!("Library/Models/{i}"), packed);
    }
    cf.add_stream("Library/Models/Data", model_data);
    cf.add_stream("Library/EmbeddedFonts", vec![0; 4]);

    if !section_keys.is_empty() {
        let mut sk = Vec::new();
        put32(&mut sk, section_keys.len() as u32);
        for (full, storage) in &section_keys {
            block(&mut sk, &pascal(full));
            block(&mut sk, &pascal(storage));
        }
        cf.add_stream("SectionKeys", sk);
    }
    Written {
        bytes: cf.finish(),
        diagnostics,
    }
}
