//! Altium schematic documents (`.SchDoc`) and symbol libraries (`.SchLib`).
//!
//! A schematic is a flat list of property records in the `FileHeader` stream. The first record is
//! a file header; every later record has an index (its position after the header) and may name
//! its owner with `OWNERINDEX`. Symbol primitives in a `SchDoc` are already in sheet coordinates.
//! Lengths are in units of 10 mil with an optional `_FRAC` part in 1/100 000 of a unit, Y-up.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ecad_model::geometry::{
    Color, Contour, Coord, Dash, Fill, FontFamily, HAlign, Point, Polygon, Shape, Size, Stroke,
    Text, TextMetrics, TextStyle, VAlign, mil, normalize_degrees,
};
use ecad_model::schematic::{
    BoxMargins, Field, FieldRole, Junction, LabelKind, LabelShape, NetLabel, PageFrame, Pin,
    PinDecoration, PinElectrical, SchArea, SchAreaKind, SchGraphic, SchHyperlink, SchImage,
    SchSymbol, SchTextBox, Schematic, Sheet, SheetSymbol, SimProbe, SimProbeKind, UnitBody, Wire,
};
use ecad_model::{Design, Diagnostic, SourceFormat};

use crate::binary::Cursor;
use crate::compound::Compound;
use crate::props::{Props, snap_nm};
use crate::{Error, FileKind, ReadOptions, about_all, count};

mod artwork;
mod directives;
mod junctions;
mod port_reach;

/// Nanometres in one schematic unit (10 mil).
const NM_PER_UNIT: f64 = 254_000.0;

/// Record types used by schematic files.
pub(crate) mod rec {
    pub const COMPONENT: i64 = 1;
    pub const PIN: i64 = 2;
    pub const IEEE_SYMBOL: i64 = 3;
    pub const LABEL: i64 = 4;
    pub const BEZIER: i64 = 5;
    pub const POLYLINE: i64 = 6;
    pub const POLYGON: i64 = 7;
    pub const ELLIPSE: i64 = 8;
    pub const PIECHART: i64 = 9;
    pub const ROUND_RECT: i64 = 10;
    pub const ELLIPTICAL_ARC: i64 = 11;
    pub const ARC: i64 = 12;
    pub const LINE: i64 = 13;
    pub const RECTANGLE: i64 = 14;
    pub const SHEET_SYMBOL: i64 = 15;
    pub const SHEET_ENTRY: i64 = 16;
    pub const POWER_PORT: i64 = 17;
    pub const PORT: i64 = 18;
    pub const NO_ERC: i64 = 22;
    pub const NET_LABEL: i64 = 25;
    pub const BUS: i64 = 26;
    pub const WIRE: i64 = 27;
    pub const TEXT_FRAME: i64 = 28;
    pub const JUNCTION: i64 = 29;
    pub const IMAGE: i64 = 30;
    pub const SHEET: i64 = 31;
    pub const SHEET_NAME: i64 = 32;
    pub const SHEET_FILE_NAME: i64 = 33;
    pub const DESIGNATOR: i64 = 34;
    pub const BUS_ENTRY: i64 = 37;
    pub const TEMPLATE: i64 = 39;
    pub const PARAMETER: i64 = 41;
    pub const PARAMETER_SET: i64 = 43;
    pub const IMPLEMENTATION_LIST: i64 = 44;
    pub const IMPLEMENTATION: i64 = 45;
    pub const MAP_DEFINER_LIST: i64 = 46;
    pub const MAP_DEFINER: i64 = 47;
    pub const IMPL_PARAMS: i64 = 48;
    pub const NOTE: i64 = 209;
    pub const PROBE: i64 = 210;
    pub const COMPILE_MASK: i64 = 211;
    pub const HARNESS_CONNECTOR: i64 = 215;
    pub const HARNESS_ENTRY: i64 = 216;
    pub const HARNESS_TYPE: i64 = 217;
    pub const SIGNAL_HARNESS: i64 = 218;
    pub const BLANKET: i64 = 225;
    pub const HYPERLINK: i64 = 226;

    /// Drawing primitives that [`super::graphic`] converts.
    pub const DRAWINGS: [i64; 10] = [
        LINE,
        POLYLINE,
        POLYGON,
        RECTANGLE,
        ROUND_RECT,
        ELLIPSE,
        PIECHART,
        ARC,
        ELLIPTICAL_ARC,
        BEZIER,
    ];

    /// Records that carry nothing to draw on their own (they are read through their owner or
    /// hold only model data).
    pub const QUIET: [i64; 12] = [
        COMPONENT,
        SHEET_SYMBOL,
        SHEET,
        TEMPLATE,
        PARAMETER,
        IMPLEMENTATION_LIST,
        IMPLEMENTATION,
        MAP_DEFINER_LIST,
        MAP_DEFINER,
        IMPL_PARAMS,
        HARNESS_ENTRY,
        HARNESS_TYPE,
    ];

    /// A readable name for a record kind the reader does not draw.
    pub fn name(kind: i64) -> &'static str {
        match kind {
            IEEE_SYMBOL => "IEEE symbol without a drawn shape",
            PIN => "pin without a component",
            DESIGNATOR => "designator without a component",
            SHEET_ENTRY | SHEET_NAME | SHEET_FILE_NAME => {
                "sheet symbol part without a sheet symbol"
            }
            BEZIER => "curve with fewer than two points",
            _ => "unknown",
        }
    }
}

/// Reads a `.SchDoc` schematic sheet.
///
/// # Errors
///
/// Fails when the data is neither a schematic text document nor a readable compound document,
/// or when the compound document has no `FileHeader` stream.
///
/// # Examples
///
/// ```
/// use ecad_model::schematic::LabelKind;
///
/// let bytes = std::fs::read("tests/samples/simple.SchDoc")?;
/// let design = altium_tools::read_schdoc("simple.SchDoc", &bytes)?;
/// let sheet = &design.schematic.unwrap().sheets[0];
/// let power: Vec<&str> = sheet
///     .labels
///     .iter()
///     .filter(|l| l.kind == LabelKind::Power)
///     .map(|l| l.text.text.as_str())
///     .collect();
/// assert_eq!(power.len(), 2);
/// assert!(power.contains(&"VCC") && power.contains(&"GND"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_schdoc(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    read_document(file_name, bytes, &ReadOptions::default())
}

/// [`read_schdoc`] with options.
pub(crate) fn read_document(
    file_name: &str,
    bytes: &[u8],
    options: &ReadOptions,
) -> Result<Design, Error> {
    let at = &options.time;
    let (mut design, _) = read_sheet_document(
        file_name,
        bytes,
        &crate::project::SheetTargets::default(),
        options,
        at.clone(),
    )?;
    if let Some(schematic) = &mut design.schematic {
        let params = crate::parameters::Parameters::new(&BTreeMap::new(), at);
        for sheet in &mut schematic.sheets {
            params.sheet(sheet);
        }
        design.diagnostics.extend(params.limit());
    }
    Ok(design)
}

/// What the project reader needs to know about a sheet beyond the model.
#[derive(Debug, Clone, Default)]
pub(super) struct SheetFacts {
    /// Indices into `Sheet::labels` of the labels made from ports (as opposed to off-sheet
    /// connectors, which are global labels too).
    pub ports: Vec<usize>,
    /// Indices into `Sheet::texts` of the texts that only a project may resolve, with the
    /// expression that gives each one with its name and the values of its own directive.
    pub open_texts: Vec<(usize, String)>,
}

pub(super) fn read_project_schdoc(
    file_name: &str,
    bytes: &[u8],
    documents: &crate::project::SheetTargets<'_>,
    options: &ReadOptions,
) -> Result<(Design, SheetFacts), Error> {
    // The project resolves the date and time later, and they may be unknown then too.
    let at = crate::DocumentTime {
        date: String::new(),
        time: String::new(),
    };
    read_sheet_document(file_name, bytes, documents, options, at)
}

/// What a sheet's file holds, before it is read as a drawing.
struct SheetFile {
    /// All records, the sheet itself first, with owners by their index in the list.
    records: Vec<Props>,
    images: EmbeddedImages,
    header: String,
    damage: Option<Diagnostic>,
    unreadable_images: usize,
}

fn open_sheet(bytes: &[u8], options: &ReadOptions) -> Result<SheetFile, Error> {
    let utf8 = bytes.strip_prefix(b"\xef\xbb\xbf");
    let data = utf8.unwrap_or(bytes);
    let parse: fn(&[u8]) -> Props = if utf8.is_some() {
        Props::parse_utf8
    } else {
        Props::parse
    };
    let mut unreadable_images = 0;
    let mut damage = None;
    let mut header_text = String::new();
    let (records, images) = if data
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"|HEADER="))
    {
        // A text document: one record per line. Every later `HEADER` line starts a section
        // whose records count their indices afresh, like the binary `Additional` stream.
        let mut sections: Vec<Vec<Props>> = vec![Vec::new()];
        let mut images = EmbeddedImages {
            unwanted: !options.images,
            ..EmbeddedImages::default()
        };
        let mut budget = MAX_IMAGES.min(options.max_embedded);
        let mut lines = data.split(|&c| c == b'\n');
        if let Some(first) = lines.next() {
            header_text = parse(first.trim_ascii()).str("HEADER").to_owned();
        }
        for line in lines {
            let line = line.trim_ascii();
            if line.is_empty() {
                continue;
            }
            let record = parse(line);
            if record.has("BINARY") {
                if images.unwanted {
                    continue;
                }
                // Embedded files of a text document (the binary `Storage` stream's content).
                let image = binary_storage(&record, budget);
                match &image {
                    Some(bytes) => {
                        budget -= bytes.len();
                    }
                    None => unreadable_images += 1,
                }
                images.insert(record.str("NAME"), image);
            } else if record.has("HEADER") {
                sections.push(Vec::new());
            } else if let Some(last) = sections.last_mut() {
                last.push(record);
            }
        }
        let mut sections = sections.into_iter();
        let mut records = sections.next().unwrap_or_default();
        for more in sections {
            append_additional(&mut records, more);
        }
        (records, images)
    } else {
        let cf = crate::open_compound(bytes)?;
        damage = cf.damage();
        let header = cf
            .stream("/FileHeader")
            .ok_or(Error::MissingStream("FileHeader"))?;
        if is_pcb_header(&header) {
            return Err(Error::Unsupported);
        }
        let mut records = sch_records(&header);
        if let Some(first) = records.next() {
            header_text = first.str("HEADER").to_owned();
        }
        if header_kind(&header_text) == Some(HeaderKind::Library) {
            return Err(Error::Unsupported);
        }
        let mut records = records.collect();
        if let Some(extra) = cf.stream("/Additional") {
            append_additional(&mut records, sch_records(&extra).skip(1).collect());
        }
        let (images, failed) = cf
            .stream("/Storage")
            .map(|s| storage(&s, options))
            .unwrap_or_default();
        if failed > 0 {
            unreadable_images = failed;
        }
        (records, images)
    };
    Ok(SheetFile {
        records,
        images,
        header: header_text,
        damage,
        unreadable_images,
    })
}

/// Reads one sheet. `at` tells which dates and times its expressions can be answered with.
fn read_sheet_document(
    file_name: &str,
    bytes: &[u8],
    documents: &crate::project::SheetTargets<'_>,
    options: &ReadOptions,
    at: crate::DocumentTime,
) -> Result<(Design, SheetFacts), Error> {
    let SheetFile {
        records,
        images,
        header: header_text,
        damage,
        unreadable_images,
    } = open_sheet(bytes, options)?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    design.source.version = header_version(&header_text);
    design.diagnostics.extend(damage);
    report_unreadable_images(&mut design, unreadable_images);
    let stem = std::path::Path::new(crate::project::file_part(file_name))
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .to_owned();
    let mut reader = SheetReader::new(&records, &images, &mut design.diagnostics);
    reader.at = at;
    let mut sheet = reader.read_sheet();
    reader.report();
    let facts = SheetFacts {
        ports: std::mem::take(&mut reader.port_labels),
        open_texts: std::mem::take(&mut reader.open_texts),
    };
    for (symbol, record) in sheet.sheet_symbols.iter_mut().zip(
        records
            .iter()
            .filter(|p| p.int("RECORD") == Some(rec::SHEET_SYMBOL)),
    ) {
        if let Some(resolved) =
            documents.resolve(file_name, &symbol.file_name, record.str("REVISIONGUID"))
            && resolved != symbol.file_name
        {
            if symbol.file_text.is_none() {
                let mut label = reader.text(record, symbol.file_name.clone(), symbol.position);
                label.style.color = Some(artwork::BLACK);
                symbol.file_text = Some(label);
            }
            symbol.file_name = resolved.to_owned();
        }
    }
    crate::project::distinct_sheet_ids(&mut sheet);
    sheet.name = stem;
    sheet.file_name = file_name.to_owned();
    let mut schematic = Schematic {
        sheets: vec![sheet],
        // A lone sheet has no project option: Altium's defaults, net labels name nets ahead
        // of power ports (AS5-4), ports do not name nets and lower-level names win (AS6-1).
        labels_name_nets_before_power: true,
        ports_name_nets: Some(false),
        higher_level_names_win: Some(false),
        ..Schematic::default()
    };
    if let Err(error) = schematic.try_build_instances() {
        design.diagnostics.push(Diagnostic::error(
            "altium.sch.instance-limit",
            error.to_string(),
        ));
    }
    design.schematic = Some(schematic);
    Ok((design, facts))
}

/// The components of a sheet, to take one out as a library symbol.
pub(crate) struct PlacedParts {
    file: SheetFile,
}

impl PlacedParts {
    pub(crate) fn open(bytes: &[u8]) -> Result<Self, Error> {
        open_sheet(bytes, &ReadOptions::default()).map(|file| Self { file })
    }

    /// The index of each component's record.
    pub(crate) fn indices(&self) -> impl Iterator<Item = usize> {
        let kinds = self.file.records.iter().map(|r| r.int("RECORD"));
        let components = kinds.enumerate();
        components.filter_map(|(i, kind)| (kind == Some(rec::COMPONENT)).then_some(i))
    }

    /// The value `key` of a component's record.
    pub(crate) fn text(&self, component: usize, key: &str) -> &str {
        self.file.records.get(component).map_or("", |r| r.str(key))
    }

    pub(crate) fn designator(&self, component: usize) -> &str {
        let mut records = self.file.records.iter();
        let own = records
            .find(|r| r.int("RECORD") == Some(rec::DESIGNATOR) && owner_of(r) == Some(component));
        own.map_or("", |r| r.str("TEXT"))
    }

