//! Altium document expressions. Resolve display text after collecting the
//! parameters, so the same values reach analysis, vector drawings and meshes.

use std::collections::{BTreeMap, HashMap};

use ecad_model::{
    board::{Board, TextRole},
    schematic::{SchSymbol, Sheet},
};

/// A document may use nested parameters. Bound both recursion and total
/// substitutions, including exponential chains that expand to empty strings.
const MAX_TEXT: usize = 65_536;

#[derive(Default)]
pub(crate) struct Parameters<'a> {
    values: HashMap<String, String>,
    // Component fields shadow document parameters without copying the
    // entire project and title block for every placed part.
    document: Option<&'a HashMap<String, String>>,
}

impl Parameters<'_> {
    pub(crate) fn new(project: &BTreeMap<String, String>, at: &crate::DocumentTime) -> Self {
        let mut values: HashMap<String, String> = project
            .iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
            .collect();
        // Unreleased documents are not managed items. Altium prints an explicit
        // failure message for these built-ins rather than a value.
        for name in ["Item", "ItemRevision", "ItemAndRevision"] {
            values
                .entry(name.to_ascii_uppercase())
                .or_insert_with(|| format!("{name} not interpreted"));
        }
        let crate::DocumentTime { date, time } = at;
        for key in ["CURRENTDATE", "PRINT_DATE"] {
            values.insert(key.into(), date.clone());
        }
        for key in ["CURRENTTIME", "PRINT_TIME"] {
            values.insert(key.into(), time.clone());
        }
        Self {
            values,
            document: None,
        }
    }

    fn value(&self, key: &str, budget: &mut usize, depth: u8) -> Option<String> {
        if depth >= 16 {
            return None;
        }
        *budget = budget.checked_sub(1)?;
        let key = key.trim().to_ascii_uppercase();
        // `*` is Altium's "not set" value and is printed as it is.
        let raw = self
            .values
            .get(&key)
            .or_else(|| self.document?.get(&key))
            .filter(|s| !s.is_empty())?;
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
            document: None,
        };
        for (key, value) in &sheet.title_block {
            if value.is_empty() {
                continue;
            }
            let key = key.to_ascii_uppercase();
            // An unset (`*`) sheet parameter defers to a project value of the same name.
            if value == "*" {
                local.values.entry(key).or_insert_with(|| value.clone());
            } else {
                local.values.insert(key, value.clone());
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
            local.component(sym);
        }
        // Resolve the canonical fields with the same precedence, recursion
        // limits and clock as the sheet text. Keep the source parameters.
        for (name, canonical) in [
            ("Title", "title"),
            ("Revision", "revision"),
            ("Date", "date"),
            ("CompanyName", "company"),
            ("SheetNumber", "sheet_number"),
            ("SheetTotal", "sheet_count"),
        ] {
            if let Some(value) = local.value(name, &mut 512, 0) {
                let value = value.trim();
                if !value.is_empty() && value != "*" {
                    sheet.title_block.insert(canonical.into(), value.into());
                }
            }
        }
    }

    /// Resolve against a snapshot so forward references, concatenations and
    /// cycles behave identically in fields, the BOM and canonical metadata.
    pub(crate) fn component(&self, sym: &mut SchSymbol) {
        let local = Parameters {
            values: sym
                .fields
                .iter()
                .filter(|f| !f.name.is_empty())
                .map(|f| (f.name.to_ascii_uppercase(), f.text.text.clone()))
                .collect(),
            document: Some(&self.values),
        };
        for f in &mut sym.fields {
            local.resolve(&mut f.text.text);
        }
        for frame in &mut sym.text_boxes {
            local.resolve(&mut frame.text.text);
        }
        for value in sym.properties.values_mut() {
            local.resolve(value);
        }
        let field = |name: &str| {
            sym.fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .map(|f| f.text.text.clone())
        };
        sym.value = field("Comment")
            .or_else(|| field("Value"))
            .unwrap_or_default();
        if sym.designator.is_empty() {
            sym.designator = field("Designator").unwrap_or_default();
        } else {
            local.resolve(&mut sym.designator);
        }
        canonical_properties(sym);
    }
}

