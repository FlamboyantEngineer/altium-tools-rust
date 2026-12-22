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
//! - Embedded STEP models as 3D bodies on mechanical 13 whose outline is the assembly outline
//!   (or the pads' extent).
//!
//! Texts are not written (and not reported): Altium adds the designator and comment from the
//! component. Every other item kind that is left out is reported once per footprint in the
//! returned diagnostics.
//!
//! Records follow the layouts the reader in [`crate::pcb`] parses; bytes the reader does not
//! interpret (thermal-relief defaults, pad-stack tails) are copied from a pad saved by Altium
//! (the `Simple.PcbLib` sample of the Apache-2.0 `altium` crate, see `tests/samples/NOTICE.md`).

mod edit;
mod schlib;
mod update;

pub use edit::{remove_footprint, remove_symbol, update_footprint, update_symbol};
pub use schlib::{SymbolLibraryOptions, schlib};
pub use update::{UpdateError, add_footprint, add_symbol, symbol_name};

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, Graphic, Model3d, ModelFormat, ModelSource, Pad, PadCopper, PadKind, PadShape,
};
use ecad_model::geometry::{BBox, Contour, Coord, Point, Shape, normalize_degrees};
use ecad_model::layer::{Layer, Side};

use crate::compound_writer::Writer;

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
    /// One warning per kind of item that was left out or approximated.
    pub diagnostics: Vec<Diagnostic>,
}

/// Altium internal units (1/10 000 mil) from nanometres.
fn iu(nm: Coord) -> i32 {
    (nm as f64 / 2.54)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// A length as Altium writes it in property text, such as `35.4331mil`.
fn mil(nm: Coord) -> String {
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
    value
        .chars()
        .map(|c| match c {
            '|' | '\0' | '\r' | '\n' => ' ',
            c if c.is_ascii() => c,
            _ => '?',
        })
        .collect()
}

/// A deterministic GUID-shaped id from text (Altium only needs ids to be unique in the file).
fn guid(seed: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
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
    let bytes: Vec<u8> = clean(text).bytes().take(255).collect();
    let mut out = vec![bytes.len() as u8];
    out.extend_from_slice(&bytes);
    out
}

/// A property record: `|K=V|K=V` and a terminating NUL, length prefixed.
fn props_block(out: &mut Vec<u8>, props: &[(&str, String)], leading_bar: bool) {
    let mut s = String::new();
    for (i, (k, v)) in props.iter().enumerate() {
        if leading_bar || i > 0 {
            s.push('|');
        }
        let _ = write!(s, "{k}={v}");
    }
    let mut data = s.into_bytes();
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
        n => format!("MECHANICAL{}", n - 56),
    })
}

