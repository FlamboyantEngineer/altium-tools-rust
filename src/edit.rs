//! Changes boards in place, many items at once, through [`ecad_edit`] (feature `edit`).
//!
//! [`change_board`] turns the bytes of a `.PcbDoc` file into those of the changed board. Every
//! record that no change is about stays as it is, byte for byte, including what this crate does not read.
//! [`BoardFile`] does the same to a file on disk, as an [`ecad_edit::Target`]:
//!
//! ```no_run
//! use altium_tools::edit::BoardFile;
//! use ecad_edit::{Options, Target, run};
//!
//! let mut file = BoardFile::new("main.PcbDoc");
//! let read = file.read()?;
//! // Take as long as you like to plan on `read.board`.
//! let changes = Vec::new();
//! let report = run(&mut file, &read, changes, &Options::default(), |_, _| Vec::new());
//! # Ok::<(), altium_tools::edit::EditError>(())
//! ```
//!
//! [`change_fields`] sets values and other fields of many parts of a `.SchDoc` file in the same way.
//!
//! A tool that talks to a running Altium Designer implements the same trait. Planning, merging
//! and retrying stay as they are, and only the way in changes: with
//! [`Access::unsaved_changes`](ecad_edit::Access::unsaved_changes) and
//! [`undo`](ecad_edit::Access::undo) where the interface has them.

mod fields;
mod file;
mod motion;
mod records;
mod rules;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ecad_edit::{BoardIds, Change, ItemId, Snapshot};
use ecad_model::board::Board;
use ecad_model::geometry::{Point, Shape, normalize_degrees};
use ecad_model::layer::{Layer, LayerSpan};

pub use fields::{FieldChange, FieldConflict, FieldsChanged, change_fields};
pub use file::{BoardFile, change_fields_in_file};

use crate::Error;
use crate::compound::Compound;
use crate::pcb::Places;
use crate::props::{Props, records as properties};
use crate::write::{arc_record, iu, mil, track_record};
use motion::Motion;
use records::{Kind, set_property, split, split_properties, without};

/// Why a board was not changed.
#[derive(Debug)]
pub enum EditError {
    /// The board cannot be read.
    Read(Error),
    /// The file cannot be read or written.
    Io(std::io::Error),
    /// A part of the file is damaged, so that it cannot be written again without loss; holds which.
    Damaged(String),
    /// The change cannot be made in a file; holds the reason.
    Unsupported(String),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
            Self::Damaged(what) => write!(f, "{what} of the board is damaged"),
            Self::Unsupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for EditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Damaged(_) | Self::Unsupported(_) => None,
        }
    }
}

fn unsupported(why: impl Into<String>) -> EditError {
    EditError::Unsupported(why.into())
}

/// A changed board.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Changed {
    /// The bytes of the file.
    pub bytes: Vec<u8>,
    /// The ids of the new tracks and vias, in the order of the changes that add them.
    pub added: Vec<ItemId>,
    /// What to do or to know when the file is opened in Altium Designer.
    pub notes: Vec<String>,
}

/// Reads a board for changing it: with ids of what can be changed, and with its rules.
///
/// Ids of parts are Altium's own. Those of tracks and vias are places in the file, so they hold for these
/// bytes only; [`ecad_edit::merge()`] finds the items again. What is locked or belongs to a part or a
/// polygon has none.
///
/// # Errors
/// As [`read_pcbdoc`](crate::read_pcbdoc).
pub fn read_board(file_name: &str, bytes: &[u8]) -> Result<Snapshot, Error> {
    read(file_name, bytes).map(|(snapshot, _)| snapshot)
}

