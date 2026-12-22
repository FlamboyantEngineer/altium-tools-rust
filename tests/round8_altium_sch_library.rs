//! Symbol libraries: parts of one symbol, what they cost and what they report.

use std::io::{Cursor, Write};

use ecad_model::Design;

fn library(rows: &[String]) -> Design {
    let mut data = Vec::new();
    for row in rows {
        data.extend(u32::try_from(row.len() + 1).unwrap().to_le_bytes());
        data.extend(row.as_bytes());
        data.push(0);
    }
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    file.create_storage("/U").unwrap();
    let mut stream = file.create_stream("/U/Data").unwrap();
    stream.write_all(&data).unwrap();
    drop(stream);
    altium_tools::read_schlib("lib.SchLib", &file.into_inner().into_inner()).unwrap()
}

fn strings(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|&r| r.to_owned()).collect()
}

fn messages(d: &Design) -> Vec<(&str, &str)> {
    d.diagnostics
        .iter()
        .map(|g| (g.code.as_str(), g.message.as_str()))
        .collect()
}

#[test]
fn many_parts_do_not_read_the_whole_symbol_again() {
    let mut rows = strings(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=300",
        "|RECORD=2|OWNERPARTID=0|DESIGNATOR=9|NAME=GND",
        "|RECORD=2|OWNERPARTID=256|DESIGNATOR=1|NAME=LAST",
    ]);
    rows.extend((0..20_000).map(|_| "|RECORD=41|NAME=a|TEXT=b".to_owned()));
    let start = std::time::Instant::now();
    let d = library(&rows);
    let took = start.elapsed();
    assert!(took.as_secs() < 20, "{took:?}");
    let sym = &d.symbols[0];
    assert_eq!((sym.unit_count, sym.other_units.len()), (299, 255));
    let names = |unit: usize| -> Vec<&str> {
        let pins = &sym.other_units[unit - 2].pins;
        pins.iter().map(|p| p.name.as_str()).collect()
    };
    assert_eq!(names(2), ["GND"]);
    assert_eq!(names(256), ["GND", "LAST"]);
    let found = messages(&d);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "altium.sch.part-limit");
    assert!(
        found[0].1.starts_with("43 part(s) of 1 symbol(s) not read"),
        "{found:?}"
    );
}

#[test]
fn what_all_parts_share_is_repeated_within_a_budget() {
    let rows = [
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=201".to_owned(),
        format!("|RECORD=28|OWNERPARTID=-1|TEXT={}", "x".repeat(2 << 20)),
    ];
    let d = library(&rows);
    let units = d.symbols[0].other_units.len();
    assert!((1..40).contains(&units), "{units}");
    assert_eq!(messages(&d)[0].0, "altium.sch.part-limit");
}

#[test]
fn unsupported_marks_are_reported_once_on_every_part() {
    let d = library(&strings(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=4",
        "|RECORD=3|OWNERPARTID=2|SYMBOL=26",
        "|RECORD=3|OWNERPARTID=-1|SYMBOL=27",
        "|RECORD=4|OWNERPARTID=2|TEXT=ALU",
        "|RECORD=2|OWNERPARTID=1|DESIGNATOR=1|SYMBOL_INNER=26",
        "|RECORD=2|OWNERPARTID=3|DESIGNATOR=2|SYMBOL_OUTER=99",
        "|RECORD=2|OWNERPARTID=3|DESIGNATOR=3|SYMBOL_OUTER=33",
        // Another display mode is not read, so it is not reported either.
        "|RECORD=3|OWNERPARTID=2|SYMBOL=26|OWNERPARTDISPLAYMODE=1",
    ]));
    assert_eq!(
        messages(&d),
        [
            (
                "altium.sch.unsupported-record",
                "2 record(s) of kind 2 (pin symbol without a drawn shape) not shown"
            ),
            (
                "altium.sch.unsupported-record",
                "2 record(s) of kind 3 (IEEE symbol without a drawn shape) not shown"
            ),
            (
                "altium.sch.display-mode",
                "1 symbol(s) have alternate display modes; only the selected one is read"
            ),
        ]
    );
}

#[test]
fn an_overbar_survives_altium_to_altium() {
    let d = library(&strings(&[
        "|RECORD=1|LIBREFERENCE=U|PARTCOUNT=2",
        r"|RECORD=2|OWNERPARTID=1|DESIGNATOR=1|NAME=EN/F\L\T\_1",
    ]));
    assert_eq!(d.symbols[0].pins[0].name, "EN/~{FLT}_1");
    let options = altium_tools::write::SymbolLibraryOptions::default();
    let written = altium_tools::write::schlib(&d.symbols, &options);
    let spelled = br"EN/F\L\T\_1";
    assert!(written.bytes.windows(spelled.len()).any(|w| w == spelled));
    let again = altium_tools::read_schlib("lib.SchLib", &written.bytes).unwrap();
    assert_eq!(again.symbols[0].pins[0].name, "EN/~{FLT}_1");
}