    /// The component with all its parts, still at its place on the sheet, and with expressions as
    /// they are written. What is not read is added to `diagnostics`.
    pub(crate) fn symbol(
        &self,
        component: usize,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<SchSymbol> {
        // The sheet has the fonts. An owner comes before what it owns, so one pass finds all.
        let mut places = HashMap::new();
        let mut records: Vec<Props> = Vec::new();
        for (i, record) in self.file.records.iter().enumerate() {
            let owner = owner_of(record).and_then(|o| places.get(&o).copied());
            let is_sheet = record.int("RECORD") == Some(rec::SHEET);
            if !is_sheet && i != component && owner.is_none() {
                continue;
            }
            let mut record = record.clone();
            if let Some(owner) = owner.filter(|_| i != component) {
                record.set("OWNERINDEX", &usize::to_string(&owner));
            }
            if !is_sheet {
                places.insert(i, records.len());
            }
            records.push(record);
        }
        let mode = self.text(component, "DISPLAYMODE").parse().unwrap_or(0);
        let other = |r: &Props| r.int("OWNERPARTDISPLAYMODE").is_some_and(|m| m != mode);
        if records.iter().any(other) {
            diagnostics.push(Diagnostic::info(
                "altium.sch.display-mode",
                "the part has alternate display modes; only the one on the sheet is read",
            ));
        }
        let mut reader = SheetReader::new(&records, &self.file.images, diagnostics);
        let symbol = reader.library_symbol(&mut { MAX_REPEATED_BYTES });
        reader.report();
        symbol
    }
}

pub(crate) fn owner_of(record: &Props) -> Option<usize> {
    usize::try_from(record.int("OWNERINDEX")?).ok()
}

/// A simulation probe, with the parameters that it owns.
pub(crate) fn probe(p: &Props, owned: &[&Props]) -> SimProbe {
    let parameter = |name: &str| {
        let mut own = owned
            .iter()
            .filter(|o| o.int("RECORD") == Some(rec::PARAMETER));
        own.find(|o| o.str("NAME").eq_ignore_ascii_case(name))
            .map_or("", |o| o.str("TEXT"))
            .trim()
    };
    let kind = match parameter("SimulationProbe").to_ascii_uppercase().as_str() {
        "I" => SimProbeKind::Current,
        "P" => SimProbeKind::Power,
        "VD+" => SimProbeKind::DifferencePlus,
        "VD-" => SimProbeKind::DifferenceMinus,
        _ => SimProbeKind::Voltage,
    };
    let name = Some(parameter("ProbeName")).filter(|n| !n.is_empty());
    SimProbe {
        kind,
        position: pt(p, "LOCATION"),
        name: name.unwrap_or(p.str("NAME")).to_owned(),
        value: parameter("ProbeValueDisplay").to_owned(),
        color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
        inactive: false,
        uid: p.get("UNIQUEID").map(str::to_owned),
    }
}

/// Whether `p` lies within a micrometre of the segment from `a` to `b`.
fn near_segment(p: Point, a: Point, b: Point) -> bool {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let (px, py) = ((p.x - a.x) as f64, (p.y - a.y) as f64);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        ((px * dx + py * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - t * dx).hypot(py - t * dy) < 1_000.0
}

/// Boards and footprint libraries have a `FileHeader` too: a text such as `PCB 6.0 Binary File`
/// and no records.
fn is_pcb_header(data: &[u8]) -> bool {
    // Some versions write it with 16-bit characters.
    let start: Vec<u8> = data.iter().copied().take(64).filter(|&c| c != 0).collect();
    start.windows(4).any(|w| w == b"PCB ")
}

/// What a schematic header says the file is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderKind {
    Sheet,
    Library,
}

/// `None` when the header names neither.
fn header_kind(header: &str) -> Option<HeaderKind> {
    let header = header.to_ascii_lowercase();
    match (
        header.contains("schematic capture"),
        header.contains("library"),
    ) {
        (true, false) => Some(HeaderKind::Sheet),
        (false, true) => Some(HeaderKind::Library),
        _ => None,
    }
}

/// Extract the format version from a schematic header.
fn header_version(header: &str) -> Option<String> {
    let at = header.to_ascii_lowercase().rfind("version ")?;
    let v = header[at + "version ".len()..].trim();
    (!v.is_empty()).then(|| v.to_owned())
}

/// Appends the records of an additional section. Their owners count from the first record
/// after that section's own header when `OWNERINDEXADDITIONALLIST` says so; other owner
/// references point into the main list and stay as they are.
fn append_additional(records: &mut Vec<Props>, mut more: Vec<Props>) {
    let offset = records.len();
    for record in &mut more {
        if record.bool("OWNERINDEXADDITIONALLIST") {
            let local = record.int("OWNERINDEX").unwrap_or(0);
            if let Ok(index) = usize::try_from(local)
                && let Some(owner) = offset.checked_add(index)
            {
                record.set("OWNERINDEX", &owner.to_string());
            }
        }
    }
    records.extend(more);
}

/// Reads a `.SchLib` symbol library. Each symbol is placed at the origin, showing part 1.
///
/// # Errors
///
/// Fails when the bytes are not a compound file or hold no symbol library, or when
/// its `FileHeader` is that of another kind of file.
///
/// # Examples
///
/// ```
/// let bytes = std::fs::read("tests/samples/simple.SchLib")?;
/// let library = altium_tools::read_schlib("simple.SchLib", &bytes)?;
/// let symbol = library.symbols.iter().find(|s| s.lib_id == "Multipart 1").unwrap();
/// // Part 1 is the symbol itself, the others follow it.
/// assert_eq!((symbol.unit, symbol.other_units.len()), (1, 2));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_schlib(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    read_symbol_library(file_name, bytes, &ReadOptions::default())
}

/// [`read_schlib`] with options.
pub(crate) fn read_symbol_library(
    file_name: &str,
    bytes: &[u8],
    options: &ReadOptions,
) -> Result<Design, Error> {
    let cf = crate::open_compound(bytes)?;
    read_library(file_name, &cf, None, options)
}

/// The kind of a container that is no board and has no index of footprints.
pub(crate) fn kind_of_container(cf: &Compound<'_>) -> Option<FileKind> {
    let header = cf.stream("/FileHeader");
    if header.as_deref().is_some_and(is_pcb_header) {
        // Footprints are read without the library's own data.
        return cf.has_item_data().then_some(FileKind::FootprintLibrary);
    }
    let first = header.and_then(|h| sch_records(&h).next());
    match first.and_then(|first| header_kind(first.str("HEADER"))) {
        Some(HeaderKind::Sheet) => Some(FileKind::Sheet),
        Some(HeaderKind::Library) => Some(FileKind::SymbolLibrary),
        None => symbol_names(cf).next().map(|_| FileKind::SymbolLibrary),
    }
}

/// The kind of a document of property records without a container.
pub(crate) fn kind_of_text(bytes: &[u8]) -> Option<FileKind> {
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let first = text.trim_ascii_start().split(|&b| b == b'\n').next()?;
    let first = Props::parse(first.trim_ascii_end());
    if first.str("RECORD").eq_ignore_ascii_case("Board") {
        return Some(FileKind::Board);
    }
    match header_kind(first.str("HEADER"))? {
        HeaderKind::Sheet => Some(FileKind::Sheet),
        HeaderKind::Library => Some(FileKind::SymbolLibrary),
    }
}

/// Only a component can name a storage. Binary pins may contain property-like text.
pub(crate) fn stored_symbol_name(data: &[u8], storage: &str) -> Option<String> {
    let (kind, body) = crate::props::raw_records(data).next()?;
    if kind == 1 {
        return None;
    }
    let first = Props::parse(body);
    if first.int("RECORD") != Some(rec::COMPONENT) {
        return None;
    }
    let name = first.get("LIBREFERENCE").filter(|name| !name.is_empty());
    Some(name.unwrap_or(storage).to_owned())
}

/// The symbols of a library with their storages, by the names that [`read_schlib`] gives them.
pub(crate) fn symbol_names(cf: &Compound<'_>) -> impl Iterator<Item = (String, String)> {
    cf.root_storages().filter_map(move |storage| {
        let data = cf.stream(&format!("/{storage}/Data"))?;
        let name = stored_symbol_name(&data, storage)?;
        Some((storage.to_owned(), name))
    })
}

/// [`read_schlib`], or only the symbol in the storage `only`.
pub(crate) fn read_symbols(
    file_name: &str,
    cf: &Compound<'_>,
    only: Option<&str>,
) -> Result<Design, Error> {
    read_library(file_name, cf, only, &ReadOptions::default())
}

/// Identifies a symbol library without unpacking the images in Storage.
pub(crate) fn library_header(cf: &Compound<'_>) -> Result<Props, Error> {
    if !cf.has("/FileHeader") && !cf.has_item_data() {
        return Err(Error::MissingStream("FileHeader"));
    }
    // A damaged header does not stop reading the symbols.
    let data = cf.stream("/FileHeader").unwrap_or_default();
    if is_pcb_header(&data) {
        return Err(Error::Unsupported);
    }
    let header = sch_records(&data).next().unwrap_or_default();
    if header_kind(header.str("HEADER")) == Some(HeaderKind::Sheet) {
        return Err(Error::Unsupported);
    }
    Ok(header)
}

fn read_library(
    file_name: &str,
    cf: &Compound<'_>,
    only: Option<&str>,
    options: &ReadOptions,
) -> Result<Design, Error> {
    let header = library_header(cf)?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    design.diagnostics.extend(cf.damage());
    design.source.version = header_version(header.str("HEADER"));
    let (images, failed) = cf
        .stream("/Storage")
        .map(|s| storage(&s, options))
        .unwrap_or_default();
    report_unreadable_images(&mut design, failed);
    let storages = cf
        .root_storages()
        .filter(|&name| only.is_none_or(|only| only == name));
    // One allowance for the texts of all symbols.
    let params = crate::parameters::Parameters::default();
    let mut with_modes = Vec::new();
    let mut repeats = MAX_REPEATED_BYTES;
    let (mut parts_left_out, mut short_symbols) = (0, Vec::new());
    let mut side = SideBudget {
        left: MAX_PIN_SIDE_BYTES,
        exhausted: false,
    };
    for name in storages {
        let Some(data) = cf.stream(&format!("/{name}/Data")) else {
            continue;
        };
        let mut records: Vec<_> = sch_records(&data).collect();
        if records.first().and_then(|r| r.int("RECORD")) != Some(rec::COMPONENT) {
            continue;
        }
        let mode = records[0].int("DISPLAYMODE").unwrap_or(0);
        let other = |r: &Props| r.int("OWNERPARTDISPLAYMODE").is_some_and(|m| m != mode);
        if records[1..].iter().any(other) {
            let reference = records[0].get("LIBREFERENCE").filter(|r| !r.is_empty());
            with_modes.push(reference.unwrap_or(name).to_owned());
        }
        // Side stream entries are by pin ordinal; entries for pins that do not exist are not
        // inflated (AS6-4).
        let pin_count = records
            .iter()
            .filter(|r| r.int("RECORD") == Some(rec::PIN))
            .count();
        // Binary pins hold whole 10 mil units; their fractions live in a side stream, by the
        // pin's ordinal among the symbol's pins.
        if let Some(fracs) = cf
            .stream(&format!("/{name}/PinFrac"))
            .map(|d| pin_fracs(&d, pin_count, &mut side))
        {
            let pins = records
                .iter_mut()
                .filter(|r| r.int("RECORD") == Some(rec::PIN));
            for (k, pin) in pins.enumerate() {
                if let Some(&[x, y, length]) = fracs.get(&k) {
                    pin.set("LOCATION.X_FRAC", &x.to_string());
                    pin.set("LOCATION.Y_FRAC", &y.to_string());
                    pin.set("PINLENGTH_FRAC", &length.to_string());
                }
            }
        }
        // Long pin texts (UTF-16) and pin symbol line widths live in side streams too; their
        // properties replace those of the binary pin record.
        for stream in ["PinWideText", "PinSymbolLineWidth"] {
            let Some(props) = cf
                .stream(&format!("/{name}/{stream}"))
                .map(|d| pin_wide_props(&d, pin_count, &mut side))
            else {
                continue;
            };
            let pins = records
                .iter_mut()
                .filter(|r| r.int("RECORD") == Some(rec::PIN));
            for (k, pin) in pins.enumerate() {
                let Some(extra) = props.get(&k) else {
                    continue;
                };
                // Only the text or line width belongs to this stream. A stray record
                // or owner field here must never change the pin's place in the symbol.
                if stream == "PinWideText" {
                    if let Some(name) = extra.get("NAME") {
                        pin.set("NAME", name);
                    }
                    let description = extra.get("DESC").or_else(|| extra.get("DESCRIPTION"));
                    if let Some(text) = description {
                        pin.set("DESCRIPTION", text);
                    }
                    // Altium shortens the designator key in the wide text stream.
                    if let Some(number) = extra.get("DESIG").or_else(|| extra.get("DESIGNATOR")) {
                        pin.set("DESIGNATOR", number);
                    }
                } else if let Some(width) = extra.get("SYMBOL_LINEWIDTH") {
                    pin.set("SYMBOL_LINEWIDTH", width);
                }
            }
        }
        if let Some(data) = cf.stream(&format!("/{name}/PinTextData")) {
            let settings = pin_side_entries(&data, 64, pin_count, &mut side);
            for (index, pin) in records
                .iter_mut()
                .filter(|r| r.int("RECORD") == Some(rec::PIN))
                .enumerate()
            {
                if let Some(bytes) = settings.get(&index) {
                    apply_pin_text(pin, bytes);
                }
            }
        }
        // In a library every record after the component belongs to it.
        for record in &mut records[1..] {
            if !record.has("OWNERINDEX") {
                record.set("OWNERINDEX", "0");
            }
        }
        let mut reader = SheetReader::new(&records, &images, &mut design.diagnostics);
        reader.read_fonts(&header);
        if let Some(mut sym) = reader.library_symbol(&mut repeats) {
            reader.report();
            // Units are what follows the symbol's own, up to its part count.
            let left_out =
                (sym.unit_count.saturating_sub(1) as usize).saturating_sub(sym.other_units.len());
            params.component(&mut sym);
            if sym.lib_id.is_empty() {
                name.clone_into(&mut sym.lib_id);
            }
            if left_out > 0 {
                parts_left_out += left_out;
                short_symbols.push(sym.lib_id.clone());
            }
            design.symbols.push(sym);
        }
    }
    if !short_symbols.is_empty() {
        let note = Diagnostic::warning(
            "altium.sch.part-limit",
            format!(
                "{parts_left_out} part(s) of {} symbol(s) not read: a symbol gives at \
                 most {MAX_LIBRARY_PARTS}, and what is common to all parts is repeated up to {} \
                 MiB in a library",
                short_symbols.len(),
                MAX_REPEATED_BYTES >> 20
            ),
        );
        let note = about_all(note, short_symbols);
        design.diagnostics.push(note.times(count(parts_left_out)));
    }
    design.diagnostics.extend(params.limit());
    if !with_modes.is_empty() {
        let n = with_modes.len();
        let note = Diagnostic::info(
            "altium.sch.display-mode",
            format!("{n} symbol(s) have alternate display modes; only the selected one is read"),
        );
        design.diagnostics.push(about_all(note, with_modes));
    }
    if side.exhausted {
        design.diagnostics.push(Diagnostic::warning(
            "altium.sch.pin-side-stream-limit",
            format!(
                "pin side streams inflate past {} MiB; later pin texts, fractions and line \
                 widths are ignored",
                MAX_PIN_SIDE_BYTES >> 20
            ),
        ));
    }
    Ok(design)
}

/// The most bytes the pin side streams of one library inflate to, together: far above real
/// libraries, and it keeps a small file of highly compressed entries from asking for gigabytes.
const MAX_PIN_SIDE_BYTES: usize = 64 << 20;

/// What remains of [`MAX_PIN_SIDE_BYTES`] for a library, and whether an entry was refused.
struct SideBudget {
    left: usize,
    exhausted: bool,
}

/// The most parts of one library symbol read into `other_units`; a hostile `PARTCOUNT` must
/// not read the symbol millions of times.
const MAX_LIBRARY_PARTS: u32 = 256;

