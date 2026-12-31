//! Reads `.PcbDoc` boards and `.PcbLib` footprint libraries.
//!
//! A PCB document is an OLE compound file. Property-list streams (`Board6`, `Nets6`,
//! `Components6`, `Polygons6`, `Models`) hold `|KEY=VALUE|` records; primitive streams (`Pads6`,
//! `Tracks6`, `Arcs6`, `Vias6`, `Texts6`, `Fills6`, `ShapeBasedRegions6`, `ComponentBodies6`) hold
//! binary records. Lengths are stored in units of 1/10 000 mil.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use ecad_model::board::{
    Board, BoardText, Component, ComponentId, Drill, Graphic, Ipc4761, Islands, Jumper, KeepOut,
    Model3d, ModelFormat, ModelSource, NetId, NetInterner, Pad, PadCopper, PadKind, PadShape,
    TextRole, Track, Via, ViaMask, ViaProtection, Zone, ZoneSettings,
};
use ecad_model::fabrication::{LandFunction, LandRecord};
use ecad_model::geometry::{
    Contour, Coord, FontFamily, HAlign, PathSegment, Point, Point3, Polygon, Shape, Size, Stroke,
    Text, TextMetrics, TextStyle, VAlign, normalize_degrees,
};
use ecad_model::layer::{
    DEFAULT_BOARD_THICKNESS, Layer, LayerInfo, LayerSpan, Side, StackEntry, StackMaterial,
};
use ecad_model::lettering::{TextBox, stroke_width};
use ecad_model::stackup::{DielectricKind, ViaKind, ViaSpan};
use ecad_model::{Design, Diagnostic, Owner, SourceFormat};

use crate::binary::{Cursor, utf16_z};
use crate::compound::Compound;
use crate::props::{Props, records};
use crate::{Error, ReadOptions};
use custom_masks::NO_EXPANSION;
use limits::{Limits, MAX_INFLATED, MAX_STACK_DOCUMENT, MAX_TEXT, Quota};

mod appearance;
mod barcode;
mod custom_masks;
mod limits;
mod palette;
mod part_parameters;
pub(crate) mod rules;
pub(crate) mod signals;
pub(crate) mod stack_document;
mod stack_regions;

pub use rules::read_rules;

/// Converts Altium internal units (1/10 000 mil) to nanometres.
pub(crate) fn units(v: i64) -> Coord {
    crate::props::snap_nm(v as f64 * 2.54)
}

/// Minimum geometry in the main block, before optional tails. A via's layer pair
/// follows its drill and is required when writing, even when both bytes are zero.
pub(crate) const TRACK_GEOMETRY: usize = 33;
pub(crate) const ARC_GEOMETRY: usize = 45;
pub(crate) const VIA_GEOMETRY: usize = 29;

/// Primitive record types in binary streams.
pub(crate) mod kind {
    pub const ARC: u8 = 1;
    pub const PAD: u8 = 2;
    pub const VIA: u8 = 3;
    pub const TRACK: u8 = 4;
    pub const TEXT: u8 = 5;
    pub const FILL: u8 = 6;
    pub const REGION: u8 = 11;
    pub const BODY: u8 = 12;
}

/// Legacy one-byte layer numbers.
mod legacy {
    pub const TOP: u8 = 1;
    pub const BOTTOM: u8 = 32;
    pub const TOP_OVERLAY: u8 = 33;
    pub const BOTTOM_OVERLAY: u8 = 34;
    pub const TOP_PASTE: u8 = 35;
    pub const BOTTOM_PASTE: u8 = 36;
    pub const TOP_SOLDER: u8 = 37;
    pub const BOTTOM_SOLDER: u8 = 38;
    pub const PLANE1: u8 = 39;
    pub const PLANE16: u8 = 54;
    pub const DRILL_GUIDE: u8 = 55;
    pub const KEEP_OUT: u8 = 56;
    pub const MECH1: u8 = 57;
    pub const MECH16: u8 = 72;
    pub const DRILL_DRAWING: u8 = 73;
    pub const MULTI_LAYER: u8 = 74;
}

/// Legacy and V7 layer ids used by pads, drawings and the layer stack.
pub(crate) const TOP: (u8, u32) = (legacy::TOP, 0x0100_0001);
pub(crate) const BOTTOM: (u8, u32) = (legacy::BOTTOM, 0x0100_FFFF);
pub(crate) const MULTI: (u8, u32) = (legacy::MULTI_LAYER, 0x0103_000F);

/// A nonzero signed number groups the pads of a jumper within a part.
pub(crate) const PAD_JUMPER: std::ops::Range<usize> = 110..112;

/// Altium uses this id in preference to the layer byte at the start of the pad.
pub(crate) const PAD_LAYER_ID: std::ops::Range<usize> = 114..118;

/// Old libraries may have a valid drill but a conflicting top-layer id from a pad
/// template. Keep the legacy geometry recoverable and warn about what Altium sees.
fn conflicting_pad_layer(block: &[u8], byte: u8) -> bool {
    let Some(id) = block.get(PAD_LAYER_ID) else {
        return false;
    };
    let layers = [TOP, BOTTOM, MULTI];
    layers.iter().any(|(b, _)| *b == byte)
        && layers
            .iter()
            .any(|(b, v7)| *b != byte && id == v7.to_le_bytes())
}

/// Altium leaves the body empty if this sum of the uncompressed STEP bytes differs.
/// The first two bytes both have weight one, then the weight is the zero-based index.
pub(crate) fn model_checksum(data: &[u8]) -> u32 {
    data.iter().enumerate().fold(0u32, |sum, (index, &byte)| {
        sum.wrapping_add((index.max(1) as u32).wrapping_mul(u32::from(byte)))
    })
}

/// Reads a `.PcbDoc` file.
///
/// # Errors
///
/// Fails when the bytes are not a compound file or have no `Board6` stream.
///
/// # Examples
///
/// ```
/// use ecad_model::layer::Layer;
///
/// let bytes = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let board = altium_tools::read_pcbdoc("simple.PcbDoc", &bytes)?.board.unwrap();
/// assert_eq!(board.copper_layer_count, 2);
/// assert!(board.tracks.iter().any(|t| t.layer == Layer::BOTTOM_COPPER));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_pcbdoc(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    read_board_document(file_name, bytes, &ReadOptions::default())
}

/// [`read_pcbdoc`] with options.
pub(crate) fn read_board_document(
    file_name: &str,
    bytes: &[u8],
    options: &ReadOptions,
) -> Result<Design, Error> {
    let params = crate::parameters::Parameters::new(&BTreeMap::new(), &options.time);
    let mut design = read_document(file_name, bytes, &params, options, None)?;
    design.diagnostics.extend(params.limit());
    Ok(design)
}

/// [`read_board_document`] with the parameters of a project, which have the time. The places of the parts in the
/// schematic are added to `source_paths`.
pub(crate) fn read_document(
    file_name: &str,
    bytes: &[u8],
    params: &crate::parameters::Parameters,
    options: &ReadOptions,
    source_paths: Option<&mut Vec<String>>,
) -> Result<Design, Error> {
    let cf = crate::open_compound(bytes)?;
    let read = read_items(file_name, &cf, Some(params), options, source_paths);
    read.map(|(design, _)| design)
}

/// Where a board's items are in its file, each list beside the one of the same name in [`Board`].
/// `None` for what cannot be changed alone: it is locked, or part of something else.
#[derive(Debug, Default)]
#[cfg_attr(
    not(feature = "edit"),
    allow(dead_code, reason = "read by the board editor only")
)]
pub(crate) struct Places {
    /// `UNIQUEID` of the components, else that of their symbol, else the designator.
    pub(crate) components: Vec<Option<String>>,
    /// `track:3` is the fourth record of `Tracks6`, `arc:3` that of `Arcs6`.
    pub(crate) tracks: Vec<Option<String>>,
    /// `via:3` is the fourth record of `Vias6`.
    pub(crate) vias: Vec<Option<String>>,
    /// The layer bytes of the copper layers.
    pub(crate) copper: HashMap<u8, Layer>,
    /// The rows of the layers in [`Board::stackup`]. A coating that only the 3D view has a color for has none.
    pub(crate) stack: Vec<Option<StackPlace>>,
    /// What the file adds to all coordinates.
    pub(crate) origin: Point,
}

/// A row of the layer stack in the properties of the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StackPlace {
    /// The number in the keys of the row. In the oldest files it is the byte of the copper layer, or for a dielectric that of
    /// the copper above it.
    pub(crate) index: usize,
    /// Altium's id of the layer; negative in the oldest files.
    pub(crate) id: i64,
}

/// [`read_document`], and where everything is in the file.
pub(crate) fn read_with_places(
    file_name: &str,
    cf: &Compound<'_>,
    params: Option<&crate::parameters::Parameters>,
    source_paths: Option<&mut Vec<String>>,
) -> Result<(Design, Places), Error> {
    read_items(file_name, cf, params, &ReadOptions::default(), source_paths)
}

fn read_items(
    file_name: &str,
    cf: &Compound<'_>,
    params: Option<&crate::parameters::Parameters>,
    options: &ReadOptions,
    mut source_paths: Option<&mut Vec<String>>,
) -> Result<(Design, Places), Error> {
    let board_props = cf
        .stream("/Board6/Data")
        .ok_or(Error::MissingStream("Board6"))?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    design.diagnostics.extend(cf.damage());
    let mut details = pcb_records(&board_props);
    let mut board_props = if details.is_empty() {
        Props::default()
    } else {
        details.remove(0)
    };
    // Display settings may be stored in separate Board6 records.
    for record in &details {
        for key in ["2DCONFIGURATION", "3DCONFIGURATION"] {
            if board_props.str(key).is_empty()
                && let Some(value) = record.get(key).filter(|s| !s.is_empty())
            {
                board_props.set(key, value);
            }
        }
    }
    design.source.version = board_props.get("VERSION").map(str::to_owned);
    let mut r = PcbReader::new(&board_props, &mut design.diagnostics);
    for record in &details {
        r.read_layer_pairs(record);
    }
    r.read_outline(&board_props);
    r.limits = Limits::new(options);

    let read = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    r.wide_strings = wide_string_table(&read("WideStrings6"));
    let rules = signals::read_rules(&read("Rules6"));
    let mut length_rules = rules.lengths;
    r.board.plane_clearance = rules.plane_clearance;
    r.expansions = expansions(&read("ExtendedPrimitiveInformation"), &rules.masks);
    r.custom_masks = custom_masks::read(&read("CustomMaskShapes"));
    r.pad_ids = part_parameters::pad_ids(&read("UniqueIDPrimitiveInformation"));
    r.via_structures = via_structures(&read("ViaStructureManager"), &read("ViaStructures"));
    r.via_mask_from_hole = rules.via_mask_from_hole;
    for (i, p) in pcb_records(&read("Models")).into_iter().enumerate() {
        let file = options.models.then(|| (cf, format!("/Models/{i}")));
        r.models
            .insert(p.str("ID").to_owned(), EmbeddedModel::new(p, file));
    }
    // Primitives name nets by their index in Nets6; a net without a name is "no net".
    let mut interner = NetInterner::new(&r.board);
    for p in pcb_records(&read("Nets6")) {
        let id = interner.intern(&mut r.board, p.str("NAME"));
        r.net_map.push(id);
        if let Some(id) = id {
            r.net_display(id, &p);
        }
    }
    for (_, record) in crate::props::raw_records(&read("Components6")) {
        let p = Props::parse(record);
        // Component.uid keeps the leaf ID. Indexed channels need the full
        // sheet-symbol path until the project has matched the physical names.
        if let Some(paths) = &mut source_paths {
            paths.push(p.str("SOURCEUNIQUEID").to_owned());
        }
        // Altium Designer has written `UNIQUEID` for some years only.
        let id = ["UNIQUEID", "SOURCEUNIQUEID", "SOURCEDESIGNATOR"];
        let id = id.iter().map(|key| p.str(key).trim());
        let id = id
            .into_iter()
            .find(|id| !id.is_empty() && !p.bool("LOCKED"));
        r.places.components.push(id.map(str::to_owned));
        r.add_component(&p);
    }
    let twice = part_parameters::repeated(r.board.components.iter().map(|c| c.id.as_deref()));
    let twice: HashSet<String> = twice.into_iter().flatten().map(str::to_owned).collect();
    for component in &mut r.board.components {
        component.id.take_if(|id| twice.contains(id));
    }
    part_parameters::read(&read("PrimitiveParameters"), &mut r.board.components);
    for p in records(&read("Polygons6")) {
        r.add_polygon(&p);
    }
    r.invert_pour_order();
    let regions = {
        let shape_based = read("ShapeBasedRegions6");
        if shape_based.is_empty() {
            (read("Regions6"), false)
        } else {
            (shape_based, true)
        }
    };
    for name in ["Arcs6", "Pads6", "Vias6", "Tracks6", "Texts6", "Fills6"] {
        let data = read(name);
        r.read_primitives(&data, None, false);
    }
    r.read_primitives(&regions.0, None, regions.1);
    let bodies = read("ShapeBasedComponentBodies6");
    if bodies.is_empty() {
        r.read_primitives(&read("ComponentBodies6"), None, false);
    } else {
        r.read_primitives(&bodies, None, true);
    }
    r.resolve_texts(file_name, params);
    // Extraction can defer plain labels, but a barcode becomes fixed artwork here.
    let fallback = (params.is_none() && !r.barcodes.is_empty()).then(|| {
        crate::parameters::Parameters::new(&BTreeMap::new(), &crate::DocumentTime::default())
    });
    r.resolve_barcodes(file_name, params.or(fallback.as_ref()));
    r.read_stack_regions(&board_props, &read("BoardRegions"));
    // A rigid-flex document may acquire its first usable perimeter from
    // BoardRegions. Unsplit planes inherit that final routed outline.
    r.plane_nets(&board_props, &interner);
    r.jumpers();
    r.net_ties();
    r.finish_through_bodies();
    r.dimensions(&read("Dimensions6"));
    // Streams with geometry that is not read yet: report what is lost.
    for (stream, what) in [
        ("Coordinates6", "coordinate marker(s)"),
        ("EmbeddedBoards6", "embedded board array(s)"),
        ("Embeddeds6", "embedded object(s)"),
    ] {
        let data = read(stream);
        let count = records(&data).iter().filter(|p| !p.is_empty()).count();
        r.skip_unsupported(what, if data.is_empty() { 0 } else { count.max(1) });
    }
    // Differential pairs, xSignals and length rules.
    let mut classes = signals::Classes::default();
    let named = &mut r.limits.named;
    classes.read(&mut r.board, &interner, &read("Classes6"), named);
    classes.read(&mut r.board, &interner, &read("SignalClasses"), named);
    signals::read_diff_pairs(
        &mut r.board,
        &interner,
        &read("DifferentialPairs6"),
        &classes,
        named,
    );
    signals::read_xsignals(&mut r.board, &board_props, &classes, named);
    signals::resolve_length_rules(&mut length_rules, &r.board, &classes, &interner, named);
    r.report_dropped();
    r.board.length_rules = length_rules;
    let mut places = r.places;
    places.copper = r.legacy_copper;
    places.stack = stack_regions::places(&r.board.stackup, &r.source_stack);
    places.origin = r.origin;
    design.board = Some(r.board);
    Ok((design, places))
}

/// Reads a `.PcbLib` footprint library. Each footprint becomes a board holding one component at
/// the origin.
///
/// # Errors
///
/// Fails when the bytes are not a compound file or hold no footprint library.
///
/// # Examples
///
/// ```
/// let bytes = std::fs::read("tests/samples/Simple.PcbLib")?;
/// let library = altium_tools::read_pcblib("Simple.PcbLib", &bytes)?;
/// let chip = library
///     .footprints
///     .iter()
///     .find(|b| b.components[0].footprint == "CAPC1608X09L")
///     .unwrap();
/// assert_eq!(chip.pads.len(), 2);
/// assert_eq!(chip.components[0].models.len(), 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_pcblib(file_name: &str, bytes: &[u8]) -> Result<Design, Error> {
    read_footprint_library(file_name, bytes, &ReadOptions::default())
}

/// [`read_pcblib`] with options.
pub(crate) fn read_footprint_library(
    file_name: &str,
    bytes: &[u8],
    options: &ReadOptions,
) -> Result<Design, Error> {
    let cf = crate::open_compound(bytes)?;
    read_library(file_name, &cf, None, options).map(|(design, _)| design)
}

/// Older PcbLib indexes store the display name as NUL-terminated text. Storage
/// names and newer display names are Pascal strings in the same sized blocks.
pub(crate) fn section_name(bytes: &[u8]) -> String {
    if let Some((&0, name)) = bytes.split_last()
        && bytes.first().map(|&b| usize::from(b)) != Some(name.len())
    {
        return crate::props::windows_1252(name);
    }
    Cursor::new(bytes).pascal_string()
}

/// The first display name for each storage. An incomplete pair cannot name a footprint.
pub(crate) fn section_names(data: &[u8]) -> HashMap<crate::compound_writer::NameKey, String> {
    let mut names = HashMap::new();
    let mut c = Cursor::new(data);
    for _ in 0..c.u32() {
        let name = c.block();
        let storage = c.block();
        if c.pos() > data.len() {
            break;
        }
        let name = section_name(name);
        let storage = Cursor::new(storage).pascal_string();
        if !name.is_empty() && !storage.is_empty() {
            let key = crate::compound_writer::name_key(&storage);
            names.entry(key).or_insert(name);
        }
    }
    names
}

/// The footprints of a library with their storages, by the names that [`read_pcblib`] gives them.
pub(crate) fn footprint_names(cf: &Compound<'_>) -> impl Iterator<Item = (String, String)> {
    footprint_parameters(cf, None).map(|(storage, name, _)| (storage, name))
}

/// The first Parameters record gives both the footprint name and the component properties.
fn footprint_parameters(
    cf: &Compound<'_>,
    only: Option<&str>,
) -> impl Iterator<Item = (String, String, Props)> {
    let keys = section_names(&cf.stream("/SectionKeys").unwrap_or_default());
    cf.root_storages().filter_map(move |storage| {
        let reserved = ["Library", "FileVersionInfo"];
        if only.is_some_and(|only| only != storage)
            || reserved.iter().any(|r| storage.eq_ignore_ascii_case(r))
            || !cf.has(&format!("/{storage}/Data"))
        {
            return None;
        }
        let params = cf
            .stream(&format!("/{storage}/Parameters"))
            .and_then(|d| {
                crate::props::raw_records(&d)
                    .next()
                    .map(|(_, body)| Props::parse(body))
            })
            .unwrap_or_default();
        let name = unicode_value(&params, "PATTERN")
            .filter(|name| !name.is_empty())
            .or_else(|| {
                keys.get(&crate::compound_writer::name_key(storage))
                    .cloned()
            })
            .unwrap_or_else(|| storage.to_owned());
        Some((storage.to_owned(), name, params))
    })
}

/// [`read_pcblib`], or only the footprint in the storage `only`.
pub(crate) fn read_footprints(
    file_name: &str,
    cf: &Compound<'_>,
    only: Option<&str>,
) -> Result<Design, Error> {
    footprints_and_records(file_name, cf, only).map(|(design, _)| design)
}

/// [`read_footprints`], with the index of the record in its `Data` that each of the graphics of
/// the last footprint was read from.
pub(crate) fn footprints_and_records(
    file_name: &str,
    cf: &Compound<'_>,
    only: Option<&str>,
) -> Result<(Design, Vec<usize>), Error> {
    read_library(file_name, cf, only, &ReadOptions::default())
}

/// Footprints without the library's own data are still read.
pub(crate) fn check_library(cf: &Compound<'_>) -> Result<(), Error> {
    let schematic = || {
        let header = cf.stream("/FileHeader").unwrap_or_default();
        header
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"|HEADER="))
    };
    if !cf.has("/Library/Data") && (cf.has("/Board6") || schematic() || !cf.has_item_data()) {
        return Err(Error::MissingStream("Library/Data"));
    }
    Ok(())
}

