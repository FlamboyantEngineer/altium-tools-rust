//! The parameters that a board keeps of its parts (`PrimitiveParameters`), and the ids of parts and pads.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use ecad_model::board::Component;

use super::pcb_records;
use crate::props::records;

/// Adds the parameters to the properties of the parts. A property that is there keeps its value.
pub(super) fn read(data: &[u8], components: &mut [Component]) {
    let by_id: HashMap<String, usize> = components
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((c.id.clone()?, i)))
        .collect();
    // The names of the properties of each part, without regard to case.
    let mut known: HashMap<usize, HashSet<String>> = HashMap::new();
    let mut records = pcb_records(data).into_iter();
    while let Some(head) = records.next() {
        let count = head.int("COUNT").and_then(|n| usize::try_from(n).ok());
        let parameters = records.by_ref().take(count.unwrap_or(0));
        let number = head.str("ID").trim().strip_prefix("Component#");
        let id = head.str("PRIMITIVEID").trim();
        let part = match number {
            Some(number) => by_id.get(id).copied().or_else(|| {
                // The number tells the part only when the part has no id.
                let number: usize = number.parse().ok()?;
                components.get(number)?.id.is_none().then_some(number)
            }),
            None => None,
        };
        // Other groups hold what Altium Designer works out itself, or what a variant changes.
        let own = head.str("APPURTENANCE").is_empty() && head.str("VARIANTGUID").is_empty();
        let part = part.filter(|_| own);
        let component = part.and_then(|i| Some((i, components.get_mut(i)?)));
        let Some((index, component)) = component else {
            parameters.for_each(drop);
            continue;
        };
        let known = known.entry(index).or_insert_with(|| {
            let names = component.properties.keys();
            names.map(|name| name.to_lowercase()).collect()
        });
        for parameter in parameters {
            // An equals sign is written as two braces.
            let text = |key: &str| parameter.str(key).replace("{}", "=");
            let name = text("NAME");
            if !name.is_empty() && known.insert(name.to_lowercase()) {
                component.properties.insert(name, text("VALUE"));
            }
        }
    }
}

/// The ids of the pads by their index in `Pads6`.
pub(super) fn pad_ids(data: &[u8]) -> HashMap<usize, String> {
    let mut ids = HashMap::new();
    for p in records(data) {
        if p.str("PRIMITIVEOBJECTID")
            .trim()
            .eq_ignore_ascii_case("Pad")
            && let Some(index) = p.int("PRIMITIVEINDEX")
            && let Ok(index) = usize::try_from(index)
            && let id = p.str("UNIQUEID").trim()
            && !id.is_empty()
        {
            ids.insert(index, id.to_owned());
        }
    }
    let twice = repeated(ids.values().map(String::as_str));
    let twice: HashSet<String> = twice.into_iter().map(str::to_owned).collect();
    ids.retain(|_, id| !twice.contains(id));
    ids
}

/// The values that come more than once.
pub(super) fn repeated<T: Copy + Eq + Hash>(values: impl Iterator<Item = T>) -> HashSet<T> {
    let mut seen = HashSet::new();
    values.filter(|value| !seen.insert(*value)).collect()
}
