//! Drawn shapes of IEEE symbols, specific No-ERC marks and parameter-set directives.
//!
//! The model has no IEEE symbol object, so the reader draws them as graphics (ROUND2 R12). The
//! symbol numbers are Altium's `TIeeeSymbol` enumeration (Schematic API types reference); the
//! shapes are the usual IEEE 91 marks in a unit box whose side is the symbol's size, as close
//! as the record lets the reader tell. Directive flags are drawn plainly so a viewer can see
//! where a directive sits; their exact outline is not in any reference the reader follows.

use super::{
    Coord, Fill, Point, Props, SchGraphic, Shape, Stroke, len, mil, orientation, pt, stroke,
};

/// A unit-box path: points as fractions of the symbol size.
type Path = &'static [(f64, f64)];

/// Diamond used by the open-collector and open-emitter marks.
const DIAMOND: Path = &[(0.5, 0.0), (1.0, 0.5), (0.5, 1.0), (0.0, 0.5), (0.5, 0.0)];

/// The strokes of IEEE symbol `code` in its unit box, or `None` when the reader has no shape
/// for it (the logic-function marks drawn as text in Altium: And, Or, Xor, Invertor, Delay,
/// the group brackets and Input/Output).
fn ieee_paths(code: i64) -> Option<(Vec<Path>, bool)> {
    // (paths, whether the first path is a circle of the unit box instead)
    let paths: Vec<Path> = match code {
        // Dot (negation): drawn as a circle below.
        1 => return Some((Vec::new(), true)),
        // Right-to-left signal flow.
        2 => vec![
            &[(1.0, 0.5), (0.0, 0.5)],
            &[(0.4, 0.8), (0.0, 0.5), (0.4, 0.2)],
        ],
        // Clock wedge.
        3 => vec![&[(0.0, 0.0), (1.0, 0.5), (0.0, 1.0)]],
        // Active-low input.
        4 => vec![&[(0.0, 0.0), (1.0, 0.0), (1.0, 0.6), (0.0, 0.0)]],
        // Analog signal in: one period of a wave.
        5 => vec![&[
            (0.0, 0.5),
            (0.15, 0.85),
            (0.35, 0.85),
            (0.5, 0.5),
            (0.65, 0.15),
            (0.85, 0.15),
            (1.0, 0.5),
        ]],
        // Not a logic connection.
        6 => vec![&[(0.0, 0.0), (1.0, 1.0)], &[(0.0, 1.0), (1.0, 0.0)]],
        // Shift right.
        7 => vec![
            &[(0.0, 0.5), (1.0, 0.5)],
            &[(0.6, 0.8), (1.0, 0.5), (0.6, 0.2)],
            &[(0.0, 0.2), (0.0, 0.8)],
        ],
        // Postponed output.
        8 => vec![&[(0.0, 1.0), (1.0, 1.0), (1.0, 0.4)]],
        // Open collector: diamond on a bar.
        9 => vec![DIAMOND, &[(0.0, 0.0), (1.0, 0.0)]],
        // High impedance.
        10 => vec![&[(0.0, 1.0), (1.0, 1.0), (0.5, 0.0), (0.0, 1.0)]],
        // High current.
        11 => vec![&[(0.0, 0.0), (1.0, 0.5), (0.0, 1.0), (0.0, 0.0)]],
        // Pulse.
        12 => vec![&[
            (0.0, 0.0),
            (0.33, 0.0),
            (0.33, 1.0),
            (0.67, 1.0),
            (0.67, 0.0),
            (1.0, 0.0),
        ]],
        // Schmitt trigger hysteresis.
        13 => vec![
            &[(0.0, 0.0), (0.67, 0.0), (0.67, 1.0), (1.0, 1.0)],
            &[(0.0, 0.0), (0.33, 0.0), (0.33, 1.0), (1.0, 1.0)],
        ],
        // Active-low output.
        17 => vec![&[(0.0, 0.6), (1.0, 0.0), (0.0, 0.0)]],
        // Pi.
        18 => vec![
            &[(0.0, 1.0), (1.0, 1.0)],
            &[(0.25, 1.0), (0.25, 0.0)],
            &[(0.75, 1.0), (0.75, 0.0)],
        ],
        // Greater than or equal.
        19 => vec![
            &[(0.0, 1.0), (1.0, 0.75), (0.0, 0.5)],
            &[(0.0, 0.25), (1.0, 0.25)],
        ],
        // Less than or equal.
        20 => vec![
            &[(1.0, 1.0), (0.0, 0.75), (1.0, 0.5)],
            &[(0.0, 0.25), (1.0, 0.25)],
        ],
        // Sigma.
        21 => vec![&[(1.0, 1.0), (0.0, 1.0), (0.5, 0.5), (0.0, 0.0), (1.0, 0.0)]],
        // Open collector with pull-up.
        22 => vec![
            DIAMOND,
            &[(0.0, 0.0), (1.0, 0.0)],
            &[(0.0, 0.5), (1.0, 0.5)],
        ],
        // Open emitter: diamond under a bar.
        23 => vec![DIAMOND, &[(0.0, 1.0), (1.0, 1.0)]],
        // Open emitter with pull-down.
        24 => vec![
            DIAMOND,
            &[(0.0, 1.0), (1.0, 1.0)],
            &[(0.0, 0.5), (1.0, 0.5)],
        ],
        // Digital signal in.
        25 => vec![
            &[(0.33, 0.0), (0.33, 1.0)],
            &[(0.67, 0.0), (0.67, 1.0)],
            &[(0.0, 0.33), (1.0, 0.33)],
            &[(0.0, 0.67), (1.0, 0.67)],
        ],
        // Shift left.
        30 => vec![
            &[(1.0, 0.5), (0.0, 0.5)],
            &[(0.4, 0.8), (0.0, 0.5), (0.4, 0.2)],
            &[(1.0, 0.2), (1.0, 0.8)],
        ],
        // Open output: diamond alone.
        32 => vec![DIAMOND],
        // Left-to-right signal flow.
        33 => vec![
            &[(0.0, 0.5), (1.0, 0.5)],
            &[(0.6, 0.8), (1.0, 0.5), (0.6, 0.2)],
        ],
        // Bidirectional signal flow.
        34 => vec![
            &[(0.0, 0.5), (1.0, 0.5)],
            &[(0.7, 0.8), (1.0, 0.5), (0.7, 0.2)],
            &[(0.3, 0.8), (0.0, 0.5), (0.3, 0.2)],
        ],
        _ => return None,
    };
    Some((paths, false))
}

