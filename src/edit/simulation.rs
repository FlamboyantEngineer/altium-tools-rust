//! Simulation models of the parts on a sheet, and its probes.

use std::collections::BTreeSet;

use ecad_model::schematic::{SimModel, SimProbe, SimProbeKind};

use super::fields::{Sheet, open};
use super::{EditError, FieldConflict, unsupported};
use crate::props::Props;
use crate::sch::{probe, rec};
use crate::write::{Raw, netlist_line, simulation_kind, units_of};

/// The simulation model of a part on a sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct PartModel {
    /// The name of the model: that of a `.model` or `.subckt`, or what the element is, such as `VSIN`.
    pub name: String,
    /// `Kind`, such as `Voltage Source` or `General`.
    pub kind: String,
    /// `SubKind`, such as `Sinusoidal` or `Spice Subcircuit`.
    pub sub_kind: String,
    /// `Spice Prefix`, the letter of the netlist line.
    pub prefix: String,
    /// The template of the netlist line, such as `@DESIGNATOR %1 %2 @VALUE`.
    pub netlist: String,
    /// The file with the model. Empty when Altium looks for it in the project and its libraries.
    pub file: String,
    /// The parameters of the model in order, without those above.
    pub parameters: Vec<(String, String)>,
    /// The pin of each node of the netlist line, `%1` first, by its designator. Empty keeps the pins of a model that is
    /// changed, and connects the pins by their order in a new one. An empty pin leaves its node open.
    pub pins: Vec<String>,
}

impl PartModel {
    /// The model as a library symbol with `model` would have it, with the file it is from. A node without a pin stays open.
    pub fn of(model: &SimModel) -> Self {
        let (prefix, kind, sub_kind) = simulation_kind(&model.kind);
        let (netlist, parameters) = netlist_line(model);
        let owned = |(k, v): (&str, &str)| (k.to_owned(), v.to_owned());
        Self {
            name: if model.name.is_empty() {
                sub_kind.to_owned()
            } else {
                model.name.clone()
            },
            kind: kind.to_owned(),
            sub_kind: sub_kind.to_owned(),
            prefix: prefix.to_owned(),
            netlist,
            file: model.file.clone(),
            parameters: parameters.into_iter().map(owned).collect(),
            pins: model
                .nodes
                .iter()
                .map(|n| n.pin.clone().unwrap_or_default())
                .collect(),
        }
    }
}

/// A part with its simulation model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SimulatedPart {
    /// Its designator.
    pub part: String,
    /// Its unique id.
    pub id: String,
    /// The model that is in use.
    pub model: PartModel,
}

/// What a sheet has for a circuit simulation.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct SheetSimulation {
    /// The parts with a model, in the order of the file. A part with several units is there once.
    pub parts: Vec<SimulatedPart>,
    /// The probes.
    pub probes: Vec<SimProbe>,
}

/// A change of what a sheet has for a circuit simulation.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SimulationChange {
    /// Gives a part this model, in place of the one it has.
    SetModel {
        /// The part, by its designator or unique id.
        part: String,
        /// The model.
        model: PartModel,
    },
    /// Takes the model from a part.
    RemoveModel {
        /// The part, by its designator or unique id.
        part: String,
    },
    /// Adds a probe. The sheet gives it an id.
    AddProbe(SimProbe),
    /// Changes the probe with the id [`SimProbe::uid`].
    SetProbe(SimProbe),
    /// Removes the probe with this id.
    RemoveProbe(String),
}

/// The result of [`change_simulation`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct SimulationChanged {
    /// The bytes of the file.
    pub bytes: Vec<u8>,
    /// Which changes were made, by their places.
    pub changed: Vec<usize>,
    /// Which changes were not made, and why.
    pub conflicts: Vec<(usize, SimulationConflict)>,
    /// The ids of the new probes, in order.
    pub added: Vec<String>,
}

/// Why a [`SimulationChange`] was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimulationConflict {
    /// The part cannot be named that way.
    Part(FieldConflict),
    /// The part has no simulation model.
    NoModel,
    /// The sheet has no probe with this id.
    NoProbe,
    /// The part has no pin with this designator.
    NoPin(String),
    /// A text has a line break, or a name has a bar or is empty.
    Text(String),
}

