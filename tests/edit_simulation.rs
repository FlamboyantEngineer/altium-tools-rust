//! Simulation models and probes of a sheet (AT-ED-8, AT-SCH-7.10).
#![cfg(feature = "edit")]

mod schdoc;
use schdoc::schdoc;

use altium_tools::edit::{
    EditError, PartModel, SimulationChange, SimulationConflict, change_simulation, read_simulation,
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
            ("Note".into(), "A¦B|C".into()),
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

/// AT-ED-8.1, AT-ED-8.2
#[test]
fn a_model_set_by_unit_id_uses_the_pins_of_the_whole_part() {
    let bytes = schdoc(
        &[
            "|RECORD=1|LIBREFERENCE=OpAmp|UNIQUEID=A",
            "|RECORD=34|OWNERINDEX=0|TEXT=U1",
            "|RECORD=2|OWNERINDEX=0|DESIGNATOR=1",
            "|RECORD=1|LIBREFERENCE=OpAmp|UNIQUEID=B|CURRENTPARTID=2",
            "|RECORD=34|OWNERINDEX=3|TEXT=U1",
            "|RECORD=2|OWNERINDEX=3|DESIGNATOR=2",
        ],
        &[],
    );
    let added = run(
        &bytes,
        &[SimulationChange::SetModel {
            part: "B".into(),
            model: sine(),
        }],
    );
    let read = read_simulation(&added).unwrap();
    assert_eq!(read.parts.len(), 1);
    assert_eq!(read.parts[0].id, "A");
    assert_eq!(read.parts[0].model, sine());
    for id in ["A", "B", ""] {
        assert_eq!(read.part_for(id, "U1"), read.parts.first());
    }
    assert_eq!(read.part_for("stale", "U1"), None);
    let removed = run(
        &added,
        &[SimulationChange::RemoveModel { part: "A".into() }],
    );
    assert_eq!(read_simulation(&removed).unwrap().parts, Vec::new());
}

/// AT-ED-8.1
#[test]
fn a_part_without_a_model_still_counts_for_designator_lookup() {
    for other in ["R1", "R2"] {
        let bytes = schdoc(
            &[
                "|RECORD=1|LIBREFERENCE=R|UNIQUEID=A",
                "|RECORD=34|OWNERINDEX=0|TEXT=R1",
                "|RECORD=44|OWNERINDEX=0",
                "|RECORD=45|OWNERINDEX=2|MODELTYPE=SIM|MODELNAME=Resistor",
                "|RECORD=1|LIBREFERENCE=R",
                &format!("|RECORD=34|OWNERINDEX=4|TEXT={other}"),
            ],
            &[],
        );
        let read = read_simulation(&bytes).unwrap();
        assert_eq!(read.parts.len(), 1);
        let model = &read.parts[0];
        assert_eq!(read.part_for("A", "R1"), Some(model));
        assert_eq!(read.part_for("", "R1"), (other != "R1").then_some(model));
        assert_eq!(read.part_for("", other), None);
    }
}

/// AT-ED-8.1
#[test]
fn two_parts_sharing_a_designator_keep_separate_models() {
    let bytes = schdoc(
        &[
            "|RECORD=1|LIBREFERENCE=R|UNIQUEID=A",
            "|RECORD=34|OWNERINDEX=0|TEXT=R1",
            "|RECORD=1|LIBREFERENCE=R|UNIQUEID=B",
            "|RECORD=34|OWNERINDEX=2|TEXT=R1",
        ],
        &[],
    );
    let additions = ["A", "B"].map(|part| SimulationChange::SetModel {
        part: part.into(),
        model: PartModel {
            name: part.into(),
            ..PartModel::default()
        },
    });
    let added = run(&bytes, &additions);
    let read = read_simulation(&added).unwrap();
    assert_eq!(read.parts.len(), 2);
    assert_eq!(read.part_for("", "R1"), None);
    for (m, id) in read.parts.iter().zip(["A", "B"]) {
        assert_eq!(read.part_for(id, "R1"), Some(m));
        assert_eq!(m.id, id);
        assert_eq!(m.model.name, id);
    }
}

/// AT-ED-8.5
#[test]
fn removals_shift_only_the_main_owners_in_the_additional_stream() {
    let main = [
        "|RECORD=210|UNIQUEID=P",
        "|RECORD=41|OWNERINDEX=0|NAME=ProbeName|TEXT=Signal",
        "|RECORD=1|LIBREFERENCE=R",
    ];
    let extra = [
        "|RECORD=1|LIBREFERENCE=C",
        "|RECORD=41|OWNERINDEX=2|NAME=Test|TEXT=main",
        "|RECORD=41|OWNERINDEX=0|OWNERINDEXADDITIONALLIST=T|NAME=Test|TEXT=local",
    ];
    let changes = [SimulationChange::RemoveProbe("P".into())];
    let after = sheet(&run(&schdoc(&main, &extra), &changes));
    assert_eq!(after.symbols[0].properties["Test"], "main");
    assert_eq!(after.symbols[1].properties["Test"], "local");

    let attached = ["|RECORD=41|OWNERINDEX=0|NAME=Test|TEXT=probe"];
    let result = change_simulation(&schdoc(&main, &attached), &changes);
    assert!(matches!(result, Err(EditError::Unsupported(_))));
}

/// AT-ED-8.3, AT-ED-8.4
#[test]
fn a_removed_probe_id_cannot_select_its_replacement() {
    let add = SimulationChange::AddProbe(probe(SimProbeKind::Voltage, "V"));
    let first = change_simulation(&sample(), std::slice::from_ref(&add)).unwrap();
    let remove = SimulationChange::RemoveProbe(first.added[0].clone());
    let result = change_simulation(&first.bytes, &[remove.clone(), add, remove]).unwrap();
    assert_eq!(result.conflicts, [(2, SimulationConflict::NoProbe)]);
    assert_ne!(first.added, result.added);
    assert_eq!(read_simulation(&result.bytes).unwrap().probes.len(), 1);
}
