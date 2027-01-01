//! Simulation models and probes of a sheet (AT-ED-8, AT-SCH-7.10).
#![cfg(feature = "edit")]

use altium_tools::edit::{
    PartModel, SimulationChange, SimulationConflict, change_simulation, read_simulation,
};
use altium_tools::read_schdoc;
use ecad_model::geometry::{Color, Point, mil};
use ecad_model::schematic::{Sheet, SimModel, SimNode, SimProbe, SimProbeKind};

const RESISTOR: &str = "QGWUWWUG";

fn sample() -> Vec<u8> {
    std::fs::read("tests/samples/simple.SchDoc").unwrap()
}

fn sheet(bytes: &[u8]) -> Sheet {
    let design = read_schdoc("a.SchDoc", bytes).unwrap();
    assert_eq!(design.diagnostics, []);
    design.schematic.unwrap().sheets.remove(0)
}

fn sine() -> PartModel {
    PartModel {
        name: "VSIN".into(),
        kind: "Voltage Source".into(),
        sub_kind: "Sinusoidal".into(),
        prefix: "V".into(),
        netlist:
            "@DESIGNATOR %1 %2 SIN(@OFFSET @AMPLITUDE) ?\"AC MAGNITUDE\"|AC @\"AC MAGNITUDE\"|"
                .into(),
        parameters: vec![
            ("Offset".into(), "0".into()),
            ("Amplitude".into(), "5 µ".into()),
        ],
        pins: vec!["2".into(), "1".into()],
        ..PartModel::default()
    }
}

fn probe(kind: SimProbeKind, name: &str) -> SimProbe {
    SimProbe {
        kind,
        position: Point::new(mil(4005.5), mil(3000.0)),
        name: name.into(),
        value: String::new(),
        color: Some(Color {
            r: 255,
            g: 128,
            b: 1,
            a: 255,
        }),
        inactive: false,
        uid: None,
    }
}

fn run(bytes: &[u8], changes: &[SimulationChange]) -> Vec<u8> {
    let result = change_simulation(bytes, changes).unwrap();
    assert_eq!(result.conflicts, []);
    assert_eq!(result.changed.len(), changes.len());
    result.bytes
}

fn set(model: PartModel) -> SimulationChange {
    SimulationChange::SetModel {
        part: RESISTOR.into(),
        model,
    }
}

fn found(bytes: &[u8]) -> Option<PartModel> {
    let all = read_simulation(bytes).unwrap().parts;
    all.into_iter().find(|p| p.id == RESISTOR).map(|p| p.model)
}

/// AT-ED-8.1, AT-ED-8.2
#[test]
fn a_model_is_set_changed_and_removed() {
    let before = sample();
    let old = read_simulation(&before).unwrap();
    let added = run(&before, &[set(sine())]);
    let now = read_simulation(&added).unwrap();
    assert_eq!(now.parts.len(), old.parts.len() + 1);
    assert_eq!(found(&added), Some(sine()));
    // Another kind has other parameters, and the pins stay when none are given.
    let value = PartModel {
        name: "RESISTOR".into(),
        kind: "General".into(),
        sub_kind: "Resistor".into(),
        prefix: "R".into(),
        netlist: "@DESIGNATOR %1 %2 @VALUE".into(),
        parameters: vec![("Value".into(), "10k".into())],
        ..PartModel::default()
    };
    let changed = run(&added, &[set(value.clone())]);
    let wanted = PartModel {
        pins: sine().pins,
        ..value
    };
    assert_eq!(found(&changed), Some(wanted));
    // Nothing else on the sheet knows about it.
    assert_eq!(sheet(&changed), sheet(&before));
    let removed = run(
        &changed,
        &[SimulationChange::RemoveModel {
            part: RESISTOR.into(),
        }],
    );
    assert_eq!(read_simulation(&removed).unwrap(), old);
    assert_eq!(sheet(&removed), sheet(&before));
}

