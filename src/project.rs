//! Altium projects (`.PrjPcb`): an INI file listing documents and assembly variants.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ecad_model::schematic::Schematic;
use ecad_model::{Design, Diagnostic, SourceFormat, Variant};

use crate::Error;

/// A parsed `.PrjPcb`: its documents and variants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectFile {
    /// Document paths as written (relative to the project, backslashes kept).
    pub documents: Vec<String>,
    /// Assembly variants.
    pub variants: Vec<Variant>,
}

/// Parses the text of a `.PrjPcb` file.
pub fn parse_prjpcb(text: &str) -> ProjectFile {
    let mut sections: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_owned(), BTreeMap::new()));
        } else if let (Some((k, v)), Some(last)) = (line.split_once('='), sections.last_mut()) {
            last.1.insert(k.trim().to_ascii_uppercase(), v.to_owned());
        }
    }
    let mut out = ProjectFile::default();
    for (name, keys) in &sections {
        let upper = name.to_ascii_uppercase();
        if ["DOCUMENT", "DEVICESHEET"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        }) {
            if let Some(path) = keys
                .get("DOCUMENTPATH")
                .map(|s| s.trim())
                .filter(|p| !p.is_empty())
                && !out
                    .documents
                    .iter()
                    .any(|doc| doc.eq_ignore_ascii_case(path))
            {
                out.documents.push(path.to_owned());
            }
        } else if upper.starts_with("PROJECTVARIANT") {
            let mut v = Variant {
                name: keys
                    .get("DESCRIPTION")
                    .cloned()
                    .unwrap_or_else(|| name.clone()),
                ..Variant::default()
            };
            for (k, val) in keys {
                let fields = pipe_fields(val);
                let des = fields.get("DESIGNATOR").cloned().unwrap_or_default();
                if des.is_empty() {
                    continue;
                }
                if k.starts_with("VARIATION") && !k.ends_with("COUNT") {
                    // Kind 1 leaves the part off the board; other kinds swap the part.
                    if fields.get("KIND").map(String::as_str) == Some("1") {
                        v.not_fitted.insert(des);
                    }
                } else if k.starts_with("PARAMVARIATION")
                    && !k.ends_with("COUNT")
                    && let (Some(param), Some(value)) =
                        (fields.get("PARAMETERNAME"), fields.get("VARIANTVALUE"))
                {
                    v.overrides
                        .entry(des)
                        .or_default()
                        .insert(param.clone(), value.clone());
                }
            }
            out.variants.push(v);
        }
    }
    out
}

/// Reads a project manifest in UTF-16 (with byte order mark), UTF-8 or Windows-1252.
pub fn parse_prjpcb_bytes(bytes: &[u8]) -> ProjectFile {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let words = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| {
                if bytes[0] == 0xff {
                    u16::from_le_bytes(p)
                } else {
                    u16::from_be_bytes(p)
                }
            })
            .collect::<Vec<_>>();
        return parse_prjpcb(&String::from_utf16_lossy(&words));
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => parse_prjpcb(text),
        Err(_) => parse_prjpcb(&crate::props::windows_1252(bytes)),
    }
}

/// Resolve a sheet reference only against the project's declared documents. The
/// revision folder disambiguates different managed copies sharing the same name.
pub(super) fn sheet_target<'a>(
    files: &'a [String],
    parent: &str,
    target: &str,
    revision: &str,
) -> Option<&'a str> {
    let find = |name: &str| {
        files
            .iter()
            .find(|d| d.replace('\\', "/").eq_ignore_ascii_case(name))
            .map(String::as_str)
    };
    let path = target.trim().replace('\\', "/");
    let base = path.rsplit('/').next()?;
    if base.is_empty() {
        return None;
    }
    let rev = revision.trim().trim_matches(['{', '}']);
    if rev.len() == 36
        && rev.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
        && let Some(found) = find(&format!("Managed/Sheets/{rev}/{base}"))
    {
        return Some(found);
    }
    let parent = parent.replace('\\', "/");
    if let Some((dir, _)) = parent.rsplit_once('/') {
        let relative = format!("{dir}/{path}");
        let mut parts = Vec::new();
        for part in relative.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                _ => parts.push(part),
            }
        }
        if let Some(found) = find(&parts.join("/")) {
            return Some(found);
        }
    }
    if let Some(root) = find(&path) {
        return Some(root);
    }
    if path.contains('/') {
        return None;
    }
    let mut options = files
        .iter()
        .filter(|d| base_name(d).eq_ignore_ascii_case(base));
    let only = options.next()?;
    options.next().is_none().then_some(only.as_str())
}

/// Splits `Key=Value|Key=Value` into upper-cased keys and values.
fn pipe_fields(v: &str) -> BTreeMap<String, String> {
    v.split('|')
        .filter_map(|f| f.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().to_owned()))
        .collect()
}

