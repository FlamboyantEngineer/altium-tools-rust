//! Altium document expressions. Resolve display text after collecting the
//! parameters, so the same values reach analysis, vector drawings and meshes.

use std::collections::{BTreeMap, HashMap};

use ecad_model::{board::Board, schematic::Sheet};

/// A document may use nested parameters. Bound both recursion and total
/// substitutions, including exponential chains that expand to empty strings.
const MAX_TEXT: usize = 65_536;

pub(crate) struct Parameters {
    values: HashMap<String, String>,
}

impl Parameters {
    pub(crate) fn new(project: &BTreeMap<String, String>, at: &crate::DocumentTime) -> Self {
        let mut values: HashMap<String, String> = project
            .iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
            .collect();
        // Unreleased documents have no managed revision. Altium prints an
        // explicit failure message for this built-in rather than a value.
        values
            .entry("ITEMREVISION".into())
            .or_insert_with(|| "ItemRevision not interpreted".into());
        let crate::DocumentTime { date, time } = at;
        for key in ["CURRENTDATE", "PRINT_DATE"] {
            values.insert(key.into(), date.clone());
        }
        for key in ["CURRENTTIME", "PRINT_TIME"] {
            values.insert(key.into(), time.clone());
        }
        Self { values }
    }

    fn value(&self, key: &str, budget: &mut usize, depth: u8) -> Option<String> {
        if depth >= 16 {
            return None;
        }
        *budget = budget.checked_sub(1)?;
        let key = key.trim().to_ascii_uppercase();
        let raw = self
            .values
            .get(&key)
            .filter(|s| !s.is_empty() && s.as_str() != "*")?;
        if let Some(expr) = raw.strip_prefix('=') {
            self.expression(expr, budget, depth + 1)
        } else {
            (raw.len() <= MAX_TEXT).then(|| raw.clone())
        }
    }

    /// Concatenation accepts quoted literal fragments, including doubled
    /// apostrophes, and unquoted parameter names. Never partially evaluate a
    /// malformed expression or silently erase an unavailable parameter.
    fn expression(&self, expr: &str, budget: &mut usize, depth: u8) -> Option<String> {
        if expr.len() > MAX_TEXT {
            return None;
        }
        let mut rest = expr.trim();
        let mut text = String::new();
        loop {
            if let Some(mut quoted) = rest.strip_prefix('\'') {
                loop {
                    let (part, tail) = quoted.split_once('\'')?;
                    text.push_str(part);
                    if let Some(next) = tail.strip_prefix('\'') {
                        text.push('\'');
                        quoted = next;
                    } else {
                        rest = tail.trim_start();
                        break;
                    }
                }
            } else {
                let end = rest.find('+').unwrap_or(rest.len());
                let key = rest[..end].trim();
                if key.is_empty() {
                    return None;
                }
                text.push_str(&self.value(key, budget, depth)?);
                rest = &rest[end..];
            }
            if text.len() > MAX_TEXT {
                return None;
            }
            if rest.is_empty() {
                return Some(text);
            }
            rest = rest.strip_prefix('+')?.trim_start();
        }
    }

    fn resolve(&self, text: &mut String) {
        let mut budget = 512;
        if let Some(expr) = text.strip_prefix('=')
            && let Some(result) = self.expression(expr, &mut budget, 0)
        {
            *text = result;
        }
    }

    pub(crate) fn sheet(&self, sheet: &mut Sheet) {
        let mut local = Self {
            values: self.values.clone(),
        };
        for (key, value) in &sheet.title_block {
            if !value.is_empty() && value != "*" {
                local.values.insert(key.to_ascii_uppercase(), value.clone());
            }
        }
        local.values.insert(
            "DOCUMENTNAME".into(),
            crate::project::file_part(&sheet.file_name).into(),
        );
        local
            .values
            .insert("DOCUMENTFULLPATHANDNAME".into(), sheet.file_name.clone());
        for t in sheet
            .texts
            .iter_mut()
            .chain(sheet.text_boxes.iter_mut().map(|b| &mut b.text))
            .chain(sheet.hyperlinks.iter_mut().map(|h| &mut h.text))
        {
            local.resolve(&mut t.text);
        }
        for sym in &mut sheet.symbols {
            for f in &mut sym.fields {
                local.resolve(&mut f.text.text);
            }
            local.resolve(&mut sym.value);
        }
        // Retain source parameters alongside resolved canonical title fields.
        for key in [
            "title",
            "revision",
            "date",
            "company",
            "sheet_number",
            "sheet_count",
        ] {
            if let Some(v) = sheet.title_block.get_mut(key) {
                local.resolve(v);
            }
        }
    }

    pub(crate) fn board(&self, board: &mut Board) {
        for item in &mut board.texts {
            let text = &mut item.text.text;
            self.resolve(text);
            if text.len() > MAX_TEXT || !text.contains('.') {
                continue;
            }
            let mut budget = 512;
            if let Some(key) = text.trim().strip_prefix('.')
                && let Some(v) = self.value(key, &mut budget, 0)
            {
                *text = v;
                continue;
            }
            // PCB special strings may also be embedded as '.Name' in
            // ordinary text. Unknown fields stay verbatim.
            let mut rest = text.as_str();
            let mut result = String::new();
            while let Some((before, after)) = rest.split_once("'.") {
                let Some((key, tail)) = after.split_once('\'') else {
                    break;
                };
                result.push_str(before);
                if let Some(v) = self.value(key, &mut budget, 0) {
                    result.push_str(&v);
                } else {
                    result.push_str("'.");
                    result.push_str(key);
                    result.push('\'');
                }
                rest = tail;
                if result.len() > MAX_TEXT {
                    break;
                }
            }
            if result.len() + rest.len() <= MAX_TEXT && rest.len() != text.len() {
                result.push_str(rest);
                *text = result;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_are_bounded_and_leave_unknown_names_and_cycles_intact() {
        let p = Parameters::new(
            &[
                ("A".into(), "=B+B".into()),
                ("B".into(), "=A".into()),
                ("N".into(), "42".into()),
            ]
            .into(),
            &crate::DocumentTime::now(),
        );
        for s in ["=A", "=Unknown", "=N+'unterminated", "=N+", "=N+Unknown"] {
            let mut t = s.to_owned();
            p.resolve(&mut t);
            assert_eq!(t, s);
        }
        let mut t = "='It''s + ' + n".to_owned();
        p.resolve(&mut t);
        assert_eq!(t, "It's + 42");
    }
}
