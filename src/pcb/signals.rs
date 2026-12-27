//! Differential pairs (`DifferentialPairs6`), xSignals (`Board6` pin pairs, `SignalClasses`) and
//! length rules (`Rules6`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ecad_model::Board;
use ecad_model::board::{
    DiffPair, LengthRule, LengthRuleKind, NetId, NetInterner, PinRef, ValueSource, XSignal,
};

use crate::binary::Cursor;
use crate::props::Props;

use super::limits::Quota;
use super::{Coord, Expansion, kind, pcb_records, prefer_unicode};

/// Class memberships from `Classes6` and `SignalClasses`: (kind, class) → members.
#[derive(Default)]
pub(super) struct Classes {
    members: HashMap<(i64, String), Vec<String>>,
}

impl Classes {
    pub(super) fn read(
        &mut self,
        board: &mut Board,
        nets: &NetInterner,
        data: &[u8],
        named: &mut Quota,
    ) {
        // A class of a net can come in several records and name the net more than once.
        let mut numbers: HashMap<String, usize> = HashMap::new();
        let mut assigned = HashSet::new();
        for p in pcb_records(data) {
            let (Some(kind), name) = (p.int("KIND"), p.str("NAME").trim()) else {
                continue;
            };
            if name.is_empty() || !matches!(kind, NET_CLASS | PAIR_CLASS | XSIGNAL_CLASS) {
                continue;
            }
            let assign = kind == NET_CLASS && !p.bool("SUPERCLASS");
            let next = numbers.len();
            let number = *numbers.entry(name.to_owned()).or_insert(next);
            let list = self.members.entry((kind, name.to_owned())).or_default();
            for i in 0.. {
                let Some(m) = p.get(&format!("M{i}")) else {
                    break;
                };
                if assign
                    && let Some(id) = nets.get(m)
                    && let Some(net) = board.nets.get_mut(id)
                    && assigned.insert((id, number))
                    && named.take(weight(name))
                {
                    net.class.get_or_insert_with(|| name.to_owned());
                    net.classes.push(name.to_owned());
                }
                list.push(m.to_owned());
            }
        }
    }