/// The most record bytes read again for the parts of the symbols of one library, together:
/// what is common to all parts is read once per part, so a small symbol with many parts would
/// otherwise cost their product in time and memory. Real libraries repeat a few pins.
const MAX_REPEATED_BYTES: usize = 64 << 20;

/// Splits schematic records. The `u32` prefix holds the length in its low 24 bits and the
/// record kind in its high byte: 0 for text properties, 1 for a binary pin.
fn sch_records(data: &[u8]) -> impl Iterator<Item = Props> {
    crate::props::raw_records(data).map(|(kind, body)| {
        if kind == 1 {
            binary_pin(body)
        } else {
            let mut p = Props::parse(body);
            keep_plain_file_name(&mut p, body);
            p
        }
    })
}

/// Where [`keep_plain_file_name`] puts an image's file name as the plain key spells it.
const PLAIN_FILE_NAME: &str = "%ANSI%FILENAME";

/// An image record names its file in UTF-8 and in the system's code page. The `Storage` stream
/// has the second spelling only, so it is kept beside the first (AS8-11).
fn keep_plain_file_name(p: &mut Props, body: &[u8]) {
    if p.int("RECORD") != Some(rec::IMAGE) || p.str("FILENAME").is_ascii() {
        return;
    }
    let plain = body
        .split(|&b| b == b'|' || b == 0)
        .filter_map(|field| field.split_at_checked(b"FILENAME=".len()))
        .find(|(key, _)| key.eq_ignore_ascii_case(b"FILENAME="));
    if let Some((_, name)) = plain {
        p.set(PLAIN_FILE_NAME, &crate::props::windows_1252(name));
    }
}

// A NUL cannot be part of a property key in a file. A broken pin still has a record
// index and a pin ordinal, so side streams must count it before it is left out.
const TRUNCATED_PIN: &str = "\0TRUNCATED_PIN";

/// Decodes a binary pin record (used by symbol libraries) into the text property form.
fn binary_pin(b: &[u8]) -> Props {
    let mut c = Cursor::new(b);
    let mut p = Props::default();
    let record = c.i32();
    if record != rec::PIN as i32 {
        return p;
    }
    p.set("RECORD", "2");
    c.skip(1);
    p.set("OWNERPARTID", &i32::from(c.u16() as i16).to_string());
    p.set("OWNERPARTDISPLAYMODE", &c.u8().to_string());
    p.set("SYMBOL_INNEREDGE", &c.u8().to_string());
    p.set("SYMBOL_OUTEREDGE", &c.u8().to_string());
    // The keys text pins use (KiCad's binary decoder writes the same names, AS5-7).
    p.set("SYMBOL_INNER", &c.u8().to_string());
    p.set("SYMBOL_OUTER", &c.u8().to_string());
    let desc_len = c.u8() as usize;
    let desc = c.bytes(desc_len);
    p.set("DESCRIPTION", &crate::props::windows_1252(desc));
    c.skip(1);
    p.set("ELECTRICAL", &c.u8().to_string());
    p.set("PINCONGLOMERATE", &c.u8().to_string());
    p.set("PINLENGTH", &c.u16().to_string());
    p.set("LOCATION.X", &i32::from(c.u16() as i16).to_string());
    p.set("LOCATION.Y", &i32::from(c.u16() as i16).to_string());
    p.set("COLOR", &c.u32().to_string());
    let name = c.pascal_string();
    p.set("NAME", &name);
    let designator = c.pascal_string();
    p.set("DESIGNATOR", &designator);
    if c.pos() > b.len() {
        p = Props::default();
        p.set("RECORD", "2");
        p.set(TRUNCATED_PIN, "1");
    }
    p
}

/// The entries of a symbol's pin side stream (`PinFrac`, `PinWideText`,
/// `PinSymbolLineWidth`, …) by pin ordinal: after a text header, records of `0xD0`, the pin
/// ordinal as a short text, and a `u32`-sized zlib block, inflated up to `limit` bytes.
/// Entries for ordinals at or past `pins` are skipped, and every inflate is charged to
/// `budget`; once it is spent the remaining entries are skipped.
fn pin_side_entries(
    data: &[u8],
    limit: usize,
    pins: usize,
    budget: &mut SideBudget,
) -> HashMap<usize, Vec<u8>> {
    let mut out = HashMap::new();
    let mut c = Cursor::new(data);
    while c.remaining() >= 4 {
        let len = (c.u32() & 0x00FF_FFFF) as usize;
        let mut r = Cursor::new(c.bytes(len));
        if r.u8() != 0xD0 {
            continue;
        }
        let Ok(index) = r.pascal_string().trim().parse::<usize>() else {
            continue;
        };
        if index >= pins {
            continue;
        }
        let allowed = limit.min(budget.left);
        if allowed == 0 {
            budget.exhausted = true;
            break;
        }
        let z = r.block();
        if let Ok(bytes) = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(z, allowed) {
            budget.left -= bytes.len().min(budget.left);
            out.insert(index, bytes);
        } else {
            // A failed inflate may have produced up to `allowed` bytes before failing.
            budget.left -= allowed;
            budget.exhausted |= allowed < limit;
        }
    }
    out
}

/// `PinTextData` contains the pin name settings followed by the designator settings.
/// The saved `PinOverrides` symbol isolates each option. Bit 0 adds an i32 margin in
/// 1/100000 sheet units, bits 1 and 2 select orientation, and bit 4 adds a u16
/// font ID plus a four-byte colour. The model has separate sizes and a name offset.
fn apply_pin_text(pin: &mut Props, bytes: &[u8]) {
    let mut c = Cursor::new(bytes);
    for (key, name) in [
        ("NAME_CUSTOMFONTID", true),
        ("DESIGNATOR_CUSTOMFONTID", false),
    ] {
        let flags = c.u8();
        if flags & !0x17 != 0 {
            return;
        }
        if flags & 1 != 0 {
            if c.remaining() < 4 {
                return;
            }
            let margin = c.i32();
            if name {
                pin.set(
                    "NAME_CUSTOMPOSITION_MARGIN",
                    &(margin / 100_000).to_string(),
                );
                pin.set(
                    "NAME_CUSTOMPOSITION_MARGIN_FRAC",
                    &(margin % 100_000).to_string(),
                );
            }
        }
        if flags & 0x10 != 0 {
            if c.remaining() < 6 {
                return;
            }
            pin.set(key, &c.u16().to_string());
            c.skip(4);
        }
    }
}

/// A symbol's `PinFrac` stream: per pin three `i32` fractions (x, y, length) in 1/100 000
/// unit.
fn pin_fracs(data: &[u8], pins: usize, budget: &mut SideBudget) -> HashMap<usize, [i32; 3]> {
    pin_side_entries(data, 64, pins, budget)
        .into_iter()
        .filter_map(|(index, bytes)| {
            let mut v = Cursor::new(&bytes);
            (v.remaining() >= 12).then(|| (index, [v.i32(), v.i32(), v.i32()]))
        })
        .collect()
}

/// A symbol's `PinWideText` or `PinSymbolLineWidth` stream: per pin a `u32` byte length and
/// that much UTF-16LE property text (`|NAME=…` with the full pin name that the binary pin
/// record cuts at 255 bytes, `|SYMBOL_LINEWIDTH=1`, …).
fn pin_wide_props(data: &[u8], pins: usize, budget: &mut SideBudget) -> HashMap<usize, Props> {
    pin_side_entries(data, 1 << 20, pins, budget)
        .into_iter()
        .map(|(index, bytes)| {
            let mut v = Cursor::new(&bytes);
            let len = (v.u32() as usize).min(v.remaining());
            let (pairs, _) = v.bytes(len).as_chunks::<2>();
            let units: Vec<u16> = pairs.iter().map(|&u| u16::from_le_bytes(u)).collect();
            let text = String::from_utf16_lossy(&units);
            // Split here rather than through `Props::parse`, which reads Windows-1252 bytes.
            let mut props = Props::default();
            for field in text.trim_end_matches('\0').split('|') {
                if let Some((key, value)) = field.split_once('=') {
                    props.set(key, value);
                }
            }
            (index, props)
        })
        .collect()
}

/// Largest embedded image the reader inflates, and the most it inflates for one document.
const MAX_IMAGE: usize = 64 << 20;
const MAX_IMAGES: usize = 256 << 20;

fn report_unreadable_images(design: &mut Design, failed: usize) {
    if failed > 0 {
        let note = Diagnostic::warning(
            "altium.sch.image-unreadable",
            format!(
                "{failed} embedded image(s) are damaged or larger than {} MiB, or all images over the limit",
                MAX_IMAGE >> 20
            ),
        );
        design.diagnostics.push(note.times(count(failed)));
    }
}

/// Keep failed names too: a damaged file must not silently pick up a
/// different drawing with the same basename.
#[derive(Default)]
struct EmbeddedImages {
    /// Pictures are not to be read, so that one without data is none that is missing.
    unwanted: bool,
    paths: HashMap<String, Option<Vec<u8>>>,
    names: HashMap<String, Option<String>>,
}

impl EmbeddedImages {
    fn key(file: &str) -> String {
        file.replace('\\', "/").to_ascii_lowercase()
    }

    fn insert(&mut self, file: &str, image: Option<Vec<u8>>) {
        let key = Self::key(file);
        if !self.paths.contains_key(&key) {
            self.names
                .entry(crate::project::file_part(&key).to_owned())
                .and_modify(|v| *v = None)
                .or_insert_with(|| Some(key.clone()));
        }
        let entry = self.paths.entry(key).or_default();
        if image.is_some() {
            *entry = image;
        }
    }

    fn get(&self, file: &str) -> Option<&Vec<u8>> {
        let key = Self::key(file);
        self.paths
            .get(&key)
            .or_else(|| {
                let path = self.names.get(crate::project::file_part(&key))?.as_ref()?;
                self.paths.get(path)
            })?
            .as_ref()
    }

    fn ambiguous(&self, file: &str) -> bool {
        let key = Self::key(file);
        !self.paths.contains_key(&key)
            && self
                .names
                .get(crate::project::file_part(&key))
                .is_some_and(Option::is_none)
    }
}

/// Embedded files from the `Storage` stream, by file name, and the number of entries that
/// could not be inflated within the size limits.
fn storage(data: &[u8], options: &ReadOptions) -> (EmbeddedImages, usize) {
    let mut out = EmbeddedImages {
        unwanted: !options.images,
        ..EmbeddedImages::default()
    };
    let mut failed = 0;
    if out.unwanted {
        return (out, failed);
    }
    let mut budget = MAX_IMAGES.min(options.max_embedded);
    let mut c = Cursor::new(data);
    // The first record is a text header.
    if c.remaining() < 4 {
        return (out, failed);
    }
    let head = c.u32();
    c.skip((head & 0x00FF_FFFF) as usize);
    while c.remaining() >= 4 {
        let head = c.u32();
        let len = (head & 0x00FF_FFFF) as usize;
        let body = c.bytes(len.min(c.remaining()));
        let mut r = Cursor::new(body);
        if r.remaining() < 2 || r.u8() != 0xD0 {
            continue;
        }
        let name = r.pascal_string();
        let size = r.u32() as usize;
        let z = r.bytes(size.min(r.remaining()));
        let image =
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(z, MAX_IMAGE.min(budget)).ok();
        match &image {
            Some(bytes) => budget -= bytes.len(),
            None => failed += 1,
        }
        out.insert(&name, image);
    }
    (out, failed)
}

/// A `BINARY` storage record of a text document (KiCad's `ASCH_STORAGE_FILE`): `NAME` the
/// file name, `DATA_LEN` the byte count and `DATA` the bytes in hexadecimal, a zlib stream like
/// the binary `Storage` entries. Returns the inflated bytes, or `None`
/// when the hex does not match its length or the stream does not inflate within the limits.
fn binary_storage(p: &Props, budget: usize) -> Option<Vec<u8>> {
    let hex = p.str("DATA").trim().as_bytes();
    let len = usize::try_from(p.int("DATA_LEN")?).ok()?;
    if hex.len() != len.checked_mul(2)? {
        return None;
    }
    let digit = |c: u8| char::from(c).to_digit(16);
    let (pairs, _) = hex.as_chunks::<2>();
    let raw: Vec<u8> = pairs
        .iter()
        .map(|&[hi, lo]| Some((digit(hi)? * 16 + digit(lo)?) as u8))
        .collect::<Option<_>>()?;
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, MAX_IMAGE.min(budget)).ok()
}

/// Converts a length in schematic units with its fraction. Altium keeps coordinates in 32 bits;
/// larger values from a damaged file are clamped there, so sums of a few coordinates cannot
/// overflow.
fn units(whole: i64, frac: i64) -> Coord {
    const LIMIT: f64 = i32::MAX as f64 * NM_PER_UNIT;
    snap_nm(((whole as f64 + frac as f64 / 100_000.0) * NM_PER_UNIT).clamp(-LIMIT, LIMIT))
}

/// A length as its raw whole and `_FRAC` parts, unconverted.
fn raw_len(p: &Props, key: &str) -> (i64, i64) {
    (
        p.int(key).unwrap_or(0),
        with_key(key, "_FRAC", |k| p.int(k)).unwrap_or(0),
    )
}

/// A coordinate that is a sum of record lengths, `(whole, frac)` each, scaled by `sign`
/// (-1, 0 or 1). The parts are added before one rounding, as Altium stores the summed
/// coordinate of the wire end that meets it; rounding each part apart can miss that wire end
/// by a nanometre, and connectivity joins by exact point (AS6-5).
fn units_sum(parts: &[((i64, i64), i64)]) -> Coord {
    let (whole, frac) = parts
        .iter()
        .fold((0i64, 0i64), |(w, f), &((pw, pf), sign)| {
            (
                w.saturating_add(pw.saturating_mul(sign)),
                f.saturating_add(pf.saturating_mul(sign)),
            )
        });
    units(whole, frac)
}

/// `ORIENTATION` in degrees: quarter turns counter-clockwise.
fn orientation(p: &Props) -> f64 {
    (p.int("ORIENTATION").unwrap_or(0).rem_euclid(4) * 90) as f64
}

/// Calls `f` with `a` and `b` joined, on the stack for the short keys records use.
fn with_key<R>(a: &str, b: &str, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = [0u8; 48];
    let n = a.len() + b.len();
    if n <= buf.len() {
        buf[..a.len()].copy_from_slice(a.as_bytes());
        buf[a.len()..n].copy_from_slice(b.as_bytes());
        // Two whole strings joined: always UTF-8.
        f(std::str::from_utf8(&buf[..n]).unwrap_or_default())
    } else {
        f(&format!("{a}{b}"))
    }
}

fn len(p: &Props, key: &str) -> Coord {
    let (whole, fraction) = raw_len(p, key);
    units(whole, fraction)
}

fn pt(p: &Props, prefix: &str) -> Point {
    Point::new(
        with_key(prefix, ".X", |k| len(p, k)),
        with_key(prefix, ".Y", |k| len(p, k)),
    )
}