/// Maps unit-box coordinates to the sheet: scaled by `size`, mirrored, turned by the record's
/// orientation and placed at its location.
struct Frame {
    origin: Point,
    size: f64,
    mirror: bool,
    sin: f64,
    cos: f64,
}

impl Frame {
    fn new(p: &Props, size: f64) -> Self {
        let (sin, cos) = orientation(p).to_radians().sin_cos();
        Self {
            origin: pt(p, "LOCATION"),
            size,
            mirror: p.bool("MIRROR") || p.bool("ISMIRRORED"),
            sin,
            cos,
        }
    }

    fn map(&self, (u, v): (f64, f64)) -> Point {
        let x = if self.mirror { -u } else { u } * self.size;
        let y = v * self.size;
        Point::from_f64(
            self.origin.x as f64 + x * self.cos - y * self.sin,
            self.origin.y as f64 + x * self.sin + y * self.cos,
        )
    }

    fn polyline(&self, path: &[(f64, f64)], stroke: Stroke) -> SchGraphic {
        SchGraphic {
            shape: Shape::Polyline {
                points: path.iter().map(|&q| self.map(q)).collect(),
            },
            stroke,
            fill: Fill::None,
        }
    }
}

/// The strokes of an IEEE symbol record (`SYMBOL` = Altium's `TIeeeSymbol` number, size in
/// `SCALEFACTOR` schematic units, 10 by default as Altium's dialog states; a negative size
/// turns the mark half a turn). `None` for "no symbol" and for marks without a drawn shape.
pub(super) fn ieee_symbol(p: &Props) -> Option<Vec<SchGraphic>> {
    let code = p.int("SYMBOL").unwrap_or(0);
    let (paths, circle) = ieee_paths(code)?;
    let size = if p.has("SCALEFACTOR") || p.has("SCALEFACTOR_FRAC") {
        len(p, "SCALEFACTOR") as f64
    } else {
        mil(100.0) as f64
    };
    let frame = Frame::new(p, size);
    let stroke = stroke(p);
    if circle {
        return Some(vec![SchGraphic {
            shape: Shape::Circle {
                center: frame.map((0.5, 0.5)),
                radius: (size.abs() / 2.0).round() as i64,
            },
            stroke,
            fill: Fill::None,
        }]);
    }
    Some(
        paths
            .into_iter()
            .map(|path| frame.polyline(path, stroke))
            .collect(),
    )
}

