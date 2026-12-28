//! Which files a project is made of, and which of them its design came from.

mod fixture;
mod source;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use altium_tools::project::{
    BoardChoice, NetScope, OpenedProject, ProjectDocuments, ProjectOptions, open_project,
    project_documents, read_project_from,
};
use altium_tools::{DocumentTime, FileKind, ReadOptions, read_any};
use ecad_model::files::Folder;
use fixture::Fixture;

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/samples/{name}")).unwrap()
}

fn options() -> ProjectOptions {
    ProjectOptions {
        read: ReadOptions {
            time: DocumentTime {
                date: "1/1/2026".into(),
                time: "12:00:00 PM".into(),
            },
            ..ReadOptions::default()
        },
        board: BoardChoice::First,
    }
}

fn manifest(documents: &[&str]) -> Vec<u8> {
    let sections = documents.iter().enumerate();
    let sections = sections.map(|(i, d)| format!("[Document{}]\nDocumentPath={d}\n", i + 1));
    sections.collect::<String>().into_bytes()
}

/// Opens a project whose files are samples by their kind, except `odd`. Gives what was loaded too.
fn open(
    documents: &[&str],
    options: &ProjectOptions,
    odd: impl Fn(&str) -> Option<Result<Vec<u8>, String>>,
) -> (OpenedProject, Vec<String>) {
    let mut loaded = Vec::new();
    let opened = source::open("p.PrjPcb", &manifest(documents), options, |path| {
        loaded.push(path.to_owned());
        odd(path).unwrap_or_else(|| {
            Ok(match FileKind::of(path) {
                Some(FileKind::Board) => sample("simple.PcbDoc"),
                Some(FileKind::Sheet | FileKind::SheetTemplate) => sample("simple.SchDoc"),
                _ => Vec::new(),
            })
        })
    });
    (opened, loaded)
}

/// AT-PRJ-2.5, AT-PRJ-7.1
#[test]
fn the_board_is_the_first_one_and_the_second_is_not_loaded() {
    let (opened, loaded) = open(
        &["Boards\\Z.PcbDoc", "A.PcbDoc", "Top.SchDoc"],
        &options(),
        |_| None,
    );
    assert_eq!(
        opened
            .loaded
            .design
            .board
            .as_ref()
            .unwrap()
            .components
            .len(),
        3
    );
    assert_eq!(opened.documents.board.as_deref(), Some("Boards/Z.PcbDoc"));
    assert_eq!(opened.documents.other_boards, ["A.PcbDoc"]);
    assert_eq!(loaded, ["Boards/Z.PcbDoc", "Top.SchDoc"]);
    let codes: Vec<_> = opened
        .loaded
        .design
        .diagnostics
        .iter()
        .map(|d| &*d.code)
        .collect();
    assert!(codes.contains(&"altium.project.extra-board"), "{codes:?}");
    assert!(!codes.contains(&"altium.project.missing-document"));
}

/// AT-PRJ-7.1
#[test]
fn a_board_that_does_not_read_gives_way_to_the_next() {
    let documents = ["Gone.PcbDoc", "Bad.PcbDoc", "Good.PcbDoc"];
    let (opened, _) = open(&documents, &options(), |path| match path {
        "Gone.PcbDoc" => Some(Err("no such file".into())),
        "Bad.PcbDoc" => Some(Ok(b"not a board".to_vec())),
        _ => None,
    });
    assert!(opened.loaded.design.board.is_some());
    assert_eq!(opened.documents.board.as_deref(), Some("Good.PcbDoc"));
    assert_eq!(opened.documents.missing, ["Gone.PcbDoc"]);
    assert_eq!(opened.documents.unreadable, ["Bad.PcbDoc"]);
    assert_eq!(opened.documents.other_boards, [""; 0]);
    let source = &opened.loaded.design.source;
    assert_eq!(source.board_file.as_deref(), Some("Good.PcbDoc"));
}

