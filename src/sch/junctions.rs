//! Altium's automatic junctions (AS5-2).
//!
//! Altium stores only the junctions placed by hand and draws a dot on its own wherever three or
//! more connections meet (KiCad `sch_io_altium.cpp` 798-799, `FixupJunctionsAfterImport`). At a
//! point, a wire end counts 1, a point strictly inside a wire segment counts 2 (the wire passes
//! through) and a shown pin's connection end counts 1; buses are counted on their own, with bus
//! entry ends counting 1. A point that reaches 3 gets a dot unless one is stored there. A plain
//! crossing (two segment interiors, no end) is never a candidate, so it gets no dot.

use std::collections::{HashMap, HashSet};

use super::{Color, Junction, Point, Sheet, Wire, mil};

/// The segments of a set of polylines, indexed for "is this point inside a segment" queries:
/// horizontal segments by y, vertical ones by x and the rest in a list.
#[derive(Default)]
struct Segments {
    horizontal: HashMap<i64, Vec<(i64, i64, usize)>>,
    vertical: HashMap<i64, Vec<(i64, i64, usize)>>,
    other: Vec<(Point, Point, usize)>,
}

impl Segments {
    fn add(&mut self, a: Point, b: Point, wire: usize) {
        if a == b {
            return;
        }
        if a.y == b.y {
            self.horizontal
                .entry(a.y)
                .or_default()
                .push((a.x.min(b.x), a.x.max(b.x), wire));
        } else if a.x == b.x {
            self.vertical
                .entry(a.x)
                .or_default()
                .push((a.y.min(b.y), a.y.max(b.y), wire));
        } else {
            self.other.push((a, b, wire));
        }
    }

    /// The wires of the segments that pass strictly through `p` (not ending there).
    fn through(&self, p: Point) -> Vec<usize> {
        let mut out = Vec::new();
        for &(lo, hi, w) in self.horizontal.get(&p.y).into_iter().flatten() {
            if lo < p.x && p.x < hi {
                out.push(w);
            }
        }
        for &(lo, hi, w) in self.vertical.get(&p.x).into_iter().flatten() {
            if lo < p.y && p.y < hi {
                out.push(w);
            }
        }
        for &(a, b, w) in &self.other {
            if p == a || p == b {
                continue;
            }
            let d = |u: i64, v: i64| i128::from(u) - i128::from(v);
            let (dx, dy) = (d(b.x, a.x), d(b.y, a.y));
            let (px, py) = (d(p.x, a.x), d(p.y, a.y));
            let dot = px * dx + py * dy;
            if px * dy == py * dx && dot > 0 && dot < dx * dx + dy * dy {
                out.push(w);
            }
        }
        out
    }
}

/// The junctions three or more connections need among `lines` (wires or buses) and the extra
/// end points `ends` (pin ends, bus entry ends), each with the colour of a line meeting there.
fn needed(lines: &[Wire], ends: &[Point], stored: &HashSet<Point>) -> Vec<Junction> {
    let mut counts: HashMap<Point, (usize, Option<usize>)> = HashMap::new();
    let mut segments = Segments::default();
    for (w, line) in lines.iter().enumerate() {
        for pair in line.points.windows(2) {
            if pair[0] == pair[1] {
                continue;
            }
            segments.add(pair[0], pair[1], w);
            for &end in pair {
                let entry = counts.entry(end).or_insert((0, None));
                entry.0 += 1;
                entry.1 = Some(w);
            }
        }
    }
    for &end in ends {
        counts.entry(end).or_insert((0, None)).0 += 1;
    }
    let mut points: Vec<_> = counts.into_iter().collect();
    // Deterministic output order.
    points.sort_by_key(|(p, _)| (p.x, p.y));
    let mut out = Vec::new();
    for (p, (count, mut wire)) in points {
        if stored.contains(&p) {
            continue;
        }
        let through = segments.through(p);
        if wire.is_none() {
            wire = through.first().copied();
        }
        // Only a point a line reaches can need a dot.
        let Some(wire) = wire else { continue };
        if count + 2 * through.len() >= 3 {
            out.push(Junction {
                position: p,
                diameter: mil(40.0),
                color: lines[wire].stroke.color.or(Some(Color::rgb(0, 0, 0))),
            });
        }
    }
    out
}

/// Adds the junctions Altium draws on its own to `sheet` (after all records are read).
pub(super) fn add_automatic(sheet: &mut Sheet) {
    let stored: HashSet<Point> = sheet.junctions.iter().map(|j| j.position).collect();
    let pins: Vec<Point> = sheet
        .symbols
        .iter()
        .flat_map(|s| s.pins.iter())
        .filter(|p| !p.hidden)
        .map(|p| p.position)
        .collect();
    let entries: Vec<Point> = sheet
        .bus_entries
        .iter()
        .flat_map(|e| e.points.first().into_iter().chain(e.points.last()))
        .copied()
        .collect();
    let mut added = needed(&sheet.wires, &pins, &stored);
    added.extend(needed(&sheet.buses, &entries, &stored));
    sheet.junctions.extend(added);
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
        needed(lines, &ends, &HashSet::new())
            .iter()
            .map(|j| (j.position.x, j.position.y))
            .collect()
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
    }
}
