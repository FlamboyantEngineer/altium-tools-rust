//! Altium projects (`.PrjPcb`): an INI file listing documents and assembly variants.
//!
//! [`read_project`] reads a project from disk with all its documents; [`read_project_with`] and
//! [`read_project_with_time`] take the documents from any source, and so does [`open_project`],
//! which also tells the files the design came from. [`project_documents`] tells which files a
//! project is made of without reading them. [`parse_prjpcb`] and [`parse_prjpcb_bytes`] read the
//! project file alone, into a [`ProjectFile`].
//! [`open_project_files`] is [`open_project`] for the [`SourceFiles`] that all readers share.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use ecad_model::files::SourceFiles;
use ecad_model::geometry::{Point, Text, TextStyle};
use ecad_model::schematic::{LabelKind, LabelShape, NetLabel, Schematic, Sheet, SheetSymbol};
use ecad_model::{AlternatePart, Design, Diagnostic, SourceFormat, Variant};

use crate::compound::Listed;
use crate::props::fold;
use crate::{Error, FileKind};

mod documents;
mod harness;

pub use documents::{OpenedProject, ProjectDocuments, project_documents};

/// A parsed `.PrjPcb`: its documents, variants and the design options the readers use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectFile {
    /// Document paths as written (relative to the project, backslashes kept).
    pub documents: Vec<String>,
    /// Assembly variants.
    pub variants: Vec<Variant>,
    /// `[Design] HierarchyMode`: how far net labels and ports reach.
    pub net_scope: NetScope,
    /// `[Design] ChannelDesignatorFormatString`: how components of a sheet placed more than
    /// once are named per channel, such as `$Component_$RoomName`.
    pub channel_designator_format: Option<String>,
    /// `[Design] ChannelRoomLevelSeperator` (sic): joins room names of nested channels.
    pub channel_room_separator: Option<String>,
    /// Project parameters (`[ParameterN]` `Name` and `Value`), by name as written.
    pub parameters: BTreeMap<String, String>,
    /// `[Design] PowerPortNamesTakePriority`: a power port names its net ahead of a net label
    /// on it. Off (absent) is Altium's default: the net label wins (AS5-4).
    pub power_port_names_take_priority: bool,
    /// `[Design] AllowPortNetNames` ("Allow Ports to Name Nets"): a port names its net when no
    /// net label or power port does. Off (absent) is Altium's default: a port only connects.
    pub allow_port_net_names: bool,
    /// `[Design] NameNetsHierarchically` ("Higher Level Names Take Priority"): of two names on
    /// different sheet levels, the higher one names the net. Off (absent) is Altium's default:
    /// the lower one does.
    pub name_nets_hierarchically: bool,
}

/// Altium's net identifier scope (`[Design] HierarchyMode`).
///
/// The values are Altium's: 0 automatic, 1 flat, 2 hierarchical, 3 global and 4 strict
/// hierarchical; anything else reads as automatic, Altium's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetScope {
    /// Hierarchical when the design has sheet entries, else flat when it has ports, else
    /// global.
    #[default]
    Automatic,
    /// Ports join across all sheets; net labels stay on their sheet.
    Flat,
    /// Ports connect to the sheet entry of the same name in the parent sheet; net labels stay
    /// on their sheet.
    Hierarchical,
    /// Net labels and ports join across all sheets.
    Global,
    /// Like hierarchical, and power ports stay on their sheet too.
    StrictHierarchical,
}

impl NetScope {
    fn from_mode(mode: Option<i64>) -> Self {
        match mode {
            Some(1) => Self::Flat,
            Some(2) => Self::Hierarchical,
            Some(3) => Self::Global,
            Some(4) => Self::StrictHierarchical,
            _ => Self::Automatic,
        }
    }
}

/// Parses the text of a `.PrjPcb` file. Lines it does not know are ignored.
///
/// # Examples
///
/// ```
/// let project = altium_tools::parse_prjpcb(
///     "[Design]\nHierarchyMode=3\n[Document1]\nDocumentPath=Main.SchDoc\n\
///      [ProjectVariant1]\nDescription=Lite\nVariation1=Designator=C2|Kind=1\n",
/// );
/// assert_eq!(project.documents, ["Main.SchDoc"]);
/// assert_eq!(project.net_scope, altium_tools::project::NetScope::Global);
/// assert_eq!(project.variants[0].name, "Lite");
/// ```
pub fn parse_prjpcb(text: &str) -> ProjectFile {
    parse(text).file
}

/// A project file with what only the project reader needs.
#[derive(Default)]
struct Parsed {
    file: ProjectFile,
    /// The documents with every spelling: two that differ in case are one file on Windows and
    /// can be two elsewhere, which only loading them tells.
    spellings: Vec<String>,
    /// Whether any section is one of a project.
    is_project: bool,
}

fn parse(text: &str) -> Parsed {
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
    let mut documents = HashSet::new();
    let mut spelled = HashSet::new();
    let mut spellings = Vec::new();
    let mut options: BTreeMap<&str, &str> = BTreeMap::new();
    let mut is_project = false;
    for (name, keys) in &sections {
        let upper = name.to_ascii_uppercase();
        is_project |= upper == "DESIGN"
            || ["DOCUMENT", "DEVICESHEET", "PARAMETER", "PROJECTVARIANT"]
                .iter()
                .any(|prefix| numbered(&upper, prefix).is_some());
        if upper == "DESIGN" {
            // A merge can leave two such sections: together they are the options.
            options.extend(keys.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        } else if ["DOCUMENT", "DEVICESHEET"]
            .iter()
            .any(|prefix| numbered(&upper, prefix).is_some())
        {
            if let Some(path) = keys
                .get("DOCUMENTPATH")
                .map(|s| s.trim())
                .filter(|p| !p.is_empty())
            {
                // Match the path identity used by the loader and SheetTargets.
                let exact = document_path(path);
                if documents.insert(fold(&exact)) {
                    out.documents.push(path.to_owned());
                }
                if spelled.insert(exact) {
                    spellings.push(path.to_owned());
                }
            }
        } else if numbered(&upper, "PARAMETER").is_some() {
            if let Some(name) = keys.get("NAME").map(|n| n.trim()).filter(|n| !n.is_empty()) {
                out.parameters.insert(
                    name.to_owned(),
                    keys.get("VALUE").cloned().unwrap_or_default(),
                );
            }
        } else if numbered(&upper, "PROJECTVARIANT").is_some() {
            // Altium names a variant by its description; the section name stands in when the
            // description is empty.
            let description = keys
                .get("DESCRIPTION")
                .map(|d| d.trim().to_owned())
                .filter(|d| !d.is_empty());
            let mut v = Variant::new(description.clone().unwrap_or_else(|| name.clone()));
            v.description = description;
            // Parameter variations name their part in a separate `ParamDesignatorN` key in
            // the files Altium writes; an inline `Designator=` is accepted too.
            let mut params: BTreeMap<&str, (BTreeMap<String, String>, Option<String>)> =
                BTreeMap::new();
            for (k, val) in keys {
                if numbered(k, "VARIATION").is_some() {
                    let variation = parse_variation(val);
                    if variation.designator.is_empty() {
                        continue;
                    }
                    let part = v.part_mut(&variation.designator);
                    if variation.kind == 1 {
                        part.dnp = Some(true);
                    } else if let Some(alternate) = variation.alternate {
                        part.alternate = Some(alternate);
                    }
                } else if let Some(n) = numbered(k, "PARAMVARIATION") {
                    params.entry(n).or_default().0 = pipe_fields(val);
                } else if let Some(n) = numbered(k, "PARAMDESIGNATOR")
                    && !val.trim().is_empty()
                {
                    params.entry(n).or_default().1 = Some(val.trim().to_owned());
                }
            }
            for (fields, designator) in params.into_values() {
                let des = designator
                    .or_else(|| fields.get("DESIGNATOR").cloned())
                    .unwrap_or_default();
                if des.is_empty() {
                    continue;
                }
                if let (Some(param), Some(value)) =
                    (fields.get("PARAMETERNAME"), fields.get("VARIANTVALUE"))
                {
                    v.part_mut(&des).fields.insert(param.clone(), value.clone());
                }
            }
            out.variants.push(v);
        }
    }
    out.net_scope = NetScope::from_mode(
        options
            .get("HIERARCHYMODE")
            .and_then(|v| v.trim().parse().ok()),
    );
    let text = |key: &str| {
        options
            .get(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    // A number, non-zero for on (as KiCad reads it), or T / TRUE.
    let flag = |key: &str| {
        options.get(key).is_some_and(|v| {
            let v = v.trim();
            v.parse::<i64>().map_or_else(
                |_| v.eq_ignore_ascii_case("T") || v.eq_ignore_ascii_case("TRUE"),
                |n| n != 0,
            )
        })
    };
    out.power_port_names_take_priority = flag("POWERPORTNAMESTAKEPRIORITY");
    out.allow_port_net_names = flag("ALLOWPORTNETNAMES");
    out.name_nets_hierarchically = flag("NAMENETSHIERARCHICALLY");
    out.channel_designator_format = text("CHANNELDESIGNATORFORMATSTRING");
    out.channel_room_separator = text("CHANNELROOMLEVELSEPERATOR");
    Parsed {
        file: out,
        spellings,
        is_project,
    }
}

/// Unique id paths, with `/` and without case.
fn normal_path(path: &str) -> String {
    let mut name = path.replace('\\', "/");
    name.make_ascii_lowercase();
    name
}

/// Resolve relative document paths lexically, including for in-memory
/// projects. A project may refer to a shared sheet in a sibling directory.
/// Leave absolute Windows paths (including UNC shares) intact.
fn document_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if is_absolute_document(&path) {
        return path;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|&p| p != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// Reads a project manifest in UTF-16 (with byte order mark), UTF-8 or Windows-1252.
pub fn parse_prjpcb_bytes(bytes: &[u8]) -> ProjectFile {
    parse_prjpcb(&project_text(bytes))
}

fn project_text(bytes: &[u8]) -> Cow<'_, str> {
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
        return Cow::Owned(String::from_utf16_lossy(&words));
    }
    // The mark decides: one bad byte must not turn every other character of the file, and the
    // mark before its first section, into something else.
    if let Some(text) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return String::from_utf8_lossy(text);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(crate::props::windows_1252(bytes)),
    }
}

/// AD23's `DesignatorManager` stores numbered rows keyed by a path of sheet
/// symbol UIDs followed by the component UID, separated by backslashes.
#[derive(Default)]
struct Annotation {
    uid: String,
    logical: String,
    physical: String,
    document: String,
    channel: String,
}

fn annotations(bytes: &[u8]) -> impl Iterator<Item = Annotation> + use<> {
    let mut rows: BTreeMap<String, Annotation> = BTreeMap::new();
    let mut active = false;
    for line in project_text(bytes)
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
    {
        if line.starts_with('[') {
            active = line.eq_ignore_ascii_case("[DesignatorManager]");
        } else if active && let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let field = key.trim_end_matches(|c: char| c.is_ascii_digit());
            if key.len() == field.len() {
                continue;
            }
            let row = rows.entry(key[field.len()..].to_owned()).or_default();
            let value = value.trim();
            match field.to_ascii_uppercase().as_str() {
                "UNIQUEID" => row.uid = normal_path(value),
                "LOGICALDESIGNATOR" => row.logical = value.to_owned(),
                "PHYSICALDESIGNATOR" => row.physical = value.to_owned(),
                "DOCUMENTNAME" => row.document = file_part(value).to_owned(),
                "CHANNELNAME" => row.channel = value.to_owned(),
                _ => {}
            }
        }
    }
    rows.into_values()
        .filter(|r| !r.physical.is_empty() && !r.uid.is_empty())
}