/// AT-PRJ-7.1
#[test]
fn every_document_is_told_by_its_use() {
    let documents = [
        "Top.SchDoc",
        "Frame.SchDot",
        "Main.PcbDoc",
        "p.Annotation",
        "Bus.Harness",
        "Lib\\Parts.PcbLib",
        "Lib\\Parts.SchLib",
        "Fabrication.OutJob",
    ];
    let (opened, loaded) = open(&documents, &options(), |_| None);
    let used: Vec<&str> = opened.documents.used().collect();
    let expected = [
        "Main.PcbDoc",
        "Top.SchDoc",
        "Frame.SchDot",
        "p.Annotation",
        "Bus.Harness",
    ];
    assert_eq!(used, expected);
    assert_eq!(
        loaded.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(expected)
    );
    assert_eq!(
        opened.documents.libraries,
        ["Lib/Parts.PcbLib", "Lib/Parts.SchLib"]
    );
    // The list without reading is the same one.
    let listed = project_documents(&manifest(&documents), |path| Some(path.to_owned()));
    assert_eq!(listed, opened.documents);
}

/// AT-PRJ-1.2
#[test]
fn equal_bytes_only_merge_spellings_of_the_same_path() {
    let paths = ["A.SchDoc", "a.SchDoc", "B.SchDoc", "b.SchDoc", "B.schdoc"];
    let (opened, loaded) = open(&paths, &options(), |path| {
        let label = match path {
            "a.SchDoc" => "Y",
            "B.SchDoc" => "Z",
            _ => "X",
        };
        let sheet = format!("|HEADER=Schematic Capture\n|RECORD=31\n|RECORD=25|TEXT={label}\n");
        Some(Ok(sheet.into_bytes()))
    });
    assert_eq!(loaded, paths);
    assert_eq!(opened.documents.sheets, paths[..4]);
    assert_eq!(opened.loaded.design.schematic.unwrap().sheets.len(), 4);
}

/// AT-PRJ-7.2
#[test]
fn listed_files_have_the_names_of_the_caller() {
    // Windows finds both spellings, and both are one file.
    let project = manifest(&["Sheets\\Top.SchDoc", "SHEETS/top.schdoc", "Gone.PcbDoc"]);
    let there = ["sheets/top.schdoc"];
    let found = project_documents(&project, |path| {
        let mut there = there.iter();
        let file = there.find(|f| f.eq_ignore_ascii_case(path))?;
        Some(format!("designs/{file}"))
    });
    assert_eq!(found.sheets, ["designs/sheets/top.schdoc"]);
    assert_eq!(found.missing, ["Gone.PcbDoc"]);
    assert_eq!(found.board, None);
    // Elsewhere they can be two.
    let two = project_documents(&project, |path| Some(path.to_owned()));
    assert_eq!(two.sheets, ["Sheets/Top.SchDoc", "SHEETS/top.schdoc"]);
    assert_eq!(
        project_documents(b"", |p| Some(p.to_owned())),
        ProjectDocuments::default()
    );
}

/// AT-PRJ-7.3
#[test]
fn an_outline_loads_no_board() {
    let outline = ProjectOptions {
        board: BoardChoice::None,
        ..options()
    };
    let (opened, loaded) = open(
        &["Main.PcbDoc", "main.PcbDoc", "Top.SchDoc"],
        &outline,
        |_| None,
    );
    assert_eq!(loaded, ["Top.SchDoc"]);
    assert!(opened.loaded.design.board.is_none());
    assert_eq!(opened.documents.board.as_deref(), Some("Main.PcbDoc"));
    assert_eq!(opened.loaded.design.schematic.unwrap().sheets.len(), 1);
}

