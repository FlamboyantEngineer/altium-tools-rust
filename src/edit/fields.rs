//! Values and other fields of the parts on a schematic sheet.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{EditError, damaged, unsupported};
use crate::Error;
use crate::compound::Compound;
use crate::props::{Props, raw_records};
use crate::sch::rec;
use crate::write::Raw;

/// A new text for one field of one part.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldChange {
    /// The designator, such as `R1`, or the part's unique id.
    pub part: String,
    /// The name of the parameter, in any case. `Comment` is what Altium shows as the value; when it refers to another
    /// parameter, as `=Value` does, that one is changed. `Description` is that of the part. A parameter that
    /// the part does not have is added, hidden.
    pub field: String,
    /// The text it had when the change was planned. With another one the field was changed meanwhile and stays.
    /// `None` changes it in any case.
    pub was: Option<String>,
    /// The new text.
    pub text: String,
}

/// Why a field stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldConflict {
    /// The sheet has no such part.
    NoPart,
    /// Several parts have this designator; holds their unique ids.
    SeveralParts(Vec<String>),
    /// The field has another text by now, or none.
    Changed {
        /// The text, as the file has it.
        now: Option<String>,
    },
    /// The field cannot be changed: a designator, or a parameter that is locked in the library.
    Fixed,
}

/// A sheet with changed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldsChanged {
    /// The bytes of the file.
    pub bytes: Vec<u8>,
    /// The changes that were made, by their places in the list.
    pub changed: Vec<usize>,
    /// Those of them that gave the part a new parameter.
    pub added: Vec<usize>,
    /// The changes with nothing to do: the field has this text already.
    pub already: Vec<usize>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, FieldConflict)>,
    /// Where [`change_fields_in_file`](super::change_fields_in_file) kept the file as the user left it. `None` when
    /// nothing was written.
    pub backup: Option<std::path::PathBuf>,
}

/// Where a field's text is.
enum Place {
    /// A property of a record.
    At(usize, &'static str),
    /// Nowhere yet.
    New,
}

/// The records of a sheet. What a change is looked up by is found once, since a sheet can have thousands of parts.
struct Sheet {
    records: Vec<Raw>,
    parsed: Vec<Props>,
    /// By the place of a component, the places of the records it owns, in order.
    owned: HashMap<usize, Vec<usize>>,
    /// The places of the components, by designator and by unique id.
    by_designator: HashMap<String, Vec<usize>>,
    by_id: HashMap<String, Vec<usize>>,
    /// The unique ids of all records.
    ids: HashSet<String>,
}

impl Sheet {
    fn new(records: Vec<Raw>, parsed: Vec<Props>) -> Self {
        let mut sheet = Self {
            records,
            owned: HashMap::new(),
            by_designator: HashMap::new(),
            by_id: HashMap::new(),
            ids: parsed
                .iter()
                .map(|p| p.str("UNIQUEID").to_owned())
                .collect(),
            parsed,
        };
        for (i, p) in sheet.parsed.iter().enumerate() {
            // The header comes before the record that counts as the first.
            let owner = p.int("OWNERINDEX").unwrap_or(0).saturating_add(1);
            if let Ok(owner) = usize::try_from(owner) {
                sheet.owned.entry(owner).or_default().push(i);
            }
        }
        // The first record is the header, whatever a damaged file says there.
        for (i, p) in sheet.parsed.iter().enumerate().skip(1) {
            if p.int("RECORD") != Some(rec::COMPONENT) {
                continue;
            }
            let designator = sheet.designator(i).to_owned();
            let id = p.str("UNIQUEID").to_owned();
            for (map, name) in [
                (&mut sheet.by_designator, designator),
                (&mut sheet.by_id, id),
            ] {
                if !name.is_empty() {
                    map.entry(name).or_default().push(i);
                }
            }
        }
        sheet
    }

    /// The records that a component owns.
    fn owned(&self, component: usize, kind: i64) -> impl Iterator<Item = usize> + '_ {
        let owned = self.owned.get(&component).into_iter().flatten().copied();
        owned.filter(move |&i| self.parsed[i].int("RECORD") == Some(kind))
    }

    fn designator(&self, component: usize) -> &str {
        let mut found = self.owned(component, rec::DESIGNATOR);
        found.next().map_or("", |i| self.parsed[i].str("TEXT"))
    }

