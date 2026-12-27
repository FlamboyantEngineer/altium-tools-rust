//! Board planning regions select a subset of the physical stack. The same
//! copper foil remains at one height wherever it crosses a stack boundary.

use ecad_model::board::StackRegion;
use i_overlay::core::{fill_rule::FillRule, overlay_rule::OverlayRule};
use i_overlay::float::single::SingleFloatOverlay;

use super::limits::{MAX_SUBSTACKS, Quota};
use super::{
    Board, Contour, Coord, Cursor, PcbReader, Point, Polygon, Props, StackEntry, StackMaterial,
    region_polygon,
};

pub(super) struct Row {
    /// Key prefix of the row's per-substack `CONTEXT` flags.
    pub context: String,
    /// The number in the keys of the row.
    pub index: usize,
    pub id: i64,
    pub substance: String,
    pub entry: StackEntry,
}

struct Profile {
    id: String,
    name: String,
    flex: bool,
    layers: Vec<StackEntry>,
    materials: Vec<String>,
    /// Structural thickness (copper, dielectric, adhesive, stiffener): the region's faces.
    thickness: Coord,
    /// Finished thickness: the structural layers plus the solder masks, `Board.thickness`.
    finished: Coord,
}

/// What a copy of one stack row counts for in the limit, in bytes.
fn weight(entry: &StackEntry, substance: &str) -> usize {
    size_of::<StackEntry>() + entry.name.len() + substance.len()
}

fn profiles(props: &Props, rows: &[Row], quota: &mut Quota) -> Vec<Profile> {
    let mut ids = Vec::new();
    for prefix in ["V9_SUBSTACK", "SUBSTACK", "LAYERSUBSTACK_V8_"] {
        let end = if prefix.ends_with('_') { "ID" } else { "_ID" };
        for (key, id) in props.iter() {
            if let Some(index) = key
                .strip_prefix(prefix)
                .and_then(|k| k.strip_suffix(end))
                .and_then(|i| i.parse::<usize>().ok())
                && !id.is_empty()
            {
                let base = key.strip_suffix("ID").unwrap_or(key);
                ids.push((index, base, id.to_ascii_uppercase()));
            }
        }
        if !ids.is_empty() {
            break;
        }
    }
    ids.sort_by_key(|row| row.0);
    quota.refused += ids.len().saturating_sub(MAX_SUBSTACKS);
    // Every substack looks at every row of the stack, whether it takes the row or not.
    let bytes = rows.iter().map(|r| weight(&r.entry, &r.substance)).sum();
    let mut out = Vec::new();
    for (_, prefix, id) in ids.iter().take(MAX_SUBSTACKS) {
        if !quota.take(bytes) {
            break;
        }
        let contexts: Vec<_> = rows
            .iter()
            .map(|row| {
                // V8 may separate the substack ID from the layer index
                // even when ordinary row fields have no separator.
                if row.context.starts_with("LAYER_V8_")
                    && let Some(value) = props.get(&format!("{}_{id}CONTEXT", row.context))
                {
                    return Some(value);
                }
                props.get(&format!("{}{id}CONTEXT", row.context))
            })
            .collect();
        let has_context = contexts.iter().any(Option::is_some);
        let members: std::collections::HashSet<_> =
            ["LAYERS", "LAYERIDS", "LAYER_IDS", "STACKLAYERS"]
                .iter()
                .find_map(|suffix| props.get(&format!("{prefix}{suffix}")))
                .unwrap_or_default()
                .split([',', ';'])
                .filter_map(|value| value.trim().parse::<i64>().ok())
                .collect();
        // Context flags are authoritative. Some documents instead enumerate
        // the physical layer IDs directly on the substack.
        if !has_context && members.is_empty() && ids.len() > 1 {
            continue;
        }
        let mut layers = Vec::new();
        let mut materials = Vec::new();
        let mut thickness = 0_i64;
        let mut masks = 0_i64;
        for (row, context) in rows.iter().zip(contexts) {
            let omitted = if has_context {
                context.is_some_and(|value| value.trim() == "1")
            } else {
                !members.is_empty() && !members.contains(&row.id)
            };
            if omitted {
                continue;
            }
            if row.entry.material.structural() {
                thickness = thickness.saturating_add(row.entry.thickness.max(0));
            } else if row.entry.material == StackMaterial::SolderMask {
                masks = masks.saturating_add(row.entry.thickness.max(0));
            }
            layers.push(row.entry.clone());
            materials.push(row.substance.clone());
        }
        if thickness > 0
            && layers
                .iter()
                .all(|l| !l.material.structural() || l.thickness >= 0)
            && layers.iter().any(|l| {
                l.material.structural() && l.material != StackMaterial::Copper && l.thickness > 0
            })
            && layers.iter().any(|l| l.material == StackMaterial::Copper)
        {
            out.push(Profile {
                id: id.clone(),
                name: props.str(&format!("{prefix}NAME")).to_owned(),
                flex: props.bool(&format!("{prefix}ISFLEX")),
                layers,
                materials,
                thickness,
                finished: thickness.saturating_add(masks),
            });
        }
    }
    out
}

