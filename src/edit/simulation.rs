//! Simulation models of the parts on a sheet, and its probes.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::schematic::{SimModel, SimProbe, SimProbeKind};

use super::fields::{Sheet, open, owned_record};
use super::{EditError, FieldConflict};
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
    by_unit: BTreeMap<String, usize>,
}

impl SheetSimulation {
    /// Look up a model on the sheet as read, using any of the part's unit IDs.
    /// For a symbol without an ID, only a unique, annotated designator is usable.
    pub fn part_for(&self, id: &str, designator: &str) -> Option<&SimulatedPart> {
        if !id.is_empty() {
            return self.parts.get(*self.by_unit.get(id)?);
        }
        if designator.is_empty() || designator.ends_with('?') {
            return None;
        }
        let mut matching = self.parts.iter().filter(|p| p.part == designator);
        let part = matching.next()?;
        matching.next().is_none().then_some(part)
    }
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
            Some(rec::COMPONENT) if !seen.contains(&i) => {
                let Some(at) = model_of(&sheet, i) else {
                    continue;
                };
                let units = sheet.units(i).unwrap_or(std::slice::from_ref(&i));
                for &unit in units {
                    if units.len() > 1 {
                        seen.insert(unit);
                    }
                    let id = sheet.parsed[unit].str("UNIQUEID");
                    if sheet.by_id.get(id).is_some_and(|all| all.len() == 1) {
                        out.by_unit.insert(id.to_owned(), out.parts.len());
                    }
                }
                out.parts.push(SimulatedPart {
                    part: sheet.designator(i).to_owned(),
                    id: p.str("UNIQUEID").to_owned(),
                    model: read_model(&sheet, i, at),
                });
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
    models.min_by_key(|&m| !sheet.parsed[m].bool("ISCURRENT"))
}

/// The most nodes of a model that are told apart.
const MOST_NODES: usize = 10_000;

fn read_model(sheet: &Sheet, component: usize, at: usize) -> PartModel {
    let p = &sheet.parsed[at];
    let mut model = PartModel {
        name: p.str("MODELNAME").to_owned(),
        file: p.str("MODELDATAFILEENTITY0").to_owned(),
        ..PartModel::default()
    };
    let parameters = sheet.owned(at, rec::IMPL_PARAMS).next();
    for i in parameters
        .into_iter()
        .flat_map(|list| sheet.owned(list, rec::PARAMETER))
    {
        let p = &sheet.parsed[i];
        let (name, text) = (p.str("NAME"), p.str("TEXT").to_owned());
        let fixed = FIXED.iter().position(|f| f.eq_ignore_ascii_case(name));
        match fixed {
            Some(0) => model.kind = text,
            Some(1) => model.sub_kind = text,
            Some(2) => model.prefix = text,
            // Netlist templates also occur with bare broken bars as delimiters.
            Some(_) => model.netlist = text.replace('¦', "|"),
            None => model.parameters.push((name.to_owned(), text)),
        }
    }
    let Some(map) = sheet.owned(at, rec::MAP_DEFINER_LIST).next() else {
        model.pins = pins(sheet, component);
        return model;
    };
    let mut rows: Vec<_> = sheet
        .owned(map, rec::MAP_DEFINER)
        .map(|row| {
            let p = &sheet.parsed[row];
            let node = p.int("DESIMP0").and_then(|n| usize::try_from(n).ok());
            (node.unwrap_or(0), p.str("DESINTF").trim())
        })
        .collect();
    rows.sort_by_key(|(node, _)| *node);
    // A node that goes to no pin has no row.
    for (node, pin) in rows {
        let open = node.saturating_sub(1).min(MOST_NODES);
        if model.pins.len() < open {
            model.pins.resize(open, String::new());
        }
        model.pins.push(pin.to_owned());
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
            Err(why) => out.conflicts.push((i, why)),
        }
    }
    out.bytes = if out.changed.is_empty() {
        bytes.to_vec()
    } else {
        sheet.write(&cf, before)?
    };
    Ok(out)
}

/// Makes a change. Returns the id of a new probe.
fn one(sheet: &mut Sheet, change: &SimulationChange) -> Result<Option<String>, SimulationConflict> {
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
                return Err(SimulationConflict::NoPin(pin.clone()));
            }
            for component in units {
                set_model(sheet, component, model, &known);
            }
            Ok(None)
        }
        SimulationChange::RemoveModel { part } => {
            let units = sheet.part(part).map_err(SimulationConflict::Part)?;
            let models: Vec<_> = units.iter().filter_map(|u| model_of(sheet, *u)).collect();
            if models.is_empty() {
                return Err(SimulationConflict::NoModel);
            }
            sheet.remove(models);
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
            sheet.remove(vec![at]);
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

fn set_model(sheet: &mut Sheet, component: usize, model: &PartModel, known: &[String]) {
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
    let record = &mut sheet.records[at];
    record.set("ModelName", Some(&model.name));
    let file = (!model.file.is_empty()).then_some(model.file.as_str());
    record.set("DatafileCount", file.map(|_| "1"));
    record.set("ModelDatafileEntity0", file);
    record.set("ModelDatafileKind0", file.map(|_| "SIM"));
    sheet.parsed[at] = Props::parse(&record.body);

    // An existing, empty map deliberately connects nothing. Changing
    // parameters without supplying a pin map must preserve it too.
    if found.is_none() || !model.pins.is_empty() {
        let map = sheet.owned(at, rec::MAP_DEFINER_LIST).next();
        let map =
            map.unwrap_or_else(|| sheet.push(Some(at), owned_record(rec::MAP_DEFINER_LIST, at)));
        let old = sheet.owned(map, rec::MAP_DEFINER).collect();
        sheet.remove(old);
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
    let list = sheet.owned(at, rec::IMPL_PARAMS).next();
    let list = list.unwrap_or_else(|| sheet.push(Some(at), owned_record(rec::IMPL_PARAMS, at)));
    let obsolete = sheet
        .owned(list, rec::PARAMETER)
        .filter(|&i| {
            let name = sheet.parsed[i].str("NAME");
            !wanted.iter().any(|(w, _)| w.eq_ignore_ascii_case(name))
        })
        .collect();
    sheet.remove(obsolete);
    for (name, text) in wanted {
        match sheet.parameter(list, name) {
            Some(i) => {
                if sheet.parsed[i].str("TEXT") != text {
                    sheet.set(i, "Text", text);
                }
            }
            None => sheet.add_parameter(list, Some(&seed), name, text, true),
        }
    }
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
    for (name, text, hidden) in [
        (MEASURES, measures, false),
        ("ProbeVoltage", "True", true),
        (PROBE_NAME, new.name.as_str(), false),
        (CUSTOM_NAME, custom, true),
        ("ProbeValueDisplay", "", false),
    ] {
        match sheet.parameter(at, name) {
            // What Altium itself shows there is not for this function to change.
            Some(_) if name == "ProbeVoltage" || name == "ProbeValueDisplay" => {}
            Some(i) => sheet.set(i, "Text", text),
            None => sheet.add_parameter(at, None, name, text, hidden),
        }
    }
}