    /// The components of a part: one, or one for each of its units on the sheet.
    fn part(&self, name: &str) -> Result<Vec<usize>, FieldConflict> {
        let named = self
            .by_designator
            .get(name)
            .or_else(|| self.by_id.get(name));
        let found = named.ok_or(FieldConflict::NoPart)?;
        let of = |key: &'static str| {
            let values = found.iter().map(|i| self.parsed[*i].str(key));
            values.collect::<BTreeSet<_>>().len()
        };
        // Units have one library part and a number each. Others only share a designator, such as `R?`.
        if found.len() > 1 && (of("LIBREFERENCE") > 1 || of("CURRENTPARTID") < found.len()) {
            let ids = found
                .iter()
                .map(|i| self.parsed[*i].str("UNIQUEID").to_owned());
            return Err(FieldConflict::SeveralParts(ids.collect()));
        }
        Ok(found.clone())
    }

    fn parameter(&self, component: usize, name: &str) -> Option<usize> {
        let named = |i: &usize| self.parsed[*i].str("NAME").eq_ignore_ascii_case(name);
        self.owned(component, rec::PARAMETER).find(named)
    }

    fn place(&self, component: usize, change: &FieldChange) -> Result<Place, FieldConflict> {
        if change.field.eq_ignore_ascii_case("Designator") || change.field.is_empty() {
            return Err(FieldConflict::Fixed);
        }
        let Some(mut at) = self.parameter(component, &change.field) else {
            return Ok(if change.field.eq_ignore_ascii_case("Description") {
                Place::At(component, "COMPONENTDESCRIPTION")
            } else {
                Place::New
            });
        };
        let mut seen = BTreeSet::new();
        while seen.insert(at) {
            let text = self.parsed[at].str("TEXT");
            // Who names the reference itself wants to replace it.
            if change.was.as_deref() == Some(text) {
                break;
            }
            let next = text.strip_prefix('=');
            let Some(next) = next.and_then(|n| self.parameter(component, n.trim())) else {
                break;
            };
            at = next;
        }
        // 2 locks the value, 3 the name as well.
        if matches!(self.parsed[at].int("READONLYSTATE"), Some(2 | 3)) {
            return Err(FieldConflict::Fixed);
        }
        Ok(Place::At(at, "TEXT"))
    }

    fn text(&self, place: &Place) -> Option<&str> {
        match place {
            Place::At(i, key) => self.parsed[*i].get(key).or(Some("")),
            Place::New => None,
        }
    }

    fn set(&mut self, at: usize, key: &str, text: &str) {
        self.records[at].set(key, Some(text));
        self.parsed[at] = Props::parse(&self.records[at].body);
    }

    fn add(&mut self, component: usize, change: &FieldChange) {
        let near = &self.parsed[component];
        let mut record = Raw::new(0, Vec::new());
        let owner = (component - 1).to_string();
        let mut seed = format!("{}/{}", near.str("UNIQUEID"), change.field);
        let mut id = crate::write::unique_id(&seed);
        while self.ids.contains(id.as_str()) {
            seed.push('+');
            id = crate::write::unique_id(&seed);
        }
        // As Altium writes a parameter that was added by hand. The place counts once it is shown.
        for (key, value) in [
            ("RECORD", "41"),
            ("OwnerIndex", owner.as_str()),
            ("IndexInSheet", "-1"),
            ("OwnerPartId", "-1"),
            ("Location.X", near.str("LOCATION.X")),
            ("Location.Y", near.str("LOCATION.Y")),
            ("Color", "8388608"),
            ("FontID", "1"),
            ("IsHidden", "T"),
            ("Text", change.text.as_str()),
            ("Name", change.field.as_str()),
            ("UniqueID", id.as_str()),
        ] {
            // Altium leaves out what is zero.
            if !value.is_empty() {
                record.set(key, Some(value));
            }
        }
        let place = self.records.len();
        self.owned.entry(component).or_default().push(place);
        self.parsed.push(Props::parse(&record.body));
        self.ids.insert(id);
        // At the end, since records name their owner by its place in the list.
        self.records.push(record);
    }
}