fn apply_annotations(schematic: &mut Schematic, rows: &[Annotation]) {
    if rows.is_empty() {
        return;
    }
    let mut by_path = HashMap::new();
    let mut by_part: HashMap<&str, Vec<&Annotation>> = HashMap::new();
    for row in rows {
        by_path.insert(row.uid.as_str(), row);
        by_part.entry(file_part(&row.uid)).or_default().push(row);
    }
    let mut counts = vec![0; schematic.sheets.len()];
    for inst in &schematic.instances {
        counts[inst.sheet] += 1;
    }
    for inst in &mut schematic.instances {
        let sheet = &mut schematic.sheets[inst.sheet];
        let file = file_part(&sheet.file_name);
        let path = inst.path.trim_end_matches('/');
        let mut channels = HashSet::new();
        for sym in &mut sheet.symbols {
            let Some(uid) = sym.uid.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            let full = format!("{path}/{uid}").to_ascii_lowercase();
            let row = by_path.get(full.as_str()).copied().or_else(|| {
                // Bluetooth Sentinel retains old parent UIDs on a re-linked sheet. Match
                // only a single placement with matching file, channel, logical name and UID.
                if counts[inst.sheet] != 1 {
                    return None;
                }
                let mut matches = by_part.get(file_part(&full))?.iter().copied().filter(|r| {
                    fold(&r.document) == fold(file)
                        && r.channel.eq_ignore_ascii_case(&inst.name)
                        && r.logical.eq_ignore_ascii_case(&sym.designator)
                });
                let row = matches.next()?;
                matches.next().is_none().then_some(row)
            });
            if let Some(row) = row {
                sym.instance_designators
                    .insert(inst.path.clone(), row.physical.clone());
                if counts[inst.sheet] > 1 && !row.channel.is_empty() {
                    channels.insert(row.channel.as_str());
                }
            }
        }
        // Equal sheet-symbol names can denote different physical rooms (e.g.
        // Red_LED1 through Red_LED6 in Bluetooth Sentinel). Keep the drawing
        // unchanged and trust the instance name only when all rows agree.
        if channels.len() == 1
            && let Some(name) = channels.into_iter().next()
            && name != inst.name
        {
            name.clone_into(&mut inst.name);
        }
    }
}

/// Index document identities once. Paths match as spelled first, and else without case when one
/// document has the path. Ambiguous file names require a matching path.
#[derive(Default)]
pub(super) struct SheetTargets<'a> {
    exact: HashMap<String, &'a str>,
    folded: HashMap<String, Option<&'a str>>,
    names: HashMap<String, Option<&'a str>>,
}

impl<'a> SheetTargets<'a> {
    fn new(files: &'a [String]) -> Self {
        let mut targets = Self::default();
        let index = |map: &mut HashMap<String, Option<&'a str>>, key: String, file: &'a str| {
            map.entry(key)
                .and_modify(|value| *value = None)
                .or_insert(Some(file));
        };
        for file in files {
            let path = document_path(file);
            index(&mut targets.names, fold(file_part(&path)), file);
            index(&mut targets.folded, fold(&path), file);
            targets.exact.insert(path, file);
        }
        targets
    }

    /// Resolve only declared documents. The revision folder disambiguates
    /// different managed copies sharing the same name.
    pub(super) fn resolve(&self, parent: &str, target: &str, revision: &str) -> Option<&'a str> {
        let find = |path: &str| {
            let exact = self.exact.get(path).copied();
            exact.or_else(|| self.folded.get(&fold(path)).copied().flatten())
        };
        let path = target.trim().replace('\\', "/");
        let base = file_part(&path);
        if base.is_empty() {
            return None;
        }
        // Of several files in one name only the whole can be a path.
        let single = base.contains(';') || !path.contains(';');
        let rev = revision.trim().trim_matches(['{', '}']);
        if single
            && rev.len() == 36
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
        if !is_absolute_document(&path)
            && let Some((dir, _)) = parent.replace('\\', "/").rsplit_once('/')
            && let Some(found) = find(&document_path(&format!("{dir}/{path}")))
        {
            return Some(found);
        }
        if let Some(root) = find(&document_path(&path)) {
            return Some(root);
        }
        // A folder that matches nothing (`Lib\Child.SchDoc`, an absolute path from another
        // machine) falls back to a base name that is unique in the manifest.
        // A file which fails to load still participates in this decision.
        self.names
            .get(&fold(base))
            .copied()
            .flatten()
            .filter(|_| single)
    }
}

/// `SheetTargets` has already resolved basename references against the full
/// manifest. Only exact paths can now establish parentage among loaded sheets.
fn placed_sheets(sheets: &[Sheet]) -> Vec<bool> {
    let path = |file: &str| file.replace('\\', "/");
    let mut exact = HashMap::new();
    let mut folded = HashMap::new();
    for (index, sheet) in sheets.iter().enumerate() {
        if !sheet.file_name.is_empty() {
            let path = path(&sheet.file_name);
            folded
                .entry(fold(&path))
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
            exact.insert(path, index);
        }
    }
    let mut placed = vec![false; sheets.len()];
    for sheet in sheets {
        for sym in &sheet.sheet_symbols {
            let file = path(&sym.file_name);
            let child = exact.get(&file).copied();
            if let Some(child) = child.or_else(|| folded.get(&fold(&file)).copied().flatten()) {
                placed[child] = true;
            }
        }
    }
    placed
}

/// Whether the project reader opens a document of this name.
fn is_read(document: &str) -> bool {
    FileKind::of(document).is_some_and(FileKind::is_read_in_project)
}

/// The most documents whose names differ in case only.
const MAX_SPELLINGS: usize = 4;

/// Documents already loaded, by path.
type Loaded = HashMap<String, Result<Vec<u8>, String>>;

/// The files of a project, by their paths from its folder.
struct Files<'a> {
    source: &'a mut dyn SourceFiles,
    /// The folder of the project in `source`: empty, or with a `/` at the end.
    folder: String,
}