fn read_library(
    file_name: &str,
    cf: &Compound<'_>,
    only: Option<&str>,
    options: &ReadOptions,
) -> Result<(Design, Vec<usize>), Error> {
    let mut graphic_records = Vec::new();
    check_library(cf)?;
    let mut design = Design::new(SourceFormat::Altium, file_name);
    design.diagnostics.extend(cf.damage());
    let library_props = cf
        .stream("/Library/Data")
        .map(|d| pcb_records(&d).into_iter().next().unwrap_or_default())
        .unwrap_or_default();
    let mut models = HashMap::new();
    let model_list = cf.stream("/Library/Models/Data").unwrap_or_default();
    for (i, p) in pcb_records(&model_list).into_iter().enumerate() {
        let file = options.models.then(|| (cf, format!("/Library/Models/{i}")));
        models.insert(p.str("ID").to_owned(), EmbeddedModel::new(p, file));
    }
    // The library's layer stack, palette and mechanical roles, parsed once for all
    // footprints (A4-8). What it skips is reported once, after the footprints.
    let mut library_diagnostics = Vec::new();
    let mut library = PcbReader::new(&library_props, &mut library_diagnostics);
    library.origin = Point::ZERO;
    library.limits = Limits::new(options);
    add_mid_layers(&mut library.legacy_copper);
    library.via_faces = via_faces(&library.copper_faces, &library.legacy_copper);
    for (name, pattern, params) in footprint_parameters(cf, only) {
        let Some(data) = cf.stream(&format!("/{name}/Data")) else {
            continue;
        };
        let wide = cf
            .stream(&format!("/{name}/WideStrings"))
            .unwrap_or_default();
        let mut r = library.fork(&mut design.diagnostics);
        r.wide_strings = wide_strings(&wide);
        r.expansions = expansions(
            &cf.stream(&format!("/{name}/ExtendedPrimitiveInformation/Data"))
                .unwrap_or_default(),
            &signals::MaskRules::default(),
        );
        // Here these are streams of their own, which begin with the number of records.
        let counted = |stream: &str| {
            let data = cf.stream(&format!("/{name}/{stream}")).unwrap_or_default();
            data.get(4..).unwrap_or_default().to_vec()
        };
        r.via_structures =
            via_structures(&counted("ViaStructureManager"), &counted("ViaStructures"));
        // Lend the shared model table to this footprint's reader; bytes are inflated once.
        r.models = std::mem::take(&mut models);
        // The limits are for the whole library.
        r.limits = std::mem::take(&mut library.limits);
        r.board.components.push(Component {
            footprint: pattern,
            height: params.length("HEIGHT").filter(|&h| h > 0),
            properties: unicode_value(&params, "DESCRIPTION")
                .filter(|d| !d.is_empty())
                .into_iter()
                .flat_map(|d| {
                    [
                        ("Description".to_owned(), d.clone()),
                        ("description".to_owned(), d),
                    ]
                })
                .collect(),
            exclude_from_bom: component_kind(&params).is_some_and(is_without_bom),
            ..Component::default()
        });
        r.component_visibility
            .push(ComponentVisibility::from_props(&params));
        let mut c = Cursor::new(&data);
        let header = c.block();
        let skip = header.len() + 4;
        // Library footprints store region and body vertices as plain coordinate pairs.
        r.read_primitives(&data[skip.min(data.len())..], Some(0), false);
        r.resolve_texts(file_name, None);
        r.resolve_barcodes(file_name, None);
        r.jumpers();
        r.finish_through_bodies();
        r.net_ties();
        let layers = inner_layers(&r.board).saturating_add(2);
        r.board.copper_layer_count = r.board.copper_layer_count.max(layers);
        // Once for the whole library.
        library.square_holes += std::mem::take(&mut r.square_holes);
        library.limits = std::mem::take(&mut r.limits);
        r.report_dropped();
        models = std::mem::take(&mut r.models);
        graphic_records = std::mem::take(&mut r.graphic_records);
        design.footprints.push(r.board);
    }
    library.report_dropped();
    design.diagnostics.append(&mut library_diagnostics);
    Ok((design, graphic_records))
}

/// Inflates the zlib stream of a layer stack document. One past the limit is refused.
pub(crate) fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, MAX_STACK_DOCUMENT).ok()
}

/// Reads a PcbDoc `WideStrings6` stream: entries of `u32` index, `u32` byte length and that many
/// bytes of UTF-16LE text ending in a NUL. An empty string has a length of 2 but no bytes at all.
/// Reading stops at the first entry that does not fit.
fn wide_string_table(data: &[u8]) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    let mut c = Cursor::new(data);
    while c.remaining() >= 8 {
        let index = c.u32();
        let len = c.u32() as usize;
        if len <= 2 {
            out.insert(index, String::new());
            continue;
        }
        if len > c.remaining() {
            break;
        }
        out.insert(index, utf16_z(c.bytes(len)));
    }
    out
}

/// Reads a PcbLib footprint's `WideStrings` stream:
/// `|ENCODEDTEXT<n>=<utf-16 code units, comma separated>|`.
fn wide_strings(data: &[u8]) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for p in records(data) {
        for (k, v) in p.iter() {
            let Some(idx) = k
                .strip_prefix("ENCODEDTEXT")
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(text) = unicode_codes(v) {
                out.insert(idx, text);
            }
        }
    }
    out
}

/// The head shared by every binary primitive record: layer byte, two flag bytes, net, polygon
/// and component indices (9 bytes).
struct Head {
    layer: u8,
    flags1: u8,
    flags2: u8,
    net: Option<NetId>,
    polygon: u16,
    component: Option<ComponentId>,
}

impl Head {
    /// Whether the record is neither locked nor part of a polygon or a component.
    fn free(&self) -> bool {
        self.flags1 & 4 != 0 && self.polygon == 0xFFFF && self.component.is_none()
    }

    /// Altium marks keep-out primitives with `flags2 == 2`. Anything drawn on the Keep-Out
    /// layer is a keep-out as well: that layer means "keep everything out of every copper
    /// layer" (AP5-6).
    fn keepout(&self) -> bool {
        self.flags2 == 2 || self.layer == legacy::KEEP_OUT
    }

    /// Whether a pad is a fabrication test point on top or at the bottom.
    fn test_point(&self) -> bool {
        self.flags1 & 0x80 != 0 || self.flags2 & 1 != 0
    }
}

/// Where a primitive goes once its layer is resolved.
enum Placement {
    /// One model layer.
    One(Layer),
    /// Altium's Multi-Layer: every copper layer.
    AllCopper,
}

/// An entry of the `Models` table. Its stream is read and inflated on first use, so that one footprint of a library
/// does not cost the models of the others, and every body that uses the model shares the same bytes.
struct EmbeddedModel<'f> {
    props: Props,
    /// Where the zlib stream is, until it is first read.
    file: Option<(&'f Compound<'f>, String)>,
    data: Option<Arc<[u8]>>,
    /// Computed at most once, even when many bodies use the same large STEP.
    checksum: Option<u32>,
}

impl<'f> EmbeddedModel<'f> {
    fn new(props: Props, file: Option<(&'f Compound<'f>, String)>) -> Self {
        Self {
            props,
            file,
            data: None,
            checksum: None,
        }
    }

    /// A missing or zero checksum can mean the producer did not supply one.
    fn checksum_mismatch(&mut self, body: &Props) -> bool {
        let Some(data) = self.data.as_deref() else {
            return false;
        };
        if !data.starts_with(b"ISO-10303-21;") {
            return false;
        }
        let actual = *self.checksum.get_or_insert_with(|| model_checksum(data));
        [self.props.int("CHECKSUM"), body.int("MODEL.CHECKSUM")]
            .into_iter()
            .flatten()
            .any(|v| v != 0 && v != i64::from(actual) && v != i64::from(actual as i32))
    }

    /// The model's file name and its inflated bytes, if they inflate within the limits.
    fn get(&mut self, quota: &mut Quota) -> (String, Option<Arc<[u8]>>) {
        if let Some((cf, path)) = self.file.take()
            && let Some(z) = cf.stream(&path)
        {
            self.data = inflate_model(&z, quota).map(Arc::from);
        }
        (self.props.str("NAME").to_owned(), self.data.clone())
    }
}

/// Inflates one model within the limit of a model and what is `left` of the file's total. A
/// stream that fails counts with what it inflated to, since that took the work.
fn inflate_model(z: &[u8], quota: &mut Quota) -> Option<Vec<u8>> {
    use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_zlib_with_limit};
    let limit = MAX_INFLATED.min(quota.left);
    match decompress_to_vec_zlib_with_limit(z, limit) {
        Ok(data) => {
            quota.left = quota.left.saturating_sub(data.len());
            Some(data)
        }
        Err(e) => {
            quota.left = quota.left.saturating_sub(e.output.len());
            quota.refused += usize::from(e.status == TINFLStatus::HasMoreOutput);
            None
        }
    }
}

/// Solder mask and paste expansions stored for one primitive.
#[derive(Debug, Clone, Copy, Default)]
struct Expansion {
    mask: Option<Coord>,
    paste: Option<Coord>,
}

/// Reads `ExtendedPrimitiveInformation`: property records naming a primitive by type and index
/// in its stream, with `TYPE=Mask` and the solder and paste expansion modes. A stored
/// `_MANUAL` value, including zero, takes precedence over a board-rule fallback.
fn expansions(data: &[u8], rules: &signals::MaskRules) -> HashMap<(u8, usize), Expansion> {
    let mut out: HashMap<(u8, usize), Expansion> = HashMap::new();
    for p in records(data) {
        if !p.str("TYPE").trim().eq_ignore_ascii_case("Mask") {
            continue;
        }
        let record = match p
            .str("PRIMITIVEOBJECTID")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "arc" => kind::ARC,
            "track" => kind::TRACK,
            "fill" => kind::FILL,
            "region" => kind::REGION,
            _ => continue,
        };
        let Some(index) = p
            .int("PRIMITIVEINDEX")
            .and_then(|i| usize::try_from(i).ok())
        else {
            continue;
        };
        let fallback = rules.for_kind(record);
        let value = |mode: &str, manual: &str, default: Option<Coord>| {
            let mode = p.str(mode).trim();
            if mode.eq_ignore_ascii_case("Rule") && !p.has(manual) {
                Some(default.unwrap_or(0))
            } else if mode.eq_ignore_ascii_case("Manual") || mode.eq_ignore_ascii_case("Rule") {
                Some(p.length(manual).unwrap_or(0))
            } else {
                None
            }
        };
        let e = out.entry((record, index)).or_default();
        if let Some(m) = value(
            "SOLDERMASKEXPANSIONMODE",
            "SOLDERMASKEXPANSION_MANUAL",
            fallback.mask,
        ) {
            e.mask = Some(m);
        }
        if let Some(m) = value(
            "PASTEMASKEXPANSIONMODE",
            "PASTEMASKEXPANSION_MANUAL",
            fallback.paste,
        ) {
            e.paste = Some(m);
        }
    }
    out
}

/// The kinds of work that a record of `ViaStructureManager` can list.
const VIA_FEATURES: usize = 5;

/// Reads what closes the vias: `ViaStructures` names a via by the index of its record and a
/// record of `ViaStructureManager`, whose `STRUCTURETYPE` is the place of its type in the list of
/// IPC-4761, from 1. The features of that record (`TYPE<n>` 0 tenting, 1 covering, 2 plugging,
/// 3 filling, 4 capping) have a side (`SIDE<n>` 0 top, 1 bottom, 2 both) that decides which side
/// a one-sided type means; those the type does not have say nothing.
fn via_kinds(manager: &[u8]) -> Vec<Option<(Ipc4761, Side)>> {
    records(manager)
        .iter()
        .map(|p| {
            let kind = p.int("STRUCTURETYPE")?.checked_sub(1)?;
            let kind = *Ipc4761::ALL.get(usize::try_from(kind).ok()?)?;
            let feature = match kind {
                Ipc4761::IIIa => 2,
                Ipc4761::IIa | Ipc4761::IVa | Ipc4761::VIa => 1,
                // Only the one-sided types above close something on the side they name.
                Ipc4761::Ia
                | Ipc4761::Ib
                | Ipc4761::IIb
                | Ipc4761::IIIb
                | Ipc4761::IVb
                | Ipc4761::V
                | Ipc4761::VIb
                | Ipc4761::VII => return Some((kind, Side::Top)),
            };
            let row = (0..VIA_FEATURES).find(|n| p.int(&format!("TYPE{n}")) == Some(feature));
            let side = row.and_then(|n| p.int(&format!("SIDE{n}")));
            let bottom = side == Some(1);
            Some((kind, if bottom { Side::Bottom } else { Side::Top }))
        })
        .collect()
}

/// What the records of `ViaStructureManager` do to a via, each in its place.
#[cfg(feature = "edit")]
pub(crate) fn via_protections(manager: &[u8]) -> Vec<Option<ViaProtection>> {
    let kinds = via_kinds(manager).into_iter();
    let what = |(kind, side)| ViaProtection::from_ipc4761(kind, side);
    kinds.map(|kind| kind.map(what)).collect()
}

/// The type of each via that `links` names, by the index of its record.
fn via_structures(manager: &[u8], links: &[u8]) -> HashMap<usize, (Ipc4761, Side)> {
    let kinds = via_kinds(manager);
    let index = |p: &Props, key: &str| usize::try_from(p.int(key)?).ok();
    records(links)
        .iter()
        .filter_map(|p| {
            let kind = *kinds.get(index(p, "VIASTRUCTUREINDEX")?)?;
            Some((index(p, "PRIMITIVEINDEX")?, kind?))
        })
        .collect()
}

/// The layers a keep-out restricts: its own, or [`Layer::KeepOut`] (every copper layer) for
/// Multi-Layer.
fn keepout_layer(placement: &Placement) -> Layer {
    match placement {
        Placement::One(layer) => *layer,
        Placement::AllCopper => Layer::KeepOut,
    }
}

/// A filled polygon shrunk by `distance` (> 0): the outline inset with the model's polygon
/// helper (arcs flattened within the default tolerance), the holes grown by the same amount.
/// `None` when the outline collapses.
fn inset_shape(shape: &Shape, distance: Coord) -> Option<Shape> {
    let Shape::Polygon(polygon) = shape else {
        return None;
    };
    let tolerance = ecad_model::outline::DEFAULT_TOLERANCE as f64;
    let outline = polygon.outline.inset(distance, tolerance)?;
    let holes = polygon
        .holes
        .iter()
        .filter_map(|hole| hole.inset(-distance, tolerance))
        .collect();
    Some(Shape::Polygon(Polygon { outline, holes }))
}

/// The area a round pen `width` wide covers along a line, arc or circle. `None` without a width,
/// and where the pen covers the centre of an arc, so that the inner edge is no arc.
fn stroke_outline(shape: &Shape, width: Coord) -> Option<Polygon> {
    let half = width / 2;
    if half <= 0 {
        return None;
    }
    let cap = |center: Point, to: Point| PathSegment::Arc {
        center,
        to,
        sweep: 180.0,
    };
    match *shape {
        Shape::Line { start, end } => {
            let (dx, dy) = ((end.x - start.x) as f64, (end.y - start.y) as f64);
            let length = dx.hypot(dy);
            if length == 0.0 {
                return Some(Polygon::simple(Contour::circle(start, half)));
            }
            let side = Point::from_f64(-dy / length * half as f64, dx / length * half as f64);
            let first = start - side;
            Some(Polygon::simple(Contour {
                start: first,
                segments: vec![
                    PathSegment::Line { to: end - side },
                    cap(end, end + side),
                    PathSegment::Line { to: start + side },
                    cap(start, first),
                ],
            }))
        }
        Shape::Circle { center, radius } if radius > 0 => Some(Polygon {
            outline: Contour::circle(center, radius.saturating_add(half)),
            holes: (radius > half)
                .then(|| Contour::circle(center, radius - half))
                .into_iter()
                .collect(),
        }),
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } if radius > half => {
            let at = |radius: Coord, degrees: f64| {
                let (sin, cos) = degrees.to_radians().sin_cos();
                let r = radius as f64;
                Point::from_f64(center.x as f64 + r * cos, center.y as f64 + r * sin)
            };
            let end_angle = start_angle + sweep;
            let (outer, inner) = (radius.saturating_add(half), radius - half);
            let first = at(outer, start_angle);
            Some(Polygon::simple(Contour {
                start: first,
                segments: vec![
                    PathSegment::Arc {
                        center,
                        to: at(outer, end_angle),
                        sweep,
                    },
                    cap(at(radius, end_angle), at(inner, end_angle)),
                    PathSegment::Arc {
                        center,
                        to: at(inner, start_angle),
                        sweep: -sweep,
                    },
                    cap(at(radius, start_angle), first),
                ],
            }))
        }
        _ => None,
    }
}

/// The number `k` of a `MECHANICALk` layer name, any case.
fn mechanical_number(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    upper.strip_prefix("MECHANICAL")?.parse().ok()
}

/// Use the leaf of the source sheet path, falling back to the component ID.
fn component_uid(p: &Props) -> Option<String> {
    p.get("SOURCEUNIQUEID")
        .and_then(|s| s.rsplit(['\\', '/']).find(|seg| !seg.trim().is_empty()))
        .or_else(|| p.get("UNIQUEID").filter(|s| !s.trim().is_empty()))
        .map(|s| s.trim().to_owned())
}

/// A text value, preferring its `UNICODE__<KEY>` twin (comma-separated code points) over the
/// Windows-1252 copy.
pub(crate) fn unicode_value(p: &Props, key: &str) -> Option<String> {
    p.get(&format!("UNICODE__{key}"))
        .and_then(unicode_codes)
        .or_else(|| p.get(key).map(str::to_owned))
}

/// Splits a stream into property records whose `UNICODE__<KEY>` twins have replaced the
/// Windows-1252 value of `<KEY>`. There every letter outside the code page is a `?`, so names
/// that differ only in such letters would look the same.
pub(crate) fn pcb_records(data: &[u8]) -> Vec<Props> {
    let mut out = records(data);
    out.iter_mut().for_each(prefer_unicode);
    out
}

/// Replaces each value by its `UNICODE__<KEY>` twin, where there is one that decodes.
pub(crate) fn prefer_unicode(p: &mut Props) {
    let twins: Vec<_> = p
        .iter()
        .filter_map(|(key, codes)| {
            let key = key.strip_prefix("UNICODE__")?;
            Some((key.to_owned(), unicode_codes(codes)?))
        })
        .collect();
    for (key, text) in twins {
        p.set(&key, &text);
    }
}

fn unicode_codes(v: &str) -> Option<String> {
    // Windows writers can emit a supplementary character as two
    // UTF-16 code units. Also accept a single Unicode scalar value.
    let mut values = v
        .trim_end_matches(',')
        .split(',')
        .map(|c| c.trim().parse::<u32>().ok());
    let mut text = String::new();
    while let Some(value) = values.next() {
        let value = value?;
        if value == 0 {
            break;
        }
        if (0xD800..=0xDBFF).contains(&value) {
            let low = values.next()??;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return None;
            }
            text.push(char::from_u32(
                0x1_0000 + ((value - 0xD800) << 10) + low - 0xDC00,
            )?);
        } else {
            text.push(char::from_u32(value)?);
        }
    }
    Some(text)
}

/// The shape of a pad face by its code, with the alternate shape and the corner radius in percent of the
/// `SizeAndShape` block.
fn pad_shape(code: u8, alternate: u8, percent: u8, size: Size) -> PadShape {
    match (code, alternate) {
        // A rounded face can have either a round or a rectangular legacy fallback.
        (1 | 2, 9) if percent >= 100 => PadShape::Oval,
        (1 | 2, 9) => {
            let half = size.width.min(size.height) as f64 / 2.0;
            PadShape::RoundRect {
                corner_radius: (f64::from(percent) / 100.0 * half).round() as Coord,
            }
        }
        (2, _) => PadShape::Rect,
        (3, _) => PadShape::Octagon,
        _ if size.width == size.height => PadShape::Circle,
        _ => PadShape::Oval,
    }
}

