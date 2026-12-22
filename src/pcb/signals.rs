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

use super::{pcb_records, prefer_unicode};

/// Class memberships from `Classes6` and `SignalClasses`: (kind, class) → members.
#[derive(Default)]
pub(super) struct Classes {
    members: HashMap<(i64, String), Vec<String>>,
}

impl Classes {
    pub(super) fn read(&mut self, board: &mut Board, nets: &NetInterner, data: &[u8]) {
        for p in pcb_records(data) {
            let (Some(kind), name) = (p.int("KIND"), p.str("NAME").trim()) else {
                continue;
            };
            if name.is_empty() || !matches!(kind, NET_CLASS | PAIR_CLASS | XSIGNAL_CLASS) {
                continue;
            }
            // A net keeps its first non-superclass assignment. The rules below can
            // still refer to any of its other classes.
            let assign = kind == NET_CLASS && !p.bool("SUPERCLASS");
            let list = self.members.entry((kind, name.to_owned())).or_default();
            for i in 0.. {
                let Some(m) = p.get(&format!("M{i}")) else {
                    break;
                };
                if assign
                    && let Some(id) = nets.get(m)
                    && board.nets[id].class.is_none()
                {
                    board.nets[id].class = Some(name.to_owned());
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
            classes: memberships
                .get(name)
                .into_iter()
                .flatten()
                .map(|s| (*s).to_owned())
                .collect(),
            source: ValueSource::File,
        });
    }
}

/// xSignals: `Board6` keeps `PINPAIRCOUNT` entries `PINPAIRNAME<i>` and `PINPAIRPINS<i>`
/// (`U3-5,R6-2,R6-1,D1-2,J5-3`, designator and pad joined by the last `-`).
pub(super) fn read_xsignals(board: &mut Board, props: &Props, classes: &Classes) {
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
            classes: memberships
                .get(name)
                .into_iter()
                .flatten()
                .map(|s| (*s).to_owned())
                .collect(),
        });
    }
}

/// Read `Rules6` once. The enabled `SolderMaskExpansion` rule for `All` or `IsVia` with
/// the lowest priority number decides whether to expand from the hole edge. Length scopes
/// can only be resolved after the board's nets, pads, pairs and xSignals are known.
pub(super) fn read_rules(data: &[u8]) -> (bool, Vec<LengthRule>) {
    let mut c = Cursor::new(data);
    let mut best: Option<(i64, bool)> = None;
    let mut rules = Vec::new();
    while c.remaining() >= 6 {
        c.skip(2);
        let mut p = Props::parse(c.block());
        prefer_unicode(&mut p);
        let scope = p.str("SCOPE1EXPRESSION");
        let enabled = !p.has("ENABLED") || p.bool("ENABLED");
        let priority = p.int("PRIORITY");
        let kind = match p.str("RULEKIND").trim().to_ascii_lowercase().as_str() {
            "soldermaskexpansion" => {
                let scope = ungroup(scope);
                let priority = priority.unwrap_or(i64::MAX);
                if enabled
                    && (scope.eq_ignore_ascii_case("All") || scope.eq_ignore_ascii_case("IsVia"))
                    && best.is_none_or(|(b, _)| priority < b)
                {
                    best = Some((priority, p.bool("SOLDERMASKFROMHOLE")));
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
    (best.is_some_and(|(_, from_hole)| from_hole), rules)
}

/// Match the model's xSignal length calculation: a single (designator, number)
/// can refer to multiple pads, including an unconnected pad preceding a connected one.
fn signal_nets(board: &Board) -> HashMap<&str, Vec<NetId>> {
    let mut out: HashMap<&str, Vec<NetId>> = HashMap::new();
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
    for x in &board.xsignals {
        let nets = out.entry(&x.name).or_default();
        for pin in &x.pins {
            if let Some(ids) = by_pin.get(&(pin.designator.as_str(), pin.pad.as_str())) {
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
) {
    if rules.is_empty() {
        return;
    }
    let mut pairs: HashMap<&str, Vec<NetId>> = HashMap::new();
    for pair in &board.diff_pairs {
        pairs
            .entry(&pair.name)
            .or_default()
            .extend([pair.positive, pair.negative]);
    }
    let signals = signal_nets(board);
    for rule in rules {
        let Some((function, name)) = argument(&rule.scope) else {
            continue;
        };
        let name = name.as_ref();
        match function.to_ascii_lowercase().as_str() {
            "innet" => rule.nets.extend(nets.get(name)),
            "innetclass" if name == "All Nets" => rule.nets.extend(0..board.nets.len()),
            "innetclass" => rule.nets.extend(
                classes
                    .of(NET_CLASS, name)
                    .iter()
                    .filter_map(|n| nets.get(n)),
            ),
            "indifferentialpair" => rule.nets.extend(pairs.get(name).into_iter().flatten()),
            "indifferentialpairclass" if name == "All Differential Pairs" => {
                rule.nets.extend(pairs.values().flatten());
            }
            "indifferentialpairclass" => {
                for member in classes.of(PAIR_CLASS, name) {
                    if let Some(ids) = pairs.get(member.as_str()) {
                        rule.nets.extend_from_slice(ids);
                    }
                }
            }
            "inxsignal" => {
                if signals.contains_key(name) {
                    rule.xsignals.push(name.to_owned());
                }
            }
            "inxsignalclass" if name == "All xSignals" => {
                rule.xsignals
                    .extend(board.xsignals.iter().map(|x| x.name.clone()));
            }
            "inxsignalclass" => {
                let mut seen = HashSet::new();
                rule.xsignals.extend(
                    classes
                        .of(XSIGNAL_CLASS, name)
                        .iter()
                        .filter(|s| signals.contains_key(s.as_str()) && seen.insert(s.as_str()))
                        .cloned(),
                );
            }
            _ => continue,
        }
        for signal in &rule.xsignals {
            if let Some(ids) = signals.get(signal.as_str()) {
                rule.nets.extend_from_slice(ids);
            }
        }
        rule.nets.sort_unstable();
        rule.nets.dedup();
    }
}
