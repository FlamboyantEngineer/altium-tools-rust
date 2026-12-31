//! What a port end can touch on its sheet, indexed once per sheet (AS6-10).
//!
//! Altium joins a port end to any point of a wire, bus or harness and to a pin's hot end, a
//! harness connector, a sheet entry or a power port there, within a micrometre. Scanning every
//! object for every port costs ports × objects; this index answers each end in about
//! logarithmic time: points by a grid of micrometre cells, horizontal and vertical segments by
//! row and column with a prefix maximum, and the rare diagonal segments by a scan with a
//! per-sheet budget.

use std::collections::{BTreeMap, HashMap};

use ecad_model::schematic::{LabelKind, Sheet};

use super::{Point, near_segment};

/// The reach of a port end: a micrometre, as Altium's grid is far coarser.
const TOLERANCE: i64 = 1_000;

/// The most diagonal segment checks for all ports of one sheet. Real sheets have a handful of
/// diagonal wires; a hostile sheet with thousands of diagonals and ports would otherwise cost
/// their product.
const MAX_DIAGONAL_CHECKS: usize = 1 << 22;

/// Axis-aligned runs on one row (or column), sorted by start, with the furthest end among all
/// runs starting at or before each one.
struct Runs(Vec<(i64, i64)>);

impl Runs {
    fn from(mut runs: Vec<(i64, i64)>) -> Self {
        runs.sort_unstable();
        let mut furthest = i64::MIN;
        for (_, hi) in &mut runs {
            furthest = furthest.max(*hi);
            *hi = furthest;
        }
        Self(runs)
    }

    /// The distance along the row from `at` to the nearest run (0 when inside one).
    fn gap(&self, at: i64) -> i64 {
        let n = self.0.partition_point(|&(lo, _)| lo <= at);
        let (left, right) = self.0.split_at(n);
        let before = left
            .last()
            .map_or(i64::MAX, |&(_, hi)| at.saturating_sub(hi).max(0));
        let after = right
            .first()
            .map_or(i64::MAX, |&(lo, _)| lo.saturating_sub(at));
        before.min(after)
    }
}

/// The port-end targets of one sheet.
pub(super) struct PortReach {
    cells: HashMap<(i64, i64), Vec<Point>>,
    rows: BTreeMap<i64, Runs>,
    columns: BTreeMap<i64, Runs>,
    diagonals: Vec<(Point, Point)>,
    diagonal_checks: usize,
    /// Whether the diagonal budget ran out, so some diagonal wires were not considered.
    pub(super) exhausted: bool,
}

fn cell(p: Point) -> (i64, i64) {
    (p.x.div_euclid(TOLERANCE), p.y.div_euclid(TOLERANCE))
}