/// The pin package (pad-to-die) length and delay of a pad: Altium 20+ pad records of 202 bytes
/// or more store the length at byte 158 (internal units) and the delay at byte 194 (seconds,
/// `f64`), as KiCad's importer reads them. `None` when both are zero or absent.
fn pin_package(block: &[u8]) -> Option<ecad_model::board::PinLength> {
    if block.len() < 202 {
        return None;
    }
    let mut c = Cursor::new(block);
    c.seek(158);
    let length = units(i64::from(c.i32()));
    c.seek(194);
    let ps = c.f64() * 1e12;
    let delay_ps = (ps.is_finite() && ps != 0.0).then_some(ps);
    (length != 0 || delay_ps.is_some()).then(|| ecad_model::board::PinLength {
        length,
        delay_ps,
        source: ecad_model::board::ValueSource::File,
        note: String::new(),
    })
}

/// What a polygon record says of its own fill. Its clearance and the way it joins pads are rules of the board in
/// Altium, which its record does not have.
fn pour_settings(p: &Props) -> Option<ZoneSettings> {
    // The square of Altium's unit of 2.54 nm.
    const NM2_PER_UNIT2: f64 = 2.54 * 2.54;
    if !p.str("POLYGONTYPE").eq_ignore_ascii_case("Polygon") {
        return None;
    }
    // Only a solid pour is cleaned of small islands and of necks.
    let solid = p.str("HATCHSTYLE").eq_ignore_ascii_case("Solid");
    let islands = if p.bool("REMOVEDEAD") {
        Some(Islands::Remove)
    } else if solid && p.bool("REMOVEISLANDSBYAREA") {
        let area = p.float("AREATHRESHOLD").filter(|v| *v >= 0.0);
        area.map(|v| Islands::RemoveBelow {
            area: (v * NM2_PER_UNIT2).round() as i64,
        })
    } else {
        p.has("REMOVEDEAD").then_some(Islands::Keep)
    };
    let necks = solid && p.bool("REMOVENECKS");
    let settings = ZoneSettings {
        min_width: necks
            .then(|| p.length("NECKWIDTHTHRESHOLD"))
            .flatten()
            .filter(|v| *v >= 0),
        islands,
        ..ZoneSettings::default()
    };
    (settings != ZoneSettings::default()).then_some(settings)
}

struct PolygonInfo {
    layer: Option<Layer>,
    zone: usize,
    pour_index: i32,
}

/// A visible barcode text (font type 2) that waits for its special strings.
struct Barcode {
    /// One text per layer: `.Layer_Name` differs between them.
    texts: Vec<BoardText>,
    /// Width and height of the record's rectangle.
    size: (Coord, Coord),
    /// The rectangle's margin at the sides, and above and below.
    margin: (Coord, Coord),
    /// Code 128 instead of Code 39.
    code128: bool,
    /// The rectangle is filled and the bars are left open.
    inverted: bool,
}

/// The kinds of a component that is a net tie, with and without a line in the bill of materials.
pub(crate) const NET_TIE: i64 = 3;
pub(crate) const NET_TIE_WITHOUT_BOM: i64 = 4;

/// The kind of a standard component without a line in the bill of materials, which versions before kinds 3 to 5 do
/// not know.
pub(crate) const WITHOUT_BOM: i64 = 5;

/// Whether the bill of materials leaves out a component of this kind: graphical, a net tie or a standard one without it.
pub(crate) const fn is_without_bom(kind: i64) -> bool {
    matches!(kind, 2 | NET_TIE_WITHOUT_BOM | WITHOUT_BOM)
}

/// The kind of a component. Newer versions keep kinds that older ones do not know under keys of their own.
pub(crate) fn component_kind(p: &Props) -> Option<i64> {
    p.int("COMPONENTKINDVERSION3")
        .or_else(|| p.int("COMPONENTKINDVERSION2"))
        .or_else(|| p.int("COMPONENTKIND"))
}

/// The number of the lowest inner copper layer that pads or drawings of a footprint are on, 0 without one.
pub(crate) fn inner_layers(board: &Board) -> u8 {
    let pads = board.pads.iter().filter_map(|p| p.copper).map(|c| c.from);
    let layers = pads
        .chain(board.graphics.iter().map(|g| g.layer))
        .chain(board.tracks.iter().map(|t| t.layer))
        .chain(board.zones.iter().map(|z| z.layer))
        .chain(board.texts.iter().map(|t| t.layer));
    let inner = layers.filter_map(|layer| match layer {
        Layer::Copper(n @ 1..=MID_LAYERS) => Some(n),
        _ => None,
    });
    inner.max().unwrap_or(0)
}

/// Mid-Layer 1 to 30.
pub(crate) const MID_LAYERS: u8 = 30;

/// Adds the mid layers that the stack of a library does not list: a footprint can draw on each of them, for the
/// boards that have it.
fn add_mid_layers(copper: &mut HashMap<u8, Layer>) {
    for n in 1..=MID_LAYERS {
        let taken = copper.values().any(|&layer| layer == Layer::Copper(n));
        if !taken {
            copper.entry(legacy::TOP + n).or_insert(Layer::Copper(n));
        }
    }
}

/// `faces` and the mid layers that are only in `copper`, each with its index in a stack of lands.
fn via_faces(faces: &[Face], copper: &HashMap<u8, Layer>) -> Vec<Face> {
    let mids = (legacy::TOP + 1..legacy::BOTTOM).filter_map(|byte| {
        let layer = *copper.get(&byte)?;
        let is_new = faces.iter().all(|&(known, _)| known != layer);
        is_new.then_some((layer, Some(usize::from(byte - legacy::TOP))))
    });
    faces.iter().copied().chain(mids).collect()
}

/// The layer bytes of the inner copper layers in a library with the setup record `p`, from the first on. An internal
/// plane has none, since what is drawn there is no copper.
pub(crate) fn library_mid_layers(p: &Props) -> [Option<u8>; MID_LAYERS as usize] {
    let mut unused = Vec::new();
    let mut copper = PcbReader::new(p, &mut unused).legacy_copper;
    add_mid_layers(&mut copper);
    let mut out = [None; MID_LAYERS as usize];
    for (byte, layer) in copper {
        if let Layer::Copper(n @ 1..=MID_LAYERS) = layer
            && (legacy::TOP + 1..legacy::BOTTOM).contains(&byte)
        {
            out[usize::from(n) - 1] = Some(byte);
        }
    }
    out
}

/// A copper layer with its index in a stack of lands, when it is a signal mid layer.
type Face = (Layer, Option<usize>);

/// What is needed of a component after reading `Components6`.
struct ComponentVisibility {
    designator: bool,
    comment: bool,
    net_tie: bool,
}

impl ComponentVisibility {
    fn from_props(p: &Props) -> Self {
        Self {
            designator: !p.has("NAMEON") || p.bool("NAMEON"),
            comment: p.bool("COMMENTON"),
            net_tie: component_kind(p).is_some_and(|k| [NET_TIE, NET_TIE_WITHOUT_BOM].contains(&k)),
        }
    }
}

/// Physical stack and layer-cache rows can have gaps. Walk the actual
/// indices in numeric order without probing up to an arbitrary upper bound.
pub(crate) fn layer_rows(props: &Props, family: &str, suffix: &str) -> Vec<(usize, i64)> {
    let mut rows: Vec<_> = props
        .iter()
        .filter_map(|(key, _)| {
            let index = key.strip_prefix(family)?.strip_suffix(suffix)?;
            if index.len() > 1 && index.starts_with('0')
                || !index.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            Some((index.parse().ok()?, props.int(key)?))
        })
        .collect();
    rows.sort_unstable_by_key(|&(i, _)| i);
    rows
}

struct PcbReader<'d, 'f> {
    board: Board,
    places: Places,
    origin: Point,
    source_stack: Vec<stack_regions::Row>,
    default_mask: Option<Coord>,
    default_paste: Option<Coord>,
    /// Whether the board's via solder mask rule measures the expansion from the hole edge.
    via_mask_from_hole: bool,
    legacy_copper: HashMap<u8, Layer>,
    /// Copper in physical order with each signal mid layer's Altium pad-stack index.
    copper_faces: Vec<Face>,
    /// The faces that a via can have a land of its own on. In a library these are also mid layers that its stack lacks.
    via_faces: Vec<Face>,
    mech: HashMap<u8, Layer>,
    wide_strings: HashMap<u32, String>,
    models: HashMap<String, EmbeddedModel<'f>>,
    component_visibility: Vec<ComponentVisibility>,
    polygons: Vec<PolygonInfo>,
    /// Barcode texts, drawn once their special strings are known.
    barcodes: Vec<Barcode>,
    /// Model net of each `Nets6` record (`None` for a net without a name).
    net_map: Vec<Option<NetId>>,
    /// Nets whose jumper wires Altium does not show.
    hidden_jumpers: HashSet<NetId>,
    /// The pads of the jumpers, by part and jumper number.
    jumper_pads: BTreeMap<(ComponentId, i16), Vec<usize>>,
    /// Manual or rule mask and paste expansions of tracks, arcs, fills and regions from
    /// `ExtendedPrimitiveInformation`, by (record type, index of the record in its stream).
    expansions: HashMap<(u8, usize), Expansion>,
    /// IPC-4761 types of the vias, by the index of their record in its stream, which in a
    /// footprint's `Data` counts the records of every type.
    via_structures: HashMap<usize, (Ipc4761, Side)>,
    /// Paste and mask openings with a shape of their own, by the index of their pad.
    custom_masks: HashMap<usize, Vec<custom_masks::Opening>>,
    /// Ids of the pads, by the index of their record.
    pad_ids: HashMap<usize, String>,
    /// Index of the record being read among those of its type in its stream.
    primitive_index: usize,
    /// Index of the record being read among all of its stream.
    record_index: usize,
    /// The record that each of the board's graphics was read from, by that index. Those that are
    /// made after all records are read have none.
    graphic_records: Vec<usize>,
    /// Mask or paste openings that a negative expansion shrinks to nothing.
    collapsed_openings: usize,
    /// Pad openings of a shape that is not known, which are read as those of the copper.
    unknown_openings: usize,
    /// Keep-out primitives that restrict nothing.
    empty_keepouts: usize,
    /// Sphere bodies stored as the cylinder around them (the model has no sphere).
    sphere_bodies: usize,
    /// Cylinder bodies whose axis is not upright; the model's extrusion always is.
    tilted_cylinders: usize,
    /// Pads with a square hole, which is read as a round one.
    square_holes: usize,
    /// Recoverable footprint content that Altium may display differently.
    pad_layer_conflicts: usize,
    step_conflicts: usize,
    /// Models projected on the side opposite their component, whose height still lacks the
    /// board thickness: (component, model index).
    through_bodies: Vec<(ComponentId, usize)>,
    /// Primitives skipped because their layer has no model layer: kind → (count, layer ids).
    dropped: BTreeMap<&'static str, (usize, BTreeSet<u32>)>,
    /// Input with geometry the reader does not model: description → count.
    unsupported: BTreeMap<&'static str, usize>,
    /// Totals that keep small files from asking for huge output.
    limits: Limits,
    diagnostics: &'d mut Vec<Diagnostic>,
}

impl<'d, 'f> PcbReader<'d, 'f> {
    fn new(p: &Props, diagnostics: &'d mut Vec<Diagnostic>) -> Self {
        let origin = Point::new(
            p.length("ORIGINX").unwrap_or(0),
            p.length("ORIGINY").unwrap_or(0),
        );
        let default_mask = [
            "SOLDERMASKEXPANSION",
            "SOLDERMASKEXPANSION_DEFAULT",
            "MASKEXPANSION",
        ]
        .iter()
        .find_map(|key| p.length(key));
        let default_paste = [
            "PASTEMASKEXPANSION",
            "PASTEMASKEXPANSION_DEFAULT",
            "PASTEEXPANSION",
        ]
        .iter()
        .find_map(|key| p.length(key));
        let mut r = Self::blank(origin, default_mask, default_paste, diagnostics);
        r.read_stack(p);
        r.read_layer_pairs(p);
        r.copper_faces = r
            .board
            .copper_layers()
            .into_iter()
            .map(|layer| (layer, r.mid_layer_index(layer)))
            .collect();
        r.via_faces.clone_from(&r.copper_faces);
        appearance::apply(&mut r.board, p);
        if let (None, [Some(top), Some(bottom)]) = (&r.board.finish, &r.board.finish_layers)
            && top.name == bottom.name
            && !top.name.is_empty()
        {
            r.board.finish = Some(top.name.clone());
        }
        r
    }

