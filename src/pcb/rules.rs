//! The sizes and distances of `Rules6` that new copper has to keep.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::Diagnostic;
use ecad_model::board::{Board, NetInterner};
use ecad_model::geometry::Coord;
use ecad_model::rules::{NetRule, PairRule, Rules};

use super::limits::{MAX_NAMED, Quota};
use super::signals::{Classes, argument, ungroup};
use super::{pcb_records, prefer_unicode};
use crate::Error;
use crate::binary::Cursor;
use crate::props::Props;

/// Reads the sizes and distances that the design rules of a `.PcbDoc` board ask of new copper. Rules that are not
/// understood, such as one for a room, are in a warning by their names (`altium.pcb.rule-not-read`).
///
/// # Errors
///
/// As [`read_pcbdoc`](super::read_pcbdoc).
///
/// # Examples
///
/// ```
/// let bytes = std::fs::read("tests/samples/simple.PcbDoc")?;
/// let (rules, unread) = altium_tools::pcb::read_rules(&bytes)?;
/// assert_eq!(rules.hole_to_hole, 254_000);
/// assert!(unread.is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_rules(bytes: &[u8]) -> Result<(Rules, Vec<Diagnostic>), Error> {
    let cf = crate::open_compound(bytes)?;
    if !cf.has("/Board6/Data") {
        return Err(Error::MissingStream("Board6"));
    }
    let stream = |name: &str| cf.stream(&format!("/{name}/Data")).unwrap_or_default();
    let mut board = Board::default();
    let mut nets = NetInterner::new(&board);
    for p in pcb_records(&stream("Nets6")) {
        nets.intern(&mut board, p.str("NAME"));
    }
    let mut named = Quota::new(MAX_NAMED);
    Classes::default().read(&mut board, &nets, &stream("Classes6"), &mut named);
    let (rules, unread) = read(&stream("Rules6"), &classes(&board));
    let mut diagnostics = Vec::from_iter(cf.damage());
    if !unread.is_empty() {
        let note = Diagnostic::warning(
            "altium.pcb.rule-not-read",
            format!("Design rules not read: {}", unread.join(", ")),
        );
        diagnostics.push(crate::about_all(note, unread));
    }
    Ok((rules, diagnostics))
}

/// The net classes that rules can be for.
pub(crate) fn classes(board: &Board) -> BTreeSet<&str> {
    let nets = board.nets.iter();
    nets.flat_map(ecad_model::board::Net::all_classes).collect()
}

/// The nets a rule is for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Scope {
    All,
    Class(String),
}

fn scope(p: &Props) -> Option<Scope> {
    let one = |key: &str| {
        let text = ungroup(p.str(key));
        if text.is_empty() || text.eq_ignore_ascii_case("All") {
            return Some(Scope::All);
        }
        let (function, name) = argument(text)?;
        let class = function.trim().eq_ignore_ascii_case("InNetClass");
        class.then(|| {
            // Altium has this class on every board.
            if name.trim().eq_ignore_ascii_case("All Nets") {
                Scope::All
            } else {
                Scope::Class(name.into_owned())
            }
        })
    };
    match (one("SCOPE1EXPRESSION")?, one("SCOPE2EXPRESSION")?) {
        (one, Scope::All) | (Scope::All, one) => Some(one),
        // Only between two classes.
        _ => None,
    }
}