fn points(p: &Props) -> Vec<Point> {
    use std::fmt::Write;
    // Every vertex but one at the origin needs a key, so the record's size bounds the count.
    let most = i64::try_from(p.len()).unwrap_or(i64::MAX);
    let count = |key| p.int(key).unwrap_or(0).clamp(0, most);
    let first = count("LOCATIONCOUNT");
    // Altium numbers 50 vertices as `X<n>`, `Y<n>` and goes on with `EX51`, `EY51`.
    let all = (first + count("EXTRALOCATIONCOUNT")).min(most);
    let mut key = String::new();
    (1..=all)
        .map(|i| {
            key.clear();
            let _ = write!(key, "{i}");
            let (x, y) = if i > first { ("EX", "EY") } else { ("X", "Y") };
            Point::new(
                with_key(x, &key, |k| len(p, k)),
                with_key(y, &key, |k| len(p, k)),
            )
        })
        .collect()
}

/// Altium's four line widths: smallest, small, medium and large.
fn line_width(p: &Props) -> Coord {
    width_of(p.int("LINEWIDTH").unwrap_or(0))
}

/// The Inside (`SYMBOL_INNER`) and Outside (`SYMBOL_OUTER`) symbols of a pin as graphics:
/// the IEEE mark of the code inside the body past an inner-edge clock, or outside it past an
/// outer-edge mark, in the pin's colour and symbol line width (AS5-7). An Outside 6 that the
/// pin's decoration already shows as the non-logic cross is not drawn again. The second value
/// tells whether a code has no drawn shape.
fn pin_symbols(p: &Props, pin: &Pin) -> (Vec<SchGraphic>, bool) {
    let body = pt(p, "LOCATION");
    let outward = normalize_degrees(pin.direction + 180.0);
    let ink = Stroke {
        width: symbol_line_width(p),
        ..stroke(p)
    };
    let mut out = Vec::new();
    let mut unknown = false;
    let mut add = |mark: Option<Vec<SchGraphic>>| match mark {
        Some(mark) => out.extend(mark),
        None => unknown = true,
    };
    let inner_edge = p.int("SYMBOL_INNEREDGE").unwrap_or(0) != 0;
    let outer_edge = p.int("SYMBOL_OUTEREDGE").unwrap_or(0) != 0;
    if let Some(code) = p.int("SYMBOL_INNER").filter(|&c| c != 0) {
        let gap = if inner_edge { 30.0 } else { 5.0 };
        add(directives::pin_symbol(code, body, outward, true, gap, ink));
    }
    if let Some(code) = p.int("SYMBOL_OUTER").filter(|&c| c != 0)
        && pin.decoration != PinDecoration::NonLogic
    {
        let gap = if outer_edge { 60.0 } else { 5.0 };
        add(directives::pin_symbol(code, body, outward, false, gap, ink));
    }
    (out, unknown)
}

/// The width of a pin's decoration marks (`SYMBOL_LINEWIDTH`, AS6), on the same scale as
/// [`line_width`].
fn symbol_line_width(p: &Props) -> Coord {
    width_of(p.int("SYMBOL_LINEWIDTH").unwrap_or(0))
}

/// Altium's line width code: 0 smallest, 1 small, 2 medium, 3 large.
fn width_of(code: i64) -> Coord {
    match code {
        0 => mil(2.0),
        1 => mil(10.0),
        2 => mil(30.0),
        _ => mil(50.0),
    }
}

/// The drawn width of a bus by its `LINEWIDTH` code (0 smallest to 3 large). Altium draws a
/// bus one step thicker than a wire of the same code, so a bus stands out from the wires
/// it carries (AS6-7). ESTIMATE pending a measurement on an Altium screenshot: the values
/// are 10/30/50/70 mil; correct them here once measured.
const BUS_WIDTHS_MIL: [f64; 4] = [10.0, 30.0, 50.0, 70.0];

fn bus_width(p: &Props) -> Coord {
    // Same code mapping as `width_of`: unknown codes read as large.
    let step = match p.int("LINEWIDTH").unwrap_or(0) {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 3,
    };
    mil(BUS_WIDTHS_MIL[step])
}

fn dash(p: &Props) -> Dash {
    match p
        .int("LINESTYLEEXT")
        .or_else(|| p.int("LINESTYLE"))
        .unwrap_or(0)
    {
        1 => Dash::Dash,
        2 => Dash::Dot,
        3 => Dash::DashDot,
        _ => Dash::Solid,
    }
}

/// A text frame or note as read: see `SheetReader::text_frame`.
enum Frame {
    /// A word-wrapping frame, wrapped by the consumer.
    Wrapped(SchTextBox),
    /// A frame whose lines stay as written: its box (when drawn) and its text.
    Plain(Option<SchGraphic>, Text),
}

/// Altium does not write properties whose value is zero, and colour 0 is black: an absent
/// `COLOR`, `AREACOLOR` or `TEXTCOLOR` is explicit black, not the viewer's theme colour. This
/// holds for strokes, solid fills, texts, junctions and the sheet border (KiCad's importer
/// also reads every colour with default 0).
const ABSENT_COLOR: Color = Color::rgb(0, 0, 0);

/// The most sheet frame zones read per side; ecad-draw draws at most this many.
const MAX_FRAME_ZONES: u32 = 512;

fn stroke(p: &Props) -> Stroke {
    Stroke {
        width: line_width(p),
        color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
        dash: dash(p),
        ..Stroke::default()
    }
}

/// The fill of a shape: `AREACOLOR` when `ISSOLID`, at half opacity when also `TRANSPARENT`
/// (KiCad draws such fills at 50 % alpha, AS5-6). Sheet symbols read `TRANSPARENT` as no fill
/// before calling this.
fn fill(p: &Props) -> Fill {
    if p.bool("ISSOLID") {
        let color = p.color("AREACOLOR").unwrap_or(ABSENT_COLOR);
        if p.bool("TRANSPARENT") {
            Fill::Color(Color::rgba(color.r, color.g, color.b, 128))
        } else {
            Fill::Color(color)
        }
    } else {
        Fill::None
    }
}

/// Paper sizes for `SHEETSTYLE`, in schematic units (10 mil).
const SHEET_SIZES: [(i64, i64); 18] = [
    (1150, 760),
    (1550, 1110),
    (2230, 1570),
    (3150, 2230),
    (4460, 3150),
    (950, 750),
    (1500, 950),
    (2000, 1500),
    (3200, 2000),
    (4200, 3200),
    (1100, 850),
    (1400, 850),
    (1700, 1100),
    (990, 790),
    (1540, 990),
    (2060, 1560),
    (3260, 2060),
    (4280, 3280),
];

/// Cap height over em of a schematic font: the model's one table, which the drawer uses too.
fn cap_ratio(font: &str) -> f64 {
    FontFamily::from_name(font).cap_ratio()
}

#[derive(Clone)]
struct Font {
    size: Coord,
    name: Option<String>,
    bold: bool,
    italic: bool,
}

struct SheetReader<'a, 'd> {
    records: &'a [Props],
    /// `RECORD` of every record, parsed once.
    kinds: Vec<i64>,
    /// Direct owner of every record (`OWNERINDEX` when it names another record).
    owners: Vec<Option<usize>>,
    /// Records owned directly by each record.
    children: Vec<Vec<usize>>,
    images: &'a EmbeddedImages,
    fonts: Vec<Font>,
    system_font: usize,
    /// Show this part of every component, instead of its saved current part.
    part_override: Option<i64>,
    /// Indices into `Sheet::labels` of the labels made from ports.
    port_labels: Vec<usize>,
    /// See `SheetFacts::open_texts`.
    open_texts: Vec<(usize, String)>,
    /// Records skipped because the reader cannot show them, by kind and what they are. Parts
    /// of a library symbol share records, so each is kept by its index and counted once.
    dropped: BTreeMap<(i64, &'static str), BTreeSet<usize>>,
    /// The pin map of each footprint model used, by its record.
    pin_maps: HashMap<usize, HashMap<&'a str, Vec<String>>>,
    /// The date and time known now for the document's expressions.
    at: crate::DocumentTime,
    /// Linked images that the document does not embed.
    missing_images: Vec<String>,
    /// Images that should be embedded, without usable data among the embedded files.
    lost_images: Vec<String>,
    /// Embedded images in a format that is none of AT-SCH-7.5's.
    odd_images: Vec<String>,
    ambiguous_images: Vec<String>,
    diagnostics: &'d mut Vec<Diagnostic>,
}

impl<'a, 'd> SheetReader<'a, 'd> {
    fn new(
        records: &'a [Props],
        images: &'a EmbeddedImages,
        diagnostics: &'d mut Vec<Diagnostic>,
    ) -> Self {
        let kinds: Vec<i64> = records
            .iter()
            .map(|r| r.int("RECORD").unwrap_or(-1))
            .collect();
        let owners: Vec<Option<usize>> = records
            .iter()
            .enumerate()
            .map(|(i, r)| {
                r.int("OWNERINDEX")
                    .and_then(|o| usize::try_from(o).ok())
                    .filter(|&o| o < records.len() && o != i)
            })
            .collect();
        let mut children = vec![Vec::new(); records.len()];
        for (i, o) in owners.iter().enumerate() {
            if let Some(o) = *o {
                children[o].push(i);
            }
        }
        Self {
            records,
            kinds,
            owners,
            children,
            images,
            fonts: Vec::new(),
            system_font: 1,
            part_override: None,
            port_labels: Vec::new(),
            open_texts: Vec::new(),
            dropped: BTreeMap::new(),
            pin_maps: HashMap::new(),
            at: crate::DocumentTime {
                date: String::new(),
                time: String::new(),
            },
            missing_images: Vec::new(),
            lost_images: Vec::new(),
            odd_images: Vec::new(),
            ambiguous_images: Vec::new(),
            diagnostics,
        }
    }

    fn kind(&self, i: usize) -> i64 {
        self.kinds[i]
    }

    fn owner(&self, i: usize) -> Option<usize> {
        self.owners[i]
    }

    /// Notes that record `i` is not shown.
    fn drop_record(&mut self, i: usize) {
        self.drop_part(i, rec::name(self.kind(i)));
    }

    /// Notes that `what`, all or a part of record `i`, is not shown.
    fn drop_part(&mut self, i: usize, what: &'static str) {
        self.dropped
            .entry((self.kind(i), what))
            .or_default()
            .insert(i);
    }

    /// Reads the records as one library symbol: the component at the origin with part 1, and
    /// its other parts in `other_units` (AS5-3). The model's unit bodies hold pins and graphics
    /// only, so texts and images of parts 2 and up are not read. `repeats` bounds what is read
    /// more than once; parts past it or past [`MAX_LIBRARY_PARTS`] are missing from the result.
    fn library_symbol(&mut self, repeats: &mut usize) -> Option<SchSymbol> {
        self.part_override = Some(1);
        let mut sheet = self.read_sheet();
        let mut sym = sheet.symbols.pop()?;
        sym.graphics.append(&mut sheet.graphics);
        sym.images.append(&mut sheet.images);
        if sym.unit_count < 2 {
            return Some(sym);
        }
        let main = self.kinds.iter().rposition(|&k| k == rec::COMPONENT)?;
        let (common, own) = self.records_by_part(main);
        let bytes = |i: usize| -> usize {
            // A key takes about as much room as its value.
            self.records[i].iter().map(|(k, v)| k.len() + v.len()).sum()
        };
        let cost = common
            .iter()
            .filter(|&&i| i != main)
            .map(|&i| bytes(i))
            .sum();
        for part in 2..=sym.unit_count.min(MAX_LIBRARY_PARTS) {
            let Some(left) = repeats.checked_sub(cost) else {
                break;
            };
            *repeats = left;
            self.part_override = Some(i64::from(part));
            let mut order = common.clone();
            order.extend(own.get(&i64::from(part)).into_iter().flatten());
            order.sort_unstable();
            let mut sheet = Sheet::default();
            self.read_records(&mut sheet, &order);
            let Some(mut other) = sheet.symbols.pop() else {
                break;
            };
            other.graphics.append(&mut sheet.graphics);
            let pads: usize = other.pins.iter().map(|p| p.pad_numbers.len()).sum();
            *repeats = repeats.saturating_sub(pads * size_of::<String>());
            sym.other_units.push(UnitBody {
                unit: part,
                graphics: other.graphics,
                pins: other.pins,
            });
        }
        Some(sym)
    }

    /// The records of component `main` that can give pins or graphics: those common to all
    /// parts, and the others by their part.
    fn records_by_part(&self, main: usize) -> (Vec<usize>, HashMap<i64, Vec<usize>>) {
        let mut common = vec![main];
        let mut own: HashMap<i64, Vec<usize>> = HashMap::new();
        let mode = self.records[main].int("DISPLAYMODE").unwrap_or(0);
        for (i, p) in self.records.iter().enumerate() {
            let kind = self.kind(i);
            match self.placement(i) {
                // Which part a footprint model belongs to is looked at again for each part.
                _ if kind == rec::IMPLEMENTATION => common.push(i),
                Placement::Symbol(owner) if owner == main => {
                    let texts = [rec::DESIGNATOR, rec::LABEL, rec::IMAGE];
                    if rec::QUIET.contains(&kind)
                        || texts.contains(&kind)
                        || p.int("OWNERPARTDISPLAYMODE").unwrap_or(0) != mode
                    {
                        continue;
                    }
                    match p.int("OWNERPARTID").unwrap_or(-1) {
                        ..=0 => common.push(i),
                        part => own.entry(part).or_default().push(i),
                    }
                }
                Placement::Sheet
                    if rec::DRAWINGS.contains(&kind)
                        || [rec::IEEE_SYMBOL, rec::TEXT_FRAME, rec::NOTE].contains(&kind) =>
                {
                    common.push(i);
                }
                _ => {}
            }
        }
        (common, own)
    }

    /// Where record `i` belongs. Only records owned directly by a component are symbol
    /// content; parameters of pins and everything below an implementation list (footprint and
    /// simulation models with their parameters) are not, except the footprint implementation
    /// itself, which is found through its list.
    fn placement(&self, i: usize) -> Placement {
        let Some(o) = self.owner(i) else {
            return Placement::Sheet;
        };
        if self.kind(i) == rec::IMPLEMENTATION {
            // Implementations can belong to the component directly or
            // through its implementation list. Both use the same selector.
            if self.kind(o) == rec::COMPONENT {
                return if self.visible_in_part(
                    &self.records[i],
                    rec::IMPLEMENTATION,
                    &self.records[o],
                ) {
                    Placement::Footprint(o)
                } else {
                    Placement::Skip
                };
            }
            if self.kind(o) == rec::IMPLEMENTATION_LIST
                && let Some(c) = self.owner(o)
                && self.kind(c) == rec::COMPONENT
            {
                return Placement::Footprint(c);
            }
        }
        match self.kind(o) {
            rec::COMPONENT => return Placement::Symbol(o),
            rec::SHEET_SYMBOL => return Placement::SheetSymbol(o),
            _ => {}
        }
        // Anything further below a component (pin parameters, model data) is not drawn.
        let mut cur = o;
        for _ in 0..8 {
            match self.owner(cur) {
                Some(up) if self.kind(up) == rec::COMPONENT => return Placement::Skip,
                Some(up) => cur = up,
                None => break,
            }
        }
        Placement::Sheet
    }

    fn font(&self, p: &Props) -> Font {
        let id = p
            .int("TEXTFONTID")
            .or_else(|| p.int("FONTID"))
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.system_font);
        self.fonts.get(id.wrapping_sub(1)).cloned().unwrap_or(Font {
            size: mil(59.6),
            name: None,
            bold: false,
            italic: false,
        })
    }

