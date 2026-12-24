//! Which files a project is made of, and which of them its design came from.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use altium_tools::project::{
    OpenedProject, ProjectDocuments, ProjectOptions, open_project, open_project_files,
    project_documents,
};
use altium_tools::{DocumentTime, FileKind, read_any, read_project_with_time};
use ecad_model::files::{SourceFiles, Tracked};

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/samples/{name}")).unwrap()
}

fn options() -> ProjectOptions {
    ProjectOptions {
        time: DocumentTime {
            date: "1/1/2026".into(),
            time: "12:00:00 PM".into(),
        },
        skip_board: false,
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
    let opened = open_project("p.PrjPcb", &manifest(documents), options, |path| {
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

/// AT-PRJ-2.5, AT-PRJ-6.1
#[test]
fn the_board_is_the_first_one_and_the_second_is_not_loaded() {
    let (opened, loaded) = open(
        &["Boards\\Z.PcbDoc", "A.PcbDoc", "Top.SchDoc"],
        &options(),
        |_| None,
    );
    assert_eq!(opened.design.board.as_ref().unwrap().components.len(), 3);
    assert_eq!(opened.documents.board.as_deref(), Some("Boards/Z.PcbDoc"));
    assert_eq!(opened.documents.other_boards, ["A.PcbDoc"]);
    assert_eq!(loaded, ["Boards/Z.PcbDoc", "Top.SchDoc"]);
    let codes: Vec<_> = opened.design.diagnostics.iter().map(|d| &*d.code).collect();
    assert!(codes.contains(&"altium.project.extra-board"), "{codes:?}");
    assert!(!codes.contains(&"altium.project.missing-document"));
}

/// AT-PRJ-6.1
#[test]
fn a_board_that_does_not_read_gives_way_to_the_next() {
    let documents = ["Gone.PcbDoc", "Bad.PcbDoc", "Good.PcbDoc"];
    let (opened, _) = open(&documents, &options(), |path| match path {
        "Gone.PcbDoc" => Some(Err("no such file".into())),
        "Bad.PcbDoc" => Some(Ok(b"not a board".to_vec())),
        _ => None,
    });
    assert!(opened.design.board.is_some());
    assert_eq!(opened.documents.board.as_deref(), Some("Good.PcbDoc"));
    assert_eq!(opened.documents.missing, ["Gone.PcbDoc"]);
    assert_eq!(opened.documents.unreadable, ["Bad.PcbDoc"]);
    assert_eq!(opened.documents.other_boards, [""; 0]);
    let source = &opened.design.source;
    assert_eq!(source.board_file.as_deref(), Some("Good.PcbDoc"));
}

/// AT-PRJ-6.1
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

/// AT-PRJ-6.2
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

/// AT-PRJ-6.3
#[test]
fn an_outline_loads_no_board() {
    let outline = ProjectOptions {
        skip_board: true,
        ..options()
    };
    let (opened, loaded) = open(
        &["Main.PcbDoc", "main.PcbDoc", "Top.SchDoc"],
        &outline,
        |_| None,
    );
    assert_eq!(loaded, ["Top.SchDoc"]);
    assert!(opened.design.board.is_none());
    assert_eq!(opened.documents.board.as_deref(), Some("Main.PcbDoc"));
    assert_eq!(opened.design.schematic.unwrap().sheets.len(), 1);
}

/// AT-PRJ-6.4
#[test]
fn a_loader_lends_its_files() {
    let files = [
        ("Main.PcbDoc", Arc::new(sample("simple.PcbDoc"))),
        ("Top.SchDoc", Arc::new(sample("simple.SchDoc"))),
    ];
    let project = manifest(&["Main.PcbDoc", "Top.SchDoc"]);
    let find = |path: &str| files.iter().find(|(name, _)| *name == path);
    let lent = open_project("p.PrjPcb", &project, &options(), |path| {
        let (_, bytes) = find(path).ok_or_else(|| "none".to_owned())?;
        Ok(Arc::clone(bytes))
    });
    let copied = read_project_with_time("p.PrjPcb", &project, &options().time, |path| {
        find(path)
            .map(|(_, bytes)| bytes.to_vec())
            .ok_or_else(|| "none".to_owned())
    });
    assert_eq!(lent.design, copied);
}

/// AT-PRJ-6.5
#[test]
fn a_source_holds_the_files_by_their_whole_paths() {
    let project = manifest(&["Main.PcbDoc", "..\\Shared\\Top.SchDoc", "Gone.SchDoc"]);
    let bytes = |name: &str| Arc::new(sample(name));
    for root in ["work/", "/work/", "C:/work/"] {
        let path = |rel: &str| format!("{root}{rel}");
        let files = BTreeMap::from([
            (path("amp/Main.PcbDoc"), bytes("simple.PcbDoc")),
            (path("Shared/Top.SchDoc"), bytes("simple.SchDoc")),
        ]);
        let mut files = Tracked::new(files);
        let name = path("amp/p.PrjPcb");
        let opened = open_project_files(&name, &project, &options(), &mut files);
        let documents = &opened.documents;
        assert_eq!(documents.board, Some(path("amp/Main.PcbDoc")));
        assert_eq!(opened.design.source.board_file, documents.board);
        assert_eq!(opened.design.source.file_name, "p.PrjPcb");
        assert_eq!(documents.sheets, [path("Shared/Top.SchDoc")]);
        assert_eq!(documents.missing, [path("amp/Gone.SchDoc")]);
        let loaded = files.loaded(opened.design);
        assert_eq!(
            BTreeSet::from_iter(&loaded.read),
            documents
                .used()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
                .iter()
                .collect()
        );
        assert_eq!(loaded.missing, documents.missing);
    }
    // What a file that cannot be read says is told.
    let mut locked = |_: &str| -> io::Result<Option<Vec<u8>>> { Err(io::Error::other("in use")) };
    let locked: &mut dyn SourceFiles = &mut locked;
    let opened = open_project_files("p.PrjPcb", &manifest(&["A.PcbDoc"]), &options(), locked);
    let notes: Vec<&str> = opened
        .design
        .diagnostics
        .iter()
        .map(|d| &*d.message)
        .collect();
    assert_eq!(notes, ["A.PcbDoc: in use"]);
    assert_eq!(opened.design.source.board_file, None);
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