/// Reads the rules for all nets or for one of `classes`, those that nets of the board have, and lists the names of the
/// others. The rule with the lowest priority number counts.
pub(crate) fn read(data: &[u8], classes: &BTreeSet<&str>) -> (Rules, Vec<String>) {
    let mut found: Vec<(i64, &str, Scope, Props)> = Vec::new();
    // The names in any case.
    let named: BTreeMap<_, _> = classes
        .iter()
        .rev()
        .map(|c| (c.to_ascii_lowercase(), *c))
        .collect();
    let mut unread = Vec::new();
    let mut c = Cursor::new(data);
    while c.remaining() >= 6 {
        c.skip(2);
        let mut p = Props::parse(c.block());
        prefer_unicode(&mut p);
        let kind = p.str("RULEKIND").trim().to_ascii_lowercase();
        let known = [
            "clearance",
            "width",
            "routingvias",
            "diffpairsrouting",
            "holetoholeclearance",
            "boardoutlineclearance",
        ];
        let kind = known.into_iter().find(|k| *k == kind);
        let Some(kind) = kind.filter(|_| !p.has("ENABLED") || p.bool("ENABLED")) else {
            continue;
        };
        let matrix = kind == "clearance" && !p.str("OBJECTCLEARANCES").trim().is_empty();
        let scope = scope(&p).and_then(|scope| match scope {
            Scope::All => Some(scope),
            // Distances of holes and to the edge are the same for all nets here.
            Scope::Class(_) if kind.ends_with("holeclearance") || kind.starts_with("board") => None,
            Scope::Class(name) => {
                let class = named.get(&name.to_ascii_lowercase());
                class.map(|class| Scope::Class((*class).to_owned()))
            }
        });
        if matrix || scope.is_none() {
            unread.push(p.str("NAME").trim().to_owned());
        }
        if let Some(scope) = scope {
            found.push((p.int("PRIORITY").unwrap_or(i64::MAX), kind, scope, p));
        }
    }
    found.sort_by_key(|(priority, ..)| *priority);
    let mut first: BTreeMap<(&str, &Scope), usize> = BTreeMap::new();
    for (i, (_, kind, scope, _)) in found.iter().enumerate() {
        first.entry((*kind, scope)).or_insert(i);
    }

    let value = |kind: &str, scope: &Scope, keys: &[&str]| -> Option<Coord> {
        // A rule for all nets that comes first also counts for the class.
        let rules = [scope, &Scope::All].map(|scope| first.get(&(kind, scope)));
        let (_, _, _, p) = &found[*rules.into_iter().flatten().min()?];
        keys.iter()
            .find_map(|key| p.length(key))
            .filter(|v| *v >= 0)
    };
    let sizes = |scope: &Scope, other: &NetRule| NetRule {
        clearance: value("clearance", scope, &["GENERICCLEARANCE", "GAP"])
            .unwrap_or(other.clearance),
        track_width: value(
            "width",
            scope,
            &["PREFEREDWIDTH", "PREFERREDWIDTH", "MINLIMIT"],
        )
        .unwrap_or(other.track_width),
        via_diameter: value("routingvias", scope, &["WIDTH", "MINWIDTH"])
            .unwrap_or(other.via_diameter),
        via_drill: value("routingvias", scope, &["HOLEWIDTH", "MINHOLEWIDTH"])
            .unwrap_or(other.via_drill),
        pair: (|| {
            // The gap and width can differ by layer. Those of the top layer stand for all.
            Some(PairRule {
                width: value("diffpairsrouting", scope, &["TOPLAYER_PREFWIDTH"])?,
                gap: value("diffpairsrouting", scope, &["MOSTFREQGAP"])?,
            })
        })()
        .or(other.pair),
    };
    let mut out = Rules::default();
    out.default = sizes(&Scope::All, &out.default);
    for (_, _, scope, _) in &found {
        if let Scope::Class(class) = scope
            && !out.classes.contains_key(class)
        {
            out.classes
                .insert(class.clone(), sizes(scope, &out.default));
        }
    }
    let gap = |kind: &str| value(kind, &Scope::All, &["GAP", "GENERICCLEARANCE"]);
    out.hole_to_hole = gap("holetoholeclearance").unwrap_or(out.hole_to_hole);
    out.edge_clearance = gap("boardoutlineclearance").unwrap_or(out.edge_clearance);
    unread.sort();
    unread.dedup();
    (out, unread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(text: &str) -> Vec<u8> {
        let mut out = vec![0, 0];
        out.extend((text.len() as u32).to_le_bytes());
        out.extend(text.bytes());
        out
    }

    /// AT-PCB-13.8, AT-PCB-13.9
    #[test]
    fn rules_by_class_and_priority() {
        let all = "|SCOPE1EXPRESSION=All|SCOPE2EXPRESSION=All";
        let class = "|SCOPE1EXPRESSION=(InNetClass('Power'))|SCOPE2EXPRESSION=All";
        let data = [
            rule(&format!("|RULEKIND=Clearance{all}|PRIORITY=3|GAP=8mil")),
            rule(&format!("|RULEKIND=Clearance{class}|PRIORITY=1|GAP=20mil")),
            rule(&format!(
                "|RULEKIND=DiffPairsRouting{class}|PRIORITY=1|MOSTFREQGAP=5mil|TOPLAYER_PREFWIDTH=8mil"
            )),
            rule(&format!(
                "|RULEKIND=Width{all}|PRIORITY=1|PREFEREDWIDTH=6mil"
            )),
            rule("|RULEKIND=Clearance|SCOPE1EXPRESSION=InPoly|PRIORITY=2|GAP=40mil|NAME=Pours"),
            rule(&format!(
                "|RULEKIND=Clearance{all}|PRIORITY=0|GAP=90mil|ENABLED=FALSE"
            )),
        ]
        .concat();
        // Altium does not tell upper case from lower case here.
        let (rules, unread) = read(&data, &BTreeSet::from(["POWER"]));
        assert_eq!(rules.default.clearance, 203_200);
        assert_eq!(rules.classes["POWER"].clearance, 508_000);
        assert_eq!(rules.classes["POWER"].track_width, 152_400);
        let pair = PairRule {
            width: 203_200,
            gap: 127_000,
        };
        assert_eq!(rules.classes["POWER"].pair, Some(pair));
        assert_eq!(rules.default.pair, None);
        assert_eq!(unread, ["Pours"]);
        // No net has the class: nothing would use the rule.
        let (rules, unread) = read(&data, &BTreeSet::new());
        assert!(rules.classes.is_empty());
        assert_eq!(unread, ["", "Pours"]);

        let class = |name: &str| format!("|SCOPE1EXPRESSION=InNetClass('{name}')|NAME={name}");
        let data = [
            rule(&format!(
                "|RULEKIND=Clearance{}|GAP=40mil",
                class("All Nets")
            )),
            rule(&format!(
                "|RULEKIND=BoardOutlineClearance{}|GAP=9mil",
                class("Power")
            )),
        ]
        .concat();
        let (rules, unread) = read(&data, &BTreeSet::from(["Power"]));
        assert_eq!(rules.default.clearance, 1_016_000);
        assert_eq!(unread, ["Power"]);
    }
}