fn read(file_name: &str, bytes: &[u8]) -> Result<(Snapshot, Places), Error> {
    // Two readings of a board that prints the time have to be the same: the field stays as it is written.
    let time = crate::DocumentTime {
        date: String::new(),
        time: String::new(),
    };
    let params = crate::parameters::Parameters::new(&BTreeMap::new(), &time);
    let (design, mut places) = crate::pcb::read_with_places(file_name, bytes, &params, None)?;
    let cf = Compound::open(bytes).map_err(Error::NotCompound)?;
    let data = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    // These hold absolute places too and are not moved with their part.
    for name in ["Polygons6", "Dimensions6", "Coordinates6"] {
        for p in properties(&data(name)) {
            let owner = p.int("COMPONENT").and_then(|i| usize::try_from(i).ok());
            if let Some(id) = owner.and_then(|i| places.components.get_mut(i)) {
                *id = None;
            }
        }
    }
    // Two parts with one id cannot be told apart.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for id in places.components.iter().flatten() {
        *seen.entry(id.clone()).or_default() += 1;
    }
    for id in &mut places.components {
        id.take_if(|id| seen[id.as_str()] > 1);
    }
    let ids = BoardIds {
        components: places.components.clone(),
        tracks: places.tracks.clone(),
        vias: places.vias.clone(),
        via_parts: places.via_parts.clone(),
        stable: false,
    };
    let board = design.board.unwrap_or_default();
    let (rules, _) = rules::read(&data("Rules6"), &classes(&board));
    Ok((Snapshot::new(board, ids, rules), places))
}

/// The net classes that rules can be for.
fn classes(board: &Board) -> BTreeSet<&str> {
    board
        .nets
        .iter()
        .filter_map(|n| n.class.as_deref())
        .collect()
}

/// Looks whether all copper of a board can be read. New copper would short what is missing.
fn unbroken(bytes: &[u8]) -> Result<(), EditError> {
    let cf = Compound::open(bytes).map_err(|e| EditError::Read(Error::NotCompound(e)))?;
    let data = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    for name in ["Nets6", "Components6"] {
        split_properties(&data(name)).ok_or_else(|| damaged(name))?;
    }
    for name in [
        "Arcs6",
        "Pads6",
        "Vias6",
        "Tracks6",
        "Fills6",
        "Regions6",
        "ShapeBasedRegions6",
    ] {
        split(&data(name)).ok_or_else(|| damaged(name))?;
    }
    Ok(())
}

/// Altium's coordinates end at about 5.4 m.
fn in_range(places: impl IntoIterator<Item = Point>) -> Result<(), EditError> {
    let limit = (f64::from(i32::MAX) * 2.54) as i64;
    let far = |p: Point| p.x.abs() > limit || p.y.abs() > limit;
    if places.into_iter().any(far) {
        return Err(unsupported("a place is more than 5.4 m from the origin"));
    }
    Ok(())
}

/// The places on a planned board that have to be written: those of the moved parts and of copper.
fn places_in(planned: &Board, moved: &BTreeSet<usize>, origin: Point) -> Vec<Point> {
    let own = |part: Option<usize>| part.is_some_and(|part| moved.contains(&part));
    let mut out: Vec<Point> = moved
        .iter()
        .map(|&part| planned.components[part].position)
        .collect();
    let corners = |b: ecad_model::geometry::BBox| [b.min, b.max];
    // Tracks of nobody are here for the new ones among them.
    let tracks = planned.tracks.iter();
    let tracks = tracks.filter(|t| t.component.is_none() || own(t.component));
    out.extend(tracks.flat_map(|t| corners(t.shape.bbox())));
    out.extend(planned.vias.iter().map(|v| v.position));
    let pads = planned.pads.iter().filter(|p| own(p.component));
    out.extend(pads.map(|p| p.position));
    let graphics = planned.graphics.iter().filter(|g| own(g.component));
    out.extend(graphics.flat_map(|g| corners(g.shape.bbox())));
    let texts = planned.texts.iter().filter(|t| own(t.component));
    out.extend(texts.map(|t| t.text.position));
    let zones = planned.zones.iter().filter(|z| own(z.component));
    out.extend(zones.flat_map(|z| corners(z.outline.bbox())));
    out.into_iter().map(|p| p + origin).collect()
}

/// The streams with the primitives that a part can own, and whether their areas have arcs.
const PRIMITIVES: [(&str, bool); 10] = [
    ("Arcs6", false),
    ("Pads6", false),
    ("Vias6", false),
    ("Tracks6", false),
    ("Texts6", false),
    ("Fills6", false),
    ("Regions6", false),
    ("ShapeBasedRegions6", true),
    ("ComponentBodies6", false),
    ("ShapeBasedComponentBodies6", true),
];