/// The rows that the layers of a stack-up are from. A substack has some of the rows, in their order.
pub(super) fn places(stackup: &[StackEntry], rows: &[Row]) -> Vec<Option<super::StackPlace>> {
    let mut next = 0;
    let mut out = Vec::with_capacity(stackup.len());
    for entry in stackup {
        let same = |row: &Row| {
            let e = &row.entry;
            (e.layer, e.material, e.thickness, &e.name)
                == (entry.layer, entry.material, entry.thickness, &entry.name)
        };
        let found = rows.iter().skip(next).position(same).map(|i| i + next);
        next = found.map_or(next, |i| i + 1);
        out.push(found.map(|i| super::StackPlace {
            index: rows[i].index,
            id: rows[i].id,
        }));
    }
    out
}

fn height(stack: &Profile, reference: &Profile) -> Coord {
    let mut depth = 0;
    for layer in &stack.layers {
        if layer.material == StackMaterial::Copper
            && layer.layer.is_some()
            && let Some(index) = reference
                .layers
                .iter()
                .position(|other| other.layer == layer.layer)
        {
            let above: Coord = reference.layers[..index]
                .iter()
                .filter(|l| l.material.structural())
                .map(|l| l.thickness)
                .sum();
            return reference.thickness / 2 - above + depth;
        }
        if layer.material.structural() {
            depth += layer.thickness;
        }
    }
    stack.thickness / 2
}

impl PcbReader<'_, '_> {
    pub(super) fn read_stack_regions(&mut self, props: &Props, data: &[u8]) {
        for row in &mut self.source_stack {
            if let Some(layer) = row.entry.layer
                && let Some(actual) = self.board.stackup.iter().find(|e| e.layer == Some(layer))
            {
                row.entry.color = actual.color;
            }
        }
        let stacks = profiles(props, &self.source_stack, &mut self.limits.stacks);
        let Some(primary) = stacks.iter().find(|s| !s.flex).or_else(|| stacks.first()) else {
            return;
        };
        self.board.thickness = primary.finished;
        if stacks.len() == 1 && !primary.flex {
            // Even an unpartitioned board can omit stock laminates from
            // its selected profile. Use the same rows for the renderer's
            // foil depths and the thickness we just reported. The display
            // configuration can supply colours for absent coating rows.
            if primary.layers.len() != self.source_stack.len() {
                self.board.stackup.clone_from(&primary.layers);
                super::appearance::apply(&mut self.board, props);
            }
            return;
        }
        self.board.stackup = primary.layers.clone();
        let mut blocks = Cursor::new(data);
        while blocks.remaining() >= 5 {
            let kind = blocks.u8();
            let block = blocks.block();
            if kind != super::kind::REGION || block.len() < 26 {
                continue;
            }
            let (_, holes, props, mut c) = self.region_head(block, None);
            if !props.str("OBJECTKIND").eq_ignore_ascii_case("BoardRegion") {
                continue;
            }
            let Some(stack) = stacks
                .iter()
                .find(|s| s.id.eq_ignore_ascii_case(props.str("LAYERSTACKID")))
            else {
                self.skip_unsupported("board region(s) without a known layer stack", 1);
                continue;
            };
            // Snap both samples of a shared edge to a common 0.01 mil grid
            // before subtracting the board origin (254 nm per grid cell).
            let point = |x: i32, y: i32| {
                let snap = |v: i32| (f64::from(v) / 100.0).round() as Coord * 254;
                Point::new(snap(x), snap(y)) - self.origin
            };
            // `BoardRegions` always uses plain coordinate pairs, whatever `ISSHAPEBASED` says.
            let Some(polygon) = region_polygon(&mut c, holes, false, &point) else {
                self.skip_unsupported("board region(s) without complete geometry", 1);
                continue;
            };
            if polygon.outline.segments.len() < 3 || polygon.outline.signed_area().abs() < 1.0 {
                continue;
            }
            let rows = stack.layers.iter().zip(&stack.materials);
            let bytes = rows.map(|(entry, substance)| weight(entry, substance));
            if !self
                .limits
                .stacks
                .take(bytes.sum::<usize>() + stack.name.len())
            {
                continue;
            }
            let top = height(stack, primary);
            self.board.stack_regions.push(StackRegion {
                name: super::unicode_value(&props, "NAME").unwrap_or_default(),
                stack_name: stack.name.clone(),
                polygon,
                is_flex: stack.flex,
                layers: stack.layers.clone(),
                materials: stack.materials.clone(),
                top,
                bottom: top - stack.thickness,
            });
        }
        // A wholly flexible board can specify one stack without any
        // partition stream. Use the routed perimeter as the film boundary.
        if primary.flex && stacks.len() == 1 && data.is_empty() {
            let top = primary.thickness / 2;
            for outline in &self.board.outlines {
                self.board.stack_regions.push(StackRegion {
                    name: primary.name.clone(),
                    stack_name: primary.name.clone(),
                    polygon: Polygon {
                        outline: outline.clone(),
                        holes: Vec::new(),
                    },
                    is_flex: true,
                    layers: primary.layers.clone(),
                    materials: primary.materials.clone(),
                    top,
                    bottom: top - primary.thickness,
                });
            }
        }
        // Regions that did not fit would leave the board without a part of its perimeter.
        if self.limits.stacks.refused == 0 {
            recover_outline(&mut self.board);
        }
    }
}

