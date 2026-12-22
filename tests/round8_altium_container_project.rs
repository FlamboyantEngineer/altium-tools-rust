//! Projects: which sheets a sheet symbol places, repeated sheets, variants and odd files.

use altium_tools::read_project_with;
use ecad_model::Design;
use ecad_model::schematic::LabelKind;

fn sheet(rows: &[String]) -> Vec<u8> {
    format!(
        "\u{feff}|HEADER=Version 5.0\r\n|RECORD=31\r\n{}\r\n",
        rows.join("\r\n")
    )
    .into_bytes()
}

fn rows(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|r| (*r).to_owned()).collect()
}

fn codes<'a>(design: &'a Design, code: &str) -> Vec<&'a str> {
    design
        .diagnostics
        .iter()
        .filter(|d| d.code == code)
        .map(|d| d.message.as_str())
        .collect()
}

/// The sheet `Top.SchDoc` places what `file` names, in a project with `A`, `B` and `Top`.
fn placing(file: &str) -> Design {
    let top = sheet(&rows(&[
        "|RECORD=15|UNIQUEID=CHAAAAAA|LOCATION.X=10|LOCATION.Y=100|XSIZE=50|YSIZE=50",
        "|RECORD=32|OWNERINDEX=1|TEXT=CH1",
        &format!("|RECORD=33|OWNERINDEX=1|TEXT={file}"),
        "|RECORD=16|OWNERINDEX=1|NAME=IN|SIDE=0|DISTANCEFROMTOP=1",
    ]));
    let child = sheet(&rows(&[
        "|RECORD=18|NAME=IN|WIDTH=10|LOCATION.X=1|LOCATION.Y=1",
    ]));
    read_project_with(
        "p.PrjPcb",
        b"[Design]\nHierarchyMode=2\n[Document1]\nDocumentPath=A.SchDoc\n\
          [Document2]\nDocumentPath=B.SchDoc\n[Document3]\nDocumentPath=Top.SchDoc\n",
        |path| {
            Ok(if path == "Top.SchDoc" {
                top.clone()
            } else {
                child.clone()
            })
        },
    )
}

/// The sheets that have a parent.
fn placed(design: &Design) -> Vec<&str> {
    let schematic = design.schematic.as_ref().unwrap();
    let placed = schematic.instances.iter().filter(|i| i.parent.is_some());
    placed
        .map(|i| schematic.sheets[i.sheet].name.as_str())
        .collect()
}

#[test]
fn a_sheet_symbol_places_every_file_of_its_list() {
    for list in ["A.SchDoc;B.SchDoc", " a.schdoc ; B.SchDoc;;A.SchDoc"] {
        let design = placing(list);
        let schematic = design.schematic.as_ref().unwrap();
        assert_eq!(schematic.sheets[0].name, "Top", "{list}");
        assert_eq!(placed(&design), ["A", "B"], "{list}");
        // Their ports lead to the entries of the symbol.
        for child in &schematic.sheets[1..] {
            assert_eq!(child.labels[0].kind, LabelKind::Hierarchical);
        }
        // One of the two symbols is drawn, with the text of the file.
        let [first, second] = &schematic.sheets[0].sheet_symbols[..] else {
            panic!("{:?}", schematic.sheets[0].sheet_symbols);
        };
        assert_eq!(first.file_text.as_ref().unwrap().text, list);
        assert!(first.pins[0].text.visible);
        assert!(!second.file_text.as_ref().unwrap().visible);
        assert!(!second.name_text.as_ref().unwrap().visible);
        assert!(!second.pins[0].text.visible);
        assert_ne!(first.uid, second.uid);
        assert_eq!(codes(&design, "altium.project.missing-sheet"), [""; 0]);
    }
}

#[test]
fn a_file_that_is_not_in_the_project_is_named() {
    for (file, sheets, missing) in [
        ("Z.SchDoc", &[][..], "Z.SchDoc"),
        ("A", &[], "A"),
        ("A.SchDoc;Z.SchDoc", &["A"], "Z.SchDoc"),
    ] {
        let design = placing(file);
        assert_eq!(placed(&design), sheets, "{file}");
        let found = codes(&design, "altium.project.missing-sheet");
        assert_eq!(found.len(), 1, "{file}: {:?}", design.diagnostics);
        assert!(found[0].ends_with(&format!(": {missing}")), "{found:?}");
    }
}