/// The mark of a specific No-ERC directive, by its `SYMBOL` name: a cross (thin, thick or
/// small), a checkbox or a triangle, about 40 mil across and centred on the location.
pub(super) fn no_erc_mark(p: &Props) -> Vec<SchGraphic> {
    let symbol = p.str("SYMBOL").trim().to_ascii_lowercase();
    let half = if symbol.contains("small") { 0.5 } else { 1.0 };
    let mut ink = stroke(p);
    ink.width = mil(if symbol.contains("thick") { 10.0 } else { 2.0 });
    let frame = Frame {
        origin: pt(p, "LOCATION"),
        size: mil(20.0) as f64 * half,
        mirror: false,
        sin: 0.0,
        cos: 1.0,
    };
    let paths: Vec<Path> = if symbol.contains("checkbox") {
        vec![
            &[
                (-1.0, -1.0),
                (1.0, -1.0),
                (1.0, 1.0),
                (-1.0, 1.0),
                (-1.0, -1.0),
            ],
            &[(-0.6, 0.0), (-0.1, -0.5), (0.7, 0.6)],
        ]
    } else if symbol.contains("triangle") {
        vec![&[(-1.0, -1.0), (1.0, -1.0), (0.0, 1.0), (-1.0, -1.0)]]
    } else {
        vec![&[(-1.0, -1.0), (1.0, 1.0)], &[(-1.0, 1.0), (1.0, -1.0)]]
    };
    paths
        .into_iter()
        .map(|path| frame.polyline(path, ink))
        .collect()
}

/// A class directive has a short stem, a circled lowercase i and an upright caption.
/// The dimensions are approximate, measured relative to a 100 mil port. Only the
/// stem and the centre of the ring follow orientation, so the i stays upright.
pub(super) fn class_mark(p: &Props) -> (Vec<SchGraphic>, Coord) {
    let frame = Frame::new(p, mil(10.0) as f64);
    let ink = Stroke {
        width: mil(6.0),
        ..stroke(p)
    };
    let center = frame.map((11.0, 0.0));
    let at = |y| Point::new(center.x, center.y + mil(y));
    let stem = frame.polyline(&[(0.0, 0.0), (5.0, 0.0)], ink);
    let ring = SchGraphic {
        shape: Shape::Circle {
            center,
            radius: mil(60.0),
        },
        stroke: ink,
        fill: Fill::None,
    };
    let body = SchGraphic {
        shape: Shape::Polyline {
            points: vec![at(-30.0), at(8.0)],
        },
        stroke: Stroke {
            width: mil(10.0),
            ..ink
        },
        fill: Fill::None,
    };
    let dot = SchGraphic {
        shape: Shape::Circle {
            center: at(28.0),
            radius: mil(4.0),
        },
        stroke: ink,
        fill: Fill::Outline,
    };
    (vec![stem, ring, body, dot], mil(200.0))
}

/// The flag of a parameter-set directive: a 100 mil pole from the location in the record's
/// orientation, with a 50 mil pennant at its end.
pub(super) fn parameter_set_flag(p: &Props) -> Vec<SchGraphic> {
    let frame = Frame::new(p, mil(50.0) as f64);
    let ink = stroke(p);
    vec![
        frame.polyline(&[(0.0, 0.0), (2.0, 0.0)], ink),
        frame.polyline(&[(2.0, 0.0), (2.0, 1.0), (1.4, 0.5), (2.0, 0.0)], ink),
    ]
}

/// Size of a pin's Inside or Outside symbol box, and its distance from the body edge.
const PIN_SYMBOL_SIZE: f64 = 40.0;

/// The strokes of a pin's Inside (`inside`) or Outside symbol `code` (`ASCH_PIN_SYMBOL`, the
/// IEEE symbol numbers): the IEEE mark upright in a 40 mil box on the pin's axis, inside the
/// body past the inner edge mark, or outside it past the outer edge mark (`gap` from the
/// body edge, mil). `None` for "no symbol" and marks without a drawn shape (AS5-7).
pub(super) fn pin_symbol(
    code: i64,
    body: Point,
    outward: f64,
    inside: bool,
    gap: f64,
    stroke: Stroke,
) -> Option<Vec<SchGraphic>> {
    let (paths, circle) = ieee_paths(code)?;
    let size = mil(PIN_SYMBOL_SIZE) as f64;
    let direction = if inside { outward + 180.0 } else { outward };
    let (sin, cos) = direction.to_radians().sin_cos();
    let reach = mil(gap) as f64 + size / 2.0;
    let center = (body.x as f64 + cos * reach, body.y as f64 + sin * reach);
    let frame = Frame {
        origin: Point::from_f64(center.0 - size / 2.0, center.1 - size / 2.0),
        size,
        mirror: false,
        sin: 0.0,
        cos: 1.0,
    };
    if circle {
        return Some(vec![SchGraphic {
            shape: Shape::Circle {
                center: frame.map((0.5, 0.5)),
                radius: (size / 2.0).round() as Coord,
            },
            stroke,
            fill: Fill::None,
        }]);
    }
    Some(
        paths
            .into_iter()
            .map(|path| frame.polyline(path, stroke))
            .collect(),
    )
}
