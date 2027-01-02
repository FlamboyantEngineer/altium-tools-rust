//! Changing fields of schematic parts in place (AT-ED-6).
#![cfg(feature = "edit")]

mod fixture;
mod schdoc;

use schdoc::schdoc;

use altium_tools::edit::{
    EditError, FieldChange, FieldConflict, Keep, change_fields, change_fields_in_file,
};
use altium_tools::read_schdoc;
use ecad_model::schematic::{SchSymbol, Sheet};

fn sample() -> Vec<u8> {
    std::fs::read("tests/samples/simple.SchDoc").unwrap()
}

fn sheet(bytes: &[u8]) -> Sheet {
    let design = read_schdoc("a.SchDoc", bytes).unwrap();
    design.schematic.unwrap().sheets.remove(0)
}

fn change(part: &str, field: &str, was: Option<&str>, text: &str) -> FieldChange {
    FieldChange {
        part: part.to_owned(),
        field: field.to_owned(),
        was: was.map(str::to_owned),
        text: text.to_owned(),
    }
}

/// The text of a field as the file has it.
fn field<'a>(symbol: &'a SchSymbol, name: &str) -> Option<&'a str> {
    let mut found = symbol.fields.iter();
    let found = found.find(|f| f.name.eq_ignore_ascii_case(name));
    found.map(|f| f.text.text.as_str())
}

fn part<'a>(sheet: &'a Sheet, name: &str) -> &'a SchSymbol {
    let mut found = sheet.symbols.iter();
    found.find(|s| s.designator == name).unwrap()
}

/// The sheet without the fields and properties of its parts.
fn rest(sheet: &Sheet) -> String {
    let mut sheet = sheet.clone();
    for symbol in &mut sheet.symbols {
        symbol.fields.clear();
        symbol.properties.clear();
        symbol.value.clear();
    }
    // The time of reading.
    for text in &mut sheet.texts {
        if text.text.ends_with("AM") || text.text.ends_with("PM") {
            text.text.clear();
        }
    }
    format!("{sheet:?}")
}

fn assert_same_rest(name: &str, old: &Sheet, new: &Sheet) {
    let (a, b) = (rest(old), rest(new));
    let at = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    let near = |s: &str| {
        let bytes = &s.as_bytes()[at.saturating_sub(300)..(at + 200).min(s.len())];
        String::from_utf8_lossy(bytes).into_owned()
    };
    assert!(a == b, "{name}:\n{}\n{}", near(&a), near(&b));
}

/// AT-ED-6.1, AT-ED-6.2
#[test]
fn fields_change_and_all_else_stays() {
    let before = sample();
    let changes = [
        change("U?", "comment", Some("SN74AHC1G08DBVR"), "SN74LVC1G08DBVR"),
        change("QGWUWWUG", "Value", Some("100k"), "47 kΩ ±1%"),
        change("QGWUWWUG", "Description", None, "Resistor, 47k"),
        change("U?", "Note", None, "checked"),
    ];
    let result = change_fields(&before, &changes).unwrap();
    assert_eq!(
        (&result.changed[..], &result.added[..]),
        (&[0, 1, 2, 3][..], &[3][..])
    );
    assert_eq!(
        (&result.conflicts[..], &result.already[..]),
        (&[][..], &[][..])
    );

    let (old, new) = (sheet(&before), sheet(&result.bytes));
    assert_same_rest("sample", &old, &new);
    let [r1, u, r2] = &new.symbols[..] else {
        panic!("{}", new.symbols.len())
    };
    assert_eq!(u.value, "SN74LVC1G08DBVR");
    assert_eq!(field(u, "Note"), Some("checked"));
    let note = u.fields.iter().find(|f| f.name == "Note").unwrap();
    assert!(!note.text.visible);
    assert_eq!(field(r1, "Value"), Some("47 kΩ ±1%"));
    assert_eq!(r1.properties["description"], "Resistor, 47k");
    assert_eq!(r2, &old.symbols[2], "the other R? is as before");

    // The same again has nothing to do.
    let again = change_fields(&result.bytes, &[changes[1].clone(), changes[3].clone()]).unwrap();
    assert_eq!(again.already, [0, 1]);
    assert_eq!(again.bytes, result.bytes);
}