    /// A reader for another document that shares this one's layer stack, palette and
    /// mechanical layer roles, without parsing them again: one per library footprint (A4-8).
    /// Counts of skipped input are not copied; they stay with `self`. The source stack rows
    /// (only `BoardRegions` of a PcbDoc use them) are not copied either.
    fn fork<'e>(&self, diagnostics: &'e mut Vec<Diagnostic>) -> PcbReader<'e, 'f> {
        let mut r = PcbReader::blank(
            self.origin,
            self.default_mask,
            self.default_paste,
            diagnostics,
        );
        r.board = self.board.clone();
        r.via_mask_from_hole = self.via_mask_from_hole;
        r.legacy_copper = self.legacy_copper.clone();
        r.copper_faces = self.copper_faces.clone();
        r.via_faces = self.via_faces.clone();
        r.mech = self.mech.clone();
        r
    }

    /// A reader with an empty board and nothing read yet.
    fn blank(
        origin: Point,
        default_mask: Option<Coord>,
        default_paste: Option<Coord>,
        diagnostics: &'d mut Vec<Diagnostic>,
    ) -> Self {
        Self {
            board: Board {
                thickness: DEFAULT_BOARD_THICKNESS,
                copper_layer_count: 2,
                ..Board::default()
            },
            places: Places::default(),
            origin,
            source_stack: Vec::new(),
            default_mask,
            default_paste,
            via_mask_from_hole: false,
            legacy_copper: HashMap::new(),
            copper_faces: Vec::new(),
            via_faces: Vec::new(),
            mech: HashMap::new(),
            wide_strings: HashMap::new(),
            models: HashMap::new(),
            component_visibility: Vec::new(),
            polygons: Vec::new(),
            barcodes: Vec::new(),
            dropped: BTreeMap::new(),
            unsupported: BTreeMap::new(),
            limits: Limits::default(),
            through_bodies: Vec::new(),
            expansions: HashMap::new(),
            via_structures: HashMap::new(),
            custom_masks: HashMap::new(),
            pad_ids: HashMap::new(),
            net_map: Vec::new(),
            hidden_jumpers: HashSet::new(),
            jumper_pads: BTreeMap::new(),
            primitive_index: 0,
            record_index: 0,
            graphic_records: Vec::new(),
            collapsed_openings: 0,
            unknown_openings: 0,
            empty_keepouts: 0,
            sphere_bodies: 0,
            tilted_cylinders: 0,
            square_holes: 0,
            pad_layer_conflicts: 0,
            step_conflicts: 0,
            diagnostics,
        }
    }

    /// Reads which mechanical layers are for the two sides of a part.
    fn read_layer_pairs(&mut self, p: &Props) {
        let side = |i: usize, end: &str| {
            let name = p.get(&format!("MECHPAIR{i}{end}"))?;
            name.trim().strip_prefix("MECHANICAL")?.parse::<u8>().ok()
        };
        let pairs = (0..usize::from(u8::MAX)).map_while(|i| Some([side(i, "L1")?, side(i, "L2")?]));
        for pair in pairs {
            let pair = pair.map(|n| self.mech.get(&n).copied().unwrap_or(Layer::Mechanical(n)));
            let mut known = self.board.layer_pairs.iter().flatten();
            let own = |layer: &Layer| matches!(layer, Layer::Mechanical(_));
            if pair[0] != pair[1] && pair.iter().any(own) && !known.any(|l| pair.contains(l)) {
                self.board.layer_pairs.push(pair);
            }
        }
    }

    /// Builds the copper order, stack-up and mechanical layer roles from `Board6`.
    fn read_stack(&mut self, p: &Props) {
        // Preserve the layer group separately from the editable display name.
        let mut copper = Vec::new();
        let palette = palette::Palette::new(p);
        let mut stack: Vec<(StackMaterial, Option<u8>, String, Coord)> = Vec::new();
        let mut coating_colors = HashMap::new();
        let mut indices = Vec::new();
        // AD 19+ stores the physical stack under `V9_STACK_LAYER<i>_`; older documents keep the
        // same ids under `LAYER_V8_<i>` (no underscore after the index).
        let rows = layer_rows(p, "V9_STACK_LAYER", "_LAYERID");
        let (family, separator, rows) = if rows.is_empty() {
            ("LAYER_V8_", "", layer_rows(p, "LAYER_V8_", "LAYERID"))
        } else {
            ("V9_STACK_LAYER", "_", rows)
        };
        let mut k = Keys::default();
        for (i, id) in rows {
            k.at(family, i, separator);
            let name = p.str(k.key("NAME")).to_owned();
            let (group, index) = ((id >> 16) & 0xFF, id & 0xFFFF);
            let substance = p.str(k.key("DIELMATERIAL"));
            match group {
                0 | 1 => {
                    // Narrowing the native ID first can turn e.g. 257
                    // into another Top, redirecting all top-side tracks.
                    let native = match (group, index) {
                        (0, 1..=32) => index as u8,
                        (0, 0xFFFF) => legacy::BOTTOM,
                        (1, 1..=16) => legacy::PLANE1 + index as u8 - 1,
                        _ => {
                            self.skip_unsupported("copper layer(s) with invalid IDs", 1);
                            continue;
                        }
                    };
                    if copper.iter().any(|&(other, _)| native == other) {
                        self.skip_unsupported("duplicate copper layer(s)", 1);
                        continue;
                    }
                    let t = p.length(k.key("COPTHICK")).unwrap_or(0);
                    copper.push((native, group == 1));
                    stack.push((StackMaterial::Copper, Some(native), name, t));
                }
                3 => {
                    let t = p.length(k.key("DIELHEIGHT")).unwrap_or(0);
                    let (material, layer) = match index {
                        8 => (StackMaterial::SolderPaste, legacy::TOP_PASTE),
                        9 => (StackMaterial::SolderPaste, legacy::BOTTOM_PASTE),
                        0xA => (StackMaterial::SolderMask, legacy::TOP_SOLDER),
                        0xB => (StackMaterial::SolderMask, legacy::BOTTOM_SOLDER),
                        6 => (StackMaterial::Silkscreen, legacy::TOP_OVERLAY),
                        7 => (StackMaterial::Silkscreen, legacy::BOTTOM_OVERLAY),
                        _ => continue,
                    };
                    if let Some(color) = appearance::material_color(p, k.key("")) {
                        coating_colors.insert(layer, color);
                    }
                    let material = if material == StackMaterial::SolderMask
                        && [name.as_str(), substance]
                            .iter()
                            .any(|s| s.to_ascii_lowercase().contains("coverlay"))
                    {
                        StackMaterial::Coverlay
                    } else {
                        material
                    };
                    stack.push((material, Some(layer), name, t));
                }
                4 => {
                    let t = p.length(k.key("DIELHEIGHT")).unwrap_or(0);
                    let mut flag = |a: &str, b: &str| p.bool(k.key(a)) || p.bool(k.key(b));
                    let material = if flag("ISADHESIVE", "IS_ADHESIVE") {
                        StackMaterial::Adhesive
                    } else if flag("ISSTIFFENER", "IS_STIFFENER") {
                        StackMaterial::Stiffener
                    } else {
                        StackMaterial::Dielectric
                    };
                    stack.push((material, None, name, t));
                }
                _ => continue,
            }
            indices.push((i, id, substance.to_owned()));
        }
        if copper.len() < 2 {
            Self::legacy_chain(p, &mut copper, &mut stack, &mut indices);
        }
        if copper.len() >= 2 {
            let n = copper.len();
            self.board.copper_layer_count = n.min(254) as u8;
            for (i, (legacy, plane)) in copper.iter().enumerate() {
                let layer = if i == 0 {
                    Layer::TOP_COPPER
                } else if i == n - 1 {
                    Layer::BOTTOM_COPPER
                } else {
                    Layer::Copper(i as u8)
                };
                self.legacy_copper.insert(*legacy, layer);
                if *plane && layer.side().is_none() {
                    self.board.negative_planes.push(layer);
                }
            }
        } else {
            self.legacy_copper.insert(legacy::TOP, Layer::TOP_COPPER);
            self.legacy_copper
                .insert(legacy::BOTTOM, Layer::BOTTOM_COPPER);
        }
        let document = p.get(stack_document::KEY);
        let document = document.and_then(stack_document::Document::unpack);
        let mut copper_ids = Vec::new();
        let mut total = 0;
        for ((material, legacy, name, t), (index, id, substance)) in stack.into_iter().zip(indices)
        {
            // `Board.thickness` is the whole finished stack as KiCad counts it: copper,
            // dielectric, adhesive, stiffener and the solder masks (S3-13).
            if material.structural() || material == StackMaterial::SolderMask {
                total += t;
            }
            let layer = legacy.and_then(|l| self.layer(l));
            let context = if id < 0 {
                format!("LAYER{index}")
            } else {
                format!("{family}{index}{separator}")
            };
            // Keep the display list in physical order. Use the source ID for
            // the colour even when a plane and a signal layer trade places.
            if let (Some(layer), Some(native)) = (layer, legacy) {
                self.board.layers.push(LayerInfo {
                    color: palette.layer(native, (id >= 0).then_some((&*context, id))),
                    ..LayerInfo::new(layer, name.clone())
                });
            }
            // Permittivity and loss tangent of dielectrics and coatings (`DIELCONST`,
            // `DIELLOSSTANGENT`).
            let dielectric = |key: &str| {
                if material == StackMaterial::Copper {
                    return None;
                }
                p.float(&format!("{context}{key}"))
                    .filter(|v| v.is_finite() && *v > 0.0)
            };
            let kind = match p.int(&format!("{context}DIELTYPE")) {
                Some(1) => Some(DielectricKind::Core),
                Some(2) => Some(DielectricKind::Prepreg),
                _ => None,
            };
            let mut entry = StackEntry {
                layer,
                material,
                thickness: t,
                name,
                color: legacy.and_then(|id| coating_colors.get(&id).copied()),
                dielectric_constant: dielectric("DIELCONST"),
                loss_tangent: dielectric("DIELLOSSTANGENT"),
                kind: kind.filter(|_| material == StackMaterial::Dielectric),
                substance: substance.clone(),
                ..StackEntry::default()
            };
            let guid = p.str(&format!("{context}ID"));
            let described = document.as_ref().and_then(|d| d.layer(guid));
            if let Some(described) = described {
                stack_document::describe(&mut entry, described);
            }
            if let Some(layer) = layer.filter(|_| material == StackMaterial::Copper) {
                copper_ids.push((stack_document::plain_id(guid), layer));
            }
            self.source_stack.push(stack_regions::Row {
                context,
                index,
                id,
                substance,
                entry: entry.clone(),
            });
            self.board.stackup.push(entry);
        }
        if total > 0 {
            self.board.thickness = total;
        }
        if let Some(document) = &document {
            self.read_stack_document(document, &copper_ids);
        }
        // Mechanical layer roles (assembly, courtyard, …) from the layer cache.
        // Older files name them in the rows of the version 8 stack, the oldest under the native
        // layer numbers.
        let mut cached = (
            "V9_CACHE_LAYER",
            "_",
            layer_rows(p, "V9_CACHE_LAYER", "_LAYERID"),
        );
        if cached.2.is_empty() {
            cached = ("LAYER_V8_", "", layer_rows(p, "LAYER_V8_", "LAYERID"));
            if !cached.2.iter().any(|(_, id)| (id >> 16) & 0xFF == 2) {
                let native = (legacy::MECH1..=legacy::MECH16)
                    .filter(|&b| p.bool(k.at("LAYER", b, "").key("MECHENABLED")))
                    .map(|b| (usize::from(b), (2 << 16) + i64::from(b - legacy::MECH1 + 1)));
                cached = ("LAYER", "", native.collect());
            }
        }
        let (family, separator, rows) = cached;
        for (i, id) in rows {
            k.at(family, i, separator);
            if (id >> 16) & 0xFF != 2 {
                continue;
            }
            // The model numbers mechanical layers with a byte: a higher layer is left out
            // rather than wrapped onto a low one (A4-7). Its primitives are counted as dropped.
            let Ok(n) = u8::try_from(id & 0xFFFF) else {
                self.skip_unsupported("mechanical layer(s) numbered above 255", 1);
                continue;
            };
            let layer = match p.str(k.key("MECHKIND")) {
                "AssemblyTop" => Layer::Fabrication(Side::Top),
                "AssemblyBottom" => Layer::Fabrication(Side::Bottom),
                "CourtyardTop" => Layer::Courtyard(Side::Top),
                "CourtyardBottom" => Layer::Courtyard(Side::Bottom),
                "GluePointsTop" => Layer::Adhesive(Side::Top),
                "GluePointsBottom" => Layer::Adhesive(Side::Bottom),
                "BoardShape" | "BoardOutline" => Layer::BoardOutline,
                _ => Layer::Mechanical(n),
            };
            self.mech.insert(n, layer);
            let name = p.str(k.key("NAME"));
            if !name.is_empty() && !self.board.layers.iter().any(|l| l.layer == layer) {
                self.board.layers.push(LayerInfo {
                    color: palette.mechanical(n, id),
                    ..LayerInfo::new(layer, name)
                });
            }
        }
        // Legacy documents and footprint libraries can omit the physical
        // stack entirely. Retain colour identities for those logical layers.
        for id in [
            legacy::TOP,
            legacy::BOTTOM,
            legacy::TOP_OVERLAY,
            legacy::BOTTOM_OVERLAY,
            legacy::TOP_SOLDER,
            legacy::BOTTOM_SOLDER,
            legacy::TOP_PASTE,
            legacy::BOTTOM_PASTE,
            legacy::KEEP_OUT,
            legacy::DRILL_DRAWING,
        ] {
            if let Some(layer) = self.layer(id)
                && !self.board.layers.iter().any(|l| l.layer == layer)
            {
                self.board.layers.push(LayerInfo {
                    color: palette.layer(id, None),
                    ..LayerInfo::new(layer, p.str(&format!("LAYER{id}NAME")))
                });
            }
        }
    }

    /// Reads the finish, the plating and the via types of the Layer Stack Manager. `copper` has the ids of the copper layers.
    fn read_stack_document(
        &mut self,
        document: &stack_document::Document,
        copper: &[(String, Layer)],
    ) {
        self.board.finish_layers = document
            .finish_layers()
            .map(|side| side.map(stack_document::finish));
        self.board.plating.hole_wall = document.hole_wall();
        for span in &document.via_spans {
            let end = |name: &str| {
                let id = stack_document::plain_id(span.get(name)?);
                copper.iter().find(|(c, _)| *c == id).map(|(_, l)| *l)
            };
            let (Some(from), Some(to)) = (end("StartLayerId"), end("StopLayerId")) else {
                continue;
            };
            let kind = span.get("Type").unwrap_or("").to_ascii_lowercase();
            let ends = LayerSpan { from, to };
            self.board.via_spans.push(ViaSpan {
                name: ["CustomName", "AutoName"]
                    .iter()
                    .find_map(|n| span.get(n))
                    .unwrap_or("")
                    .to_owned(),
                span: ends,
                kind: if kind.contains("micro") || kind.starts_with("uvia") {
                    ViaKind::Micro
                } else {
                    ViaKind::of_span(ends)
                },
            });
        }
    }

    /// Rebuilds the copper order from the legacy `LAYER<n>NEXT` chain of documents that store no
    /// physical stack ids, starting at the top layer. Each copper layer is followed by the
    /// dielectric recorded on it (`DIELHEIGHT`), except the last.
    fn legacy_chain(
        p: &Props,
        copper: &mut Vec<(u8, bool)>,
        stack: &mut Vec<(StackMaterial, Option<u8>, String, Coord)>,
        indices: &mut Vec<(usize, i64, String)>,
    ) {
        let mut k = Keys::default();
        let mut chain = Vec::new();
        let mut n = i64::from(legacy::TOP);
        while let Ok(b) = u8::try_from(n) {
            let signal = (legacy::TOP..=legacy::BOTTOM).contains(&b);
            let plane = (legacy::PLANE1..=legacy::PLANE16).contains(&b);
            if !(signal || plane) || chain.iter().any(|&(c, _)| c == b) {
                break;
            }
            chain.push((b, plane));
            if b == legacy::BOTTOM {
                break;
            }
            n = p.int(k.at("LAYER", b, "").key("NEXT")).unwrap_or(0);
        }
        if chain.last().map(|c| c.0) != Some(legacy::BOTTOM) || chain.len() < 2 {
            return;
        }
        copper.clear();
        stack.clear();
        indices.clear();
        for (i, &(b, plane)) in chain.iter().enumerate() {
            k.at("LAYER", b, "");
            let name = p.str(k.key("NAME")).to_owned();
            let t = p.length(k.key("COPTHICK")).unwrap_or(0);
            copper.push((b, plane));
            stack.push((StackMaterial::Copper, Some(b), name, t));
            indices.push((usize::from(b), -1, String::new()));
            if i + 1 < chain.len() {
                let h = p.length(k.key("DIELHEIGHT")).unwrap_or(0);
                let material = p.str(k.key("DIELMATERIAL")).to_owned();
                stack.push((StackMaterial::Dielectric, None, String::new(), h));
                indices.push((usize::from(b), -1, material));
            }
        }
    }

    /// Maps a legacy layer byte. Multi-layer has no single model layer.
    fn layer(&self, b: u8) -> Option<Layer> {
        Some(match b {
            legacy::TOP..=legacy::BOTTOM | legacy::PLANE1..=legacy::PLANE16 => {
                return self.legacy_copper.get(&b).copied();
            }
            legacy::TOP_OVERLAY => Layer::Silkscreen(Side::Top),
            legacy::BOTTOM_OVERLAY => Layer::Silkscreen(Side::Bottom),
            legacy::TOP_PASTE => Layer::SolderPaste(Side::Top),
            legacy::BOTTOM_PASTE => Layer::SolderPaste(Side::Bottom),
            legacy::TOP_SOLDER => Layer::SolderMask(Side::Top),
            legacy::BOTTOM_SOLDER => Layer::SolderMask(Side::Bottom),
            legacy::DRILL_GUIDE | legacy::DRILL_DRAWING => Layer::Drill,
            legacy::KEEP_OUT => Layer::KeepOut,
            legacy::MECH1..=legacy::MECH16 => {
                let n = b - legacy::MECH1 + 1;
                self.mech.get(&n).copied().unwrap_or(Layer::Mechanical(n))
            }
            _ => return None,
        })
    }

    /// Maps a layer name from a property record (`TOP`, `MID3`, `PLANE1`, `MECHANICAL13`, …).
    fn layer_by_name(&self, name: &str) -> Option<Layer> {
        let n = name.to_ascii_uppercase();
        let num = |prefix: &str| n.strip_prefix(prefix).and_then(|r| r.parse::<u8>().ok());
        let b = match n.as_str() {
            "TOP" => legacy::TOP,
            "BOTTOM" => legacy::BOTTOM,
            "TOPOVERLAY" => legacy::TOP_OVERLAY,
            "BOTTOMOVERLAY" => legacy::BOTTOM_OVERLAY,
            "TOPPASTE" => legacy::TOP_PASTE,
            "BOTTOMPASTE" => legacy::BOTTOM_PASTE,
            "TOPSOLDER" => legacy::TOP_SOLDER,
            "BOTTOMSOLDER" => legacy::BOTTOM_SOLDER,
            "KEEPOUT" => legacy::KEEP_OUT,
            "DRILLGUIDE" => legacy::DRILL_GUIDE,
            "DRILLDRAWING" => legacy::DRILL_DRAWING,
            "MULTILAYER" => legacy::MULTI_LAYER,
            _ => {
                if let Some(k) = num("MID") {
                    (1..=30).contains(&k).then(|| k + 1)?
                } else if let Some(k) = num("PLANE") {
                    (1..=16).contains(&k).then(|| legacy::PLANE1 + k - 1)?
                } else {
                    let k = num("MECHANICAL").filter(|&k| k > 0)?;
                    if k <= 16 {
                        legacy::MECH1 + k - 1
                    } else {
                        return Some(self.mech.get(&k).copied().unwrap_or(Layer::Mechanical(k)));
                    }
                }
            }
        };
        self.layer(b)
    }

    fn pt(&self, x: i32, y: i32) -> Point {
        Point::new(units(i64::from(x)), units(i64::from(y))) - self.origin
    }

    fn mil_pt(&self, p: &Props, kx: &str, ky: &str) -> Point {
        Point::new(p.length(kx).unwrap_or(0), p.length(ky).unwrap_or(0)) - self.origin
    }

    fn read_outline(&mut self, p: &Props) {
        let c = vertex_contour(p, &|p, x, y| self.mil_pt(p, x, y));
        if !c.is_empty() {
            self.board.outlines.push(c);
        }
    }

    /// Gives each plane that no split-plane polygon describes the net `Board6` assigns it
    /// (`PLANE<n>NETNAME`): an outline-only zone over each board outline (CONTRACT D6), so
    /// pads and vias on that net connect to the plane (A4-5). `(No Net)` names no net.
    fn plane_nets(&mut self, p: &Props, nets: &NetInterner) {
        for n in 1..=16u8 {
            let Some(layer) = self.layer(legacy::PLANE1 + n - 1) else {
                continue;
            };
            let name = p.str(&format!("PLANE{n}NETNAME"));
            let has_zone = |b: &Board| {
                b.zones
                    .iter()
                    .any(|z| z.layer == layer && z.keepout.is_none())
            };
            if name.is_empty()
                || name.eq_ignore_ascii_case("(No Net)")
                || !self.board.negative_planes.contains(&layer)
                || has_zone(&self.board)
            {
                continue;
            }
            let Some(net) = nets.get(name) else {
                continue;
            };
            for outline in &self.board.outlines {
                self.board.zones.push(Zone {
                    settings: None,
                    layer,
                    net: Some(net),
                    outline: outline.clone(),
                    holes: Vec::new(),
                    fill: Vec::new(),
                    priority: 0,
                    keepout: None,
                    component: None,
                    name: None,
                    id: None,
                });
            }
        }
    }

    fn add_component(&mut self, p: &Props) {
        let side = if p.str("LAYER").eq_ignore_ascii_case("BOTTOM") {
            Side::Bottom
        } else {
            Side::Top
        };
        let mut properties = BTreeMap::new();
        for key in [
            "SOURCELIBREFERENCE",
            "SOURCECOMPONENTLIBRARY",
            "SOURCEDESCRIPTION",
            "FOOTPRINTDESCRIPTION",
            "SOURCEHIERARCHICALPATH",
        ] {
            if let Some(v) = unicode_value(p, key).filter(|v| !v.is_empty()) {
                properties.insert(key.to_ascii_lowercase(), v);
            }
        }
        // Canonical key (CX18): the part's description, else the footprint's.
        if let Some(d) = properties
            .get("sourcedescription")
            .or_else(|| properties.get("footprintdescription"))
            .cloned()
        {
            properties.insert("description".to_owned(), d);
        }
        self.board.components.push(Component {
            designator: unicode_value(p, "SOURCEDESIGNATOR").unwrap_or_default(),
            value: unicode_value(p, "SOURCECOMMENT").unwrap_or_default(),
            footprint: unicode_value(p, "PATTERN").unwrap_or_default(),
            library: unicode_value(p, "SOURCEFOOTPRINTLIBRARY"),
            position: self.mil_pt(p, "X", "Y"),
            rotation: normalize_degrees(p.float("ROTATION").unwrap_or(0.0)),
            side,
            properties,
            height: p.length("HEIGHT").filter(|&h| h > 0),
            uid: component_uid(p),
            exclude_from_bom: component_kind(p).is_some_and(is_without_bom),
            id: Some(p.str("UNIQUEID").trim())
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            ..Component::default()
        });
        self.component_visibility
            .push(ComponentVisibility::from_props(p));
    }

    fn add_polygon(&mut self, p: &Props) {
        // `LAYER` saturates at Mechanical 16; `LAYER_V7` names a higher mechanical layer (AP5-8).
        let v7 = p
            .get("LAYER_V7")
            .filter(|name| mechanical_number(name).is_some_and(|k| k > 16));
        let layer = self.layer_by_name(v7.unwrap_or(p.str("LAYER")));
        let net = p
            .int("NET")
            .and_then(|n| u16::try_from(n).ok())
            .and_then(|n| self.net(n));
        let outline = vertex_contour(p, &|p, x, y| self.mil_pt(p, x, y));
        let name = unicode_codes(p.str("NAME")).filter(|s| !s.is_empty());
        let zone = self.board.zones.len();
        let priority = p
            .int("POURINDEX")
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(0);
        if let Some(layer) = layer {
            self.board.zones.push(Zone {
                settings: pour_settings(p).filter(|_| layer.is_copper()),
                layer,
                net,
                outline,
                fill: Vec::new(),
                priority,
                keepout: None,
                component: None,
                name,
                holes: Vec::new(),
                id: None,
            });
        }
        if layer.is_none() {
            self.skip_unsupported("polygon(s) on a layer with no model layer", 1);
        }
        self.polygons.push(PolygonInfo {
            layer,
            zone: if layer.is_some() { zone } else { usize::MAX },
            pour_index: priority,
        });
    }

    /// Altium's pad-stack index of a signal mid layer (N for Mid-Layer N, legacy byte N + 1);
    /// `None` for an internal plane or a layer that is no mid layer.
    fn mid_layer_index(&self, layer: Layer) -> Option<usize> {
        self.legacy_copper
            .iter()
            .find(|&(&b, &l)| l == layer && (2..=31).contains(&b))
            .map(|(&b, _)| usize::from(b - 1))
    }

    /// What a keep-out primitive restricts, from Altium's restriction bits (KiCad's importer:
    /// 0x01 vias, 0x02 tracks, 0x04 copper pours, 0x08 SMD pads, 0x10 through pads; records
    /// too short to hold them restrict everything, 0x1F). Pads are kept out only when both pad
    /// bits are set; Altium keep-outs never restrict footprint placement. A keep-out on an
    /// internal (negative) plane is read like any other: it restricts what its bits say and is
    /// never removed plane copper, in the 2D and 3D views alike (non-keep-out artwork on the plane
    /// is what voids it). A keep-out with no restriction restricts nothing on a
    /// copper layer: it is skipped and counted, except on the Keep-Out layer, where it restricts
    /// everything.
    fn keepout_rule(&mut self, head: &Head, restrictions: Option<u8>) -> Option<KeepOut> {
        let mut bits = restrictions.unwrap_or(0x1F);
        if bits.trailing_zeros() >= 5 {
            if head.layer != legacy::KEEP_OUT {
                self.empty_keepouts += 1;
                return None;
            }
            bits = 0x1F;
        }
        Some(KeepOut {
            vias: bits & 0x01 != 0,
            tracks: bits & 0x02 != 0,
            pours: bits & 0x04 != 0,
            pads: bits & 0x18 == 0x18,
            footprints: false,
        })
    }

    /// Reads the 9-byte primitive head at the cursor.
    fn head(&self, c: &mut Cursor<'_>, fixed: Option<ComponentId>) -> Head {
        let (layer, flags1, flags2) = (c.u8(), c.u8(), c.u8());
        let net = self.net(c.u16());
        let polygon = c.u16();
        let component = self.component(c.u16(), fixed);
        Head {
            layer,
            flags1,
            flags2,
            net,
            polygon,
            component,
        }
    }

    /// Maps a primitive's layer: the V7 id when it names a mechanical layer above 16 (the legacy
    /// byte saturates at Mechanical 16 for those), otherwise the legacy byte. `None` records the
    /// primitive as dropped under `kind`.
    fn place(&mut self, kind: &'static str, byte: u8, v7: Option<u32>) -> Option<Placement> {
        const V7_MECHANICAL: u32 = 0x0102_0000;
        if let Some(v7) = v7.filter(|v| (V7_MECHANICAL + 17..=V7_MECHANICAL + 0xFFFF).contains(v)) {
            let placed = u8::try_from(v7 - V7_MECHANICAL).ok().map(|n| {
                Placement::One(self.mech.get(&n).copied().unwrap_or(Layer::Mechanical(n)))
            });
            if placed.is_none() {
                self.drop_on(kind, v7);
            }
            return placed;
        }
        if byte == legacy::MULTI_LAYER {
            return Some(Placement::AllCopper);
        }
        let placed = self.layer(byte).map(Placement::One);
        if placed.is_none() {
            self.drop_on(kind, u32::from(byte));
        }
        placed
    }

    /// Altium pours the lowest pour index first and later pours give way to it; the model's
    /// `Zone.priority` runs the other way (higher fills first and wins).
    fn invert_pour_order(&mut self) {
        let Some(max) = self.polygons.iter().map(|p| p.pour_index).max() else {
            return;
        };
        for info in &self.polygons {
            if let Some(zone) = self.board.zones.get_mut(info.zone) {
                zone.priority = max.saturating_sub(info.pour_index);
            }
        }
    }

    /// Lowers bodies projected through the board by its thickness. An extruded body is turned
    /// over with it: it starts at the far face and ends below it.
    fn finish_through_bodies(&mut self) {
        let thickness = self.board.thickness;
        for (component, index) in std::mem::take(&mut self.through_bodies) {
            if let Some(model) = self.board.components[component].models.get_mut(index) {
                if let ModelSource::Extruded {
                    standoff, height, ..
                } = &mut model.source
                {
                    (*standoff, *height) = (-(thickness + *height), -(thickness + *standoff));
                } else {
                    model.offset.z -= thickness;
                }
            }
        }
    }

    /// Counts a primitive skipped because its layer cannot be mapped.
    fn drop_on(&mut self, kind: &'static str, layer: u32) {
        let entry = self.dropped.entry(kind).or_default();
        entry.0 += 1;
        entry.1.insert(layer);
    }

    /// Counts `count` records of a kind the reader skips although they carry geometry.
    fn skip_unsupported(&mut self, what: &'static str, count: usize) {
        if count > 0 {
            *self.unsupported.entry(what).or_default() += count;
        }
    }

    /// Emits one diagnostic per kind of skipped primitive.
    fn report_dropped(&mut self) {
        self.limits.report(self.diagnostics);
        for (what, count) in std::mem::take(&mut self.unsupported) {
            let note = Diagnostic::info(
                "altium.pcb.unsupported-record",
                format!("{count} {what} skipped: not supported"),
            );
            self.diagnostics
                .push(note.about(what).times(crate::count(count)));
        }
        let mut note = |count: &mut usize, note: fn(String, String) -> Diagnostic, code, text| {
            let count = std::mem::take(count);
            if count > 0 {
                let note = note(format!("altium.pcb.{code}"), format!("{count} {text}"));
                self.diagnostics.push(note.times(crate::count(count)));
            }
        };
        note(
            &mut self.empty_keepouts,
            Diagnostic::info,
            "empty-keepout",
            "keep-out primitive(s) without restrictions skipped",
        );
        note(
            &mut self.sphere_bodies,
            Diagnostic::info,
            "approximated-body",
            "sphere 3D body(ies) drawn as the cylinder around the sphere",
        );
        note(
            &mut self.tilted_cylinders,
            Diagnostic::info,
            "approximated-body",
            "tilted cylinder 3D body(ies) drawn upright",
        );
        note(
            &mut self.square_holes,
            Diagnostic::info,
            "approximated-hole",
            "square pad hole(s) read as round holes of the same width",
        );
        note(
            &mut self.collapsed_openings,
            Diagnostic::warning,
            "collapsed-opening",
            "mask or paste opening(s) skipped: the negative expansion leaves nothing",
        );
        note(
            &mut self.unknown_openings,
            Diagnostic::warning,
            "custom-mask-shape",
            "mask or paste opening(s) of pads read with the shape of the copper: their own shape is not known",
        );
        if let Some(part) = self.board.components.first() {
            let name = &part.footprint;
            if self.pad_layer_conflicts > 0 {
                let note = Diagnostic::warning(
                    "altium.pcb.pad-layer-conflict",
                    format!(
                        "{} pad(s) in {name} have conflicting layer IDs. Altium may show them on the wrong side or hide their holes.",
                        self.pad_layer_conflicts
                    ),
                );
                let count = crate::count(self.pad_layer_conflicts);
                self.diagnostics.push(note.about(name).times(count));
            }
            if self.step_conflicts > 0 {
                let note = Diagnostic::warning(
                    "altium.pcb.step-checksum",
                    format!(
                        "{} embedded STEP model(s) in {name} have incorrect checksums. Altium may show only their outlines.",
                        self.step_conflicts
                    ),
                );
                let count = crate::count(self.step_conflicts);
                self.diagnostics.push(note.about(name).times(count));
            }
        }
        for (kind, (count, layers)) in std::mem::take(&mut self.dropped) {
            let layers: Vec<String> = layers.iter().map(u32::to_string).collect();
            let mut note = Diagnostic::warning(
                "altium.pcb.unmapped-layer",
                format!(
                    "{count} {kind}(s) skipped: layer {} not in the board's layer stack",
                    layers.join(", ")
                ),
            );
            note.items = layers;
            self.diagnostics.push(note.times(crate::count(count)));
        }
    }

    /// The model layers a placement covers.
    fn layers_of(&self, placement: &Placement) -> Vec<Layer> {
        match placement {
            Placement::One(layer) => vec![*layer],
            Placement::AllCopper => self.board.copper_layers(),
        }
    }

    fn net(&self, n: u16) -> Option<NetId> {
        if n == u16::MAX {
            return None;
        }
        self.net_map.get(usize::from(n)).copied().flatten()
    }

    fn component(&self, c: u16, fixed: Option<ComponentId>) -> Option<ComponentId> {
        fixed.or_else(|| {
            (c != 0xFFFF && usize::from(c) < self.board.components.len()).then_some(usize::from(c))
        })
    }

    /// Reads a stream of binary primitives. `fixed_component` assigns every primitive to one
    /// component (footprint libraries). `shape_based` selects the extended region vertex format.
    fn read_primitives(
        &mut self,
        data: &[u8],
        fixed_component: Option<ComponentId>,
        shape_based: bool,
    ) {
        let mut c = Cursor::new(data);
        let mut seen = [0usize; 256];
        for record in 0.. {
            if c.at_end() {
                break;
            }
            self.record_index = record;
            let t = c.u8();
            self.primitive_index = seen[usize::from(t)];
            seen[usize::from(t)] += 1;
            // Native PcbLibs index the mixed Data stream. Move a matching entry to the
            // per-kind slot used below so a later primitive cannot use it a second time.
            // If the global slot has another kind, a per-kind entry still works.
            if fixed_component.is_some()
                && record != self.primitive_index
                && let Some(expansion) = self.expansions.remove(&(t, record))
            {
                self.expansions.insert((t, self.primitive_index), expansion);
            }
            // A shorter, complete record from an older writer may omit
            // optional fields. A block that overruns its stream is damaged:
            // zero-padding it could invent a via or a track to the origin.
            let at = c.pos() - 1;
            let count = match t {
                kind::PAD => 6,
                kind::TEXT => 2,
                kind::ARC | kind::TRACK | kind::VIA | kind::FILL | kind::REGION | kind::BODY => 1,
                _ => {
                    self.diagnostics.push(Diagnostic::warning(
                        "altium.pcb.unknown-record",
                        format!("stopped at unknown primitive type {t} at byte {at}"),
                    ));
                    break;
                }
            };
            let mut blocks: [&[u8]; 6] = [&[]; 6];
            for block in &mut blocks[..count] {
                *block = c.block();
            }
            if c.pos() > data.len() {
                self.diagnostics.push(Diagnostic::warning(
                    "altium.pcb.truncated-record",
                    format!("stopped at truncated primitive type {t} at byte {at}"),
                ));
                break;
            }
            let b = blocks[0];
            // An intact length prefix only guarantees a record boundary.
            // Require the geometry itself before defaulting optional fields:
            // a missing endpoint must never turn into copper to the origin.
            let incomplete = match t {
                kind::TRACK if b.len() < TRACK_GEOMETRY => {
                    Some("track(s) without complete geometry")
                }
                kind::ARC if b.len() < ARC_GEOMETRY => Some("arc(s) without complete geometry"),
                kind::FILL if b.len() < 29 => Some("fill(s) without complete geometry"),
                kind::PAD if blocks[4].len() < 49 => Some("pad(s) without complete geometry"),
                kind::TEXT if b.len() < 25 => Some("text(s) without complete geometry"),
                _ => None,
            };
            if let Some(what) = incomplete {
                self.skip_unsupported(what, 1);
                continue;
            }
            match t {
                kind::ARC => self.arc(b, fixed_component),
                kind::TRACK => self.track(b, fixed_component),
                kind::VIA => self.via(b, fixed_component),
                kind::PAD => self.pad(&blocks, fixed_component),
                kind::TEXT => self.text(b, blocks[1], fixed_component),
                kind::FILL => self.fill(b, fixed_component),
                kind::REGION => self.region(b, fixed_component, shape_based),
                kind::BODY => self.body(b, fixed_component, shape_based),
                _ => unreachable!(),
            }
            let read = self.board.graphics.len().max(self.graphic_records.len());
            self.graphic_records.resize(read, record);
        }
    }

    fn arc(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let head = self.head(&mut c, fixed);
        c.skip(4);
        let (x, y) = (c.i32(), c.i32());
        let radius = units(i64::from(c.i32()));
        let (sa, ea) = (c.f64(), c.f64());
        let width = units(i64::from(c.i32()));
        let v7 = (b.len() >= 56).then(|| {
            c.seek(52);
            c.u32()
        });
        let restrictions = b.get(56).copied();
        let center = self.pt(x, y);
        let mut sweep = normalize_degrees(ea - sa);
        if sweep == 0.0 {
            sweep = 360.0;
        }
        let shape = if sweep >= 360.0 {
            Shape::Circle { center, radius }
        } else {
            Shape::Arc {
                center,
                radius,
                start_angle: normalize_degrees(sa),
                sweep,
            }
        };
        self.line_like("arc", &head, (v7, restrictions), &shape, width);
    }

    fn track(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let head = self.head(&mut c, fixed);
        c.skip(4);
        let start = self.pt(c.i32(), c.i32());
        let end = self.pt(c.i32(), c.i32());
        let width = units(i64::from(c.i32()));
        let v7 = (b.len() >= 45).then(|| {
            c.seek(41);
            c.u32()
        });
        let restrictions = b.get(45).copied();
        self.line_like(
            "track",
            &head,
            (v7, restrictions),
            &Shape::Line { start, end },
            width,
        );
    }

    /// Stores a track or arc. `layer_info` holds the V7 layer id and the keep-out restriction
    /// byte when the record has them. A keep-out line is a [`Graphic`] with its restrictions on
    /// the layer it restricts ([`Layer::KeepOut`] for Multi-Layer: every copper layer).
    fn line_like(
        &mut self,
        kind: &'static str,
        head: &Head,
        layer_info: (Option<u32>, Option<u8>),
        shape: &Shape,
        width: Coord,
    ) {
        let (v7, restrictions) = layer_info;
        let Some(placement) = self.place(kind, head.layer, v7) else {
            return;
        };
        if head.keepout() {
            let Some(keepout) = self.keepout_rule(head, restrictions) else {
                return;
            };
            self.board.graphics.push(Graphic {
                clear: false,
                keepout: Some(keepout),
                layer: keepout_layer(&placement),
                shape: shape.clone(),
                stroke: Stroke {
                    width,
                    ..Stroke::default()
                },
                filled: false,
                component: head.component,
                net: None,
                id: None,
            });
            return;
        }
        let record = if kind == "arc" {
            kind::ARC
        } else {
            kind::TRACK
        };
        self.openings(record, head, shape, width, false);
        // A record on several layers is several tracks, and one with openings is graphics too: these can only
        // go together.
        let opened = self
            .expansions
            .contains_key(&(record, self.primitive_index));
        let alone = !opened && matches!(placement, Placement::One(_));
        let id = (head.free() && alone).then(|| format!("{kind}:{}", self.primitive_index));
        // The lines of a hatched pour are its copper, not routing: they fill the zone. One that
        // has no plain outline stays a graphic, which is copper without a length as well.
        let pour = match placement {
            Placement::One(layer) => self.pour_zone(head, layer),
            Placement::AllCopper => None,
        };
        if let Some(zone) = pour
            && let Some(copper) = stroke_outline(shape, width)
        {
            self.board.zones[zone].fill.push(copper);
            return;
        }
        for layer in self.layers_of(&placement) {
            if layer.is_copper() && pour.is_none() && !matches!(shape, Shape::Circle { .. }) {
                self.places.tracks.push(id.clone());
                self.board.tracks.push(Track {
                    layer,
                    width,
                    shape: shape.clone(),
                    net: head.net,
                    component: head.component,
                    id: None,
                });
            } else {
                self.board.graphics.push(Graphic {
                    clear: false,
                    keepout: None,
                    layer,
                    shape: shape.clone(),
                    stroke: Stroke {
                        width,
                        ..Stroke::default()
                    },
                    filled: false,
                    component: head.component,
                    net: head.net,
                    id: None,
                });
            }
        }
    }

    /// The zone whose poured copper a line on `layer` belongs to: that of the polygon its record
    /// names. Artwork on a plane is no pour but a void.
    fn pour_zone(&self, head: &Head, layer: Layer) -> Option<usize> {
        let info = self.polygons.get(usize::from(head.polygon))?;
        (head.polygon != 0xFFFF
            && info.zone != usize::MAX
            && info.layer == Some(layer)
            && layer.is_copper()
            && !self.board.negative_planes.contains(&layer))
        .then_some(info.zone)
    }

    fn via(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        if b.len() < VIA_GEOMETRY {
            self.skip_unsupported("via(s) without complete geometry", 1);
            return;
        }
        let mut c = Cursor::new(b);
        let head = self.head(&mut c, fixed);
        let id = head.free().then(|| format!("via:{}", self.primitive_index));
        let Head { flags1, net, .. } = head;
        c.skip(4);
        let position = self.pt(c.i32(), c.i32());
        let diameter = units(i64::from(c.i32()));
        let drill = units(i64::from(c.i32()));
        let (from_b, to_b) = (c.u8(), c.u8());
        let span = match (self.layer(from_b), self.layer(to_b)) {
            (Some(from), Some(to)) if from.is_copper() && to.is_copper() && from != to => {
                LayerSpan { from, to }
            }
            // Retain the through default for records without any layer
            // information, never for an explicit, unresolvable blind span.
            _ if (from_b, to_b) == (0, 0) => LayerSpan::THROUGH,
            _ => {
                self.skip_unsupported("via(s) with an invalid copper span", 1);
                return;
            }
        };
        let mut via = Via {
            position,
            diameter,
            drill,
            span,
            net,
            mask: [ViaMask::Covered; 2],
            layer_diameters: via_layer_diameters(b, diameter, span, &self.via_faces),
            component: head.component,
            id: None,
            protection: self
                .via_structures
                .get(&self.record_index)
                .map(|&(kind, side)| ViaProtection::from_ipc4761(kind, side))
                .unwrap_or_default(),
        };
        let lands = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].map(|l| via.diameter_on(l));
        via.mask = via_mask(b, flags1, drill, lands, self.via_mask_from_hole);
        self.places.vias.push(id);
        self.board.vias.push(via);
    }

    /// The colour of a net's connection lines, and whether they and its jumpers are shown.
    fn net_display(&mut self, net: NetId, p: &Props) {
        let shown = |key: &str| p.get(key).is_none() || p.bool(key);
        if let Some(color) = p.color("COLOR") {
            self.board.net_display.colors.insert(net, color);
        }
        if !shown("VISIBLE") {
            self.board.net_display.hidden.insert(net);
        }
        if !shown("JUMPERSVISIBLE") {
            self.hidden_jumpers.insert(net);
        }
    }

    /// The jumpers of the board: pads of one part with the same number.
    fn jumpers(&mut self) {
        for pads in std::mem::take(&mut self.jumper_pads).into_values() {
            if pads.len() > 1 {
                let net = pads.first().and_then(|&i| self.board.pads.get(i)?.net);
                let drawn = net.is_some_and(|net| !self.hidden_jumpers.contains(&net));
                self.board.jumpers.push(Jumper { pads, drawn });
            }
        }
    }

    /// A net tie joins all its pads: Altium does not name them.
    fn net_ties(&mut self) {
        let ties = self.component_visibility.iter().enumerate();
        let ties = ties.filter(|(_, c)| c.net_tie);
        let mut numbers: BTreeMap<usize, BTreeSet<String>> =
            ties.map(|(index, _)| (index, BTreeSet::new())).collect();
        for pad in &self.board.pads {
            let of_tie = pad.component.and_then(|index| numbers.get_mut(&index));
            if let Some(own) = of_tie.filter(|_| !pad.number.is_empty()) {
                own.insert(pad.number.clone());
            }
        }
        for (index, own) in numbers {
            if let Some(component) = self.board.components.get_mut(index) {
                component.net_ties = vec![own.into_iter().collect()];
            }
        }
    }

    fn pad(&mut self, blocks: &[&[u8]], fixed: Option<ComponentId>) {
        let number = Cursor::new(blocks[0]).pascal_string();
        let mut c = Cursor::new(blocks[4]);
        let head = self.head(&mut c, fixed);
        let test_point = head.test_point();
        let Head {
            layer: layer_b,
            flags1,
            net,
            component,
            ..
        } = head;
        c.skip(4);
        let position = self.pt(c.i32(), c.i32());
        let mut size_of = || Size::new(units(i64::from(c.i32())), units(i64::from(c.i32())));
        let (top, mid, bottom) = (size_of(), size_of(), size_of());
        let hole = units(i64::from(c.i32()));
        let (top_shape, mid_shape, bottom_shape) = (c.u8(), c.u8(), c.u8());
        let rotation = normalize_degrees(c.f64());
        let plated = c.u8() != 0;
        c.skip(1);
        let mode = c.u8();
        c.skip(23);
        let expansion = |v: i32| (v != NO_EXPANSION).then(|| units(i64::from(v)));
        let paste_value = expansion(c.i32());
        let mask_value = expansion(c.i32());
        c.skip(7);
        let (paste_mode, mask_mode) = (c.u8(), c.u8());
        // Modes 1 and 2 contain the evaluated rule and manual value respectively.
        // Zero is a legitimate override. Older short records have no modes.
        let mut paste_margin = match paste_mode {
            1 | 2 => paste_value,
            _ => self.default_paste,
        };
        let mut mask_margin = match mask_mode {
            1 | 2 => mask_value,
            // The default expansion on a complete pad record is four mil.
            0 if blocks[4].len() >= 105 => self.default_mask.or(Some(units(40_000))),
            _ => self.default_mask,
        };

        // Per-layer sizes, alternate shapes and corner radii (`SizeAndShape` block).
        let mut inner_sizes = Vec::new();
        let mut inner_shapes = Vec::new();
        let mut alt_shapes = [0u8; 32];
        let mut radius_pct = [0u8; 32];
        let mut use_rect_corners = false;
        let mut hole_shape = 0u8;
        let mut slot_length = 0;
        let mut slot_rotation = 0.0;
        let mut offsets = [Point::ZERO; 32];
        if blocks[5].len() >= 596 {
            let mut s = Cursor::new(blocks[5]);
            let xs: Vec<i32> = (0..29).map(|_| s.i32()).collect();
            let ys: Vec<i32> = (0..29).map(|_| s.i32()).collect();
            inner_sizes = xs
                .iter()
                .zip(&ys)
                .map(|(x, y)| Size::new(units(i64::from(*x)), units(i64::from(*y))))
                .collect();
            inner_shapes = (0..29).map(|_| s.u8()).collect();
            s.skip(1);
            hole_shape = s.u8();
            slot_length = units(i64::from(s.i32()));
            slot_rotation = s.f64();
            for offset in &mut offsets {
                offset.x = units(i64::from(s.i32()));
            }
            for offset in &mut offsets {
                offset.y = units(i64::from(s.i32()));
            }
            let enabled = s.u8() != 0;
            alt_shapes.copy_from_slice(&s.bytes(32)[..32]);
            radius_pct.copy_from_slice(&s.bytes(32)[..32]);
            // Native stacks can leave stale 9s on rectangular faces in a sparse, disabled
            // table. Konium writes a complete table but leaves the enable byte clear.
            use_rect_corners = enabled || alt_shapes.iter().all(|b| matches!(b, 1..=3 | 9));
        }
        if fixed.is_some() && conflicting_pad_layer(blocks[4], layer_b) {
            self.pad_layer_conflicts += 1;
        }
        let through = layer_b == legacy::MULTI_LAYER;
        let kind = if through {
            if plated {
                PadKind::ThroughHole
            } else {
                PadKind::NonPlated
            }
        } else {
            PadKind::Smd
        };
        let layer_id = blocks[4].get(PAD_LAYER_ID).and_then(<[u8]>::first_chunk);
        let layer_id = layer_id.map(|id| u32::from_le_bytes(*id));
        let copper = if through {
            LayerSpan::THROUGH
        } else {
            let Some(Placement::One(l)) = self.place("pad", layer_b, layer_id) else {
                return;
            };
            LayerSpan { from: l, to: l }
        };
        // Simple pads repeat the top face. Other stacks keep an offset for
        // each face in the unrotated pad frame, relative to the same hole.
        // `index` is Altium's pad-stack layer: 0 top, N for Mid-Layer N, 31 bottom. The record
        // holds Mid-Layer 1 itself; the 29 inner sizes are Mid-Layers 2 to 30. Internal planes
        // (`None`) have no entry and use the middle face.
        let face = |index: Option<usize>| {
            let (size, code) = match index {
                Some(0) => (top, top_shape),
                Some(31) => (bottom, bottom_shape),
                Some(m @ 2..=30)
                    if mode == 2
                        && inner_sizes
                            .get(m - 2)
                            .is_some_and(|s| s.width > 0 && s.height > 0) =>
                {
                    (inner_sizes[m - 2], inner_shapes[m - 2])
                }
                _ => (mid, mid_shape),
            };
            let at = |values: &[u8; 32]| index.and_then(|i| values.get(i)).copied().unwrap_or(0);
            let alternate = if code == 2 && !use_rect_corners {
                0
            } else {
                at(&alt_shapes)
            };
            PadCopper {
                shape: pad_shape(code, alternate, at(&radius_pct), size),
                size,
                offset: index.map_or(Point::ZERO, |i| {
                    offsets.get(i).copied().unwrap_or(offsets[0])
                }),
            }
        };
        // A single-layer pad may live on a buried signal layer. Select
        // the same stack entry that a through pad uses on that foil.
        let index_for = |layer: Layer, mid_index: Option<usize>| match layer {
            Layer::TOP_COPPER => Some(0),
            Layer::BOTTOM_COPPER => Some(31),
            _ if mode == 1 => Some(1),
            _ => mid_index,
        };
        let base = if through || mode == 0 || !copper.from.is_copper() {
            face(Some(0))
        } else {
            let mid = (2..=31)
                .contains(&layer_b)
                .then(|| usize::from(layer_b - 1));
            face(index_for(copper.from, mid))
        };
        let hole_offset = base.offset;
        let mut layer_overrides = Vec::new();
        if through && mode != 0 {
            for &(layer, mid_index) in self.copper_faces.iter().skip(1) {
                let mut copper = face(index_for(layer, mid_index));
                if copper != base {
                    // PadCopper offsets are relative to the model's pad origin.
                    copper.offset = copper.offset - hole_offset;
                    layer_overrides.push((layer, copper));
                }
            }
        }
        // Altium places the pad at its hole; the copper may be offset from it.
        let offset = hole_offset.rotated(Point::ZERO, rotation);
        self.square_holes += usize::from(hole > 0 && through && hole_shape == 1);
        if hole > 0 && !through {
            self.skip_unsupported("hole(s) of single-layer pads", 1);
        }
        let drill = (hole > 0 && through).then(|| Drill {
            diameter: hole,
            slot_length: (hole_shape == 2 && slot_length > hole).then_some(slot_length),
            slot_rotation,
            offset: Point::new(-hole_offset.x, -hole_offset.y),
            plated,
        });
        let mut mask = [false; 2];
        let mut paste = [false; 2];
        for (i, layer) in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER]
            .into_iter()
            .enumerate()
        {
            if !copper.contains(layer) {
                continue;
            }
            let size = layer_overrides
                .iter()
                .find(|(l, _)| *l == layer)
                .map_or(base.size, |(_, f)| f.size);
            let opening = |margin: Option<Coord>| {
                size.width
                    .min(size.height)
                    .saturating_add(margin.unwrap_or(0).saturating_mul(2))
                    > 0
            };
            mask[i] = flags1 & (0x20 << i) == 0 && opening(mask_margin);
            paste[i] = !through && opening(paste_margin);
        }
        let own_paste = matches!(paste_mode, 1 | 2) && paste_value.is_none();
        let own_mask = matches!(mask_mode, 1 | 2) && mask_value.is_none();
        let listed = self.custom_masks.remove(&self.primitive_index);
        let mut own_openings = Vec::new();
        // The layers that have an opening of their own, known or not.
        let mut told = Vec::new();
        for custom_masks::Opening { layer, face } in listed.unwrap_or_default() {
            let (side, open) = match layer {
                Layer::SolderPaste(side) => (side, &mut paste),
                Layer::SolderMask(side) => (side, &mut mask),
                _ => continue,
            };
            let (i, copper_layer) = match side {
                Side::Top => (0, Layer::TOP_COPPER),
                Side::Bottom => (1, Layer::BOTTOM_COPPER),
            };
            if told.contains(&layer) {
                continue;
            }
            told.push(layer);
            let tented = matches!(layer, Layer::SolderMask(_)) && flags1 & (0x20 << i) != 0;
            let Some(mut opening) = face.filter(|_| copper.contains(copper_layer)) else {
                self.unknown_openings += 1;
                continue;
            };
            let own = layer_overrides.iter().find(|(l, _)| *l == copper_layer);
            opening.offset = own.map_or(Point::ZERO, |(_, copper)| copper.offset);
            let shape = own.map_or(&base.shape, |(_, copper)| &copper.shape);
            let size = own.map_or(base.size, |(_, copper)| copper.size);
            let plain = opening.size == size && opening.shape == *shape;
            open[i] = plain && !tented;
            if !plain && !tented {
                own_openings.push((layer, opening));
            }
        }
        for (own, open, margin, layer) in [
            (
                own_paste,
                &paste,
                &mut paste_margin,
                Layer::SolderPaste as fn(Side) -> Layer,
            ),
            (own_mask, &mask, &mut mask_margin, Layer::SolderMask),
        ] {
            if !own {
                continue;
            }
            // An opening that the file does not describe is like the copper.
            let sides = [Side::Top, Side::Bottom].into_iter().zip(open);
            let untold = sides.filter(|(side, open)| **open && !told.contains(&layer(*side)));
            self.unknown_openings += untold.count();
            *margin = open.contains(&true).then_some(0);
        }
        let pad = Pad {
            component,
            number,
            kind,
            position: position + offset,
            rotation,
            shape: base.shape,
            size: base.size,
            layer_overrides,
            copper: Some(copper),
            mask,
            paste,
            mask_margin,
            paste_margin_ratio: None,
            paste_margin,
            drill,
            net,
            die: pin_package(blocks[4]),
            id: self.pad_ids.remove(&self.primitive_index),
            function: None,
        };
        for (layer, opening) in own_openings {
            self.pad_artwork(&pad, layer, &opening);
        }
        if through || copper.from.is_copper() {
            // Older, shorter records have no jumper number.
            if let Some(component) = component
                && let Some(bytes) = blocks[4].get(PAD_JUMPER).and_then(<[u8]>::first_chunk)
                && let jumper = i16::from_le_bytes(*bytes)
                && jumper != 0
            {
                let pads = self.jumper_pads.entry((component, jumper)).or_default();
                pads.push(self.board.pads.len());
            }
            if test_point {
                let mut land = LandRecord::new(Owner::Pad(self.board.pads.len()));
                land.function = Some(LandFunction::Test);
                let fabrication = &mut self.board.fabrication;
                fabrication.unstated = vec![LandFunction::Bga, LandFunction::Thermal];
                fabrication.lands.push(land);
            }
            self.board.pads.push(pad);
            return;
        }
        // A pad on a silkscreen, paste, mask or mechanical layer is a plain filled shape there;
        // `Pad.copper` holds copper layers only.
        let face = PadCopper {
            shape: pad.shape.clone(),
            size: pad.size,
            offset: Point::ZERO,
        };
        self.pad_artwork(&pad, copper.from, &face);
    }

    /// Adds `face`, which has the place of a pad, as a filled shape on a layer.
    fn pad_artwork(&mut self, pad: &Pad, layer: Layer, face: &PadCopper) {
        for polygon in pad.placed_polygons(face, 0) {
            self.board.graphics.push(Graphic {
                clear: false,
                keepout: None,
                layer,
                shape: Shape::Polygon(polygon),
                stroke: Stroke::default(),
                filled: true,
                component: pad.component,
                net: pad.net,
                id: None,
            });
        }
    }

    fn text(&mut self, b: &[u8], s: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let Head {
            layer: layer_b,
            component,
            ..
        } = self.head(&mut c, fixed);
        c.skip(4);
        let position = self.pt(c.i32(), c.i32());
        let height = units(i64::from(c.i32()));
        let _stroke_font = c.u16();
        let rotation = c.f64();
        let mirrored = c.u8() != 0;
        let stroke_width = units(i64::from(c.i32()));
        let is_comment = c.u8() != 0;
        let is_designator = c.u8() != 0;
        c.skip(1);
        let mut font_kind = c.u8();
        // Records of 230 bytes or more store the font type again at byte 160, and that copy
        // wins (KiCad's ATEXT6); 2 there is a barcode (AP5-2).
        if let Some(&kind) = b.get(160).filter(|_| b.len() >= 230) {
            font_kind = kind;
        }
        let bold = c.u8() != 0;
        let italic = c.u8() != 0;
        let font_name = utf16_z(c.bytes(64));
        c.seek(110);
        // Altium inverts TrueType text only.
        let inverted = c.u8() != 0 && font_kind == 1;
        let inverted_border = units(i64::from(c.i32()));
        let wide_index = c.u32();
        let frame = text_frame(b, inverted, inverted_border);
        // Since AD 19 each text also stores its autosized box; the glyphs are stretched to
        // fill it, less the pen and any inverted border on both sides. A text frame is drawn by
        // the user instead and holds the text at its justification, unstretched.
        let box_width = if b.len() >= 128 && frame.is_none() {
            c.seek(124);
            units(i64::from(c.i32()))
        } else {
            0
        };
        let v7 = (b.len() >= 230).then(|| {
            c.seek(226);
            c.u32()
        });
        // Multi-Layer text is copied to every copper layer (AP5-7). (An unmapped layer is
        // counted by `place`.)
        let Some(placement) = self.place("text", layer_b, v7) else {
            return;
        };
        let layers = self.layers_of(&placement);
        let wide = self
            .wide_strings
            .get(&wide_index)
            .filter(|w| !w.is_empty() && b.len() >= 119);
        // Many texts can name one long string: weigh it before copying it.
        let bytes = wide.map_or(s.len(), String::len);
        if bytes > MAX_TEXT {
            self.limits.texts.refused += 1;
            return;
        }
        if !self.limits.texts.take(bytes * layers.len()) {
            return;
        }
        let mut content = wide
            .cloned()
            .unwrap_or_else(|| Cursor::new(s).pascal_string());
        content = content.replace("\r\n", "\n");
        let role = if is_designator {
            TextRole::Designator
        } else if is_comment {
            TextRole::Value
        } else {
            TextRole::Plain
        };
        let literal = !content.trim().is_empty()
            && !content.trim().starts_with(['.', '='])
            && !content.contains("'.");
        if role == TextRole::Value
            && let Some(ci) = component
            && literal
            && self.board.components[ci].value.is_empty()
        {
            self.board.components[ci].value.clone_from(&content);
        }
        // Components6 stores the logical schematic name. On a multi-channel board
        // the actual physical designator is the concrete Texts6 designator string.
        if role == TextRole::Designator
            && let Some(ci) = component
            && literal
        {
            self.board.components[ci].designator.clone_from(&content);
        }
        // A TrueType text's height is its whole cell (ascent plus descent); the model keeps
        // the cap height. Altium sets the em at about 0.895 of the cell.
        let height = if font_kind == 1 {
            // The same family table the drawing divides by, so the em it rebuilds is Altium's.
            let cap = FontFamily::from_name(&font_name).cap_ratio();
            (height as f64 * 0.895 * cap).round() as Coord
        } else {
            height
        };
        let style = TextStyle {
            height,
            width: 0,
            thickness: if font_kind == 0 { stroke_width } else { 0 },
            font: (font_kind == 1).then_some(font_name),
            bold,
            italic,
            h_align: HAlign::Left,
            v_align: VAlign::Bottom,
            mirrored,
            color: None,
            metrics: TextMetrics::Altium,
            fit_width: if font_kind == 0 && box_width > 0 {
                (box_width - 2 * (stroke_width + if inverted { inverted_border } else { 0 })).max(0)
            } else {
                0
            },
            ..TextStyle::default()
        };
        let visible = match (role, component) {
            (TextRole::Designator, Some(ci)) => self.component_visibility[ci].designator,
            (TextRole::Value, Some(ci)) => self.component_visibility[ci].comment,
            _ => true,
        };
        let texts = layers.into_iter().map(|layer| BoardText {
            layer,
            text: Text {
                text: content.clone(),
                position,
                rotation,
                style: style.clone(),
                visible,
            },
            role,
            component,
            knockout: inverted,
            frame,
            id: None,
        });
        if font_kind != 2 {
            self.board.texts.extend(texts);
        } else if visible {
            let barcode = Barcode::new(b, texts.collect());
            self.barcodes.push(barcode);
        }
    }

    /// Resolves the special strings in ordinary texts.
    fn resolve_texts(&mut self, file: &str, params: Option<&crate::parameters::Parameters>) {
        // Many texts can print one long name: weigh the results group by group.
        let mut texts = std::mem::take(&mut self.board.texts).into_iter();
        let mut resolved = Vec::with_capacity(texts.len());
        while texts.len() > 0 {
            let group = texts.by_ref().take(64).collect();
            resolved.extend(self.resolve_group(group, file, params));
        }
        self.board.texts = resolved;
    }

    fn resolve_barcodes(&mut self, file: &str, params: Option<&crate::parameters::Parameters>) {
        for mut barcode in std::mem::take(&mut self.barcodes) {
            barcode.texts = self.resolve_group(barcode.texts, file, params);
            let drawn = barcode.texts.iter().filter(|t| self.barcode(&barcode, t));
            if drawn.count() < barcode.texts.len() {
                self.skip_unsupported("barcode(s) with text the symbology cannot encode", 1);
            }
        }
    }

    /// Reads `Dimensions6`: each record is two bytes and a property block (KiCad's
    /// `ADIMENSION6`). Linear dimensions (`DIMENSIONKIND=1`) are drawn as ordinary artwork on
    /// their layer (AP5-5): extension lines from `REFERENCE0POINT` / `REFERENCE1POINT` to the
    /// dimension line through `X1/Y1`, the dimension line with an open arrow head at each end
    /// (`ARROWSIZE` long, `LINEWIDTH` wide) and the value text at `TEXT1X/Y`
    /// at `TEXT1ANGLE` (`TEXTPREFIX`, the measured distance in `TEXTDIMENSIONUNIT` to
    /// `TEXTPRECISION` places,
    /// `TEXTSUFFIX`). Other kinds are counted as unsupported.
    fn dimensions(&mut self, data: &[u8]) {
        let mut c = Cursor::new(data);
        while c.remaining() >= 6 {
            c.skip(2);
            let mut p = Props::parse(c.block());
            if p.is_empty() {
                continue;
            }
            prefer_unicode(&mut p);
            if p.int("DIMENSIONKIND") != Some(1) || !self.linear_dimension(&p) {
                self.skip_unsupported("dimension(s)", 1);
            }
        }
    }

    /// Draws one linear dimension; `false` when it cannot be drawn.
    fn linear_dimension(&mut self, p: &Props) -> bool {
        let v7 = p
            .get("LAYER_V7")
            .filter(|name| mechanical_number(name).is_some_and(|k| k > 16));
        let Some(layer) = self.layer_by_name(v7.unwrap_or(p.str("LAYER"))) else {
            return false;
        };
        if p.int("REFERENCES_COUNT") != Some(2) {
            return false;
        }
        let r0 = self.mil_pt(p, "REFERENCE0POINTX", "REFERENCE0POINTY");
        let r1 = self.mil_pt(p, "REFERENCE1POINTX", "REFERENCE1POINTY");
        let at = self.mil_pt(p, "X1", "Y1");
        let f = |q: Point| [q.x as f64, q.y as f64];
        let (r0f, r1f) = (f(r0), f(r1));
        // `X1/Y1` is the dimension line's end above `REFERENCE0POINT`. The other end is above
        // the foot of `REFERENCE1POINT` on the base line through `REFERENCE0POINT`,
        // perpendicular to that offset (KiCad `HelperParseDimensions6Linear`).
        let offset = [at.x as f64 - r0f[0], at.y as f64 - r0f[1]];
        let offset_len = offset[0].hypot(offset[1]);
        let (foot, dim_start, dim_end) = if offset_len > 0.0 {
            let n = [-offset[1] / offset_len, offset[0] / offset_len];
            let t = (r1f[0] - r0f[0]) * n[0] + (r1f[1] - r0f[1]) * n[1];
            let foot = [r0f[0] + n[0] * t, r0f[1] + n[1] * t];
            (foot, f(at), [foot[0] + offset[0], foot[1] + offset[1]])
        } else {
            (r1f, r0f, r1f)
        };
        let distance = (foot[0] - r0f[0]).hypot(foot[1] - r0f[1]);
        let width = p.length("LINEWIDTH").unwrap_or(10 * 25_400);
        let arrow = p.length("ARROWSIZE").unwrap_or(60 * 25_400) as f64;
        let to_point = |q: [f64; 2]| Point::from_f64(q[0], q[1]);
        let nm_per_unit = match p.str("TEXTDIMENSIONUNIT") {
            "Mils" => 25_400.0,
            "Inches" => 25_400_000.0,
            "Centimeters" => 10_000_000.0,
            _ => 1_000_000.0,
        };
        let precision = p
            .int("TEXTPRECISION")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(2)
            .min(9);
        let value = format!(
            "{}{:.*}{}",
            p.str("TEXTPREFIX"),
            precision,
            distance / nm_per_unit,
            p.str("TEXTSUFFIX")
        );
        let height = p.length("TEXTHEIGHT").unwrap_or(10 * 25_400);
        let thickness = p.length("TEXTLINEWIDTH").unwrap_or(6 * 25_400);
        let position = self.mil_pt(p, "TEXT1X", "TEXT1Y");
        // `ANGLE` is that of the dimension: a line drawn from right to left has 180° there and
        // upright text.
        let angle = p.float("TEXT1ANGLE").or_else(|| p.float("ANGLE"));
        let rotation = normalize_degrees(angle.unwrap_or(0.0));
        // The dimension line leaves out its text and `TEXTGAP` at either end of it.
        let half_width = stroke_width(&value) * height as f64 / 2.0;
        let half_height = height as f64 / 2.0;
        let gap = p.length("TEXTGAP").unwrap_or(10 * 25_400) as f64;
        let middle = (position + to_point([half_width, half_height])).rotated(position, rotation);
        let text_box = TextBox {
            centre: (middle.x as f64, middle.y as f64),
            half: (half_width + gap, half_height),
            angle: rotation,
        };
        let mut lines = Vec::new();
        if offset_len > 0.0 {
            lines.push((r0, to_point(dim_start)));
            lines.push((r1, to_point(dim_end)));
        }
        lines.extend(text_box.outside(to_point(dim_start), to_point(dim_end)));
        let along = [dim_end[0] - dim_start[0], dim_end[1] - dim_start[1]];
        let len = along[0].hypot(along[1]);
        if len > 0.0 && arrow > 0.0 {
            // Each head points out of the dimension line at its end, its barbs 20° off it.
            let (sin, cos) = 20f64.to_radians().sin_cos();
            for (tip, dir) in [
                (dim_start, [along[0] / len, along[1] / len]),
                (dim_end, [-along[0] / len, -along[1] / len]),
            ] {
                for sign in [1.0, -1.0] {
                    let barb = [
                        dir[0] * cos - sign * dir[1] * sin,
                        sign * dir[0] * sin + dir[1] * cos,
                    ];
                    lines.push((
                        to_point(tip),
                        to_point([tip[0] + barb[0] * arrow, tip[1] + barb[1] * arrow]),
                    ));
                }
            }
        }
        for (start, end) in lines {
            self.board.graphics.push(Graphic {
                clear: false,
                keepout: None,
                layer,
                shape: Shape::Line { start, end },
                stroke: Stroke {
                    width,
                    ..Stroke::default()
                },
                filled: false,
                component: None,
                net: None,
                id: None,
            });
        }
        self.board.texts.push(BoardText {
            layer,
            text: Text {
                text: value,
                position,
                rotation,
                style: TextStyle {
                    height,
                    thickness,
                    bold: p.bool("BOLD"),
                    italic: p.bool("ITALIC"),
                    h_align: HAlign::Left,
                    v_align: VAlign::Bottom,
                    metrics: TextMetrics::Altium,
                    ..TextStyle::default()
                },
                visible: true,
            },
            role: TextRole::Plain,
            component: None,
            knockout: false,
            frame: None,
            id: None,
        });
        true
    }

    /// Resolves the special strings of a few texts, while the limit allows. The board lends its
    /// component names and layers to them.
    fn resolve_group(
        &mut self,
        group: Vec<BoardText>,
        file: &str,
        params: Option<&crate::parameters::Parameters>,
    ) -> Vec<BoardText> {
        let quota = &mut self.limits.resolved;
        if quota.left == 0 {
            quota.refused += 1;
            return group;
        }
        let kept = std::mem::replace(&mut self.board.texts, group);
        crate::parameters::board_texts(&mut self.board, file, params);
        let texts = std::mem::replace(&mut self.board.texts, kept);
        let bytes = texts.iter().map(|t| t.text.text.len()).sum::<usize>();
        quota.left = quota.left.saturating_sub(bytes);
        texts
    }

    /// Draws one text of a barcode as filled bars (AP5-2) that fill the record's rectangle,
    /// turned and mirrored with the text, less the margin on each side. `false` when the
    /// symbology cannot encode the text. A text past the limit is left out.
    fn barcode(&mut self, barcode: &Barcode, item: &BoardText) -> bool {
        let Text {
            text,
            position,
            rotation,
            style,
            ..
        } = &item.text;
        let &Barcode {
            size,
            margin,
            inverted,
            ..
        } = barcode;
        // Five bars a character at most, and those around the text. A refusal has its own report.
        if !self
            .limits
            .bars
            .take(text.len().saturating_add(4).saturating_mul(5))
        {
            return true;
        }
        let modules = if barcode.code128 {
            barcode::code128(text)
        } else {
            barcode::code39(text)
        };
        let Some(modules) = modules.filter(|_| size.0 > 0 && size.1 > 0) else {
            return false;
        };
        // The frame's own axes, as the drawing places a text frame: mirrored, then turned.
        let (sin, cos) = rotation.to_radians().sin_cos();
        let local = |x: f64, y: f64| {
            let x = if style.mirrored { -x } else { x };
            Point::from_f64(
                position.x as f64 + cos * x - sin * y,
                position.y as f64 + sin * x + cos * y,
            )
        };
        for polygon in barcode::polygons(&modules, size, margin, inverted) {
            let corners = |ring: &[[f64; 2]]| {
                let points: Vec<Point> = ring.iter().map(|&[x, y]| local(x, y)).collect();
                Contour::from_points(&points)
            };
            let polygon = Polygon {
                outline: corners(&polygon[0]),
                holes: polygon[1..].iter().map(|h| corners(h)).collect(),
            };
            self.board.graphics.push(Graphic {
                clear: false,
                keepout: None,
                layer: item.layer,
                shape: Shape::Polygon(polygon),
                stroke: Stroke::default(),
                filled: true,
                component: item.component,
                net: None,
                id: None,
            });
        }
        true
    }

    fn fill(&mut self, b: &[u8], fixed: Option<ComponentId>) {
        let mut c = Cursor::new(b);
        let head = self.head(&mut c, fixed);
        c.skip(4);
        let a = self.pt(c.i32(), c.i32());
        let b2 = self.pt(c.i32(), c.i32());
        let rotation = c.f64();
        let v7 = (b.len() >= 46).then(|| {
            c.seek(42);
            c.u32()
        });
        let restrictions = b.get(46).copied();
        let Some(placement) = self.place("fill", head.layer, v7) else {
            return;
        };
        let center = Point::new(i64::midpoint(a.x, b2.x), i64::midpoint(a.y, b2.y));
        let corners: Vec<Point> = [
            Point::new(a.x.min(b2.x), a.y.min(b2.y)),
            Point::new(a.x.max(b2.x), a.y.min(b2.y)),
            Point::new(a.x.max(b2.x), a.y.max(b2.y)),
            Point::new(a.x.min(b2.x), a.y.max(b2.y)),
        ]
        .iter()
        .map(|p| p.rotated(center, rotation))
        .collect();
        let polygon = Polygon::simple(Contour::from_points(&corners));
        if head.keepout() {
            self.keepout_zone(&head, restrictions, &placement, polygon);
            return;
        }
        self.openings(kind::FILL, &head, &Shape::Polygon(polygon.clone()), 0, true);
        for layer in self.layers_of(&placement) {
            self.board.graphics.push(Graphic {
                clear: false,
                keepout: None,
                layer,
                shape: Shape::Polygon(polygon.clone()),
                stroke: Stroke::default(),
                filled: true,
                component: head.component,
                net: head.net,
                id: None,
            });
        }
    }

    /// Adds the solder mask and paste openings `ExtendedPrimitiveInformation` stores for the
    /// current record: the primitive's own shape grown by the expansion, on the mask or paste
    /// layer of each outer copper side it is on. A line grows or shrinks its width; a filled
    /// shape is stroked with twice a positive expansion, which grows it with round corners, and
    /// inset by a negative one (its holes grow). An opening that collapses to nothing is
    /// dropped and counted.
    fn openings(&mut self, record: u8, head: &Head, shape: &Shape, width: Coord, filled: bool) {
        let Some(e) = self
            .expansions
            .get(&(record, self.primitive_index))
            .copied()
        else {
            return;
        };
        let sides: &[Side] = match head.layer {
            legacy::TOP => &[Side::Top],
            legacy::BOTTOM => &[Side::Bottom],
            legacy::MULTI_LAYER => &[Side::Top, Side::Bottom],
            _ => return,
        };
        for &side in sides {
            for (target, expansion) in [
                (Layer::SolderMask(side), e.mask),
                (Layer::SolderPaste(side), e.paste),
            ] {
                let Some(expansion) = expansion else { continue };
                let opening = if filled && expansion < 0 {
                    inset_shape(shape, -expansion).map(|shape| (shape, Stroke::default()))
                } else {
                    let stroke = if filled {
                        2 * expansion
                    } else {
                        width + 2 * expansion
                    };
                    (stroke > 0 || (filled && stroke == 0)).then(|| {
                        (
                            shape.clone(),
                            Stroke {
                                width: stroke,
                                ..Stroke::default()
                            },
                        )
                    })
                };
                let Some((shape, stroke)) = opening else {
                    self.collapsed_openings += 1;
                    continue;
                };
                self.board.graphics.push(Graphic {
                    clear: false,
                    keepout: None,
                    layer: target,
                    shape,
                    stroke,
                    filled,
                    component: head.component,
                    net: None,
                    id: None,
                });
            }
        }
    }

    /// A closed keep-out area becomes a keep-out zone with its restrictions on the layer it
    /// restricts ([`Layer::KeepOut`] for Multi-Layer: every copper layer).
    fn keepout_zone(
        &mut self,
        head: &Head,
        restrictions: Option<u8>,
        placement: &Placement,
        polygon: Polygon,
    ) {
        let Some(keepout) = self.keepout_rule(head, restrictions) else {
            return;
        };
        self.board.zones.push(Zone {
            settings: None,
            layer: keepout_layer(placement),
            net: None,
            outline: polygon.outline,
            fill: Vec::new(),
            priority: 0,
            keepout: Some(keepout),
            component: head.component,
            name: None,
            holes: polygon.holes,
            id: None,
        });
    }

    /// Reads the common head of region and body records: layer, net, polygon, component, holes
    /// and the property record.
    fn region_head<'b>(
        &self,
        b: &'b [u8],
        fixed: Option<ComponentId>,
    ) -> (Head, u16, Props, Cursor<'b>) {
        let mut c = Cursor::new(b);
        let head = self.head(&mut c, fixed);
        c.skip(5);
        let holes = c.u16();
        c.skip(2);
        let props = Props::parse(c.block());
        (head, holes, props, c)
    }

    fn region(&mut self, b: &[u8], fixed: Option<ComponentId>, shape_based: bool) {
        let (head, holes, props, mut c) = self.region_head(b, fixed);
        let Some(poly) = region_polygon(&mut c, holes, shape_based, &|x, y| self.pt(x, y)) else {
            self.skip_unsupported("region(s) without complete geometry", 1);
            return;
        };
        let kind = props.int("KIND").unwrap_or(0);
        if props.bool("ISBOARDCUTOUT") || kind == 3 {
            self.board.cutouts.push(poly.outline);
            return;
        }
        if kind == 1 {
            // A polygon cut-out only shapes the pour, whose stored fill already leaves it out.
            return;
        }
        if kind == 4 {
            // The model has no cavity.
            self.skip_unsupported("cavity region(s)", 1);
            return;
        }
        // The legacy byte saturates at Mechanical 16; `V7_LAYER` names a higher mechanical
        // layer, which may map to a role (courtyard, assembly, board shape) (A4-1).
        let v7 = props
            .get("V7_LAYER")
            .and_then(mechanical_number)
            .filter(|k| (17..=0xFFFF).contains(k))
            .map(|k| 0x0102_0000 + k);
        let placement = self.place("region", head.layer, v7);
        let Some(placement) = placement else { return };
        if kind == 2 {
            // A dashed outline: a design aid drawn as an unfilled outline, 0.1 mm wide (AP5-9).
            for layer in self.layers_of(&placement) {
                self.board.graphics.push(Graphic {
                    clear: false,
                    keepout: None,
                    layer,
                    shape: Shape::Polygon(poly.clone()),
                    stroke: Stroke {
                        width: 100_000,
                        dash: ecad_model::geometry::Dash::Dash,
                        ..Stroke::default()
                    },
                    filled: false,
                    component: head.component,
                    net: None,
                    id: None,
                });
            }
            return;
        }
        if head.keepout() {
            let restrictions = props
                .int("KEEPOUTRESTRICTIONS")
                .and_then(|r| u8::try_from(r).ok());
            self.keepout_zone(&head, restrictions, &placement, poly);
            return;
        }
        self.openings(kind::REGION, &head, &Shape::Polygon(poly.clone()), 0, true);
        if let Placement::One(layer) = placement
            && head.polygon != 0xFFFF
            && let Some(info) = self.polygons.get(usize::from(head.polygon))
            && info.zone != usize::MAX
            && info.layer == Some(layer)
        {
            self.board.zones[info.zone].fill.push(poly);
            return;
        }
        for layer in self.layers_of(&placement) {
            // Everything drawn on an Altium plane layer is a void (CONTRACT D6), so a region
            // there that is no split-plane piece is stored like a fill: void artwork.
            if layer.is_copper() && !self.board.negative_planes.contains(&layer) {
                self.board.zones.push(Zone {
                    settings: None,
                    layer,
                    net: head.net,
                    outline: poly.outline.clone(),
                    fill: vec![poly.clone()],
                    priority: 0,
                    keepout: None,
                    component: head.component,
                    name: None,
                    holes: poly.holes.clone(),
                    id: None,
                });
            } else {
                self.board.graphics.push(Graphic {
                    clear: false,
                    keepout: None,
                    layer,
                    shape: Shape::Polygon(poly.clone()),
                    stroke: Stroke::default(),
                    filled: true,
                    component: head.component,
                    net: head.net,
                    id: None,
                });
            }
        }
    }

    fn body(&mut self, b: &[u8], fixed: Option<ComponentId>, shape_based: bool) {
        let (head, _holes, props, mut c) = self.region_head(b, fixed);
        let Some(component) = head.component else {
            // The model has 3D models only on components.
            self.skip_unsupported("free 3D body(ies) without a component", 1);
            return;
        };
        let outline = if shape_based {
            shape_vertices(&mut c, &|x, y| self.pt(x, y)).unwrap_or_default()
        } else {
            float_vertices(&mut c, &|x, y| self.pt(x, y)).unwrap_or_default()
        };
        let model_type = props.int("MODEL.MODELTYPE").unwrap_or(0);
        // An embedded model needs no points, and a cylinder or sphere only for its centre.
        let centred = matches!(model_type, 2 | 3)
            && props.length("MODEL.2D.X").is_some()
            && props.length("MODEL.2D.Y").is_some();
        if model_type != 1 && !centred && outline.is_empty() {
            self.skip_unsupported("3D body(ies) without complete geometry", 1);
            return;
        }
        let embedded = if model_type == 1
            && let Some(model) = self.models.get_mut(props.str("MODELID"))
        {
            // Many bodies can name one model with a long name.
            if !self.limits.texts.take(model.props.str("NAME").len()) {
                return;
            }
            let embedded = model.get(&mut self.limits.models);
            if fixed.is_some() && model.checksum_mismatch(&props) {
                self.step_conflicts += 1;
            }
            Some(embedded)
        } else {
            None
        };
        let comp = &self.board.components[component];
        let opacity = props.float("BODYOPACITY3D").unwrap_or(1.0);
        let color = props.color("BODYCOLOR3D");
        let model = if model_type == 1 {
            let (name, data) = embedded.unwrap_or_else(|| {
                (
                    unicode_value(&props, "MODEL.NAME").unwrap_or_default(),
                    None,
                )
            });
            // MODEL.2D coordinates are absolute. Omitted axes inherit the
            // owner's placement instead of moving every model to file zero.
            let owner = comp.position + self.origin;
            let at = Point::new(
                props.length("MODEL.2D.X").unwrap_or(owner.x),
                props.length("MODEL.2D.Y").unwrap_or(owner.y),
            );
            // CONTRACT D1: the frame is Rz(rotation) on top and Rz(rotation)·Rx(180°) on the
            // bottom, so a bottom offset has its local Y negated.
            let local = (at - owner).rotated(Point::ZERO, -comp.rotation);
            let local = if comp.side == Side::Bottom {
                Point::new(local.x, -local.y)
            } else {
                local
            };
            let dz = props.length("MODEL.3D.DZ").unwrap_or(0);
            let (rotation, z, through) = body_rotation(&props, comp.rotation, comp.side, dz);
            if through {
                let index = comp.models.len();
                self.through_bodies.push((component, index));
            }
            let source = match data {
                Some(data) => ModelSource::Embedded {
                    name: name.clone(),
                    data,
                },
                None => ModelSource::Path { path: name.clone() },
            };
            Model3d {
                source,
                format: ModelFormat::from_path(&name),
                offset: Point3 {
                    x: local.x,
                    y: local.y,
                    z,
                },
                rotation,
                scale: [1.0; 3],
                opacity,
                visible: true,
            }
        } else {
            let (outline, standoff, height) = if model_type == 2 || model_type == 3 {
                // A cylinder or sphere: the point list is only its bounding box. The body is a
                // circle at `MODEL.2D.X/Y` from the standoff up by the cylinder's height or the
                // sphere's diameter (AP5-3, KiCad `altium_pcb.cpp` 3143-3162).
                let (radius, span) = if model_type == 2 {
                    (
                        props.length("MODEL.CYLINDER.RADIUS").unwrap_or(0),
                        props.length("MODEL.CYLINDER.HEIGHT").unwrap_or(0),
                    )
                } else {
                    let r = props.length("MODEL.SPHERE.RADIUS").unwrap_or(0);
                    (r, 2 * r)
                };
                if radius <= 0 || span <= 0 {
                    self.skip_unsupported("cylinder or sphere 3D body(ies) without a size", 1);
                    return;
                }
                if model_type == 3 {
                    self.sphere_bodies += 1;
                } else if ["MODEL.3D.ROTX", "MODEL.3D.ROTY"].iter().any(|key| {
                    // Half a turn puts the cylinder upright again.
                    let tilt = props.float(key).unwrap_or(0.0).rem_euclid(180.0);
                    (1.0..=179.0).contains(&tilt)
                }) {
                    self.tilted_cylinders += 1;
                }
                let standoff = props.length("STANDOFFHEIGHT").unwrap_or(0);
                // Without a stored centre, the centre of the bounding box.
                let center = if centred {
                    self.mil_pt(&props, "MODEL.2D.X", "MODEL.2D.Y")
                } else {
                    outline.bbox().center()
                };
                (Contour::circle(center, radius), standoff, standoff + span)
            } else {
                let standoff = props
                    .length("MODEL.EXTRUDED.MINZ")
                    .or_else(|| props.length("STANDOFFHEIGHT"))
                    .unwrap_or(0);
                let height = props
                    .length("MODEL.EXTRUDED.MAXZ")
                    .or_else(|| props.length("OVERALLHEIGHT"))
                    .unwrap_or(0);
                (outline, standoff, height)
            };
            let flipped = comp.side == Side::Bottom;
            if projected_bottom(&props, comp.side) != flipped {
                self.through_bodies.push((component, comp.models.len()));
            }
            Model3d {
                source: ModelSource::Extruded {
                    outline,
                    standoff,
                    height,
                    color,
                },
                format: ModelFormat::Extruded,
                offset: Point3::default(),
                rotation: [0.0; 3],
                scale: [1.0; 3],
                opacity,
                visible: true,
            }
        };
        self.board.components[component].models.push(model);
    }
}

