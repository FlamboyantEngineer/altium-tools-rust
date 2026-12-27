//! What each change needs in the file, and which changes the file cannot take.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use ecad_edit::{Change, ItemId, Snapshot, ViaFinish};
use ecad_model::Board;
use ecad_model::geometry::Point;
use ecad_model::layer::{Layer, LayerSpan};

use super::records::{self, Kind};
use super::{EditError, copper, in_range, part_places, unsupported};
use crate::compound::Compound;
use crate::pcb::{Places, pcb_records};
use crate::write::{finish_via, via_record};

/// The changes that cannot be made, by their places in the list, and why.
pub(super) type Refused = Vec<(usize, String)>;

/// How many refused changes an error names.
const NAMED: usize = 5;

/// The place of a track or via in its stream, by its id.
pub(super) fn place_of(id: &str) -> Result<(Kind, usize), EditError> {
    let place = id.split_once(':');
    let place = place.and_then(|(kind, index)| Some((Kind::of_id(kind)?, index.parse().ok()?)));
    place.ok_or_else(|| unsupported(format!("{id} is not a place in the file")))
}

/// What the user calls the item of a change.
fn subject(on: &Snapshot, change: &Change) -> String {
    let board = &on.board;
    let copper = |what: &str, net: Option<&str>, at: Point| {
        let net = net.map_or_else(|| "without a net".to_owned(), |net| format!("of {net}"));
        let [x, y] = [at.x, at.y].map(|v| v as f64 / 1e6);
        format!("{what} {net} at ({x}, {y}) mm")
    };
    let find =
        |ids: &[Option<ItemId>], id: &ItemId| ids.iter().position(|i| i.as_ref() == Some(id));
    let name = |net: Option<usize>| Some(board.nets.get(net?)?.name.as_str());
    match change {
        Change::MoveComponent { id, .. } => {
            let part = find(&on.ids.components, id).and_then(|i| board.components.get(i));
            part.map(|part| part.designator.clone())
        }
        Change::AddTrack { shape, net, .. } => {
            Some(copper("track", net.as_deref(), shape.bbox().center()))
        }
        Change::AddVia { position, net, .. } => Some(copper("via", net.as_deref(), *position)),
        Change::RemoveTrack { id } => {
            let track = find(&on.ids.tracks, id).and_then(|i| board.tracks.get(i));
            track.map(|t| copper("track", name(t.net), t.shape.bbox().center()))
        }
        Change::RemoveVia { id } => {
            let via = find(&on.ids.vias, id).and_then(|i| board.vias.get(i));
            via.map(|v| copper("via", name(v.net), v.position))
        }
    }
    .unwrap_or_else(|| "an item that is not on the board".to_owned())
}

/// One error for all changes that cannot be made, each with the name of its item.
pub(super) fn refusal(refused: &[(usize, String)]) -> EditError {
    let named = refused.iter().take(NAMED).map(|(_, why)| why.as_str());
    let mut text = named.collect::<Vec<_>>().join("; ");
    if refused.len() > NAMED {
        let _ = write!(text, "; and {} more", refused.len() - NAMED);
    }
    unsupported(text)
}

/// A board, for telling what a change of it needs.
pub(super) struct Planner<'a> {
    on: &'a Snapshot,
    places: &'a Places,
    nets: HashMap<String, u16>,
    spans: HashSet<LayerSpan>,
    /// Copper with parameters of its own, which would be lost with it.
    owners: BTreeSet<(Kind, usize)>,
}

impl<'a> Planner<'a> {
    pub(super) fn new(
        cf: &Compound<'_>,
        on: &'a Snapshot,
        places: &'a Places,
        changes: &[Change],
    ) -> Self {
        let nets = cf.stream("/Nets6/Data").unwrap_or_default();
        // Match the reader's Unicode names. Their Windows-1252 copies can be identical.
        // Index 0xFFFF means no net. Of two nets with one name the first counts.
        let nets = pcb_records(&nets);
        let nets = nets.iter().zip(0..u16::MAX).rev();
        let removes =
            |c: &Change| matches!(c, Change::RemoveTrack { .. } | Change::RemoveVia { .. });
        let mut owners = BTreeSet::new();
        if changes.iter().any(removes) {
            for storage in cf.root_storages() {
                let data = cf.stream(&format!("/{storage}/Data")).unwrap_or_default();
                owners.extend(records::with_parameters(&storage, &data));
            }
        }
        Self {
            on,
            places,
            nets: nets.map(|(p, i)| (p.str("NAME").to_owned(), i)).collect(),
            spans: on.board.vias.iter().map(|v| v.span).collect(),
            owners,
        }
    }