fn put_record(data: &mut Vec<u8>, text: &str) {
    data.extend_from_slice(&(text.len() as u32 + 1).to_le_bytes());
    data.extend_from_slice(text.as_bytes());
    data.push(0);
}

/// A sheet of `parts` parts with a designator, a comment and `parameters` parameters each.
fn large_sheet(parts: usize, parameters: usize) -> Vec<u8> {
    use std::fmt::Write as _;

    let mut data = Vec::new();
    let mut put = |text: &str| put_record(&mut data, text);
    put("|HEADER=Protel for Windows - Schematic Capture Binary File Version 5.0|Weight=9");
    put("|RECORD=31");
    let mut records = 1;
    for part in 0..parts {
        put(&format!(
            "|RECORD=1|LibReference=R|OwnerPartId=-1|CurrentPartId=1|PartCount=2|UniqueID=P{part:07}"
        ));
        let owner = format!("|OwnerIndex={records}|OwnerPartId=-1");
        let mut own = format!("|RECORD=34{owner}|Text=R{part}|Name=Designator\n");
        for i in 0..parameters {
            let _ = writeln!(
                own,
                "|RECORD=41{owner}|Text=v{i}|Name=N{i}|UniqueID=V{part:03}{i:04}"
            );
        }
        own.lines().for_each(&mut put);
        records += parameters + 2;
    }
    binary_sheet(&data)
}

fn binary_sheet(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;

    let mut cf = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new())).unwrap();
    let mut stream = cf.create_stream("/FileHeader").unwrap();
    stream.write_all(data).unwrap();
    drop(stream);
    cf.into_inner().into_inner()
}

fn first_component() -> Vec<u8> {
    let mut data = Vec::new();
    put_record(&mut data, "|HEADER=Schematic Capture|Weight=3");
    put_record(&mut data, "|RECORD=1|LibReference=R|UniqueID=FIRST");
    put_record(&mut data, "|RECORD=34|OwnerIndex=0|Text=R1");
    data
}

/// AT-ED-6.1
#[test]
fn a_short_last_record_stops_the_edit() {
    let mut data = first_component();
    put_record(&mut data, "|RECORD=41|OwnerIndex=0|Name=Note|Text=old");
    data.pop();
    let changes = [change("R1", "Note", Some("old"), "new")];
    let result = change_fields(&binary_sheet(&data), &changes);
    assert!(matches!(result, Err(EditError::Damaged(_))));
}

/// AT-ED-6.1
#[test]
fn the_first_component_does_not_own_the_sheet_parameters() {
    let mut data = first_component();
    put_record(&mut data, "|RECORD=41|Name=Revision|Text=sheet");
    let changes = [change("R1", "Revision", None, "part")];
    let result = change_fields(&binary_sheet(&data), &changes).unwrap();
    assert_eq!(result.added, [0]);
    let after = sheet(&result.bytes);
    assert_eq!(after.title_block["Revision"], "sheet");
    assert_eq!(part(&after, "R1").properties["Revision"], "part");
}