impl Barcode {
    /// Reads the barcode fields of a text record: the rectangle (`i32` 124/128), the margin
    /// (`i32` 145/149), the code (byte 157: 0 Code 39, 1 Code 128) and the inversion (byte 159).
    fn new(b: &[u8], texts: Vec<BoardText>) -> Self {
        let mut c = Cursor::new(b);
        let mut length = |at: usize| {
            c.seek(at);
            units(i64::from(c.i32()))
        };
        Self {
            texts,
            size: (length(124), length(128)),
            margin: (length(145), length(149)),
            code128: b.get(157) == Some(&1),
            inverted: b.get(159).is_some_and(|&v| v != 0),
        }
    }
}

/// The rectangle of an inverted-rectangle text or a text frame (multi-line text box).
///
/// Layout after the wide-string index: byte 123 inverted rectangle, `i32` 124/128 rectangle width
/// and height, byte 132 justification (`ALTIUM_TEXT_POSITION`: 1 left-top, 2 left-centre,
/// 3 left-bottom, 4 centre-top … 9 right-bottom), `i32` 133 text offset. Records of 240 bytes or
/// more carry the frame flag at 230 and "border from the offset" at 231; older ones are frames
/// when the rectangle has a size. From 252 bytes, byte 240 says whether the justification is
/// valid; otherwise the text sits left-bottom.
fn text_frame(b: &[u8], inverted: bool, margin: Coord) -> Option<ecad_model::board::TextFrame> {
    if b.len() < 137 {
        return None;
    }
    let mut c = Cursor::new(b);
    c.seek(123);
    let inverted_rect = c.u8() != 0 && inverted;
    let width = units(i64::from(c.i32()));
    let height = units(i64::from(c.i32()));
    let justification = c.u8();
    let offset = units(i64::from(c.i32()));
    let (is_frame, offset_border) = if b.len() >= 240 {
        (b[230] != 0, b[231] != 0)
    } else {
        (width != 0 && height != 0, false)
    };
    if !(inverted_rect || is_frame) || width <= 0 || height <= 0 {
        return None;
    }
    let valid = b.len() >= 252 && b[240] != 0;
    let j = if valid && (1..=9).contains(&justification) {
        usize::from(justification - 1)
    } else {
        2 // left-bottom
    };
    Some(ecad_model::board::TextFrame {
        size: Size::new(width, height),
        border: if offset_border { offset } else { margin }.max(0),
        horizontal: [HAlign::Left, HAlign::Center, HAlign::Right][j / 3],
        vertical: [VAlign::Top, VAlign::Middle, VAlign::Bottom][j % 3],
    })
}