impl Files<'_> {
    /// What the source calls the document at `rel`.
    fn path(&self, rel: &str) -> String {
        if is_absolute_document(rel) {
            return rel.to_owned();
        }
        let (mut folder, mut rest) = (self.folder.as_str(), rel);
        while let Some(up) = rest.strip_prefix("../") {
            let inner = folder.strip_suffix('/').unwrap_or_default();
            let start = inner.rfind('/').map_or(0, |i| i + 1);
            if matches!(&inner[start..], "" | "." | "..") || inner.ends_with(':') {
                break;
            }
            (folder, rest) = (&folder[..start], up);
        }
        format!("{folder}{rest}")
    }

    fn load(&mut self, rel: &str) -> Result<Cow<'_, [u8]>, String> {
        let path = self.path(rel);
        match self.source.read(&path) {
            Ok(Some(bytes)) => Ok(bytes),
            Ok(None) => Err("not found".to_owned()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// A loader of files as a source. It holds the last file, to lend it.
struct Loader<L, B> {
    load: L,
    last: Option<B>,
}

impl<L, B> SourceFiles for Loader<L, B>
where
    L: FnMut(&str) -> Result<B, String>,
    B: Deref<Target: AsRef<[u8]>>,
{
    fn read(&mut self, path: &str) -> io::Result<Option<Cow<'_, [u8]>>> {
        let bytes = (self.load)(path).map_err(io::Error::other)?;
        let bytes: &B = self.last.insert(bytes);
        Ok(Some(Cow::Borrowed((**bytes).as_ref())))
    }
}

/// The documents of `spellings` without the second spellings of one file. Two that differ in case
/// only are one file when the second does not load or holds the same bytes, as it does on
/// Windows. Only such documents are loaded here, and at most [`MAX_SPELLINGS`] of one name: a
/// small project file must not have one document read any number of times.
fn distinct_documents(
    spellings: Vec<String>,
    files: &mut Files<'_>,
    wanted: impl Fn(&str) -> bool,
) -> (Vec<String>, Loaded) {
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for document in &spellings {
        let path = document_path(document);
        groups.entry(fold(&path)).or_default().push(path);
    }
    let mut loaded = Loaded::new();
    let mut documents = Vec::new();
    for document in spellings {
        let path = document_path(&document);
        let group = groups.get(&fold(&path)).map_or(&[][..], Vec::as_slice);
        if group.len() > 1 {
            let Some(at) = group.iter().take(MAX_SPELLINGS).position(|p| *p == path) else {
                continue;
            };
            let first = at == 0;
            if wanted(&document) {
                let data = files.load(&path).map(Cow::into_owned);
                let mut known = loaded.values();
                let same = |other: &Result<Vec<u8>, String>| other.is_ok() && *other == data;
                if !first && (data.is_err() || known.any(same)) {
                    continue;
                }
                loaded.insert(path, data);
            } else if !first {
                continue;
            }
        }
        documents.push(document);
    }
    (documents, loaded)
}

/// The number after `prefix` in `key`, when the rest is all digits.
fn numbered<'k>(key: &'k str, prefix: &str) -> Option<&'k str> {
    key.strip_prefix(prefix)
        .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

/// One `VariationN` entry of a project variant.
struct Variation {
    designator: String,
    /// Altium's `TVariationKind`: 0 fitted as drawn (parameters may vary), 1 not fitted,
    /// 2 fitted as an alternate part.
    kind: i64,
    /// The alternate part, when the entry names one (any non-empty value from `AlternatePart`
    /// on) and is not "not fitted".
    alternate: Option<AlternatePart>,
}

/// Parses `Designator=C2|UniqueId=..|Kind=2|AlternatePart=X|AlternateComment=..`: every field
/// from `AlternatePart` on describes the alternate part, not the placed one.
///
/// `AlternatePart` holds the alternate's library reference. The later fields name the
/// alternate's properties, with or without an `Alternate` prefix (`AlternateComment`,
/// `Footprint`): `LibReference` replaces the library reference, `Library`/`LibraryName`/
/// `SourceLibraryName` give its library, `Footprint` its footprint, and every other field
/// (such as `Comment`, `Description`) becomes a field of the alternate under its name without
/// the prefix. Altium's API calls kind 2 the alternate-part kind; KiCad's importer also
/// applies an alternate written on a kind-0 entry, and so does this reader.
fn parse_variation(v: &str) -> Variation {
    let mut out = Variation {
        designator: String::new(),
        kind: 0,
        alternate: None,
    };
    let mut alternate: Option<AlternatePart> = None;
    for (k, val) in v.split('|').filter_map(|f| f.split_once('=')) {
        let (k, val) = (k.trim(), val.trim());
        if k.eq_ignore_ascii_case("ALTERNATEPART") {
            alternate.get_or_insert_default().lib_id = val.to_owned();
        } else if let Some(alt) = alternate.as_mut() {
            if val.is_empty() {
                continue;
            }
            let name = if k.len() > 9 && k.as_bytes()[..9].eq_ignore_ascii_case(b"ALTERNATE") {
                &k[9..]
            } else {
                k
            };
            match name.to_ascii_uppercase().as_str() {
                "LIBREFERENCE" | "LIBREF" => alt.lib_id = val.to_owned(),
                "LIBRARY" | "LIBRARYNAME" | "SOURCELIBRARYNAME" => {
                    alt.library = Some(val.to_owned());
                }
                "FOOTPRINT" => alt.footprint = Some(val.to_owned()),
                _ => {
                    alt.fields.insert(name.to_owned(), val.to_owned());
                }
            }
        } else if k.eq_ignore_ascii_case("DESIGNATOR") {
            out.designator = val.to_owned();
        } else if k.eq_ignore_ascii_case("KIND") {
            out.kind = val.parse().unwrap_or(0);
        }
    }
    out.alternate = alternate.filter(|a| {
        out.kind != 1
            && (!a.lib_id.is_empty()
                || a.library.is_some()
                || a.footprint.is_some()
                || !a.fields.is_empty())
    });
    out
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
///
/// # Examples
///
/// ```no_run
/// let design = altium_tools::read_project("designs/amplifier.PrjPcb".as_ref())?;
/// for sheet in design.schematic.iter().flat_map(|s| &s.sheets) {
///     println!("{}: {} symbols", sheet.file_name, sheet.symbols.len());
/// }
/// # Ok::<(), altium_tools::Error>(())
/// ```
pub fn read_project(path: &Path) -> Result<Design, Error> {
    let bytes = std::fs::read(path).map_err(Error::Io)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(read_project_with(&name, &bytes, |rel| {
        std::fs::read(document_file(dir, rel)).or_else(|e| {
            // Projects come from Windows, where names differ from the files in case only.
            // An absolute path is read as written: it does not live under `dir`.
            (!is_absolute_document(rel))
                .then(|| find_ignoring_case(dir, rel))
                .flatten()
                .ok_or(e)
                .and_then(std::fs::read)
                .map_err(|e| e.to_string())
        })
    }))
}

/// Whether a document path (after [`document_path`], `/` separators) is absolute: rooted
/// (`/srv/x`, `//server/share/x`) or on a drive (`C:/x`). Altium writes such paths for
/// documents on another drive or share than the project.
fn is_absolute_document(rel: &str) -> bool {
    rel.starts_with('/') || rel.as_bytes().get(1) == Some(&b':')
}

/// The file a project document path names: an absolute path as written (with Windows
/// separators on Windows, so drive and UNC roots survive), else the path under `dir`.
/// Rebuilding an absolute path from its `/`-separated parts would drop its root.
fn document_file(dir: &Path, rel: &str) -> PathBuf {
    if is_absolute_document(rel) {
        if cfg!(windows) {
            PathBuf::from(rel.replace('/', "\\"))
        } else {
            PathBuf::from(rel)
        }
    } else {
        dir.join(rel.split('/').collect::<PathBuf>())
    }
}

/// The file at `rel` (`/` separators) under `dir`, matching names without case. Of several
/// matches the exact one comes first and then the order of the names; a folder without the file
/// gives way to the next.
fn find_ignoring_case(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut dir = dir.to_path_buf();
    let mut rest = rel;
    let part = loop {
        if rest.is_empty() {
            return (!dir.is_dir()).then_some(dir);
        }
        let (part, tail) = rest.split_once('/').unwrap_or((rest, ""));
        rest = tail;
        match part {
            "" | "." => {}
            ".." => dir.push(part),
            _ => break part,
        }
    };
    let exact = dir.join(part);
    if exact.exists()
        && let Some(found) = find_ignoring_case(&exact, rest)
    {
        return Some(found);
    }
    let name = fold(part);
    let mut matches: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            let entry = entry.file_name();
            entry.to_str().is_some_and(|n| n != part && fold(n) == name)
        })
        .map(|entry| entry.path())
        .collect();
    matches.sort();
    matches
        .iter()
        .find_map(|path| find_ignoring_case(path, rest))
}