/// AT-PRJ-7.4
#[test]
fn a_source_can_lend_its_files() {
    let project = manifest(&["Main.PcbDoc", "Top.SchDoc"]);
    let named = |(name, bytes): (&str, Vec<u8>)| (name.to_owned(), bytes);
    let files = [
        ("p.PrjPcb", project),
        ("Main.PcbDoc", sample("simple.PcbDoc")),
        ("Top.SchDoc", sample("simple.SchDoc")),
    ];
    let mut lent = BTreeMap::from(
        files
            .map(named)
            .map(|(name, bytes)| (name, Arc::new(bytes))),
    );
    let mut copied = |path: &str| Ok(lent.get(path).map(|bytes| bytes.to_vec()));
    let copied = read_project_from("p.PrjPcb", &options(), &mut copied).unwrap();
    let lent = read_project_from("p.PrjPcb", &options(), &mut lent).unwrap();
    assert_eq!(lent, copied);
}

/// AT-PRJ-7.5, AT-PRJ-7.6
#[test]
fn a_source_holds_the_files_by_their_whole_paths() {
    let project = manifest(&["Main.PcbDoc", "..\\Shared\\Top.SchDoc", "Gone.SchDoc"]);
    for root in ["work/", "/work/", "C:/work/"] {
        let path = |rel: &str| format!("{root}{rel}");
        let name = path("amp/p.PrjPcb");
        let mut files = BTreeMap::from([
            (name.clone(), project.clone()),
            (path("amp/Main.PcbDoc"), sample("simple.PcbDoc")),
            (path("Shared/Top.SchDoc"), sample("simple.SchDoc")),
        ]);
        let opened = open_project(&name, &options(), &mut files).unwrap();
        let documents = &opened.documents;
        assert_eq!(documents.board, Some(path("amp/Main.PcbDoc")));
        let design = &opened.loaded.design;
        assert_eq!(design.source.board_file, documents.board);
        assert_eq!(design.source.file_name, "p.PrjPcb");
        assert_eq!(documents.sheets, [path("Shared/Top.SchDoc")]);
        let sheets = &design.schematic.as_ref().unwrap().sheets;
        assert_eq!(sheets[0].file_name, documents.sheets[0]);
        assert_eq!(documents.missing, [path("amp/Gone.SchDoc")]);
        let mut read: BTreeSet<&str> = documents.used().collect();
        read.insert(&name);
        assert_eq!(opened.loaded.read, Vec::from_iter(read));
        assert_eq!(opened.loaded.missing, documents.missing);
        let missing = design.diagnostics.iter();
        let missing: Vec<_> = missing
            .filter(|d| d.code == "altium.project.missing-document")
            .map(|d| d.file.as_deref())
            .collect();
        assert_eq!(missing, [Some(&*path("amp/Gone.SchDoc"))]);
    }
}

/// AT-PRJ-2.4, AT-PRJ-2.8
#[test]
fn a_file_that_cannot_be_read_says_why() {
    let open = |locked: &'static str| {
        let mut files = move |path: &str| -> io::Result<Option<Vec<u8>>> {
            if path == locked {
                return Err(io::Error::other("in use"));
            }
            Ok((path == "x/p.PrjPcb").then(|| manifest(&["A.PcbDoc"])))
        };
        open_project("x/p.PrjPcb", &options(), &mut files)
    };
    let opened = open("x/A.PcbDoc").unwrap();
    let design = &opened.loaded.design;
    let notes = design.diagnostics.iter();
    let notes: Vec<_> = notes.map(|d| (d.file.as_deref(), &*d.message)).collect();
    let expected = "The document cannot be loaded: in use";
    assert_eq!(notes, [(Some("x/A.PcbDoc"), expected)]);
    assert_eq!(design.source.board_file, None);
    let error = open("x/p.PrjPcb").unwrap_err();
    assert_eq!(error.to_string(), "cannot read x/p.PrjPcb: in use");
    assert!(
        std::error::Error::source(&error).is_some_and(<dyn std::error::Error>::is::<io::Error>)
    );
    // A path that leads nowhere names itself, on disk too.
    let error = altium_tools::read_project("no/such/p.PrjPcb".as_ref()).unwrap_err();
    assert!(error.to_string().contains("p.PrjPcb"), "{error}");
}