impl PortReach {
    /// Indexes `sheet`; labels from `non_ports` on are ports and are not targets.
    pub(super) fn new(sheet: &Sheet, non_ports: usize) -> Self {
        let mut points = Vec::new();
        let mut rows: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        let mut columns: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        let mut diagonals = Vec::new();
        for line in sheet
            .wires
            .iter()
            .chain(&sheet.buses)
            .chain(&sheet.harnesses)
        {
            // Axis-aligned runs already include their endpoints. Keep isolated points
            // and diagonal endpoints visible even when the diagonal budget runs out.
            if let [only] = line.points.as_slice() {
                points.push(*only);
            }
            for pair in line.points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if a == b {
                    points.push(a);
                    continue;
                }
                if a.y == b.y {
                    rows.entry(a.y)
                        .or_default()
                        .push((a.x.min(b.x), a.x.max(b.x)));
                } else if a.x == b.x {
                    columns
                        .entry(a.x)
                        .or_default()
                        .push((a.y.min(b.y), a.y.max(b.y)));
                } else {
                    points.extend([a, b]);
                    diagonals.push((a, b));
                }
            }
        }
        points.extend(
            sheet
                .symbols
                .iter()
                .flat_map(|s| &s.pins)
                .map(|p| p.position),
        );
        points.extend(sheet.harness_connectors.iter().map(|c| c.position));
        points.extend(
            sheet
                .sheet_symbols
                .iter()
                .flat_map(|s| &s.pins)
                .map(|p| p.text.position),
        );
        points.extend(
            sheet.labels[..non_ports.min(sheet.labels.len())]
                .iter()
                .filter(|l| matches!(l.kind, LabelKind::Power | LabelKind::Global))
                .map(|l| l.text.position),
        );
        points.sort_unstable_by_key(|p| (p.x, p.y));
        points.dedup();
        let mut cells: HashMap<(i64, i64), Vec<Point>> = HashMap::new();
        for p in points {
            cells.entry(cell(p)).or_default().push(p);
        }
        PortReach {
            cells,
            rows: rows.into_iter().map(|(k, v)| (k, Runs::from(v))).collect(),
            columns: columns
                .into_iter()
                .map(|(k, v)| (k, Runs::from(v)))
                .collect(),
            diagonals,
            diagonal_checks: MAX_DIAGONAL_CHECKS,
            exhausted: false,
        }
    }

    /// Whether a target lies within a micrometre of `at`.
    pub(super) fn touches(&mut self, at: Point) -> bool {
        let near = |e: &Point| e.distance(at) < TOLERANCE as f64;
        let (cx, cy) = cell(at);
        let point = !self.cells.is_empty()
            && (cx - 1..=cx + 1)
                .flat_map(|x| (cy - 1..=cy + 1).map(move |y| (x, y)))
                .filter_map(|c| self.cells.get(&c))
                .any(|list| list.iter().any(near));
        let runs = |lines: &BTreeMap<i64, Runs>, across: i64, along: i64| {
            lines
                .range(across.saturating_sub(TOLERANCE - 1)..=across.saturating_add(TOLERANCE - 1))
                .any(|(&line, runs)| {
                    let gap = runs.gap(along);
                    gap < TOLERANCE
                        && (across.abs_diff(line) as f64).hypot(gap as f64) < TOLERANCE as f64
                })
        };
        if point || runs(&self.rows, at.y, at.x) || runs(&self.columns, at.x, at.y) {
            return true;
        }
        for &(a, b) in &self.diagonals {
            if self.diagonal_checks == 0 {
                self.exhausted = true;
                return false;
            }
            self.diagonal_checks -= 1;
            if near_segment(at, a, b) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_measure_the_gap_to_the_nearest_run() {
        let runs = Runs::from(vec![(0, 10), (2, 4), (20, 30)]);
        assert_eq!(runs.gap(5), 0);
        assert_eq!(runs.gap(10), 0);
        assert_eq!(runs.gap(12), 2);
        assert_eq!(runs.gap(18), 2);
        assert_eq!(runs.gap(-3), 3);
        assert_eq!(runs.gap(35), 5);
    }

    #[test]
    fn port_reach_keeps_endpoints_and_measures_the_gap_around_a_corner() {
        // AS6-10. The same strict radius applies around a run and at isolated vertices.
        let p = Point::new;
        let mut sheet = Sheet::default();
        for points in [
            vec![p(0, 0), p(10_000, 0), p(10_000, 10_000)],
            vec![p(20_000, 0)],
            vec![p(30_000, 0), p(30_000, 0)],
            vec![p(40_000, 0), p(45_000, 5_000)],
        ] {
            sheet.wires.push(ecad_model::schematic::Wire {
                points,
                ..Default::default()
            });
        }
        let mut index = PortReach::new(&sheet, 0);
        index.diagonal_checks = 0;
        for end in [
            p(0, 0),
            p(10_000, 0),
            p(10_000, 10_000),
            p(20_000, 0),
            p(30_000, 0),
            p(40_000, 0),
            p(45_000, 5_000),
        ] {
            assert!(index.touches(end), "{end:?}");
        }
        assert!(index.touches(p(10_600, -799)));
        assert!(!index.touches(p(10_600, -800)));
        assert!(index.touches(p(10_999, 5_000)));
        assert!(!index.touches(p(11_000, 5_000)));
    }
}