/// The solder mask over each side of a via: covered, or open with the exact opening diameter.
///
/// The record (KiCad's `AVIA6` layout) holds the tenting flags (`flags1` 0x20 top, 0x40 bottom),
/// the front expansion (i32 at 54), a manual flag (byte 66 & 2), "expansion from the hole edge"
/// (byte 67 & 1) and, when it is at least 246 bytes long, a back expansion (i32 at 242) unless
/// linked to the front (byte 241 & 1). The opening is the hole (from the hole edge) or the land
/// of that side, plus twice the expansion. A manual expansion is the via's own; otherwise the
/// record holds the value the board's rule gave it, and the hole-edge byte can be stale, so the
/// board's via mask rule (`rule_from_hole`) decides where the expansion is measured from. A
/// side is covered when its flag is set or when the opening is no wider than the hole: nothing
/// of the land shows. Short records carry only the flags; their opening is the land.
fn via_mask(
    b: &[u8],
    flags1: u8,
    drill: Coord,
    lands: [Option<Coord>; 2],
    rule_from_hole: bool,
) -> [ViaMask; 2] {
    let flags = [flags1 & 0x20 != 0, flags1 & 0x40 != 0];
    if b.len() <= 74 {
        // Old records only specify the tent flags, even if no land size was recorded.
        return [0, 1].map(|side| match lands[side] {
            Some(diameter) if !flags[side] => ViaMask::Open { diameter },
            _ => ViaMask::Covered,
        });
    }
    let open = |side: usize, from_hole: bool, expansion: Coord| {
        // A blind or buried via cannot open the mask on a face it does not reach,
        // even when an expansion is measured from the hole.
        let Some(land) = lands[side] else {
            return ViaMask::Covered;
        };
        if flags[side] {
            return ViaMask::Covered;
        }
        let base = if from_hole { drill } else { land };
        let opening = base.saturating_add(expansion.saturating_mul(2));
        if opening <= drill {
            ViaMask::Covered
        } else {
            ViaMask::Open { diameter: opening }
        }
    };
    let mut c = Cursor::new(b);
    c.seek(54);
    let front = units(i64::from(c.i32()));
    c.seek(66);
    let manual = c.u8() & 0x02 != 0;
    let from_hole = if manual {
        c.u8() & 0x01 != 0
    } else {
        rule_from_hole
    };
    let back = if b.len() >= 246 {
        c.seek(241);
        let linked = c.u8() & 0x01 != 0;
        let back = units(i64::from(c.i32()));
        if linked { front } else { back }
    } else {
        front
    };
    [open(0, from_hole, front), open(1, from_hole, back)]
}