/// Reads an Altium project from any file source, such as files held in memory on the web.
///
/// `name` is the project file name and `bytes` its contents. `load` receives each document's
/// path relative to the project folder, with `/` separators, and returns its bytes or a reason
/// it cannot. Documents that fail are reported as diagnostics.
///
/// # Examples
///
/// ```
/// let project = b"[Document1]\nDocumentPath=Sheets\\Main.SchDoc\n";
/// let design = altium_tools::read_project_with("demo.PrjPcb", project, |path| {
///     assert_eq!(path, "Sheets/Main.SchDoc");
///     std::fs::read("tests/samples/simple.SchDoc").map_err(|e| e.to_string())
/// });
/// assert_eq!(design.schematic.unwrap().sheets[0].symbols.len(), 3);
/// ```
pub fn read_project_with(
    name: &str,
    bytes: &[u8],
    load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Design {
    read_project_with_time(name, bytes, &crate::DocumentTime::now(), load)
}

/// Like [`read_project_with`], using the same supplied date and time across
/// schematic sheets and the board. Useful for reproducible design exports.
pub fn read_project_with_time(
    name: &str,
    bytes: &[u8],
    at: &crate::DocumentTime,
    load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Design {
    let options = ProjectOptions {
        time: at.clone(),
        skip_board: false,
    };
    open_project(name, bytes, &options, load).design
}

/// Options for [`open_project`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOptions {
    /// The time that documents print.
    pub time: crate::DocumentTime,
    /// Reads the sheets alone, for a list of what a project holds: no board is loaded, and
    /// [`ProjectDocuments::board`] is the first one listed. Parts of repeated sheets can have
    /// other names then, where only the board tells the order of the channels.
    pub skip_board: bool,
}

impl Default for ProjectOptions {
    /// The time is now, and the board is read.
    ///
    /// # Panics
    ///
    /// With the feature `clock` in a browser, as [`DocumentTime::now`](crate::DocumentTime::now).
    fn default() -> Self {
        Self {
            time: crate::DocumentTime::now(),
            skip_board: false,
        }
    }
}

/// Reads an Altium project as [`read_project_with`] does, and tells which file each part of the
/// design came from.
///
/// `load` can return anything that holds bytes, such as a `Vec<u8>` or an `Arc<Vec<u8>>`, so a
/// caller that keeps its files does not copy them. It is not asked for documents that are not
/// read: libraries, and the boards after the first one that could be read.
///
/// # Examples
///
/// ```
/// use altium_tools::project::{ProjectOptions, open_project};
/// use std::sync::Arc;
///
/// let project = b"[Document1]\nDocumentPath=Main.PcbDoc\n[Document2]\nDocumentPath=Jig.PcbDoc\n";
/// let board = Arc::new(std::fs::read("tests/samples/simple.PcbDoc")?);
/// let opened = open_project("demo.PrjPcb", project, &ProjectOptions::default(), |path| {
///     assert_eq!(path, "Main.PcbDoc");
///     Ok(Arc::clone(&board))
/// });
/// assert_eq!(opened.design.board.unwrap().components.len(), 3);
/// assert_eq!(opened.documents.board.as_deref(), Some("Main.PcbDoc"));
/// assert_eq!(opened.documents.other_boards, ["Jig.PcbDoc"]);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn open_project<B: Deref<Target: AsRef<[u8]>>>(
    name: &str,
    bytes: &[u8],
    options: &ProjectOptions,
    load: impl FnMut(&str) -> Result<B, String>,
) -> OpenedProject {
    let mut source = Loader { load, last: None };
    let files = Files {
        source: &mut source,
        folder: String::new(),
    };
    open_with(name, bytes, options, files)
}

/// [`open_project`] with the files of a [`SourceFiles`], which holds them by their paths and not by
/// those from the project's folder: the documents of `designs/amp.PrjPcb` are asked for, and named in
/// [`OpenedProject::documents`], as `designs/Main.PcbDoc`. The bytes of the project file are given
/// apart, so that the caller tells when it is not there.
///
/// Put the source into an [`ecad_model::files::Tracked`] to learn every file that was asked for.
///
/// # Examples
///
/// ```
/// use altium_tools::project::{ProjectOptions, open_project_files};
/// use std::collections::BTreeMap;
///
/// let project = b"[Document1]\nDocumentPath=Main.PcbDoc\n".to_vec();
/// let board = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let mut files = BTreeMap::from([("designs/Main.PcbDoc".to_owned(), board)]);
/// let options = ProjectOptions::default();
/// let opened = open_project_files("designs/amp.PrjPcb", &project, &options, &mut files);
/// assert_eq!(opened.design.source.board_file.as_deref(), Some("designs/Main.PcbDoc"));
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn open_project_files(
    path: &str,
    bytes: &[u8],
    options: &ProjectOptions,
    source: &mut dyn SourceFiles,
) -> OpenedProject {
    let name = file_part(path);
    let folder = path[..path.len() - name.len()].replace('\\', "/");
    open_with(name, bytes, options, Files { source, folder })
}

fn open_with(
    name: &str,
    bytes: &[u8],
    options: &ProjectOptions,
    mut source: Files<'_>,
) -> OpenedProject {
    let ProjectOptions {
        time: at,
        skip_board,
    } = options;
    let Parsed {
        file: project,
        spellings,
        is_project,
    } = parse(&project_text(bytes));
    let params = crate::parameters::Parameters::new(&project.parameters, at);
    let format = project
        .channel_designator_format
        .as_deref()
        .unwrap_or("$Component_$RoomName");
    let indexed = format.eq_ignore_ascii_case("$Component_$ChannelIndex");
    let mut source_paths = Vec::new();
    let mut design = Design::new(SourceFormat::Altium, name);
    design.variants = project.variants;
    if !is_project {
        design.diagnostics.push(Diagnostic::warning(
            "altium.project.empty",
            "The file has no section of a project; it may be another kind of file",
        ));
    }
    let wanted = |document: &str| {
        is_read(document) && !(*skip_board && FileKind::of(document) == Some(FileKind::Board))
    };
    let (documents, mut loaded) = distinct_documents(spellings, &mut source, wanted);
    let mut files = ProjectDocuments::default();
    let targets = SheetTargets::new(&documents);
    // Whether a sheet or board is missing here, so that parts can be too.
    let mut incomplete = *skip_board;
    let mut sheets = Vec::new();
    let mut facts: Vec<crate::sch::SheetFacts> = Vec::new();
    let mut physical_names = Vec::new();
    let mut harnesses = harness::Definitions::default();
    let mut missing_harness = false;
    for doc in &documents {
        let Some(kind) = FileKind::of(doc) else {
            continue;
        };
        let rel = document_path(doc);
        let path = source.path(&rel);
        if !kind.is_read_in_project() || kind == FileKind::Board && *skip_board {
            files.add(kind, path);
            continue;
        }
        if kind == FileKind::Board && files.board.is_some() {
            design.diagnostics.push(Diagnostic::info(
                "altium.project.extra-board",
                format!("{doc} is a second PCB document; only the first is read"),
            ));
            files.add(kind, path);
            continue;
        }
        let data = match loaded.remove(&rel) {
            Some(known) => known.map(Cow::Owned),
            None => source.load(&rel),
        };
        let data = match data {
            Ok(d) => d,
            Err(e) => {
                missing_harness |= kind == FileKind::Harness;
                incomplete |= !matches!(kind, FileKind::Harness | FileKind::Annotation);
                files.missing.push(path);
                design.diagnostics.push(Diagnostic::warning(
                    "altium.project.missing-document",
                    format!("{doc}: {e}"),
                ));
                continue;
            }
        };
        let data = &*data;
        let result = match kind {
            FileKind::Harness => {
                harnesses.read(data);
                files.add(kind, path);
                continue;
            }
            FileKind::Annotation => {
                physical_names.extend(annotations(data));
                files.add(kind, path);
                continue;
            }
            FileKind::Board => {
                let paths = indexed.then_some(&mut source_paths);
                crate::pcb::read_document(doc, data, &params, paths).map(|d| (d, None))
            }
            _ => crate::sch::read_project_schdoc(doc, data, &targets)
                .map(|(d, facts)| (d, Some(facts))),
        };
        match result {
            Ok((mut d, mut known)) => {
                if kind == FileKind::Board {
                    design.source.board_file = Some(path.clone());
                }
                files.add(kind, path);
                design.diagnostics.append(&mut d.diagnostics);
                if let Some(s) = d.schematic {
                    for sheet in s.sheets {
                        sheets.push(sheet);
                        facts.push(known.take().unwrap_or_default());
                    }
                } else {
                    design.board = d.board;
                }
            }
            Err(e) => {
                incomplete = true;
                files.unreadable.push(path);
                design.diagnostics.push(Diagnostic::error(
                    "altium.project.document",
                    format!("{doc}: {e}"),
                ));
            }
        }
    }
    if !sheets.is_empty() {
        let mut copies = MAX_REPEATED_ITEMS;
        let mut missing_sheets = Listed::default();
        for sheet in &mut sheets {
            if !split_sheet_lists(
                sheet,
                &documents,
                &targets,
                &mut copies,
                &mut missing_sheets,
            ) {
                design.diagnostics.push(repeat_limit(&sheet.name));
            }
        }
        if !missing_sheets.is_empty() {
            design.diagnostics.push(Diagnostic::warning(
                "altium.project.missing-sheet",
                format!(
                    "Sheet symbols name files that are not among the documents: {missing_sheets}"
                ),
            ));
        }
        // Select the top sheet using the same path match as the hierarchy.
        let placed = placed_sheets(&sheets);
        if let Some(top) = placed.iter().position(|&p| !p) {
            let t = sheets.remove(top);
            sheets.insert(0, t);
            let f = facts.remove(top);
            facts.insert(0, f);
        }
        // Project parameters answer special strings that the sheet itself does not define.
        for (sheet, facts) in sheets.iter_mut().zip(&facts) {
            let mut own: HashSet<String> = sheet.title_block.keys().map(|k| fold(k)).collect();
            for (name, value) in &project.parameters {
                if own.insert(fold(name)) {
                    sheet.title_block.insert(name.clone(), value.clone());
                }
            }
            let written: Vec<String> = facts
                .open_texts
                .iter()
                .map(|(i, named)| std::mem::replace(&mut sheet.texts[*i].text, named.clone()))
                .collect();
            params.sheet(sheet);
            // What the project does not know either shows as the file has it.
            for ((i, named), written) in facts.open_texts.iter().zip(written) {
                let text = &mut sheet.texts[*i].text;
                if text == named {
                    *text = written;
                }
            }
        }
        for sheet in &mut sheets {
            if !expand_repeated_sheet_symbols(sheet, &mut copies) {
                design.diagnostics.push(repeat_limit(&sheet.name));
            }
        }
        let mut schematic = Schematic {
            sheets,
            labels_name_nets_before_power: !project.power_port_names_take_priority,
            ports_name_nets: Some(project.allow_port_net_names),
            higher_level_names_win: Some(project.name_nets_hierarchically),
            ..Schematic::default()
        };
        if let Err(message) = schematic.try_build_instances_by_path() {
            design
                .diagnostics
                .push(Diagnostic::error("altium.sch.instance-limit", message));
        }
        let scope = apply_net_scope(&mut schematic, &facts, project.net_scope);
        if !missing_harness {
            let resolved = harnesses.resolve(&mut schematic);
            if resolved > 0 {
                design.diagnostics.push(Diagnostic::info(
                    "altium.project.harness-type",
                    format!("Used declared child harness types for {resolved} sheet entries with unknown types"),
                ));
            }
        }
        let mut placements = HashMap::new();
        for (c, path) in design
            .board
            .iter()
            .flat_map(|b| &b.components)
            .zip(source_paths)
        {
            if !path.is_empty() {
                placements
                    .entry(normal_path(&path))
                    .and_modify(|v| *v = "")
                    .or_insert(c.designator.as_str());
            }
        }
        let named = channel_designators(
            &mut schematic,
            format,
            project.channel_room_separator.as_deref().unwrap_or("_"),
            &placements,
        );
        if !named {
            incomplete = true;
            design.diagnostics.push(Diagnostic::warning(
                "altium.sch.repeat-limit",
                format!(
                    "Repeated sheets have more than {MAX_CHANNEL_DESIGNATORS} parts, or very long \
                     designators; the rest have the designator of the sheet"
                ),
            ));
        }
        apply_annotations(&mut schematic, &physical_names);
        design.diagnostics.push(Diagnostic::info(
            "altium.project.net-scope",
            format!(
                "net identifier scope {:?}, used as {scope:?}",
                project.net_scope
            ),
        ));
        design.schematic = Some(schematic);
    }
    if !incomplete {
        design.diagnostics.extend(unknown_variant_parts(&design));
    }
    design.diagnostics.extend(params.limit());
    OpenedProject {
        design,
        documents: files,
    }
}

