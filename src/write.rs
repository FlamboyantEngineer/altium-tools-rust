//! Writes new Altium libraries: footprints into a `.PcbLib` ([`pcblib`]) and symbols into a
//! `.SchLib` ([`schlib`]). [`crate::library`] adds, changes, copies and removes the items of a library
//! that exists.
//!
//! Each [`Board`] given to [`pcblib`] is one footprint, laid out the way the KiCad and Altium
//! readers produce footprints: one [`Component`] at the origin
//! that owns every pad and graphic. What is written:
//!
//! - Pads: round, rectangular, octagonal and rounded-rectangle pads natively. Chamfered,
//!   trapezoid and custom pads become a small square pad inside the copper plus copper,
//!   solder-mask and paste regions of the exact shape (Altium's usual "custom pad" build).
//!   Pads with no copper (separate paste apertures) become mask and paste regions, and so do
//!   the openings of other pads that Altium's pads cannot have.
//! - Lines, arcs, circles, rectangles, polylines and polygons on silkscreen, assembly
//!   (mechanical 13/14), courtyard (mechanical 15/16), paste, mask and other mechanical layers:
//!   outlines as tracks and arcs, filled shapes as regions.
//! - Keep-outs, drawn or as zones: tracks, arcs and regions with Altium's keep-out flag and
//!   restrictions, never as copper.
//! - Vias through the board, and the texts of the footprint with their place, height and font.
//! - Embedded STEP models as 3D bodies on the mechanical layer of the assembly drawing whose outline is the assembly outline
//!   (or the box around the pads' positions).
//!
//! The designator and comment texts, and other texts that only repeat the designator, are not
//! written (and not reported): Altium adds them from the component. Every other item kind that is left out is
//! reported once per footprint in the returned diagnostics.
//!
//! Altium lists footprints in Windows-1252. A name outside it is listed with `_` for the
//! characters that do not fit, which is reported, and kept in full in the footprint's own
//! record.
//!
//! Records follow the layouts the reader in [`crate::pcb`] parses; bytes the reader does not
//! interpret (thermal-relief defaults, pad-stack tails) are copied from a pad saved by Altium
//! (the `Simple.PcbLib` sample of the Apache-2.0 `altium` crate, see `tests/samples/NOTICE.md`).

mod artwork;
mod copy;
mod edit;
mod identity;
mod loss;
mod schlib;
mod store;
mod update;

#[cfg(feature = "edit")]
pub(crate) use artwork::{VIA_FINISH_END, finish_via, has_finish, via_record};
#[cfg(feature = "edit")]
pub(crate) use edit::Raw;
use loss::{Loss, Losses};
pub use schlib::{SymbolLibraryOptions, schlib};
#[cfg(feature = "edit")]
pub(crate) use schlib::{netlist_line, simulation_kind, units_of};
pub use store::{FootprintLibrary, SymbolLibrary};
pub(crate) use store::{expect_footprints, expect_symbols, footprint_in, symbol_in};
pub use update::symbol_name;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, BoardText, Component, Drill, Graphic, Hole, KeepOut, Model3d, ModelFormat, ModelSource,
    Pad, PadCopper, PadKind, PadShape, TextRole,
};
use ecad_model::geometry::{
    BBox, Contour, Coord, Dash, PathSegment, Point, Point3, Polygon, Shape, Size, normalize_degrees,
};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::outline;

use crate::compound_writer::{StorageNames, Writer};
use crate::pcb::{
    BOTTOM, MID_LAYERS, MULTI, NET_TIE, NET_TIE_WITHOUT_BOM, PAD_JUMPER, PAD_LAYER_ID, TOP,
    WITHOUT_BOM, inner_layers, kind, library_mid_layers, model_checksum,
};
use crate::props::{Props, to_windows_1252, windows_1252, windows_1252_byte};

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
    /// One warning for each kind of loss and item, with its name in [`Diagnostic::items`] and the number in
    /// [`Diagnostic::count`]. The code starts with `altium.lib.` and ends in `-not-written` when something is
    /// left out, such as `altium.lib.pad-not-written`, and in `-approximated` when something near it is written. A
    /// changed name has a code that ends in `name-changed` or `number-changed`; a moved pin has `altium.lib.pin-rounded`
    /// or `altium.lib.pin-out-of-range`.
    pub diagnostics: Vec<Diagnostic>,
}

/// The farthest a coordinate of a footprint reaches, about 5.45 m: Altium's are signed 32-bit
/// numbers of 1/10 000 mil.
const REACH: Coord = i32::MAX as Coord * 254 / 100;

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
pub(crate) fn clean(value: &str) -> String {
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
pub(crate) fn guid(seed: &str) -> String {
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

/// A Pascal string: one length byte and up to 255 bytes of text, which can hold any character.
fn pascal(text: &str) -> Vec<u8> {
    let mut bytes = to_windows_1252(text);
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

/// The drawings that Altium keeps on a mechanical layer of that kind: the model's layer, the
/// mechanical layer it has in a new library, Altium's kind and the layer's name.
const ROLES: [(Layer, u8, &str, &str); 4] = [
    (
        Layer::Fabrication(Side::Top),
        13,
        "AssemblyTop",
        "Top Assembly",
    ),
    (
        Layer::Fabrication(Side::Bottom),
        14,
        "AssemblyBottom",
        "Bottom Assembly",
    ),
    (
        Layer::Courtyard(Side::Top),
        15,
        "CourtyardTop",
        "Top Courtyard",
    ),
    (
        Layer::Courtyard(Side::Bottom),
        16,
        "CourtyardBottom",
        "Bottom Courtyard",
    ),
];

/// What the layers of a library are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layers {
    /// The mechanical layer that has each role of [`ROLES`], when one has.
    roles: [Option<u8>; 4],
    /// The layer byte of each inner copper layer, from the first on.
    inner: [Option<u8>; MID_LAYERS as usize],
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            roles: [None; 4],
            // Mid-Layer 1 comes after the top layer.
            inner: std::array::from_fn(|i| u8::try_from(i + 2).ok()),
        }
    }
}

impl Layers {
    /// The layers a new library needs for `footprints`.
    fn of(footprints: &[Board]) -> Self {
        let drawn = |layer| footprints.iter().any(|b| draws_on(b, layer));
        Self {
            roles: ROLES.map(|(layer, n, ..)| drawn(layer).then_some(n)),
            ..Self::default()
        }
    }

    /// The inner copper layers of the library with this `Library/Data`, by the setup record at its start.
    fn in_library(data: &[u8]) -> Self {
        let inner = update::blocks(data)
            .next()
            .map(|setup| library_mid_layers(&Props::parse(setup)));
        let new = Self::default();
        Self {
            inner: inner.unwrap_or(new.inner),
            ..new
        }
    }

    /// The mechanical layer for drawings on `layer`: the one with its role, else the one it has
    /// in a new library.
    fn layer(self, layer: Layer) -> Option<u8> {
        let i = ROLES.iter().position(|(l, ..)| *l == layer)?;
        Some(self.roles[i].unwrap_or(ROLES[i].1))
    }
}

/// Whether the footprint has a drawing on `layer`.
fn draws_on(board: &Board, layer: Layer) -> bool {
    board.graphics.iter().any(|g| g.layer == layer)
        || board.tracks.iter().any(|t| t.layer == layer)
        || board.zones.iter().any(|z| z.layer == layer)
        || plain_texts(board).any(|t| t.layer == layer && t.text.visible)
}

/// The texts of a footprint that are not Altium's own, which it adds from the part.
fn plain_texts(board: &Board) -> impl Iterator<Item = &BoardText> {
    let part = board.components.first();
    let designator = part.map_or("", |c| c.designator.as_str());
    let texts = board.texts.iter();
    texts.filter(move |t| t.role == TextRole::Plain && !is_designator(&t.text.text, designator))
}

/// The V7 id of the signal layer before the top one.
const SIGNAL: u32 = 0x0100_0000;
/// The V7 id of mechanical layer 0.
const MECHANICAL: u32 = 0x0102_0000;