/// Makes `changes` in the board of a `.PcbDoc` file. Their ids are those of [`read_board`] for the same bytes.
///
/// Nothing checks here whether new copper fits: use [`ecad_edit::merge()`] or [`ecad_edit::run`].
///
/// # Errors
/// When the file is damaged or a change cannot be made. All changes are made, or none.
pub fn change_board(
    file_name: &str,
    bytes: &[u8],
    changes: &[Change],
) -> Result<Changed, EditError> {
    let (snapshot, places) = read(file_name, bytes).map_err(EditError::Read)?;
    unbroken(bytes)?;
    let planned = snapshot.with(changes);
    let planned = planned.map_err(|e| unsupported(e.to_string()))?.board;
    let cf = Compound::open(bytes).map_err(|e| EditError::Read(Error::NotCompound(e)))?;
    let mut edit = Edit {
        cf: &cf,
        streams: BTreeMap::new(),
    };

    // Moves come first: they need the records at the places they were read from.
    let mut moves = BTreeMap::new();
    for change in changes {
        if let Change::MoveComponent {
            id,
            position,
            rotation,
        } = change
        {
            let index = places
                .components
                .iter()
                .position(|c| c.as_ref() == Some(id));
            let index = index.ok_or_else(|| unsupported(format!("there is no part {id}")))?;
            moves.insert(index, (*position + places.origin, *rotation));
        }
    }
    if !changes.is_empty() {
        let moved = moves.keys().copied().collect();
        in_range(places_in(&planned, &moved, places.origin))?;
    }
    if !moves.is_empty() {
        edit.move_parts(&moves)?;
    }

    let mut gone: BTreeMap<Kind, BTreeSet<usize>> = BTreeMap::new();
    for change in changes {
        if let Change::RemoveTrack { id } | Change::RemoveVia { id } = change {
            let place = id
                .split_once(':')
                .and_then(|(kind, index)| Some((Kind::of_id(kind)?, index.parse::<usize>().ok()?)));
            let (kind, index) =
                place.ok_or_else(|| unsupported(format!("{id} is not a place in the file")))?;
            gone.entry(kind).or_default().insert(index);
        }
    }
    for (kind, gone) in &gone {
        edit.remove(*kind, gone)?;
    }

    let nets: HashMap<String, u16> = {
        let names = properties(&edit.get("Nets6")).into_iter().enumerate().rev();
        let names = names.map(|(i, p)| (p.str("NAME").to_owned(), u16::try_from(i)));
        names.filter_map(|(n, i)| Some((n, i.ok()?))).collect()
    };
    let byte_of = |layer: Layer| {
        let found = places.copper.iter().find(|(_, l)| **l == layer);
        let byte = found
            .map(|(byte, _)| *byte)
            .filter(|b| (1..=32).contains(b));
        byte.ok_or_else(|| unsupported(format!("{} is no signal layer", layer.key())))
    };
    let net_of = |net: &Option<String>| match net {
        None => Ok(0xFFFF),
        Some(name) => nets
            .get(name)
            .copied()
            .ok_or_else(|| unsupported(format!("the board has no net {name}"))),
    };
    let spans: Vec<LayerSpan> = snapshot.board.vias.iter().map(|v| v.span).collect();
    let mut added = Vec::new();
    let mut new: BTreeMap<Kind, Vec<Vec<u8>>> = BTreeMap::new();
    let mut counts: BTreeMap<Kind, usize> = BTreeMap::new();
    for change in changes {
        let (kind, record) = match change {
            Change::AddTrack {
                layer,
                width,
                shape,
                net,
            } => copper(byte_of(*layer)?, *width, shape, net_of(net)?, places.origin)?,
            Change::AddVia {
                position,
                diameter,
                drill,
                span,
                net,
            } => {
                if *span != LayerSpan::THROUGH && !spans.contains(span) {
                    return Err(unsupported(
                        "the board has no via between these layers, so Altium may not know the pair",
                    ));
                }
                let layers = [byte_of(span.from)?, byte_of(span.to)?];
                let place = *position + places.origin;
                let record = via(place, *diameter, *drill, layers, net_of(net)?);
                (Kind::Via, record)
            }
            _ => continue,
        };
        let count = match counts.entry(kind) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let data = edit.get(kind.stream());
                let there = split(&data).ok_or_else(|| damaged(kind.stream()))?;
                e.insert(there.len())
            }
        };
        added.push(format!("{}:{count}", kind.id()));
        *count += 1;
        new.entry(kind).or_default().push(record);
    }
    for (kind, mut records) in new {
        // Every version of Altium added fields at the end. New records have those that the file's own have.
        let data = edit.cf.stream(&format!("/{}/Data", kind.stream()));
        let there = data.as_deref().and_then(split).unwrap_or_default();
        if let Some(length) = there.iter().map(|r| r.main.len()).max() {
            for record in &mut records {
                record.truncate(length.max(kind.shortest()));
            }
        }
        edit.append(kind.stream(), &records);
    }

    let mut notes = Vec::new();
    if !changes.is_empty() {
        let pours = snapshot.board.zones.iter().any(|z| z.keepout.is_none());
        if pours {
            notes.push("Polygon pours are as before: repour them in Altium Designer.".to_owned());
        }
    }
    let (_, unread) = rules::read(&edit.get("Rules6"), &classes(&snapshot.board));
    if !unread.is_empty() && !changes.is_empty() {
        notes.push(format!(
            "These design rules were not looked at: {}. Run Altium's rule check.",
            unread.join(", ")
        ));
    }
    let bytes = edit.finish()?;
    Ok(Changed {
        bytes,
        added,
        notes,
    })
}

