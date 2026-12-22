//! Altium's automatic junctions (AS5-2).
//!
//! Altium can cache automatic junctions as well as manual junctions. It draws a dot where three or
//! more connections meet (KiCad `sch_io_altium.cpp` 798-799, `FixupJunctionsAfterImport`). At a
//! point, a wire end counts 1, a point strictly inside a wire segment counts 2 (the wire passes
//! through) and a shown pin's connection end counts 1; buses are counted on their own. Bus entry
//! ends are not counted: an entry normally ends inside its bus, and Altium draws no dot there
//! (KiCad `junction_helpers.h` `AllowsExplicitJunction` likewise refuses a dot at a bus entry
//! unless real wires or buses fork at the same point, which the wire and bus passes still find).
//! A point that reaches 3 gets a dot unless one is stored there. A plain crossing (two segment
//! interiors, no end) is never a candidate, so it gets no dot.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Color, Junction, Point, Sheet, Wire, mil};

/// The most looks at one direction of diagonal segments for all points of one sheet. Real
/// sheets draw diagonals in two directions; a hostile sheet with thousands of different ones
/// would otherwise cost their product with the wire ends.
const MAX_DIRECTION_CHECKS: usize = 1 << 22;

/// Intervals along one line.
type Runs = Vec<(i64, i64)>;

/// The segments of a set of polylines, indexed for "is this point inside a segment" queries:
/// horizontal segments by y, vertical ones by x and the rest by the line they lie on: its
/// direction in lowest terms (x positive), then `dx * y - dy * x`, with intervals of x.
#[derive(Default)]
struct Segments {
    horizontal: HashMap<i64, Runs>,
    vertical: HashMap<i64, Runs>,
    diagonal: BTreeMap<(i128, i128), HashMap<i128, Runs>>,
}

/// Which line of direction `(dx, dy)` point `p` lies on.
fn line_through(p: Point, (dx, dy): (i128, i128)) -> i128 {
    dx * i128::from(p.y) - dy * i128::from(p.x)
}

impl Segments {
    fn add(&mut self, a: Point, b: Point) {
        if a == b {
            return;
        }
        if a.y == b.y {
            self.horizontal
                .entry(a.y)
                .or_default()
                .push((a.x.min(b.x), a.x.max(b.x)));
        } else if a.x == b.x {
            self.vertical
                .entry(a.x)
                .or_default()
                .push((a.y.min(b.y), a.y.max(b.y)));
        } else {
            let (a, b) = if a.x < b.x { (a, b) } else { (b, a) };
            let dx = i128::from(b.x) - i128::from(a.x);
            let dy = i128::from(b.y) - i128::from(a.y);
            let (mut gcd, mut rest) = (dx, dy.abs());
            while rest != 0 {
                (gcd, rest) = (rest, gcd % rest);
            }
            let direction = (dx / gcd, dy / gcd);
            self.diagonal
                .entry(direction)
                .or_default()
                .entry(line_through(a, direction))
                .or_default()
                .push((a.x, b.x));
        }
    }

    /// Each candidate is already an endpoint, so a single passing segment
    /// suffices. Store the furthest end among all intervals starting up to
    /// each position to avoid scanning every wire on a busy row or column.
    fn index(&mut self) {
        for runs in self
            .horizontal
            .values_mut()
            .chain(self.vertical.values_mut())
            .chain(self.diagonal.values_mut().flat_map(HashMap::values_mut))
        {
            runs.sort_unstable();
            let mut furthest = i64::MIN;
            for (_, hi) in runs {
                furthest = furthest.max(*hi);
                *hi = furthest;
            }
        }
    }