/// Reads an Altium project: every schematic document into one schematic, the first PCB
/// document as the board, and the project's variants.
///
/// # Errors
///
/// Fails when the project file cannot be read. Documents that fail are reported as
/// diagnostics.
pub fn read_project(path: &Path) -> Result<Design, Error> {
    let bytes = std::fs::read(path).map_err(Error::Io)?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(read_project_with(&name, &bytes, |rel| {
        let rel: PathBuf = rel.split('/').collect();
        std::fs::read(dir.join(rel)).map_err(|e| e.to_string())
    }))
}

/// Reads an Altium project from any file source, such as files held in memory on the web.
///
/// `name` is the project file name and `bytes` its contents. `load` receives each document's
/// path relative to the project folder, with `/` separators, and returns its bytes or a reason
/// it cannot. Documents that fail are reported as diagnostics.
pub fn read_project_with(
    name: &str,
    bytes: &[u8],
    mut load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Design {
    let project = parse_prjpcb_bytes(bytes);
    let mut design = Design::new(SourceFormat::Altium, name);
    design.variants = project.variants;
    let mut sheets = Vec::new();
    for doc in &project.documents {
        let lower = doc.to_ascii_lowercase();
        let is_sch = lower.ends_with(".schdoc");
        let is_pcb = lower.ends_with(".pcbdoc");
        if !is_sch && !is_pcb {
            continue;
        }
        let rel = doc.replace('\\', "/");
        let data = match load(&rel) {
            Ok(d) => d,
            Err(e) => {
                design.diagnostics.push(Diagnostic::warning(
                    "altium.project.missing-document",
                    format!("{doc}: {e}"),
                ));
                continue;
            }
        };
        let result = if is_sch {
            crate::sch::read_project_schdoc(doc, &data, &project.documents)
        } else {
            crate::read_pcbdoc(doc, &data)
        };
        match result {
            Ok(mut d) => {
                design.diagnostics.append(&mut d.diagnostics);
                if let Some(s) = d.schematic {
                    sheets.extend(s.sheets);
                } else if let Some(b) = d.board {
                    if design.board.is_none() {
                        design.board = Some(b);
                    } else {
                        design.diagnostics.push(Diagnostic::info(
                            "altium.project.extra-board",
                            format!("{doc} is a second PCB document; only the first is read"),
                        ));
                    }
                }
            }
            Err(e) => design.diagnostics.push(Diagnostic::error(
                "altium.project.document",
                format!("{doc}: {e}"),
            )),
        }
    }
    if !sheets.is_empty() {
        // The top sheet is one that no sheet symbol places.
        let placed: Vec<String> = sheets
            .iter()
            .flat_map(|s| {
                s.sheet_symbols
                    .iter()
                    .map(|x| x.file_name.to_ascii_lowercase())
            })
            .collect();
        if let Some(top) = sheets
            .iter()
            .position(|s| !placed.contains(&s.file_name.to_ascii_lowercase()))
        {
            let t = sheets.remove(top);
            sheets.insert(0, t);
        }
        let mut schematic = Schematic {
            sheets,
            instances: Vec::new(),
        };
        schematic.build_instances();
        design.schematic = Some(schematic);
    }
    design
}

fn base_name(f: &str) -> String {
    f.rsplit(['\\', '/'])
        .next()
        .unwrap_or(f)
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documents_and_variants() {
        let p = parse_prjpcb(
            "[Design]\r\nVersion=1.0\r\n[Document1]\r\nDocumentPath=Top.SchDoc\r\n[Document2]\r\nDocumentPath=Board.PcbDoc\r\n\
             [ProjectVariant1]\r\nDescription=Lite\r\nVariationCount=1\r\nVariation1=Designator=R7|UniqueId=\\X|Kind=1|AlternatePart=\r\n\
             ParamVariationCount=1\r\nParamVariation1=Designator=C1|ParameterName=Comment|VariantValue=22u\r\n",
        );
        assert_eq!(p.documents, ["Top.SchDoc", "Board.PcbDoc"]);
        assert_eq!(p.variants[0].name, "Lite");
        assert!(p.variants[0].not_fitted.contains("R7"));
        assert_eq!(p.variants[0].overrides["C1"]["Comment"], "22u");
    }

    #[test]
    fn reads_the_sample_project_file() {
        let text = std::fs::read_to_string("tests/samples/simple-proj.PrjPcb").unwrap();
        let p = parse_prjpcb(&text);
        assert_eq!(p.documents.len(), 7);
        assert_eq!(p.variants.len(), 1);
        assert!(p.variants[0].not_fitted.contains("CN3"));
    }
}