/// Layer ids of one model layer: the legacy byte and the V7 id.
fn layer_ids(layer: Layer, layers: Layers) -> Option<(u8, u32)> {
    let mech = |n: u8| (56 + n, MECHANICAL + u32::from(n));
    Some(match layer {
        Layer::TOP_COPPER => TOP,
        Layer::BOTTOM_COPPER => BOTTOM,
        Layer::Silkscreen(Side::Top) => (33, 0x0103_0006),
        Layer::Silkscreen(Side::Bottom) => (34, 0x0103_0007),
        Layer::SolderPaste(Side::Top) => (35, 0x0103_0008),
        Layer::SolderPaste(Side::Bottom) => (36, 0x0103_0009),
        Layer::SolderMask(Side::Top) => (37, 0x0103_000A),
        Layer::SolderMask(Side::Bottom) => (38, 0x0103_000B),
        Layer::KeepOut => (56, 0x0103_000D),
        Layer::Mechanical(n @ 1..=16) => mech(n),
        Layer::Copper(n) => {
            let at = usize::from(n).checked_sub(1)?;
            let byte = layers.inner.get(at).copied().flatten()?;
            (byte, SIGNAL + u32::from(byte))
        }
        _ => mech(layers.layer(layer)?),
    })
}

/// The V7 layer name used in region and body properties, for the layer byte `legacy`.
fn layer_name(legacy: u8) -> String {
    match legacy {
        1 => "TOP".to_owned(),
        2..=31 => format!("MID{}", legacy - 1),
        32 => "BOTTOM".to_owned(),
        33 => "TOPOVERLAY".to_owned(),
        34 => "BOTTOMOVERLAY".to_owned(),
        35 => "TOPPASTE".to_owned(),
        36 => "BOTTOMPASTE".to_owned(),
        37 => "TOPSOLDER".to_owned(),
        38 => "BOTTOMSOLDER".to_owned(),
        56 => "KEEPOUT".to_owned(),
        74 => "MULTILAYER".to_owned(),
        n => format!("MECHANICAL{}", n.saturating_sub(56)),
    }
}

/// Regions and 3D bodies share the same outline properties.
fn region_properties(layer: u8) -> Vec<(&'static str, String)> {
    vec![
        ("V7_LAYER", layer_name(layer)),
        ("NAME", " ".to_owned()),
        ("KIND", "0".to_owned()),
        ("SUBPOLYINDEX", "-1".to_owned()),
        ("UNIONINDEX", "0".to_owned()),
        ("ARCRESOLUTION", "0.5mil".to_owned()),
        ("ISSHAPEBASED", "FALSE".to_owned()),
        ("CAVITYHEIGHT", "0mil".to_owned()),
    ]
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

/// A pad geometry block saved by Altium; fields the writer sets are overwritten.
const PAD_GEOMETRY: &str = "010c00ffffffffffffffffffff5c8b030000000000d50b050087340400d50b050087340400d50b0500873404000000000001010100000000008056400100000000000000a08601000400a0860100400d0300400d030000000000409c0000000000000000000101010000000000000000000001000001000000409c000000dfad45bb7f04a04da2a69719e1019a317763603e27e4dd4cabe5ec7caf5cd0a200000000ffffff7fffffff7f000112000000000000000000000001030000000000000000";
/// The tail of a pad's size-and-shape block after the corner radii (bytes 596 to 651).
const PAD_STACK_TAIL: &str = "0000000000000000000000000000000000000000000000000000000000000000010000000f0000000400800109d50b0500873404001900";

/// Where a pad geometry block holds the pin package length (internal units) and delay (seconds).
const PACKAGE_LENGTH: std::ops::Range<usize> = 158..162;
const PACKAGE_DELAY: std::ops::Range<usize> = 194..202;

/// The length word at 172 excludes itself. A pad with a delay grows the
/// extension from 18 to 26 bytes, even when its delay happens to be zero.
fn extend_pad_geometry(g: &mut Vec<u8>) {
    g.resize(PACKAGE_DELAY.end, 0);
    g[171] = 1;
    g[172..176].copy_from_slice(&((PACKAGE_DELAY.end - 176) as u32).to_le_bytes());
}

pub(crate) fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0))
        .collect()
}

/// What an arc is in Altium, where equal angles are a full turn.
enum Turn {
    Full,
    /// Counterclockwise from one angle to the other.
    Part(f64, f64),
    /// An arc without a sweep: a point.
    Point,
}

/// The arc from `start` over `sweep` degrees, with angles as `round` writes them. `None` when
/// an angle is not a number.
fn turn(start: f64, sweep: f64, round: impl Fn(f64) -> f64) -> Option<Turn> {
    if !start.is_finite() || !sweep.is_finite() {
        return None;
    }
    if sweep.abs() >= 360.0 {
        return Some(Turn::Full);
    }
    // Altium arcs run counterclockwise.
    let (from, to) = if sweep >= 0.0 {
        (start, start + sweep)
    } else {
        (start + sweep, start)
    };
    let [from, to] = [from, to].map(|a| round(normalize_degrees(a)));
    Some(
        if (normalize_degrees(from) - normalize_degrees(to)).abs() > f64::EPSILON {
            Turn::Part(from, to)
        } else if sweep.abs() > 180.0 {
            Turn::Full
        } else {
            Turn::Point
        },
    )
}

/// Where an arc starts.
fn arc_start(center: Point, radius: Coord, angle: f64) -> Point {
    let (sin, cos) = angle.to_radians().sin_cos();
    center + Point::from_f64(radius as f64 * cos, radius as f64 * sin)
}

/// How far a square that has to stay inside copper keeps from its edge: the tolerance of
/// flattened arcs (1 µm) and rounding.
const EDGE_SLACK: f64 = 2_000.0;
/// A square pad at the shape's own origin is kept when it is at least this wide.
const GOOD_ANCHOR: Coord = 100_000;
/// The narrowest square pad that is written.
const MIN_ANCHOR: Coord = 10_000;
/// Lines in each direction on which a place for the pad is looked for, and the spans of
/// copper tried on each: together they bound the work on a shape with many corners.
const ANCHOR_LINES: u32 = 16;
const ANCHOR_SPANS: usize = 4;

/// The half side of the largest upright square about `c` that lies in the area with these
/// rings, an outline and its holes; 0 outside of it.
fn room(c: (f64, f64), rings: &[Vec<Point>]) -> f64 {
    let mut inside = false;
    let mut room = f64::INFINITY;
    for ring in rings {
        let ends = ring.iter().zip(ring.iter().cycle().skip(1));
        for (a, b) in ends {
            let [(ax, ay), (bx, by)] = [a, b].map(|p| (p.x as f64 - c.0, p.y as f64 - c.1));
            if (ay > 0.0) != (by > 0.0) && ax + (bx - ax) * (ay / (ay - by)) > 0.0 {
                inside = !inside;
            }
            // The nearest point of the edge, by the longer of both distances: at an end or
            // where the edge meets an axis or a diagonal through `c`.
            let at = |t: f64| (ax + (bx - ax) * t).abs().max((ay + (by - ay) * t).abs());
            let (dx, dy) = (bx - ax, by - ay);
            let meets = [
                -ax / dx,
                -ay / dy,
                (ay - ax) / (dx - dy),
                -(ax + ay) / (dx + dy),
            ];
            let nearest = meets.into_iter().filter(|t| t.is_finite());
            for t in nearest.chain([0.0, 1.0]) {
                room = room.min(at(t.clamp(0.0, 1.0)));
            }
        }
    }
    if inside && room.is_finite() {
        room
    } else {
        0.0
    }
}