    fn of(&self, kind: i64, class: &str) -> &[String] {
        self.members
            .get(&(kind, class.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// Invert once per kind instead of scanning all memberships for every pair or signal.
    fn by_member(&self, kind: i64, skip: &str) -> HashMap<&str, Vec<&str>> {
        let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
        for ((k, class), members) in &self.members {
            if *k == kind && class != skip {
                for member in members {
                    out.entry(member).or_default().push(class);
                }
            }
        }
        for names in out.values_mut() {
            names.sort_unstable();
            names.dedup();
        }
        out
    }
}

/// What a copied name counts for in the limit: one entry, and more when it is long.
fn weight(name: &str) -> usize {
    1 + name.len() / 64
}

/// The classes of one pair or signal, or none when they do not fit.
fn classes_of(
    memberships: &HashMap<&str, Vec<&str>>,
    name: &str,
    named: &mut Quota,
) -> Vec<String> {
    let classes = memberships.get(name).map_or(&[][..], Vec::as_slice);
    if !named.take(classes.iter().map(|c| weight(c)).sum()) {
        return Vec::new();
    }
    classes.iter().map(|c| (*c).to_owned()).collect()
}

/// The nets of each pair or xSignal, by its name.
type NetLists<'b> = HashMap<&'b str, Vec<NetId>>;

/// Net class kind in `Classes6`.
const NET_CLASS: i64 = 0;
/// Differential pair class kind.
const PAIR_CLASS: i64 = 6;
/// xSignal class kind (`SignalClasses`).
const XSIGNAL_CLASS: i64 = 10;

/// `DifferentialPairs6`: `NAME`, `POSITIVENETNAME`, `NEGATIVENETNAME`.
pub(super) fn read_diff_pairs(
    board: &mut Board,
    nets: &NetInterner,
    data: &[u8],
    classes: &Classes,
    named: &mut Quota,
) {
    let memberships = classes.by_member(PAIR_CLASS, "All Differential Pairs");
    for p in pcb_records(data) {
        let name = p.str("NAME").trim();
        let (Some(pos), Some(neg)) = (
            nets.get(p.str("POSITIVENETNAME").trim()),
            nets.get(p.str("NEGATIVENETNAME").trim()),
        ) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        board.diff_pairs.push(DiffPair {
            name: name.to_owned(),
            positive: pos,
            negative: neg,
            classes: classes_of(&memberships, name, named),
            source: ValueSource::File,
        });
    }
}

/// xSignals: `Board6` keeps `PINPAIRCOUNT` entries `PINPAIRNAME<i>` and `PINPAIRPINS<i>`
/// (`U3-5,R6-2,R6-1,D1-2,J5-3`, designator and pad joined by the last `-`).
pub(super) fn read_xsignals(
    board: &mut Board,
    props: &Props,
    classes: &Classes,
    named: &mut Quota,
) {
    let memberships = classes.by_member(XSIGNAL_CLASS, "All xSignals");
    let count = props.int("PINPAIRCOUNT").unwrap_or(0).clamp(0, 100_000);
    for i in 0..count {
        let name = props.str(&format!("PINPAIRNAME{i}")).trim();
        if name.is_empty() {
            continue;
        }
        let pins = props
            .str(&format!("PINPAIRPINS{i}"))
            .split(',')
            .filter_map(|pin| {
                let (d, n) = pin.trim().rsplit_once('-')?;
                Some(PinRef {
                    designator: d.to_owned(),
                    pad: n.to_owned(),
                })
            })
            .collect();
        board.xsignals.push(XSignal {
            name: name.to_owned(),
            pins,
            classes: classes_of(&memberships, name, named),
        });
    }
}

/// For an object without a cached expansion, only infer a value if its winning board
/// rule is known. An unresolved higher-priority scope may override a general one.
#[derive(Clone, Copy, Default)]
struct MaskRule {
    priority: Option<i64>,
    expansion: Option<Coord>,
}

#[derive(Default)]
pub(super) struct MaskRules {
    solder: HashMap<u8, MaskRule>,
    paste: HashMap<u8, MaskRule>,
}

impl MaskRules {
    pub(super) fn for_kind(&self, kind: u8) -> Expansion {
        Expansion {
            mask: self.solder.get(&kind).and_then(|r| r.expansion),
            paste: self.paste.get(&kind).and_then(|r| r.expansion),
        }
    }
}

fn mask_rule(target: &mut HashMap<u8, MaskRule>, p: &Props) {
    let scope = ungroup(p.str("SCOPE1EXPRESSION")).to_ascii_lowercase();
    let applies = match scope.as_str() {
        "isvia" | "ispad" => return,
        "isarc" => Some(kind::ARC),
        "isfill" => Some(kind::FILL),
        "isregion" => Some(kind::REGION),
        "istrack" => Some(kind::TRACK),
        _ => None,
    };
    // One value serves both sides of a multi-layer primitive. Do not infer an
    // opening from asymmetric, tented or otherwise unrecognised rules.
    let mut expansion = p.length("EXPANSION");
    if (applies.is_none() && scope != "all")
        || (p.has("SCOPE2EXPRESSION")
            && !ungroup(p.str("SCOPE2EXPRESSION")).eq_ignore_ascii_case("All"))
        || p.bool("ISTENTINGTOP")
        || p.bool("ISTENTINGBOTTOM")
        || ((p.bool("USESEPARATEEXPANSIONS") || p.has("EXPANSIONBOTTOM"))
            && p.length("EXPANSIONBOTTOM") != expansion)
    {
        expansion = None;
    }
    let rule = MaskRule {
        priority: p.int("PRIORITY"),
        expansion,
    };
    for kind in [kind::ARC, kind::FILL, kind::REGION, kind::TRACK] {
        if applies.is_some_and(|k| k != kind) {
            continue;
        }
        target
            .entry(kind)
            .and_modify(|old| {
                // Without both priorities there is no safe ordering.
                if rule.priority.is_none() || old.priority.is_none() {
                    *old = MaskRule::default();
                } else if rule.priority < old.priority {
                    *old = rule;
                } else if rule.priority == old.priority && rule.expansion != old.expansion {
                    old.expansion = None;
                }
            })
            .or_insert(rule);
    }
}

/// What a board is read with from its design rules.
pub(super) struct FileRules {
    /// Whether the solder mask of vias is measured from the edge of the hole.
    pub(super) via_mask_from_hole: bool,
    /// Between a hole and a plane.
    pub(super) plane_clearance: Option<Coord>,
    pub(super) lengths: Vec<LengthRule>,
    pub(super) masks: MaskRules,
}

/// Whether the rule is for everything.
fn is_general(p: &Props) -> bool {
    ["SCOPE1EXPRESSION", "SCOPE2EXPRESSION"].iter().all(|key| {
        let scope = ungroup(p.str(key));
        scope.is_empty() || scope.eq_ignore_ascii_case("All")
    })
}

/// Read `Rules6` once. The enabled `SolderMaskExpansion` rule for `All` or `IsVia` with
/// the lowest priority number decides whether to expand from the hole edge. Length scopes
/// can only be resolved after the board's nets, pads, pairs and xSignals are known.
pub(super) fn read_rules(data: &[u8]) -> FileRules {
    let mut masks = MaskRules::default();
    let mut c = Cursor::new(data);
    let mut best: Option<(i64, bool)> = None;
    let mut plane: Option<(i64, Coord)> = None;
    let mut rules = Vec::new();
    while c.remaining() >= 6 {
        c.skip(2);
        let mut p = Props::parse(c.block());
        prefer_unicode(&mut p);
        let scope = p.str("SCOPE1EXPRESSION");
        let enabled = !p.has("ENABLED") || p.bool("ENABLED");
        let priority = p.int("PRIORITY");
        let kind = match p.str("RULEKIND").trim().to_ascii_lowercase().as_str() {
            "pastemaskexpansion" if enabled => {
                mask_rule(&mut masks.paste, &p);
                continue;
            }
            "soldermaskexpansion" if enabled => {
                mask_rule(&mut masks.solder, &p);
                let scope = ungroup(scope);
                let priority = priority.unwrap_or(i64::MAX);
                if (scope.eq_ignore_ascii_case("All") || scope.eq_ignore_ascii_case("IsVia"))
                    && best.is_none_or(|(b, _)| priority < b)
                {
                    best = Some((priority, p.bool("SOLDERMASKFROMHOLE")));
                }
                continue;
            }
            "planeclearance" if enabled && is_general(&p) => {
                let priority = priority.unwrap_or(i64::MAX);
                if let Some(clearance) = p.length("CLEARANCE").filter(|&c| c >= 0)
                    && plane.is_none_or(|(b, _)| priority < b)
                {
                    plane = Some((priority, clearance));
                }
                continue;
            }
            "length" => LengthRuleKind::Length,
            "matchedlengths" => {
                let pairs_only = p.bool("CHECKNETSINDIFFPAIR")
                    && !p.bool("CHECKDIFFPAIRVSDIFFPAIR")
                    && !p.bool("CHECKXSIGNALS")
                    && !p.bool("CHECKOTHERS");
                if pairs_only {
                    LengthRuleKind::Skew
                } else {
                    LengthRuleKind::Matched
                }
            }
            _ => continue,
        };
        let mut rule = LengthRule {
            name: p.str("NAME").trim().to_owned(),
            kind,
            scope: scope.to_owned(),
            enabled,
            priority,
            ..LengthRule::default()
        };
        if kind == LengthRuleKind::Length {
            rule.min = p.length("MINLIMIT");
            rule.max = p.length("MAXLIMIT");
        } else {
            rule.tolerance = p.length("TOLERANCE");
        }
        rules.push(rule);
    }
    FileRules {
        via_mask_from_hole: best.is_some_and(|(_, from_hole)| from_hole),
        plane_clearance: plane.map(|(_, clearance)| clearance),
        lengths: rules,
        masks,
    }
}

/// Match the model's xSignal length calculation: a single (designator, number)
/// can refer to multiple pads, including an unconnected pad preceding a connected one.
/// Signals past the limit have no nets; the closed quota then leaves every rule unresolved.
fn signal_nets<'b>(board: &'b Board, named: &mut Quota) -> NetLists<'b> {
    let mut out: NetLists = HashMap::new();
    if board.xsignals.is_empty() {
        return out;
    }
    let mut by_pin: HashMap<(&str, &str), Vec<NetId>> = HashMap::new();
    for pad in &board.pads {
        if let Some(net) = pad.net
            && let Some(c) = pad.component.and_then(|i| board.components.get(i))
        {
            by_pin
                .entry((&c.designator, &pad.number))
                .or_default()
                .push(net);
        }
    }
    for ids in by_pin.values_mut() {
        ids.sort_unstable();
        ids.dedup();
    }
    for x in &board.xsignals {
        let nets = out.entry(&x.name).or_default();
        for pin in &x.pins {
            if let Some(ids) = by_pin.get(&(pin.designator.as_str(), pin.pad.as_str())) {
                if !named.take(ids.len()) {
                    return out;
                }
                nets.extend_from_slice(ids);
            }
        }
    }
    out
}

/// Strip redundant grouping from an otherwise simple filter. A compound
/// expression still fails the strict token or single-argument checks below.
pub(crate) fn ungroup(mut scope: &str) -> &str {
    scope = scope.trim();
    while let Some(inner) = scope.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        scope = inner.trim();
    }
    scope
}

