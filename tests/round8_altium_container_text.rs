//! Computed texts: limits of a whole document, and the resolved title block.

use altium_tools::read_schdoc;
use ecad_model::Design;
use ecad_model::schematic::Sheet;

fn sheet(rows: &[String]) -> Vec<u8> {
    format!(
        "\u{feff}|HEADER=Version 5.0\r\n|RECORD=31\r\n{}\r\n",
        rows.join("\r\n")
    )
    .into_bytes()
}

fn project(sheet: &[u8]) -> Design {
    altium_tools::read_project_with("p.PrjPcb", b"[Document1]\nDocumentPath=A.SchDoc\n", |_| {
        Ok(sheet.to_vec())
    })
}

fn first(design: &Design) -> &Sheet {
    &design.schematic.as_ref().unwrap().sheets[0]
}

/// 25-byte texts that print one 60 kB parameter.
#[test]
fn the_text_of_a_document_is_bounded() {
    let mut rows = vec![format!(
        "|RECORD=41|NAME=B|TEXT={}|ISHIDDEN=T",
        "x".repeat(60_000)
    )];
    rows.extend((0..3000).map(|_| "|RECORD=4|TEXT==B".to_owned()));
    let design = project(&sheet(&rows));
    let texts = &first(&design).texts;
    let size: usize = texts.iter().map(|t| t.text.len()).sum();
    assert!(size <= 65 << 20, "{size}");
    // The first ones resolve, the rest are as written.
    assert_eq!(texts[0].text.len(), 60_000);
    assert_eq!(texts[2999].text, "=B");
    let limits = design
        .diagnostics
        .iter()
        .filter(|d| d.code == "altium.text.limit");
    assert_eq!(limits.count(), 1, "{:?}", design.diagnostics);
}

/// Texts that look 500 times into a 60 kB expression, which took 3 s for each text.
#[test]
fn a_long_expression_is_read_once() {
    let empty = "''+".repeat(20_000) + "''";
    let many = vec!["B"; 500].join("+");
    let mut rows = vec![
        format!("|RECORD=41|NAME=B|TEXT=={empty}|ISHIDDEN=T"),
        format!("|RECORD=41|NAME=A|TEXT=={many}+'x'|ISHIDDEN=T"),
    ];
    rows.extend((0..100).map(|_| "|RECORD=4|TEXT==A".to_owned()));
    // The same in the fields of a part.
    let part = 1 + 2 + 100;
    rows.push("|RECORD=1|LIBREFERENCE=R".into());
    rows.push(format!("|RECORD=41|OWNERINDEX={part}|NAME=E|TEXT=={empty}"));
    let many = vec!["E"; 500].join("+");
    rows.push(format!("|RECORD=41|OWNERINDEX={part}|NAME=C|TEXT=={many}"));
    rows.extend((0..50).map(|i| format!("|RECORD=41|OWNERINDEX={part}|NAME=F{i}|TEXT==C")));
    let bytes = sheet(&rows);
    let started = std::time::Instant::now();
    let design = read_schdoc("A.SchDoc", &bytes).unwrap();
    let elapsed = started.elapsed();
    assert!(first(&design).texts.iter().all(|t| t.text == "x"));
    // Before, over five minutes.
    assert!(elapsed.as_secs() < 30, "{elapsed:?}");
}

#[test]
fn the_title_block_holds_the_resolved_document_number_and_author() {
    let rows = [
        "|RECORD=41|NAME=DocumentNumber|TEXT==Prefix+'-7'",
        "|RECORD=41|NAME=Prefix|TEXT=DOC",
        "|RECORD=41|NAME=DrawnBy|TEXT=Ada",
        "|RECORD=41|NAME=R\u{e9}vision|TEXT=B",
        "|RECORD=4|TEXT==R\u{c9}VISION",
    ]
    .map(str::to_owned);
    let design = read_schdoc("A.SchDoc", &sheet(&rows)).unwrap();
    let sheet = first(&design);
    assert_eq!(sheet.title_block["document_number"], "DOC-7");
    assert_eq!(sheet.title_block["drawn_by"], "Ada");
    // The parameter as written stays.
    assert_eq!(sheet.title_block["DocumentNumber"], "=Prefix+'-7'");
    assert_eq!(sheet.texts[0].text, "B");
}