    /// Strictly interior points only. Intervals sharing just an endpoint
    /// must remain separate at that point. `None` when `checks` ran out before an answer.
    fn through(&self, p: Point, checks: &mut usize) -> Option<bool> {
        let inside = |runs: &[(i64, i64)], at| {
            let n = runs.partition_point(|&(lo, _)| lo < at);
            n > 0 && at < runs[n - 1].1
        };
        if self.horizontal.get(&p.y).is_some_and(|r| inside(r, p.x))
            || self.vertical.get(&p.x).is_some_and(|r| inside(r, p.y))
        {
            return Some(true);
        }
        for (&direction, lines) in &self.diagonal {
            *checks = checks.checked_sub(1)?;
            if lines
                .get(&line_through(p, direction))
                .is_some_and(|r| inside(r, p.x))
            {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// The automatic dot has the same appearance on signal and power wires.
/// At 100 mil pin spacing the dot spans three fifths of the pitch.
pub(super) fn automatic(position: Point) -> Junction {
    Junction {
        position,
        diameter: mil(60.0),
        color: Some(Color::rgb(0, 0, 128)),
    }
}

/// The junctions three or more connections need among `lines` (wires or buses) and the extra
/// end points `ends` (pin ends). `checks` is what remains of [`MAX_DIRECTION_CHECKS`]; the
/// second value tells whether it ran out, so some dots can be missing.
fn needed(
    lines: &[Wire],
    ends: &[Point],
    stored: &HashSet<Point>,
    checks: &mut usize,
) -> (Vec<Junction>, bool) {
    let mut counts: HashMap<Point, (usize, bool)> = HashMap::new();
    let mut segments = Segments::default();
    for line in lines {
        for pair in line.points.windows(2) {
            if pair[0] == pair[1] {
                continue;
            }
            segments.add(pair[0], pair[1]);
            for &end in pair {
                let entry = counts.entry(end).or_default();
                entry.0 += 1;
                entry.1 = true;
            }
        }
    }
    for &end in ends {
        counts.entry(end).or_default().0 += 1;
    }
    segments.index();
    let mut points: Vec<_> = counts.into_iter().collect();
    // Deterministic output order.
    points.sort_by_key(|(p, _)| (p.x, p.y));
    let mut out = Vec::new();
    let mut exhausted = false;
    for (p, (count, on_line)) in points {
        if stored.contains(&p) {
            continue;
        }
        // Only a point a line reaches can need a dot.
        let dot = (on_line && count >= 3)
            || segments.through(p, checks).unwrap_or_else(|| {
                exhausted = true;
                false
            });
        if dot {
            out.push(automatic(p));
        }
    }
    (out, exhausted)
}

/// Adds the junctions Altium draws on its own to `sheet` (after all records are read).
/// Returns whether the limit on diagonal segments left some out.
pub(super) fn add_automatic(sheet: &mut Sheet) -> bool {
    let mut checks = MAX_DIRECTION_CHECKS;
    let mut stored: HashSet<Point> = sheet.junctions.iter().map(|j| j.position).collect();
    let pins: Vec<Point> = sheet
        .symbols
        .iter()
        .flat_map(|s| s.pins.iter())
        .filter(|p| !p.hidden)
        .map(|p| p.position)
        .collect();
    let (mut added, wires_cut) = needed(&sheet.wires, &pins, &stored, &mut checks);
    stored.extend(added.iter().map(|j| j.position));
    // Bus entries add no ends: where one meets its bus Altium draws no dot (AS6-2).
    let (on_buses, buses_cut) = needed(&sheet.buses, &[], &stored, &mut checks);
    added.extend(on_buses);
    sheet.junctions.extend(added);
    wires_cut || buses_cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::geometry::Stroke;

    fn wire(points: &[(i64, i64)]) -> Wire {
        Wire {
            points: points.iter().map(|&(x, y)| Point::new(x, y)).collect(),
            stroke: Stroke::default(),
        }
    }

    fn at(lines: &[Wire], ends: &[(i64, i64)]) -> Vec<(i64, i64)> {
        let ends: Vec<Point> = ends.iter().map(|&(x, y)| Point::new(x, y)).collect();
        needed(lines, &ends, &HashSet::new(), &mut 1000)
            .0
            .iter()
            .map(|j| (j.position.x, j.position.y))
            .collect()
    }

    #[test]
    fn nested_spans_keep_the_longest_reach_without_joining_touching_ends() {
        let lines = [
            wire(&[(9, 0), (0, 0)]),
            wire(&[(2, 0), (4, 0)]),
            wire(&[(9, 0), (15, 0)]),
            wire(&[(20, 9), (20, 0)]),
            wire(&[(20, 2), (20, 4)]),
            wire(&[(20, 9), (20, 15)]),
        ];
        assert_eq!(
            at(&lines, &[(7, 0), (20, 7)]),
            [(2, 0), (4, 0), (7, 0), (20, 2), (20, 4), (20, 7)]
        );
    }

    #[test]
    fn coincident_bus_and_wire_tees_get_one_dot() {
        let tee = vec![wire(&[(0, 0), (8, 0)]), wire(&[(4, 0), (4, 2)])];
        let mut sheet = Sheet {
            wires: tee.clone(),
            buses: tee,
            ..Sheet::default()
        };
        assert!(!add_automatic(&mut sheet));
        assert_eq!(sheet.junctions, [automatic(Point::new(4, 0))]);
    }

    #[test]
    fn tees_bends_and_pins_get_dots_and_crossings_do_not() {
        // A T: a wire end on the middle of another wire.
        let tee = [
            wire(&[(100, 100), (200, 100)]),
            wire(&[(150, 100), (150, 50)]),
        ];
        assert_eq!(at(&tee, &[]), [(150, 100)]);
        // A bend with a third wire ending on it.
        let bend = [
            wire(&[(0, 0), (10, 0), (10, 10)]),
            wire(&[(10, 0), (20, 0)]),
        ];
        assert_eq!(at(&bend, &[]), [(10, 0)]);
        // A plain crossing and two wires joined end to end.
        let cross = [wire(&[(0, 5), (10, 5)]), wire(&[(5, 0), (5, 10)])];
        assert!(at(&cross, &[]).is_empty(), "{:?}", at(&cross, &[]));
        let joined = [wire(&[(0, 0), (10, 0)]), wire(&[(10, 0), (20, 0)])];
        assert!(at(&joined, &[]).is_empty(), "{:?}", at(&joined, &[]));
        // Two wire ends and a pin end; a pin on the middle of a wire; a diagonal T.
        assert_eq!(at(&joined, &[(10, 0)]), [(10, 0)]);
        assert_eq!(at(&cross[..1], &[(3, 5)]), [(3, 5)]);
        let diagonal = [wire(&[(0, 0), (10, 10)]), wire(&[(5, 5), (5, 20)])];
        assert_eq!(at(&diagonal, &[]), [(5, 5)]);
        // Falling, drawn from either end, and beside the line or at its ends.
        for line in [[(0, 9), (6, 0)], [(6, 0), (0, 9)]] {
            let ends = [(2, 6), (4, 3), (3, 4), (8, -3), (0, 9)];
            assert_eq!(at(&[wire(&line)], &ends), [(2, 6), (4, 3)]);
        }
    }

    #[test]
    fn the_limit_on_directions_is_reported() {
        let lines = [
            wire(&[(0, 0), (10, 10)]),
            wire(&[(0, 0), (10, 20)]),
            wire(&[(0, 0), (10, 30)]),
        ];
        assert!(needed(&lines, &[], &HashSet::new(), &mut 5).1);
        assert!(!needed(&lines, &[], &HashSet::new(), &mut 12).1);
    }
}