fn damaged(what: &str) -> EditError {
    EditError::Damaged(what.to_owned())
}

/// The record of a track or an arc.
fn copper(
    layer: u8,
    width: i64,
    shape: &Shape,
    net: u16,
    origin: Point,
) -> Result<(Kind, Vec<u8>), EditError> {
    // Middle layers count on from the top; the bottom has a number of its own.
    let id = match layer {
        32 => 0x0100_FFFF,
        n => 0x0100_0000 + u32::from(n),
    };
    let (kind, mut record) = match *shape {
        Shape::Line { start, end } => (
            Kind::Track,
            track_record(layer, id, None, start + origin, end + origin, width),
        ),
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            // Altium's arcs run counterclockwise.
            let (from, to) = if sweep >= 0.0 {
                (start_angle, start_angle + sweep)
            } else {
                (start_angle + sweep, start_angle)
            };
            let angles = [from, to].map(normalize_degrees);
            if angles[0].to_bits() == angles[1].to_bits() {
                return Err(unsupported("Altium would take this arc for a full circle"));
            }
            let record = arc_record(layer, id, None, center + origin, radius, angles, width);
            (Kind::Arc, record)
        }
        _ => return Err(unsupported("a track is a line or an arc")),
    };
    record[records::NET..records::NET + 2].copy_from_slice(&net.to_le_bytes());
    Ok((kind, record))
}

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

fn via(at: Point, diameter: i64, drill: i64, layers: [u8; 2], net: u16) -> Vec<u8> {
    let mut out = crate::write::hex(VIA);
    out[records::NET..records::NET + 2].copy_from_slice(&net.to_le_bytes());
    for (i, value) in [at.x, at.y, diameter, drill].into_iter().enumerate() {
        let place = records::PLACE + 4 * i;
        out[place..place + 4].copy_from_slice(&iu(value).to_le_bytes());
    }
    out[29..31].copy_from_slice(&layers);
    for _ in 0..32 {
        out.extend_from_slice(&iu(diameter).to_le_bytes());
    }
    out.extend(crate::write::hex(VIA_TAIL));
    out
}

/// The streams of a board that changed.
struct Edit<'a> {
    cf: &'a Compound<'a>,
    /// By the name of their storage: the data, and how many records there are more or less.
    streams: BTreeMap<String, (Vec<u8>, i64)>,
}

