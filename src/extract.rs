//! Takes single symbols and footprints out of sheets and boards.

use std::collections::HashSet;

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, BoardText, Component, ComponentId, Graphic, ModelSource, Pad, PadShape, Via, Zone,
};
use ecad_model::geometry::{Contour, HAlign, Point, Polygon, Shape, normalize_degrees};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{Field, FieldRole, Pin, SchGraphic, SchSymbol};

use crate::compound::Compound;
use crate::library::{LibraryError, open_container};
use crate::sch::PlacedParts;

/// Which item of a design to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    /// The part with this designator, such as `U3`.
    Reference(&'a str),
    /// The part with this unique id, as [`SchSymbol::uid`] and [`Component::uid`] have it.
    Id(&'a str),
    /// A part with this library name, such as `RES`: of the symbol on a sheet, of the footprint on a board.
    Name(&'a str),
}

/// How to take an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtractOptions<'a> {
    /// The name in the library. `None` keeps the one the design has.
    pub name: Option<&'a str>,
    /// Keeps the comment and the parameters of a symbol. A sheet does not tell which of them are the
    /// placed part's own and which came from the library. Footprints have none.
    pub keep_fields: bool,
}

/// An item taken out of a design.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Extracted<T> {
    /// Its name in the library.
    pub name: String,
    /// The designator of the part it was taken from.
    pub reference: String,
    /// The item, as [`put_symbol`](crate::library::put_symbol) and
    /// [`put_footprint`](crate::library::put_footprint) take it.
    pub item: T,
    /// What the user should know: what was left out or changed (`altium.lib.*`), and what the reader of the
    /// sheet reports of the part.
    pub diagnostics: Vec<Diagnostic>,
}

/// How many parameters a note names.
const NAMED: usize = 8;

/// Refuses a designator that parts of different kinds have.
fn one_kind<T: Copy>(
    found: &[T],
    pick: Pick<'_>,
    kind: impl Fn(T) -> String,
) -> Result<T, LibraryError> {
    let (Pick::Reference(wanted) | Pick::Id(wanted) | Pick::Name(wanted)) = pick;
    let Some(&first) = found.first() else {
        return Err(LibraryError::Missing(wanted.to_owned()));
    };
    let own = kind(first);
    if found.iter().any(|&other| kind(other) != own) {
        return Err(LibraryError::Unsupported(format!(
            "different parts are named {wanted}: name the library item instead"
        )));
    }
    Ok(first)
}

fn name_of(options: &ExtractOptions<'_>, own: &str) -> Result<String, LibraryError> {
    let name = options.name.unwrap_or(own).trim();
    if name.is_empty() {
        return Err(LibraryError::NoName);
    }
    Ok(name.to_owned())
}

fn open_sheet(document: &[u8]) -> Result<PlacedParts, LibraryError> {
    PlacedParts::open(document).map_err(|_| LibraryError::WrongFile {
        expected: "schematic document",
    })
}

/// The first of each kind, in order.
fn first_of_each<T>(items: impl Iterator<Item = T>, kind: impl Fn(&T) -> String) -> Vec<T> {
    let mut known = HashSet::new();
    items
        .filter(|item| {
            let kind = kind(item);
            !kind.trim().is_empty() && known.insert(kind)
        })
        .collect()
}