/// How wide the copper ring around a drilled hole is where it is narrowest, when the hole lies in one of the copper
/// `polygons`.
fn ring(polygons: &[Polygon], drill: &Drill) -> Option<Coord> {
    let half = (drill.slot_length.unwrap_or(0) - drill.diameter).max(0) / 2;
    let end = Point::new(half, 0).rotated(Point::ZERO, drill.slot_rotation);
    let slot = [drill.offset - end, drill.offset + end].map(|p| (p.x as f64, p.y as f64));
    let widest = polygons.iter().filter_map(|p| {
        let rings = std::iter::once(&p.outline).chain(&p.holes);
        let rings: Vec<Vec<Point>> = rings.map(|r| r.flatten(1_000.0)).collect();
        (room(slot[0], &rings) > 0.0).then(|| {
            let edges = rings
                .iter()
                .flat_map(|r| r.iter().zip(r.iter().cycle().skip(1)));
            let gaps =
                edges.map(|(a, b)| segments_apart(slot, [a, b].map(|p| (p.x as f64, p.y as f64))));
            gaps.fold(f64::INFINITY, f64::min)
        })
    });
    let gap = widest.fold(0.0, f64::max) - drill.diameter as f64 / 2.0 - EDGE_SLACK;
    (gap >= 1.0 && gap.is_finite()).then_some(gap as Coord)
}

/// The distance between two line segments.
fn segments_apart(one: [(f64, f64); 2], other: [(f64, f64); 2]) -> f64 {
    let to_line = |p: (f64, f64), [a, b]: [(f64, f64); 2]| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = dx * dx + dy * dy;
        let t = if length > 0.0 {
            (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (a.0 + dx * t - p.0).hypot(a.1 + dy * t - p.1)
    };
    let side = |p: (f64, f64), [a, b]: [(f64, f64); 2]| {
        (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
    };
    let parts = |[a, b]: [(f64, f64); 2], line| side(a, line) * side(b, line) < 0.0;
    if parts(one, other) && parts(other, one) {
        return 0.0;
    }
    let ends = [
        to_line(one[0], other),
        to_line(one[1], other),
        to_line(other[0], one),
        to_line(other[1], one),
    ];
    ends.into_iter().fold(f64::INFINITY, f64::min)
}

/// The middle and side of a square pad inside the copper `polygons`, `side` wide when that
/// fits: at the shape's origin when there is room, else where there is most of those tried.
/// `None` when the copper is too narrow for one.
fn anchor(polygons: &[Polygon], side: Coord) -> Option<(Point, Coord)> {
    let shapes: Vec<Vec<Vec<Point>>> = polygons
        .iter()
        .map(|p| {
            let rings = std::iter::once(&p.outline).chain(&p.holes);
            rings.map(|r| r.flatten(1_000.0)).collect()
        })
        .collect();
    let mut bbox = BBox::default();
    for p in shapes.iter().flatten().flatten() {
        bbox.include(*p);
    }
    if bbox.is_empty() {
        return None;
    }
    let side = if side > 0 {
        side
    } else {
        bbox.width().min(bbox.height()) / 2
    };
    let fits = |c: Point, rings: &[Vec<Point>]| {
        let room = room((c.x as f64, c.y as f64), rings) - EDGE_SLACK;
        ((room * 2.0) as Coord).clamp(0, side)
    };
    let own = shapes.iter().map(|rings| fits(Point::ZERO, rings)).max()?;
    if own >= side.min(GOOD_ANCHOR) {
        return Some((Point::ZERO, own));
    }
    let mut best = (Point::ZERO, own);
    for rings in &shapes {
        let mut own = BBox::default();
        for p in rings.iter().flatten() {
            own.include(*p);
        }
        for upright in [false, true] {
            let axes = |p: &Point| if upright { (p.y, p.x) } else { (p.x, p.y) };
            let (from, to) = (axes(&own.min).1, axes(&own.max).1);
            for k in 0..ANCHOR_LINES {
                let share = (f64::from(k) + 0.5) / f64::from(ANCHOR_LINES);
                // Between whole coordinates, so that no corner is on the line.
                let line = (from as f64 + (to - from) as f64 * share).floor() + 0.5;
                let mut cuts = Vec::new();
                for ring in rings {
                    for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                        let ((au, av), (bu, bv)) = (axes(a), axes(b));
                        let (av, bv) = (av as f64 - line, bv as f64 - line);
                        if (av > 0.0) != (bv > 0.0) {
                            cuts.push(au as f64 + (bu - au) as f64 * (av / (av - bv)));
                        }
                    }
                }
                cuts.sort_unstable_by(f64::total_cmp);
                let mut spans = cuts.as_chunks::<2>().0.to_vec();
                spans.sort_by(|a, b| (b[1] - b[0]).total_cmp(&(a[1] - a[0])));
                for [a, b] in spans.into_iter().take(ANCHOR_SPANS) {
                    let (u, v) = (a.midpoint(b), line);
                    let c = if upright {
                        Point::from_f64(v, u)
                    } else {
                        Point::from_f64(u, v)
                    };
                    let found = fits(c, rings);
                    if found > best.1 {
                        best = (c, found);
                    }
                }
            }
        }
    }
    (best.1 >= side.min(MIN_ANCHOR)).then_some(best)
}

/// The outer copper layer of a side.
fn foil(side: Side) -> Layer {
    match side {
        Side::Top => Layer::TOP_COPPER,
        Side::Bottom => Layer::BOTTOM_COPPER,
    }
}

/// Collects what one footprint writes.
struct Footprint<'a> {
    board: &'a Board,
    data: Vec<u8>,
    count: u32,
    pad_count: u32,
    /// Byte position of the jumper number by source pad index. Some pads become regions or are omitted.
    jumper_slots: HashMap<usize, usize>,
    lost: Losses,
    /// The texts, for the stream that holds them in full.
    texts: Vec<String>,
    models: Vec<Model>,
    /// Pad numbers that are cut or have characters that were replaced, and such model names.
    changed_pads: usize,
    changed_models: usize,
    /// Model names that got the extension of their format.
    extended: usize,
    name: &'a str,
    /// The library's assembly and courtyard layers.
    layers: Layers,
}

impl<'a> Footprint<'a> {
    fn new(board: &'a Board, name: &'a str, layers: Layers) -> Self {
        Self {
            board,
            data: Vec::new(),
            count: 0,
            pad_count: 0,
            jumper_slots: HashMap::new(),
            lost: Losses::default(),
            texts: Vec::new(),
            models: Vec::new(),
            changed_pads: 0,
            changed_models: 0,
            extended: 0,
            name,
            layers,
        }
    }