/// Tells which parts of the variants no part of the design is: a variant changes only the parts
/// whose designator it names.
fn unknown_variant_parts(design: &Design) -> Option<Diagnostic> {
    let mut known: HashSet<&str> = HashSet::new();
    if let Some(board) = &design.board {
        known.extend(board.components.iter().map(|c| c.designator.as_str()));
    }
    if let Some(schematic) = &design.schematic {
        for symbol in schematic.sheets.iter().flat_map(|sheet| &sheet.symbols) {
            // On a sheet placed more than once these are the parts, not the symbol itself.
            if symbol.instance_designators.is_empty() {
                known.insert(&symbol.designator);
            }
            known.extend(symbol.instance_designators.values().map(String::as_str));
        }
    }
    if design.board.is_none() && design.schematic.is_none() {
        return None;
    }
    let mut unknown = Listed::default();
    for variant in &design.variants {
        for part in variant.parts.keys() {
            if !known.contains(part.as_str()) {
                unknown.add(|| format!("{part} in {}", variant.name));
            }
        }
    }
    (!unknown.is_empty()).then(|| {
        Diagnostic::info(
            "altium.project.variant-part",
            format!("Variants change parts that the design does not have: {unknown}"),
        )
    })
}

/// `Repeat(Name, First, Last)` in `text` (ASCII case-insensitive, spaces allowed):
/// the channel identifier and the index range.
fn parse_repeat(text: &str) -> Option<(String, i64, i64)> {
    let t = text.trim();
    let head = t.get(..7)?;
    if !head.eq_ignore_ascii_case("repeat(") || !t.ends_with(')') {
        return None;
    }
    let args: Vec<&str> = t[7..t.len() - 1].split(',').map(str::trim).collect();
    match args.as_slice() {
        [name, first, last] => {
            let (first, last) = (first.parse().ok()?, last.parse().ok()?);
            (!name.is_empty() && 0 <= first && first <= last && last - first < 1024)
                .then(|| ((*name).to_owned(), first, last))
        }
        _ => None,
    }
}

/// The port name inside a `Repeat(Port)` sheet entry name.
fn repeat_entry(text: &str) -> Option<&str> {
    let t = text.trim();
    let head = t.get(..7)?;
    (head.eq_ignore_ascii_case("repeat(") && t.ends_with(')') && !t.contains(','))
        .then(|| t[7..t.len() - 1].trim())
        .filter(|port| !port.is_empty())
}

/// Reserve explicit IDs, including ones that appear later in the file,
/// before generating replacements for duplicate or missing path segments.
pub(super) fn distinct_sheet_ids(sheet: &mut Sheet) {
    let mut reserved = HashSet::new();
    let mut duplicates = Vec::new();
    for (i, symbol) in sheet.sheet_symbols.iter().enumerate() {
        let key = symbol.uid.as_ref().unwrap_or(&symbol.name);
        if key.is_empty() || !reserved.insert(key.clone()) {
            duplicates.push(i);
        }
    }
    let mut next = 1;
    for i in duplicates {
        let symbol = &mut sheet.sheet_symbols[i];
        let key = symbol.uid.as_ref().unwrap_or(&symbol.name);
        next = next.max(i + 1);
        symbol.uid = Some(fresh_id(&mut reserved, key, &mut next));
    }
}

fn fresh_id(reserved: &mut HashSet<String>, key: &str, next: &mut usize) -> String {
    loop {
        let id = format!("{key}-{next}");
        *next += 1;
        if reserved.insert(id.clone()) {
            return id;
        }
    }
}

/// The warning that `sheet` keeps sheet symbols that stand for several sheets.
fn repeat_limit(sheet: &str) -> Diagnostic {
    Diagnostic::warning(
        "altium.sch.repeat-limit",
        format!(
            "{sheet}: more than {MAX_REPEATED_CHANNELS} repeated channels, or more than \
             {MAX_REPEATED_ITEMS} sheet entries of them in the project; the rest are left as \
             single sheet symbols"
        ),
    )
}

/// What a copy of `symbol` costs of [`MAX_REPEATED_ITEMS`]: itself, its entries with their drawing, and
/// one more for every 256 bytes of text.
fn copy_cost(symbol: &SheetSymbol) -> usize {
    let text = |t: &Option<Text>| t.as_ref().map_or(0, |t| t.text.len());
    let mut bytes = symbol.name.len()
        + symbol.file_name.len()
        + symbol.uid.as_ref().map_or(0, String::len)
        + text(&symbol.name_text)
        + text(&symbol.file_text);
    let mut items = 1 + symbol.pins.len();
    for pin in &symbol.pins {
        items += pin.graphics.len();
        bytes += pin.text.text.len();
        bytes += pin
            .parameters
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>();
    }
    items + bytes / 256
}

/// Takes `count` copies of `symbol` from both limits, or nothing when one is too small.
fn take_copies(
    count: usize,
    symbol: &SheetSymbol,
    channels: &mut usize,
    items: &mut usize,
) -> bool {
    let cost = count.saturating_mul(copy_cost(symbol));
    let (Some(c), Some(i)) = (channels.checked_sub(count), items.checked_sub(cost)) else {
        return false;
    };
    (*channels, *items) = (c, i);
    true
}

/// Makes `symbol` a copy that draws nothing over the first one.
fn hide_copy(symbol: &mut SheetSymbol) {
    // A missing caption makes the renderer draw a default one.
    for caption in [&mut symbol.name_text, &mut symbol.file_text] {
        caption
            .get_or_insert_with(|| caption_at(symbol.position, String::new()))
            .visible = false;
    }
    for pin in &mut symbol.pins {
        pin.text.visible = false;
    }
}

fn caption_at(position: Point, text: String) -> Text {
    Text {
        text,
        position,
        rotation: 0.0,
        style: TextStyle::default(),
        visible: true,
    }
}

/// A sheet symbol can name several files, with `;` between them: each gets a sheet symbol of its
/// own here, at the same place and with the same entries, so that each file is placed. The first
/// keeps the drawing. Names of files that are not among `documents` go to `missing`.
///
/// The limits are those of [`expand_repeated_sheet_symbols`]; false when one is passed.
fn split_sheet_lists(
    sheet: &mut Sheet,
    documents: &[String],
    targets: &SheetTargets<'_>,
    items: &mut usize,
    missing: &mut Listed,
) -> bool {
    let declared: HashSet<&str> = documents.iter().map(String::as_str).collect();
    // The sheet's own reader has resolved every name that is one file.
    if sheet
        .sheet_symbols
        .iter()
        .all(|s| declared.contains(s.file_name.as_str()))
    {
        return true;
    }
    let mut channels = MAX_REPEATED_CHANNELS;
    let mut within = true;
    let mut out = Vec::with_capacity(sheet.sheet_symbols.len());
    let mut reserved = sheet_ids(sheet);
    let mut suffix = 1;
    for mut symbol in std::mem::take(&mut sheet.sheet_symbols) {
        let list = symbol.file_name.clone();
        if declared.contains(list.as_str()) || list.trim().is_empty() {
            out.push(symbol);
            continue;
        }
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        for name in list.split(';').map(str::trim).filter(|n| !n.is_empty()) {
            match targets.resolve(&sheet.file_name, name, "") {
                Some(file) if seen.insert(file) => files.push(file),
                Some(_) => {}
                None => missing.add(|| name.to_owned()),
            }
        }
        if files.is_empty() || !take_copies(files.len(), &symbol, &mut channels, items) {
            within &= files.is_empty();
            out.push(symbol);
            continue;
        }
        symbol
            .file_text
            .get_or_insert_with(|| caption_at(symbol.position, list));
        for (k, file) in files.into_iter().enumerate() {
            let mut copy = symbol.clone();
            file.clone_into(&mut copy.file_name);
            if k > 0 {
                let base = symbol.uid.as_deref().unwrap_or(&symbol.name);
                copy.uid = Some(fresh_id(&mut reserved, base, &mut suffix));
                hide_copy(&mut copy);
            }
            out.push(copy);
        }
    }
    sheet.sheet_symbols = out;
    within
}