// The planning outline can be a construction frame or just the active
// substack. Recover the perimeter only from complete, connected regions.
fn recover_outline(board: &mut Board) {
    if !board.stack_regions.iter().any(|r| r.is_flex)
        || !board.stack_regions.iter().any(|r| !r.is_flex)
    {
        return;
    }
    let ring = |c: &Contour, outer: bool| {
        let mut points: Vec<_> = c
            .flatten(200.0)
            .into_iter()
            .map(|p| [p.x as f64, p.y as f64])
            .collect();
        if (c.signed_area() > 0.0) != outer {
            points.reverse();
        }
        points
    };
    let areas: Vec<_> = board
        .stack_regions
        .iter()
        .map(|r| {
            let mut shape = vec![ring(&r.polygon.outline, true)];
            shape.extend(r.polygon.holes.iter().map(|h| ring(h, false)));
            shape
        })
        .collect();
    let empty: Vec<Vec<[f64; 2]>> = Vec::new();
    let union = areas.overlay(&empty, OverlayRule::Union, FillRule::NonZero);
    let [shape] = union.as_slice() else {
        return;
    };
    let Some(first) = shape.first().filter(|path| path.len() >= 3) else {
        return;
    };
    let inside = |p: Point| {
        let [x, y] = [p.x as f64, p.y as f64];
        first
            .iter()
            .zip(first.iter().cycle().skip(1))
            .fold(false, |hit, (&[ax, ay], &[bx, by])| {
                hit ^ ((ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax)
            })
    };
    if !board.pads.iter().all(|p| inside(p.position)) {
        return;
    }
    let contour = |ring: &Vec<[f64; 2]>| {
        Contour::from_points(
            &ring
                .iter()
                .map(|&[x, y]| Point::new(x.round() as Coord, y.round() as Coord))
                .collect::<Vec<_>>(),
        )
    };
    let outline = contour(first);
    let old = board.bbox();
    let new = outline.bbox();
    let old_area = old.width() as f64 * old.height() as f64;
    let new_area = new.width() as f64 * new.height() as f64;
    // Preserve a separately routed contour if it carries material changes.
    // When the two perimeters agree within the sampling tolerance, prefer
    // the regional vertices so adjacent foil and edge walls meet exactly.
    let authored = board
        .outlines
        .iter()
        .map(|c| c.signed_area().abs())
        .sum::<f64>();
    let assembled = outline.signed_area().abs();
    if !board.outlines.is_empty()
        && old_area <= new_area * 2.0
        && new_area <= old_area * 2.0
        && (authored - assembled).abs() > assembled * 0.001
    {
        return;
    }
    board.outlines = vec![outline];
    // A cut-out region can describe the same opening. The regions are on a 254 nm grid and
    // sample arcs, so allow 0.1 mil at each side and 1 % of the area.
    let measure = |c: &Contour| {
        let b = c.bbox();
        let sides = [b.min.x, b.min.y, b.max.x, b.max.y];
        (sides, c.signed_area().abs())
    };
    let known: Vec<_> = board.cutouts.iter().map(measure).collect();
    let holes = shape.iter().skip(1).map(contour).filter(|hole| {
        let (sides, area) = measure(hole);
        !known.iter().any(|(other, other_area)| {
            let near = sides.iter().zip(other).all(|(a, b)| (a - b).abs() <= 2_540);
            near && (area - other_area).abs() <= area * 0.01
        })
    });
    board.cutouts.extend(holes);
}