/// Two documents whose names differ in case only are two where the disk has two, and one where
/// both names open one file.
#[test]
fn documents_that_differ_in_case_are_told_apart_by_loading() {
    let top = sheet(&rows(&[
        "|RECORD=15|UNIQUEID=CHAAAAAA|XSIZE=50|YSIZE=50",
        "|RECORD=33|OWNERINDEX=1|TEXT=Power.SchDoc",
        "|RECORD=15|UNIQUEID=CHBBBBBB|LOCATION.X=99|XSIZE=50|YSIZE=50",
        "|RECORD=33|OWNERINDEX=3|TEXT=power.SchDoc",
    ]));
    let project = b"[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Power.SchDoc\n\
                    [Document3]\nDocumentPath=power.SchDoc\n";
    let text = |t: &str| sheet(&[format!("|RECORD=4|TEXT={t}")]);
    let read = |second: Result<Vec<u8>, String>| {
        read_project_with("p.PrjPcb", project, |path| match path {
            "Top.SchDoc" => Ok(top.clone()),
            "Power.SchDoc" => Ok(text("one")),
            _ => second.clone(),
        })
    };
    let shown = |design: &Design| -> Vec<String> {
        let schematic = design.schematic.as_ref().unwrap();
        let children = schematic.instances.iter().filter(|i| i.parent.is_some());
        children
            .map(|i| schematic.sheets[i.sheet].texts[0].text.clone())
            .collect()
    };
    let two = read(Ok(text("two")));
    assert_eq!(shown(&two), ["one", "two"]);
    for same in [Ok(text("one")), Err("no such file".to_owned())] {
        let one = read(same);
        assert_eq!(one.schematic.as_ref().unwrap().sheets.len(), 2);
        assert_eq!(shown(&one), ["one", "one"]);
        assert_eq!(codes(&one, "altium.project.missing-document"), [""; 0]);
    }
}

/// A sheet symbol repeated over `channels`, with `entries` repeated entries.
fn repeated(channels: usize, entries: usize) -> Vec<u8> {
    let mut rows = vec![
        "|RECORD=15|UNIQUEID=CHAAAAAA|XSIZE=50|YSIZE=50".to_owned(),
        format!("|RECORD=32|OWNERINDEX=1|TEXT=Repeat(C,1,{channels})"),
        "|RECORD=33|OWNERINDEX=1|TEXT=Child.SchDoc".to_owned(),
    ];
    rows.extend(
        (0..entries)
            .map(|i| format!("|RECORD=16|OWNERINDEX=1|NAME=Repeat(E{i})|DISTANCEFROMTOP={i}")),
    );
    sheet(&rows)
}

#[test]
fn copied_sheet_entries_are_bounded_for_the_project() {
    let read = |bytes: &[u8]| {
        read_project_with(
            "p.PrjPcb",
            b"[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Top2.SchDoc\n",
            |_| Ok(bytes.to_vec()),
        )
    };
    let entries = |design: &Design| -> usize {
        let sheets = &design.schematic.as_ref().unwrap().sheets;
        let symbols = sheets.iter().flat_map(|s| &s.sheet_symbols);
        symbols.map(|s| s.pins.len()).sum()
    };
    let design = read(&repeated(1024, 800));
    assert!(entries(&design) <= 262_144, "{}", entries(&design));
    assert_eq!(codes(&design, "altium.sch.repeat-limit").len(), 2);
    // Each fits, both do not.
    let design = read(&repeated(1024, 80));
    assert_eq!(entries(&design), 1024 * 80 + 80);
    assert_eq!(codes(&design, "altium.sch.repeat-limit").len(), 1);
    // A large real one.
    let design = read(&repeated(64, 50));
    assert_eq!(entries(&design), 2 * 64 * 50);
    assert_eq!(codes(&design, "altium.sch.repeat-limit"), [""; 0]);
}