/// Takes a symbol with all its parts out of the `.SchDoc` sheet `document`: at the origin, not turned or
/// mirrored, with the number of its designator replaced by `?`. It works without the library the symbol
/// came from, and gives what the sheet has. [`extract_symbols`] takes all of a sheet at once.
///
/// The designator is the one on the sheet, not that of a channel. A sheet keeps no copy of the library's
/// own comment and parameters, so they are left out and noted, unless `keep_fields` is set.
///
/// # Errors
/// When `document` is not a sheet, it has no such part, or the designator is that of different parts.
///
/// # Examples
///
/// ```
/// use altium_tools::library::{ExtractOptions, Pick, extract_symbol, put_symbol};
///
/// let sheet = std::fs::read("tests/samples/simple.SchDoc")?;
/// let pick = Pick::Name("Resistor - Standard");
/// let taken = extract_symbol(&sheet, pick, &ExtractOptions::default())?;
/// let library = put_symbol(None, &taken.item, false)?;
/// assert_eq!(library.item.pins.len(), 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn extract_symbol(
    document: &[u8],
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted<SchSymbol>, LibraryError> {
    let parts = open_sheet(document)?;
    let fits = |&i: &usize| match pick {
        Pick::Reference(reference) => parts.designator(i) == reference,
        Pick::Id(id) => parts.text(i, "UNIQUEID") == id,
        Pick::Name(name) => parts.text(i, "LIBREFERENCE") == name,
    };
    let found: Vec<usize> = parts.indices().filter(fits).collect();
    let part = one_kind(&found, pick, |i| parts.text(i, "LIBREFERENCE").to_owned())?;
    let name = name_of(options, parts.text(part, "LIBREFERENCE"))?;
    symbol_of(&parts, part, name, options.keep_fields)
}

/// Takes one symbol of each library name out of the `.SchDoc` sheet `document`, in the order in which the sheet
/// has them, each as [`extract_symbol`] does. The sheet is read once. Parts without a library name are left out.
///
/// # Errors
/// When `document` is not a sheet.
pub fn extract_symbols(
    document: &[u8],
    keep_fields: bool,
) -> Result<Vec<Extracted<SchSymbol>>, LibraryError> {
    let parts = open_sheet(document)?;
    let name = |part: &usize| parts.text(*part, "LIBREFERENCE").trim().to_owned();
    let kinds = first_of_each(parts.indices(), name).into_iter();
    kinds
        .map(|part| symbol_of(&parts, part, name(&part), keep_fields))
        .collect()
}

fn symbol_of(
    parts: &PlacedParts,
    part: usize,
    name: String,
    keep_fields: bool,
) -> Result<Extracted<SchSymbol>, LibraryError> {
    let mut diagnostics = Vec::new();
    let symbol = parts.symbol(part, &mut diagnostics);
    let missing = || LibraryError::Missing(name.clone());
    let mut symbol = symbol.ok_or_else(missing)?;
    let reference = symbol.designator.clone();
    bring_symbol_home(&mut symbol);
    for (code, text) in clear_symbol(&mut symbol, keep_fields) {
        diagnostics.push(Diagnostic::warning(code, text).about(&name));
    }
    symbol.lib_id.clone_from(&name);
    Ok(Extracted {
        name,
        reference,
        item: symbol,
        diagnostics,
    })
}

/// Takes out what belongs to the part and its place in the design. Gives the codes and texts of what is reported.
fn clear_symbol(symbol: &mut SchSymbol, keep_fields: bool) -> Vec<(&'static str, String)> {
    let mut notes = Vec::new();
    let numbered = symbol
        .designator
        .trim_end_matches(|c: char| c.is_ascii_digit());
    let designator = format!("{}?", numbered.trim_end_matches('?'));
    for field in &mut symbol.fields {
        if field.role == FieldRole::Reference && field.name == "Designator" {
            field.text.text.clone_from(&designator);
        }
    }
    symbol.designator = designator;
    symbol.uid = None;
    symbol.do_not_populate = false;
    // They name the library it came from.
    for key in ["DESIGNITEMID", "SOURCELIBRARYNAME", "LIBRARYPATH"] {
        symbol.properties.remove(key);
    }
    let is_parameter = |f: &Field| !f.name.is_empty() && f.name != "Designator";
    if keep_fields {
        // Expressions such as `=Value` stay as they are written.
        let comment = symbol.fields.iter().find(|f| f.name == "Comment");
        symbol.value = comment.map_or_else(String::new, |f| f.text.text.clone());
    } else {
        let mut left_out = Vec::new();
        symbol.fields.retain(|f| {
            if is_parameter(f) {
                symbol.properties.remove(&f.name);
                if !f.text.text.trim().is_empty() {
                    left_out.push(f.name.clone());
                }
            }
            !is_parameter(f)
        });
        symbol.value.clear();
        if !left_out.is_empty() {
            let more = left_out.len().saturating_sub(NAMED);
            left_out.truncate(NAMED);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            let text = format!(
                "left out the part's comment and parameters: {}{more}",
                left_out.join(", ")
            );
            notes.push(("altium.lib.fields-not-extracted", text));
        }
    }
    let pictures = symbol.images.len() + symbol.text_boxes.len();
    if pictures > 0 {
        symbol.images.clear();
        symbol.text_boxes.clear();
        let text = format!("left out {pictures} image(s) or text frame(s)");
        notes.push(("altium.lib.image-not-extracted", text));
    }
    notes
}