    /// What was left out or changed, but for the footprint's own name.
    fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut out: Vec<Diagnostic> = self.lost.diagnostics(self.name).collect();
        for (code, n, what) in [
            (
                "altium.lib.pad-number-changed",
                self.changed_pads,
                "pad number(s) shortened or with replaced characters",
            ),
            (
                "altium.lib.model-name-changed",
                self.changed_models,
                "model name(s) with replaced characters",
            ),
            (
                "altium.lib.model-name-changed",
                self.extended,
                "model name(s) with .step added, which tells the format",
            ),
        ] {
            if n > 0 {
                let count = u32::try_from(n).unwrap_or(u32::MAX);
                let note = Diagnostic::warning(code, format!("{}: {n} {what}", self.name));
                out.push(note.about(self.name).times(count));
            }
        }
        out
    }

    fn skip(&mut self, what: Loss) {
        self.lost.add(what, 1);
    }

    fn on(&self, layer: Layer, keepout: Option<u8>) -> Option<On> {
        let (layer, id) = layer_ids(layer, self.layers)?;
        Some(On { layer, id, keepout })
    }

    /// Whether an item with these corners is past what Altium's coordinates hold. It is left
    /// out then, and counted.
    fn too_far(&mut self, corners: &[Point]) -> bool {
        let far = |v: Coord| !(-REACH..=REACH).contains(&v);
        let far = corners.iter().any(|p| far(p.x) || far(p.y));
        if far {
            self.skip(loss::TOO_FAR);
        }
        far
    }

    /// Counts a drawing that the library's mechanical layers mix with others.
    fn layer_kept(&mut self, layer: Layer) {
        match layer {
            Layer::Mechanical(n) if self.layers.roles.contains(&Some(n)) => {
                self.skip(loss::LAYER_SHARED);
            }
            _ => {
                let role = ROLES.iter().position(|(l, ..)| *l == layer);
                if role.is_some_and(|i| self.layers.roles[i].is_none()) {
                    self.skip(loss::LAYER_ROLE);
                }
            }
        }
    }

    fn track(&mut self, on: On, a: Point, b: Point, width: Coord) {
        if self.too_far(&[a, b]) {
            return;
        }
        self.data.push(kind::TRACK);
        let r = track_record(on.layer, on.id, on.keepout, a, b, width);
        block(&mut self.data, &r);
        self.count += 1;
    }

    fn arc(&mut self, on: On, center: Point, radius: Coord, start: f64, end: f64, width: Coord) {
        let corner = Point::new(radius, radius);
        if self.too_far(&[center - corner, center + corner]) {
            return;
        }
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
                PathSegment::Line { to } => {
                    self.track(on, at, to, width);
                    at = to;
                }
                PathSegment::Arc { center, to, sweep } => {
                    let radius = at.distance(center).round() as Coord;
                    match turn(at.angle_from(center), sweep, |a| a) {
                        Some(Turn::Part(s, e)) => self.arc(on, center, radius, s, e, width),
                        Some(Turn::Full) => self.arc(on, center, radius, 0.0, 360.0, width),
                        Some(Turn::Point) => self.track(on, at, to, width),
                        None => self.skip(loss::NO_ANGLE),
                    }
                    at = to;
                }
            }
        }
    }

    /// A filled region.
    fn region(&mut self, layer: Layer, polygon: &Polygon, keepout: Option<u8>) {
        match self.on(layer, keepout) {
            Some(on) => self.region_on(on, polygon, false),
            None => self.skip(loss::REGION_LAYER),
        }
    }

    /// An opening in the board.
    fn cutout(&mut self, outline: &Contour) {
        let (layer, id) = MULTI;
        let through = On {
            layer,
            id,
            keepout: None,
        };
        self.region_on(through, &Polygon::simple(outline.clone()), true);
    }

    fn region_on(&mut self, on: On, polygon: &Polygon, cutout: bool) {
        let keepout = on.keepout;
        let Ok(holes) = u16::try_from(polygon.holes.len()) else {
            self.skip(loss::REGION_HOLES);
            return;
        };
        let rings = std::iter::once(&polygon.outline).chain(&polygon.holes);
        let rings: Vec<Vec<Point>> = rings.map(|r| r.flatten(1_000.0)).collect();
        if self.too_far(&rings[0]) {
            return;
        }
        self.data.push(kind::REGION);
        let mut r = Vec::new();
        head(&mut r, on.layer, keepout.is_some());
        r.push(0);
        r.extend_from_slice(&holes.to_le_bytes());
        r.extend_from_slice(&[0; 2]);
        let mut props = region_properties(on.layer);
        props.extend(keepout.map(|bits| ("KEEPOUTRESTRICTIONS", bits.to_string())));
        if cutout {
            props.push(("ISBOARDCUTOUT", "TRUE".to_owned()));
        }
        props_block(&mut r, &props, false);
        for ring in &rings {
            vertices(&mut r, ring);
        }
        block(&mut self.data, &r);
        self.count += 1;
    }

    /// Altium's restriction bits for a keep-out (AT-PCB-10.2), or `None` when it restricts
    /// nothing Altium knows. What is lost is counted.
    fn restrictions(&mut self, k: KeepOut) -> Option<u8> {
        if k.footprints {
            self.skip(loss::KEEPOUT_PARTS);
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
            self.skip(loss::KEEPOUT_EMPTY);
        }
        (bits != 0).then_some(bits)
    }

    fn graphic(&mut self, g: &Graphic) {
        if g.clear {
            self.skip(loss::CLEARING);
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
        let Some(on) = self.on(g.layer, keepout) else {
            self.skip(loss::GRAPHIC_LAYER);
            return;
        };
        self.layer_kept(g.layer);
        if g.stroke.dash != Dash::Solid {
            self.skip(loss::DASH);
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
            } => match turn(*start_angle, *sweep, |a| a) {
                Some(Turn::Part(s, e)) => self.arc(on, *center, *radius, s, e, width),
                Some(Turn::Full) => self.arc(on, *center, *radius, 0.0, 360.0, width),
                Some(Turn::Point) => {
                    let p = arc_start(*center, *radius, *start_angle);
                    self.track(on, p, p, width);
                }
                None => self.skip(loss::NO_ANGLE),
            },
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
            Shape::Ellipse { .. } => self.skip(loss::ELLIPSE),
            Shape::Bezier { points } => {
                for pair in bezier_points(points).windows(2) {
                    self.track(on, pair[0], pair[1], width);
                }
            }
        }
    }

    /// The mask and paste openings of a pad on one side as regions, for those that no pad of
    /// Altium's has.
    fn openings(&mut self, pad: &Pad, side: Side, mask: bool, paste: bool) {
        if mask && pad.mask_open(side) {
            let margin = pad.mask_margin.unwrap_or(0);
            for p in pad.placed_polygons(&pad.mask_geometry(side), margin) {
                self.region(Layer::SolderMask(side), &p, None);
            }
        }
        if paste {
            for p in pad.paste_polygons(side) {
                self.region(Layer::SolderPaste(side), &p, None);
            }
        }
    }

    fn pad(&mut self, pad: &Pad, index: usize) {
        let slot_turn = pad.drill.as_ref().map_or(0.0, |d| d.slot_rotation);
        if !pad.rotation.is_finite() || !slot_turn.is_finite() {
            self.skip(loss::PAD_ANGLE);
            let mut pad = pad.clone();
            for angle in std::iter::once(&mut pad.rotation)
                .chain(pad.drill.as_mut().map(|d| &mut d.slot_rotation))
            {
                *angle = if angle.is_finite() { *angle } else { 0.0 };
            }
            return self.pad(&pad, index);
        }
        let through = matches!(pad.kind, PadKind::ThroughHole | PadKind::NonPlated);
        if pad.drill.is_some() && !(through && pad.copper.is_some()) {
            self.skip(loss::PAD_HOLE);
        }
        let Some(copper) = pad.copper else {
            // A paste (or mask) aperture without copper.
            for side in [Side::Top, Side::Bottom] {
                self.openings(pad, side, true, true);
            }
            return;
        };
        let (layer, layer_id) = if through {
            MULTI
        } else if copper.from == Layer::BOTTOM_COPPER {
            BOTTOM
        } else if copper.from == Layer::TOP_COPPER {
            TOP
        } else if let Some(on) = self.on(copper.from, None) {
            (on.layer, on.id)
        } else {
            self.skip(loss::PAD_INNER);
            return;
        };
        let inner = !through && copper.from.side().is_none();
        if through && copper != LayerSpan::THROUGH {
            self.skip(loss::PAD_SPAN);
        }
        // Top-middle-bottom mode records a different round land on the back
        // without changing the inner lands or the common hole.
        let bottom = match pad.layer_overrides.as_slice() {
            [] => None,
            [(Layer::BOTTOM_COPPER, face)]
                if through
                    && copper == LayerSpan::THROUGH
                    && pad.shape == PadShape::Circle
                    && face.shape == PadShape::Circle
                    && face.offset == Point::ZERO =>
            {
                Some(face.size.width.max(face.size.height))
            }
            _ => {
                self.skip(loss::PAD_FACES);
                None
            }
        };
        let face = PadCopper {
            shape: pad.shape.clone(),
            size: pad.size,
            offset: Point::ZERO,
        };
        // Native shapes; others are drawn as regions around a pad that lies on the copper: as wide as it allows
        // around a hole, whose inner layers have nothing else, else a small square.
        let drill = pad.drill.as_ref().filter(|_| through);
        let min_side = pad.size.width.min(pad.size.height).max(1);
        let mut middle = Point::ZERO;
        let mut turn = 0.0;
        let (code, alt, pct, size, custom) = match &pad.shape {
            PadShape::Circle => {
                let side = pad.size.width.max(pad.size.height);
                (1u8, 1u8, 0u8, Size::new(side, side), false)
            }
            PadShape::Oval => (1, 1, 0, pad.size, false),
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
                let polygons = face.polygons();
                if let Some((d, ring)) = drill.and_then(|d| Some((d, ring(&polygons, d)?))) {
                    middle = d.offset;
                    // The land lies along the slot.
                    turn = d.slot_length.map_or(0.0, |_| d.slot_rotation);
                    let long = d.slot_length.unwrap_or(0).max(d.diameter);
                    let size = Size::new(long + 2 * ring, d.diameter + 2 * ring);
                    (1, 1, 0, size, true)
                } else {
                    let Some((at, side)) = anchor(&polygons, min_side / 2) else {
                        self.skip(loss::PAD_NARROW);
                        return;
                    };
                    middle = at;
                    (2, 2, 0, Size::new(side, side), true)
                }
            }
        };
        // Altium places the pad at its hole; the copper may be offset from it.
        let hole_offset = drill.map_or(middle, |d| d.offset);
        let at = pad.position + hole_offset.rotated(Point::ZERO, pad.rotation);
        let copper_offset = middle - hole_offset;
        let half = Point::new(size.width / 2, size.height / 2);
        if self.too_far(&[at - half, at + half]) {
            return;
        }

        let mut g = hex(PAD_GEOMETRY);
        g[0] = layer;
        g[PAD_LAYER_ID].copy_from_slice(&layer_id.to_le_bytes());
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
        for face in [21, 29] {
            set(face, iu(size.width));
            set(face + 4, iu(size.height));
        }
        set(37, iu(bottom.unwrap_or(size.width)));
        set(41, iu(bottom.unwrap_or(size.height)));
        set(45, drill.map_or(0, |d| iu(d.diameter)));
        let (paste_x, paste_y) = pad.paste_margins(&face);
        let has_paste = through || copper.from.side().is_some_and(|side| pad.has_paste(side));
        // Altium has one margin for both axes. An opening with two is a region instead.
        let own_paste = custom || paste_x != paste_y;
        // A margin that leaves no opening, the pad's own if it has one.
        let hidden_paste = pad
            .paste_margin
            .filter(|m| !own_paste && m.saturating_mul(2).saturating_add(min_side) <= 0)
            .map_or_else(
                || iu(pad.size.width.max(pad.size.height)).saturating_neg(),
                iu,
            );
        let (paste_mode, paste) = if own_paste || !has_paste {
            (2u8, hidden_paste)
        } else if pad.paste_margin.is_none() && (paste_x, paste_y) == (0, 0) {
            (1, 0)
        } else {
            (2, iu(paste_x))
        };
        // The opening of a pad inside a drawn shape stays inside that shape's.
        let mask_margin = pad.mask_margin.or(custom.then_some(0));
        let (mask_mode, mask) = mask_margin.map_or((1, 40_000), |m| (2, iu(m)));
        set(86, paste);
        set(90, mask);
        g[49..52].fill(code);
        g[52..60].copy_from_slice(&normalize_degrees(pad.rotation + turn).to_le_bytes());
        g[60] = u8::from(pad.kind != PadKind::NonPlated);
        g[62] = u8::from(bottom.is_some());
        g[101] = paste_mode;
        g[102] = mask_mode;
        let id = guid(&format!("{}/pad/{index}", self.name));
        let id = hex(&id.replace(['{', '}', '-'], ""));
        g[126..142].copy_from_slice(&id);
        if let Some(die) = &pad.die {
            // Where the reader finds the pin package length and delay (AT-PCB-8.8).
            extend_pad_geometry(&mut g);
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
        let slot = drill.and_then(|d| d.slot_length.filter(|&l| l > d.diameter));
        s.push(if slot.is_some() { 2 } else { 0 });
        puti(&mut s, slot.map_or(0, iu));
        s.extend_from_slice(&drill.map_or(0.0, |d| d.slot_rotation - turn).to_le_bytes());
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
        self.changed_pads += usize::from(!fits(&pad.number));
        block(&mut self.data, &pascal(&pad.number));
        block(&mut self.data, &[0]);
        block(&mut self.data, &pascal("|&|0"));
        block(&mut self.data, &[0]);
        block(&mut self.data, &g);
        if !self.board.jumpers.is_empty() && index < self.board.pads.len() {
            let at = self.data.len() - g.len() + PAD_JUMPER.start;
            self.jumper_slots.insert(index, at);
        }
        block(&mut self.data, &s);
        self.count += 1;
        self.pad_count += 1;

        if custom && inner {
            for p in pad.placed_polygons(&face, 0) {
                self.region(copper.from, &p, None);
            }
        }
        for side in [Side::Top, Side::Bottom] {
            let lands = copper.contains(foil(side));
            if custom && lands {
                for p in pad.placed_polygons(&face, 0) {
                    self.region(foil(side), &p, None);
                }
            }
            // Altium's own pads have a mask opening where they have copper, and paste on one
            // side when they have no hole.
            let native = lands && !custom;
            self.openings(pad, side, !native, !native || through || own_paste);
        }
    }

    /// Each pad can carry just one number. Validate the entire group before joining any pads.
    fn jumpers(&mut self) {
        let mut number = 0_i16;
        for group in &self.board.jumpers {
            let mut seen = HashSet::new();
            let complete = group.pads.len() >= 2
                && group
                    .pads
                    .iter()
                    .all(|i| self.jumper_slots.contains_key(i) && seen.insert(*i));
            if !complete || number == i16::MAX {
                self.lost.add(loss::JUMPER, 1);
                continue;
            }
            number += 1;
            for i in &group.pads {
                let at = self
                    .jumper_slots
                    .remove(i)
                    .expect("each pad has its own slot");
                self.data[at..at + PAD_JUMPER.len()].copy_from_slice(&number.to_le_bytes());
            }
        }
    }

    /// The 3D models of `part`. The library has `first` of them already.
    fn part_models(&mut self, part: &Component, first: usize) {
        let height = part.height.unwrap_or(0);
        for model in &part.models {
            if matches!(model.source, ModelSource::Extruded { .. }) {
                self.extruded(model);
                continue;
            }
            let (
                ModelSource::Embedded {
                    name: model_name,
                    data,
                },
                ModelFormat::Step,
            ) = (&model.source, model.format)
            else {
                self.skip(loss::MODEL_KIND);
                continue;
            };
            if model.scale.iter().any(|&s| (s - 1.0).abs() > 1e-9) {
                self.skip(loss::MODEL_SCALE);
            }
            if !model.visible {
                self.skip(loss::MODEL_HIDDEN);
            }
            if self.too_far(&[
                Point::new(model.offset.x, model.offset.y),
                Point::new(model.offset.z, 0),
            ]) {
                continue;
            }
            if !model.rotation.iter().all(|r| r.is_finite()) || !model.opacity.is_finite() {
                self.skip(loss::MODEL_ANGLE);
            }
            let id = guid(&format!(
                "{}/model/{}",
                self.name,
                first + self.models.len()
            ));
            let checksum = model_checksum(data);
            let mut file = if model_name.is_empty() {
                format!("{}.step", self.name)
            } else {
                clean(model_name)
            };
            self.changed_models +=
                usize::from(!spelled(&file) || !model_name.is_empty() && file != *model_name);
            // The format is known by the name alone.
            if ModelFormat::from_path(&file) != ModelFormat::Step {
                file.push_str(".step");
                self.extended += 1;
            }
            self.body(model, &id, &file, checksum, height.max(1));
            // The model table stores the same bits as a signed decimal, the body as unsigned.
            let checksum = checksum as i32;
            let dz = iu(model.offset.z);
            let [x, y, z] = model.rotation.map(|r| normalize_degrees(finite(r)));
            let mut record = to_windows_1252(&format!(
                "EMBED=TRUE|MODELSOURCE=Undefined|ID={id}|ROTX={x:.3}|ROTY={y:.3}|ROTZ={z:.3}|DZ={dz}|CHECKSUM={checksum}|NAME={file}"
            ));
            record.push(0);
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
            self.models.push((record, Arc::new(packed)));
        }
    }

    /// A 3D body holding an embedded STEP model.
    fn body(&mut self, model: &Model3d, id: &str, name: &str, checksum: u32, height: Coord) {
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
        let f3 = |v: f64| format!("{:.3}", normalize_degrees(finite(v)));
        self.body_record(
            [0, height],
            8_421_504,
            model.opacity,
            vec![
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
            &outline,
        );
    }

    /// A 3D body of an outline between two heights. Moved, turned or scaled ones have no form.
    fn extruded(&mut self, model: &Model3d) {
        let ModelSource::Extruded {
            outline,
            standoff,
            height,
            color,
        } = &model.source
        else {
            return;
        };
        let is_placed = model.offset != Point3::default()
            || model.rotation.iter().any(|&r| r != 0.0)
            || model.scale.iter().any(|&s| (s - 1.0).abs() > 1e-9);
        if is_placed {
            self.skip(loss::BODY_PLACED);
            return;
        }
        let points = outline.flatten(1_000.0);
        if points.len() < 3 {
            self.skip(loss::BODY_EMPTY);
            return;
        }
        if self.too_far(&points) {
            return;
        }
        if !model.visible {
            self.skip(loss::MODEL_HIDDEN);
        }
        let id = guid(&format!("{}/extruded/{}", self.name, self.count));
        self.body_record(
            [*standoff, *height],
            color.map_or(8_421_504, schlib::color),
            model.opacity,
            vec![
                ("MODELID", id),
                ("MODEL.CHECKSUM", "0".to_owned()),
                ("MODEL.EMBED", "FALSE".to_owned()),
                ("MODEL.NAME", String::new()),
                ("MODEL.2D.X", "0mil".to_owned()),
                ("MODEL.2D.Y", "0mil".to_owned()),
                ("MODEL.2D.ROTATION", "0.000".to_owned()),
                ("MODEL.3D.ROTX", "0.000".to_owned()),
                ("MODEL.3D.ROTY", "0.000".to_owned()),
                ("MODEL.3D.ROTZ", "0.000".to_owned()),
                ("MODEL.3D.DZ", "0mil".to_owned()),
                ("MODEL.MODELTYPE", "0".to_owned()),
                ("MODEL.EXTRUDED.MINZ", mil(*standoff)),
                ("MODEL.EXTRUDED.MAXZ", mil(*height)),
            ],
            &points,
        );
    }

    /// The record of a 3D body between two heights, with what its kind of `model` needs.
    fn body_record(
        &mut self,
        [standoff, height]: [Coord; 2],
        color: u32,
        opacity: f64,
        model: Vec<(&str, String)>,
        outline: &[Point],
    ) {
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        // Altium keeps the bodies beside the assembly drawing.
        let layer = layer_ids(Layer::Fabrication(Side::Top), self.layers).map_or(69, |(n, _)| n);
        let mut props = region_properties(layer);
        props.extend([
            ("STANDOFFHEIGHT", mil(standoff)),
            ("OVERALLHEIGHT", mil(height)),
            ("BODYPROJECTION", "0".to_owned()),
            ("ARCRESOLUTION", "0.5mil".to_owned()),
            ("BODYCOLOR3D", color.to_string()),
            ("BODYOPACITY3D", format!("{opacity:.3}")),
            ("IDENTIFIER", String::new()),
            ("TEXTURE", String::new()),
            ("TEXTURECENTERX", "0mil".to_owned()),
            ("TEXTURECENTERY", "0mil".to_owned()),
            ("TEXTURESIZEX", "0mil".to_owned()),
            ("TEXTURESIZEY", "0mil".to_owned()),
            ("TEXTUREROTATION", " 0.00000000000000E+0000".to_owned()),
        ]);
        props.extend(model);
        self.data.push(kind::BODY);
        let mut r = Vec::new();
        head(&mut r, layer, false);
        r.push(0);
        r.extend_from_slice(&[0; 4]);
        props_block(&mut r, &props, false);
        vertices(&mut r, outline);
        block(&mut self.data, &r);
        self.count += 1;
    }
}

