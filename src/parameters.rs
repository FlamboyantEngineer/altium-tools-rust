//! Altium document expressions. Resolve display text after collecting the
//! parameters, so the same values reach analysis, vector drawings and meshes.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use ecad_model::{
    Diagnostic,
    board::{Board, TextRole},
    schematic::{SchSymbol, Sheet},
};

use crate::props::fold;

/// A document may use nested parameters. Bound both recursion and total
/// substitutions, including exponential chains that expand to empty strings.
const MAX_TEXT: usize = 65_536;
/// Lookups of parameters for one text, those inside the values included.
const MAX_LOOKUPS: usize = 512;
/// Levels of values inside values.
const MAX_DEPTH: u8 = 16;
/// Bytes read and written to resolve all texts of a document, or of a project. A text of a few
/// bytes can print a parameter of 64 kB, and a file can hold very many such texts. Real designs
/// need well under one megabyte.
const MAX_WORK: usize = 64 << 20;

#[derive(Default)]
pub(crate) struct Parameters<'a> {
    /// By folded name.
    values: HashMap<String, String>,
    // Component fields shadow document parameters without copying the
    // entire project and title block for every placed part.
    document: Option<&'a HashMap<String, String>>,
    /// What each parameter resolved to, so that a long value is read once and not once per use.
    known: RefCell<HashMap<String, Known>>,
    /// Shared by everything resolved for one document or project.
    allowance: Rc<Allowance>,
}

/// What is left of [`MAX_WORK`].
struct Allowance {
    left: Cell<usize>,
    used_up: Cell<bool>,
}

impl Default for Allowance {
    fn default() -> Self {
        Self {
            left: Cell::new(MAX_WORK),
            used_up: Cell::new(false),
        }
    }
}

impl Allowance {
    /// Takes `bytes`, or refuses, then and from then on, when less is left.
    fn charge(&self, bytes: usize) -> bool {
        if let Some(left) = self.left.get().checked_sub(bytes) {
            self.left.set(left);
            true
        } else {
            self.left.set(0);
            self.used_up.set(true);
            false
        }
    }
}

/// A resolved parameter with what it took, so that the limits of a text do not depend on what
/// was resolved before it.
struct Known {
    text: Option<Rc<str>>,
    lookups: usize,
    /// Levels of values below this one.
    levels: u8,
}

/// The progress of one text.
struct Walk {
    lookups_left: usize,
    deepest: u8,
    /// A limit was reached: the result says nothing about the parameter itself.
    cut: bool,
}

impl Walk {
    fn new() -> Self {
        Self {
            lookups_left: MAX_LOOKUPS,
            deepest: 0,
            cut: false,
        }
    }
}

