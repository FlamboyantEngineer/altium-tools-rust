//! Which designs there are among many files, and opening them.

use std::collections::BTreeMap;
use std::io;

use altium_tools::project::{BoardChoice, ProjectOptions};
use altium_tools::{Error, FileKind, find_designs, open_design};
use ecad_model::SourceFormat;
use ecad_model::files::{FoundDesign, FoundKind};

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(format!("tests/samples/{name}")).unwrap()
}

fn manifest(documents: &[&str]) -> Vec<u8> {
    let sections = documents.iter().enumerate();
    let sections = sections.map(|(i, d)| format!("[Document{}]\nDocumentPath={d}\n", i + 1));
    sections.collect::<String>().into_bytes()
}

/// Files whose content is a sample by their ending, and those of `projects`.
fn disk(paths: &[&str], projects: &[(&str, &[&str])]) -> BTreeMap<String, Vec<u8>> {
    let content = |path: &str| match FileKind::of(path) {
        Some(FileKind::Board) => sample("simple.PcbDoc"),
        Some(FileKind::Sheet) => sample("simple.SchDoc"),
        Some(FileKind::FootprintLibrary) => sample("Simple.PcbLib"),
        Some(FileKind::SymbolLibrary) => sample("simple.SchLib"),
        _ => Vec::new(),
    };
    let files = paths.iter().map(|path| ((*path).to_owned(), content(path)));
    let projects = projects
        .iter()
        .map(|(path, documents)| ((*path).to_owned(), manifest(documents)));
    files.chain(projects).collect()
}

fn find(files: &mut BTreeMap<String, Vec<u8>>) -> Vec<FoundDesign> {
    let paths: Vec<String> = files.keys().cloned().collect();
    find_designs(&paths, files)
}

/// AT-PRJ-8.1, AT-PRJ-8.2, AT-PRJ-8.3, AT-PRJ-8.4
#[test]
fn a_folder_of_everything_gives_each_design_once() {
    let mut files = disk(
        &[
            "z/Main.PcbDoc",
            "z/Panel.PcbDoc",
            "z/Sheets/Top.SchDoc",
            "z/Amp.Annotation",
            "z/Amp.Harness",
            "shared/Common.SchDoc",
            "a/Loose.SchDoc",
            "a/Frame.SchDot",
            "a/Kit.LibPkg",
            "a/Kit.SchLib",
            "a/Kit.PcbLib",
            "a/x.kicad_pcb",
            "notes.txt",
        ],
        &[(
            "z/Amp.PrjPcb",
            &[
                r"sheets\TOP.SchDoc",
                "Main.PcbDoc",
                r"..\shared\Common.SchDoc",
                "Panel.PcbDoc",
                r"..\a\Kit.SchLib",
                "Amp.Annotation",
                "Amp.Harness",
                "Gone.SchDoc",
            ],
        )],
    );
    let found = find(&mut files);
    let list: Vec<_> = found
        .iter()
        .map(|d| (d.kind, d.path.as_str(), d.name.as_str()))
        .collect();
    assert_eq!(
        list,
        [
            (FoundKind::Project, "z/Amp.PrjPcb", "Amp"),
            (FoundKind::Library, "a/Kit.PcbLib", "Kit.PcbLib"),
            (FoundKind::Library, "a/Kit.SchLib", "Kit.SchLib"),
            (FoundKind::Document, "a/Loose.SchDoc", "Loose.SchDoc"),
            (FoundKind::Document, "z/Panel.PcbDoc", "Panel.PcbDoc"),
        ]
    );
    assert_eq!(
        found[0].files,
        [
            "z/Main.PcbDoc",
            "z/Sheets/Top.SchDoc",
            "shared/Common.SchDoc",
            "z/Amp.Annotation",
            "z/Amp.Harness"
        ]
    );
    assert!(found.iter().all(|d| d.format == SourceFormat::Altium));
}