/// Puts the symbol at the origin, neither turned nor mirrored.
fn bring_symbol_home(symbol: &mut SchSymbol) {
    let (position, rotation) = (symbol.position, symbol.rotation);
    let (mirror_x, mirror_y) = (symbol.mirror_x, symbol.mirror_y);
    let mirrored = mirror_x != mirror_y;
    let point = |p: Point| {
        let Point { x, y } = p - position;
        let x = if mirror_y { x.saturating_neg() } else { x };
        let y = if mirror_x { y.saturating_neg() } else { y };
        Point::new(x, y).rotated(Point::ZERO, -rotation)
    };
    let direction = |angle: f64| {
        let angle = if mirror_x { -angle } else { angle };
        let angle = if mirror_y { 180.0 - angle } else { angle };
        turned(angle - rotation)
    };
    let graphics = |all: &mut Vec<SchGraphic>| {
        for g in all {
            g.shape = g.shape.mapped(point, -rotation, mirrored);
        }
    };
    let pins = |all: &mut Vec<Pin>| {
        for pin in all {
            pin.position = point(pin.position);
            pin.direction = direction(pin.direction);
        }
    };
    graphics(&mut symbol.graphics);
    pins(&mut symbol.pins);
    for unit in &mut symbol.other_units {
        graphics(&mut unit.graphics);
        pins(&mut unit.pins);
    }
    for Field { text, .. } in &mut symbol.fields {
        text.position = point(text.position);
        text.rotation = direction(text.rotation);
        if mirrored {
            // The text itself is not mirrored: it runs to the other side of its anchor.
            text.rotation = turned(text.rotation + 180.0);
            text.style.h_align = opposite(text.style.h_align);
        }
    }
    symbol.position = Point::ZERO;
    symbol.rotation = 0.0;
    symbol.mirror_x = false;
    symbol.mirror_y = false;
}

fn opposite(align: HAlign) -> HAlign {
    match align {
        HAlign::Left => HAlign::Right,
        HAlign::Center => HAlign::Center,
        HAlign::Right => HAlign::Left,
    }
}

/// Takes a footprint out of the `.PcbDoc` board `document`: at the origin, not turned, on the top side and
/// without nets. 3D models that the board embeds come along. It works without the library the footprint
/// came from, and gives what the board has. [`extract_footprints`] takes all of a board at once.
///
/// # Errors
/// When `document` is not a board, it has no such part, or the designator is that of different footprints.
///
/// # Examples
///
/// ```
/// use altium_tools::library::{ExtractOptions, Pick, extract_footprint, put_footprint};
///
/// let board = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let options = ExtractOptions { name: Some("C0603"), ..ExtractOptions::default() };
/// let taken = extract_footprint(&board, Pick::Name("CAPC1608X09L"), &options)?;
/// let library = put_footprint(None, &taken.item, &Default::default(), false)?;
/// assert_eq!(library.item.components[0].footprint, "C0603");
/// assert_eq!(library.item.pads.len(), 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn extract_footprint(
    document: &[u8],
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted<Board>, LibraryError> {
    let design = OpenBoard::new(document)?;
    let fits = |c: &Component| match pick {
        Pick::Reference(reference) => c.designator == reference,
        Pick::Id(id) => c.uid.as_deref() == Some(id),
        Pick::Name(name) => c.footprint == name,
    };
    let all = design.board.components.iter().enumerate();
    let found: Vec<(usize, &Component)> = all.filter(|(_, c)| fits(c)).collect();
    let (index, part) = one_kind(&found, pick, |(_, c)| c.footprint.clone())?;
    let name = name_of(options, &part.footprint)?;
    Ok(design.footprint(index, part, name))
}