/// Only a single quoted argument is supported. Reject combined queries such as
/// `InxSignal('A') Or InxSignal('B')` instead of reading the whole expression as a name.
pub(crate) fn argument(scope: &str) -> Option<(&str, Cow<'_, str>)> {
    let (function, args) = ungroup(scope).split_once('(')?;
    let args = args.strip_suffix(')')?.trim();
    let q = args.chars().next()?;
    if !matches!(q, '\'' | '"') {
        return None;
    }
    let name = args.strip_prefix(q)?.strip_suffix(q)?;
    let function = function.trim_end();
    if !name.contains(q) {
        return Some((function, Cow::Borrowed(name)));
    }
    // A doubled delimiter escapes an embedded quote. Any unmatched
    // delimiter closes the literal early and leaves unsupported tokens.
    let mut decoded = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        if c == q && chars.next() != Some(q) {
            return None;
        }
        decoded.push(c);
    }
    Some((function, Cow::Owned(decoded)))
}

/// Resolve simple scopes while keeping the original query text. `All` and unsupported
/// expressions leave the resolved lists empty.
pub(super) fn resolve_length_rules(
    rules: &mut [LengthRule],
    board: &Board,
    classes: &Classes,
    nets: &NetInterner,
    named: &mut Quota,
) {
    if rules.is_empty() {
        return;
    }
    let mut pairs: NetLists = HashMap::new();
    for pair in &board.diff_pairs {
        pairs
            .entry(&pair.name)
            .or_default()
            .extend([pair.positive, pair.negative]);
    }
    let signals = signal_nets(board, named);
    for rule in rules {
        if resolve_scope(rule, board, classes, nets, (&pairs, &signals), named).is_none() {
            rule.nets = Vec::new();
            rule.xsignals = Vec::new();
        }
        rule.nets.sort_unstable();
        rule.nets.dedup();
    }
}