/// AT-PRJ-8.3
#[test]
fn a_document_with_a_whole_path_is_found_by_it() {
    let mut files = disk(&["/srv/x/A.SchDoc", "/srv/B.SchDoc"], &[]);
    files.insert(
        "/srv/x/P.PrjPcb".to_owned(),
        manifest(&["/srv/x/A.SchDoc", r"..\B.SchDoc"]),
    );
    let found = find(&mut files);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].files, ["/srv/x/A.SchDoc", "/srv/B.SchDoc"]);
}

/// AT-PRJ-8.4
#[test]
fn a_locked_project_is_found_without_its_documents() {
    let mut locked = |_: &str| -> io::Result<Option<Vec<u8>>> { Err(io::Error::other("locked")) };
    let found = find_designs(&["p.PrjPcb", "a.SchDoc"], &mut locked);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].files, [""; 0]);
    let error = open_design(&found[0], &mut locked, &ProjectOptions::default()).unwrap_err();
    assert!(matches!(error, Error::Io { path, .. } if path == "p.PrjPcb"));
}

/// AT-PRJ-8.5
#[test]
fn what_was_found_opens_with_its_reader() {
    let mut files = disk(
        &[
            "p/Main.PcbDoc",
            "p/Top.SchDoc",
            "l/A.PcbLib",
            "l/B.SchLib",
            "Bad.PcbDoc",
        ],
        &[("p/x.PrjPcb", &["Main.PcbDoc", "Top.SchDoc"])],
    );
    files.insert("Bad.PcbDoc".to_owned(), b"|RECORD=Board".to_vec());
    let found = find(&mut files);
    let all = ProjectOptions::default();
    let mut open = |path: &str, options: &ProjectOptions| {
        let found = found.iter().find(|d| d.path == path).unwrap();
        open_design(found, &mut files, options)
    };
    let project = open("p/x.PrjPcb", &all).unwrap();
    assert_eq!(
        project.read,
        ["p/Main.PcbDoc", "p/Top.SchDoc", "p/x.PrjPcb"]
    );
    assert_eq!(
        project.design.source.board_file.as_deref(),
        Some("p/Main.PcbDoc")
    );
    assert_eq!(
        project.design.schematic.unwrap().sheets[0].file_name,
        "p/Top.SchDoc"
    );
    let sheets = ProjectOptions {
        board: BoardChoice::None,
        ..all.clone()
    };
    let project = open("p/x.PrjPcb", &sheets).unwrap();
    assert!(project.design.board.is_none());
    assert_eq!(project.read, ["p/Top.SchDoc", "p/x.PrjPcb"]);

    let library = open("l/A.PcbLib", &all).unwrap();
    assert_eq!(library.design.footprints.len(), 13);
    assert_eq!(library.read, ["l/A.PcbLib"]);
    assert_eq!(open("l/B.SchLib", &all).unwrap().design.symbols.len(), 10);
    assert!(matches!(open("Bad.PcbDoc", &all), Err(Error::Ascii)));
    let gone = open_design(&found[1], &mut BTreeMap::<String, Vec<u8>>::new(), &all);
    assert!(matches!(gone, Err(Error::Io { path, .. }) if path == found[1].path));
}

/// AT-PRJ-8.3, AT-PRJ-8.5: documents whose names differ in case from what the project says, which Windows allows.
#[test]
fn documents_in_another_case_are_read() {
    let mut files = disk(
        &["p/main.pcbdoc", "p/Sub/TOP.SchDoc"],
        &[("p/x.PrjPcb", &["Main.PcbDoc", "sub\\Top.SchDoc"])],
    );
    let found = find(&mut files);
    assert_eq!(found.len(), 1);
    let opened = open_design(&found[0], &mut files, &ProjectOptions::default()).unwrap();
    assert_eq!(
        opened.read,
        ["p/Sub/TOP.SchDoc", "p/main.pcbdoc", "p/x.PrjPcb"]
    );
    let design = opened.design;
    let missing = |d: &&ecad_model::Diagnostic| d.code == "altium.project.missing-document";
    assert_eq!(design.diagnostics.iter().find(missing), None);
    assert_eq!(design.source.board_file.as_deref(), Some("p/main.pcbdoc"));
    assert_eq!(
        design.schematic.unwrap().sheets[0].file_name,
        "p/Sub/TOP.SchDoc"
    );
}