/// Sets fields of the parts in the bytes of a `.SchDoc` file. Every other record stays as it is, byte for byte.
///
/// Each change stands for itself: what was changed meanwhile stays and is a conflict, and all others are made. A part
/// with several units on the sheet gets the text on all of them.
///
/// ```
/// use altium_tools::edit::{FieldChange, change_fields};
///
/// let sheet = std::fs::read("tests/samples/simple.SchDoc")?;
/// let change = FieldChange {
///     part: "NOT-THERE".into(),
///     field: "Comment".into(),
///     text: "4k7".into(),
///     ..FieldChange::default()
/// };
/// let result = change_fields(&sheet, &[change])?;
/// assert_eq!(result.conflicts.len(), 1);
/// assert_eq!(result.bytes, sheet);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
/// Rejects damaged or plain-text sheets, field names containing a pipe, and
/// names or values containing line breaks or NUL characters.
pub fn change_fields(bytes: &[u8], changes: &[FieldChange]) -> Result<FieldsChanged, EditError> {
    let whole = |t: &str| !t.contains(['\0', '\r', '\n']);
    if let Some(bad) = changes
        .iter()
        .find(|c| !whole(&c.text) || !whole(&c.field) || c.field.contains('|'))
    {
        return Err(unsupported(format!(
            "{} of {}: invalid field name or line break in field text",
            bad.field, bad.part
        )));
    }
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if text
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"|HEADER="))
    {
        return Err(unsupported(
            "a schematic saved as text cannot be changed: save it as binary",
        ));
    }
    let cf = Compound::open(bytes).map_err(|e| EditError::Read(Error::NotCompound(e)))?;
    let missing = EditError::Read(Error::MissingStream("FileHeader"));
    let data = cf.stream("/FileHeader").ok_or(missing)?;
    let mut read = 0;
    let (mut records, mut parsed) = (Vec::new(), Vec::new());
    for (kind, body) in raw_records(&data) {
        read += 4 + body.len();
        let properties = if kind == 0 {
            Props::parse(body)
        } else {
            Props::default()
        };
        parsed.push(properties);
        records.push(Raw::new(kind, body.to_vec()));
    }
    if read != data.len() || records.is_empty() {
        return Err(damaged("FileHeader"));
    }
    let mut sheet = Sheet::new(records, parsed);
    let before = sheet.records.len();

    let mut out = FieldsChanged {
        bytes: Vec::new(),
        changed: Vec::new(),
        added: Vec::new(),
        already: Vec::new(),
        conflicts: Vec::new(),
        backup: None,
    };
    for (i, change) in changes.iter().enumerate() {
        match one(&mut sheet, change) {
            Ok(Done::Changed) => out.changed.push(i),
            Ok(Done::Added) => {
                out.changed.push(i);
                out.added.push(i);
            }
            Ok(Done::Already) => out.already.push(i),
            Err(why) => out.conflicts.push((i, why)),
        }
    }
    if out.changed.is_empty() {
        out.bytes = bytes.to_vec();
        return Ok(out);
    }

    let more = sheet.records.len() - before;
    if let Some(weight) = sheet.parsed[0].int("WEIGHT").filter(|_| more > 0) {
        sheet.set(0, "Weight", &weight.saturating_add(more as i64).to_string());
    }
    let mut stream = Vec::with_capacity(data.len() + 256 * more);
    for record in &sheet.records {
        let length = u32::try_from(record.body.len()).unwrap_or(u32::MAX);
        if length > 0x00FF_FFFF {
            return Err(unsupported("a text is too long"));
        }
        stream.extend_from_slice(&(length | record.kind << 24).to_le_bytes());
        stream.extend_from_slice(&record.body);
    }
    let mut writer = cf.to_writer().ok_or_else(|| damaged("the container"))?;
    writer.set_stream("FileHeader", stream);
    out.bytes = writer.finish();
    Ok(out)
}

enum Done {
    Changed,
    Added,
    Already,
}

fn one(sheet: &mut Sheet, change: &FieldChange) -> Result<Done, FieldConflict> {
    let units = sheet.part(&change.part)?;
    let places = units.iter().map(|unit| sheet.place(*unit, change));
    let places = places.collect::<Result<Vec<_>, _>>()?;
    let texts = places.iter().map(|p| sheet.text(p));
    // What was planned already: another one had the same idea, or it is the second try.
    if texts.clone().all(|t| t == Some(change.text.as_str())) {
        return Ok(Done::Already);
    }
    if let Some(was) = &change.was {
        let same = |now: Option<&str>| now.unwrap_or("") == was;
        if let Some(now) = texts.clone().find(|now| !same(*now)) {
            let now = now.map(str::to_owned);
            return Err(FieldConflict::Changed { now });
        }
    }
    let mut done = Done::Changed;
    for (unit, place) in units.into_iter().zip(places) {
        match place {
            Place::At(i, key) => sheet.set(i, key, &change.text),
            Place::New => {
                sheet.add(unit, change);
                done = Done::Added;
            }
        }
    }
    Ok(done)
}
