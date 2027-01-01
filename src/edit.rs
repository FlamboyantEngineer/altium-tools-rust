//! Changes boards in place, many items at once, through [`ecad_edit`] (feature `edit`).
//!
//! [`change_board`] turns the bytes of a `.PcbDoc` file into those of the changed board. Every
//! record that no change is about stays as it is, byte for byte, including what this crate does not read.
//! [`BoardBytes`] and, for a file on disk, [`BoardFile`] do the same as an [`ecad_edit::Target`]:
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
//! [`change_stackup`] gives a board another layer stack, and [`BoardFile::change_stackup`] does it on disk.
//!
//! [`change_fields`] sets values and other fields of many parts of a `.SchDoc` file in the same way.
//!
//! [`change_simulation`] changes the simulation models of the parts and the probes of a sheet.
//!
//! A tool that talks to a running Altium Designer implements the same trait. Planning, merging
//! and retrying stay as they are, and only the way in changes: with
//! [`Access::unsaved_changes`](ecad_edit::Access::unsaved_changes) and
//! [`undo`](ecad_edit::Access::undo) where the interface has them.

#[cfg(not(target_family = "wasm"))]
mod disk;
mod fields;
mod guids;
mod memory;
mod motion;
mod plan;
mod records;
mod simulation;
mod stack;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use ecad_edit::{BoardIds, Change, ItemId, Snapshot};
use ecad_model::Diagnostic;
use ecad_model::board::Board;
use ecad_model::geometry::{Point, Shape, normalize_degrees};

#[cfg(not(target_family = "wasm"))]
pub use disk::{BoardFile, change_fields_in_file, change_simulation_in_file};
#[cfg(not(target_family = "wasm"))]
pub use ecad_edit::file::{Keep, backup_of};
pub use fields::{FieldChange, FieldConflict, FieldsChanged, change_fields};
pub use memory::BoardBytes;
pub use simulation::{
    PartModel, SheetSimulation, SimulatedPart, SimulationChange, SimulationChanged,
    SimulationConflict, change_simulation, read_simulation,
};
pub use stack::{STACKUP, StackupChanged, change_stackup, stackup_support};

use crate::Error;
use crate::compound::Compound;
use crate::pcb::{Places, rules};
use crate::props::{Props, records as properties};
use crate::write::{VIA_FINISH_END, arc_record, has_finish, mil, track_record};
use motion::Motion;
use records::{Kind, set_property, split, split_properties, without};

/// Why a board or a sheet was not changed.
#[derive(Debug)]
#[non_exhaustive]
pub enum EditError {
    /// It cannot be read.
    Read(Error),
    /// A file cannot be read or written.
    Io {
        /// The file that was to be read or changed.
        path: PathBuf,
        /// Why.
        error: std::io::Error,
    },
    /// A part of the file is damaged, so that it cannot be written again without loss; holds which.
    Damaged(String),
    /// The change cannot be made in a file; holds the reason.
    Unsupported(String),
    /// This file is no longer what the change was made from: read it again.
    Changed(PathBuf),
    /// This file may not be written.
    ReadOnly(PathBuf),
    /// Another edit of the file is at work, or one was interrupted.
    Busy {
        /// The folder that says so. After an interrupted edit it can be deleted.
        staging: PathBuf,
    },
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => e.fmt(f),
            Self::Io { path, error } => {
                write!(f, "cannot read or write {}: {error}", path.display())
            }
            Self::Damaged(what) => write!(f, "{what} is damaged"),
            Self::Unsupported(why) => f.write_str(why),
            Self::Changed(path) => {
                write!(f, "{} changed meanwhile: read it again", path.display())
            }
            Self::ReadOnly(path) => write!(f, "{} is read-only", path.display()),
            Self::Busy { staging } => write!(
                f,
                "{} exists: another edit is at work, or one was interrupted. In that case delete it; the file and its \
                 backups are beside it",
                staging.display()
            ),
        }
    }
}

impl std::error::Error for EditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(e) => Some(e),
            Self::Io { error, .. } => Some(error),
            Self::Damaged(_)
            | Self::Unsupported(_)
            | Self::Changed(_)
            | Self::ReadOnly(_)
            | Self::Busy { .. } => None,
        }
    }
}

