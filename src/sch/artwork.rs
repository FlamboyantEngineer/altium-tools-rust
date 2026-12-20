//! Flag, trunk connector and label geometry in sheet coordinates.

use ecad_model::schematic::{HarnessConnector, HarnessEntry};

use super::{
    Color, Contour, Coord, Dash, Fill, HAlign, LabelShape, Point, Polygon, Props, SchGraphic,
    Shape, Sheet, SheetReader, Size, Stroke, Text, VAlign, len, mil, pt, raw_len, rec, units_sum,
    width_of,
};

pub(super) const BLACK: Color = Color::rgb(0, 0, 0);
const YELLOW: Color = Color::rgb(255, 255, 128);
const HARNESS_FILL: Color = Color::rgb(227, 235, 250);
const HARNESS_INK: Color = Color::rgb(71, 95, 139);
/// A port on a signal harness, as Altium draws it: pale blue with a thin slate border.
const HARNESS_PORT_FILL: Color = Color::rgb(213, 228, 255);
const HARNESS_PORT_INK: Color = Color::rgb(113, 128, 155);
/// The soft shadow Altium draws 10 mil below a harness port.
const HARNESS_PORT_SHADOW: Color = Color::rgba(119, 132, 156, 64);
/// A harness connector's brace and body when the record sets no colour.
const CONNECTOR_INK: Color = Color::rgb(143, 158, 201);
const CONNECTOR_FILL: Color = Color::rgb(246, 247, 249);