    fn text(&self, p: &Props, content: String, position: Point) -> Text {
        let font = self.font(p);
        let (h_align, v_align) = justification(p.int("JUSTIFICATION").unwrap_or(0));
        Text {
            text: content,
            position,
            rotation: orientation(p),
            style: TextStyle {
                height: font.size,
                width: font.size,
                thickness: 0,
                font: font.name,
                bold: font.bold,
                italic: font.italic,
                h_align,
                v_align,
                // Altium draws sheet text readable even on mirrored parts (only the anchor
                // moves, which the stored position already holds), and the model's flag means
                // "draw mirror-imaged" (CONTRACT D5): `ISMIRRORED` is not copied.
                mirrored: false,
                color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
                metrics: TextMetrics::Altium,
                fit_width: 0,
                ..TextStyle::default()
            },
            visible: !p.bool("ISHIDDEN"),
        }
    }

    fn read_fonts(&mut self, p: &Props) {
        let n = p
            .int("FONTIDCOUNT")
            .unwrap_or(0)
            .clamp(0, i64::try_from(p.len()).unwrap_or(i64::MAX));
        self.fonts = (1..=n)
            .map(|i| Font {
                // Altium draws an N point font with an em of N × 9 mil on the sheet; the
                // model keeps the cap height, about two thirds of that.
                size: mil(p.float(&format!("SIZE{i}")).unwrap_or(10.0)
                    * 9.0
                    * cap_ratio(p.get(&format!("FONTNAME{i}")).unwrap_or(""))),
                name: p.get(&format!("FONTNAME{i}")).map(str::to_owned),
                bold: p.bool(&format!("BOLD{i}")),
                italic: p.bool(&format!("ITALIC{i}")),
            })
            .collect();
        self.system_font = p
            .int("SYSTEMFONT")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(1);
    }