    fn layer(&self, layer: Layer) -> Result<u8, EditError> {
        let found = self.places.copper.iter().find(|(_, l)| **l == layer);
        let byte = found.map(|(byte, _)| *byte);
        byte.filter(|b| (1..=32).contains(b))
            .ok_or_else(|| unsupported(format!("{} is no signal layer", layer.key())))
    }

    fn net(&self, net: Option<&str>) -> Result<u16, EditError> {
        let Some(name) = net else { return Ok(0xFFFF) };
        let net = self.nets.get(name).copied();
        net.ok_or_else(|| unsupported(format!("the board has no net {name}")))
    }

    /// The record of new copper. `None` for the other changes, which only have to be possible.
    /// `planned` is the board with the changes.
    fn record(
        &self,
        change: &Change,
        planned: &Board,
    ) -> Result<Option<(Kind, Vec<u8>)>, EditError> {
        let origin = self.places.origin;
        match change {
            Change::AddTrack {
                layer,
                width,
                shape,
                net,
            } => {
                let bbox = shape.bbox();
                in_range([bbox.min, bbox.max].map(|p| p + origin))?;
                let net = self.net(net.as_deref())?;
                copper(self.layer(*layer)?, *width, shape, net, origin).map(Some)
            }
            Change::AddVia {
                position,
                diameter,
                drill,
                span,
                net,
                finish,
            } => {
                if *span != LayerSpan::THROUGH && !self.spans.contains(span) {
                    return Err(unsupported(
                        "the board has no via between these layers, so Altium may not know the pair",
                    ));
                }
                let place = *position + origin;
                in_range([place])?;
                let layers = [self.layer(span.from)?, self.layer(span.to)?];
                let mut record =
                    via_record(place, *diameter, *drill, layers, self.net(net.as_deref())?);
                if let Some(finish) = finish.as_ref().filter(|f| **f != ViaFinish::default()) {
                    let mut lands = Vec::new();
                    for (layer, land) in &finish.layer_diameters {
                        lands.push((usize::from(self.layer(*layer)?) - 1, *land));
                    }
                    let ends = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].map(|end| {
                        let own = finish.layer_diameters.iter().find(|(l, _)| *l == end);
                        span.contains(end)
                            .then(|| own.map_or(*diameter, |(_, land)| *land))
                    });
                    finish_via(&mut record, finish.mask, ends, lands);
                }
                Ok(Some((Kind::Via, record)))
            }
            Change::RemoveTrack { id } | Change::RemoveVia { id } => {
                if self.owners.contains(&place_of(id)?) {
                    return Err(unsupported("it has parameters, which would be lost"));
                }
                Ok(None)
            }
            Change::MoveComponent { id, .. } => {
                let index = self.part(id)?;
                let places = part_places(planned, index);
                in_range(places.into_iter().map(|p| p + origin))?;
                Ok(None)
            }
        }
    }

    /// The place of a part in the file.
    pub(super) fn part(&self, id: &ItemId) -> Result<usize, EditError> {
        let mut ids = self.places.components.iter();
        let index = ids.position(|c| c.as_ref() == Some(id));
        index.ok_or_else(|| unsupported(format!("there is no part {id}")))
    }

    /// The records of the new copper in the order of the changes, or what cannot be made and why.
    pub(super) fn records(
        &self,
        changes: &[Change],
        planned: &Board,
    ) -> Result<Vec<(Kind, Vec<u8>)>, Refused> {
        let (mut new, mut refused) = (Vec::new(), Vec::new());
        for (index, change) in changes.iter().enumerate() {
            match self.record(change, planned) {
                Ok(record) => new.extend(record),
                Err(why) => refused.push((index, format!("{}: {why}", subject(self.on, change)))),
            }
        }
        if refused.is_empty() {
            Ok(new)
        } else {
            Err(refused)
        }
    }
}