#[test]
fn designators_of_repeated_sheets_are_bounded() {
    let project = b"[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Child.SchDoc\n";
    let child = |parts: usize| {
        let parts = (0..parts).flat_map(|i| {
            [
                format!("|RECORD=1|LIBREFERENCE=R|UNIQUEID=R{i:07}"),
                format!(
                    "|RECORD=34|OWNERINDEX={}|TEXT=R{i}|NAME=Designator",
                    1 + 2 * i
                ),
            ]
        });
        sheet(&parts.collect::<Vec<_>>())
    };
    let read = |top: Vec<u8>, child: Vec<u8>| {
        read_project_with("p.PrjPcb", project, |path| {
            Ok(if path == "Top.SchDoc" {
                top.clone()
            } else {
                child.clone()
            })
        })
    };
    let count = |design: &Design| -> usize {
        let sheets = &design.schematic.as_ref().unwrap().sheets;
        let symbols = sheets.iter().flat_map(|s| &s.symbols);
        symbols.map(|s| s.instance_designators.len()).sum()
    };
    let design = read(repeated(1024, 0), child(1100));
    assert_eq!(count(&design), 1_000_000);
    assert_eq!(codes(&design, "altium.sch.repeat-limit").len(), 1);
    let design = read(repeated(64, 0), child(100));
    assert_eq!(count(&design), 6400);
    assert_eq!(codes(&design, "altium.sch.repeat-limit"), [""; 0]);
}

#[test]
fn very_many_project_parameters_reach_the_sheets_in_linear_time() {
    use std::fmt::Write as _;
    let mut project = String::from("[Document1]\nDocumentPath=A.SchDoc\n");
    for i in 0..20_000 {
        write!(project, "[Parameter{i}]\nName=P{i}\nValue=1\n").unwrap();
    }
    let bytes = sheet(&rows(&["|RECORD=41|NAME=p7|TEXT=own"]));
    let started = std::time::Instant::now();
    let design = read_project_with("p.PrjPcb", project.as_bytes(), |_| Ok(bytes.clone()));
    let elapsed = started.elapsed();
    let title = &design.schematic.as_ref().unwrap().sheets[0].title_block;
    assert_eq!(title["p7"], "own");
    assert!(!title.contains_key("P7") && title.contains_key("P19999"));
    // Before, about 17 s.
    assert!(elapsed.as_secs() < 8, "{elapsed:?}");
}

#[test]
fn a_variant_that_names_no_part_says_so() {
    let top = sheet(&rows(&[
        "|RECORD=15|UNIQUEID=CHAAAAAA|XSIZE=50|YSIZE=50",
        "|RECORD=32|OWNERINDEX=1|TEXT=CH1",
        "|RECORD=33|OWNERINDEX=1|TEXT=Child.SchDoc",
        "|RECORD=15|UNIQUEID=CHBBBBBB|LOCATION.X=99|XSIZE=50|YSIZE=50",
        "|RECORD=32|OWNERINDEX=4|TEXT=CH2",
        "|RECORD=33|OWNERINDEX=4|TEXT=Child.SchDoc",
    ]));
    let child = sheet(&rows(&[
        "|RECORD=1|LIBREFERENCE=R|UNIQUEID=RRRRRRRR",
        "|RECORD=34|OWNERINDEX=1|TEXT=R1|NAME=Designator",
    ]));
    let read = |part: &str, with_child: bool| {
        let project = format!(
            "[Document1]\nDocumentPath=Top.SchDoc\n[Document2]\nDocumentPath=Child.SchDoc\n\
             [ProjectVariant1]\nDescription=Lite\nVariation1=Designator={part}|Kind=1\n"
        );
        read_project_with("p.PrjPcb", project.as_bytes(), |path| match path {
            "Top.SchDoc" => Ok(top.clone()),
            _ if with_child => Ok(child.clone()),
            _ => Err("no such file".to_owned()),
        })
    };
    let code = "altium.project.variant-part";
    // The parts are R1_CH1 and R1_CH2.
    let design = read("R1", true);
    let found = codes(&design, code);
    assert_eq!(found.len(), 1, "{:?}", design.diagnostics);
    assert!(found[0].ends_with(": R1 in Lite"), "{found:?}");
    assert_eq!(codes(&read("R1_CH2", true), code), [""; 0]);
    // A part can be on a sheet that is missing.
    assert_eq!(codes(&read("R1", false), code), [""; 0]);
}

#[test]
fn a_file_that_is_no_project_says_so() {
    let board = std::fs::read("tests/samples/simple.PcbDoc").unwrap();
    for bytes in [&b""[..], &board, b"[Settings]\nA=1\n"] {
        let design = read_project_with("p.PrjPcb", bytes, |_| Err("none".to_owned()));
        assert_eq!(codes(&design, "altium.project.empty").len(), 1);
    }
    let design = read_project_with("p.PrjPcb", b"[Design]\nVersion=1.0\n", |_| {
        Err("none".to_owned())
    });
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
}