    fn read_sheet(&mut self) -> Sheet {
        let mut sheet = Sheet::default();
        if let Some(p) = self
            .records
            .iter()
            .find(|r| r.int("RECORD") == Some(rec::SHEET))
        {
            self.read_fonts(p);
            let system = self.fonts.get(self.system_font.wrapping_sub(1)).cloned();
            let custom = p.bool("USECUSTOMSHEET");
            // A custom length with its fraction, or the default when the sheet has none.
            let custom_len = |key: &str, default: i64| {
                if custom && (p.has(key) || p.has(&format!("{key}_FRAC"))) {
                    len(p, key)
                } else {
                    units(default, 0)
                }
            };
            let (mut w, mut h) = if custom {
                (custom_len("CUSTOMX", 1150), custom_len("CUSTOMY", 760))
            } else {
                let style = p
                    .int("SHEETSTYLE")
                    .and_then(|s| usize::try_from(s).ok())
                    .unwrap_or(0);
                let (w, h) = SHEET_SIZES.get(style).copied().unwrap_or(SHEET_SIZES[0]);
                (units(w, 0), units(h, 0))
            };
            if p.int("WORKSPACEORIENTATION") == Some(1) {
                std::mem::swap(&mut w, &mut h);
            }
            sheet.paper = Some(Size::new(w, h));
            sheet.background = p.color("AREACOLOR");
            if p.bool("VISIBLEGRIDON") {
                let pitch = len(p, "VISIBLEGRIDSIZE");
                sheet.visible_grid = (pitch > 0).then_some(pitch);
            }
            let zones = |key: &str, size: Coord| {
                p.int(key)
                    .filter(|_| custom)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&v| v > 0)
                    // Altium's standard sheets divide every 3500 mil or so of paper into a zone.
                    .unwrap_or_else(|| u32::try_from((size / units(350, 0)).max(4)).unwrap_or(4))
                    // A hostile count or a huge sheet must not ask for millions of zones;
                    // ecad-draw lays out at most this many per side (D4-13).
                    .min(MAX_FRAME_ZONES)
            };
            sheet.frame = Some(PageFrame {
                border: p.bool("BORDERON"),
                title_block: p.bool("TITLEBLOCKON"),
                zones_x: zones("CUSTOMXZONES", w),
                zones_y: zones("CUSTOMYZONES", h),
                margin: custom_len("CUSTOMMARGINWIDTH", 20),
                color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
                // Altium letters the zones and the standard title block in the system font.
                text_height: system.as_ref().map_or(0, |f| f.size),
                text_font: system
                    .as_ref()
                    .map(|f| FontFamily::from_name(f.name.as_deref().unwrap_or("Times New Roman"))),
            });
        }
        let all: Vec<usize> = (0..self.records.len()).collect();
        self.read_records(&mut sheet, &all);
        sheet
    }

    /// Reads the records at the indices `order` into `sheet`.
    fn read_records(&mut self, sheet: &mut Sheet, order: &[usize]) {
        // Collect owners before attaching children, even for out-of-order records.
        let mut sheet_slot = HashMap::new();
        let mut component_slot: HashMap<usize, usize> = HashMap::new();
        // The further parts of a library symbol need no copy of its properties.
        let further_part = self.part_override.is_some_and(|part| part > 1);
        for &i in order {
            if self.kind(i) == rec::COMPONENT {
                component_slot.insert(i, sheet.symbols.len());
                sheet.symbols.push(if further_part {
                    SchSymbol::default()
                } else {
                    self.component(&self.records[i])
                });
            } else if self.kind(i) == rec::SHEET_SYMBOL {
                let p = &self.records[i];
                sheet_slot.insert(i, sheet.sheet_symbols.len());
                sheet.sheet_symbols.push(SheetSymbol {
                    name: p.str("NAME").to_owned(),
                    file_name: p.str("FILENAME").to_owned(),
                    device_sheet: p.bool("ISDEVICESHEET")
                        || p.str("SYMBOLTYPE").eq_ignore_ascii_case("Design Item")
                        || p.str("SYMBOLTYPE").eq_ignore_ascii_case("Device Sheet"),
                    position: pt(p, "LOCATION"),
                    size: Size::new(len(p, "XSIZE"), len(p, "YSIZE")),
                    stroke: stroke(p),
                    fill: if p.bool("TRANSPARENT") {
                        Fill::None
                    } else {
                        fill(p)
                    },
                    uid: p
                        .get("UNIQUEID")
                        .filter(|id| !id.trim().is_empty())
                        .map(str::to_owned),
                    ..SheetSymbol::default()
                });
            }
        }
        let mut ports = Vec::new();
        // The footprint models of each symbol, and the one that is used.
        let mut footprints = vec![(Vec::new(), None); sheet.symbols.len()];
        // Shown parameters whose text depends on others: see `Computed`.
        let mut computed = Vec::new();
        let records = self.records;
        for &i in order {
            let p = &records[i];
            let kind = self.kind(i);
            if kind == rec::PIN && p.has(TRUNCATED_PIN) {
                self.drop_part(i, "truncated binary pin");
                continue;
            }
            match self.placement(i) {
                Placement::Symbol(ci) => {
                    if let Some(&slot) = component_slot.get(&ci)
                        && self.visible_in_part(p, kind, &records[ci])
                    {
                        self.add_symbol_child(&mut sheet.symbols[slot], i);
                    }
                    continue;
                }
                Placement::Footprint(ci) => {
                    if let Some(&slot) = component_slot.get(&ci)
                        && p.str("MODELTYPE").eq_ignore_ascii_case("PCBLIB")
                        && !matches!(p.str("MODELNAME").trim(), "" | "*")
                    {
                        let (models, used) = &mut footprints[slot];
                        if p.bool("ISCURRENT") || used.is_none() {
                            *used = Some(i);
                        }
                        models.push(p.str("MODELNAME"));
                    }
                    continue;
                }
                Placement::SheetSymbol(_) if kind == rec::PARAMETER => {
                    self.shown_parameter(p, sheet, &mut computed);
                    continue;
                }
                Placement::SheetSymbol(o) => {
                    if let Some(&slot) = sheet_slot.get(&o) {
                        self.add_sheet_symbol_child(&mut sheet.sheet_symbols[slot], &records[o], i);
                    }
                    continue;
                }
                Placement::Skip => continue,
                Placement::Sheet => {}
            }
            match kind {
                rec::HARNESS_CONNECTOR => self.harness_connector(sheet, i),
                rec::SIGNAL_HARNESS => sheet.harnesses.push(Wire {
                    points: points(p),
                    // The harness stroke uses the schematic display width scale.
                    stroke: Stroke {
                        width: mil(match p.int("LINEWIDTH") {
                            Some(1) => 10.0,
                            Some(2) => 20.0,
                            Some(3) => 40.0,
                            _ => 4.0,
                        }),
                        ..stroke(p)
                    },
                }),
                rec::WIRE => sheet.wires.push(Wire {
                    points: points(p),
                    stroke: stroke(p),
                }),
                rec::BUS => sheet.buses.push(Wire {
                    points: points(p),
                    stroke: Stroke {
                        width: bus_width(p),
                        ..stroke(p)
                    },
                }),
                rec::BUS_ENTRY => sheet.bus_entries.push(Wire {
                    points: vec![pt(p, "LOCATION"), pt(p, "CORNER")],
                    stroke: stroke(p),
                }),
                rec::JUNCTION => {
                    let position = pt(p, "LOCATION");
                    // Cached automatic junctions have no sheet index. Altium
                    // displays them in its junction colour, even on a power wire.
                    sheet.junctions.push(if p.int("INDEXINSHEET") == Some(-1) {
                        junctions::automatic(position)
                    } else {
                        Junction {
                            position,
                            diameter: mil(40.0),
                            color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
                        }
                    });
                }
                // Only an active generic No-ERC (suppress all) marks an intended open pin; a
                // specific one suppresses chosen checks only.
                rec::NO_ERC => {
                    if no_erc_flags(p) == (true, true) {
                        sheet.no_connects.push(pt(p, "LOCATION"));
                    } else {
                        sheet.labels.push(self.no_erc_directive(p));
                    }
                }
                rec::NET_LABEL => {
                    let text = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
                    sheet.labels.push(NetLabel::new(LabelKind::Local, text));
                }
                rec::POWER_PORT => self.power_port(sheet, p),
                rec::PORT => ports.push(i),
                rec::LABEL => {
                    let t = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
                    if t.visible {
                        sheet.texts.push(t);
                    }
                }
                rec::TEXT_FRAME | rec::NOTE => match self.text_frame(p) {
                    Frame::Wrapped(tb) => sheet.text_boxes.push(tb),
                    Frame::Plain(frame, text) => {
                        sheet.graphics.extend(frame);
                        sheet.texts.push(text);
                    }
                },
                rec::IMAGE => sheet.images.extend(self.image(p)),
                rec::PARAMETER_SET => {
                    let label = self.parameter_set(i, p, sheet, &mut computed);
                    sheet.labels.push(label);
                }
                rec::COMPILE_MASK | rec::BLANKET => sheet.areas.push(self.area(i, kind, p)),
                rec::PROBE => {
                    let own: Vec<_> = self.children[i].iter().map(|&c| &records[c]).collect();
                    sheet.probes.push(probe(p, &own));
                }
                rec::HYPERLINK => sheet.hyperlinks.push(SchHyperlink {
                    text: self.text(p, artwork::multiline(p.str("TEXT")), pt(p, "LOCATION")),
                    url: p.str("URL").to_owned(),
                }),
                rec::IEEE_SYMBOL => match directives::ieee_symbol(p) {
                    Some(g) => sheet.graphics.extend(g),
                    None => self.drop_record(i),
                },
                rec::PARAMETER => match self.owner(i).map(|o| self.kind(o)) {
                    // Record 0 is the sheet: naming it as the owner is naming none.
                    None | Some(rec::SHEET) => {
                        sheet
                            .title_block
                            .insert(p.str("NAME").to_owned(), p.str("TEXT").to_owned());
                        self.shown_parameter(p, sheet, &mut computed);
                    }
                    Some(rec::PORT | rec::TEMPLATE) => {
                        self.shown_parameter(p, sheet, &mut computed);
                    }
                    Some(_) => {}
                },
                _ if rec::DRAWINGS.contains(&kind) => match graphic(kind, p) {
                    Some(g) => sheet.graphics.push(g),
                    None => self.drop_record(i),
                },
                _ if rec::QUIET.contains(&kind) => {}
                _ => self.drop_record(i),
            }
        }
        self.compute(sheet, computed);
        // Ports last: they connect at whichever end a wire, bus, pin or power port touches.
        let mut reach = port_reach::PortReach::new(sheet, sheet.labels.len());
        for i in ports {
            self.port(sheet, &records[i], &mut reach);
        }
        if reach.exhausted {
            self.diagnostics.push(Diagnostic::warning(
                "altium.sch.port-reach-limit",
                "too many diagonal wires and ports; some port ends were not joined to \
                 diagonal wires",
            ));
        }
        for (sym, (models, used)) in sheet.symbols.iter_mut().zip(footprints) {
            let Some(used) = used else { continue };
            self.apply_footprint(sym, used);
            if !further_part {
                let mut known = BTreeSet::from([records[used].str("MODELNAME")]);
                let others = models.into_iter().filter(|name| known.insert(name));
                sym.alternate_footprints = others.map(str::to_owned).collect();
            }
        }
        if junctions::add_automatic(sheet) {
            self.diagnostics.push(Diagnostic::warning(
                "altium.sch.junction-limit",
                "too many diagonal wires in different directions; some junction dots on \
                 diagonal wires were not added",
            ));
        }
    }

    /// Adds the text of a parameter that is shown on the sheet. A zero coordinate is not
    /// written, so one key of the location is enough to have one.
    fn shown_parameter(&self, p: &'a Props, sheet: &mut Sheet, computed: &mut Vec<Computed>) {
        let placed = [
            "LOCATION.X",
            "LOCATION.Y",
            "LOCATION.X_FRAC",
            "LOCATION.Y_FRAC",
        ];
        if p.bool("ISHIDDEN") || !placed.iter().any(|key| p.has(key)) {
            return;
        }
        let name = p.bool("SHOWNAME").then(|| p.str("NAME"));
        let text = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
        computed.extend(Computed::new(sheet.texts.len(), name, &text.text, None));
        sheet.texts.push(text);
    }

    /// Puts the computed texts in place once every parameter of the sheet is known. One that
    /// cannot be resolved here keeps the text of the file, since an expression nobody can
    /// resolve must show as written; `open_texts` holds it for a project, which may know it.
    fn compute(&mut self, sheet: &mut Sheet, computed: Vec<Computed>) {
        if computed.is_empty() {
            return;
        }
        // The resolver answers for a copy; the texts themselves are resolved with the rest.
        let mut trial = Sheet {
            title_block: sheet.title_block.clone(),
            file_name: "-".to_owned(),
            texts: computed
                .iter()
                .map(|c| Text {
                    text: c.text.clone(),
                    ..sheet.texts[c.index].clone()
                })
                .collect(),
            ..Sheet::default()
        };
        crate::parameters::Parameters::new(&BTreeMap::new(), &self.at).sheet(&mut trial);
        for (c, tried) in computed.into_iter().zip(trial.texts) {
            if !c.text.starts_with('=') || tried.text != c.text {
                sheet.texts[c.index].text = c.text;
            } else {
                self.open_texts.push((c.index, c.text));
            }
        }
    }

    /// One diagnostic per kind of record left out, and one for linked images.
    fn report(&mut self) {
        for ((kind, what), records) in std::mem::take(&mut self.dropped) {
            let note = Diagnostic::warning(
                "altium.sch.unsupported-record",
                format!(
                    "{} record(s) of kind {kind} ({what}) not shown",
                    records.len()
                ),
            );
            self.diagnostics
                .push(note.about(what).times(count(records.len())));
        }
        let mut push = |images: Vec<String>, note: Diagnostic| {
            self.diagnostics.push(about_all(note, images));
        };
        let ambiguous = std::mem::take(&mut self.ambiguous_images);
        if !ambiguous.is_empty() {
            let note = Diagnostic::warning(
                "altium.sch.image-ambiguous",
                format!(
                    "Multiple stored images match the file name of {}",
                    ambiguous.join(", ")
                ),
            );
            push(ambiguous, note);
        }
        let odd = std::mem::take(&mut self.odd_images);
        if !odd.is_empty() {
            let note = Diagnostic::warning(
                "altium.sch.image-unreadable",
                format!(
                    "{} embedded image(s) are not PNG, JPEG, GIF or BMP: {}",
                    odd.len(),
                    odd.join(", ")
                ),
            );
            push(odd, note);
        }
        let lost = std::mem::take(&mut self.lost_images);
        if !lost.is_empty() {
            let note = Diagnostic::warning(
                "altium.sch.image-missing",
                format!(
                    "{} image(s) without usable data among the embedded files: {}",
                    lost.len(),
                    lost.join(", ")
                ),
            );
            push(lost, note);
        }
        let missing = std::mem::take(&mut self.missing_images);
        if !missing.is_empty() {
            let note = Diagnostic::info(
                "altium.sch.image-missing",
                format!(
                    "{} image(s) linked, not embedded: {}",
                    missing.len(),
                    missing.join(", ")
                ),
            );
            push(missing, note);
        }
    }

    /// Whether a record a component owns belongs to the part and display mode shown. The
    /// designator and parameters are the symbol's fields, shown in every display mode: their
    /// records carry no `OWNERPARTDISPLAYMODE` (AS5-1).
    fn visible_in_part(&self, p: &Props, kind: i64, comp: &Props) -> bool {
        let part = p.int("OWNERPARTID").unwrap_or(-1);
        let current = self
            .part_override
            .unwrap_or_else(|| comp.int("CURRENTPARTID").unwrap_or(1));
        let mode = p.int("OWNERPARTDISPLAYMODE").unwrap_or(0);
        let any_mode = matches!(kind, rec::DESIGNATOR | rec::PARAMETER);
        // Part 0 or below is common to all parts.
        (part <= 0 || part == current) && (any_mode || mode == comp.int("DISPLAYMODE").unwrap_or(0))
    }

    fn component(&self, p: &Props) -> SchSymbol {
        let mut properties = BTreeMap::new();
        for key in [
            "COMPONENTDESCRIPTION",
            "DESIGNITEMID",
            "SOURCELIBRARYNAME",
            "LIBRARYPATH",
        ] {
            if let Some(v) = p.get(key).filter(|v| !v.is_empty() && *v != "*") {
                properties.insert(key.to_owned(), v.to_owned());
            }
        }
        // Kinds old versions cannot represent are stored in newer keys. 0 standard,
        // 1 mechanical, 2 graphical, 3 net tie (in BOM), 4 net tie (no BOM), 5 standard (no
        // BOM), 6 jumper. Altium's part properties page: mechanical and graphical parts are
        // not synchronized with the PCB (placed by hand in both editors, so the board need not
        // hold them); mechanical parts are in the BOM, graphical ones are not.
        let kind = p
            .int("COMPONENTKINDVERSION3")
            .or_else(|| p.int("COMPONENTKINDVERSION2"))
            .or_else(|| p.int("COMPONENTKIND"))
            .unwrap_or(0);
        let exclude_from_bom = matches!(kind, 2 | 4 | 5);
        let mirrored = p.bool("ISMIRRORED");
        let quarter_turn = p.int("ORIENTATION").unwrap_or(0).rem_euclid(2) == 1;
        SchSymbol {
            lib_id: p.str("LIBREFERENCE").to_owned(),
            position: pt(p, "LOCATION"),
            rotation: orientation(p),
            // `ISMIRRORED` flips the part left to right in its own frame before it is turned
            // (see `directives::Frame::map`). The model mirrors in sheet axes after turning:
            // about the Y axis at 0 and 180 degrees, about the X axis at 90 and 270 (A4-4).
            mirror_x: mirrored && quarter_turn,
            mirror_y: mirrored && !quarter_turn,
            unit: u32::try_from(
                self.part_override
                    .unwrap_or_else(|| p.int("CURRENTPARTID").unwrap_or(1)),
            )
            .unwrap_or(1),
            // PARTCOUNT counts one more than the parts a component has.
            unit_count: p
                .int("PARTCOUNT")
                .and_then(|n| u32::try_from(n.checked_sub(1)?).ok())
                .unwrap_or(0),
            properties,
            exclude_from_bom,
            exclude_from_board: matches!(kind, 1 | 2),
            do_not_populate: p.bool("DISABLED") || p.bool("NOTFITTED"),
            uid: p.get("UNIQUEID").map(str::to_owned),
            ..SchSymbol::default()
        }
    }

    fn add_symbol_child(&mut self, sym: &mut SchSymbol, i: usize) {
        let p = &self.records[i];
        let kind = self.kind(i);
        match kind {
            rec::PIN => {
                let pin = self.pin(i);
                // The drawer skips a hidden pin, so its marks must not stay behind (AS8-8).
                if !pin.hidden {
                    let (marks, unknown) = pin_symbols(p, &pin);
                    sym.graphics.extend(marks);
                    if unknown {
                        self.drop_part(i, "pin symbol without a drawn shape");
                    }
                }
                sym.pins.push(pin);
            }
            rec::DESIGNATOR => {
                let text = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
                sym.designator.clone_from(&text.text);
                sym.fields.push(Field {
                    name: "Designator".to_owned(),
                    text,
                    role: FieldRole::Reference,
                    show_name: p.bool("SHOWNAME"),
                });
            }
            rec::PARAMETER => {
                let name = p.str("NAME").to_owned();
                let text = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
                sym.properties.insert(name.clone(), text.text.clone());
                let role = FieldRole::from_name(&name);
                // SHOWNAME draws `Name: Value`; the text keeps the value (AS17).
                sym.fields.push(Field {
                    name,
                    text,
                    role,
                    show_name: p.bool("SHOWNAME"),
                });
            }
            // Images inside a symbol are in sheet coordinates like all symbol content.
            rec::IMAGE => sym.images.extend(self.image(p)),
            rec::IEEE_SYMBOL => match directives::ieee_symbol(p) {
                Some(g) => sym.graphics.extend(g),
                None => self.drop_record(i),
            },
            rec::LABEL => {
                let t = self.text(p, p.str("TEXT").to_owned(), pt(p, "LOCATION"));
                if t.visible {
                    sym.fields.push(Field {
                        name: String::new(),
                        text: t,
                        role: FieldRole::Other,
                        show_name: false,
                    });
                }
            }
            rec::TEXT_FRAME | rec::NOTE => match self.text_frame(p) {
                Frame::Wrapped(tb) => sym.text_boxes.push(tb),
                Frame::Plain(frame, text) => {
                    sym.graphics.extend(frame);
                    sym.fields.push(Field {
                        name: String::new(),
                        text,
                        role: FieldRole::Other,
                        show_name: false,
                    });
                }
            },
            _ if rec::DRAWINGS.contains(&kind) => match graphic(kind, p) {
                Some(g) => sym.graphics.push(g),
                None => self.drop_record(i),
            },
            _ if rec::QUIET.contains(&kind) => {}
            _ => self.drop_record(i),
        }
    }

    /// Only the selected PCB model's map applies, never a simulation model's
    /// or an alternate footprint's. Wait for every pin, including those
    /// recorded after the implementation list.
    fn apply_footprint(&mut self, sym: &mut SchSymbol, model: usize) {
        sym.footprint = Some(self.records[model].str("MODELNAME").to_owned());
        if !self.pin_maps.contains_key(&model) {
            let map = self.pin_map(model);
            self.pin_maps.insert(model, map);
        }
        let mapping = &self.pin_maps[&model];
        for pin in &mut sym.pins {
            if let Some(pads) = mapping.get(pin.number.trim())
                && !(pads.len() == 1 && pads[0] == pin.number)
            {
                pin.pad_numbers.clone_from(pads);
            }
        }
    }

    /// The pads of each pin in the map of a footprint model.
    fn pin_map(&self, model: usize) -> HashMap<&'a str, Vec<String>> {
        let records = self.records;
        let mut mapping = HashMap::new();
        for &list in &self.children[model] {
            if self.kind(list) != rec::MAP_DEFINER_LIST {
                continue;
            }
            for &row in &self.children[list] {
                if self.kind(row) != rec::MAP_DEFINER {
                    continue;
                }
                let def = &records[row];
                let pin = def.str("DESINTF").trim();
                let Some(count) = def
                    .int("DESIMPCOUNT")
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|&n| n > 0 && n <= def.len())
                else {
                    continue;
                };
                if pin.is_empty() {
                    continue;
                }
                // Missing entries invalidate this row. Do not silently
                // assign a multi-pad pin to only a subset of its pads.
                let pads: Option<Vec<_>> = (0..count)
                    .map(|i| {
                        def.get(&format!("DESIMP{i}"))
                            .map(str::trim)
                            .filter(|pad| !pad.is_empty())
                            .map(str::to_owned)
                    })
                    .collect();
                if let Some(pads) = pads {
                    mapping.insert(pin, pads);
                }
            }
        }
        mapping
    }

    fn pin(&self, i: usize) -> Pin {
        let p = &self.records[i];
        let conglomerate = p.int("PINCONGLOMERATE").unwrap_or(0);
        let outward = ((conglomerate & 3) * 90) as f64;
        let length = len(p, "PINLENGTH");
        // The connection end: body plus length, summed before rounding (AS6-5).
        let (dx, dy) = match conglomerate & 3 {
            0 => (1, 0),
            1 => (0, 1),
            2 => (-1, 0),
            _ => (0, -1),
        };
        let reach = raw_len(p, "PINLENGTH");
        let position = Point::new(
            units_sum(&[(raw_len(p, "LOCATION.X"), 1), (reach, dx)]),
            units_sum(&[(raw_len(p, "LOCATION.Y"), 1), (reach, dy)]),
        );
        let inner = p.int("SYMBOL_INNEREDGE").unwrap_or(0);
        let outer = p.int("SYMBOL_OUTEREDGE").unwrap_or(0);
        // Outer edge 1 is a bubble, 4 an active-low input and 17 an active-low output; inner
        // edge 3 is a clock (with an active-low input: the model's `ClockLow`, AS5-5). An
        // Outside symbol 6 (not a logic connection) on a pin with no edge mark is the
        // model's non-logic cross (AS5-7); other Inside and Outside symbols are drawn as
        // graphics by `pin_symbols`.
        let decoration = match (outer, inner == 3) {
            (1, true) => PinDecoration::InvertedClock,
            (1, false) => PinDecoration::Inverted,
            (4, true) => PinDecoration::ClockLow,
            (4, false) => PinDecoration::InputLow,
            (17, _) => PinDecoration::OutputLow,
            (_, true) => PinDecoration::Clock,
            (_, false) if p.int("SYMBOL_OUTER") == Some(6) => PinDecoration::NonLogic,
            (_, false) => PinDecoration::Line,
        };
        // Altium omits values of zero, and 0 is Input.
        let electrical = match p.int("ELECTRICAL").unwrap_or(0) {
            0 => PinElectrical::Input,
            1 => PinElectrical::Bidirectional,
            2 => PinElectrical::Output,
            3 => PinElectrical::OpenCollector,
            5 => PinElectrical::TriState,
            6 => PinElectrical::OpenEmitter,
            7 => PinElectrical::PowerIn,
            _ => PinElectrical::Passive,
        };
        let size = |key| {
            p.int(key)
                .and_then(|id| usize::try_from(id).ok()?.checked_sub(1))
                .and_then(|idx| self.fonts.get(idx))
                .or_else(|| self.fonts.get(self.system_font.wrapping_sub(1)))
                .map_or(mil(48.0), |f| f.size)
        };
        let name_offset =
            if p.has("NAME_CUSTOMPOSITION_MARGIN") || p.has("NAME_CUSTOMPOSITION_MARGIN_FRAC") {
                len(p, "NAME_CUSTOMPOSITION_MARGIN")
            } else {
                mil(50.0)
            };
        let hidden = conglomerate & 0x04 != 0;
        let source_name = p.str("NAME");
        let name = overbars(source_name);
        Pin {
            number: p.str("DESIGNATOR").to_owned(),
            pad_numbers: Vec::new(),
            position,
            direction: normalize_degrees(outward + 180.0),
            length,
            electrical,
            decoration,
            hidden,
            // AD23 saves Connect To as a parameter owned by this pin, even when
            // a component has several hidden pins with the same name.
            hidden_net: self.children[i]
                .iter()
                .filter(|&&child| self.kind(child) == rec::PARAMETER)
                .map(|&child| &self.records[child])
                .find(|param| param.str("NAME").eq_ignore_ascii_case("HiddenNetName"))
                .and_then(|param| param.get("TEXT"))
                .filter(|net| !net.trim().is_empty())
                // A hidden power pin joins the net of its name, and nets keep Altium's
                // spelling of an overbar.
                .or_else(|| {
                    (hidden && electrical == PinElectrical::PowerIn && name != source_name)
                        .then_some(source_name)
                })
                .map(str::to_owned),
            name,
            show_name: conglomerate & 0x08 != 0,
            show_number: conglomerate & 0x10 != 0,
            name_offset,
            name_size: size("NAME_CUSTOMFONTID"),
            number_size: size("DESIGNATOR_CUSTOMFONTID"),
            // Absent is explicit black, as for every other Altium colour (AS6-9).
            color: Some(p.color("COLOR").unwrap_or(ABSENT_COLOR)),
            // From the `PinSymbolLineWidth` side stream (AS6); absent: the pin's line.
            decoration_width: p.has("SYMBOL_LINEWIDTH").then(|| symbol_line_width(p)),
            stack: None,
            description: p.str("DESCRIPTION").to_owned(),
            custom: None,
        }
    }

    /// Adds a sheet entry, name or file name to a sheet symbol.
    fn add_sheet_symbol_child(&mut self, s: &mut SheetSymbol, owner: &Props, i: usize) {
        let p = &self.records[i];
        let kind = self.kind(i);
        match kind {
            rec::SHEET_NAME | rec::SHEET_FILE_NAME => {
                let value = p.str("TEXT").to_owned();
                if kind == rec::SHEET_NAME {
                    s.name.clone_from(&value);
                } else {
                    s.file_name.clone_from(&value);
                }
                let mut t = self.text(p, value, pt(p, "LOCATION"));
                // Bottom-left placement is often omitted from the record.
                if !p.has("LOCATION.X") && !p.has("LOCATION.Y") {
                    t.position = s.position;
                    if kind == rec::SHEET_NAME {
                        t.position.y += mil(100.0);
                    }
                }
                if kind == rec::SHEET_NAME {
                    s.name_text = Some(t);
                } else {
                    s.file_text = Some(t);
                }
            }
            rec::SHEET_ENTRY => {
                let (position, rotation) = artwork::entry_anchor(owner, p);
                let mut text = self.text(p, p.str("NAME").to_owned(), position);
                text.rotation = rotation;
                text.style.color = Some(p.color("TEXTCOLOR").unwrap_or(artwork::BLACK));
                let shape = io_shape(p.int("IOTYPE").unwrap_or(0));
                s.pins.push(NetLabel {
                    shape,
                    graphics: artwork::entry_flag(&text, p, shape),
                    length: Some(mil(150.0)),
                    parameters: harness_parameters(p),
                    ..NetLabel::new(LabelKind::SheetPin, text)
                });
            }
            _ if rec::QUIET.contains(&kind) => {}
            _ => self.drop_part(i, "part of a sheet symbol"),
        }
    }

    fn power_port(&self, sheet: &mut Sheet, p: &Props) {
        let at = pt(p, "LOCATION");
        let dir = orientation(p);
        let style = if p.bool("ISCROSSSHEETCONNECTOR") {
            -1
        } else {
            p.int("STYLE").unwrap_or(0)
        };
        let s = Stroke {
            width: mil(10.0),
            color: Some(p.color("COLOR").unwrap_or(artwork::BLACK)),
            dash: Dash::Solid,
            ..Stroke::default()
        };
        let local = |x: f64, y: f64| Point::new(at.x + mil(x), at.y + mil(y)).rotated(at, dir);
        let mut shapes: Vec<(Shape, bool)> = Vec::new();
        let line = |a: (f64, f64), b: (f64, f64)| Shape::Line {
            start: local(a.0, a.1),
            end: local(b.0, b.1),
        };
        let shape = match style {
            -1 => {
                // Cross-sheet connector: two chevrons.
                for x in [0.0, 30.0] {
                    shapes.push((
                        Shape::Polyline {
                            points: vec![
                                local(x + 20.0, -20.0),
                                local(x, 0.0),
                                local(x + 20.0, 20.0),
                            ],
                        },
                        false,
                    ));
                }
                LabelShape::None
            }
            0 => {
                // Measured on Altium: a 40 mil stem into a 60 mil hairline ring.
                shapes.push((line((0.0, 0.0), (40.0, 0.0)), false));
                shapes.push((
                    Shape::Circle {
                        center: local(70.0, 0.0),
                        radius: mil(30.0),
                    },
                    false,
                ));
                LabelShape::PowerCircle
            }
            1 | 7 => {
                shapes.push((line((0.0, 0.0), (30.0, 0.0)), false));
                let tri = Contour::from_points(&[
                    local(30.0, 10.0),
                    local(50.0, 0.0),
                    local(30.0, -10.0),
                ]);
                shapes.push((Shape::Polygon(Polygon::simple(tri)), true));
                LabelShape::PowerArrow
            }
            3 => {
                shapes.push((line((0.0, 0.0), (30.0, 0.0)), false));
                shapes.push((
                    Shape::Bezier {
                        points: [
                            local(30.0, -20.0),
                            local(50.0, -20.0),
                            local(30.0, 20.0),
                            local(50.0, 20.0),
                        ],
                    },
                    false,
                ));
                LabelShape::PowerWave
            }
            4 | 8 => {
                shapes.push((line((0.0, 0.0), (40.0, 0.0)), false));
                shapes.push((line((40.0, -50.0), (40.0, 50.0)), false));
                shapes.push((line((60.0, -30.0), (60.0, 30.0)), false));
                shapes.push((line((80.0, -10.0), (80.0, 10.0)), false));
                LabelShape::Ground
            }
            5 => {
                shapes.push((line((0.0, 0.0), (40.0, 0.0)), false));
                let tri = Contour::from_points(&[
                    local(40.0, -50.0),
                    local(80.0, 0.0),
                    local(40.0, 50.0),
                ]);
                shapes.push((Shape::Polygon(Polygon::simple(tri)), false));
                LabelShape::SignalGround
            }
            6 | 9 => {
                shapes.push((line((0.0, 0.0), (40.0, 0.0)), false));
                shapes.push((line((40.0, -50.0), (40.0, 50.0)), false));
                for y in [-50.0, 0.0, 50.0] {
                    shapes.push((line((40.0, y), (60.0, y - 20.0)), false));
                }
                LabelShape::Earth
            }
            _ => {
                // Measured on Altium: the bar sits 100 mil from the connection.
                shapes.push((line((0.0, 0.0), (100.0, 0.0)), false));
                shapes.push((line((100.0, -50.0), (100.0, 50.0)), false));
                LabelShape::PowerBar
            }
        };
        let reach = match shape {
            LabelShape::PowerCircle => 125.0,
            LabelShape::Ground | LabelShape::SignalGround => 90.0,
            LabelShape::Earth | LabelShape::None => 70.0,
            LabelShape::PowerArrow | LabelShape::PowerWave => 60.0,
            _ => 100.0,
        };
        let graphics = shapes
            .into_iter()
            .map(|(shape, solid)| SchGraphic {
                // Altium draws the ring of a circle port as a hairline.
                stroke: if matches!(shape, Shape::Circle { .. }) {
                    Stroke {
                        width: width_of(0),
                        ..s
                    }
                } else {
                    s
                },
                shape,
                fill: if solid {
                    s.color.map_or(Fill::Outline, Fill::Color)
                } else {
                    Fill::None
                },
            })
            .collect();
        let mut label_text = self.text(p, p.str("TEXT").to_owned(), at);
        label_text.visible &= p.bool("SHOWNETNAME");
        // A power port or off-sheet connector has no `TEXTCOLOR`: its name keeps the
        // object's `COLOR`, like its glyph (AS6-6).
        if let Some(color) = p.color("TEXTCOLOR") {
            label_text.style.color = Some(color);
        }
        let kind = if style == -1 {
            LabelKind::Global
        } else {
            LabelKind::Power
        };
        sheet.labels.push(NetLabel {
            shape,
            graphics,
            length: Some(mil(reach)),
            ..NetLabel::new(kind, label_text)
        });
    }

    fn port(&mut self, sheet: &mut Sheet, p: &Props, reach: &mut port_reach::PortReach) {
        let style = p.int("STYLE").unwrap_or(0);
        let vertical = (4..=7).contains(&style);
        let (x, y) = (raw_len(p, "LOCATION.X"), raw_len(p, "LOCATION.Y"));
        let span = raw_len(p, "WIDTH");
        let width = units(span.0, span.1);
        let low = Point::new(units(x.0, x.1), units(y.0, y.1));
        // The far end, summed before rounding (AS6-5).
        let along = units_sum(&[(if vertical { y } else { x }, 1), (span, 1)]);
        let high = if vertical {
            Point::new(low.x, along)
        } else {
            Point::new(along, low.y)
        };
        // Altium joins a port end to any point of a wire, bus or harness and to a pin's hot
        // end, a sheet entry or a power port there (A4-2). Ports are read last, so all of
        // those are known and indexed once per sheet; other ports are not counted.
        let (low_wired, high_wired) = (reach.touches(low), reach.touches(high));
        let at_high = !low_wired && high_wired;
        let mut text = self.text(
            p,
            p.str("NAME").to_owned(),
            if at_high { high } else { low },
        );
        text.rotation = match (vertical, at_high) {
            (false, false) => 0.0,
            (false, true) => 180.0,
            (true, false) => 90.0,
            (true, true) => 270.0,
        };
        text.style.color = Some(p.color("TEXTCOLOR").unwrap_or(artwork::BLACK));
        // The arrows follow the I/O type, pointing away from the connected end for an output
        // and towards it for an input; an unspecified port is a plain box whatever its style
        // (Altium's port properties have no arrow style, only the I/O type).
        let shape = io_shape(p.int("IOTYPE").unwrap_or(0));
        // Altium connects a port at both ends. The label is anchored at one end, so when wires
        // reach both, a hidden copy at the high end joins that wire to the same net (and gets
        // the same scope through `port_labels`).
        let far_end = (low_wired && high_wired).then(|| {
            let mut hidden = text.clone();
            hidden.position = high;
            hidden.visible = false;
            NetLabel {
                shape,
                length: Some(width),
                parameters: harness_parameters(p),
                ..NetLabel::new(LabelKind::Global, hidden)
            }
        });
        self.port_labels.push(sheet.labels.len());
        sheet.labels.push(NetLabel {
            shape,
            graphics: artwork::port_flag(&text, p, shape, width),
            length: Some(width),
            parameters: harness_parameters(p),
            ..NetLabel::new(LabelKind::Global, text)
        });
        if let Some(label) = far_end {
            self.port_labels.push(sheet.labels.len());
            sheet.labels.push(label);
        }
    }

    /// A text frame or note. One that word-wraps becomes a [`SchTextBox`], which consumers
    /// wrap with their own font metrics; one that does not keeps its lines as written, as its
    /// box (when drawn) and a plain text, because a text box always wraps.
    fn text_frame(&self, p: &Props) -> Frame {
        let a = pt(p, "LOCATION");
        let b = pt(p, "CORNER");
        let min = Point::new(a.x.min(b.x), a.y.min(b.y));
        let max = Point::new(a.x.max(b.x), a.y.max(b.y));
        let content = artwork::multiline(p.str("TEXT"));
        let margin = len(p, "TEXTMARGIN").max(mil(20.0));
        // AD23 omits ALIGNMENT when saving eHorizontalCentreAlign (0).
        let (h_align, x) = match p.int("ALIGNMENT").unwrap_or(0) {
            0 => (HAlign::Center, i64::midpoint(min.x, max.x)),
            2 => (HAlign::Right, max.x - margin),
            _ => (HAlign::Left, min.x + margin),
        };
        let mut t = self.text(p, content, Point::new(x, max.y - margin));
        t.rotation = 0.0;
        t.style.h_align = h_align;
        t.style.v_align = VAlign::Top;
        t.style.color = Some(p.color("TEXTCOLOR").unwrap_or(ABSENT_COLOR));
        if p.bool("WORDWRAP") {
            let mut stroke = stroke(p);
            if !p.bool("SHOWBORDER") {
                stroke.width = -1;
            }
            return Frame::Wrapped(SchTextBox {
                min,
                max,
                margins: BoxMargins::uniform(margin),
                text: t,
                stroke,
                fill: fill(p),
            });
        }
        let frame = (p.bool("SHOWBORDER") || p.bool("ISSOLID")).then(|| {
            let mut s = stroke(p);
            if !p.bool("SHOWBORDER") {
                s.width = 0;
                s.color = Some(Color::rgba(0, 0, 0, 0));
            }
            SchGraphic {
                shape: Shape::Rect {
                    min,
                    max,
                    corner_radius: 0,
                },
                stroke: s,
                fill: fill(p),
            }
        });
        Frame::Plain(frame, t)
    }

    /// The parameters record `i` owns, by name.
    fn owned_parameters(&self, i: usize) -> BTreeMap<String, String> {
        distinct_names(
            self.children[i]
                .iter()
                .filter(|&&c| self.kind(c) == rec::PARAMETER)
                .map(|&c| (self.records[c].str("NAME"), self.records[c].str("TEXT"))),
        )
    }

    /// A parameter-set directive (record 43): a [`LabelKind::Directive`] label named by `NAME`,
    /// with the parameters it owns, by name, and its flag. Parameters it shows (not hidden)
    /// become sheet texts.
    fn parameter_set(
        &self,
        i: usize,
        p: &Props,
        sheet: &mut Sheet,
        computed: &mut Vec<Computed>,
    ) -> NetLabel {
        let records = self.records;
        let children = || {
            self.children[i]
                .iter()
                .filter(|&&c| self.kind(c) == rec::PARAMETER)
                .map(|&c| &records[c])
        };
        // A value looks in its own set first, whatever the order of the records.
        let mut own: HashMap<String, &str> = HashMap::new();
        for child in children() {
            own.entry(child.str("NAME").to_ascii_uppercase())
                .or_insert(child.str("TEXT"));
        }
        let mut class_mark = false;
        for child in children() {
            let (name, value) = (child.str("NAME"), child.str("TEXT"));
            // The marker's own NAME is visible independently of its hidden ClassName
            // parameter. The child's location and colour do not place that caption.
            class_mark |= name.eq_ignore_ascii_case("ClassName") && child.bool("ISHIDDEN");
            if !child.bool("ISHIDDEN") && !value.is_empty() {
                let name = child.bool("SHOWNAME").then_some(name);
                computed.extend(Computed::new(sheet.texts.len(), name, value, Some(&own)));
                let at = pt(child, "LOCATION");
                sheet.texts.push(self.text(child, value.to_owned(), at));
            }
        }
        let parameters = self.owned_parameters(i);
        let mut text = self.text(p, p.str("NAME").to_owned(), pt(p, "LOCATION"));
        let (graphics, length) = if class_mark {
            if p.bool("MIRROR") || p.bool("ISMIRRORED") {
                text.rotation = (text.rotation + 180.0) % 360.0;
            }
            let (mark, offset) = directives::class_mark(p);
            (mark, Some(offset))
        } else {
            text.visible = false;
            (directives::parameter_set_flag(p), None)
        };
        NetLabel {
            graphics,
            length,
            parameters,
            ..NetLabel::new(LabelKind::Directive, text)
        }
    }

    /// A specific (or inactive) No-ERC mark: a [`LabelKind::Directive`] whose `NoErc`
    /// parameter holds the suppressed error kinds as written (`ErrorKindSetToSuppress`; `All`
    /// when it suppresses everything), with `ConnectionPairsToSuppress` when present and
    /// `IsActive` = `F` when the mark is switched off.
    fn no_erc_directive(&self, p: &Props) -> NetLabel {
        let mut parameters = BTreeMap::new();
        let (active, suppress_all) = no_erc_flags(p);
        parameters.insert(
            "NoErc".to_owned(),
            if suppress_all {
                "All".to_owned()
            } else {
                p.str("ERRORKINDSETTOSUPPRESS").to_owned()
            },
        );
        if let Some(pairs) = p.get("CONNECTIONPAIRSTOSUPPRESS").filter(|v| !v.is_empty()) {
            parameters.insert("ConnectionPairsToSuppress".to_owned(), pairs.to_owned());
        }
        if !active {
            parameters.insert("IsActive".to_owned(), "F".to_owned());
        }
        let mut text = self.text(p, "No ERC".to_owned(), pt(p, "LOCATION"));
        text.visible = false;
        NetLabel {
            graphics: directives::no_erc_mark(p),
            parameters,
            ..NetLabel::new(LabelKind::Directive, text)
        }
    }

    /// A compile mask (211) or blanket (225). The outline is the record's vertices
    /// (`LOCATIONCOUNT`, `X<n>`, `Y<n>`, as polygons store them) or, without vertices, the
    /// rectangle `LOCATION`..`CORNER` that every rectangular Altium object uses. Parameters the
    /// area owns become its parameters. A collapsed mask is read from `ISCOLLAPSED` (or
    /// `COLLAPSED`); no sample shows which key Altium writes.
    fn area(&self, i: usize, kind: i64, p: &Props) -> SchArea {
        let vertices = points(p);
        let (shape, outline) = if vertices.len() >= 3 {
            let polygon = Polygon::simple(Contour::from_points(&vertices));
            (Shape::Polygon(polygon.clone()), polygon)
        } else {
            let (a, b) = (pt(p, "LOCATION"), pt(p, "CORNER"));
            let (min, max) = (
                Point::new(a.x.min(b.x), a.y.min(b.y)),
                Point::new(a.x.max(b.x), a.y.max(b.y)),
            );
            let corners = [min, Point::new(max.x, min.y), max, Point::new(min.x, max.y)];
            (
                Shape::Rect {
                    min,
                    max,
                    corner_radius: 0,
                },
                Polygon::simple(Contour::from_points(&corners)),
            )
        };
        let parameters = self.owned_parameters(i);
        SchArea {
            kind: if kind == rec::BLANKET {
                SchAreaKind::Blanket
            } else {
                SchAreaKind::CompileMask
            },
            graphic: SchGraphic {
                shape,
                stroke: stroke(p),
                // Blankets store their translucent tint without the ISSOLID flag
                // that ordinary filled shapes carry. The drawer applies opacity.
                fill: if kind == rec::BLANKET && p.has("AREACOLOR") {
                    Fill::Color(p.color("AREACOLOR").unwrap_or(ABSENT_COLOR))
                } else {
                    // The drawer gives areas their own opacity: `TRANSPARENT` adds none.
                    match fill(p) {
                        Fill::Color(c) => Fill::Color(Color { a: 255, ..c }),
                        other => other,
                    }
                },
            },
            region: outline,
            parameters,
            collapsed: p.bool("ISCOLLAPSED") || p.bool("COLLAPSED"),
        }
    }

    /// An embedded image record; a linked image that the document does not embed is listed
    /// for one diagnostic.
    fn image(&mut self, p: &Props) -> Option<SchImage> {
        // Extra library units keep pins and artwork only. Avoid copying a
        // common image for every part just to discard it immediately.
        if self.images.unwanted || self.part_override.is_some_and(|part| part > 1) {
            return None;
        }
        let a = pt(p, "LOCATION");
        let b = pt(p, "CORNER");
        let file = p.str("FILENAME");
        // The stored files are named in the system's code page only (AS8-11).
        let plain = p.get(PLAIN_FILE_NAME).unwrap_or(file);
        let found = self.images.get(file).or_else(|| self.images.get(plain));
        let Some(data) = found.cloned() else {
            if self.images.ambiguous(file) || self.images.ambiguous(plain) {
                self.ambiguous_images.push(file.to_owned());
            } else if p.bool("EMBEDIMAGE") {
                self.lost_images.push(file.to_owned());
            } else {
                self.missing_images.push(file.to_owned());
            }
            return None;
        };
        let mime = sniff_mime(&data);
        if mime == UNKNOWN_MIME {
            self.odd_images.push(file.to_owned());
        }
        Some(SchImage {
            min: Point::new(a.x.min(b.x), a.y.min(b.y)),
            max: Point::new(a.x.max(b.x), a.y.max(b.y)),
            mime: mime.to_owned(),
            data,
            ..SchImage::default()
        })
    }
}

