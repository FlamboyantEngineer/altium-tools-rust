//! Changing fields of schematic parts in place (AT-ED-6).
#![cfg(feature = "edit")]

mod fixture;

use altium_tools::edit::{
    EditError, FieldChange, FieldConflict, change_fields, change_fields_in_file,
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

    let bar = change_fields(&before, &[change("U?", "Note", None, "a|b")]);
    assert!(matches!(bar, Err(EditError::Unsupported(_))));
    let text = change_fields(b"|HEADER=Protel|WEIGHT=1\r\n", &[]);
    assert!(matches!(text, Err(EditError::Unsupported(_))));
}

/// AT-ED-6.6
#[test]
fn the_file_before_is_kept() {
    let folder = fixture::Fixture::new();
    let path = folder.join("a.SchDoc");
    std::fs::write(&path, sample()).unwrap();
    let nothing = [change("U?", "Value", Some("other"), "x")];
    let nothing = change_fields_in_file(&path, &nothing).unwrap();
    assert_eq!(nothing.backup, None);
    assert!(!folder.join("a.SchDoc.bak").exists());

    let result = change_fields_in_file(&path, &[change("U?", "Note", None, "x")]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), result.bytes);
    // The second change is made in the work of the first, and the backup is still the user's file.
    let again = change_fields_in_file(&path, &[change("U?", "Note", None, "y")]).unwrap();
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
