//! Altium writes harness member lists as `Type=Member1,Member2`. A parent
//! sheet entry can retain an old type after a harness has been renamed.

use std::collections::{HashMap, HashSet};

use ecad_model::schematic::{LabelKind, Schematic};

#[derive(Default)]
pub(super) struct Definitions {
    // Conflicting declarations still reserve the name, but cannot authorize
    // a replacement. Member order varies between sheets.
    types: HashMap<String, Option<Vec<String>>>,
}

fn members<'a>(names: impl Iterator<Item = &'a str>) -> Option<Vec<String>> {
    let mut names: Vec<_> = names.map(|s| s.trim().to_ascii_uppercase()).collect();
    names.sort_unstable();
    if names.is_empty() || names[0].is_empty() || names.windows(2).any(|w| w[0] == w[1]) {
        return None;
    }
    Some(names)
}

impl Definitions {
    pub(super) fn read(&mut self, bytes: &[u8]) {
        for line in super::project_text(bytes)
            .trim_start_matches('\u{feff}')
            .lines()
        {
            let Some((kind, list)) = line.split_once('=') else {
                continue;
            };
            let names = members(list.split(','));
            self.types
                .entry(kind.trim().to_ascii_uppercase())
                .and_modify(|known| {
                    if *known != names {
                        *known = None;
                    }
                })
                .or_insert(names);
        }
    }

    pub(super) fn resolve(&self, schematic: &mut Schematic) -> usize {
        if self.types.is_empty() {
            return 0;
        }
        let mut known = HashSet::new();
        let mut ports = HashMap::new();
        for (i, sheet) in schematic.sheets.iter().enumerate() {
            let mut confirmed = HashSet::new();
            for connector in &sheet.harness_connectors {
                let key = connector.harness_type.trim().to_ascii_uppercase();
                known.insert(key.clone());
                if let Some(Some(expected)) = self.types.get(&key)
                    && members(connector.entries.iter().map(|e| e.name.as_str())).as_ref()
                        == Some(expected)
                {
                    confirmed.insert(key);
                }
            }
            for port in sheet
                .labels
                .iter()
                .filter(|l| l.kind == LabelKind::Hierarchical)
            {
                let name = port.text.text.trim().to_ascii_uppercase();
                if name.is_empty() {
                    continue;
                }
                let kind = port
                    .harness_type()
                    .filter(|k| confirmed.contains(&k.to_ascii_uppercase()))
                    .map(str::to_owned);
                ports
                    .entry((i, name))
                    .and_modify(|v| {
                        if *v != kind {
                            *v = None;
                        }
                    })
                    .or_insert(kind);
            }
        }
        let mut count = 0;
        for inst in &schematic.instances {
            let (Some(parent), Some(symbol)) = (inst.parent, inst.symbol) else {
                continue;
            };
            let sheet = &mut schematic.sheets[schematic.instances[parent].sheet];
            for entry in &mut sheet.sheet_symbols[symbol].pins {
                let Some(old) = entry.harness_type() else {
                    continue;
                };
                let key = old.to_ascii_uppercase();
                if known.contains(&key) || self.types.contains_key(&key) {
                    continue;
                }
                let name = entry.text.text.trim().to_ascii_uppercase();
                if let Some(Some(kind)) = ports.get(&(inst.sheet, name)) {
                    let old = old.to_owned();
                    entry.parameters.insert("SourceHarnessType".into(), old);
                    entry.parameters.insert("HarnessType".into(), kind.clone());
                    count += 1;
                }
            }
        }
        count
    }
}