/// AT-ED-6.2
#[test]
fn only_distinct_unit_numbers_allow_one_designator() {
    let changes = [change("R1", "Note", None, "both")];
    for number in ["1", "01", "2"] {
        let bytes = schdoc(
            &[
                "|RECORD=1|LibReference=R|UniqueID=FIRST",
                "|RECORD=34|OwnerIndex=0|Text=R1",
                &format!("|RECORD=1|LibReference=R|UniqueID=SECOND|CurrentPartId={number}"),
                "|RECORD=34|OwnerIndex=2|Text=R1",
            ],
            &[],
        );
        let result = change_fields(&bytes, &changes).unwrap();
        let by_id = change_fields(&bytes, &[change("SECOND", "Note", None, "both")]).unwrap();
        assert_eq!(by_id.added, [0]);
        if number == "2" {
            assert_eq!(result.bytes, by_id.bytes);
            assert_eq!(result.added, [0]);
            let after = sheet(&result.bytes);
            assert_eq!(after.symbols.len(), 2);
            for symbol in after.symbols {
                assert_eq!(symbol.properties["Note"], "both");
            }
        } else {
            let after = sheet(&by_id.bytes);
            assert!(!after.symbols[0].properties.contains_key("Note"));
            assert_eq!(after.symbols[1].properties["Note"], "both");
            let ids = vec!["FIRST".to_owned(), "SECOND".to_owned()];
            assert_eq!(result.conflicts, [(0, FieldConflict::SeveralParts(ids))]);
            assert_eq!(result.bytes, bytes);
        }
    }
}

/// AT-ED-6.2
#[test]
fn repeated_ids_and_placeholders_do_not_identify_units_of_one_part() {
    for (target, [first, second], ids) in [
        ("A", ["U1", "U2"], ["A", "A"]),
        ("U?", ["U?", "U?"], ["A", "B"]),
    ] {
        let bytes = schdoc(
            &[
                "|RECORD=1|LibReference=OpAmp|UniqueID=A",
                &format!("|RECORD=34|OwnerIndex=0|Text={first}"),
                &format!(
                    "|RECORD=1|LibReference=OpAmp|UniqueID={}|CurrentPartId=2",
                    ids[1]
                ),
                &format!("|RECORD=34|OwnerIndex=2|Text={second}"),
            ],
            &[],
        );
        let result = change_fields(&bytes, &[change(target, "Note", None, "both")]).unwrap();
        let conflict = FieldConflict::SeveralParts(ids.map(str::to_owned).to_vec());
        assert_eq!(result.conflicts, [(0, conflict)]);
        assert_eq!(result.bytes, bytes);
    }
}

/// AT-ED-6.3: many changes of one sheet are each made on their own part, also one that a change before it added to.
#[test]
fn a_whole_sheet_changes_at_once() {
    let bytes = large_sheet(1_000, 25);
    let mut changes = Vec::new();
    for i in 0..1_000 {
        let part = if i % 2 == 0 {
            format!("R{i}")
        } else {
            format!("P{i:07}")
        };
        changes.push(change(&part, "n3", Some("v3"), &format!("new {i}")));
        changes.push(change(&part, "MPN", None, &format!("first {i}")));
        changes.push(change(&part, "mpn", None, &format!("part {i}")));
    }
    let result = change_fields(&bytes, &changes).unwrap();
    assert_eq!((result.changed.len(), result.added.len()), (3_000, 1_000));
    let sheet = sheet(&result.bytes);
    assert_eq!(sheet.symbols.len(), 1_000);
    for i in [0, 1, 500, 999] {
        let part = part(&sheet, &format!("R{i}"));
        assert_eq!(part.properties["N3"], format!("new {i}"));
        assert_eq!(part.properties["N4"], "v4");
        assert_eq!(part.properties["MPN"], format!("part {i}"));
    }
}