/// The ids that tell the sheet symbols of `sheet` apart.
fn sheet_ids(sheet: &Sheet) -> HashSet<String> {
    let ids = sheet.sheet_symbols.iter();
    ids.map(|s| s.uid.as_ref().unwrap_or(&s.name).clone())
        .collect()
}

/// Expands every sheet symbol named `Repeat(Name, First, Last)` into one sheet symbol per
/// channel index `i`, named `Name<i>` (Altium's multi-channel design: the channel designator
/// is the identifier followed by the index), so each channel becomes its own sheet instance.
///
/// Sheet entries named `Repeat(Port)` connect the parent's net `Port<i>` to the child port
/// `Port` of channel `i`: the model joins a sheet entry by position, so each channel's entry is
/// moved `k + 1` nanometres into the symbol body (off any wire or bus end) and a hidden local
/// net label `Port<i>` is placed there. Other entries stay where they are and are shared by all
/// channels. The first channel keeps the drawing; the copies draw nothing new (their texts are
/// hidden and their shapes coincide with the first).
///
/// At most [`MAX_REPEATED_CHANNELS`] channels are made per sheet, and `items` limits what is
/// copied; a symbol that would pass one stays one sheet symbol with its name as written, and the
/// result is false (AS6-3).
fn expand_repeated_sheet_symbols(sheet: &mut Sheet, items: &mut usize) -> bool {
    if !sheet
        .sheet_symbols
        .iter()
        .any(|s| parse_repeat(&s.name).is_some())
    {
        return true;
    }
    let mut channels = MAX_REPEATED_CHANNELS;
    let mut within = true;
    let mut expanded = Vec::with_capacity(sheet.sheet_symbols.len());
    let mut hidden_labels = Vec::new();
    let mut reserved = sheet_ids(sheet);
    let mut suffix = 1;
    for symbol in std::mem::take(&mut sheet.sheet_symbols) {
        let Some((name, first, last)) = parse_repeat(&symbol.name) else {
            expanded.push(symbol);
            continue;
        };
        // `parse_repeat` keeps `last - first` below 1024, so this fits.
        let count = (last - first + 1) as usize;
        if !take_copies(count, &symbol, &mut channels, items) {
            within = false;
            expanded.push(symbol);
            continue;
        }
        for (k, index) in (first..=last).enumerate() {
            let mut channel = symbol.clone();
            channel.name = format!("{name}{index}");
            let base = symbol.uid.as_deref().unwrap_or(&symbol.name);
            let id = format!("{base}{index}");
            channel.uid = Some(if reserved.insert(id.clone()) {
                id
            } else {
                fresh_id(&mut reserved, &id, &mut suffix)
            });
            if k > 0 {
                hide_copy(&mut channel);
            }
            for pin in &mut channel.pins {
                let Some(port) = repeat_entry(&pin.text.text).map(str::to_owned) else {
                    continue;
                };
                let (sin, cos) = pin.text.rotation.to_radians().sin_cos();
                let step = (k + 1) as f64;
                let at = Point::from_f64(
                    pin.text.position.x as f64 + cos * step,
                    pin.text.position.y as f64 + sin * step,
                );
                pin.text.position = at;
                pin.text.text.clone_from(&port);
                let mut text = pin.text.clone();
                text.text = format!("{port}{index}");
                text.visible = false;
                hidden_labels.push(NetLabel {
                    kind: LabelKind::Local,
                    shape: LabelShape::None,
                    text,
                    graphics: Vec::new(),
                    length: None,
                    parameters: BTreeMap::new(),
                });
            }
            expanded.push(channel);
        }
    }
    sheet.sheet_symbols = expanded;
    sheet.labels.extend(hidden_labels);
    within
}

/// The most channels `Repeat(…)` sheet symbols make on one sheet: far above any real design,
/// and it keeps a small hostile sheet from cloning its symbols a thousand times each.
const MAX_REPEATED_CHANNELS: usize = 4096;
/// The most sheet symbols, entries and drawing items that the copies of a project hold: a sheet symbol can have
/// thousands of entries, and each copy has them all.
const MAX_REPEATED_ITEMS: usize = 262_144;
/// The most designators for the parts of repeated sheets in a project, which are channels times
/// parts, and the most bytes of them with their paths.
const MAX_CHANNEL_DESIGNATORS: usize = 1_000_000;
const MAX_CHANNEL_DESIGNATOR_BYTES: usize = 128 << 20;
/// The longest such designator. The format can name the room any number of times.
const MAX_DESIGNATOR: usize = 4096;

/// Gives ports, net labels and power ports the reach the project's net identifier scope gives
/// them, and returns the scope used (automatic resolved). `ports[i]` lists the port labels of
/// sheet `i`.
fn apply_net_scope(
    schematic: &mut Schematic,
    facts: &[crate::sch::SheetFacts],
    scope: NetScope,
) -> NetScope {
    let has_entries = schematic
        .sheets
        .iter()
        .any(|s| s.sheet_symbols.iter().any(|x| !x.pins.is_empty()));
    let has_ports = facts.iter().any(|f| !f.ports.is_empty());
    let scope = match scope {
        NetScope::Automatic if has_entries => NetScope::Hierarchical,
        NetScope::Automatic if has_ports => NetScope::Flat,
        NetScope::Automatic => NetScope::Global,
        other => other,
    };
    let hierarchical = matches!(scope, NetScope::Hierarchical | NetScope::StrictHierarchical);
    // A sheet that no sheet symbol places has no parent to connect to: its ports stay global.
    let mut placed = vec![false; schematic.sheets.len()];
    for inst in &schematic.instances {
        if inst.parent.is_some() {
            placed[inst.sheet] = true;
        }
    }
    for (i, sheet) in schematic.sheets.iter_mut().enumerate() {
        if hierarchical && placed[i] {
            for &l in facts.get(i).map_or(&[][..], |f| &f.ports) {
                if let Some(label) = sheet.labels.get_mut(l) {
                    label.kind = LabelKind::Hierarchical;
                }
            }
        }
        if scope == NetScope::StrictHierarchical {
            for label in &mut sheet.labels {
                if label.kind == LabelKind::Power {
                    label.kind = LabelKind::Local;
                }
            }
        }
    }
    if scope == NetScope::Global {
        promote_net_labels(schematic);
    }
    scope
}

/// Under the global scope, net labels join across sheets: every named net label becomes a
/// global label, so the net carries the label's own name as Altium names it (and its PCB).
/// Blank names and harness bus groups (`{…}`) stay local.
///
/// KiCad's importer (`ApplyNetIdentifierScope`) promotes only names used on more than one
/// sheet instance or equal to a power port's name. A name on one sheet instance joins the same
/// items either way; only its generated name differs: a sheet-local `/NAME` in place of the
/// `NAME` the Altium board uses (50 nets of `eDP_adapter_dvt1` in the end-to-end probe), so
/// every name is promoted here.
fn promote_net_labels(schematic: &mut Schematic) {
    for sheet in &mut schematic.sheets {
        for label in &mut sheet.labels {
            let name = label.text.text.as_str();
            if label.kind == LabelKind::Local && !name.trim().is_empty() && !name.starts_with('{') {
                label.kind = LabelKind::Global;
            }
        }
    }
}

/// Names the components of every sheet placed more than once per channel, in
/// `SchSymbol::instance_designators`, after the project's channel designator format.
///
/// The room name of a channel is the name of the sheet symbol that places it, prefixed by the
/// room names of enclosing channels (sheets that are themselves placed more than once) joined
/// by `separator`. An indexed channel uses its placement number when known, otherwise
/// the sheet's one-based instance order. The prefix is the sheet symbol's name.
///
/// False when a limit is reached; the parts from there on keep the designator of the sheet.
fn channel_designators(
    schematic: &mut Schematic,
    format: &str,
    separator: &str,
    placements: &HashMap<String, &str>,
) -> bool {
    let mut left = MAX_CHANNEL_DESIGNATORS;
    let mut bytes_left = MAX_CHANNEL_DESIGNATOR_BYTES;
    let mut within = true;
    let mut count = vec![0usize; schematic.sheets.len()];
    for inst in &schematic.instances {
        count[inst.sheet] += 1;
    }
    let indexed = format.eq_ignore_ascii_case("$Component_$ChannelIndex");
    let placed = placed_indices(schematic, &count, placements);
    let mut ordinal = vec![0usize; schematic.sheets.len()];
    for (i, placed) in placed.into_iter().enumerate() {
        let inst = &schematic.instances[i];
        if inst.parent.is_none() || count[inst.sheet] < 2 {
            continue;
        }
        ordinal[inst.sheet] += 1;
        let mut rooms = Vec::new();
        let mut length = 0;
        let mut cur = Some(i);
        // A room beyond the longest designator is not needed whole.
        while let Some(c) = cur.filter(|_| length <= MAX_DESIGNATOR) {
            let x = &schematic.instances[c];
            if x.parent.is_some() && count[x.sheet] > 1 {
                rooms.push(x.name.as_str());
                length += x.name.len() + separator.len();
            }
            cur = x.parent;
        }
        rooms.reverse();
        let channel = Channel {
            room: rooms.join(separator),
            prefix: inst.name.clone(),
            index: placed.unwrap_or(ordinal[inst.sheet]),
        };
        let path = inst.path.clone();
        for sym in &mut schematic.sheets[inst.sheet].symbols {
            if !within {
                break;
            }
            if sym.designator.is_empty() {
                continue;
            }
            let name = channel.designator(format, &sym.designator);
            let taken = name.and_then(|name| {
                left = left.checked_sub(1)?;
                bytes_left = bytes_left.checked_sub(name.len() + path.len())?;
                Some(name)
            });
            if let Some(name) = taken {
                sym.instance_designators.insert(path.clone(), name);
            } else {
                within = false;
            }
        }
        if indexed {
            // Use the compiled channel suffix for local net names. The parent
            // sheet symbol still holds the authored name and its drawing.
            schematic.instances[i].name = channel.index.to_string();
        }
    }
    within
}