/// AT-PRJ-2.3, AT-PRJ-7.5
#[test]
fn a_folder_and_a_map_give_the_same_project() {
    let folder = Fixture::new();
    let project = manifest(&["Main.PcbDoc", "Sheets\\Top.SchDoc", "Gone.SchDoc"]);
    std::fs::create_dir_all(folder.join("sheets")).unwrap();
    std::fs::write(folder.join("p.PrjPcb"), &project).unwrap();
    std::fs::write(folder.join("MAIN.pcbdoc"), sample("simple.PcbDoc")).unwrap();
    std::fs::write(folder.join("sheets/Top.SchDoc"), sample("simple.SchDoc")).unwrap();
    let mut on_disk = Folder::new(folder.to_path_buf()).ignoring_case();
    let mut held = BTreeMap::from([
        ("p.PrjPcb".to_owned(), project),
        ("Main.PcbDoc".to_owned(), sample("simple.PcbDoc")),
        ("Sheets/Top.SchDoc".to_owned(), sample("simple.SchDoc")),
    ]);
    let on_disk = read_project_from("p.PrjPcb", &options(), &mut on_disk).unwrap();
    let held = read_project_from("p.PrjPcb", &options(), &mut held).unwrap();
    assert_eq!(on_disk, held);
    assert_eq!(held.missing, ["Gone.SchDoc"]);
    let sheet = &held.design.schematic.as_ref().unwrap().sheets[0];
    assert!(sheet.texts.iter().any(|t| t.text == "1/1/2026"));
}

/// AT-PRJ-2.5, AT-PRJ-7.3
#[test]
fn a_named_board_is_the_one_that_is_read() {
    let documents = ["Boards\\Main.PcbDoc", "Boards\\Jig.PcbDoc", "Top.SchDoc"];
    let choice = |name: &str| ProjectOptions {
        board: BoardChoice::Named(name.to_owned()),
        ..options()
    };
    for name in ["Boards/Jig.PcbDoc", "boards\\jig.pcbdoc"] {
        let (opened, loaded) = open(&documents, &choice(name), |_| None);
        assert_eq!(loaded, ["Boards/Jig.PcbDoc", "Top.SchDoc"]);
        assert_eq!(opened.documents.board.as_deref(), Some("Boards/Jig.PcbDoc"));
        assert_eq!(opened.documents.other_boards, ["Boards/Main.PcbDoc"]);
        let design = &opened.loaded.design;
        let board_file = design.source.board_file.as_deref();
        assert_eq!(board_file, Some("Boards/Jig.PcbDoc"));
        assert!(design.board.is_some());
        // The caller knows of the other one.
        let mut codes = design.diagnostics.iter().map(|d| &*d.code);
        assert!(codes.all(|code| code != "altium.project.extra-board"));
    }
    let (opened, loaded) = open(&documents, &choice("Jig.PcbDoc"), |_| None);
    assert_eq!(loaded, ["Top.SchDoc"]);
    assert!(opened.loaded.design.board.is_none());
    assert_eq!(opened.documents.board, None);
    let mut notes = opened.loaded.design.diagnostics.iter();
    let note = notes.find(|d| d.code == "altium.project.board-not-listed");
    assert_eq!(note.unwrap().items, ["Jig.PcbDoc"]);
}

/// AT-PRJ-2.11
#[test]
fn a_note_names_the_document_it_is_about() {
    let odd = |path: &str| {
        let text = "|HEADER=Protel for Windows - Schematic Capture Ascii File Version 5.0\n\
                    |RECORD=31\n|RECORD=3\n";
        (path == "B.SchDoc").then(|| Ok(text.as_bytes().to_vec()))
    };
    let (opened, _) = open(&["A.SchDoc", "B.SchDoc"], &options(), odd);
    let notes = opened.loaded.design.diagnostics.iter();
    let notes = notes.filter(|d| d.code == "altium.sch.unsupported-record");
    let notes: Vec<_> = notes.map(|d| (d.file.as_deref(), d.count)).collect();
    assert_eq!(notes, [(Some("B.SchDoc"), Some(1))]);
}