/// Where a record belongs, by its owner.
enum Placement {
    /// Drawn on the sheet.
    Sheet,
    /// Content of the component at this index.
    Symbol(usize),
    /// Footprint implementation of the component at this index.
    Footprint(usize),
    /// Content of the sheet symbol at this index.
    SheetSymbol(usize),
    /// Data below a component that is not symbol content.
    Skip,
}

/// A shown parameter whose text is not simply its value, decided when all parameters are read.
struct Computed {
    /// Where the text is in `Sheet::texts`.
    index: usize,
    /// The text to show when it is plain or can be resolved.
    text: String,
}

impl Computed {
    /// What the text at `index` shows for a parameter's `value`: `name: value` when the name
    /// shows too (`SHOWNAME=T`; Altium knowledge base, "Component Parameter Name Appears with
    /// Value"), and the parameters of its `own` directive in place of their names. `None` when
    /// that is the value itself. An expression stays one, for the resolver.
    fn new(
        index: usize,
        name: Option<&str>,
        value: &str,
        own: Option<&HashMap<String, &str>>,
    ) -> Option<Self> {
        let Some(expr) = value.strip_prefix('=') else {
            let text = format!("{}: {value}", name?);
            return Some(Self { index, text });
        };
        let inner = own.and_then(|own| inline(expr, own, &mut 512, 0));
        if name.is_none() && inner.is_none() {
            return None;
        }
        let inner = inner.as_deref().unwrap_or(expr);
        let text = match name {
            Some(name) => format!("={}+{inner}", quoted(&format!("{name}: "))),
            None => format!("={inner}"),
        };
        Some(Self { index, text })
    }
}

