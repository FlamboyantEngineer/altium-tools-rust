//! Values and other fields of the parts on a schematic sheet.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::records::split_properties;
use super::{EditError, damaged, unsupported};
use crate::Error;
use crate::compound::Compound;
use crate::props::Props;
use crate::sch::{owner_of, rec};
use crate::write::Raw;

pub use ecad_edit::fields::{FieldChange, FieldConflict, FieldsChanged};

/// Where a field's text is.
enum Place {
    /// A property of a record.
    At(usize, &'static str),
    /// Nowhere yet.
    New,
}

/// The records of a sheet. What a change is looked up by is found once, since a sheet can have thousands of parts.
pub(super) struct Sheet {
    pub(super) records: Vec<Raw>,
    pub(super) parsed: Vec<Props>,
    /// By the place of a component, the places of the records it owns, in order.
    owned: HashMap<usize, Vec<usize>>,
    /// The places of the components, by designator and by unique id.
    by_designator: HashMap<String, Vec<usize>>,
    pub(super) by_id: HashMap<String, Vec<usize>>,
    /// The unique ids of all records.
    ids: HashSet<String>,
    /// Original places stay valid until all changes have been made.
    removed: BTreeSet<usize>,
}

impl Sheet {
    pub(super) fn read(cf: &Compound<'_>) -> Result<Self, EditError> {
        let missing = EditError::Read(Error::MissingStream("FileHeader"));
        let data = cf.stream("/FileHeader").ok_or(missing)?;
        let rows = split_properties(&data).ok_or_else(|| damaged("FileHeader"))?;
        let (records, parsed): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .map(|(kind, body)| Raw::parsed(kind, body.to_vec()))
            .unzip();
        if records.is_empty() {
            return Err(damaged("FileHeader"));
        }
        Ok(Self::new(records, parsed))
    }

    /// The bytes of the file with these records. The sheet had `before` of them.
    pub(super) fn write(mut self, cf: &Compound<'_>, before: usize) -> Result<Vec<u8>, EditError> {
        let more = (self.records.len() - self.removed.len()) as i64 - before as i64;
        if let Some(weight) = self.parsed[0].int("WEIGHT").filter(|_| more != 0) {
            self.set(0, "Weight", &weight.saturating_add(more).to_string());
        }
        let removed: Vec<_> = self.removed.into_iter().collect();
        let mut stream = Vec::with_capacity(self.records.iter().map(|r| r.body.len() + 4).sum());
        for (i, (mut record, props)) in self.records.into_iter().zip(self.parsed).enumerate() {
            if removed.binary_search(&i).is_ok() {
                continue;
            }
            if i > 0 && !removed.is_empty() {
                renumber(&mut record, &props, &removed)?;
            }
            append(&mut stream, &record)?;
        }
        let mut writer = cf.to_writer().ok_or_else(|| damaged("the container"))?;
        writer.set_stream("FileHeader", stream);
        if !removed.is_empty()
            && let Some(extra) = cf.stream("/Additional")
        {
            let rows = split_properties(&extra).ok_or_else(|| damaged("Additional"))?;
            let mut out = Vec::with_capacity(extra.len());
            for (i, (kind, body)) in rows.into_iter().enumerate() {
                let (mut record, props) = Raw::parsed(kind, body.to_vec());
                if i > 0 && !props.bool("OWNERINDEXADDITIONALLIST") {
                    renumber(&mut record, &props, &removed)?;
                }
                append(&mut out, &record)?;
            }
            if out != extra {
                writer.set_stream("Additional", out);
            }
        }
        Ok(writer.finish())
    }

    /// Hide the whole subtree from subsequent changes. Its former ids stay
    /// reserved so a later reference cannot accidentally pick up a new probe.
    pub(super) fn remove(&mut self, mut pending: Vec<usize>) {
        while let Some(i) = pending.pop() {
            if i != 0 && self.removed.insert(i) {
                self.parsed[i] = Props::default();
                if let Some(children) = self.owned.remove(&i) {
                    pending.extend(children);
                }
            }
        }
    }