/// AT-PRJ-3.1, AT-PRJ-7.7
#[test]
fn the_project_and_its_net_scope_are_told() {
    let mut project = manifest(&["Top.SchDoc"]);
    project.extend(b"[Parameter1]\nName=Rev\nValue=B\n");
    let load = |_: &str| Ok(sample("simple.SchDoc"));
    let opened = source::open("p.PrjPcb", &project, &options(), load);
    assert_eq!(opened.project.parameters["Rev"], "B");
    assert_eq!(opened.project.net_scope, NetScope::Automatic);
    assert_eq!(opened.net_scope, Some(NetScope::Hierarchical));
    let (board_only, _) = open(&["A.PcbDoc"], &options(), |_| None);
    assert_eq!(board_only.net_scope, None);
}

/// AT-LIM-1.1
#[test]
fn the_kind_of_a_file_is_in_its_name() {
    for kind in FileKind::ALL {
        let name = format!("a.b/x.{}", kind.extension());
        assert_eq!(FileKind::of(&name), Some(kind));
        assert_eq!(FileKind::of(&name.to_ascii_uppercase()), Some(kind));
        // The reader of single files takes exactly those that hold a design of their own.
        let unsupported = matches!(read_any(&name, b""), Err(altium_tools::Error::Unsupported));
        assert_eq!(unsupported, !kind.is_design(), "{name}");
    }
    for other in ["PcbDoc", "x.PcbDoc/readme", "x.PcbDoc.bak", ""] {
        assert_eq!(FileKind::of(other), None, "{other}");
    }
}

/// AT-LIM-1.1, AT-LIM-1.5
#[test]
fn a_file_without_a_name_is_known_by_what_is_in_it() {
    let kinds = [
        ("simple.PcbDoc", FileKind::Board),
        ("simple.SchDoc", FileKind::Sheet),
        ("Simple.PcbLib", FileKind::FootprintLibrary),
        ("simple.SchLib", FileKind::SymbolLibrary),
        ("simple-proj.PrjPcb", FileKind::Project),
    ];
    for (file, kind) in kinds {
        let bytes = sample(file);
        assert_eq!(FileKind::of_bytes(&bytes), Some(kind), "{file}");
        for name in ["upload", "Main.PcbDoc.~(12)"] {
            assert_eq!(read_any(name, &bytes).is_ok(), kind.is_design(), "{file}");
        }
    }
    let annotation = b"[DesignatorManager]\r\nUniqueID0=\\A\r\n";
    assert_eq!(FileKind::of_bytes(annotation), Some(FileKind::Annotation));
    for other in [&b""[..], b"[", b"solid cube", &[0; 600]] {
        assert_eq!(FileKind::of_bytes(other), None);
    }
}

/// AT-LIM-1.6
#[test]
fn a_document_saved_as_ascii_says_so() {
    let ascii = |name: &str, text: &str| {
        let result = read_any(name, text.as_bytes());
        matches!(result, Err(altium_tools::Error::Ascii))
    };
    let board = "|RECORD=Board|FILENAME=C:\\Main.PcbDoc|KIND=Protel_Advanced_PCB\r\n";
    assert!(ascii("Main.PcbDoc", board));
    assert!(ascii("upload", board));
    assert_eq!(FileKind::of_bytes(board.as_bytes()), Some(FileKind::Board));
    let library =
        "|HEADER=Protel for Windows - Schematic Library Editor Ascii File Version 5.0\r\n";
    assert!(ascii("Parts.SchLib", library));
    assert!(ascii("upload", library));
    assert!(!ascii("Main.PcbDoc", "PCB"));
}