/// Decode line breaks, field separators and escaped tildes once. In particular, "~~1" is literal "~1".
pub(super) fn multiline(s: &str) -> String {
    let mut chars = s.chars().peekable();
    let mut out = String::with_capacity(s.len());
    while let Some(ch) = chars.next() {
        match ch {
            '~' if chars.next_if_eq(&'1').is_some() => out.push('\n'),
            '~' if chars.next_if_eq(&'2').is_some() => out.push('|'),
            '~' if chars.next_if_eq(&'~').is_some() => out.push('~'),
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Entries are located in hundred-mil steps with millionths in the Frac1 field, from the
/// corner and size of their `owner` (sheet symbol or harness connector). Each coordinate is
/// summed from the raw parts before one rounding, so it meets the wire Altium drew to it
/// (AS6-5).
pub(super) fn entry_anchor(owner: &Props, p: &Props) -> (Point, f64) {
    let d = (
        p.int("DISTANCEFROMTOP").unwrap_or(0).saturating_mul(10),
        p.int("DISTANCEFROMTOP_FRAC1").unwrap_or(0),
    );
    let (x, y) = (raw_len(owner, "LOCATION.X"), raw_len(owner, "LOCATION.Y"));
    let (w, h) = (raw_len(owner, "XSIZE"), raw_len(owner, "YSIZE"));
    let at = |px: &[((i64, i64), i64)], py: &[((i64, i64), i64)]| {
        Point::new(units_sum(px), units_sum(py))
    };
    match p.int("SIDE").unwrap_or(0) {
        1 => (at(&[(x, 1), (w, 1)], &[(y, 1), (d, -1)]), 180.0),
        2 => (at(&[(x, 1), (d, 1)], &[(y, 1)]), 270.0),
        3 => (at(&[(x, 1), (d, 1)], &[(y, 1), (h, -1)]), 90.0),
        _ => (at(&[(x, 1)], &[(y, 1), (d, -1)]), 0.0),
    }
}

fn poly(points: &[Point], ink: Color, fill: Color, width: Coord) -> SchGraphic {
    SchGraphic {
        shape: Shape::Polygon(Polygon::simple(Contour::from_points(points))),
        stroke: Stroke {
            width,
            color: Some(ink),
            dash: Dash::Solid,
            ..Stroke::default()
        },
        fill: Fill::Color(fill),
    }
}

/// Both sheet flags and regular ports use coordinates from the electrical contact
/// along the inward direction. The visible name need not start at that contact.
fn flag(
    text: &Text,
    p: &Props,
    shape: LabelShape,
    width: Coord,
    half: Coord,
    entry: bool,
) -> Vec<SchGraphic> {
    let harness = !p.str("HARNESSTYPE").trim().is_empty();
    let base = text.position;
    let at = |x: Coord, y: Coord| Point::new(base.x + x, base.y + y).rotated(base, text.rotation);
    let tip = if entry {
        mil(40.0)
    } else if harness {
        // Harness ports have 45 degree ends.
        half.min(width / 2)
    } else {
        (2 * half - mil(20.0)).max(mil(40.0)).min(width / 2)
    };
    let (start, end) = match (entry, shape) {
        // Harness entries and ports point both ways, whatever their I/O type.
        (_, _) if harness => (true, true),
        (true, LabelShape::Output) | (false, LabelShape::Input) => (true, false),
        (true, LabelShape::Input) | (false, LabelShape::Output) => (false, true),
        (_, LabelShape::Bidirectional | LabelShape::TriState) => (true, true),
        _ => (false, false),
    };
    let a = if start { tip } else { 0 };
    let b = if end { width - tip } else { width };
    let mut outline = vec![at(a, half), at(b, half)];
    if end {
        outline.push(at(width, 0));
    }
    outline.extend([at(b, -half), at(a, -half)]);
    if start {
        outline.push(at(0, 0));
    }
    // Ports and sheet entries have a hairline border (Altium's "Smallest" by default).
    let border = width_of(p.int("BORDERWIDTH").unwrap_or(0));
    if entry && harness {
        return vec![poly(&outline, HARNESS_INK, HARNESS_FILL, border)];
    }
    if harness {
        let drop = mil(10.0);
        let shadow: Vec<Point> = outline
            .iter()
            .map(|q| Point::new(q.x, q.y - drop))
            .collect();
        let mut under = poly(&shadow, HARNESS_PORT_SHADOW, HARNESS_PORT_SHADOW, 0);
        under.stroke.width = -1;
        vec![
            under,
            poly(&outline, HARNESS_PORT_INK, HARNESS_PORT_FILL, border),
        ]
    } else {
        vec![poly(
            &outline,
            p.color("COLOR").unwrap_or(BLACK),
            p.color("AREACOLOR").unwrap_or(YELLOW),
            border,
        )]
    }
}

pub(super) fn entry_flag(text: &Text, p: &Props, shape: LabelShape) -> Vec<SchGraphic> {
    flag(text, p, shape, mil(150.0), mil(40.0), true)
}

pub(super) fn port_flag(
    text: &Text,
    p: &Props,
    shape: LabelShape,
    width: Coord,
) -> Vec<SchGraphic> {
    if width <= 0 {
        return Vec::new();
    }
    let height = len(p, "HEIGHT");
    let half = if height > 0 { height / 2 } else { mil(50.0) };
    flag(text, p, shape, width, half, false)
}

impl SheetReader<'_, '_> {
    pub(super) fn harness_connector(&self, sheet: &mut Sheet, index: usize) {
        let p = &self.records[index];
        let origin = pt(p, "LOCATION");
        let size = Size::new(len(p, "XSIZE"), len(p, "YSIZE"));
        if size.width <= 0 || size.height <= 0 {
            return;
        }
        // Connectors keep their side in their own key; `SIDE` belongs to entries.
        let side = p.int("HARNESSCONNECTORSIDE").unwrap_or(0);
        let (depth, span) = match side {
            2 | 3 => (size.height, size.width),
            _ => (size.width, size.height),
        };
        let contact = len(p, "PRIMARYCONNECTIONPOSITION").clamp(0, span);
        let indent = mil(100.0).min(span / 8).min(depth / 3);
        let a = indent.min(contact / 2);
        let b = indent.min((span - contact) / 2);
        let xy = |u: Coord, v: Coord| {
            let (dx, dy) = match side {
                1 => (depth - u, v),
                2 => (v, u),
                3 => (v, depth - u),
                _ => (u, v),
            };
            Point::new(origin.x + dx, origin.y - dy)
        };
        let mut points = vec![xy(2 * indent, 0)];
        curve(&mut points, xy(indent, 0), xy(indent, a));
        points.push(xy(indent, contact - a));
        curve(&mut points, xy(indent, contact), xy(0, contact));
        curve(&mut points, xy(indent, contact), xy(indent, contact + b));
        points.push(xy(indent, span - b));
        curve(&mut points, xy(indent, span), xy(2 * indent, span));
        let mut body = points.clone();
        body.extend([xy(depth, span), xy(depth, 0)]);
        let ink = p.color("COLOR").unwrap_or(CONNECTOR_INK);
        let fill = p.color("AREACOLOR").unwrap_or(CONNECTOR_FILL);
        let mut body = poly(&body, fill, fill, 0);
        body.stroke.width = -1;
        sheet.graphics.push(body);
        // One brace line, as wide as a medium wire's third (about 10 mil on screen).
        sheet.graphics.push(SchGraphic {
            shape: Shape::Polyline { points },
            stroke: Stroke {
                width: mil(10.0),
                color: Some(ink),
                dash: Dash::Solid,
                ..Stroke::default()
            },
            fill: Fill::None,
        });
        let mut connector = HarnessConnector {
            position: xy(0, contact),
            harness_type: String::new(),
            entries: Vec::new(),
        };
        for &i in &self.children[index] {
            let child = &self.records[i];
            // Visibility changes the drawing only. Some saved libraries hide
            // every harness type, including those used across sheet boundaries.
            match self.kind(i) {
                rec::HARNESS_TYPE => connector.harness_type = child.str("TEXT").to_owned(),
                rec::HARNESS_ENTRY => connector.entries.push(HarnessEntry {
                    position: entry_anchor(p, child).0,
                    name: child.str("NAME").to_owned(),
                }),
                _ => {}
            }
            if child.bool("ISHIDDEN") {
                continue;
            }
            match self.kind(i) {
                rec::HARNESS_ENTRY => {
                    let (at, rotation) = entry_anchor(p, child);
                    let ink = child.color("TEXTCOLOR").unwrap_or(HARNESS_INK);
                    // A 20 mil dot in the entry's colour marks where its wire lands.
                    sheet.graphics.push(SchGraphic {
                        shape: Shape::Circle {
                            center: at,
                            radius: mil(10.0),
                        },
                        stroke: Stroke {
                            width: -1,
                            color: Some(ink),
                            dash: Dash::Solid,
                            ..Stroke::default()
                        },
                        fill: Fill::Color(ink),
                    });
                    let pos = Point::new(at.x + mil(40.0), at.y).rotated(at, rotation);
                    let mut text = self.text(child, child.str("NAME").to_owned(), pos);
                    text.rotation = rotation;
                    text.style.color = Some(ink);
                    text.style.h_align = HAlign::Left;
                    text.style.v_align = VAlign::Middle;
                    sheet.texts.push(text);
                }
                rec::HARNESS_TYPE => {
                    let mut text =
                        self.text(child, child.str("TEXT").to_owned(), pt(child, "LOCATION"));
                    // `self.text` reads an absent COLOR as black; harness types default to ink.
                    text.style.color = Some(child.color("COLOR").unwrap_or(HARNESS_INK));
                    sheet.texts.push(text);
                }
                _ => {}
            }
        }
        sheet.harness_connectors.push(connector);
    }
}

/// Append a sampled quadratic from the end of an open brace.
fn curve(path: &mut Vec<Point>, control: Point, end: Point) {
    let Some(&start) = path.last() else {
        return;
    };
    for i in 1..=8 {
        let t = f64::from(i) / 8.0;
        let u = 1.0 - t;
        let value = |a: Coord, b: Coord, c: Coord| {
            (u * u * a as f64 + 2.0 * u * t * b as f64 + t * t * c as f64).round() as Coord
        };
        path.push(Point::new(
            value(start.x, control.x, end.x),
            value(start.y, control.y, end.y),
        ));
    }
}