// The order of repeated sheet symbols can change after the board was placed.
// Accept a saved order only if every placement identifies one index and the
// set for that sheet is a permutation of 1..=count. A stale or partial board
// must not give two instances the same physical components.
fn placed_indices(
    schematic: &Schematic,
    counts: &[usize],
    placements: &HashMap<String, &str>,
) -> Vec<Option<usize>> {
    let mut indices = vec![None; schematic.instances.len()];
    if placements.is_empty() {
        return indices;
    }
    let mut used = HashSet::new();
    let mut invalid = HashSet::new();
    for (i, inst) in schematic.instances.iter().enumerate() {
        if counts[inst.sheet] < 2 {
            continue;
        }
        let mut matches = schematic.sheets[inst.sheet]
            .symbols
            .iter()
            .filter_map(|sym| {
                let path = format!("{}/{}", inst.path.trim_end_matches('/'), sym.uid.as_ref()?)
                    .to_ascii_lowercase();
                let physical = placements.get(&path)?;
                let (logical, suffix) = physical.rsplit_once('_')?;
                if !logical.eq_ignore_ascii_case(&sym.designator) {
                    return None;
                }
                suffix.parse::<usize>().ok()
            });
        if let Some(index) = matches.next()
            && (1..=counts[inst.sheet]).contains(&index)
            && matches.all(|n| n == index)
            && used.insert((inst.sheet, index))
        {
            indices[i] = Some(index);
        } else {
            invalid.insert(inst.sheet);
        }
    }
    for (i, inst) in schematic.instances.iter().enumerate() {
        if invalid.contains(&inst.sheet) {
            indices[i] = None;
        }
    }
    indices
}

/// One channel of a sheet placed more than once.
struct Channel {
    room: String,
    prefix: String,
    index: usize,
}

impl Channel {
    /// Expands `$Component`, `$ComponentPrefix`, `$ComponentIndex`, `$RoomName`,
    /// `$ChannelPrefix`, `$ChannelIndex` and `$ChannelAlpha` (ASCII case-insensitive) in
    /// `format`; other text is copied. `None` when it is longer than [`MAX_DESIGNATOR`].
    fn designator(&self, format: &str, component: &str) -> Option<String> {
        let digits = component.len()
            - component
                .bytes()
                .rev()
                .take_while(u8::is_ascii_digit)
                .count();
        let (prefix, index) = component.split_at(digits);
        let alpha = alpha(self.index);
        let index_text = self.index.to_string();
        // Longer names first, so that `$Component` does not eat `$ComponentPrefix`.
        let tokens: [(&str, &str); 7] = [
            ("$componentprefix", prefix),
            ("$componentindex", index),
            ("$component", component),
            ("$roomname", &self.room),
            ("$channelprefix", &self.prefix),
            ("$channelindex", &index_text),
            ("$channelalpha", &alpha),
        ];
        let mut out = String::new();
        let mut rest = format;
        while let Some(at) = rest.find('$') {
            if out.len() + at > MAX_DESIGNATOR {
                return None;
            }
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let hit = tokens.iter().find(|(name, _)| {
                rest.get(..name.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(name))
            });
            if let Some((name, value)) = hit {
                out.push_str(value);
                rest = &rest[name.len()..];
            } else {
                out.push('$');
                rest = &rest[1..];
            }
        }
        if out.len() + rest.len() > MAX_DESIGNATOR {
            return None;
        }
        out.push_str(rest);
        Some(out)
    }
}