/// AT-ED-8.7
#[test]
fn a_model_of_a_file_is_set_with_an_open_node() {
    let node = |name: &str, pin: Option<&str>| SimNode {
        name: name.into(),
        pin: pin.map(str::to_owned),
    };
    let model = SimModel {
        name: "TLV431".into(),
        kind: "SUBCKT".into(),
        file: "tlv431.lib".into(),
        nodes: vec![node("A", Some("2")), node("NC", None), node("K", Some("1"))],
        params: vec![("IQ".into(), "80u".into())],
        ..SimModel::default()
    };
    let model = PartModel::of(&model);
    assert_eq!(
        model.netlist,
        "@DESIGNATOR %1 %2 %3 @MODEL #|PARAMS:| ?IQ|IQ=@IQ|"
    );
    assert_eq!(
        (model.sub_kind.as_str(), &model.pins),
        (
            "Spice Subcircuit",
            &vec!["2".to_owned(), String::new(), "1".to_owned()]
        )
    );
    let bytes = run(&sample(), &[set(model.clone())]);
    assert_eq!(found(&bytes), Some(model));
}

/// AT-ED-8.2, AT-ED-8.7
#[test]
fn trailing_and_fully_open_nodes_stay_open_when_parameters_change() {
    let mut bytes = run(&sample(), &[set(sine())]);
    for first in ["2", ""] {
        let mut model = sine();
        model.pins = vec![first.into(), String::new()];
        bytes = run(&bytes, &[set(model.clone())]);
        assert_eq!(found(&bytes), Some(model.clone()));

        model.parameters[1].1 = "10".into();
        let mut change = model.clone();
        change.pins.clear();
        bytes = run(&bytes, &[set(change)]);
        assert_eq!(found(&bytes), Some(model));
    }
}

/// AT-ED-8.3, AT-SCH-7.10
#[test]
fn probes_are_added_changed_and_removed() {
    let before = sample();
    let result = change_simulation(
        &before,
        &[
            SimulationChange::AddProbe(probe(SimProbeKind::Voltage, "OUT")),
            SimulationChange::AddProbe(probe(SimProbeKind::DifferenceMinus, "")),
            set(sine()),
        ],
    )
    .unwrap();
    let ids = result.added;
    let probes = sheet(&result.bytes).probes;
    let wanted = |i: usize, kind, name: &str| SimProbe {
        uid: Some(ids[i].clone()),
        ..probe(kind, name)
    };
    // A probe without a name of its own has the one of its record.
    assert_eq!(
        probes,
        [
            wanted(0, SimProbeKind::Voltage, "OUT"),
            wanted(1, SimProbeKind::DifferenceMinus, "Probe"),
        ]
    );
    let moved = SimProbe {
        position: Point::new(0, mil(-20.0)),
        ..wanted(1, SimProbeKind::Current, "I load")
    };
    // The removal of the first moves the records of the second and of the model.
    let bytes = run(
        &result.bytes,
        &[
            SimulationChange::RemoveProbe(ids[0].clone()),
            SimulationChange::SetProbe(moved.clone()),
        ],
    );
    let now = read_simulation(&bytes).unwrap();
    assert_eq!(now.probes, [moved]);
    assert!(now.parts.iter().any(|p| p.model == sine()));
    let without = run(&bytes, &[SimulationChange::RemoveProbe(ids[1].clone())]);
    assert_eq!(sheet(&without), sheet(&before));
}

/// AT-ED-8.4
#[test]
fn what_does_not_fit_is_a_conflict() {
    let before = sample();
    let model = |change: fn(&mut PartModel)| {
        let mut model = sine();
        change(&mut model);
        set(model)
    };
    let result = change_simulation(
        &before,
        &[
            model(|m| m.pins = vec!["99".into()]),
            model(|m| m.name = "a|b".into()),
            model(|m| m.parameters[0].1 = "1\n2".into()),
            SimulationChange::RemoveModel {
                part: "NONE".into(),
            },
            SimulationChange::RemoveModel {
                part: RESISTOR.into(),
            },
            SimulationChange::RemoveProbe(String::new()),
        ],
    )
    .unwrap();
    assert_eq!(result.bytes, before);
    let whys: Vec<_> = result.conflicts.into_iter().map(|(_, why)| why).collect();
    assert_eq!(whys[0], SimulationConflict::NoPin("99".into()));
    assert!(matches!(whys[1], SimulationConflict::Text(_)));
    assert!(matches!(whys[2], SimulationConflict::Text(_)));
    assert!(matches!(whys[3], SimulationConflict::Part(_)));
    assert_eq!(
        whys[4..],
        [SimulationConflict::NoModel, SimulationConflict::NoProbe]
    );
}