/// Takes one footprint of each name out of the `.PcbDoc` board `document`, in the order in which the board has
/// them, each as [`extract_footprint`] does. The board is read once. Parts without a footprint name are left out.
///
/// # Errors
/// When `document` is not a board.
///
/// # Examples
///
/// ```
/// use altium_tools::library::{FootprintLibrary, extract_footprints};
///
/// let board = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let mut library = FootprintLibrary::new(&Default::default());
/// for taken in extract_footprints(&board)? {
///     library.put(&taken.item, false)?;
/// }
/// assert!(library.names().contains(&"CAPC1608X09L".to_owned()));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn extract_footprints(document: &[u8]) -> Result<Vec<Extracted<Board>>, LibraryError> {
    let design = OpenBoard::new(document)?;
    let parts = design.board.components.iter().enumerate();
    let name = |c: &Component| c.footprint.trim().to_owned();
    let kinds = first_of_each(parts, |(_, c)| name(c)).into_iter();
    Ok(kinds
        .map(|(index, part)| design.footprint(index, part, name(part)))
        .collect())
}

/// A board to take footprints from.
struct OpenBoard {
    board: Board,
    /// The component of each via.
    via_parts: Vec<Option<ComponentId>>,
    mechanical: Vec<[u8; 2]>,
}

impl OpenBoard {
    fn new(document: &[u8]) -> Result<Self, LibraryError> {
        const BOARD: &str = "board document";
        let unreadable = || LibraryError::WrongFile { expected: BOARD };
        let cf = open_container(document, BOARD)?;
        // As in a PcbLib, preserve component variables for the next placement.
        let read = crate::pcb::read_with_places("", &cf, None, None);
        let (design, places) = read.map_err(|_| unreadable())?;
        Ok(Self {
            board: design.board.ok_or_else(unreadable)?,
            via_parts: places.via_parts,
            mechanical: mechanical_pairs(&cf),
        })
    }

    fn footprint(&self, index: ComponentId, part: &Component, name: String) -> Extracted<Board> {
        let home = Home {
            part,
            copper: self.board.copper_layer_count,
            mechanical: &self.mechanical,
        };
        let mut item = home.footprint(&self.board, index, &name);
        let vias = self.board.vias.iter().zip(&self.via_parts);
        let vias = vias.filter(|(_, part)| **part == Some(index));
        item.vias = vias.map(|(via, _)| home.via(via)).collect();
        let single = home.unpaired(&item);
        let mut diagnostics = Vec::new();
        if !single.is_empty() {
            let text = format!(
                "the part is on the bottom, and drawings stay on layers that have no pair: {}",
                single.join(", ")
            );
            let note = Diagnostic::warning("altium.lib.layer-not-changed", text);
            diagnostics.push(note.about(&name));
        }
        Extracted {
            name,
            reference: part.designator.clone(),
            item,
            diagnostics,
        }
    }
}

/// The mechanical layers that belong together, one for each side.
fn mechanical_pairs(cf: &Compound<'_>) -> Vec<[u8; 2]> {
    let data = cf.stream("/Board6/Data").unwrap_or_default();
    let mut out = Vec::new();
    for record in crate::pcb::pcb_records(&data) {
        let layer = |i: usize, end: &str| {
            let name = record.get(&format!("MECHPAIR{i}{end}"))?;
            name.strip_prefix("MECHANICAL")?.parse().ok()
        };
        // Each layer is in one pair at most.
        let pairs =
            (0..usize::from(u8::MAX)).map_while(|i| Some([layer(i, "L1")?, layer(i, "L2")?]));
        out.extend(pairs);
    }
    out
}

/// The way of a part back to where its library had it.
struct Home<'a> {
    part: &'a Component,
    copper: u8,
    mechanical: &'a [[u8; 2]],
}