/// The land diameter of a via on each copper layer that differs from its nominal `diameter`
/// (records over 74 bytes: pad mode at 74, 32 diameters from 75 indexed like pad stacks: 0 top,
/// N for Mid-Layer N, 31 bottom). Mode 1 (top, middle, bottom) uses entry 1 for every inner
/// layer; internal planes have no entry and keep the nominal land, as in KiCad's importer.
fn via_layer_diameters(
    b: &[u8],
    diameter: Coord,
    span: LayerSpan,
    layers: &[Face],
) -> Vec<(Layer, Coord)> {
    if b.len() < 75 + 32 * 4 {
        return Vec::new();
    }
    let mut c = Cursor::new(b);
    c.seek(74);
    let mode = c.u8();
    if mode == 0 {
        return Vec::new();
    }
    let by_index: [Coord; 32] = std::array::from_fn(|_| units(i64::from(c.i32())));
    let mut out = Vec::new();
    for &(layer, mid) in layers {
        if !span.contains(layer) {
            continue;
        }
        let index = if layer == Layer::TOP_COPPER {
            Some(0)
        } else if layer == Layer::BOTTOM_COPPER {
            Some(31)
        } else if mode == 1 {
            Some(1)
        } else {
            mid
        };
        if let Some(d) = index.map(|i| by_index[i])
            && d != diameter
        {
            out.push((layer, d));
        }
    }
    out
}