/// AT-ED-6.1: setting another property keeps the two empty fields of a Unicode pair.
#[test]
fn unicode_field_name_and_text_keep_their_native_separators() {
    use std::io::{Cursor, Read as _};

    let name = "T\u{b0}";
    let first = change("U?", name, None, "20\u{b0}C");
    let added = change_fields(&sample(), &[first]).unwrap();
    let next = change("U?", name, Some("20\u{b0}C"), "21\u{b0}C");
    let edited = change_fields(&added.bytes, &[next]).unwrap();
    for (result, pair) in [
        (&added, &b"|%UTF8%Text=20\xc2\xb0C|||Text=20\xb0C|"[..]),
        (&edited, &b"|%UTF8%TEXT=21\xc2\xb0C|||TEXT=21\xb0C|"[..]),
    ] {
        assert_eq!(result.changed, [0]);
        let mut file = cfb::CompoundFile::open(Cursor::new(&result.bytes)).unwrap();
        let mut data = Vec::new();
        file.open_stream("/FileHeader")
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        for expected in [pair, b"|%UTF8%Name=T\xc2\xb0|||Name=T\xb0|"] {
            assert!(data.windows(expected.len()).any(|w| w == expected));
        }
    }
}

/// AT-ED-6.3
#[test]
fn what_was_changed_meanwhile_stays() {
    let theirs = [change("U?", "Comment", None, "THEIRS")];
    let now = change_fields(&sample(), &theirs).unwrap().bytes;
    let ours = [
        change("U?", "Comment", Some("SN74AHC1G08DBVR"), "OURS"),
        change("U?", "Package", Some("SOT-23-5"), "SC-70-5"),
        change("U?", "Voltage", Some("3V"), "5V"),
        change("U?", "Voltage", Some(""), "5V"),
    ];
    let result = change_fields(&now, &ours).unwrap();
    assert_eq!(result.changed, [1, 3]);
    let changed = |now: Option<&str>| FieldConflict::Changed {
        now: now.map(str::to_owned),
    };
    assert_eq!(
        result.conflicts,
        [(0, changed(Some("THEIRS"))), (2, changed(None))]
    );
    let new = sheet(&result.bytes);
    assert_eq!(part(&new, "U?").value, "THEIRS");
    assert_eq!(field(part(&new, "U?"), "Package"), Some("SC-70-5"));
}

/// AT-ED-6.4
#[test]
fn a_comment_that_refers_to_a_parameter_changes_that_one() {
    let id = "QGWUWWUG";
    let refer = [change(id, "Comment", None, "=Value")];
    let start = change_fields(&sample(), &refer).unwrap().bytes;
    let resistor = |bytes: &[u8]| {
        let symbols = sheet(bytes).symbols;
        symbols
            .into_iter()
            .find(|s| s.uid.as_deref() == Some(id))
            .unwrap()
    };

    let through = change_fields(&start, &[change(id, "Comment", Some("100k"), "22k")]).unwrap();
    assert_eq!(through.changed, [0]);
    let symbol = resistor(&through.bytes);
    assert_eq!(
        (symbol.value.as_str(), field(&symbol, "Value")),
        ("22k", Some("22k"))
    );

    let itself = [change(id, "Comment", Some("=Value"), "22k")];
    let symbol = resistor(&change_fields(&start, &itself).unwrap().bytes);
    assert_eq!(
        (symbol.value.as_str(), field(&symbol, "Value")),
        ("22k", Some("100k"))
    );
}

/// AT-ED-6.5
#[test]
fn what_cannot_be_changed_is_explained() {
    let before = sample();
    let result = change_fields(
        &before,
        &[
            change("R?", "Value", None, "1k"),
            change("R9", "Value", None, "1k"),
            change("U?", "Designator", None, "U1"),
        ],
    )
    .unwrap();
    let ids = ["QGWUWWUG", "AGWVDZNH"].map(str::to_owned).to_vec();
    assert_eq!(
        result.conflicts,
        [
            (0, FieldConflict::SeveralParts(ids)),
            (1, FieldConflict::NoPart),
            (2, FieldConflict::Fixed)
        ]
    );
    assert_eq!(result.bytes, before);

    let bar = change_fields(&before, &[change("U?", "No|te", None, "a")]);
    assert!(matches!(bar, Err(EditError::Unsupported(_))));
    let text = change_fields(b"|HEADER=Protel|WEIGHT=1\r\n", &[]);
    assert!(matches!(text, Err(EditError::Unsupported(_))));
}