impl Home<'_> {
    fn is_over(&self) -> bool {
        self.part.side == Side::Bottom
    }

    fn point(&self, p: Point) -> Point {
        self.part.board_to_local(p)
    }

    /// The angle in the footprint of what has this one on the board.
    fn angle(&self, angle: f64) -> f64 {
        let own = angle - self.part.rotation;
        turned(if self.is_over() { -own } else { own })
    }

    fn layer(&self, layer: Layer) -> Layer {
        if !self.is_over() {
            return layer;
        }
        match layer {
            Layer::Copper(n) if n > 0 && n < u8::MAX => {
                Layer::Copper(self.copper.saturating_sub(1).saturating_sub(n))
            }
            Layer::Mechanical(n) => {
                let pair = self.mechanical.iter().find(|pair| pair.contains(&n));
                let other = pair.map_or(n, |&[a, b]| if a == n { b } else { a });
                Layer::Mechanical(other)
            }
            Layer::Copper(_)
            | Layer::Silkscreen(_)
            | Layer::SolderMask(_)
            | Layer::SolderPaste(_)
            | Layer::Adhesive(_)
            | Layer::Courtyard(_)
            | Layer::Fabrication(_)
            | Layer::BoardOutline
            | Layer::User(_)
            | Layer::KeepOut
            | Layer::Drill => layer.flipped(),
        }
    }

    /// The mechanical layers with drawings that could not change sides.
    fn unpaired(&self, item: &Board) -> Vec<String> {
        if !self.is_over() {
            return Vec::new();
        }
        let layers = item.graphics.iter().map(|g| g.layer);
        let layers = layers.chain(item.tracks.iter().map(|t| t.layer));
        let layers = layers.chain(item.zones.iter().map(|z| z.layer));
        let layers = layers.chain(item.texts.iter().map(|t| t.layer));
        let mut single: Vec<u8> = layers
            .filter_map(|layer| match layer {
                Layer::Mechanical(n) => Some(n),
                _ => None,
            })
            .filter(|n| !self.mechanical.iter().any(|pair| pair.contains(n)))
            .collect();
        single.sort_unstable();
        single.dedup();
        single.iter().map(|n| format!("Mechanical {n}")).collect()
    }

    fn contour(&self, contour: &Contour) -> Contour {
        contour.mapped(|p| self.point(p), self.is_over())
    }

    fn polygon(&self, polygon: &Polygon) -> Polygon {
        Polygon {
            outline: self.contour(&polygon.outline),
            holes: polygon.holes.iter().map(|h| self.contour(h)).collect(),
        }
    }

    /// The items of the component `index` as a footprint of this name.
    fn footprint(&self, board: &Board, index: ComponentId, name: &str) -> Board {
        let is_own = |component: Option<ComponentId>| component == Some(index);
        let shape =
            |shape: &Shape| shape.mapped(|p| self.point(p), -self.part.rotation, self.is_over());
        let mut out = Board {
            thickness: board.thickness,
            layers: board.layers.clone(),
            copper_layer_count: board.copper_layer_count,
            components: vec![self.component(name)],
            ..Board::default()
        };
        let pads = board.pads.iter().filter(|p| is_own(p.component));
        out.pads = pads.map(|p| self.pad(p)).collect();
        let tracks = board.tracks.iter().filter(|t| is_own(t.component));
        out.tracks = tracks
            .map(|t| {
                let mut t = t.clone();
                t.layer = self.layer(t.layer);
                t.shape = shape(&t.shape);
                t.net = None;
                t.component = Some(0);
                t
            })
            .collect();
        let graphics = board.graphics.iter().filter(|g| is_own(g.component));
        out.graphics = graphics
            .map(|g| Graphic {
                layer: self.layer(g.layer),
                shape: shape(&g.shape),
                component: Some(0),
                net: None,
                ..g.clone()
            })
            .collect();
        let zones = board.zones.iter().filter(|z| is_own(z.component));
        out.zones = zones
            .map(|z| Zone {
                layer: self.layer(z.layer),
                net: None,
                outline: self.contour(&z.outline),
                holes: z.holes.iter().map(|h| self.contour(h)).collect(),
                fill: z.fill.iter().map(|p| self.polygon(p)).collect(),
                component: Some(0),
                ..z.clone()
            })
            .collect();
        let texts = board.texts.iter().filter(|t| is_own(t.component));
        out.texts = texts.map(|t| self.text(t)).collect();
        out
    }

    fn component(&self, name: &str) -> Component {
        let mut models = self.part.models.clone();
        for model in &mut models {
            // Others are placed in the frame of the footprint already.
            if let ModelSource::Extruded { outline, .. } = &mut model.source {
                *outline = self.contour(outline);
            }
        }
        // The other descriptions are of the part.
        let described = self.part.properties.get("footprintdescription");
        let described = described.map(|d| ("description".to_owned(), d.clone()));
        Component {
            footprint: name.to_owned(),
            models,
            height: self.part.height,
            properties: described.into_iter().collect(),
            ..Component::default()
        }
    }

    fn text(&self, text: &BoardText) -> BoardText {
        let mut text = text.clone();
        text.layer = self.layer(text.layer);
        text.component = Some(0);
        text.text.position = self.point(text.text.position);
        text.text.rotation = self.angle(text.text.rotation);
        if self.is_over() {
            // To mirror about the axis along a text is to turn it by half and mirror it across.
            text.text.rotation = turned(text.text.rotation + 180.0);
            text.text.style.mirrored = !text.text.style.mirrored;
        }
        text
    }

    fn pad(&self, pad: &Pad) -> Pad {
        let mut pad = pad.clone();
        pad.component = Some(0);
        pad.net = None;
        pad.position = self.point(pad.position);
        pad.rotation = self.angle(pad.rotation);
        if !self.is_over() {
            return pad;
        }
        turn_over(&mut pad.shape);
        for (layer, copper) in &mut pad.layer_overrides {
            *layer = self.layer(*layer);
            turn_over(&mut copper.shape);
            copper.offset.y = copper.offset.y.saturating_neg();
        }
        pad.copper = pad.copper.map(|span| self.span(span));
        pad.mask.reverse();
        pad.paste.reverse();
        if let Some(drill) = &mut pad.drill {
            drill.offset.y = drill.offset.y.saturating_neg();
            drill.slot_rotation = turned(-drill.slot_rotation);
        }
        pad
    }

    fn span(&self, span: LayerSpan) -> LayerSpan {
        LayerSpan {
            from: self.layer(span.to),
            to: self.layer(span.from),
        }
    }

    fn via(&self, via: &Via) -> Via {
        let mut via = via.clone();
        via.net = None;
        via.position = self.point(via.position);
        if self.is_over() {
            via.span = self.span(via.span);
            for (layer, _) in &mut via.layer_diameters {
                *layer = self.layer(*layer);
            }
            via.mask.reverse();
            via.protection.plugged.reverse();
            via.protection.covered.reverse();
        }
        via
    }
}

/// An angle from 0 up to 360 degrees. A negative zero would be written with its sign.
fn turned(angle: f64) -> f64 {
    normalize_degrees(angle) + 0.0
}

/// Mirrors a pad's shape about its own X axis.
fn turn_over(shape: &mut PadShape) {
    match shape {
        PadShape::Chamfered { corners, .. } => {
            let [top_left, top_right, bottom_left, bottom_right] = *corners;
            *corners = [bottom_left, bottom_right, top_left, top_right];
        }
        PadShape::Trapezoid { delta } => delta.height = delta.height.saturating_neg(),
        PadShape::Custom { polygons } => {
            let over = |p: Point| Point::new(p.x, p.y.saturating_neg());
            for polygon in polygons {
                polygon.outline = polygon.outline.mapped(over, true);
                for hole in &mut polygon.holes {
                    *hole = hole.mapped(over, true);
                }
            }
        }
        PadShape::Circle
        | PadShape::Rect
        | PadShape::Oval
        | PadShape::RoundRect { .. }
        | PadShape::Octagon => {}
    }
}
