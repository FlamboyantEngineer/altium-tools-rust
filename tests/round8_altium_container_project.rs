//! Projects: which sheets a sheet symbol places, repeated sheets, variants and odd files.

use altium_tools::read_project_with;
use ecad_model::Design;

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
