//! Check native files without saving them. Pass files or example directories as arguments.
//! Library edits use the first component in each file and stay entirely in memory.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use altium_tools::{FileKind, project, read_any, write};

#[derive(Default)]
struct Report {
    files: BTreeMap<FileKind, usize>,
    diagnostics: BTreeMap<String, usize>,
    failures: usize,
    edits: usize,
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
                return Err("no documents listed in project".into());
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
        Ok(())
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
    println!("Read diagnostics: {:?}", report.diagnostics);
    if report.failures > 0 {
        return Err(format!("{} file checks failed", report.failures).into());
    }
    Ok(())
}