impl Edit<'_> {
    fn get(&self, name: &str) -> Vec<u8> {
        match self.streams.get(name) {
            Some((data, _)) => data.clone(),
            None => self.cf.stream(&format!("/{name}/Data")).unwrap_or_default(),
        }
    }

    fn set(&mut self, name: &str, data: Vec<u8>, more: i64) {
        let entry = self.streams.entry(name.to_owned()).or_default();
        *entry = (data, entry.1 + more);
    }

    fn append(&mut self, name: &str, records: &[Vec<u8>]) {
        let mut data = self.get(name);
        let kind = Kind::of_stream(name);
        for record in records {
            data.push(kind.map_or(0, Kind::byte));
            data.extend_from_slice(&(record.len() as u32).to_le_bytes());
            data.extend_from_slice(record);
        }
        self.set(name, data, records.len() as i64);
    }

    /// Moves parts, by index, to a place in the file's coordinates and an angle.
    fn move_parts(&mut self, moves: &BTreeMap<usize, (Point, f64)>) -> Result<(), EditError> {
        let mut motions = HashMap::new();
        let mut out = Vec::new();
        let data = self.get("Components6");
        let records = split_properties(&data).ok_or_else(|| damaged("Components6"))?;
        for (index, (kind, record)) in records.into_iter().enumerate() {
            let mut record = record.to_vec();
            if let Some((to, rotation)) = moves.get(&index) {
                let p = Props::parse(&record);
                let old = p.float("ROTATION").unwrap_or(0.0);
                let from = Point::new(p.length("X").unwrap_or(0), p.length("Y").unwrap_or(0));
                let bottom = p.str("LAYER").trim().eq_ignore_ascii_case("BOTTOM");
                motions.insert(index, Motion::new(from, *to, rotation - old, bottom));
                record = set_property(&record, "X", &mil(to.x));
                record = set_property(&record, "Y", &mil(to.y));
                let angle = records::exponent(normalize_degrees(*rotation));
                record = set_property(&record, "ROTATION", &angle);
            }
            let length = u32::try_from(record.len()).unwrap_or(u32::MAX);
            if length > 0x00FF_FFFF {
                return Err(damaged("Components6"));
            }
            out.extend_from_slice(&(length | kind << 24).to_le_bytes());
            out.extend_from_slice(&record);
        }
        self.set("Components6", out, 0);
        for (name, arcs) in PRIMITIVES {
            let data = self.get(name);
            if data.is_empty() {
                continue;
            }
            let moved = motion::move_primitives(&data, arcs, &motions);
            self.set(name, moved.ok_or_else(|| damaged(name))?, 0);
        }
        Ok(())
    }

    /// Removes records, and what other streams say about them.
    fn remove(&mut self, kind: Kind, gone: &BTreeSet<usize>) -> Result<(), EditError> {
        let name = kind.stream();
        let data = self.get(name);
        let ranges = split(&data).ok_or_else(|| damaged(name))?;
        self.set(name, without(&data, &ranges, gone), -(gone.len() as i64));
        // These name a record by its type and number.
        for storage in self.cf.root_storages() {
            let data = self.get(&storage);
            if !data.windows(15).any(|w| w == b"PRIMITIVEINDEX=") {
                continue;
            }
            let (data, more) = records::renumber(&storage, &data, kind, gone).ok_or_else(|| {
                unsupported(format!("{storage} holds more about an item to delete"))
            })?;
            self.set(&storage, data, more);
        }
        Ok(())
    }

    /// The file with the changed streams.
    fn finish(self) -> Result<Vec<u8>, EditError> {
        let mut writer = self
            .cf
            .to_writer()
            .ok_or_else(|| damaged("the container"))?;
        for (name, (data, more)) in self.streams {
            if more != 0 {
                let path = format!("{name}/Header");
                let old = self.cf.stream(&format!("/{path}")).unwrap_or_default();
                let old = old.first_chunk::<4>().map_or(0, |b| u32::from_le_bytes(*b));
                let count = u32::try_from(i64::from(old) + more).map_err(|_| damaged(&path))?;
                writer.set_stream(&path, count.to_le_bytes().to_vec());
            }
            if self.cf.stream(&format!("/{name}/Data")).as_ref() != Some(&data) {
                writer.set_stream(&format!("{name}/Data"), data);
            }
        }
        Ok(writer.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AT-ED-2.1: a via of Altium Designer with the same values has the same bytes.
    #[test]
    fn a_new_via_is_the_record_that_altium_writes() {
        let bytes = include_bytes!("../tests/samples/simple.PcbDoc");
        let cf = Compound::open(bytes).unwrap();
        let data = cf.stream("/Vias6/Data").unwrap();
        for record in split(&data).unwrap() {
            let theirs = &data[record.main];
            let int = |at: usize| i32::from_le_bytes(*theirs[at..].first_chunk().unwrap());
            let [x, y, diameter, drill] =
                [13, 17, 21, 25].map(|at| (f64::from(int(at)) * 2.54).round() as i64);
            let net = u16::from_le_bytes([theirs[3], theirs[4]]);
            let ours = via(
                Point::new(x, y),
                diameter,
                drill,
                [theirs[29], theirs[30]],
                net,
            );
            assert_eq!(ours, theirs);
        }
    }
}