/// The first 13 bytes of every primitive: layer, flags, no net, no polygon, no component, and
/// four unused bytes.
fn head(out: &mut Vec<u8>, layer: u8, flags1: u8) {
    out.extend_from_slice(&[layer, flags1, 0]);
    out.extend_from_slice(&[0xFF; 10]);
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

fn hex(text: &str) -> Vec<u8> {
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
    name: String,
}

impl Footprint<'_> {
    fn skip(&mut self, what: &'static str) {
        *self.skipped.entry(what).or_default() += 1;
    }

    fn track(&mut self, layer: (u8, u32), a: Point, b: Point, width: Coord) {
        self.data.push(kind::TRACK);
        let mut r = Vec::with_capacity(49);
        head(&mut r, layer.0, FLAGS);
        for v in [a.x, a.y, b.x, b.y, width] {
            puti(&mut r, iu(v));
        }
        r.extend_from_slice(&[0; 8]);
        put32(&mut r, layer.1);
        r.extend_from_slice(&[0; 4]);
        block(&mut self.data, &r);
        self.count += 1;
    }

    fn arc(
        &mut self,
        layer: (u8, u32),
        center: Point,
        radius: Coord,
        start: f64,
        end: f64,
        width: Coord,
    ) {
        self.data.push(kind::ARC);
        let mut r = Vec::with_capacity(60);
        head(&mut r, layer.0, FLAGS);
        for v in [center.x, center.y, radius] {
            puti(&mut r, iu(v));
        }
        r.extend_from_slice(&start.to_le_bytes());
        r.extend_from_slice(&end.to_le_bytes());
        puti(&mut r, iu(width));
        r.extend_from_slice(&[0; 7]);
        put32(&mut r, layer.1);
        r.extend_from_slice(&[0; 4]);
        block(&mut self.data, &r);
        self.count += 1;
    }

    /// A contour drawn as tracks and arcs.
    fn outline(&mut self, layer: (u8, u32), contour: &Contour, width: Coord) {
        let mut at = contour.start;
        for seg in &contour.segments {
            match *seg {
                ecad_model::geometry::PathSegment::Line { to } => {
                    self.track(layer, at, to, width);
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
                    self.arc(layer, center, radius, s, e, width);
                    at = to;
                }
            }
        }
    }

    /// A filled region of `points` (holes are not needed by the footprints written here).
    fn region(&mut self, layer: Layer, points: &[Point]) {
        let (Some((legacy, _)), Some(name)) = (layer_ids(layer), layer_name(layer)) else {
            self.skip("region(s) on layers Altium libraries have no slot for");
            return;
        };
        self.data.push(kind::REGION);
        let mut r = Vec::new();
        head(&mut r, legacy, FLAGS);
        r.push(0);
        r.extend_from_slice(&[0; 4]);
        props_block(
            &mut r,
            &[
                ("V7_LAYER", name),
                ("NAME", " ".to_owned()),
                ("KIND", "0".to_owned()),
                ("SUBPOLYINDEX", "-1".to_owned()),
                ("UNIONINDEX", "0".to_owned()),
                ("ARCRESOLUTION", "0.5mil".to_owned()),
                ("ISSHAPEBASED", "FALSE".to_owned()),
                ("CAVITYHEIGHT", "0mil".to_owned()),
            ],
            false,
        );
        vertices(&mut r, points);
        block(&mut self.data, &r);
        self.count += 1;
    }

    fn graphic(&mut self, g: &Graphic) {
        let Some(ids) = layer_ids(g.layer) else {
            self.skip("graphic(s) on layers Altium libraries have no slot for");
            return;
        };
        let width = g.stroke.width.max(0);
        let fill = |shape: &Shape| -> Vec<Vec<Point>> {
            match shape {
                Shape::Polygon(p) => vec![p.outline.flatten(1_000.0)],
                Shape::Circle { center, radius } => {
                    vec![Contour::circle(*center, *radius).flatten(1_000.0)]
                }
                Shape::Rect {
                    min,
                    max,
                    corner_radius,
                } => vec![Contour::rounded_rect(*min, *max, *corner_radius).flatten(1_000.0)],
                _ => Vec::new(),
            }
        };
        if g.filled {
            let polygons = fill(&g.shape);
            if !polygons.is_empty() {
                for p in polygons {
                    self.region(g.layer, &p);
                }
                if width > 0 {
                    // The outline stroke widens the filled shape by half its width.
                    let mut unfilled = g.clone();
                    unfilled.filled = false;
                    self.graphic(&unfilled);
                }
                return;
            }
        }
        if g.stroke.width < 0 {
            return;
        }
        match &g.shape {
            Shape::Line { start, end } => self.track(ids, *start, *end, width),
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
                    ids,
                    *center,
                    *radius,
                    normalize_degrees(s),
                    normalize_degrees(e),
                    width,
                );
            }
            Shape::Circle { center, radius } => {
                self.arc(ids, *center, *radius, 0.0, 360.0, width);
            }
            Shape::Rect {
                min,
                max,
                corner_radius,
            } => self.outline(
                ids,
                &Contour::rounded_rect(*min, *max, *corner_radius),
                width,
            ),
            Shape::Polyline { points } => {
                for pair in points.windows(2) {
                    self.track(ids, pair[0], pair[1], width);
                }
            }
            Shape::Polygon(p) => {
                self.outline(ids, &p.outline, width);
                for hole in &p.holes {
                    self.outline(ids, hole, width);
                }
            }
            Shape::Ellipse { .. } | Shape::Bezier { .. } => {
                let points = match &g.shape {
                    Shape::Bezier { points } => bezier_points(points),
                    _ => fill(&g.shape).into_iter().next().unwrap_or_default(),
                };
                if points.is_empty() {
                    self.skip("ellipse(s)");
                }
                for pair in points.windows(2) {
                    self.track(ids, pair[0], pair[1], width);
                }
            }
        }
    }

    fn pad(&mut self, pad: &Pad, index: usize) {
        let Some(copper) = pad.copper else {
            // A paste (or mask) aperture without copper.
            let face = PadCopper {
                shape: pad.shape.clone(),
                size: pad.size,
                offset: Point::ZERO,
            };
            for polygon in pad.placed_polygons(&face, 0) {
                let points = polygon.outline.flatten(1_000.0);
                if pad.paste[0] {
                    self.region(Layer::SolderPaste(Side::Top), &points);
                }
                if pad.paste[1] {
                    self.region(Layer::SolderPaste(Side::Bottom), &points);
                }
                if pad.mask[0] {
                    self.region(Layer::SolderMask(Side::Top), &points);
                }
                if pad.mask[1] {
                    self.region(Layer::SolderMask(Side::Bottom), &points);
                }
            }
            return;
        };
        let through = matches!(pad.kind, PadKind::ThroughHole | PadKind::NonPlated);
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
        let hidden_paste = -iu(pad.size.width.max(pad.size.height));
        let (paste_mode, paste) = if custom || (!through && !pad.paste[0] && !pad.paste[1]) {
            (2u8, hidden_paste)
        } else {
            pad.paste_margin.map_or((1, 0), |m| (2, iu(m)))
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
        block(&mut self.data, &pascal(&pad.number));
        block(&mut self.data, &[0]);
        block(&mut self.data, &pascal("|&|0"));
        block(&mut self.data, &[0]);
        block(&mut self.data, &g);
        block(&mut self.data, &s);
        self.count += 1;

        if custom {
            let face = PadCopper {
                shape: pad.shape.clone(),
                size: pad.size,
                offset: Point::ZERO,
            };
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
                    self.region(foil, &p.outline.flatten(1_000.0));
                }
                if pad.mask[i] {
                    for p in pad.placed_polygons(&face, pad.mask_margin.unwrap_or(0)) {
                        self.region(Layer::SolderMask(side), &p.outline.flatten(1_000.0));
                    }
                }
                if pad.paste[i] && !through {
                    for p in pad.placed_polygons(&face, pad.paste_margin.unwrap_or(0)) {
                        self.region(Layer::SolderPaste(side), &p.outline.flatten(1_000.0));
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
        head(&mut r, 69, FLAGS);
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

/// The checksum Altium stores beside an embedded model. Altium's own algorithm is not
/// documented; this is a stable 32-bit sum of the bytes, which readers do not check.
fn model_checksum(data: &[u8]) -> i32 {
    data.iter()
        .fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(u32::from(b))) as i32
}

/// A storage name: at most 31 characters, no characters compound files reserve, unique without
/// case among `taken`.
fn storage_name(name: &str, taken: &mut Vec<String>) -> String {
    let base: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '!' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut candidate: String = base.chars().take(31).collect();
    let mut n = 1;
    while taken
        .iter()
        .any(|t| t.eq_ignore_ascii_case(&candidate) || candidate.eq_ignore_ascii_case("Library"))
    {
        let suffix = format!("~{n}");
        candidate = base.chars().take(31 - suffix.len()).collect::<String>() + &suffix;
        n += 1;
    }
    taken.push(candidate.clone());
    candidate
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

/// Writes `footprints` into a `.PcbLib`. Each board holds one footprint, as the readers make
/// them; its first component names it ([`Component::footprint`], else the designator) and gives
/// its height and description.
///
/// [`Component::footprint`]: ecad_model::board::Component::footprint
pub fn pcblib(footprints: &[Board], options: &LibraryOptions) -> Written {
    let mut cf = Writer::new();
    let mut diagnostics = Vec::new();
    let mut taken = Vec::new();
    let mut names = Vec::new();
    let mut toc = String::new();
    let mut models: Vec<(String, Vec<u8>)> = Vec::new();
    let mut section_keys: Vec<(String, String)> = Vec::new();

    for (fi, board) in footprints.iter().enumerate() {
        let component = board.components.first();
        let name = component
            .map(|c| {
                if c.footprint.is_empty() {
                    c.designator.clone()
                } else {
                    c.footprint.clone()
                }
            })
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Footprint {}", fi + 1));
        let storage = storage_name(&name, &mut taken);
        if storage != name {
            section_keys.push((name.clone(), storage.clone()));
        }
        let mut fp = Footprint {
            board,
            data: Vec::new(),
            count: 0,
            skipped: BTreeMap::new(),
            name: name.clone(),
        };
        block(&mut fp.data, &pascal(&name));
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
            if z.keepout.is_some() {
                fp.skip("keep-out zone(s)");
                continue;
            }
            let pieces: Vec<&Contour> = if z.fill.is_empty() {
                vec![&z.outline]
            } else {
                z.fill.iter().map(|p| &p.outline).collect()
            };
            for c in pieces {
                fp.region(z.layer, &c.flatten(1_000.0));
            }
        }
        if !board.vias.is_empty() {
            *fp.skipped.entry("via(s)").or_default() += board.vias.len();
        }
        let height = component.and_then(|c| c.height).unwrap_or(0);
        for model in component.map_or(&[][..], |c| &c.models[..]) {
            match (&model.source, model.format) {
                (
                    ModelSource::Embedded {
                        name: model_name,
                        data,
                    },
                    ModelFormat::Step,
                ) => {
                    let id = guid(&format!("{name}/model/{}", models.len()));
                    let checksum = model_checksum(data);
                    let file = if model_name.is_empty() {
                        format!("{name}.step")
                    } else {
                        model_name.clone()
                    };
                    let height = if height > 0 { height } else { 1 };
                    fp.body(model, &id, &file, checksum, height);
                    let mut record = String::new();
                    let _ = write!(
                        record,
                        "EMBED=TRUE|MODELSOURCE=Undefined|ID={id}|ROTX={:.3}|ROTY={:.3}|ROTZ={:.3}|DZ=0|CHECKSUM={checksum}|NAME={}",
                        normalize_degrees(model.rotation[0]),
                        normalize_degrees(model.rotation[1]),
                        normalize_degrees(model.rotation[2]),
                        clean(&file)
                    );
                    models.push((record, data.to_vec()));
                }
                _ => fp.skip("3D model(s) that are not embedded STEP files"),
            }
        }
        for (what, n) in &fp.skipped {
            diagnostics.push(Diagnostic::warning(
                "altium.lib.not-written",
                format!("{name}: {n} {what} not written"),
            ));
        }
        let description = component
            .and_then(|c| {
                c.properties
                    .get("Description")
                    .or_else(|| c.properties.get("description"))
            })
            .map(|d| clean(d))
            .unwrap_or_default();
        let _ = write!(
            toc,
            "Name={}|Pad Count={}|Height={}|Description={description}\r\n",
            clean(&name),
            board.pads.iter().filter(|p| p.copper.is_some()).count(),
            mil(height).trim_end_matches("mil")
        );
        let mut header = Vec::new();
        put32(&mut header, fp.count);
        cf.add_stream(&format!("{storage}/Header"), header);
        cf.add_stream(&format!("{storage}/Data"), fp.data);
        let mut params = Vec::new();
        props_block(
            &mut params,
            &[
                ("PATTERN", clean(&name)),
                ("HEIGHT", mil(height)),
                ("DESCRIPTION", description),
                ("ITEMGUID", String::new()),
                ("REVISIONGUID", String::new()),
            ],
            true,
        );
        cf.add_stream(&format!("{storage}/Parameters"), params);
        cf.add_stream(&format!("{storage}/WideStrings"), vec![1, 0, 0, 0, 0]);
        names.push(name);
    }

    // File header: format name, version 5.01, eight-character id.
    let mut fh = Vec::new();
    block(&mut fh, &pascal("PCB 6.0 Binary Library File"));
    fh.extend_from_slice(&5.01f64.to_le_bytes());
    block(&mut fh, &pascal("PKGFORGE"));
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
    let mut bytes = text.into_bytes();
    bytes.push(0);
    block(&mut data, &bytes);
    put32(&mut data, names.len() as u32);
    for n in &names {
        block(&mut data, &pascal(n));
    }
    cf.add_stream("Library/Header", 1u32.to_le_bytes().to_vec());
    cf.add_stream("Library/Data", data);

    let mut toc_data = Vec::new();
    block(&mut toc_data, toc.as_bytes());
    cf.add_stream(
        "Library/ComponentParamsTOC/Header",
        1u32.to_le_bytes().to_vec(),
    );
    cf.add_stream("Library/ComponentParamsTOC/Data", toc_data);

    let mut model_data = Vec::new();
    for (i, (record, bytes)) in models.iter().enumerate() {
        let mut r = record.clone().into_bytes();
        r.push(0);
        block(&mut model_data, &r);
        cf.add_stream(
            &format!("Library/Models/{i}"),
            miniz_oxide::deflate::compress_to_vec_zlib(bytes, 6),
        );
    }
    cf.add_stream(
        "Library/Models/Header",
        (models.len() as u32).to_le_bytes().to_vec(),
    );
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