fn unsupported(why: impl Into<String>) -> EditError {
    EditError::Unsupported(why.into())
}

/// A changed board.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Changed {
    /// The bytes of the file.
    pub bytes: Vec<u8>,
    /// The ids of the new tracks and vias, in the order of the changes that add them.
    pub added: Vec<ItemId>,
    /// What to do or to know when the file is opened in Altium Designer.
    pub diagnostics: Vec<Diagnostic>,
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
    let cf = crate::open_compound(bytes)?;
    read(file_name, &cf).map(|(snapshot, _)| snapshot)
}

fn read(file_name: &str, cf: &Compound<'_>) -> Result<(Snapshot, Places), Error> {
    // Two readings of a board that prints the time have to be the same: the field stays as it is written.
    let time = crate::DocumentTime {
        date: String::new(),
        time: String::new(),
    };
    let params = crate::parameters::Parameters::new(&BTreeMap::new(), &time);
    let (design, mut places) = crate::pcb::read_with_places(file_name, cf, Some(&params), None)?;
    let data = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    // These hold absolute places too and are not moved with their part.
    let mut anchored = BTreeSet::new();
    let mut by_stream = BTreeMap::<_, BTreeSet<_>>::new();
    for name in ["Polygons6", "Dimensions6", "Coordinates6"] {
        let data = data(name);
        let rows = if name == "Polygons6" {
            properties(&data)
        } else {
            // The editor validates these blocks again before updating their indices.
            let Some(markers) = records::markers(&data) else {
                // Missing ownership information makes moving parts unsafe.
                places.components.fill(None);
                continue;
            };
            markers
                .into_iter()
                .map(|(_, row)| Props::parse(row))
                .collect()
        };
        for p in rows {
            let owner = p.int("COMPONENT").and_then(|i| usize::try_from(i).ok());
            if let Some(id) = owner.and_then(|i| places.components.get_mut(i)) {
                *id = None;
            }
            if name != "Polygons6" {
                let Some(refs) = records::anchors(&p) else {
                    places.components.fill(None);
                    continue;
                };
                for (_, stream, index) in refs {
                    by_stream.entry(stream).or_default().insert(index);
                    if let Some(kind) = Kind::of_stream(stream) {
                        anchored.insert(format!("{}:{index}", kind.id()));
                    }
                }
            }
        }
    }
    // A dimension may belong to the board but point at a pad or a line of a component.
    // Moving that component would leave the dimension's absolute points behind.
    for (stream, indices) in by_stream {
        let data = data(stream);
        let Some(records) = split(&data) else {
            places.components.fill(None);
            break;
        };
        for index in indices {
            let Some(record) = records.get(index) else {
                continue;
            };
            let owner = data[record.main.clone()]
                .get(records::COMPONENT..)
                .and_then(<[u8]>::first_chunk::<2>);
            if let Some(owner) = owner
                && let Some(id) = places
                    .components
                    .get_mut(usize::from(u16::from_le_bytes(*owner)))
            {
                *id = None;
            }
        }
    }
    if !anchored.is_empty() {
        for id in places.tracks.iter_mut().chain(&mut places.vias) {
            id.take_if(|value| anchored.contains(value));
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
        stable: false,
    };
    let board = design.board.unwrap_or_default();
    let (rules, _) = rules::read(&data("Rules6"), &rules::classes(&board));
    Ok((Snapshot::new(board, ids, rules), places))
}

/// Looks whether all copper of a board can be read. New copper would short what is missing.
fn unbroken(cf: &Compound<'_>) -> Result<(), EditError> {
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
        let records = split(&data(name)).ok_or_else(|| damaged(name))?;
        // Losing a complete final record leaves every remaining length valid. Adding
        // copper would miss that object and carry the stale count into the edited board.
        let header = cf.stream(&format!("/{name}/Header"));
        let count = u32::try_from(records.len()).map_err(|_| damaged(name))?;
        if header.map_or(count != 0, |bytes| bytes != count.to_le_bytes()) {
            return Err(damaged(name));
        }
        // A length prefix can fit even when the geometry was cut. A foreign kind
        // would also shift the record indices the editor uses to remove copper.
        if let Some(kind) = Kind::of_stream(name)
            && records
                .iter()
                .any(|r| r.kind != kind.byte() || r.main.len() < kind.shortest())
        {
            return Err(damaged(name));
        }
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

/// The places on a planned board that have to be written for a moved part.
fn part_places(planned: &Board, part: usize) -> Vec<Point> {
    let own = |of: Option<usize>| of == Some(part);
    let corners = |b: ecad_model::geometry::BBox| [b.min, b.max];
    let mut out: Vec<Point> = vec![planned.components[part].position];
    let tracks = planned.tracks.iter().filter(|t| own(t.component));
    out.extend(tracks.flat_map(|t| corners(t.shape.bbox())));
    let pads = planned.pads.iter().filter(|p| own(p.component));
    out.extend(pads.map(|p| p.position));
    let graphics = planned.graphics.iter().filter(|g| own(g.component));
    out.extend(graphics.flat_map(|g| corners(g.shape.bbox())));
    let texts = planned.texts.iter().filter(|t| own(t.component));
    out.extend(texts.map(|t| t.text.position));
    let zones = planned.zones.iter().filter(|z| own(z.component));
    out.extend(zones.flat_map(|z| corners(z.outline.bbox())));
    out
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
/// When the file is damaged or a change cannot be made; the error names the parts and places of those
/// that cannot. All changes are made, or none. The result is read back, and has to be the board that was planned.
pub fn change_board(
    file_name: &str,
    bytes: &[u8],
    changes: &[Change],
) -> Result<Changed, EditError> {
    let board = BoardBytes::new(file_name, bytes.to_vec())?;
    board.with(changes).map(|(_, changed)| changed)
}

fn open(bytes: &[u8]) -> Result<Compound<'_>, EditError> {
    crate::open_compound(bytes).map_err(EditError::Read)
}

/// Tells which of `changes` the board in `cf` cannot take, and why, by their places in the list.
fn refused(
    cf: &Compound<'_>,
    snapshot: &Snapshot,
    places: &Places,
    changes: &[Change],
) -> Result<plan::Refused, EditError> {
    let planned = planned(snapshot, changes)?;
    let planner = plan::Planner::new(cf, snapshot, places, changes);
    let records = planner.records(changes, &planned.board);
    Ok(records.err().unwrap_or_default())
}

fn planned(snapshot: &Snapshot, changes: &[Change]) -> Result<Snapshot, EditError> {
    let planned = snapshot.with(changes);
    planned.map_err(|e| unsupported(e.to_string()))
}

/// [`change_board`] for a board that is read already. Gives the planned board too.
fn change(
    cf: &Compound<'_>,
    snapshot: &Snapshot,
    places: &Places,
    changes: &[Change],
) -> Result<(Changed, Snapshot), EditError> {
    let planned = planned(snapshot, changes)?;
    let planner = plan::Planner::new(cf, snapshot, places, changes);
    let records = planner.records(changes, &planned.board);
    let records = records.map_err(|refused| plan::refusal(&refused))?;
    let mut edit = Edit {
        cf,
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
            moves.insert(planner.part(id)?, (*position + places.origin, *rotation));
        }
    }
    if !moves.is_empty() {
        edit.move_parts(&moves)?;
    }

    let mut gone: BTreeMap<Kind, BTreeSet<usize>> = BTreeMap::new();
    for change in changes {
        if let Change::RemoveTrack { id } | Change::RemoveVia { id } = change {
            let (kind, index) = plan::place_of(id)?;
            gone.entry(kind).or_default().insert(index);
        }
    }
    for (kind, gone) in &gone {
        edit.remove(*kind, gone)?;
    }

    let mut added = Vec::new();
    let mut new: BTreeMap<Kind, Vec<Vec<u8>>> = BTreeMap::new();
    let mut counts: BTreeMap<Kind, usize> = BTreeMap::new();
    for (kind, record) in records {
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
    guids::update(&mut edit, &gone, &new)?;
    for (kind, mut records) in new {
        // Every version of Altium added fields at the end. New records have those that the file's own have.
        let data = edit.cf.stream(&format!("/{}/Data", kind.stream()));
        let there = data.as_deref().and_then(split).unwrap_or_default();
        if let Some(length) = there.iter().map(|r| r.main.len()).max() {
            for record in &mut records {
                let needed = if kind == Kind::Via && has_finish(record) {
                    VIA_FINISH_END
                } else {
                    kind.shortest()
                };
                record.truncate(length.max(needed));
            }
        }
        edit.append(kind.stream(), &records);
    }

    let mut diagnostics = Vec::new();
    diagnostics.extend(edit.protect_vias(changes, &added)?);
    if !changes.is_empty() {
        let pours = snapshot.board.zones.iter().any(|z| z.keepout.is_none());
        if pours {
            diagnostics.push(Diagnostic::warning(
                "altium.pcb.pours-not-filled",
                "Polygon pours are as before: repour them in Altium Designer.",
            ));
        }
    }
    let (_, unread) = rules::read(&edit.get("Rules6"), &rules::classes(&snapshot.board));
    if !unread.is_empty() && !changes.is_empty() {
        let text = format!(
            "These design rules were not looked at: {}. Run Altium's rule check.",
            unread.join(", ")
        );
        let note = Diagnostic::warning("altium.pcb.rule-not-read", text);
        diagnostics.push(unread.into_iter().fold(note, Diagnostic::about));
    }
    let bytes = edit.finish()?;
    let changed = Changed {
        bytes,
        added,
        diagnostics,
    };
    Ok((changed, planned))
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
            if storage.eq_ignore_ascii_case(guids::STORAGE) {
                continue;
            }
            let data = self.get(storage);
            if storage.eq_ignore_ascii_case("Dimensions6")
                || storage.eq_ignore_ascii_case("Coordinates6")
            {
                if data.is_empty() {
                    continue;
                }
                let data = records::renumber_markers(&data, kind, ranges.len(), gone)
                    .ok_or_else(|| damaged(storage))?;
                self.set(storage, data, 0);
                continue;
            }
            if !records::names_primitives(&data) {
                continue;
            }
            let (data, more) = records::renumber(storage, &data, kind, gone).ok_or_else(|| {
                unsupported(format!("{storage} holds more about an item to delete"))
            })?;
            self.set(storage, data, more);
        }
        Ok(())
    }

    /// Says of the new vias in `changes`, whose ids are in `added`, what closes their holes. The file lists each kind of
    /// work in full, and only one that it has can be named. A warning tells of the vias with another.
    fn protect_vias(
        &mut self,
        changes: &[Change],
        added: &[ItemId],
    ) -> Result<Option<Diagnostic>, EditError> {
        const LINKS: &str = "ViaStructures";
        let kinds = crate::pcb::via_protections(&self.get("ViaStructureManager"));
        let (mut links, mut missing) = (Vec::new(), Vec::new());
        let copper = |c: &&Change| matches!(c, Change::AddTrack { .. } | Change::AddVia { .. });
        for (change, id) in changes.iter().filter(copper).zip(added) {
            let Change::AddVia {
                finish: Some(finish),
                ..
            } = change
            else {
                continue;
            };
            if finish.protection.is_none() {
                continue;
            }
            let kind = kinds.iter().position(|k| *k == Some(finish.protection));
            match kind {
                Some(kind) => links.push((plan::place_of(id)?.1, kind)),
                None => missing.push(id.clone()),
            }
        }
        if !links.is_empty() {
            let mut data = self.get(LINKS);
            for (via, kind) in &links {
                let link = format!("|PRIMITIVEINDEX={via}|VIASTRUCTUREINDEX={kind}\0");
                data.extend_from_slice(&(link.len() as u32).to_le_bytes());
                data.extend_from_slice(link.as_bytes());
            }
            self.set(LINKS, data, links.len() as i64);
        }
        Ok((!missing.is_empty()).then(|| {
            let note = Diagnostic::warning(
                "altium.pcb.via-protection-not-written",
                "The filling, plugging or capping of some new vias is not written: no via type of the board has it.",
            );
            crate::about_all(note, missing)
        }))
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
    use crate::write::via_record;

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
            let ours = via_record(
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