/// Fills in the nets and xSignals of one rule. `None` when they do not fit in the limit.
fn resolve_scope(
    rule: &mut LengthRule,
    board: &Board,
    classes: &Classes,
    nets: &NetInterner,
    (pairs, signals): (&NetLists, &NetLists),
    named: &mut Quota,
) -> Option<()> {
    let Some((function, name)) = argument(&rule.scope) else {
        return Some(());
    };
    let name = name.as_ref();
    // Every member is weighed, also one that names nothing: looking it up takes the time.
    let mut take = |n: usize| named.take(n).then_some(());
    match function.to_ascii_lowercase().as_str() {
        "innet" => {
            take(1)?;
            rule.nets.extend(nets.get(name));
        }
        "innetclass" if name == "All Nets" => {
            take(board.nets.len())?;
            rule.nets.extend(0..board.nets.len());
        }
        "innetclass" => {
            let members = classes.of(NET_CLASS, name);
            take(members.len())?;
            rule.nets.extend(members.iter().filter_map(|n| nets.get(n)));
        }
        "indifferentialpair" => {
            let ids = pairs.get(name).map_or(&[][..], Vec::as_slice);
            take(ids.len())?;
            rule.nets.extend_from_slice(ids);
        }
        "indifferentialpairclass" if name == "All Differential Pairs" => {
            take(2 * board.diff_pairs.len())?;
            rule.nets.extend(pairs.values().flatten());
        }
        "indifferentialpairclass" => {
            for member in classes.of(PAIR_CLASS, name) {
                let ids = pairs.get(member.as_str()).map_or(&[][..], Vec::as_slice);
                take(1 + ids.len())?;
                rule.nets.extend_from_slice(ids);
            }
        }
        "inxsignal" => {
            if signals.contains_key(name) {
                take(weight(name))?;
                rule.xsignals.push(name.to_owned());
            }
        }
        "inxsignalclass" if name == "All xSignals" => {
            take(board.xsignals.iter().map(|x| weight(&x.name)).sum())?;
            rule.xsignals
                .extend(board.xsignals.iter().map(|x| x.name.clone()));
        }
        "inxsignalclass" => {
            let members = classes.of(XSIGNAL_CLASS, name);
            take(members.iter().map(|m| weight(m)).sum())?;
            let mut seen = HashSet::new();
            rule.xsignals.extend(
                members
                    .iter()
                    .filter(|s| signals.contains_key(s.as_str()) && seen.insert(s.as_str()))
                    .cloned(),
            );
        }
        _ => {}
    }
    for signal in &rule.xsignals {
        if let Some(ids) = signals.get(signal.as_str()) {
            take(ids.len())?;
            rule.nets.extend_from_slice(ids);
        }
    }
    Some(())
}