impl std::fmt::Display for SimulationConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Part(FieldConflict::NoPart) => f.write_str("the sheet has no such part"),
            Self::Part(FieldConflict::SeveralParts(ids)) => write!(
                f,
                "several parts have that designator: name one by its id, {}",
                ids.join(" or ")
            ),
            Self::Part(why) => write!(f, "the part cannot be changed: {why:?}"),
            Self::NoModel => f.write_str("the part has no simulation model"),
            Self::NoProbe => f.write_str("the sheet has no such probe"),
            Self::NoPin(pin) => write!(f, "the part has no pin {pin}"),
            Self::Text(text) => write!(f, "{text:?} cannot be written in a sheet"),
        }
    }
}

/// The parameters of a model that are fields of [`PartModel`].
const FIXED: [&str; 4] = ["Kind", "SubKind", "Spice Prefix", "Netlist"];
/// The parameter of a probe with what it measures, by which the simulator finds it.
const MEASURES: &str = "SimulationProbe";
/// The name of a probe, and whether somebody gave it.
const PROBE_NAME: &str = "ProbeName";
const CUSTOM_NAME: &str = "ProbeCustomName";

/// Reads the simulation models and probes of a `.SchDoc` file.
///
/// # Errors
/// As [`change_fields`](super::change_fields).
pub fn read_simulation(bytes: &[u8]) -> Result<SheetSimulation, EditError> {
    let cf = open(bytes)?;
    let sheet = Sheet::read(&cf)?;
    let mut out = SheetSimulation::default();
    let mut seen = BTreeSet::new();
    for (i, p) in sheet.parsed.iter().enumerate().skip(1) {
        match p.int("RECORD") {
            Some(rec::COMPONENT) => {
                let Some(at) = model_of(&sheet, i) else {
                    continue;
                };
                let part = sheet.designator(i).to_owned();
                let is_open = part.is_empty() || part.ends_with('?');
                if is_open || seen.insert((part.clone(), p.str("LIBREFERENCE").to_owned())) {
                    out.parts.push(SimulatedPart {
                        part,
                        id: p.str("UNIQUEID").to_owned(),
                        model: read_model(&sheet, i, at),
                    });
                }
            }
            Some(rec::PROBE) => {
                let own = sheet.owned(i, rec::PARAMETER);
                let own: Vec<&Props> = own.map(|o| &sheet.parsed[o]).collect();
                out.probes.push(probe(p, &own));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The record of the simulation model that a component uses.
fn model_of(sheet: &Sheet, component: usize) -> Option<usize> {
    let lists = sheet.owned(component, rec::IMPLEMENTATION_LIST);
    let models = lists.flat_map(|list| sheet.owned(list, rec::IMPLEMENTATION));
    let models = models.filter(|&m| {
        sheet.parsed[m]
            .str("MODELTYPE")
            .trim()
            .eq_ignore_ascii_case("SIM")
    });
    let models: Vec<usize> = models.collect();
    let current = models.iter().find(|&&m| sheet.parsed[m].bool("ISCURRENT"));
    current.or_else(|| models.first()).copied()
}

/// The records of a model's parameters, and the record that owns them.
fn parameters_of(sheet: &Sheet, model: usize) -> (Option<usize>, Vec<usize>) {
    let list = sheet.owned(model, rec::IMPL_PARAMS).next();
    let own = list.map(|l| sheet.owned(l, rec::PARAMETER).collect());
    (list, own.unwrap_or_default())
}

/// The most nodes of a model that are told apart.
const MOST_NODES: usize = 10_000;

/// The rows of a model's pin map: their records, pins and nodes.
fn pin_rows(sheet: &Sheet, model: usize) -> (Option<usize>, Vec<(usize, String, usize)>) {
    let map = sheet.owned(model, rec::MAP_DEFINER_LIST).next();
    let rows = map
        .into_iter()
        .flat_map(|m| sheet.owned(m, rec::MAP_DEFINER));
    let rows = rows.map(|row| {
        let p = &sheet.parsed[row];
        let node = p.int("DESIMP0").and_then(|n| usize::try_from(n).ok());
        (row, p.str("DESINTF").trim().to_owned(), node.unwrap_or(0))
    });
    (map, rows.collect())
}

fn read_model(sheet: &Sheet, component: usize, at: usize) -> PartModel {
    let p = &sheet.parsed[at];
    let mut model = PartModel {
        name: p.str("MODELNAME").to_owned(),
        file: p.str("MODELDATAFILEENTITY0").to_owned(),
        ..PartModel::default()
    };
    for i in parameters_of(sheet, at).1 {
        let p = &sheet.parsed[i];
        // Altium stores a bar inside of a value as a broken bar.
        let (name, text) = (p.str("NAME"), p.str("TEXT").replace('¦', "|"));
        let fixed = FIXED.iter().position(|f| f.eq_ignore_ascii_case(name));
        match fixed {
            Some(0) => model.kind = text,
            Some(1) => model.sub_kind = text,
            Some(2) => model.prefix = text,
            Some(_) => model.netlist = text,
            None => model.parameters.push((name.to_owned(), text)),
        }
    }
    let (map, mut rows) = pin_rows(sheet, at);
    if map.is_none() {
        model.pins = pins(sheet, component);
        return model;
    }
    rows.sort_by_key(|(_, _, node)| *node);
    // A node that goes to no pin has no row.
    for (_, pin, node) in rows {
        let open = node.saturating_sub(1).min(MOST_NODES);
        if model.pins.len() < open {
            model.pins.resize(open, String::new());
        }
        model.pins.push(pin);
    }
    // A trailing open node has no later row to give its place. Even when
    // every node is open, the netlist template still names them as %1, %2, ...
    let last = model
        .netlist
        .split_ascii_whitespace()
        .filter_map(|word| word.strip_prefix('%')?.parse::<usize>().ok())
        .filter(|&n| n <= MOST_NODES)
        .max()
        .unwrap_or_default();
    if model.pins.len() < last {
        model.pins.resize(last, String::new());
    }
    model
}

/// The designators of a component's pins, in the order of the file.
fn pins(sheet: &Sheet, component: usize) -> Vec<String> {
    let pins = sheet.owned(component, rec::PIN);
    pins.map(|p| sheet.parsed[p].str("DESIGNATOR").to_owned())
        .collect()
}

/// Changes simulation models and probes in the bytes of a `.SchDoc` file. Every record that no change is about stays as it
/// is, except for the number of its owner where records before it were removed.
///
/// Each change stands for itself. One that does not fit is a conflict, and all others are made.
///
/// # Errors
/// As [`change_fields`](super::change_fields).
pub fn change_simulation(
    bytes: &[u8],
    changes: &[SimulationChange],
) -> Result<SimulationChanged, EditError> {
    let cf = open(bytes)?;
    let mut sheet = Sheet::read(&cf)?;
    let before = sheet.records.len();
    let mut out = SimulationChanged::default();
    for (i, change) in changes.iter().enumerate() {
        match one(&mut sheet, change) {
            Ok(id) => {
                out.changed.push(i);
                out.added.extend(id);
            }
            Err(Failure::Conflict(why)) => out.conflicts.push((i, why)),
            Err(Failure::File(why)) => return Err(why),
        }
    }
    out.bytes = if out.changed.is_empty() {
        bytes.to_vec()
    } else {
        sheet.write(&cf, before)?
    };
    Ok(out)
}

enum Failure {
    Conflict(SimulationConflict),
    File(EditError),
}

impl From<SimulationConflict> for Failure {
    fn from(why: SimulationConflict) -> Self {
        Self::Conflict(why)
    }
}

/// Makes a change. Returns the id of a new probe.
fn one(sheet: &mut Sheet, change: &SimulationChange) -> Result<Option<String>, Failure> {
    match change {
        SimulationChange::SetModel { part, model } => {
            check(model)?;
            let units = sheet.part(part).map_err(SimulationConflict::Part)?;
            let known: Vec<String> = units.iter().flat_map(|u| pins(sheet, *u)).collect();
            if let Some(pin) = model
                .pins
                .iter()
                .find(|p| !p.is_empty() && !known.contains(p))
            {
                return Err(SimulationConflict::NoPin(pin.clone()).into());
            }
            // The places move when records are removed, so the parts are looked up by what stays.
            for unit in 0..units.len() {
                set_model(sheet, part, unit, model, &known)?;
            }
            Ok(None)
        }
        SimulationChange::RemoveModel { part } => {
            let units = sheet.part(part).map_err(SimulationConflict::Part)?;
            let models: BTreeSet<usize> =
                units.iter().filter_map(|u| model_of(sheet, *u)).collect();
            if models.is_empty() {
                return Err(SimulationConflict::NoModel.into());
            }
            remove(sheet, models)?;
            Ok(None)
        }
        SimulationChange::AddProbe(probe) => {
            check_texts([probe.name.as_str()])?;
            Ok(Some(add_probe(sheet, probe)))
        }
        SimulationChange::SetProbe(probe) => {
            check_texts([probe.name.as_str()])?;
            let id = probe.uid.as_deref().unwrap_or_default();
            let at = find_probe(sheet, id)?;
            write_probe(sheet, at, probe);
            Ok(None)
        }
        SimulationChange::RemoveProbe(id) => {
            let at = find_probe(sheet, id)?;
            remove(sheet, [at].into())?;
            Ok(None)
        }
    }
}

fn check(model: &PartModel) -> Result<(), SimulationConflict> {
    let names = model.parameters.iter().map(|(name, _)| name);
    let bad = names.chain([&model.name, &model.file]);
    if let Some(bad) = bad.clone().find(|n| n.contains('|')) {
        return Err(SimulationConflict::Text(bad.clone()));
    }
    if model
        .parameters
        .iter()
        .any(|(name, _)| name.trim().is_empty())
    {
        return Err(SimulationConflict::Text(String::new()));
    }
    let values = model.parameters.iter().map(|(_, value)| value);
    let all = bad.chain(values).map(String::as_str);
    let fixed = [&model.kind, &model.sub_kind, &model.prefix, &model.netlist];
    check_texts(all.chain(fixed.map(String::as_str)))
}

fn check_texts<'t>(texts: impl IntoIterator<Item = &'t str>) -> Result<(), SimulationConflict> {
    let bad = texts.into_iter().find(|t| t.contains(['\0', '\r', '\n']));
    bad.map_or(Ok(()), |t| Err(SimulationConflict::Text(t.to_owned())))
}

/// Takes records out, with all that they own, and numbers the owners of the others again.
fn remove(sheet: &mut Sheet, mut gone: BTreeSet<usize>) -> Result<(), Failure> {
    // An owner comes before what it owns, and a broken file can have it the other way round.
    loop {
        let more: Vec<usize> = (0..sheet.parsed.len())
            .filter(|i| !gone.contains(i))
            .filter(|&i| {
                crate::sch::owner_of(&sheet.parsed[i])
                    .and_then(|o| o.checked_add(1))
                    .is_some_and(|o| gone.contains(&o))
            })
            .collect();
        if more.is_empty() {
            break;
        }
        gone.extend(more);
    }
    let gone: Vec<usize> = gone.into_iter().collect();
    let (mut records, mut parsed) = (Vec::new(), Vec::new());
    let old = std::mem::take(&mut sheet.records);
    for (i, (mut record, props)) in old
        .into_iter()
        .zip(std::mem::take(&mut sheet.parsed))
        .enumerate()
    {
        if gone.binary_search(&i).is_ok() {
            continue;
        }
        let owner = crate::sch::owner_of(&props);
        let before = owner.map_or(0, |o| gone.partition_point(|&g| g <= o));
        let (Some(owner), 1..) = (owner, before) else {
            records.push(record);
            parsed.push(props);
            continue;
        };
        if record.kind != 0 {
            return Err(Failure::File(unsupported(
                "the sheet has records that cannot be numbered again",
            )));
        }
        record.set("OwnerIndex", Some(&(owner - before).to_string()));
        parsed.push(Props::parse(&record.body));
        records.push(record);
    }
    *sheet = Sheet::new(records, parsed);
    Ok(())
}

/// A record of `kind` that belongs to the record at `owner`.
fn owned_record(kind: i64, owner: usize) -> Raw {
    let mut record = Raw::new(0, Vec::new());
    record.set("RECORD", Some(&kind.to_string()));
    record.set("OwnerIndex", Some(&(owner - 1).to_string()));
    record
}

fn add_parameter(
    sheet: &mut Sheet,
    owner: usize,
    seed: &str,
    name: &str,
    text: &str,
    hidden: bool,
) {
    let mut record = owned_record(rec::PARAMETER, owner);
    let id = sheet.new_id(&format!("{seed}/{name}"));
    for (key, value) in [
        ("IndexInSheet", "-1"),
        ("OwnerPartId", "-1"),
        ("Color", "8388608"),
        ("FontID", "1"),
        ("IsHidden", if hidden { "T" } else { "" }),
        ("Text", text),
        ("Name", name),
        ("UniqueID", id.as_str()),
    ] {
        if !value.is_empty() {
            record.set(key, Some(value));
        }
    }
    sheet.push(Some(owner), record);
}

fn set_model(
    sheet: &mut Sheet,
    part: &str,
    unit: usize,
    model: &PartModel,
    known: &[String],
) -> Result<(), Failure> {
    let component = |sheet: &Sheet| {
        let units = sheet.part(part).map_err(SimulationConflict::Part)?;
        units
            .get(unit)
            .copied()
            .ok_or(SimulationConflict::Part(FieldConflict::NoPart))
    };
    let wanted = [
        (FIXED[0], &model.kind),
        (FIXED[1], &model.sub_kind),
        (FIXED[2], &model.prefix),
        (FIXED[3], &model.netlist),
    ];
    let wanted: Vec<(&str, &String)> = wanted
        .into_iter()
        .chain(model.parameters.iter().map(|(n, v)| (n.as_str(), v)))
        .collect();
    // What the new model does not have goes first, since that moves the places of the rest.
    if let Some(at) = model_of(sheet, component(sheet)?) {
        let is_wanted = |i: &usize| {
            let name = sheet.parsed[*i].str("NAME");
            wanted.iter().any(|(w, _)| w.eq_ignore_ascii_case(name))
        };
        let mut gone: BTreeSet<usize> = parameters_of(sheet, at).1.into_iter().collect();
        gone.retain(|i| !is_wanted(i));
        if !model.pins.is_empty() {
            gone.extend(pin_rows(sheet, at).1.into_iter().map(|(row, ..)| row));
        }
        if !gone.is_empty() {
            remove(sheet, gone)?;
        }
    }
    let component = component(sheet)?;
    let seed = format!("{}/simulation", sheet.parsed[component].str("UNIQUEID"));
    let found = model_of(sheet, component);
    let at = found.unwrap_or_else(|| {
        let list = sheet.owned(component, rec::IMPLEMENTATION_LIST).next();
        let list = list.unwrap_or_else(|| {
            sheet.push(
                Some(component),
                owned_record(rec::IMPLEMENTATION_LIST, component),
            )
        });
        let mut record = owned_record(rec::IMPLEMENTATION, list);
        for (key, value) in [
            ("IndexInSheet", "-1"),
            ("ModelType", "SIM"),
            ("IsCurrent", "T"),
            ("UniqueID", sheet.new_id(&seed).as_str()),
        ] {
            record.set(key, Some(value));
        }
        sheet.push(Some(list), record)
    });
    sheet.set(at, "ModelName", &model.name);
    if model.file.is_empty() {
        for key in [
            "DatafileCount",
            "ModelDatafileEntity0",
            "ModelDatafileKind0",
        ] {
            sheet.records[at].set(key, None);
        }
        sheet.parsed[at] = Props::parse(&sheet.records[at].body);
    } else {
        sheet.set(at, "DatafileCount", "1");
        sheet.set(at, "ModelDatafileEntity0", &model.file);
        sheet.set(at, "ModelDatafileKind0", "SIM");
    }
    // An existing, empty map deliberately connects nothing. Changing
    // parameters without supplying a pin map must preserve it too.
    if found.is_none() || !model.pins.is_empty() {
        let map = sheet.owned(at, rec::MAP_DEFINER_LIST).next();
        let map =
            map.unwrap_or_else(|| sheet.push(Some(at), owned_record(rec::MAP_DEFINER_LIST, at)));
        let pins = if model.pins.is_empty() {
            known
        } else {
            &model.pins
        };
        let connected = pins.iter().enumerate().filter(|(_, p)| !p.is_empty());
        for (node, pin) in connected {
            let mut row = owned_record(rec::MAP_DEFINER, map);
            row.set("DesIntf", Some(pin));
            row.set("DesImpCount", Some("1"));
            row.set("DesImp0", Some(&(node + 1).to_string()));
            sheet.push(Some(map), row);
        }
    }
    let (list, own) = parameters_of(sheet, at);
    let list = list.unwrap_or_else(|| sheet.push(Some(at), owned_record(rec::IMPL_PARAMS, at)));
    for (name, text) in wanted {
        let same = |i: &&usize| sheet.parsed[**i].str("NAME").eq_ignore_ascii_case(name);
        match own.iter().find(same) {
            Some(&i) => {
                if sheet.parsed[i].str("TEXT").replace('¦', "|") != *text {
                    sheet.set(i, "Text", text);
                }
            }
            None => add_parameter(sheet, list, &seed, name, text, true),
        }
    }
    Ok(())
}

fn find_probe(sheet: &Sheet, id: &str) -> Result<usize, SimulationConflict> {
    let mut all = sheet.parsed.iter().enumerate().skip(1);
    let found = all.find(|(_, p)| {
        p.int("RECORD") == Some(rec::PROBE) && !id.is_empty() && p.str("UNIQUEID") == id
    });
    found.map(|(i, _)| i).ok_or(SimulationConflict::NoProbe)
}

fn add_probe(sheet: &mut Sheet, new: &SimProbe) -> String {
    let count = sheet
        .parsed
        .iter()
        .filter(|p| p.int("RECORD") == Some(rec::PROBE))
        .count();
    let id = sheet.new_id(&format!("probe/{count}"));
    let mut record = Raw::new(0, Vec::new());
    for (key, value) in [
        ("RECORD", rec::PROBE.to_string().as_str()),
        ("IndexInSheet", "-1"),
        ("OwnerPartId", "-1"),
        ("Name", "Probe"),
        ("UniqueID", id.as_str()),
    ] {
        record.set(key, Some(value));
    }
    let at = sheet.push(None, record);
    write_probe(sheet, at, new);
    id
}

/// Writes what a probe is over the record at `at`.
fn write_probe(sheet: &mut Sheet, at: usize, new: &SimProbe) {
    for (key, nm) in [
        ("Location.X", new.position.x),
        ("Location.Y", new.position.y),
    ] {
        let (whole, rest) = units_of(nm);
        let text = |v: i64| (v != 0).then(|| v.to_string());
        sheet.records[at].set(key, text(whole).as_deref());
        sheet.records[at].set(&format!("{key}_Frac"), text(rest).as_deref());
    }
    if let Some(c) = new.color {
        let value = u32::from(c.b) << 16 | u32::from(c.g) << 8 | u32::from(c.r);
        sheet.records[at].set("Color", Some(&value.to_string()));
    }
    sheet.parsed[at] = Props::parse(&sheet.records[at].body);
    let measures = match new.kind {
        SimProbeKind::Voltage => "V",
        SimProbeKind::Current => "I",
        SimProbeKind::Power => "P",
        SimProbeKind::DifferencePlus => "VD+",
        SimProbeKind::DifferenceMinus => "VD-",
    };
    let custom = if new.name.is_empty() { "False" } else { "True" };
    let id = sheet.parsed[at].str("UNIQUEID").to_owned();
    for (name, text, hidden) in [
        (MEASURES, measures, false),
        ("ProbeVoltage", "True", true),
        (PROBE_NAME, new.name.as_str(), false),
        (CUSTOM_NAME, custom, true),
        ("ProbeValueDisplay", "", false),
    ] {
        let same = |i: &usize| sheet.parsed[*i].str("NAME").eq_ignore_ascii_case(name);
        let found = sheet.owned(at, rec::PARAMETER).find(same);
        match found {
            // What Altium itself shows there is not for this function to change.
            Some(_) if name == "ProbeVoltage" || name == "ProbeValueDisplay" => {}
            Some(i) => sheet.set(i, "Text", text),
            None => add_parameter(sheet, at, &id, name, text, hidden),
        }
    }
}