/// `v`, or 0 when it is not a number.
fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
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

/// Said of a name that [`clean`] changed.
const SEPARATORS_IN_NAME: &str =
    "bars and line breaks in the name are spaces, since they end a field";

/// Whether Windows-1252 can spell `text`.
fn spelled(text: &str) -> bool {
    text.is_ascii() || text.chars().all(|c| windows_1252_byte(c).is_some())
}

/// Whether Altium's lists can hold `name`: Windows-1252, and at most 255 bytes of it.
fn fits(name: &str) -> bool {
    spelled(name) && name.chars().count() <= 255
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
/// `layers` says which of mechanical 13 to 16 carry assembly and courtyard drawings; the others
/// stay plain mechanical layers. `inner` counts the copper layers between the outer ones.
fn layer_keys(layers: Layers, inner: u8) -> String {
    struct L {
        name: String,
        id: u32,
        extra: &'static str,
    }
    let row = |name: &str, id: u32, extra: &'static str| L {
        name: name.to_owned(),
        id,
        extra,
    };
    let core = "|DIELTYPE=0|DIELCONST=4.800|DIELHEIGHT=12.6mil|DIELMATERIAL=FR-4";
    let mask = "|DIELTYPE=3|DIELCONST=3.500|DIELHEIGHT=0.4mil|DIELMATERIAL=Solder Resist|COVERLAY_EXPANSION=0mil";
    let mut stack = vec![
        row("Top Paste", 0x0103_0008, ""),
        row("Top Overlay", 0x0103_0006, ""),
        row("Top Solder", 0x0103_000A, mask),
        row("Top Layer", TOP.1, "|COPTHICK=1.4mil|COMPONENTPLACEMENT=1"),
        row("Dielectric 1", 0x0104_0001, core),
    ];
    for n in 1..=u32::from(inner) {
        let name = format!("Mid-Layer {n}");
        stack.push(row(&name, TOP.1 + n, "|COPTHICK=1.4mil"));
        let name = format!("Dielectric {}", n + 1);
        stack.push(row(&name, 0x0104_0001 + n, core));
    }
    stack.extend([
        row(
            "Bottom Layer",
            BOTTOM.1,
            "|COPTHICK=1.4mil|COMPONENTPLACEMENT=2",
        ),
        row("Bottom Solder", 0x0103_000B, mask),
        row("Bottom Overlay", 0x0103_0007, ""),
        row("Bottom Paste", 0x0103_0009, ""),
    ]);
    let mut s = String::new();
    for (i, l) in stack.iter().enumerate() {
        let extra = l.extra.replace('|', &format!("|V9_STACK_LAYER{i}_"));
        let _ = write!(
            s,
            "|V9_STACK_LAYER{i}_ID={}|V9_STACK_LAYER{i}_NAME={}|V9_STACK_LAYER{i}_LAYERID={}|V9_STACK_LAYER{i}_USEDBYPRIMS=TRUE{extra}",
            guid(&l.name),
            l.name,
            l.id
        );
    }
    let mut cache: Vec<(String, u32, String)> = stack
        .iter()
        .map(|l| (l.name.clone(), l.id, l.extra.to_owned()))
        .collect();
    cache.push(("Multi-Layer".to_owned(), MULTI.1, String::new()));
    cache.push(("Keep-Out Layer".to_owned(), 0x0103_000D, String::new()));
    for n in 1..=16u32 {
        let (name, kind) = mech_role(n, layers);
        let enabled = if n >= 13 { "TRUE" } else { "FALSE" };
        cache.push((
            name,
            MECHANICAL + n,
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
    // The legacy chain of copper layers and mechanical pairs.
    let bottom = u32::from(BOTTOM.0);
    let last = 1 + u32::from(inner);
    for n in 1..=last {
        let name = match n {
            1 => "Top Layer".to_owned(),
            _ => format!("Mid-Layer {}", n - 1),
        };
        let next = if n == last { bottom } else { n + 1 };
        let _ = write!(
            s,
            "|LAYER{n}NAME={name}|LAYER{n}PREV={}|LAYER{n}NEXT={next}|LAYER{n}MECHENABLED=FALSE|LAYER{n}COPTHICK=1.4mil\
             |LAYER{n}DIELTYPE=0|LAYER{n}DIELCONST=4.800|LAYER{n}DIELHEIGHT=12.6mil|LAYER{n}DIELMATERIAL=FR-4",
            n - 1
        );
    }
    let _ = write!(
        s,
        "|LAYER32NAME=Bottom Layer|LAYER32PREV={last}|LAYER32NEXT=0|LAYER32MECHENABLED=FALSE|LAYER32COPTHICK=1.4mil\
         |MECHPAIR0L1=MECHANICAL13|MECHPAIR0L2=MECHANICAL14|MECHPAIR1L1=MECHANICAL15|MECHPAIR1L2=MECHANICAL16"
    );
    for n in 1..=16 {
        let _ = write!(
            s,
            "|LAYER{}NAME={}|LAYER{}MECHENABLED={}",
            56 + n,
            mech_role(n, layers).0,
            56 + n,
            if n >= 13 { "TRUE" } else { "FALSE" }
        );
    }
    s
}

/// The name and `MECHKIND` of mechanical layer `n`.
fn mech_role(n: u32, layers: Layers) -> (String, String) {
    let role = layers
        .roles
        .iter()
        .position(|r| r.map(u32::from) == Some(n));
    role.map_or_else(
        || (format!("Mechanical {n}"), String::new()),
        |i| (ROLES[i].3.to_owned(), format!("|MECHKIND={}", ROLES[i].2)),
    )
}

/// Record and zlib stream of an embedded 3D model.
type Model = (Vec<u8>, Arc<Vec<u8>>);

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
    texts: Vec<String>,
    models: Vec<Model>,
    diagnostics: Vec<Diagnostic>,
}

/// The name of the footprint `board` holds, as its first component gives it.
fn given_name(board: &Board) -> Option<&str> {
    let c = board.components.first()?;
    let name = if c.footprint.is_empty() {
        &c.designator
    } else {
        &c.footprint
    };
    (!name.is_empty()).then_some(name)
}

/// The name of the footprint `board` holds, which is number `index` of its library.
pub(crate) fn footprint_name(board: &Board, index: usize) -> String {
    given_name(board).map_or_else(|| format!("Footprint {}", index + 1), clean)
}

/// The names of a new library's items, in order, with a `~1` suffix for one that is the same as
/// an earlier one, since the library knows items by name. Each change is reported.
fn unique_names(
    mut wanted: Vec<String>,
    what: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<String> {
    let mut next: HashMap<&str, usize> = wanted.iter().map(|n| (n.as_str(), 0)).collect();
    if next.len() == wanted.len() {
        return wanted;
    }
    // A generated name belongs to exactly one base (before its final ~).
    // Skip original names and never try the same suffix twice for that base.
    let mut changes = Vec::new();
    for (index, original) in wanted.iter().enumerate() {
        let mut n = next[original.as_str()];
        while n > 0 {
            let name = format!("{original}~{n}");
            n += 1;
            if !next.contains_key(name.as_str()) {
                diagnostics.push(Diagnostic::warning(
                    "altium.lib.name-changed",
                    format!("{original}: another {what} of this name is written as {name}"),
                ));
                changes.push((index, name));
                break;
            }
        }
        next.insert(original, n.max(1));
    }
    for (index, name) in changes {
        wanted[index] = name;
    }
    wanted
}

/// Where the footprint `name` goes and what the library's lists call it. A name they cannot
/// hold, or have for another footprint (`listed`), is listed under its storage's name, which is
/// unique and spelled in Windows-1252.
fn place(name: &str, names: &mut StorageNames, listed: impl Fn(&str) -> bool) -> (String, String) {
    // Greek mu and the micro sign share byte B5. Check the spelling that the
    // list actually stores, while Parameters keeps the full Unicode name.
    let plain = if name.is_ascii() {
        name.to_owned()
    } else {
        let bytes: Vec<u8> = name
            .chars()
            .map(|c| windows_1252_byte(c).unwrap_or(b'_'))
            .collect();
        windows_1252(&bytes)
    };
    if fits(name) && !listed(&plain) {
        return (names.give(&plain), plain);
    }
    let mut storage = names.give(&plain);
    while listed(&storage) {
        storage = names.give(&plain);
    }
    (storage.clone(), storage)
}

/// Whether a text only shows the `designator` of its part, as itself or as the variable that
/// KiCad (`${REFERENCE}`, before version 6 `%R`) or Altium (`.Designator`) has for it.
fn is_designator(text: &str, designator: &str) -> bool {
    let text = text.trim();
    let variables = ["${REFERENCE}", "%R", ".Designator"];
    !text.is_empty() && text == designator.trim()
        || variables.iter().any(|v| v.eq_ignore_ascii_case(text))
}

/// Whether a hidden text is a field of the part, which KiCad draws as a text of the footprint.
fn is_field(text: &str, part: &Component) -> bool {
    text.trim().is_empty() || part.properties.values().any(|value| value == text)
}

/// The report of a library's name for an item that is not the one asked for.
fn name_changed(name: &str, changes: &[String]) -> Option<Diagnostic> {
    if changes.is_empty() {
        return None;
    }
    let text = format!("{name}: {}", changes.join("; "));
    Some(Diagnostic::warning("altium.lib.name-changed", text).about(name))
}

/// How far `p` is from the line between `a` and `b`.
fn distance_to_line(p: Point, a: Point, b: Point) -> f64 {
    let [ax, ay] = [a.x, a.y].map(|v| v as f64);
    let (x, y) = (b.x as f64 - ax, b.y as f64 - ay);
    let (u, v) = (p.x as f64 - ax, p.y as f64 - ay);
    let length = x * x + y * y;
    let along = if length > 0.0 {
        ((u * x + v * y) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (u - along * x).hypot(v - along * y)
}

/// The drawings of the board's edge that its outlines and openings are made of.
struct EdgeDrawings {
    /// The corners of the outlines and openings.
    rings: Vec<Vec<Point>>,
    /// Whether some drawings close nothing, so that each has to be looked at.
    open: bool,
}

impl EdgeDrawings {
    /// How far curves are from their chords, in nanometres.
    const CHORD: f64 = 1_000.0;

    fn of(board: &Board) -> Self {
        let edges = board.graphics.iter();
        let edges = edges.filter(|g| g.layer == Layer::BoardOutline);
        let edges: Vec<Shape> = edges.map(|g| g.shape.clone()).collect();
        let rings = board.outlines.iter().chain(&board.cutouts);
        let found = outline::assemble(&edges, outline::DEFAULT_TOLERANCE);
        Self {
            rings: rings.map(|ring| ring.flatten(Self::CHORD)).collect(),
            open: found.open_segments > 0,
        }
    }

    /// Whether `shape` is part of an outline or opening.
    fn describe(&self, shape: &Shape) -> bool {
        const NEAR: f64 = outline::DEFAULT_TOLERANCE as f64 + EdgeDrawings::CHORD;
        if self.rings.is_empty() || !self.open {
            return !self.rings.is_empty();
        }
        let points = match shape {
            Shape::Line { start, end } => vec![*start, *end],
            Shape::Polyline { points } => points.clone(),
            Shape::Arc {
                center,
                radius,
                start_angle,
                sweep,
            } => outline::arc_points(*center, *radius, *start_angle, *sweep, Self::CHORD),
            Shape::Bezier { points } => {
                outline::flatten_bezier(points, outline::bezier_steps(points, Self::CHORD))
            }
            // Closed ones are outlines or openings themselves.
            Shape::Circle { .. }
            | Shape::Ellipse { .. }
            | Shape::Rect { .. }
            | Shape::Polygon(_) => return true,
        };
        self.rings.iter().any(|ring| {
            let side = |p: Point| {
                let mut sides = ring.iter().zip(ring.iter().cycle().skip(1));
                sides.any(|(&a, &b)| distance_to_line(p, a, b) <= NEAR)
            };
            // A chord between two corners has its middle inside.
            let middles = points.windows(2).map(|ends| match ends {
                [a, b] => Point::new(a.x / 2 + b.x / 2, a.y / 2 + b.y / 2),
                _ => Point::ZERO,
            });
            points.iter().copied().chain(middles).all(side)
        })
    }
}

impl Parts {
    /// Writes the footprint `name`. `first_model` counts the library's models before it.
    fn new(
        board: &Board,
        name: &str,
        (storage, listed): (String, String),
        first_model: usize,
        layers: Layers,
    ) -> Self {
        let component = board.components.first();
        let mut fp = Footprint::new(board, name, layers);
        block(&mut fp.data, &pascal(&listed));
        for (i, pad) in board.pads.iter().enumerate() {
            fp.pad(pad, i);
        }
        fp.jumpers();
        let holes: Vec<Pad> = board.holes.iter().filter_map(Hole::bare_pad).collect();
        for (i, pad) in holes.iter().enumerate() {
            fp.pad(pad, board.pads.len() + i);
        }
        for cutout in &board.cutouts {
            fp.cutout(cutout);
        }
        // The edge that the outlines and the openings describe is drawn once.
        let edge = EdgeDrawings::of(board);
        for g in &board.graphics {
            if !(g.layer == Layer::BoardOutline && edge.describe(&g.shape)) {
                fp.graphic(g);
            }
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
                id: None,
            });
        }
        for z in &board.zones {
            fp.layer_kept(z.layer);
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
        for via in &board.vias {
            fp.via(via);
        }
        for t in plain_texts(board) {
            if t.text.visible {
                fp.text(t);
            } else if !component.is_some_and(|c| is_field(&t.text.text, c)) {
                fp.skip(loss::TEXT_HIDDEN);
            }
        }
        for (what, n) in [
            (loss::HOLES, board.holes.len() - holes.len()),
            (loss::NETS, nets.flatten().count()),
            (loss::COMPONENTS, board.components.len().saturating_sub(1)),
            (loss::OUTLINES, board.outlines.len()),
        ] {
            fp.lost.add(what, n);
        }
        if component.is_some_and(|c| {
            c.position != Point::ZERO
                || normalize_degrees(c.rotation) != 0.0
                || c.side == Side::Bottom
        }) {
            fp.skip(loss::PART_PLACED);
        }
        if let Some(part) = component {
            fp.part_models(part, first_model);
        }
        let height = component.and_then(|c| c.height).unwrap_or(0);
        let described = component.map_or("", |c| c.description());
        let description = clean(described);
        if description != described {
            fp.skip(loss::DESCRIPTION);
        }
        let kind = component.and_then(part_kind);
        if component.is_some_and(|c| !joins_all(c, &board.pads)) {
            fp.skip(loss::NET_TIES);
        }
        let mut diagnostics = fp.diagnostics();
        let mut changes = Vec::new();
        if given_name(board).is_some_and(|given| clean(given) != given) {
            changes.push(SEPARATORS_IN_NAME.to_owned());
        }
        if listed != name {
            changes.push(format!("the library lists this footprint as {listed}"));
        }
        diagnostics.extend(name_changed(name, &changes));
        let contents = contents_line(&listed, fp.pad_count as usize, height, &description);
        let mut parameters = vec![
            ("PATTERN".to_owned(), listed.clone()),
            ("HEIGHT".to_owned(), mil(height)),
            ("DESCRIPTION".to_owned(), description.clone()),
            ("ITEMGUID".to_owned(), String::new()),
            ("REVISIONGUID".to_owned(), String::new()),
        ];
        parameters.extend(kind.map(|(key, kind)| (key.to_owned(), kind.to_string())));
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
            texts: fp.texts,
            models: fp.models,
            diagnostics,
        }
    }

    /// The 3D models of `part` alone, for a footprint whose other records stay. Their bodies are about the drawing
    /// or the pads of `board`.
    fn of_models(
        board: &Board,
        part: &Component,
        name: &str,
        (storage, listed): (String, String),
        layers: Layers,
    ) -> Self {
        let mut fp = Footprint::new(board, name, layers);
        block(&mut fp.data, &pascal(&listed));
        fp.part_models(part, 0);
        Self {
            storage,
            listed,
            count: fp.count,
            diagnostics: fp.diagnostics(),
            data: fp.data,
            parameters: Vec::new(),
            contents: Vec::new(),
            texts: Vec::new(),
            models: fp.models,
        }
    }

    /// Puts the footprint's own streams into its storage.
    fn store(&mut self, cf: &mut Writer) {
        let storage = &self.storage;
        for (stream, data) in [
            ("Header", self.count.to_le_bytes().to_vec()),
            ("Data", std::mem::take(&mut self.data)),
            ("Parameters", std::mem::take(&mut self.parameters)),
            ("WideStrings", artwork::wide_strings(&self.texts)),
        ] {
            cf.add_stream(&format!("{storage}/{stream}"), data);
        }
    }
}

/// The kind of a component whose pads the copper joins. Others have none here.
fn part_kind(part: &Component) -> Option<(&'static str, i64)> {
    match (part.net_ties.is_empty(), part.exclude_from_bom) {
        (false, false) => Some(("COMPONENTKIND", NET_TIE)),
        (false, true) => Some(("COMPONENTKIND", NET_TIE_WITHOUT_BOM)),
        (true, true) => Some(("COMPONENTKINDVERSION2", WITHOUT_BOM)),
        (true, false) => None,
    }
}

/// Whether a net tie of `part` joins all `pads`, which is what Altium's do. One without a net tie is fine too.
fn joins_all(part: &Component, pads: &[Pad]) -> bool {
    let numbers = pads.iter().map(|p| p.number.as_str());
    let numbers: HashSet<&str> = numbers.filter(|n| !n.is_empty()).collect();
    match part.net_ties.as_slice() {
        [] => true,
        [group] => group.iter().map(String::as_str).collect::<HashSet<_>>() == numbers,
        _ => false,
    }
}

/// A footprint's line in the library's table of contents.
fn contents_line(listed: &str, pads: usize, height: Coord, description: &str) -> Vec<u8> {
    to_windows_1252(&format!(
        "Name={listed}|Pad Count={pads}|Height={}|Description={description}\r\n",
        mil(height).trim_end_matches("mil")
    ))
}

/// `FileHeader` stores each text length twice. Both counts exclude the Pascal length
/// byte, unlike the blocks that list footprint names in Library/Data.
/// The previous writer included one extra byte in both outer counts.
fn pcb_header(id: &[u8], extra: u32) -> Vec<u8> {
    let text = |out: &mut Vec<u8>, bytes: &[u8]| {
        put32(out, bytes.len() as u32 + extra);
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    };
    let mut header = Vec::new();
    text(&mut header, b"PCB 6.0 Binary Library File");
    header.extend_from_slice(&5.01f64.to_le_bytes());
    text(&mut header, id);
    header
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
/// // What Altium cannot hold is left out or approximated, and reported.
/// assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// [`Component::footprint`]: ecad_model::board::Component::footprint
pub fn pcblib(footprints: &[Board], options: &LibraryOptions) -> Written {
    let (file, diagnostics) = pcblib_file(footprints, options);
    Written {
        bytes: file.finish(),
        diagnostics,
    }
}

/// [`pcblib`] before the file is laid out.
fn pcblib_file(footprints: &[Board], options: &LibraryOptions) -> (Writer, Vec<Diagnostic>) {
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
    // Names that the lists can hold first: the others take one that is left.
    let mut places: Vec<Option<(String, String)>> = vec![None; wanted.len()];
    let mut in_lists: HashSet<String> = HashSet::new();
    for spelled in [true, false] {
        for (name, own) in wanted.iter().zip(&mut places) {
            if fits(name) == spelled {
                let given = place(name, &mut names, |n| in_lists.contains(n));
                in_lists.insert(given.1.clone());
                *own = Some(given);
            }
        }
    }
    let layers = Layers::of(footprints);
    let inner = footprints.iter().map(inner_layers).max().unwrap_or(0);
    for ((board, name), place) in footprints
        .iter()
        .zip(wanted)
        .zip(places.into_iter().flatten())
    {
        let mut parts = Parts::new(board, &name, place, models.len(), layers);
        parts.store(&mut cf);
        if parts.storage != parts.listed {
            section_keys.push((parts.listed.clone(), parts.storage));
        }
        listed.push(parts.listed);
        contents.extend(parts.contents);
        models.extend(parts.models);
        diagnostics.extend(parts.diagnostics);
    }

    let id = unique_id(&listed.join("/"));
    cf.add_stream("FileHeader", pcb_header(id.as_bytes(), 0));

    let mut data = Vec::new();
    let mut text = String::new();
    for (k, v) in library_props(&options.file_name) {
        let _ = write!(text, "|{k}={v}");
    }
    text.push_str(&layer_keys(layers, inner));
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
    (cf, diagnostics)
}