#[test]
fn pipe_in_a_parameter_is_data_and_cannot_start_a_new_property() {
    let value = "Ž Ω|OwnerIndex=77||¦|";
    let first = change_fields(&sample(), &[change("U?", "Note", None, value)]).unwrap();
    assert_eq!(field(part(&sheet(&first.bytes), "U?"), "Note"), Some(value));
    let changed = change_fields(&first.bytes, &[change("U?", "Note", Some(value), "A|B")]).unwrap();
    assert_eq!(changed.conflicts, []);
    assert_eq!(
        field(part(&sheet(&changed.bytes), "U?"), "Note"),
        Some("A|B")
    );
}

/// AT-ED-6.6
#[test]
fn the_file_before_is_kept() {
    let folder = fixture::Fixture::new();
    let path = folder.join("a.SchDoc");
    std::fs::write(&path, sample()).unwrap();
    let nothing = [change("U?", "Value", Some("other"), "x")];
    let nothing = change_fields_in_file(&path, &nothing, Keep::Beside).unwrap();
    assert_eq!(nothing.backup, None);
    assert!(!folder.join("a.SchDoc.bak").exists());

    let result =
        change_fields_in_file(&path, &[change("U?", "Note", None, "x")], Keep::Beside).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), result.bytes);
    // The second change is made in the work of the first, and the backup is still the user's file.
    let again =
        change_fields_in_file(&path, &[change("U?", "Note", None, "y")], Keep::Beside).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), again.bytes);
    let backup = folder.join("a.SchDoc.bak");
    assert_eq!(std::fs::read(&backup).unwrap(), sample());
    assert_eq!(
        [result.backup, again.backup],
        [Some(backup.clone()), Some(backup)]
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
}

/// Changes and adds a field of every part of the sheets in the folder `ALTIUM_SHEETS`.
#[test]
#[ignore = "needs schematics"]
fn sheets() {
    let folder = std::env::var("ALTIUM_SHEETS").expect("ALTIUM_SHEETS names a folder");
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let old = sheet(&bytes);
        let parts: Vec<&SchSymbol> = old.symbols.iter().filter(|s| s.uid.is_some()).collect();
        let id = |s: &SchSymbol| s.uid.clone().unwrap();
        let mut changes: Vec<_> = parts
            .iter()
            .map(|s| change(&id(s), "Comment", None, "TEST"))
            .collect();
        changes.extend(
            parts
                .iter()
                .map(|s| change(&id(s), "Extra field", None, "µ and Ω")),
        );
        let result = match change_fields(&bytes, &changes) {
            Ok(result) => result,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        let new = sheet(&result.bytes);
        assert_same_rest(&name, &old, &new);
        for (i, c) in &result.conflicts {
            println!("{name}: {:?} {c:?}", changes[*i]);
        }
        let done = |i: usize| result.changed.contains(&i);
        for (i, was) in parts.iter().enumerate() {
            let now = new.symbols.iter().find(|s| s.uid == was.uid).unwrap();
            assert!(!done(i) || now.value == "TEST", "{name}: {}", now.value);
            let extra = field(now, "Extra field");
            assert!(!done(parts.len() + i) || extra == Some("µ and Ω"), "{name}");
        }
        println!(
            "{name}: {} parts, {} changes",
            parts.len(),
            result.changed.len()
        );
    }
}

/// AT-ED-5.9, AT-ED-6.6: a folder with versions of its own gets no backups.
#[test]
fn a_sheet_changes_without_a_backup() {
    let dir = fixture::Fixture::new();
    let path = dir.join("a.SchDoc");
    std::fs::write(&path, sample()).unwrap();
    let changes = [change("U?", "Note", None, "x")];
    let result = change_fields_in_file(&path, &changes, Keep::Nothing).unwrap();
    assert_eq!(result.backup, None);
    assert!(std::fs::read(&path).unwrap() == result.bytes);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}