/// `text` as a literal of an Altium expression.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The most bytes an expression grows to when the parameters of a directive replace their
/// names; the resolver gives up at the same size.
const MAX_INLINE: usize = 65_536;

/// Expression `expr` (without its `=`) with the names in `own` (upper case) replaced by their
/// values. `None` for a syntax error, a loop, more than `budget` replacements or a result past
/// [`MAX_INLINE`].
fn inline(
    expr: &str,
    own: &HashMap<String, &str>,
    budget: &mut usize,
    depth: u8,
) -> Option<String> {
    if depth >= 16 {
        return None;
    }
    let mut rest = expr.trim();
    let mut out = String::new();
    loop {
        if let Some(literal) = rest.strip_prefix('\'') {
            let mut end = 0;
            loop {
                end += literal[end..].find('\'')? + 1;
                if !literal[end..].starts_with('\'') {
                    break;
                }
                end += 1;
            }
            out.push('\'');
            out.push_str(&literal[..end]);
            rest = literal[end..].trim_start();
        } else {
            let end = rest.find('+').unwrap_or(rest.len());
            let key = rest[..end].trim();
            // `*` is "not set" and gives way to the sheet and the project.
            match own.get(&key.to_ascii_uppercase()) {
                Some(value) if !matches!(*value, "" | "*") => {
                    *budget = budget.checked_sub(1)?;
                    match value.strip_prefix('=') {
                        Some(nested) => out.push_str(&inline(nested, own, budget, depth + 1)?),
                        None => out.push_str(&quoted(value)),
                    }
                }
                _ => out.push_str(key),
            }
            rest = &rest[end..];
        }
        if out.len() > MAX_INLINE {
            return None;
        }
        if rest.is_empty() {
            return Some(out);
        }
        rest = rest.strip_prefix('+')?.trim_start();
        out.push('+');
    }
}

/// Parameters by name. The first of several with one name (in any case) keeps it, the next
/// ones get a number: `Rule`, `Rule 2`, `Rule 3`.
fn distinct_names<'a>(
    parameters: impl Iterator<Item = (&'a str, &'a str)>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut used = HashSet::new();
    let mut next: HashMap<String, usize> = HashMap::new();
    for (name, value) in parameters {
        let key = name.to_ascii_uppercase();
        let mut free = name.to_owned();
        if !used.insert(key.clone()) {
            let n = next.entry(key).or_insert(2);
            loop {
                free = format!("{name} {n}");
                *n += 1;
                if used.insert(free.to_ascii_uppercase()) {
                    break;
                }
            }
        }
        out.insert(free, value.to_owned());
    }
    out
}

/// A pin name with Altium's overbars, a backslash after each barred character, in the model's
/// spelling: `R\S\T\` is `~{RST}`. A name with braces of its own cannot be told from markup
/// and stays as written.
fn overbars(name: &str) -> String {
    if !name.contains('\\') || name.contains(['{', '}']) {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 3);
    let mut barred = false;
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        let bar = chars.next_if_eq(&'\\').is_some();
        while bar && chars.next_if_eq(&'\\').is_some() {}
        if bar != barred {
            out.push_str(if bar { "~{" } else { "}" });
            barred = bar;
        }
        out.push(c);
    }
    if barred {
        out.push('}');
    }
    out
}

/// Whether a No-ERC record is active, and whether it suppresses every error kind. Altium
/// leaves out what is false; only a record of an old version, with none of the keys that chose
/// among error kinds, means both by leaving them out.
fn no_erc_flags(p: &Props) -> (bool, bool) {
    let chosen = p.has("ERRORKINDSETTOSUPPRESS") || p.has("CONNECTIONPAIRSTOSUPPRESS");
    let all = p.bool("SUPPRESSALL") || !(p.has("SUPPRESSALL") || chosen);
    let active = p.bool("ISACTIVE") || !(p.has("ISACTIVE") || p.has("SUPPRESSALL") || chosen);
    (active, all)
}

fn harness_parameters(p: &Props) -> BTreeMap<String, String> {
    let kind = p.str("HARNESSTYPE").trim();
    if kind.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([("HarnessType".to_owned(), kind.to_owned())])
    }
}

fn io_shape(io: i64) -> LabelShape {
    match io {
        1 => LabelShape::Output,
        2 => LabelShape::Input,
        3 => LabelShape::Bidirectional,
        _ => LabelShape::Passive,
    }
}

/// Maps Altium's 0–8 justification (bottom, middle, top rows; left to right) to alignments.
fn justification(j: i64) -> (HAlign, VAlign) {
    let h = match j % 3 {
        1 => HAlign::Center,
        2 => HAlign::Right,
        _ => HAlign::Left,
    };
    let v = match j / 3 {
        1 => VAlign::Middle,
        2 => VAlign::Top,
        _ => VAlign::Bottom,
    };
    (h, v)
}

/// The type of stored data in none of the formats Altium embeds.
const UNKNOWN_MIME: &str = "application/octet-stream";

fn sniff_mime(data: &[u8]) -> &'static str {
    match data {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, ..] => "image/jpeg",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'B', b'M', ..] => "image/bmp",
        _ => UNKNOWN_MIME,
    }
}

/// Converts a drawing record to a graphic, in the record's own coordinates.
pub(crate) fn graphic(kind: i64, p: &Props) -> Option<SchGraphic> {
    let at = pt(p, "LOCATION");
    let shape = match kind {
        rec::LINE => Shape::Line {
            start: at,
            end: pt(p, "CORNER"),
        },
        rec::POLYLINE => Shape::Polyline { points: points(p) },
        rec::POLYGON => Shape::Polygon(Polygon::simple(Contour::from_points(&points(p)))),
        rec::RECTANGLE | rec::ROUND_RECT => {
            let b = pt(p, "CORNER");
            let corner_radius = if kind == rec::ROUND_RECT {
                len(p, "CORNERXRADIUS").min(len(p, "CORNERYRADIUS"))
            } else {
                0
            };
            Shape::Rect {
                min: Point::new(at.x.min(b.x), at.y.min(b.y)),
                max: Point::new(at.x.max(b.x), at.y.max(b.y)),
                corner_radius,
            }
        }
        rec::ELLIPSE => {
            let rx = len(p, "RADIUS");
            // A radius under one unit has only its fraction written.
            let ry = if p.has("SECONDARYRADIUS") || p.has("SECONDARYRADIUS_FRAC") {
                len(p, "SECONDARYRADIUS")
            } else {
                rx
            };
            if rx == ry {
                Shape::Circle {
                    center: at,
                    radius: rx,
                }
            } else {
                Shape::Ellipse {
                    center: at,
                    radius_x: rx,
                    radius_y: ry,
                    rotation: 0.0,
                }
            }
        }
        rec::PIECHART => {
            // A sector: the arc and both radii, filled when solid.
            let r = len(p, "RADIUS");
            let start = p.float("STARTANGLE").unwrap_or(0.0);
            let end = p.float("ENDANGLE").unwrap_or(360.0);
            let mut sweep = normalize_degrees(end - start);
            if sweep == 0.0 {
                sweep = 360.0;
            }
            let steps = 48;
            let mut points = vec![at];
            points.extend((0..=steps).map(|i| {
                let a = (start + sweep * f64::from(i) / f64::from(steps)).to_radians();
                Point::from_f64(
                    at.x as f64 + r as f64 * a.cos(),
                    at.y as f64 + r as f64 * a.sin(),
                )
            }));
            Shape::Polygon(Polygon::simple(Contour::from_points(&points)))
        }
        rec::ARC | rec::ELLIPTICAL_ARC => {
            let rx = len(p, "RADIUS");
            let ry = if kind == rec::ELLIPTICAL_ARC {
                len(p, "SECONDARYRADIUS")
            } else {
                rx
            };
            let start = p.float("STARTANGLE").unwrap_or(0.0);
            let end = p.float("ENDANGLE").unwrap_or(360.0);
            let mut sweep = normalize_degrees(end - start);
            if sweep == 0.0 {
                sweep = 360.0;
            }
            if rx == ry || ry == 0 {
                Shape::Arc {
                    center: at,
                    radius: rx,
                    start_angle: start,
                    sweep,
                }
            } else {
                let steps = 48;
                let points = (0..=steps)
                    .map(|i| {
                        let a = (start + sweep * f64::from(i) / f64::from(steps)).to_radians();
                        Point::from_f64(
                            at.x as f64 + rx as f64 * a.cos(),
                            at.y as f64 + ry as f64 * a.sin(),
                        )
                    })
                    .collect();
                Shape::Polyline { points }
            }
        }
        rec::BEZIER => {
            let pts = points(p);
            // One record can hold several joined curves: 1 + 3n points. What is left over
            // after the last whole curve is drawn straight.
            if pts.len() < 2 {
                return None;
            }
            if let [p0, p1, p2, p3] = pts[..] {
                Shape::Bezier {
                    points: [p0, p1, p2, p3],
                }
            } else {
                let mut flat = vec![pts[0]];
                let (curves, rest) = pts[1..].as_chunks::<3>();
                for seg in curves {
                    let start = *flat.last().unwrap_or(&pts[0]);
                    flat.extend(
                        ecad_model::outline::flatten_bezier(&[start, seg[0], seg[1], seg[2]], 16)
                            .into_iter()
                            .skip(1),
                    );
                }
                flat.extend(rest);
                Shape::Polyline { points: flat }
            }
        }
        _ => return None,
    };
    let filled = matches!(
        kind,
        rec::POLYGON | rec::RECTANGLE | rec::ROUND_RECT | rec::ELLIPSE | rec::PIECHART
    );
    Some(SchGraphic {
        shape,
        stroke: stroke(p),
        fill: if filled { fill(p) } else { Fill::None },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_units() {
        assert_eq!(units(10, 0), mil(100.0));
        assert_eq!(units(0, 50_000), mil(5.0));
    }

    #[test]
    fn font_families_match_the_drawer() {
        for (name, family) in [
            ("Times New Roman", FontFamily::Serif),
            ("Courier New", FontFamily::Mono),
            ("Arial", FontFamily::Sans),
            ("Microsoft Sans Serif", FontFamily::Sans),
            ("Georgia", FontFamily::Serif),
            ("KiCad Font", FontFamily::Stroke),
        ] {
            assert_eq!(FontFamily::from_name(name), family, "{name}");
        }
        assert!((cap_ratio("Courier New") - 0.66).abs() < 1e-12);
        assert!((cap_ratio("Times New Roman") - 0.662).abs() < 1e-12);
    }

    #[test]
    fn header_versions() {
        assert_eq!(
            header_version("Protel for Windows - Schematic Capture Binary File Version 5.0")
                .as_deref(),
            Some("5.0")
        );
        assert_eq!(header_version("Icon storage"), None);
        assert_eq!(header_version("x version "), None);
    }

    #[test]
    fn justification_grid() {
        assert_eq!(justification(0), (HAlign::Left, VAlign::Bottom));
        assert_eq!(justification(4), (HAlign::Center, VAlign::Middle));
        assert_eq!(justification(8), (HAlign::Right, VAlign::Top));
    }
}
