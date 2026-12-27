//! Check native files without saving them. Pass files or example directories as arguments.
//! Library edits, additions and removals stay entirely in memory.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use altium_tools::library::{
    put_footprint, put_symbol, remove_footprint, remove_symbol, update_footprint, update_symbol,
};
use altium_tools::write::LibraryOptions;
use altium_tools::{FileKind, library, project, read_any};
use ecad_model::board::{Board, Component, Graphic};
use ecad_model::geometry::{Point, Shape, Stroke};
use ecad_model::layer::{Layer, Side};
use ecad_model::schematic::SchSymbol;

/// Exercise section names longer than one compound storage name.
const PROBE: &str = "Altium library verification component";

#[derive(Default)]
struct Report {
    files: BTreeMap<FileKind, usize>,
    diagnostics: BTreeMap<String, usize>,
    failures: usize,
    edits: usize,
    insertions: usize,
    blank_projects: usize,
    drawing_edits: usize,
}

impl Report {
    fn visit(&mut self, path: &Path) -> std::io::Result<()> {
        if path.is_dir() {
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                #[expect(clippy::filetype_is_file, reason = "skip symlinks, pipes and devices")]
                if kind.is_dir() || kind.is_file() {
                    self.visit(&entry.path())?;
                }
            }
        } else if let Some(kind) = FileKind::of(&path.to_string_lossy())
            && (kind.is_design() || kind == FileKind::Project)
        {
            *self.files.entry(kind).or_default() += 1;
            if let Err(e) = self.check(path, kind) {
                self.failures += 1;
                eprintln!("{}: {e}", path.display());
            }
        }
        Ok(())
    }

    fn check(&mut self, path: &Path, kind: FileKind) -> Result<(), Box<dyn Error>> {
        let data = std::fs::read(path)?;
        let file = path.to_string_lossy();
        if kind == FileKind::Project {
            let project = project::parse_prjpcb_bytes(&data);
            if project.documents.is_empty() {
                // A new project may have a Design section but no documents yet.
                let empty = project::read_project_from(
                    &file,
                    &project::ProjectOptions::default(),
                    &mut |asked: &str| Ok((asked == file).then(|| data.clone())),
                )?
                .design;
                if empty
                    .diagnostics
                    .iter()
                    .any(|d| d.code == "altium.project.empty")
                {
                    return Err("no project sections found".into());
                }
                self.blank_projects += 1;
            }
            return Ok(());
        }
        let design = read_any(&file, &data)?;
        for d in design.diagnostics {
            *self.diagnostics.entry(d.code).or_default() += 1;
        }
        if let Some(first) = design.footprints.first() {
            let name = &first.components[0].footprint;
            let saved = update_footprint(&data, name, first)?;
            if read_any(&file, &saved.bytes)?.footprints != design.footprints {
                return Err("unchanged footprint edit changed library content".into());
            }
            self.edits += 1;
            drawing_round_trip(&file, &data, &design.footprints, first, name)?;
            self.drawing_edits += 1;
        }
        if let Some(first) = design.symbols.first() {
            let saved = update_symbol(&data, &first.lib_id, first)?;
            if read_any(&file, &saved.bytes)?.symbols != design.symbols {
                return Err("unchanged symbol edit changed library content".into());
            }
            self.edits += 1;
        }
        match kind {
            FileKind::FootprintLibrary => {
                let name = free_name(|n| {
                    design
                        .footprints
                        .iter()
                        .any(|b| b.components[0].footprint.eq_ignore_ascii_case(n))
                });
                let mut part = Board::default();
                part.components.push(Component {
                    footprint: name.clone(),
                    ..Component::default()
                });
                let inserted =
                    put_footprint(Some(&data), &part, &LibraryOptions::default(), false)?;
                let added = library::read_footprint(&inserted.bytes, &name)?.item;
                if added.components[0].footprint != name {
                    return Err("added footprint changed name".into());
                }
                let removed = remove_footprint(&inserted.bytes, &name)?;
                if read_any(&file, &removed)?.footprints != design.footprints {
                    return Err("adding and removing a footprint changed other footprints".into());
                }
            }
            FileKind::SymbolLibrary => {
                let name = free_name(|n| {
                    design
                        .symbols
                        .iter()
                        .any(|s| s.lib_id.eq_ignore_ascii_case(n))
                });
                let part = SchSymbol {
                    lib_id: name.clone(),
                    unit: 1,
                    unit_count: 1,
                    ..SchSymbol::default()
                };
                let inserted = put_symbol(Some(&data), &part, false)?;
                if library::read_symbol(&inserted.bytes, &name)?.item.lib_id != name {
                    return Err("added symbol changed name".into());
                }
                let removed = remove_symbol(&inserted.bytes, &name)?;
                if read_any(&file, &removed)?.symbols != design.symbols {
                    return Err("adding and removing a symbol changed other symbols".into());
                }
            }
            _ => return Ok(()),
        }
        self.insertions += 1;
        Ok(())
    }
}

/// A no-op save never has to change counts or primitive identities. Exercise both
/// directions of that edit with a line on a layer that all library versions support.
fn drawing_round_trip(
    file: &str,
    data: &[u8],
    footprints: &[Board],
    first: &Board,
    name: &str,
) -> Result<(), Box<dyn Error>> {
    let mut edited = first.clone();
    edited.graphics.push(Graphic {
        layer: Layer::Silkscreen(Side::Top),
        shape: Shape::Line {
            start: Point::new(25_400, 50_800),
            end: Point::new(787_400, 1_041_400),
        },
        stroke: Stroke {
            width: 152_400,
            ..Stroke::default()
        },
        filled: false,
        clear: false,
        keepout: None,
        component: Some(0),
        net: None,
        id: None,
    });
    let added = update_footprint(data, name, &edited)?;
    let found = library::read_footprint(&added.bytes, name)?.item;
    if found.graphics.len() != edited.graphics.len() {
        return Err("drawing count did not increase by one".into());
    }
    let restored = update_footprint(&added.bytes, name, first)?;
    if read_any(file, &restored.bytes)?.footprints != footprints {
        return Err("adding and removing a drawing changed the library".into());
    }
    Ok(())
}

fn free_name(used: impl Fn(&str) -> bool) -> String {
    let mut index = 0;
    loop {
        let name = format!("{PROBE} {index}");
        if !used(&name) {
            return name;
        }
        index += 1;
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut report = Report::default();
    for arg in std::env::args_os().skip(1) {
        report.visit(Path::new(&arg))?;
    }
    if report.files.is_empty() {
        return Err("provide Altium files or an example directory".into());
    }
    println!("Files by kind: {:?}", report.files);
    println!("Unchanged library edits checked: {}", report.edits);
    println!("Add and remove checks: {}", report.insertions);
    println!("Drawing add and remove checks: {}", report.drawing_edits);
    println!("Empty projects: {}", report.blank_projects);
    println!("Read diagnostics: {:?}", report.diagnostics);
    if report.failures > 0 {
        return Err(format!("{} file checks failed", report.failures).into());
    }
    Ok(())
}
