//! Check native files without saving them. Pass files or example directories as arguments.
//! Library edits, additions and removals stay entirely in memory.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use altium_tools::{FileKind, library, project, read_any, write};
use ecad_model::board::{Board, Component};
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
                let empty = project::read_project_with(&file, &data, |_| Err("no source".into()));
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
            let saved = write::update_footprint(&data, name, first)?;
            if read_any(&file, &saved.bytes)?.footprints != design.footprints {
                return Err("unchanged footprint edit changed library content".into());
            }
            self.edits += 1;
        }
        if let Some(first) = design.symbols.first() {
            let saved = write::update_symbol(&data, &first.lib_id, first)?;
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
                let inserted = write::add_footprint(&data, &part, false)?;
                let added = library::read_footprint(&inserted.bytes, &name)?;
                if added.components[0].footprint != name {
                    return Err("added footprint changed name".into());
                }
                let removed = write::remove_footprint(&inserted.bytes, &name)?;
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
                let inserted = write::add_symbol(&data, &part, false)?;
                if library::read_symbol(&inserted.bytes, &name)?.lib_id != name {
                    return Err("added symbol changed name".into());
                }
                let removed = write::remove_symbol(&inserted.bytes, &name)?;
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
    println!("Empty projects: {}", report.blank_projects);
    println!("Read diagnostics: {:?}", report.diagnostics);
    if report.failures > 0 {
        return Err(format!("{} file checks failed", report.failures).into());
    }
    Ok(())
}
