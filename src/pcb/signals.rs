//! Differential pairs (`DifferentialPairs6`), xSignals (`Board6` pin pairs, `SignalClasses`) and
//! length rules (`Rules6`).

use std::collections::HashMap;

use ecad_model::Board;
use ecad_model::board::{
    DiffPair, LengthRule, LengthRuleKind, NetId, NetInterner, PinRef, ValueSource, XSignal,
};

use crate::binary::Cursor;
use crate::props::{Props, records};

/// Class memberships from `Classes6` and `SignalClasses`: (kind, class) → members.
#[derive(Default)]
pub(super) struct Classes {
    members: HashMap<(i64, String), Vec<String>>,
}

impl Classes {
    pub(super) fn read(&mut self, data: &[u8]) {
        for p in records(data) {
            let (Some(kind), name) = (p.int("KIND"), p.str("NAME").trim()) else {
                continue;
            };
            let list = self.members.entry((kind, name.to_owned())).or_default();
            for i in 0.. {
                let Some(m) = p.get(&format!("M{i}")) else {
                    break;
                };
                list.push(m.to_owned());
            }
        }
    }

    fn of(&self, kind: i64, class: &str) -> &[String] {
        self.members
            .get(&(kind, class.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// Classes of `kind` that list `member`.
    fn containing(&self, kind: i64, member: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .members
            .iter()
            .filter(|((k, _), m)| *k == kind && m.iter().any(|x| x == member))
            .map(|((_, c), _)| c.clone())
            .collect();
        out.sort();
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
    for p in records(data) {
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
            classes: classes
                .containing(PAIR_CLASS, name)
                .into_iter()
                .filter(|c| c != "All Differential Pairs")
                .collect(),
            source: ValueSource::File,
        });
    }
}

/// xSignals: `Board6` keeps `PINPAIRCOUNT` entries `PINPAIRNAME<i>` and `PINPAIRPINS<i>`
/// (`U3-5,R6-2,R6-1,D1-2,J5-3`, designator and pad joined by the last `-`).
pub(super) fn read_xsignals(board: &mut Board, props: &Props, classes: &Classes) {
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
            classes: classes
                .containing(XSIGNAL_CLASS, name)
                .into_iter()
                .filter(|c| c != "All xSignals")
                .collect(),
        });
    }
}

/// `Length` (`MINLIMIT`, `MAXLIMIT`) and `MatchedLengths` (`TOLERANCE`) rules. A matched-length
/// rule that only checks the nets inside each differential pair is a skew rule.
pub(super) fn read_length_rules(board: &mut Board, data: &[u8], classes: &Classes) {
    let mut c = Cursor::new(data);
    while c.remaining() >= 6 {
        c.skip(2);
        let p = Props::parse(c.block());
        let kind = match p.str("RULEKIND").trim() {
            "Length" => LengthRuleKind::Length,
            "MatchedLengths" => {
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
        let scope = p.str("SCOPE1EXPRESSION").trim().to_owned();
        let (nets, xsignals) = resolve(&scope, board, classes);
        let mut rule = LengthRule {
            name: p.str("NAME").trim().to_owned(),
            kind,
            scope,
            nets,
            xsignals,
            enabled: p
                .get("ENABLED")
                .is_none_or(|e| e.trim().eq_ignore_ascii_case("TRUE")),
            priority: p.int("PRIORITY"),
            ..LengthRule::default()
        };
        if kind == LengthRuleKind::Length {
            rule.min = p.length("MINLIMIT");
            rule.max = p.length("MAXLIMIT");
        } else {
            rule.tolerance = p.length("TOLERANCE");
        }
        board.length_rules.push(rule);
    }
}

/// The nets and xSignals of a scope: `All`, `InNet`, `InNetClass`, `InDifferentialPair`,
/// `InDifferentialPairClass`, `InxSignal`, `InxSignalClass`. Anything else (combined or other
/// queries) resolves to nothing; the expression stays in the rule's `scope`.
fn resolve(scope: &str, board: &Board, classes: &Classes) -> (Vec<NetId>, Vec<String>) {
    let s = scope.trim();
    let net = |n: &str| board.net_by_name(n);
    let pair_nets = |name: &str| -> Vec<NetId> {
        board
            .diff_pairs
            .iter()
            .filter(|p| p.name == name)
            .flat_map(|p| [p.positive, p.negative])
            .collect()
    };
    let xsignal_nets = |name: &str| -> Vec<NetId> {
        board
            .xsignals
            .iter()
            .filter(|x| x.name == name)
            .flat_map(|x| x.pins.iter())
            .filter_map(|pin| {
                board.pads.iter().find(|p| {
                    p.number == pin.pad
                        && p.component
                            .and_then(|c| board.components.get(c))
                            .is_some_and(|c| c.designator == pin.designator)
                })
            })
            .filter_map(|p| p.net)
            .collect()
    };
    let arg = |f: &str| -> Option<String> {
        let rest = s.strip_prefix(f)?.trim_start().strip_prefix('(')?;
        let rest = rest.trim().strip_suffix(')')?.trim();
        let q = rest.chars().next()?;
        (matches!(q, '\'' | '"') && rest.ends_with(q) && rest.len() >= 2)
            .then(|| rest[1..rest.len() - 1].to_owned())
    };
    let mut nets: Vec<NetId> = Vec::new();
    let mut xs: Vec<String> = Vec::new();
    if s.eq_ignore_ascii_case("All") {
        // Every net: leave the list empty but say so in the scope; the rule applies to all.
    } else if let Some(a) = arg("InNet") {
        nets.extend(net(&a));
    } else if let Some(a) = arg("InNetClass") {
        nets.extend(classes.of(NET_CLASS, &a).iter().filter_map(|n| net(n)));
        if a == "All Nets" {
            nets = (0..board.nets.len()).collect();
        }
    } else if let Some(a) = arg("InDifferentialPair") {
        nets = pair_nets(&a);
    } else if let Some(a) = arg("InDifferentialPairClass") {
        if a == "All Differential Pairs" {
            nets = board
                .diff_pairs
                .iter()
                .flat_map(|p| [p.positive, p.negative])
                .collect();
        } else {
            nets = classes
                .of(PAIR_CLASS, &a)
                .iter()
                .flat_map(|p| pair_nets(p))
                .collect();
        }
    } else if let Some(a) = arg("InxSignal") {
        nets = xsignal_nets(&a);
        xs.push(a);
    } else if let Some(a) = arg("InxSignalClass") {
        xs = if a == "All xSignals" {
            board.xsignals.iter().map(|x| x.name.clone()).collect()
        } else {
            classes.of(XSIGNAL_CLASS, &a).to_vec()
        };
        nets = xs.iter().flat_map(|x| xsignal_nets(x)).collect();
    }
    nets.sort_unstable();
    nets.dedup();
    (nets, xs)
}
