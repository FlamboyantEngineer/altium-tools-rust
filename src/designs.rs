//! Which designs there are among many files, and opening one of them.

use std::collections::BTreeSet;

use ecad_model::SourceFormat;
use ecad_model::files::{
    FoundDesign, FoundKind, Loaded, PathList, Respelled, SourceFiles, Tracked,
};

use crate::project::{ProjectOptions, project_documents, read_project_from};
use crate::{Error, FileKind, read_any_with};

/// Finds the designs and libraries of Altium Designer in a folder, an archive or an upload. `paths` are all its
/// files, with `/` between folders; what is not Altium's is passed over, so other readers can look through the
/// same list. [`open_design`] opens what was found.
///
/// - A project has its first board, its sheets, and its annotation and harness files.
/// - Every other board is a document, also one that a project lists.
///   [`BoardChoice::Named`](crate::project::BoardChoice::Named) reads it with its project.
/// - A sheet that no project lists is a document.
/// - Libraries stand for themselves, whether a project or a library package lists them or not.
///
/// Projects come first, then the rest, each in the order of their paths. Sheet templates, library packages,
/// and annotation and harness files without a project are left out; [`FileKind::of`] tells them.
/// `files` is asked for the project files only. One that cannot be read counts as empty here, and opening it tells why.
///
/// # Examples
///
/// ```
/// use altium_tools::project::ProjectOptions;
/// use altium_tools::{find_designs, open_design};
/// use ecad_model::files::{Folder, FoundKind};
///
/// let mut folder = Folder::new("tests/samples").ignoring_case();
/// let found = find_designs(&folder.paths()?, &mut folder);
/// assert_eq!((found[0].name.as_str(), found[0].kind), ("simple-proj", FoundKind::Project));
/// let project = open_design(&found[0], &mut folder, &ProjectOptions::default())?;
/// assert!(!project.design.variants.is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn find_designs<P: AsRef<str>>(paths: &[P], files: &mut dyn SourceFiles) -> Vec<FoundDesign> {
    let list = PathList::new(paths);
    let known: BTreeSet<(&str, FileKind)> = paths
        .iter()
        .map(AsRef::as_ref)
        .filter_map(|path| Some((path, FileKind::of(path)?)))
        .collect();
    let mut out = Vec::new();
    let mut covered = BTreeSet::new();
    for &(path, _) in known.iter().filter(|(_, k)| *k == FileKind::Project) {
        let project = files.read(path).ok().flatten().unwrap_or_default();
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let documents = project_documents(&project, |document| {
            let found = if folder.is_empty() || crate::project::is_absolute_document(document) {
                list.find(document)
            } else {
                list.find(&format!("{folder}/{document}"))
            };
            found.map(str::to_owned)
        });
        let used: Vec<String> = documents.used().map(str::to_owned).collect();
        covered.extend(used.iter().cloned());
        let name = file_name(path);
        let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        out.push(found(FoundKind::Project, path, name, used));
    }
    for &(path, file) in &known {
        let kind = match file {
            FileKind::Board | FileKind::Sheet => FoundKind::Document,
            FileKind::FootprintLibrary | FileKind::SymbolLibrary => FoundKind::Library,
            FileKind::Project
            | FileKind::LibraryPackage
            | FileKind::SheetTemplate
            | FileKind::Annotation
            | FileKind::Harness => continue,
        };
        if !covered.contains(path) {
            out.push(found(kind, path, file_name(path), vec![path.to_owned()]));
        }
    }
    out
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn found(kind: FoundKind, path: &str, name: &str, files: Vec<String>) -> FoundDesign {
    FoundDesign {
        format: SourceFormat::Altium,
        kind,
        path: path.to_owned(),
        name: name.to_owned(),
        files,
    }
}

/// Opens a design or library that [`find_designs`] found, with the reader for it.
///
/// `files` is asked for the paths that it was found by. [`Loaded`], the diagnostics and the sheets of a project name
/// their files by these paths too. [`ProjectOptions::board`] is for projects only:
/// [`BoardChoice::None`](crate::project::BoardChoice::None) leaves the board out, often the largest file by far.
///
/// # Errors
///
/// When the file is not there, cannot be read or is not Altium's. Documents of a project that fail are
/// diagnostics.
///
/// # Examples
///
/// ```
/// use altium_tools::project::ProjectOptions;
/// use altium_tools::{find_designs, open_design};
/// use std::collections::BTreeMap;
///
/// let sheet = std::fs::read("tests/samples/simple.SchDoc")?;
/// let mut upload = BTreeMap::from([("design/Main.SchDoc".to_owned(), sheet)]);
/// let paths: Vec<String> = upload.keys().cloned().collect();
/// for found in find_designs(&paths, &mut upload) {
///     let loaded = open_design(&found, &mut upload, &ProjectOptions::default())?;
///     assert_eq!(loaded.design.schematic.unwrap().sheets.len(), 1);
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn open_design(
    found: &FoundDesign,
    files: &mut dyn SourceFiles,
    options: &ProjectOptions,
) -> Result<Loaded, Error> {
    let path = found.path.as_str();
    if FileKind::of(path) == Some(FileKind::Project) {
        // The project can spell its documents in another case than they have.
        let own = [path]
            .into_iter()
            .chain(found.files.iter().map(String::as_str));
        let own: Vec<&str> = own.collect();
        let mut files = Tracked::new(files);
        let mut design = {
            let mut files = Respelled::new(PathList::new(&own), &mut files);
            read_project_from(path, options, &mut files)?.design
        };
        PathList::new(&own).respell(&mut design);
        return Ok(files.loaded(design));
    }
    let failed = |error| Error::Io {
        path: path.to_owned(),
        error,
    };
    let mut files = Tracked::new(files);
    let bytes = files.read(path).map_err(failed)?;
    let bytes = bytes.ok_or_else(|| failed(std::io::ErrorKind::NotFound.into()))?;
    let mut design = read_any_with(file_name(path), &bytes, &options.read)?;
    drop(bytes);
    for note in &mut design.diagnostics {
        // The reader knows the name of the file only.
        note.file = Some(path.to_owned());
    }
    Ok(files.loaded(design))
}