/// Whether a body is projected on the bottom of the board. Without the key it sits on its
/// component's side.
fn projected_bottom(props: &Props, side: Side) -> bool {
    props
        .int("BODYPROJECTION")
        .map_or(side == Side::Bottom, |p| p == 1)
}

/// The rotation of an embedded model body in its component's frame (CONTRACT D1), and its
/// height above the component's own surface.
///
/// Altium stores absolute angles: the body's world orientation is
/// `Rz(ROTZ − MODEL.2D.ROTATION)·Ry(ROTY)·Rx(ROTX)` for a body projected on the top side and
/// `Rz(MODEL.2D.ROTATION − ROTZ)·Rx(180°)·Ry(ROTY)·Rx(ROTX)` for one projected on the bottom
/// (`BODYPROJECTION=1`), whatever the component's angle. This returns the local rotation that
/// gives that world orientation inside `Rz(angle)` (top) or `Rz(angle)·Rx(180°)` (bottom). A body
/// projected on the side opposite its component hangs through the board: its height becomes
/// `−(thickness + DZ)`; this returns `−DZ` and `true`, and the caller subtracts the thickness
/// once it is known.
///
/// Older records without any angle keep the model aligned with its footprint.
fn body_rotation(props: &Props, angle: f64, side: Side, dz: Coord) -> ([f64; 3], Coord, bool) {
    let rotz = props.float("MODEL.3D.ROTZ");
    let rot2d = props.float("MODEL.2D.ROTATION");
    let (rotx, roty) = (
        props.float("MODEL.3D.ROTX").unwrap_or(0.0),
        props.float("MODEL.3D.ROTY").unwrap_or(0.0),
    );
    let flipped = side == Side::Bottom;
    let projected_bottom = projected_bottom(props, side);
    // Older records omit the absolute angle. Preserve footprint alignment
    // while still honouring an explicit opposite-side projection.
    if rotz.is_none() && rot2d.is_none() {
        return if flipped == projected_bottom {
            ([rotx, roty, 0.0], dz, false)
        } else {
            ([rotx + 180.0, -roty, 0.0].map(normalize_degrees), -dz, true)
        };
    }
    let spin = rotz.unwrap_or(0.0) - rot2d.unwrap_or(0.0);
    let (rotation, z) = match (flipped, projected_bottom) {
        // Rz(θ)·Rz(r2) = Rz(spin).
        (false, false) => ([rotx, roty, spin - angle], dz),
        // Rz(θ)·Rx(180)·Rz(r2) = Rz(θ − r2)·Rx(180) = Rz(−spin)·Rx(180).
        (true, true) => ([rotx, roty, angle + spin], dz),
        // Rz(θ)·L = Rz(−spin)·Rx(180)·Ry(a)·Rx(b) and Rx(180)·Ry(a) = Ry(−a)·Rx(180).
        (false, true) => ([rotx + 180.0, -roty, -spin - angle], -dz),
        // Rz(θ)·Rx(180)·L = Rz(spin)·Ry(a)·Rx(b), so L = Rz(θ − spin)·Rx(180)·Ry(a)·Rx(b).
        (true, false) => ([rotx + 180.0, -roty, angle - spin], -dz),
    };
    (
        rotation.map(normalize_degrees),
        z,
        flipped != projected_bottom,
    )
}

/// Reads `KIND<n>`, `VX<n>`, `VY<n>`, `CX<n>`, `CY<n>`, `R<n>`, `SA<n>`, `EA<n>` vertex lists
/// used by board outlines and polygon pours.
fn vertex_contour(p: &Props, pt: &dyn Fn(&Props, &str, &str) -> Point) -> Contour {
    let (mut kx, mut ky) = (Keys::default(), Keys::default());
    let mut verts = Vec::new();
    for i in 0.. {
        if !p.has(kx.at("VX", i, "").key("")) {
            break;
        }
        let v = pt(p, kx.key(""), ky.at("VY", i, "").key(""));
        let arc = (p.int(kx.at("KIND", i, "").key("")) == Some(1)).then(|| {
            (
                pt(p, kx.at("CX", i, "").key(""), ky.at("CY", i, "").key("")),
                p.length(kx.at("R", i, "").key("")).unwrap_or(0),
                p.float(kx.at("SA", i, "").key("")).unwrap_or(0.0),
                p.float(kx.at("EA", i, "").key("")).unwrap_or(0.0),
            )
        });
        verts.push((v, arc));
    }
    build_contour(&verts)
}

/// Builds numbered property keys such as `V9_STACK_LAYER3_NAME` or `VX12` in one reused
/// buffer instead of a new `String` per key.
#[derive(Default)]
struct Keys {
    buf: String,
    stem: usize,
}

impl Keys {
    /// Starts a family of keys: `prefix`, the number, then `infix`.
    fn at(&mut self, prefix: &str, index: impl std::fmt::Display, infix: &str) -> &mut Self {
        use std::fmt::Write as _;
        self.buf.clear();
        // Writing into a `String` cannot fail.
        let _ = write!(self.buf, "{prefix}{index}{infix}");
        self.stem = self.buf.len();
        self
    }

    /// The key of the current family ending in `suffix`.
    fn key(&mut self, suffix: &str) -> &str {
        self.buf.truncate(self.stem);
        self.buf.push_str(suffix);
        &self.buf
    }
}

/// An arc that starts at a contour vertex: `(center, radius, start, end)`, angles in degrees.
pub(crate) type VertexArc = (Point, Coord, f64, f64);

/// Builds a contour from vertices that may each start an arc `(center, radius, start, end)`.
/// The arc's end nearest the vertex is entered first. In a contour of several vertices, an
/// arc whose ends are within 1 µm or whose sweep is under 0.2° is a degenerate round vertex,
/// joined by straight lines as KiCad does (AP5-4); a lone round vertex is a whole circle.
pub(crate) fn build_contour(verts: &[(Point, Option<VertexArc>)]) -> Contour {
    // Shape-based regions store the closing vertex explicitly. It is not
    // a second corner of a one-arc circle, nor should an initial fillet be
    // traced again when its round-vertex record is repeated at the end.
    let verts = match verts {
        [first, .., last] if first == last || (first.0 == last.0 && last.1.is_none()) => {
            &verts[..verts.len() - 1]
        }
        _ => verts,
    };
    let mut points: Vec<PathSegment> = Vec::new();
    let mut start: Option<Point> = None;
    let mut cursor = Point::ZERO;
    let push_line = |to: Point,
                     points: &mut Vec<PathSegment>,
                     start: &mut Option<Point>,
                     cursor: &mut Point| {
        if start.is_none() {
            *start = Some(to);
        } else if *cursor != to {
            points.push(PathSegment::Line { to });
        }
        *cursor = to;
    };
    for (v, arc) in verts {
        match arc {
            Some((center, radius, sa, ea)) if *radius > 0 => {
                let at = |deg: f64| {
                    let (s, c) = deg.to_radians().sin_cos();
                    Point::from_f64(
                        center.x as f64 + *radius as f64 * c,
                        center.y as f64 + *radius as f64 * s,
                    )
                };
                let (a, b) = (at(*sa), at(*ea));
                let mut sweep = normalize_degrees(ea - sa);
                let short = a.distance(b) < 1_000.0 || sweep < 0.2;
                let (from, to) = if v.distance(a) <= v.distance(b) {
                    (a, b)
                } else {
                    (b, a)
                };
                if short && verts.len() > 1 {
                    push_line(from, &mut points, &mut start, &mut cursor);
                    push_line(to, &mut points, &mut start, &mut cursor);
                    continue;
                }
                if sweep == 0.0 {
                    sweep = 360.0;
                }
                let sweep = if from == a { sweep } else { -sweep };
                push_line(from, &mut points, &mut start, &mut cursor);
                points.push(PathSegment::Arc {
                    center: *center,
                    to,
                    sweep,
                });
                cursor = to;
            }
            _ => push_line(*v, &mut points, &mut start, &mut cursor),
        }
    }
    let Some(start) = start else {
        return Contour::default();
    };
    // The model's contour ends with a segment back to `start`. A vertex list that repeats its
    // first vertex already does; any other gets the closing edge.
    if points.last().map(PathSegment::end) != Some(start) {
        points.push(PathSegment::Line { to: start });
    }
    Contour {
        start,
        segments: points,
    }
}

/// The vertices and each of the hole rings must fit inside the record.
/// Closing a partial contour would invent a straight edge, and keeping an
/// outline after losing one of its holes could fill a copper clearance.
fn region_polygon(
    c: &mut Cursor<'_>,
    holes: u16,
    shape_based: bool,
    pt: &dyn Fn(i32, i32) -> Point,
) -> Option<Polygon> {
    let outline = if shape_based {
        shape_vertices(c, pt)?
    } else {
        float_vertices(c, pt)?
    };
    if outline.is_empty() || usize::from(holes) > c.remaining() / 4 {
        return None;
    }
    let mut polygon = Polygon::simple(outline);
    for _ in 0..holes {
        let hole = float_vertices(c, pt)?;
        if hole.segments.len() >= 3 {
            polygon.holes.push(hole);
        }
    }
    Some(polygon)
}

fn float_vertices(c: &mut Cursor<'_>, pt: &dyn Fn(i32, i32) -> Point) -> Option<Contour> {
    if c.remaining() < 4 {
        return None;
    }
    let n = c.u32() as usize;
    if n > 1_000_000 || n > c.remaining() / 16 {
        return None;
    }
    let pts: Vec<Point> = (0..n)
        .map(|_| pt(c.f64().round() as i32, c.f64().round() as i32))
        .collect();
    Some(Contour::from_points(&pts))
}

fn shape_vertices(c: &mut Cursor<'_>, pt: &dyn Fn(i32, i32) -> Point) -> Option<Contour> {
    let n = c.u32() as usize;
    // There are n edges and one repeated closing vertex.
    if n > 1_000_000 || n >= c.remaining() / 37 {
        return None;
    }
    let mut verts = Vec::with_capacity(n + 1);
    for _ in 0..=n {
        let round = c.u8() != 0;
        let v = pt(c.i32(), c.i32());
        let center = pt(c.i32(), c.i32());
        let radius = units(i64::from(c.i32()));
        let (sa, ea) = (c.f64(), c.f64());
        verts.push((v, round.then_some((center, radius, sa, ea))));
    }
    Some(build_contour(&verts))
}

#[cfg(test)]
mod inflate_tests {
    use super::inflate;

    /// `zlib.compress(b"Altium embedded model " * 20, 9)`.
    const Z: [u8; 35] = [
        120, 218, 115, 204, 41, 201, 44, 205, 85, 72, 205, 77, 74, 77, 73, 73, 77, 81, 200, 205,
        79, 73, 205, 81, 112, 28, 21, 29, 228, 162, 0, 127, 10, 160, 141,
    ];

    #[test]
    fn inflates_zlib_and_reports_broken_streams() {
        let want = b"Altium embedded model ".repeat(20);
        assert_eq!(inflate(&Z).as_deref(), Some(&want[..]));
        // Bytes after the end of the stream are ignored.
        let mut trailing = Z.to_vec();
        trailing.extend_from_slice(b"junk");
        assert_eq!(inflate(&trailing).as_deref(), Some(&want[..]));
        let mut bad_sum = Z;
        bad_sum[34] ^= 1;
        assert_eq!(inflate(&bad_sum), None, "bad checksum");
        assert_eq!(inflate(&Z[..20]), None, "truncated");
        assert_eq!(inflate(b"not zlib at all"), None);
        assert_eq!(inflate(&[]), None, "empty input");
    }
}

#[cfg(test)]
mod contour_tests {
    use super::{PathSegment, Point, build_contour};

    /// Nanometres in a mil.
    const MIL: i64 = 25_400;

    #[test]
    fn vertex_contours_always_close_on_their_start() {
        let p = |x, y| Point::new(x, y);
        for verts in [
            vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10)],
            vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10), p(0, 0)],
        ] {
            let list: Vec<_> = verts.iter().map(|&v| (v, None)).collect();
            let c = build_contour(&list);
            assert_eq!(c.segments.len(), 4, "{c:?}");
            assert_eq!(c.segments.last().map(PathSegment::end), Some(c.start));
        }
    }

    #[test]
    fn degenerate_round_vertices_are_straight() {
        // AP5-4: a round vertex whose arc has no sweep joins its neighbours with lines; a lone
        // round vertex is still a whole circle.
        let p = |x, y| Point::new(x * MIL, y * MIL);
        let verts = vec![
            (p(0, 0), None),
            (p(100, 0), Some((p(100, 10), 10 * MIL, 270.0, 270.0))),
            (p(100, 100), None),
            (p(0, 100), None),
        ];
        let c = build_contour(&verts);
        assert!(
            c.segments
                .iter()
                .all(|s| matches!(s, PathSegment::Line { .. })),
            "{c:?}"
        );
        assert_eq!(c.bbox().width(), 100 * MIL);
        let lone = build_contour(&[(p(10, 0), Some((p(0, 0), 10 * MIL, 0.0, 0.0)))]);
        assert_eq!(lone.bbox().width(), 20 * MIL);
    }
}

#[cfg(test)]
mod limit_tests {
    use super::{Quota, inflate_model};

    #[test]
    fn models_share_one_total() {
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&[7; 10_000], 9);
        let mut quota = Quota::new(25_000);
        let sizes: Vec<_> = (0..4)
            .map(|_| inflate_model(&z, &mut quota).map(|data| data.len()))
            .collect();
        assert_eq!(sizes, [Some(10_000), Some(10_000), None, None]);
        assert_eq!((quota.left, quota.refused), (0, 2));
        // A damaged stream is no limit, but its work counts.
        let mut quota = Quota::new(1_000_000);
        assert_eq!(inflate_model(&z[..z.len() / 2], &mut quota), None);
        assert_eq!(quota.refused, 0);
    }
}