impl Parameters<'_> {
    pub(crate) fn new(project: &BTreeMap<String, String>, at: &crate::DocumentTime) -> Self {
        let mut values: HashMap<String, String> =
            project.iter().map(|(k, v)| (fold(k), v.clone())).collect();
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
            ..Self::default()
        }
    }

    /// The warning that texts were left as written because all of them together need too much.
    pub(crate) fn limit(&self) -> Option<Diagnostic> {
        self.allowance.used_up.get().then(|| {
            Diagnostic::warning(
                "altium.text.limit",
                format!(
                    "The computed texts need more than {} MiB; the rest are left as written",
                    MAX_WORK >> 20
                ),
            )
        })
    }

    /// Takes `bytes` from the document's allowance.
    fn charge(&self, bytes: usize, walk: &mut Walk) -> Option<()> {
        walk.cut |= !self.allowance.charge(bytes);
        (!walk.cut).then_some(())
    }

    fn value(&self, key: &str, walk: &mut Walk, depth: u8) -> Option<Rc<str>> {
        if depth >= MAX_DEPTH || walk.lookups_left == 0 {
            walk.cut = true;
            return None;
        }
        walk.lookups_left -= 1;
        walk.deepest = walk.deepest.max(depth);
        let key = fold(key.trim());
        if let Some(known) = self.known.borrow().get(&key) {
            // `value` never nests deeper than MAX_DEPTH, so this cannot overflow.
            let deepest = depth + known.levels;
            if deepest >= MAX_DEPTH || known.lookups > walk.lookups_left {
                walk.cut = true;
                return None;
            }
            walk.lookups_left -= known.lookups;
            walk.deepest = walk.deepest.max(deepest);
            return known.text.clone();
        }
        // `*` is Altium's "not set" value and is printed as it is.
        let raw = self
            .values
            .get(&key)
            .or_else(|| self.document?.get(&key))
            .filter(|s| !s.is_empty())?;
        let before = walk.lookups_left;
        let above = std::mem::replace(&mut walk.deepest, depth);
        let text = if let Some(expr) = raw.strip_prefix('=') {
            self.expression(expr, walk, depth + 1).map(Rc::from)
        } else if raw.len() <= MAX_TEXT {
            self.charge(raw.len(), walk)?;
            Some(Rc::from(raw.as_str()))
        } else {
            None
        };
        if !walk.cut {
            self.known.borrow_mut().insert(
                key,
                Known {
                    text: text.clone(),
                    lookups: before - walk.lookups_left,
                    levels: walk.deepest - depth,
                },
            );
        }
        walk.deepest = walk.deepest.max(above);
        text
    }

    /// Concatenation accepts quoted literal fragments, including doubled
    /// apostrophes, and unquoted parameter names. Never partially evaluate a
    /// malformed expression or silently erase an unavailable parameter.
    fn expression(&self, expr: &str, walk: &mut Walk, depth: u8) -> Option<String> {
        if expr.len() > MAX_TEXT {
            return None;
        }
        self.charge(expr.len(), walk)?;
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
                let value = self.value(key, walk, depth)?;
                self.charge(value.len(), walk)?;
                text.push_str(&value);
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
        if let Some(expr) = text.strip_prefix('=')
            && let Some(result) = self.expression(expr, &mut Walk::new(), 0)
        {
            *text = result;
        }
    }

    pub(crate) fn sheet(&self, sheet: &mut Sheet) {
        let mut local = Self {
            values: self.values.clone(),
            allowance: Rc::clone(&self.allowance),
            ..Self::default()
        };
        for (key, value) in &sheet.title_block {
            if value.is_empty() {
                continue;
            }
            let key = fold(key);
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
            ("DocumentNumber", "document_number"),
            ("DrawnBy", "drawn_by"),
        ] {
            if let Some(value) = local.value(name, &mut Walk::new(), 0) {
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
                .map(|f| (fold(&f.name), f.text.text.clone()))
                .collect(),
            document: Some(&self.values),
            known: RefCell::default(),
            allowance: Rc::clone(&self.allowance),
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

/// Gives the description of the component's record and the datasheet the names that all readers use. An empty
/// datasheet placeholder must not hide a real component link.
fn canonical_properties(sym: &mut SchSymbol) {
    let usable = |value: &str| !matches!(value.trim(), "" | "*");
    let own = sym.properties.remove("COMPONENTDESCRIPTION");
    if let Some(description) = own.filter(|v| usable(v)) {
        sym.properties.insert("description".to_owned(), description);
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
    let own = Allowance::default();
    let allowance = params.map_or(&own, |p| &p.allowance);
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
            if let Some(value) = value
                && allowance.charge(value.len())
            {
                text.clone_from(value);
            }
        }
        if let Some(params) = params {
            params.resolve(text);
        }
        if text.len() > MAX_TEXT || !text.contains('.') {
            continue;
        }
        let mut walk = Walk::new();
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
                _ => {
                    return params?
                        .value(key, &mut walk, 0)
                        .filter(|v| allowance.charge(v.len()));
                }
            };
            (value.len() <= MAX_TEXT && allowance.charge(value.len())).then(|| Rc::from(value))
        };
        if let Some(key) = text.trim().strip_prefix('.')
            && let Some(v) = lookup(key)
        {
            *text = v.to_string();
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
            &crate::DocumentTime::default(),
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
            &crate::DocumentTime::default(),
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

    #[test]
    fn names_match_without_case_beyond_ascii() {
        let p = Parameters::new(
            &[("R\u{e9}vision".into(), "B".into())].into(),
            &crate::DocumentTime::default(),
        );
        let mut t = "=R\u{c9}VISION".to_owned();
        p.resolve(&mut t);
        assert_eq!(t, "B");
    }

    /// The limits of one text hold whatever was resolved before it.
    #[test]
    fn limits_do_not_depend_on_what_is_known() {
        // Pn needs n levels below it, and Dn twice the lookups of the one before: 513 and more lookups from D9.
        let mut values: BTreeMap<String, String> = (1..20)
            .map(|i| (format!("P{i}"), format!("=P{}", i - 1)))
            .collect();
        values.insert("P0".into(), "x".into());
        values.insert("D0".into(), "x".into());
        for i in 1..10 {
            values.insert(format!("D{i}"), format!("=D{0}+D{0}", i - 1));
        }
        let at = crate::DocumentTime::default();
        for order in [1, -1] {
            let p = Parameters::new(&values, &at);
            for i in 0..20 {
                let i = if order > 0 { i } else { 19 - i };
                let mut t = format!("=P{i}");
                p.resolve(&mut t);
                assert_eq!(t == "x", i <= 15, "{order} P{i}: {t}");
                if i < 10 {
                    let mut t = format!("=D{i}");
                    p.resolve(&mut t);
                    assert_eq!(!t.starts_with('='), i <= 8, "{order} D{i}: {t}");
                }
            }
        }
    }

    /// A long value printed by very many board texts.
    #[test]
    fn board_texts_share_one_allowance() {
        let long = "x".repeat(60_000);
        let p = Parameters::new(
            &[("LONG".into(), long)].into(),
            &crate::DocumentTime::default(),
        );
        let mut board = Board::default();
        for text in ["=Long", ".Long", "a '.Long'"].iter().cycle().take(3000) {
            board.texts.push(ecad_model::board::BoardText {
                layer: ecad_model::layer::Layer::TOP_COPPER,
                text: ecad_model::geometry::Text {
                    text: (*text).to_owned(),
                    position: ecad_model::geometry::Point::default(),
                    rotation: 0.0,
                    style: ecad_model::geometry::TextStyle::default(),
                    visible: true,
                },
                component: None,
                role: TextRole::Plain,
                knockout: false,
                frame: None,
                id: None,
            });
        }
        board_texts(&mut board, "a.PcbDoc", Some(&p));
        let size: usize = board.texts.iter().map(|t| t.text.text.len()).sum();
        assert!(size <= MAX_WORK + 3000 * 16, "{size}");
        assert!(size > MAX_WORK / 4, "{size}");
        assert_eq!(p.limit().unwrap().code, "altium.text.limit");
    }
}