/// Keep tool-specific keys alongside the canonical source facts. An empty
/// datasheet placeholder must not hide a real component link.
fn canonical_properties(sym: &mut SchSymbol) {
    let usable = |value: &str| !matches!(value.trim(), "" | "*");
    if let Some(description) = sym
        .properties
        .get("COMPONENTDESCRIPTION")
        .filter(|v| usable(v))
    {
        sym.properties
            .insert("description".to_owned(), description.clone());
    }
    let mut direct = None;
    let mut links = BTreeMap::<u32, (bool, Option<&String>)>::new();
    for (key, value) in &sym.properties {
        if !usable(value) {
            continue;
        }
        let key = key.to_ascii_uppercase();
        if matches!(key.as_str(), "DATASHEET" | "DATASHEET URL" | "DATASHEETURL") {
            direct = Some(value);
            break;
        }
        if let Some(suffix) = key.strip_prefix("COMPONENTLINK") {
            if let Some(index) = suffix.strip_suffix("URL").and_then(|n| n.parse().ok()) {
                links.entry(index).or_default().1 = Some(value);
            } else if let Some(index) = suffix
                .strip_suffix("DESCRIPTION")
                .and_then(|n| n.parse().ok())
            {
                links.entry(index).or_default().0 =
                    value.to_ascii_lowercase().contains("datasheet");
            }
        }
    }
    let datasheet = direct.or_else(|| {
        links
            .into_values()
            .find_map(|(is_sheet, url)| url.filter(|_| is_sheet))
    });
    if let Some(url) = datasheet {
        sym.properties.insert("datasheet".to_owned(), url.clone());
    }
}

/// Resolve PCB text once physical designators are known. Library footprints
/// have no document parameters and keep their component placeholders.
pub(crate) fn board_texts(board: &mut Board, file: &str, params: Option<&Parameters>) {
    for item in &mut board.texts {
        let text = &mut item.text.text;
        let component = item
            .component
            .filter(|_| params.is_some())
            .and_then(|i| board.components.get(i));
        if let Some(c) = component {
            let value = match item.role {
                TextRole::Designator
                    if text.is_empty() || text.eq_ignore_ascii_case("=Designator") =>
                {
                    Some(&c.designator)
                }
                TextRole::Value if text.is_empty() || text.eq_ignore_ascii_case("=Comment") => {
                    Some(&c.value)
                }
                _ => None,
            };
            if let Some(value) = value {
                text.clone_from(value);
            }
        }
        if let Some(params) = params {
            params.resolve(text);
        }
        if text.len() > MAX_TEXT || !text.contains('.') {
            continue;
        }
        let mut budget = 512;
        let mut lookup = |key: &str| {
            let value = match key.trim().to_ascii_uppercase().as_str() {
                "DESIGNATOR" => component?.designator.as_str(),
                "COMMENT" => component?.value.as_str(),
                "LAYER_NAME" => board
                    .layers
                    .iter()
                    .find(|l| l.layer == item.layer && !l.name.is_empty())?
                    .name
                    .as_str(),
                "PCB_FILE_NAME" => file,
                "PCB_FILE_NAME_NO_PATH" => crate::project::file_part(file),
                _ => return params?.value(key, &mut budget, 0),
            };
            (value.len() <= MAX_TEXT).then(|| value.to_owned())
        };
        if let Some(key) = text.trim().strip_prefix('.')
            && let Some(v) = lookup(key)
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
            if let Some(v) = lookup(key) {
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

    #[test]
    fn unset_and_unmanaged_title_block_strings_print_as_altium_does() {
        let p = Parameters::new(
            &[("ProjectTotal".into(), "3".into())].into(),
            &crate::DocumentTime::now(),
        );
        let mut sheet = Sheet::default();
        for (k, v) in [
            ("SheetNumber", "*"),
            ("SheetTotal", "*"),
            ("ProjectTotal", "*"),
        ] {
            sheet.title_block.insert(k.into(), v.into());
        }
        for s in [
            "=SheetNumber",
            "=sheettotal",
            "=ProjectTotal",
            "=Item",
            "=ItemRevision",
            "=ProjectTitle",
        ] {
            sheet.texts.push(ecad_model::geometry::Text {
                text: s.into(),
                position: ecad_model::geometry::Point::default(),
                rotation: 0.0,
                style: ecad_model::geometry::TextStyle::default(),
                visible: true,
            });
        }
        p.sheet(&mut sheet);
        let shown: Vec<&str> = sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(
            shown,
            [
                "*",
                "*",
                "3",
                "Item not interpreted",
                "ItemRevision not interpreted",
                "=ProjectTitle",
            ]
        );
    }
}