    fn new(records: Vec<Raw>, parsed: Vec<Props>) -> Self {
        let mut sheet = Self {
            records,
            owned: HashMap::new(),
            removed: BTreeSet::new(),
            by_designator: HashMap::new(),
            by_id: HashMap::new(),
            ids: parsed
                .iter()
                .filter_map(|p| p.get("UNIQUEID").map(str::to_owned))
                .collect(),
            parsed,
        };
        for (i, p) in sheet.parsed.iter().enumerate() {
            // The header comes before the record that counts as the first.
            if let Some(owner) = owner_of(p).and_then(|o| o.checked_add(1)) {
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
    pub(super) fn owned(&self, component: usize, kind: i64) -> impl Iterator<Item = usize> + '_ {
        let owned = self.owned.get(&component).into_iter().flatten().copied();
        owned.filter(move |&i| self.parsed[i].int("RECORD") == Some(kind))
    }

    pub(super) fn designator(&self, component: usize) -> &str {
        let mut found = self.owned(component, rec::DESIGNATOR);
        found.next().map_or("", |i| self.parsed[i].str("TEXT"))
    }

    // An omitted unit is unit 1, as when reading the sheet.
    fn same_part(&self, found: &[usize]) -> bool {
        let mut records = found.iter().map(|&i| &self.parsed[i]);
        let mut names = records.clone().map(|p| p.str("LIBREFERENCE"));
        let first = names.next();
        let mut units = BTreeSet::new();
        names.all(|name| Some(name) == first)
            && records.all(|p| units.insert(p.int("CURRENTPARTID").unwrap_or(1)))
    }

    /// All units of one annotated part, including a single-unit part.
    pub(super) fn annotated_part(&self, name: &str) -> Option<&[usize]> {
        let group = self.by_designator.get(name)?;
        (!name.ends_with('?') && (group.len() == 1 || self.same_part(group))).then_some(group)
    }

    /// The components of a part: one, or one for each of its units on the sheet.
    pub(super) fn part(&self, name: &str) -> Result<Vec<usize>, FieldConflict> {
        let found = if let Some(group) = self.by_designator.get(name) {
            // A single placeholder can be edited, but it never groups units.
            if group.len() == 1 || self.annotated_part(name).is_some() {
                return Ok(group.clone());
            }
            group
        } else {
            let group = self.by_id.get(name).ok_or(FieldConflict::NoPart)?;
            if let [component] = group[..] {
                let units = self
                    .annotated_part(self.designator(component))
                    .unwrap_or(group);
                return Ok(units.to_vec());
            }
            group
        };
        let ids = found
            .iter()
            .map(|i| self.parsed[*i].str("UNIQUEID").to_owned());
        Err(FieldConflict::SeveralParts(ids.collect()))
    }

    pub(super) fn parameter(&self, component: usize, name: &str) -> Option<usize> {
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

    pub(super) fn set(&mut self, at: usize, key: &str, text: &str) {
        self.records[at].set(key, Some(text));
        self.parsed[at] = Props::parse(&self.records[at].body);
    }

    pub(super) fn add_parameter(
        &mut self,
        owner: usize,
        seed: Option<&str>,
        name: &str,
        text: &str,
        hidden: bool,
    ) {
        let near = &self.parsed[owner];
        let seed = seed.unwrap_or_else(|| near.str("UNIQUEID"));
        let id = self.new_id(&format!("{seed}/{name}"));
        let mut record = owned_record(rec::PARAMETER, owner);
        let location = |key: &str| {
            if near.int("RECORD") == Some(rec::COMPONENT) {
                near.str(key)
            } else {
                ""
            }
        };
        for (key, value) in [
            ("IndexInSheet", "-1"),
            ("OwnerPartId", "-1"),
            ("Location.X", location("LOCATION.X")),
            ("Location.Y", location("LOCATION.Y")),
            ("Color", "8388608"),
            ("FontID", "1"),
            ("IsHidden", if hidden { "T" } else { "" }),
            ("Text", text),
            ("Name", name),
            ("UniqueID", id.as_str()),
        ] {
            if !value.is_empty() {
                record.set(key, Some(value));
            }
        }
        self.push(Some(owner), record);
    }

    /// A unique id that no record has, always the same for the same `seed` and sheet.
    pub(super) fn new_id(&self, seed: &str) -> String {
        let mut seed = seed.to_owned();
        let mut id = crate::write::unique_id(&seed);
        while self.ids.contains(id.as_str()) {
            seed.push('+');
            id = crate::write::unique_id(&seed);
        }
        id
    }

    /// Adds a record at the end, since records name their owner by its place in the list. Returns its place.
    pub(super) fn push(&mut self, owner: Option<usize>, record: Raw) -> usize {
        let place = self.records.len();
        if let Some(owner) = owner {
            self.owned.entry(owner).or_default().push(place);
        }
        let parsed = Props::parse(&record.body);
        if let Some(id) = parsed.get("UNIQUEID") {
            self.ids.insert(id.to_owned());
        }
        self.parsed.push(parsed);
        self.records.push(record);
        place
    }
}

/// A record of `kind` that belongs to the record at `owner`.
pub(super) fn owned_record(kind: i64, owner: usize) -> Raw {
    let mut record = Raw::new(0, Vec::new());
    record.set("RECORD", Some(&kind.to_string()));
    record.set("OwnerIndex", Some(&(owner - 1).to_string()));
    record
}

/// `OwnerIndex` counts from the record after the header. Only the main
/// stream has removals, so a surviving child of a removed owner in
/// Additional would be orphaned.
fn renumber(record: &mut Raw, props: &Props, removed: &[usize]) -> Result<(), EditError> {
    if let Some(owner) = owner_of(props).and_then(|o| o.checked_add(1)) {
        match removed.binary_search(&owner) {
            Ok(_) => {
                return Err(unsupported(
                    "an additional record belongs to the removed item",
                ));
            }
            Err(0) => {}
            Err(n) => record.set("OwnerIndex", Some(&(owner - 1 - n).to_string())),
        }
    }
    Ok(())
}

fn append(stream: &mut Vec<u8>, record: &Raw) -> Result<(), EditError> {
    let length = u32::try_from(record.body.len()).unwrap_or(u32::MAX);
    if length > 0x00FF_FFFF {
        return Err(unsupported("a text is too long"));
    }
    stream.extend_from_slice(&(length | record.kind << 24).to_le_bytes());
    stream.extend_from_slice(&record.body);
    Ok(())
}

/// Opens the container of a sheet that can be changed.
pub(super) fn open(bytes: &[u8]) -> Result<Compound<'_>, EditError> {
    if crate::is_ascii_document(bytes) {
        return Err(unsupported(
            "a schematic saved as text cannot be changed: save it as binary",
        ));
    }
    crate::open_compound(bytes).map_err(EditError::Read)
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
    let cf = open(bytes)?;
    let mut sheet = Sheet::read(&cf)?;
    let before = sheet.records.len();

    let mut out = FieldsChanged::default();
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

    out.bytes = sheet.write(&cf, before)?;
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
                sheet.add_parameter(unit, None, &change.field, &change.text, true);
                done = Done::Added;
            }
        }
    }
    Ok(done)
}

/// The feature `serde` reaches the types that `ecad-edit` lends.
#[cfg(feature = "serde")]
const _: () = {
    const fn stored<T: serde::Serialize + serde::de::DeserializeOwned>() {}
    stored::<FieldChange>();
    stored::<FieldsChanged>();
};