/// 1 → `A`, 26 → `Z`, 27 → `AA`.
fn alpha(mut n: usize) -> String {
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The file name of a path, after the last `/` or `\\`.
pub(crate) fn file_part(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

#[cfg(test)]
#[path = "../tests/fixture/mod.rs"]
pub(crate) mod fixture;

#[cfg(test)]
mod tests {
    use super::*;

    /// AP6-2: an absolute document path keeps its root; a relative one stays under the
    /// project folder.
    #[test]
    fn absolute_document_paths_are_read_as_written() {
        let dir = Path::new("/proj/dir");
        assert_eq!(
            document_file(dir, "Sheets/Top.SchDoc"),
            Path::new("/proj/dir/Sheets/Top.SchDoc")
        );
        assert_eq!(
            document_file(dir, "../Top.SchDoc"),
            dir.join("..").join("Top.SchDoc")
        );
        #[cfg(not(windows))]
        {
            assert_eq!(
                document_file(dir, "/srv/shared/Top.SchDoc"),
                Path::new("/srv/shared/Top.SchDoc")
            );
            assert_eq!(
                document_file(dir, "//server/share/Top.SchDoc"),
                Path::new("//server/share/Top.SchDoc")
            );
            assert_eq!(
                document_file(dir, "C:/Users/a/Top.SchDoc"),
                Path::new("C:/Users/a/Top.SchDoc")
            );
        }
        #[cfg(windows)]
        {
            let drive = document_file(Path::new("D:\\proj"), "C:/Users/a/Top.SchDoc");
            assert_eq!(drive, Path::new("C:\\Users\\a\\Top.SchDoc"));
            assert!(drive.is_absolute(), "{drive:?}");
            let unc = document_file(Path::new("D:\\proj"), "//server/share/Top.SchDoc");
            assert_eq!(unc, Path::new("\\\\server\\share\\Top.SchDoc"));
            assert!(unc.is_absolute(), "{unc:?}");
        }
        // The normalised form that reaches the loader keeps the absolute spelling.
        assert_eq!(
            document_path("C:\\Users\\a\\Top.SchDoc"),
            "C:/Users/a/Top.SchDoc"
        );
        assert_eq!(
            document_path("\\\\server\\share\\x.SchDoc"),
            "//server/share/x.SchDoc"
        );
    }

    /// AP6-2: `read_project` reads a document named by an absolute path on disk.
    #[test]
    fn read_project_reads_an_absolute_document_path() {
        let root = fixture::Fixture::new();
        let (proj, shared) = (root.join("proj"), root.join("shared"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        let sheet = shared.join("Top.SchDoc");
        std::fs::copy("tests/samples/simple.SchDoc", &sheet).unwrap();
        let prj = proj.join("p.PrjPcb");
        std::fs::write(
            &prj,
            format!("[Document1]\nDocumentPath={}\n", sheet.display()),
        )
        .unwrap();
        let design = read_project(&prj);
        let design = design.unwrap();
        assert!(
            !design
                .diagnostics
                .iter()
                .any(|d| d.code == "altium.project.missing-document"),
            "{:?}",
            design.diagnostics
        );
        assert!(design.schematic.is_some(), "{:?}", design.diagnostics);
    }

    #[test]
    fn project_paths_keep_the_first_spelling_of_each_document() {
        let project = parse_prjpcb(
            "[Document1]\nDocumentPath=Lib\\Child.SchDoc\n\
             [DeviceSheet1]\nDocumentPath=LIB/child.schdoc\n\
             [Document3]\nDocumentPath=./Lib/old/../Child.SchDoc\n\
             [Document2]\nDocumentPath=Other/Child.SchDoc\n",
        );
        assert_eq!(
            project.documents,
            ["Lib\\Child.SchDoc", "Other/Child.SchDoc"]
        );
    }

    #[test]
    fn sheet_paths_resolve_against_the_parent_then_the_project() {
        let files = [
            r"..\Shared\Child.SchDoc".to_owned(),
            "Sub/Child.SchDoc".to_owned(),
            r"Managed\Sheets\abcdef00-0000-0000-0000-000000000000\Child.SchDoc".to_owned(),
        ];
        let targets = SheetTargets::new(&files);
        let resolve = |target: &str| targets.resolve("Sub/Top.SchDoc", target, "");
        assert_eq!(resolve("./child.schdoc"), Some(files[1].as_str()));
        assert_eq!(
            resolve("../../shared/child.schdoc"),
            Some(files[0].as_str())
        );
        assert_eq!(resolve(r"..\Shared\child.schdoc"), Some(files[0].as_str()));
        assert_eq!(resolve(r"C:\Old\Child.SchDoc"), None);
        assert_eq!(
            targets.resolve(
                "Sub/Top.SchDoc",
                "Child.SchDoc",
                "{ABCDEF00-0000-0000-0000-000000000000}"
            ),
            Some(files[2].as_str())
        );
        assert_eq!(document_path(r"..\..\a\.\b\..\file"), "../../a/file");
        assert_eq!(document_path(r"\\server\share\file"), "//server/share/file");
    }

    #[test]
    fn an_empty_param_designator_keeps_the_inline_part() {
        let project = parse_prjpcb(
            "[ProjectVariant1]\nParamVariation1=Designator=U1|ParameterName=Value|VariantValue=XYZ\nParamDesignator1=\n",
        );
        assert_eq!(project.variants[0].parts["U1"].fields["Value"], "XYZ");
    }

    #[test]
    fn placed_sheets_require_the_resolved_path() {
        let sheet = |file: &str, places: &[&str]| Sheet {
            file_name: file.to_owned(),
            sheet_symbols: places
                .iter()
                .map(|f| SheetSymbol {
                    file_name: (*f).to_owned(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let sheets = [
            sheet("Lib/Child.SchDoc", &[]),
            sheet(
                "Top.SchDoc",
                &["LIB\\CHILD.schdoc", "x/Dup.SchDoc", "missing/Other.SchDoc"],
            ),
            sheet("a/Dup.SchDoc", &[]),
            sheet("b/Dup.SchDoc", &[]),
            sheet("Other.SchDoc", &[]),
        ];
        assert_eq!(placed_sheets(&sheets), [true, false, false, false, false]);
    }

    #[test]
    fn channel_designator_tokens() {
        let ch = Channel {
            room: "CH2".to_owned(),
            prefix: "CH2".to_owned(),
            index: 28,
        };
        assert_eq!(
            ch.designator("$Component_$RoomName", "R12").as_deref(),
            Some("R12_CH2")
        );
        assert_eq!(
            ch.designator("$ComponentPrefix$ChannelAlpha$ComponentIndex", "R12")
                .as_deref(),
            Some("RAB12")
        );
        assert_eq!(
            ch.designator("$COMPONENT.$channelindex$ChannelPrefix$x", "U1")
                .as_deref(),
            Some("U1.28CH2$x")
        );
        assert_eq!(ch.designator(&"$RoomName".repeat(2000), "R1"), None);
        assert_eq!(ch.designator(&"x".repeat(5000), "R1"), None);
        assert_eq!(alpha(1), "A");
        assert_eq!(alpha(26), "Z");
        assert_eq!(alpha(27), "AA");
    }

    #[test]
    fn alternate_fields_can_have_unicode_names() {
        let project = parse_prjpcb(
            "[ProjectVariant1]\nVariation1=Designator=C1|Kind=2|AlternatePart=X\
             |Materialétiquette=3|aLTeRnAtE尺寸=0603\n",
        );
        let alt = project.variants[0].parts["C1"].alternate.as_ref().unwrap();
        assert_eq!(alt.fields["Materialétiquette"], "3");
        assert_eq!(alt.fields["尺寸"], "0603");
    }

    #[test]
    fn variants_as_altium_writes_them() {
        let p = parse_prjpcb(
            "[ProjectVariant1]\nDescription=Pilot\nVariationCount=3\n\
             Variation1=Designator=C1|Kind=1\n\
             Variation2=Designator=C2|Kind=2|AlternatePart=X|AlternateComment=22uF\
             |AlternateFootprint=CAP0805|AlternateLibrary=Caps.SchLib|Description=Bulk\n\
             Variation3=Designator=R1|UniqueId=\\A\\|Kind=1|AlternatePart=\n\
             ParamVariationCount=2\n\
             ParamVariation1=ParameterName=Manufacturer Part Number|VariantValue=PN-ALT\n\
             ParamDesignator1=C2\n\
             ParamVariation2=ParameterName=Comment|VariantValue=1k\nParamDesignator2=R5\n\
             [Parameter1]\nName=PRJ_DrawnBy\nValue=Ada\n[ParameterEngine]\nName=No\n",
        );
        let v = &p.variants[0];
        assert_eq!(v.name, "Pilot");
        assert_eq!(v.not_fitted().collect::<Vec<_>>(), ["C1", "R1"]);
        assert_eq!(v.parts["C2"].fields["Manufacturer Part Number"], "PN-ALT");
        assert_eq!(v.parts["R5"].fields["Comment"], "1k");
        assert_eq!(v.parts.values().filter(|p| !p.fields.is_empty()).count(), 2);
        assert_eq!(v.description.as_deref(), Some("Pilot"));
        assert_eq!(
            v.parts["C2"].alternate,
            Some(AlternatePart {
                lib_id: "X".to_owned(),
                library: Some("Caps.SchLib".to_owned()),
                footprint: Some("CAP0805".to_owned()),
                fields: [("Comment", "22uF"), ("Description", "Bulk")]
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .into(),
            })
        );
        // A not-fitted entry with an empty alternate swaps in nothing.
        assert_eq!(v.parts["R1"].alternate, None);
        assert_eq!(v.parts["C1"].dnp, Some(true));
        assert_eq!(v.parts["C2"].dnp, None);
        assert_eq!(p.parameters.len(), 1);
        assert_eq!(p.parameters["PRJ_DrawnBy"], "Ada");
    }

    #[test]
    fn parses_documents_and_variants() {
        let p = parse_prjpcb(
            "[Design]\r\nVersion=1.0\r\n[Document1]\r\nDocumentPath=Top.SchDoc\r\n[Document2]\r\nDocumentPath=Board.PcbDoc\r\n\
             [ProjectVariant1]\r\nDescription=Lite\r\nVariationCount=1\r\nVariation1=Designator=R7|UniqueId=\\X|Kind=1|AlternatePart=\r\n\
             ParamVariationCount=1\r\nParamVariation1=Designator=C1|ParameterName=Comment|VariantValue=22u\r\n",
        );
        assert_eq!(p.documents, ["Top.SchDoc", "Board.PcbDoc"]);
        assert_eq!(p.variants[0].name, "Lite");
        assert!(p.variants[0].not_fitted().any(|d| d == "R7"));
        assert_eq!(p.variants[0].parts["C1"].fields["Comment"], "22u");
    }

    #[test]
    fn reads_the_sample_project_file() {
        let text = std::fs::read_to_string("tests/samples/simple-proj.PrjPcb").unwrap();
        let p = parse_prjpcb(&text);
        assert_eq!(p.documents.len(), 7);
        assert_eq!(p.variants.len(), 1);
        assert!(p.variants[0].not_fitted().any(|d| d == "CN3"));
    }

    #[test]
    fn repeated_design_sections_are_one() {
        let p = parse_prjpcb(
            "[Design]\nHierarchyMode=3\nAllowPortNetNames=1\n[Design]\nFoo=1\n\
             [design]\nAllowPortNetNames=0\nChannelRoomLevelSeperator=-\n",
        );
        assert_eq!(p.net_scope, NetScope::Global);
        // The last value of a key counts, as within one section.
        assert!(!p.allow_port_net_names);
        assert_eq!(p.channel_room_separator.as_deref(), Some("-"));
    }

    #[test]
    fn only_numbered_variants_are_variants() {
        let p = parse_prjpcb(
            "[ProjectVariantSettings]\nA=1\n[ProjectVariant]\nA=1\n[ProjectVariant2]\nA=1\n",
        );
        let names: Vec<_> = p.variants.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["ProjectVariant2"]);
    }

    #[test]
    fn a_byte_order_mark_decides_the_encoding() {
        let mut bytes = "\u{feff}[Design]\nHierarchyMode=3\n[Document1]\n\
                         DocumentPath=Gr\u{f6}\u{df}e.SchDoc\n[Parameter1]\nName=A\nValue=x"
            .as_bytes()
            .to_vec();
        bytes.push(0xE9);
        let p = parse_prjpcb_bytes(&bytes);
        assert_eq!(p.net_scope, NetScope::Global);
        assert_eq!(p.documents, ["Gr\u{f6}\u{df}e.SchDoc"]);
        assert_eq!(p.parameters["A"], "x\u{fffd}");
    }

    #[test]
    fn sheet_targets_prefer_the_exact_spelling() {
        let files = ["Power.SchDoc", "power.SchDoc", "Sub/\u{e9}tage.SchDoc"].map(str::to_owned);
        let targets = SheetTargets::new(&files);
        let resolve = |target: &str| targets.resolve("Top.SchDoc", target, "");
        assert_eq!(resolve("Power.SchDoc"), Some(files[0].as_str()));
        assert_eq!(resolve("power.SchDoc"), Some(files[1].as_str()));
        assert_eq!(resolve("POWER.SchDoc"), None);
        assert_eq!(resolve("SUB/\u{c9}TAGE.SCHDOC"), Some(files[2].as_str()));
        assert_eq!(resolve("\u{c9}tage.SchDoc"), Some(files[2].as_str()));
        // The last name of a list is not the whole of it.
        assert_eq!(resolve("Power.SchDoc;x/\u{e9}tage.SchDoc"), None);
    }

    #[test]
    fn files_are_found_without_case_in_any_matching_folder() {
        let root = fixture::Fixture::new();
        for dir in ["Sheets", "sheets", "SHEETS"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("sheets/a.SCHDOC"), "x").unwrap();
        std::fs::write(root.join("\u{c9}.SchDoc"), "x").unwrap();
        let find = |rel: &str| find_ignoring_case(&root, rel).map(|p| std::fs::read(p).unwrap());
        let found = [
            find("Sheets/A.SchDoc"),
            find("Sheets/../\u{e9}.schdoc"),
            find("Sheets/B.SchDoc"),
            find("sheets"),
        ];
        assert_eq!(
            found,
            [Some(b"x".to_vec()), Some(b"x".to_vec()), None, None]
        );
    }
}
