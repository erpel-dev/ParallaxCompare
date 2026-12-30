//! Compares two AUTOSAR projects, each a tree with any number of ARXML files, as the
//! two models those files describe together.
//!
//! AUTOSAR spreads one model over files at will: a package, and even one element, can
//! be split over several of them, and tools move elements between files on export. So
//! the files of each side are taken apart into elements by AUTOSAR path, the parts of
//! split elements are put together, and the elements are matched by path and type,
//! whatever file they are in. An element in another package is found by its type, its
//! name and what it holds, one with another name by its UUID or its content, and
//! references that follow it there are not changes of their own.

mod detail;
pub mod report;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::Ordering;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::compare::{CompareOptions, Control, Filter};
use crate::convert::ArxmlIgnore;
use crate::convert::arxml::{self, COMMENTS, IDS, PACKAGE, Parts};
use crate::source::Source;
use crate::text;
use crate::vfs::{EntryKind, join};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Same,
    /// The content differs (and it may be in another file or package as well).
    Changed,
    /// Equal content in another file or package.
    Moved,
    /// Equal content under another name.
    Renamed,
    /// Only references differ, and they follow elements that moved or were renamed.
    References,
    LeftOnly,
    RightOnly,
}

/// An element of the merged models: a named element of a package, a package that says
/// more than its name, or what the files hold outside their packages.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Element {
    pub status: Status,
    /// The XML element, e.g. `I-SIGNAL`; `AUTOSAR` for what is outside the packages.
    pub tag: String,
    /// AUTOSAR path per side.
    pub paths: [Option<String>; 2],
    /// Per side the files it is in, as places in [`Project::files`].
    pub files: [Vec<u32>; 2],
    /// It is in other files than on the left, apart from files that were renamed.
    pub moved_file: bool,
    pub moved_package: bool,
    pub renamed: bool,
    /// Tells it from other variants with its path: the label or condition of its
    /// variation point. Only given when there are several.
    pub variant: Option<String>,
    /// What differs, in a few words: `LENGTH 3 → 7`. For a changed element.
    pub brief: Option<String>,
    /// It differs only in UUIDs, timestamps and checksums.
    pub only_ids: bool,
    /// The package it moved with, as a place in [`Project::package_moves`].
    pub package_move: Option<u32>,
    #[serde(skip)]
    json: [Option<String>; 2],
}

impl Element {
    /// The path to show it at: where it is now.
    pub fn path(&self) -> &str {
        self.paths[1].as_deref().or(self.paths[0].as_deref()).unwrap_or_default()
    }

    /// What it says on one side, as an outline to read ([`DiffOptions::outline`]).
    ///
    /// [`DiffOptions::outline`]: crate::textdiff::DiffOptions::outline
    pub fn text(&self, side: usize) -> Option<String> {
        Some(detail::outline(&self.structure(side)?))
    }

    /// Its structure on one side, as in the AUTOSAR structure view of a file. Not kept
    /// for an element that is the same on both sides.
    pub fn structure(&self, side: usize) -> Option<Value> {
        parse(self.json[side].as_deref()?)
    }
}

/// A file or folder that could not be read: its elements are missing from the result.
#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    /// 0 left, 1 right.
    pub side: usize,
    pub path: String,
    pub message: String,
}

/// A package whose elements are in another package on the right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageMove {
    pub from: String,
    pub to: String,
    /// The elements in it that are equal but for the package they are in.
    pub elements: u64,
    /// All of it went there: what refers to the old package now refers to the new one.
    pub whole: bool,
}

/// An element that one side defines more than once, in ways that contradict each other.
#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub side: usize,
    pub path: String,
    pub tag: String,
    pub files: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// Elements per side.
    pub elements: [u64; 2],
    pub same: u64,
    pub changed: u64,
    pub moved: u64,
    pub renamed: u64,
    pub references: u64,
    pub left_only: u64,
    pub right_only: u64,
    /// Of the changed ones, those that differ only in UUIDs, timestamps and checksums.
    pub only_ids: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// The ARXML files read on each side, relative to its root.
    pub files: [Vec<String>; 2],
    /// Files that go by another name on the right, as places in `files`.
    pub renamed: Vec<(u32, u32)>,
    pub package_moves: Vec<PackageMove>,
    pub summary: Summary,
    /// By path.
    pub elements: Vec<Element>,
    pub problems: Vec<Problem>,
    pub conflicts: Vec<Conflict>,
}

impl Project {
    /// Whether both sides describe the same model. The files it is spread over are not
    /// part of the model. Its package determines its path. An incomplete comparison
    /// cannot establish equality.
    pub fn same_model(&self) -> bool {
        self.problems.is_empty()
            && self.elements.iter().all(|e| match e.status {
                Status::Same => true,
                Status::Moved => !e.moved_package,
                _ => false,
            })
    }
}

/// Reads and compares the ARXML files of both sides that `opts` lets take part.
/// `Control` counts files. Elements that are the same are counted, not listed, unless
/// `all` asks for them.
pub fn compare(left: &Source, right: &Source, opts: &CompareOptions, all: bool, control: &Control) -> Result<Project> {
    let filter = Filter::new(opts)?;
    let (mut problems, mut conflicts) = (Vec::new(), Vec::new());
    let mut models = Vec::with_capacity(2);
    for (side, source) in [left, right].into_iter().enumerate() {
        let found = find(source, &filter, opts, control)?;
        problems.extend(found.problems.into_iter().map(|(path, message)| Problem { side, path, message }));
        control.files_listed.fetch_add(found.files.len() as u64, Ordering::Relaxed);
        let mut found = found.files;
        found.sort();
        let read: Vec<_> = found
            .par_iter()
            .map(|rel| {
                if control.cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let parts = read(source, rel, opts.arxml);
                control.files_done.fetch_add(1, Ordering::Relaxed);
                Ok(parts)
            })
            .collect::<Result<_>>()?;
        let mut files = Vec::new();
        let mut parts = Vec::new();
        for (path, result) in found.into_iter().zip(read) {
            match result {
                Ok(p) => {
                    files.push(path);
                    parts.push(p);
                }
                Err(message) => problems.push(Problem { side, path, message }),
            }
        }
        models.push(Pieces::new(files, parts));
    }
    // Where one side has variants of an element, the other side's belong to one each.
    let variants: HashSet<(String, String)> = models.iter().flat_map(Pieces::variants).collect();
    let mut models: Vec<Model> = models.into_iter().map(|m| m.merge(&variants)).collect();
    for (side, model) in models.iter().enumerate() {
        conflicts.extend(model.elements.iter().filter(|(_, d)| d.conflict).map(|(key, d)| Conflict {
            side,
            path: key.path.clone(),
            tag: key.tag.clone(),
            files: d.files.clone(),
        }));
    }
    if control.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let right = models.pop().expect("two sides");
    let left = models.pop().expect("two sides");
    let mut project = match_models(left, right, all);
    project.problems = problems;
    project.conflicts = conflicts;
    Ok(project)
}

/// Whether a folder compare found ARXML files, as far as it opened folders and archives.
pub fn any_in(node: &crate::compare::Node) -> bool {
    if node.is_container() { node.children().iter().any(any_in) } else { is_arxml_name(node.name()) }
}

fn is_arxml_name(name: &str) -> bool {
    name.len() > 6 && name.is_char_boundary(name.len() - 6) && name[name.len() - 6..].eq_ignore_ascii_case(".arxml")
}

#[derive(Default)]
struct Found {
    files: Vec<String>,
    problems: Vec<(String, String)>,
}

fn find(source: &Source, filter: &Filter, opts: &CompareOptions, control: &Control) -> Result<Found> {
    // One file is a project of its own, whatever it is called.
    if source.is_file()? {
        return Ok(Found { files: vec![String::new()], problems: Vec::new() });
    }
    walk(source, "", filter, opts, control)
}

fn walk(source: &Source, dir: &str, filter: &Filter, opts: &CompareOptions, control: &Control) -> Result<Found> {
    if control.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut found = Found::default();
    let entries = match source.vfs.list(&source.path(dir)) {
        Ok(entries) => entries,
        // Without the root there is nothing to compare.
        Err(e) if dir.is_empty() => return Err(e),
        Err(e) => {
            found.problems.push((dir.to_owned(), e.to_string()));
            return Ok(found);
        }
    };
    let mut folders = Vec::new();
    for entry in entries {
        let rel = join(dir, &entry.name);
        match entry.kind {
            _ if filter.excluded(&rel) => {}
            EntryKind::Dir => folders.push(rel),
            EntryKind::Archive if opts.open_archives => folders.push(rel),
            EntryKind::File if is_arxml_name(&entry.name) && filter.included(&rel) => found.files.push(rel),
            EntryKind::Symlink if is_arxml_name(&entry.name) && filter.included(&rel) => {
                found.problems.push((rel, "a symbolic link, which is not followed".into()));
            }
            _ => {}
        }
    }
    let below: Vec<Found> =
        folders.par_iter().map(|rel| walk(source, rel, filter, opts, control)).collect::<Result<_>>()?;
    for more in below {
        found.files.extend(more.files);
        found.problems.extend(more.problems);
    }
    Ok(found)
}

fn read(source: &Source, rel: &str, ignore: ArxmlIgnore) -> std::result::Result<Parts, String> {
    let data = source.vfs.read(&source.path(rel)).map_err(|e| e.to_string())?;
    arxml::parts(&text::decode(&data).text, ignore)
}

/// Two elements of one path but other types are two, and so are variants of one that
/// have other variation points. The variant is empty where there is only one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Key {
    path: String,
    tag: String,
    variant: String,
}

impl Key {
    fn is_package(&self) -> bool {
        self.tag == PACKAGE
    }
}

#[derive(Default)]
struct Definition {
    json: String,
    files: Vec<u32>,
    holds: bool,
    extra: bool,
    uuid: Option<String>,
    /// Put together from parts, whose comments have no order among them.
    merged: bool,
    /// Package attributes from [`IDS`] whose values vary between files.
    loose_ids: Vec<&'static str>,
    /// Its parts contradict each other; `json` lists them all.
    conflict: bool,
}

impl Definition {
    /// Whether it is listed when only one side has it: a package that merely groups
    /// elements appears and goes with them.
    fn listed(&self) -> bool {
        self.extra || !self.holds
    }
}

/// An element of one side, until it is matched.
type Slot = Option<(Key, Definition)>;

/// What the files of one side say, by path and type; each part with its variant.
struct Pieces {
    files: Vec<String>,
    headers: BTreeSet<String>,
    comments: BTreeSet<String>,
    parts: BTreeMap<(String, String), Vec<Piece>>,
}

struct Piece {
    file: u32,
    json: String,
    holds: bool,
    extra: bool,
    uuid: Option<String>,
    variant: Option<String>,
}

struct Model {
    files: Vec<String>,
    headers: BTreeSet<String>,
    comments: BTreeSet<String>,
    elements: BTreeMap<Key, Definition>,
}

impl Pieces {
    fn new(files: Vec<String>, read: Vec<Parts>) -> Self {
        let (mut headers, mut comments) = (BTreeSet::new(), BTreeSet::new());
        let mut parts: BTreeMap<_, Vec<Piece>> = BTreeMap::new();
        for (file, read) in read.into_iter().enumerate() {
            headers.insert(read.header);
            comments.extend(read.comments);
            for f in read.fragments {
                parts.entry((f.path, f.tag)).or_default().push(Piece {
                    file: file as u32,
                    json: f.json,
                    holds: f.holds,
                    extra: f.extra,
                    uuid: f.uuid,
                    variant: f.variant,
                });
            }
        }
        Pieces { files, headers, comments, parts }
    }

    /// The elements that are defined for more than one variation point.
    fn variants(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.parts.iter().filter_map(|(key, pieces)| {
            let mut points = pieces.iter().filter_map(|p| p.variant.as_ref());
            let first = points.next()?;
            points.any(|v| v != first).then(|| key.clone())
        })
    }

    fn merge(self, variants: &HashSet<(String, String)>) -> Model {
        let elements = self
            .parts
            .into_par_iter()
            .flat_map_iter(|(at, pieces)| {
                let several = variants.contains(&at);
                let (path, tag) = at;
                let mut split: BTreeMap<String, Vec<Piece>> = BTreeMap::new();
                for piece in pieces {
                    let variant = piece.variant.as_ref().filter(|_| several).cloned().unwrap_or_default();
                    split.entry(variant).or_default().push(piece);
                }
                split.into_iter().map(move |(variant, pieces)| {
                    let definition = Definition::of(&tag, pieces);
                    (Key { path: path.clone(), tag: tag.clone(), variant }, definition)
                })
            })
            .collect();
        Model { files: self.files, headers: self.headers, comments: self.comments, elements }
    }
}

impl Definition {
    fn of(tag: &str, pieces: Vec<Piece>) -> Self {
        let mut out = Definition::default();
        let mut uuids = BTreeSet::new();
        let mut jsons = Vec::with_capacity(pieces.len());
        for p in pieces {
            jsons.push(p.json);
            uuids.extend(p.uuid);
            out.holds |= p.holds;
            out.extra |= p.extra;
            if out.files.last() != Some(&p.file) {
                out.files.push(p.file);
            }
        }
        if uuids.len() == 1 {
            out.uuid = uuids.pop_first();
        }
        out.merge(tag, jsons);
        out
    }

    /// Puts the parts of one element together, or notes that they contradict each other.
    fn merge(&mut self, tag: &str, mut jsons: Vec<String>) {
        // By content, so that the result does not depend on the names of the files.
        jsons.sort();
        jsons.dedup();
        if jsons.len() == 1 {
            self.json = jsons.pop().expect("one part");
            return;
        }
        self.merged = true;
        let mut parts = Vec::with_capacity(jsons.len());
        for json in &jsons {
            let Some(value) = parse(json) else {
                (self.json, self.conflict) = (jsons.concat(), true);
                return;
            };
            parts.push(value);
        }
        // Tools give a package a new UUID in every file they write it to. None of them
        // is the one of the package then. What the files agree on still is.
        let differ = |id: &&str| {
            let mut ids = parts.iter().filter_map(|p| p.get("@attributes")?.get(id));
            let first = ids.next();
            ids.any(|other| Some(other) != first)
        };
        if tag == PACKAGE {
            self.loose_ids = IDS.into_iter().filter(differ).collect();
            parts.iter_mut().for_each(|p| drop_ids(p, &self.loose_ids));
        }
        let mut merged: Vec<Value> = Vec::new();
        for value in parts {
            match merged.iter_mut().find_map(|m| merge(tag, m, &value).map(|new| (m, new))) {
                Some((slot, new)) => *slot = new,
                None => merged.push(value),
            }
        }
        if merged.len() == 1 {
            self.json = merged.pop().expect("one part").to_string();
            return;
        }
        let all = Map::from_iter([("@definitions".to_owned(), Value::Array(merged))]);
        (self.json, self.conflict) = (Value::Object(all).to_string(), true);
    }
}

/// Takes the attributes `ids` off an element, not off what is in it.
fn drop_ids(value: &mut Value, ids: &[&str]) {
    let Some(map) = value.as_object_mut() else { return };
    if let Some(Value::Object(attributes)) = map.get_mut("@attributes") {
        attributes.retain(|key, _| !ids.contains(&key.as_str()));
        if attributes.is_empty() {
            map.remove("@attributes");
        }
    }
}

/// Structures nest up to three levels per XML element, more than serde_json's limit;
/// the ARXML reader has bounded the depth already.
fn parse(json: &str) -> Option<Value> {
    let mut reader = serde_json::Deserializer::from_str(json);
    reader.disable_recursion_limit();
    Value::deserialize(&mut reader).ok()
}

/// Puts together two parts of an element whose content may be spread over files;
/// `None` when they say different things about the same detail.
fn merge(tag: &str, a: &Value, b: &Value) -> Option<Value> {
    if a == b {
        return Some(a.clone());
    }
    // A container may be empty when its children are in another file. For a
    // scalar, an explicit empty value and a nonempty one disagree.
    let empty = |v: &Value| v.as_str().is_some_and(|s| s.is_empty() || s.contains('\n') && s.trim().is_empty());
    if empty(a) || empty(b) {
        let other = if empty(a) { b } else { a };
        return (other.is_object() || empty(other)).then(|| other.clone());
    }
    let (Value::Object(x), Value::Object(y)) = (a, b) else { return None };
    let mut out = x.clone();
    for (part, theirs) in y {
        let Some(mine) = x.get(part) else {
            out.insert(part.clone(), theirs.clone());
            continue;
        };
        let merged = match (part.as_str(), mine, theirs) {
            (_, m, t) if m == t => continue,
            ("@attributes" | "@references", Value::Object(m), Value::Object(t)) => {
                // The kind of a reference list holds the targets.
                let nested = part == "@references";
                union(m, t, |m, t| if nested { union(m.as_object()?, t.as_object()?, |_, _| None) } else { None })?
            }
            ("@named", Value::Object(m), Value::Object(t)) => union(m, t, |m, t| {
                let mut out = m.as_object()?.clone();
                for (name, theirs) in t.as_object()? {
                    let value = match out.get(name) {
                        Some(mine) => merge("", mine, theirs)?,
                        None => theirs.clone(),
                    };
                    out.insert(name.clone(), value);
                }
                Some(Value::Object(out))
            })?,
            ("@content", Value::Array(m), Value::Array(t)) => merge_content(tag, m, t)?,
            (COMMENTS, Value::Array(m), Value::Array(t)) => {
                let all: BTreeSet<_> = m.iter().chain(t).filter_map(Value::as_str).collect();
                all.into_iter().collect()
            }
            _ => return None,
        };
        out.insert(part.clone(), merged);
    }
    // One part matches elements of a kind by name, the other could not.
    let named = out.get("@named").and_then(Value::as_object);
    let content = out.get("@content").and_then(Value::as_array);
    if let (Some(named), Some(content)) = (named, content)
        && content.iter().filter_map(kind).any(|tag| named.contains_key(tag))
    {
        return None;
    }
    // The order a file would be shown in.
    let order: BTreeMap<_, _> = out.into_iter().collect();
    Some(Value::Object(order.into_iter().collect()))
}

/// Both maps, with `both` for a key they share with other values, in key order.
fn union(
    a: &Map<String, Value>,
    b: &Map<String, Value>,
    both: impl Fn(&Value, &Value) -> Option<Value>,
) -> Option<Value> {
    let mut out: BTreeMap<String, Value> = a.clone().into_iter().collect();
    for (key, theirs) in b {
        let value = match a.get(key) {
            Some(mine) if mine != theirs => both(mine, theirs)?,
            _ => theirs.clone(),
        };
        out.insert(key.clone(), value);
    }
    // Names below a merged kind keep the order of a single file as well.
    for value in out.values_mut() {
        if let Value::Object(m) = value
            && !m.keys().is_sorted()
            && !m.contains_key("@content")
        {
            let sorted: BTreeMap<_, _> = std::mem::take(m).into_iter().collect();
            *m = sorted.into_iter().collect();
        }
    }
    Some(Value::Object(out.into_iter().collect()))
}

/// The XML element of an item of unnamed content.
fn kind(item: &Value) -> Option<&str> {
    let (key, _) = item.as_object()?.iter().next()?;
    (!key.starts_with('@')).then_some(key.as_str())
}

fn merge_content(tag: &str, a: &[Value], b: &[Value]) -> Option<Value> {
    let text = |items: &[Value]| items.iter().any(|i| i.as_object().is_some_and(|o| o.contains_key("@text")));
    if text(a) || text(b) {
        return None;
    }
    let mut out = a.to_vec();
    let known: HashSet<String> = a.iter().map(Value::to_string).collect();
    // Lists have a plural name and take the items of every part. A named element is no
    // list, as ECUC-MODULE-CONFIGURATION-VALUES, and neither are properties.
    let named = a.iter().any(|item| kind(item) == Some("SHORT-NAME"));
    let list = tag.ends_with('S') && !tag.ends_with("-PROPS") && !named;
    for item in b.iter().filter(|i| !known.contains(&i.to_string())) {
        let Some(tag) = kind(item).filter(|_| !list) else {
            out.push(item.clone());
            continue;
        };
        let of_kind = |items: &[Value]| {
            let mut at = items.iter().enumerate().filter(|(_, i)| kind(i) == Some(tag)).map(|(at, _)| at);
            (at.next(), at.next().is_some())
        };
        match (of_kind(a), of_kind(b)) {
            ((None, _), _) => out.push(item.clone()),
            ((Some(at), false), (_, false)) => {
                let merged = merge(tag, &a[at][tag], &item[tag])?;
                out[at] = Value::Object(Map::from_iter([(tag.to_owned(), merged)]));
            }
            _ => return None,
        }
    }
    Some(Value::Array(out))
}

// ---- Matching the two models ----

fn package(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(package, _)| package)
}

fn name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Takes the elements at the places in `matched` out of both lists, as pairs.
fn pair(matched: Vec<(usize, usize)>, left: &mut Vec<Slot>, right: &mut Vec<Slot>, pairs: &mut Vec<(Slot, Slot)>) {
    pairs.extend(matched.into_iter().map(|(l, r)| (left[l].take(), right[r].take())));
    left.retain(Option::is_some);
    right.retain(Option::is_some);
}

fn match_models(left: Model, right: Model, all: bool) -> Project {
    let mut summary = Summary { elements: [count(&left), count(&right)], ..Default::default() };
    let packages: HashSet<String> =
        right.elements.keys().filter(|key| key.is_package()).map(|key| key.path.clone()).collect();
    let left_packages: Vec<String> =
        left.elements.keys().filter(|key| key.is_package()).map(|key| key.path.clone()).collect();
    let mut pairs: Vec<(Slot, Slot)> = Vec::new();
    let mut only_left = Vec::new();
    let mut theirs = right.elements;
    for (key, definition) in left.elements {
        match theirs.remove_entry(&key) {
            Some(other) => pairs.push((Some((key, definition)), Some(other))),
            None => only_left.push(Some((key, definition))),
        }
    }
    let mut only_right: Vec<Slot> = theirs.into_iter().map(Some).collect();
    pair(find_moves(&only_left, &only_right, false), &mut only_left, &mut only_right, &mut pairs);
    let mut package_moves = find_package_moves(&pairs, &packages);
    let whole: HashMap<String, String> =
        package_moves.iter().filter(|m| m.whole).map(|m| (m.from.clone(), m.to.clone())).collect();
    // What a package says of its own goes with it.
    pair(carried_packages(&only_left, &only_right, &whole), &mut only_left, &mut only_right, &mut pairs);
    pair(find_moves(&only_left, &only_right, true), &mut only_left, &mut only_right, &mut pairs);
    pair(find_renames(&only_left, &only_right, &whole), &mut only_left, &mut only_right, &mut pairs);
    let elements = pairs
        .iter()
        .filter_map(|(l, r)| {
            let ((l, _), (r, _)) = (l.as_ref()?, r.as_ref()?);
            (l.path != r.path && !l.is_package()).then(|| (l.path.clone(), r.path.clone()))
        })
        .collect();
    let moves = Moves {
        elements,
        packages: left_packages
            .into_iter()
            .filter_map(|path| followed(&path, &whole).filter(|new| packages.contains(new)).map(|new| (path, new)))
            .collect(),
    };
    let renamed = renamed_files(&left.files, &right.files, &pairs, [&only_left, &only_right]);
    let now: HashMap<u32, u32> = renamed.iter().copied().collect();
    // Where each left file is on the right, by name or as the renamed file.
    let places: HashMap<&str, u32> = right.files.iter().enumerate().map(|(i, f)| (f.as_str(), i as u32)).collect();
    let on_right: Vec<Option<u32>> = left
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| now.get(&(i as u32)).copied().or_else(|| places.get(f.as_str()).copied()))
        .collect();
    let listed = |slot: &Slot| slot.as_ref().is_some_and(|(_, definition)| definition.listed());
    pairs.extend(only_left.into_iter().filter(listed).map(|l| (l, None)));
    pairs.extend(only_right.into_iter().filter(listed).map(|r| (None, r)));

    let mut elements: Vec<Element> = pairs.into_par_iter().map(|(l, r)| compared(l, r, &moves, &on_right)).collect();
    elements.extend(outside(
        [&left.headers, &right.headers],
        [&left.comments, &right.comments],
        [left.files.len(), right.files.len()],
    ));
    for e in &mut elements {
        // Packages without a word of their own are not elements to count.
        if e.tag == PACKAGE && e.status == Status::Same {
            continue;
        }
        *match e.status {
            Status::Same => &mut summary.same,
            Status::Changed => &mut summary.changed,
            Status::Moved => &mut summary.moved,
            Status::Renamed => &mut summary.renamed,
            Status::References => &mut summary.references,
            Status::LeftOnly => &mut summary.left_only,
            Status::RightOnly => &mut summary.right_only,
        } += 1;
        summary.only_ids += u64::from(e.only_ids);
        if let (Status::Moved, true, [Some(l), Some(r)]) = (e.status, e.moved_package && e.tag != PACKAGE, &e.paths) {
            let (from, to) = package_move(l, r, &packages);
            let at = package_moves.iter().position(|m| m.from == from && m.to == to);
            if let Some(at) = at {
                package_moves[at].elements += 1;
                e.package_move = Some(at as u32);
            }
        }
    }
    elements.retain(|e| e.status != Status::Same || (all && e.tag != PACKAGE));
    let order = |e: &'_ Element| (e.path().to_owned(), e.tag.clone(), e.variant.clone(), e.paths[0].clone());
    elements.sort_by_cached_key(order);
    Project {
        files: [left.files, right.files],
        renamed,
        package_moves,
        summary,
        elements,
        problems: Vec::new(),
        conflicts: Vec::new(),
    }
}

/// An element of either side or both, and what became of it. `on_right` says where each
/// file of the left is on the right.
fn compared(l: Slot, r: Slot, moves: &Moves, on_right: &[Option<u32>]) -> Element {
    let mut e = Element {
        status: Status::Same,
        tag: String::new(),
        paths: [None, None],
        files: [Vec::new(), Vec::new()],
        moved_file: false,
        moved_package: false,
        renamed: false,
        variant: None,
        brief: None,
        only_ids: false,
        package_move: None,
        json: [None, None],
    };
    let loose: Vec<&str> = [&l, &r].into_iter().flatten().flat_map(|(_, d)| &d.loose_ids).copied().collect();
    match (&l, &r) {
        (Some(l), Some(r)) => {
            let ((lk, ld), (rk, rd)) = (l, r);
            // A package with another name is a package that moved.
            e.renamed = !lk.is_package() && name(&lk.path) != name(&rk.path);
            e.moved_package = if e.renamed { package(&lk.path) != package(&rk.path) } else { lk.path != rk.path };
            // Which files a package is spread over goes with its elements.
            e.moved_file = !lk.is_package() && {
                let was: BTreeSet<_> = ld.files.iter().map(|&f| on_right[f as usize]).collect();
                was != rd.files.iter().map(|&f| Some(f)).collect()
            };
            e.status = match compare_content(l, r, moves) {
                Content::Changed(brief, only_ids) => {
                    (e.brief, e.only_ids) = (Some(brief), only_ids);
                    Status::Changed
                }
                _ if e.renamed => Status::Renamed,
                _ if e.moved_file || e.moved_package => Status::Moved,
                Content::References => Status::References,
                Content::Same => Status::Same,
            };
        }
        (Some(_), None) => e.status = Status::LeftOnly,
        _ => e.status = Status::RightOnly,
    }
    for (side, found) in [l, r].into_iter().enumerate() {
        let Some((key, definition)) = found else { continue };
        e.paths[side] = Some(key.path);
        e.files[side] = definition.files;
        e.json[side] = (e.status != Status::Same).then_some(definition.json);
        e.tag = key.tag;
        if !key.variant.is_empty() {
            e.variant = Some(key.variant);
        }
        if !loose.is_empty()
            && let Some(mut value) = e.structure(side)
        {
            drop_ids(&mut value, &loose);
            e.json[side] = Some(value.to_string());
        }
    }
    e
}

enum Content {
    Same,
    /// Only references differ, and they follow what moved.
    References,
    /// In a few words, and whether only UUIDs, timestamps and checksums differ.
    Changed(String, bool),
}

/// Compares what two elements say, apart from their own names.
fn compare_content((lk, ld): &(Key, Definition), (rk, rd): &(Key, Definition), moves: &Moves) -> Content {
    if ld.json == rd.json {
        return Content::Same;
    }
    let (Some(mut l), Some(mut r)) = (parse(&ld.json), parse(&rd.json)) else {
        return Content::Changed(String::new(), false);
    };
    for loose in [&ld.loose_ids, &rd.loose_ids] {
        drop_ids(&mut l, loose);
        drop_ids(&mut r, loose);
    }
    if ld.merged || rd.merged {
        settle(&mut l);
        settle(&mut r);
    }
    let (was, is) = (name(&lk.path), name(&rk.path));
    if was != is {
        let items = l.get_mut("@content").and_then(Value::as_array_mut).into_iter().flatten();
        for own in items.filter_map(|item| item.get_mut("SHORT-NAME")).take(1) {
            if own.as_str().is_some_and(|n| n.trim() == was) {
                *own = is.into();
            }
        }
    }
    if l == r {
        return Content::Same;
    }
    if !moves.elements.is_empty() || !moves.packages.is_empty() {
        follow(&mut l, false, moves);
        if l == r {
            return Content::References;
        }
    }
    let (brief, only_ids) = detail::brief(&l, &r);
    Content::Changed(brief, only_ids)
}

/// Puts unnamed content in an order that does not depend on the files it came from:
/// kind by kind, and comments last. Where one kind stands among others is up to the
/// schema; entries of one kind keep their order.
fn settle(value: &mut Value) {
    match value {
        Value::Array(items) => {
            items.iter_mut().for_each(settle);
            let is = |item: &Value, key: &str| item.as_object().is_some_and(|o| o.contains_key(key));
            if items.iter().any(|item| is(item, "@text")) {
                return;
            }
            let (comments, mut rest): (Vec<_>, Vec<_>) =
                std::mem::take(items).into_iter().partition(|item| is(item, "@comment"));
            rest.sort_by(|a, b| kind(a).cmp(&kind(b)));
            let sorted: BTreeMap<String, Value> = comments.into_iter().map(|c| (c.to_string(), c)).collect();
            items.extend(rest.into_iter().chain(sorted.into_values()));
        }
        Value::Object(map) => map.values_mut().for_each(settle),
        _ => {}
    }
}

fn count(model: &Model) -> u64 {
    model.elements.keys().filter(|key| !key.is_package()).count() as u64
}

/// What the files say outside their packages, compared as a set: how often a schema
/// or a comment is repeated depends only on the number of files.
fn outside(headers: [&BTreeSet<String>; 2], comments: [&BTreeSet<String>; 2], files: [usize; 2]) -> Option<Element> {
    if headers[0] == headers[1] && comments[0] == comments[1] {
        return None;
    }
    let values = [0, 1].map(|side| {
        let mut all: Vec<Value> = headers[side].iter().filter_map(|h| parse(h)).collect();
        if !comments[side].is_empty() {
            all.push(Value::Object(Map::from_iter([(COMMENTS.to_owned(), comments[side].iter().cloned().collect())])));
        }
        (!headers[side].is_empty()).then_some(Value::Array(all))
    });
    let mut e = Element {
        status: Status::Changed,
        tag: "AUTOSAR".into(),
        paths: [0, 1].map(|side| values[side].is_some().then(String::new)),
        files: files.map(|n| (0..n as u32).collect()),
        moved_file: false,
        moved_package: false,
        renamed: false,
        variant: None,
        brief: None,
        only_ids: false,
        package_move: None,
        json: [0, 1].map(|side| values[side].as_ref().map(Value::to_string)),
    };
    match &values {
        [Some(l), Some(r)] => {
            let (brief, only_ids) = detail::brief(l, r);
            (e.brief, e.only_ids) = (Some(brief), only_ids);
        }
        [Some(_), None] => e.status = Status::LeftOnly,
        _ => e.status = Status::RightOnly,
    }
    Some(e)
}

/// Files most of whose elements are in one new file, which has few others: the same file
/// by another name, such as `System_v1.arxml` and `System_v2.arxml`. `alone` are the
/// elements of only one side, which count as well.
fn renamed_files(left: &[String], right: &[String], pairs: &[(Slot, Slot)], alone: [&[Slot]; 2]) -> Vec<(u32, u32)> {
    /// An element split over more files than this does not tell which of them is which.
    const SPREAD: usize = 8;
    fn new(names: &[String], others: &[String]) -> Vec<bool> {
        let others: HashSet<&String> = others.iter().collect();
        names.iter().map(|name| !others.contains(name)).collect()
    }
    fn count<'a>(slots: impl Iterator<Item = &'a Slot>, files: usize) -> Vec<u64> {
        let mut out = vec![0; files];
        let elements = slots.flatten().filter(|(key, _)| !key.is_package());
        elements.flat_map(|(_, d)| &d.files).for_each(|&f| out[f as usize] += 1);
        out
    }
    let (gone, added) = (new(left, right), new(right, left));
    if !gone.contains(&true) || !added.contains(&true) {
        return Vec::new();
    }
    let from = count(pairs.iter().map(|(l, _)| l).chain(alone[0]), left.len());
    let to = count(pairs.iter().map(|(_, r)| r).chain(alone[1]), right.len());
    let mut shared: HashMap<(u32, u32), u64> = HashMap::new();
    for (l, r) in pairs {
        let (Some((key, l)), Some((_, r))) = (l, r) else { continue };
        let l: Vec<u32> = l.files.iter().copied().filter(|&f| gone[f as usize]).collect();
        let r: Vec<u32> = r.files.iter().copied().filter(|&f| added[f as usize]).collect();
        if key.is_package() || l.len() > SPREAD || r.len() > SPREAD {
            continue;
        }
        for (&a, &b) in l.iter().flat_map(|a| r.iter().map(move |b| (a, b))) {
            *shared.entry((a, b)).or_default() += 1;
        }
    }
    // More than half of either file.
    let mut out: Vec<_> = shared
        .into_iter()
        .filter(|&((a, b), n)| 2 * n > from[a as usize] && 2 * n > to[b as usize])
        .map(|(pair, _)| pair)
        .collect();
    // An element split over several files can be most of each: then none is the one.
    let (mut lefts, mut rights) = (HashMap::<u32, u32>::new(), HashMap::<u32, u32>::new());
    for (a, b) in &out {
        *lefts.entry(*a).or_default() += 1;
        *rights.entry(*b).or_default() += 1;
    }
    out.retain(|(a, b)| lefts[a] == 1 && rights[b] == 1);
    out.sort_unstable();
    out
}

/// Pairs of elements that are in another package on the right: of one type and name,
/// with at least half of their content in common, and no doubt about which is which.
/// Either of packages, for what they say of their own, or of all other elements.
fn find_moves(left: &[Slot], right: &[Slot], of_packages: bool) -> Vec<(usize, usize)> {
    let wanted = |slot: &'_ Slot| {
        slot.as_ref().is_some_and(|(key, definition)| key.is_package() == of_packages && definition.listed())
    };
    type Group = (Vec<usize>, Vec<usize>);
    let mut groups: BTreeMap<(&str, &str), Group> = BTreeMap::new();
    for (i, slot) in left.iter().enumerate().filter(|(_, slot)| wanted(slot)) {
        let (Key { path, tag, .. }, _) = slot.as_ref().expect("not matched yet");
        groups.entry((tag, name(path))).or_default().0.push(i);
    }
    for (i, slot) in right.iter().enumerate().filter(|(_, slot)| wanted(slot)) {
        let (Key { path, tag, .. }, _) = slot.as_ref().expect("not matched yet");
        if let Some(group) = groups.get_mut(&(tag.as_str(), name(path))) {
            group.1.push(i);
        }
    }
    groups.retain(|_, (l, r)| !r.is_empty() && l.len().saturating_mul(r.len()) <= 1_000_000);
    let prints = |slots: &[Slot], side: fn(&Group) -> &Vec<usize>| -> HashMap<usize, Vec<u64>> {
        let wanted: Vec<usize> = groups.values().flat_map(|g| side(g).iter().copied()).collect();
        wanted
            .into_par_iter()
            .map(|i| (i, fingerprint(&slots[i].as_ref().expect("not matched yet").1.json, None)))
            .collect()
    };
    let (lp, rp) = (prints(left, |g| &g.0), prints(right, |g| &g.1));
    let package_of = |slot: &Slot| package(&slot.as_ref().expect("not matched yet").0.path).to_owned();

    let mut out = Vec::new();
    let mut votes: HashMap<(String, String), u64> = HashMap::new();
    let mut open = Vec::new();
    for (l, r) in groups.into_values() {
        let mut matched = Vec::new();
        if let ([l], [r]) = (l.as_slice(), r.as_slice()) {
            if similarity(&lp[l], &rp[r]) >= 0.5 {
                matched.push((*l, *r));
            }
        } else {
            // Of several with one name, those whose content is found once on each side.
            for &a in &l {
                let mut equal = r.iter().filter(|b| lp[&a] == rp[*b]);
                if let (Some(&b), None) = (equal.next(), equal.next())
                    && l.iter().filter(|a| lp[*a] == rp[&b]).count() == 1
                {
                    matched.push((a, b));
                }
            }
        }
        for &(a, b) in &matched {
            *votes.entry((package_of(&left[a]), package_of(&right[b]))).or_default() += 1;
        }
        let (done_l, done_r): (HashSet<_>, HashSet<_>) = matched.iter().copied().unzip();
        out.extend(matched);
        let l: Vec<_> = l.into_iter().filter(|i| !done_l.contains(i)).collect();
        let r: Vec<_> = r.into_iter().filter(|i| !done_r.contains(i)).collect();
        if !l.is_empty() && !r.is_empty() {
            open.push((l, r));
        }
    }
    // The others go where the rest of their package went.
    for (l, r) in open {
        let mut taken = HashSet::new();
        for a in l {
            let from = package_of(&left[a]);
            let mut best: Vec<_> = r
                .iter()
                .filter_map(|&b| votes.get(&(from.clone(), package_of(&right[b]))).map(|&n| (n, b)))
                .filter(|(_, b)| similarity(&lp[&a], &rp[b]) >= 0.5)
                .collect();
            best.sort_unstable_by_key(|&(n, _)| std::cmp::Reverse(n));
            let clear = best.len() == 1 || best.len() > 1 && best[0].0 > best[1].0;
            if clear && taken.insert(best[0].1) {
                out.push((a, best[0].1));
            }
        }
    }
    out
}

/// The packages that the move of an element from `left` to `right` is a part of: the
/// outermost one that is gone from the right, or the one the element was in.
fn package_move<'a>(left: &'a str, right: &'a str, packages: &HashSet<String>) -> (&'a str, &'a str) {
    let nearest = (package(left), package(right));
    let (mut from, mut to) = nearest;
    let mut found = nearest;
    loop {
        if !packages.contains(from) {
            found = (from, to);
        }
        // Below, both have the same packages.
        if name(from) != name(to) || package(from).is_empty() || package(to).is_empty() {
            return found;
        }
        (from, to) = (package(from), package(to));
    }
}

/// Where the packages of moved elements went, `packages` being those on the right.
fn find_package_moves(pairs: &[(Slot, Slot)], packages: &HashSet<String>) -> Vec<PackageMove> {
    let mut moves: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (l, r) in pairs {
        let (Some((l, _)), Some((r, _))) = (l, r) else { continue };
        if package(&l.path) != package(&r.path) {
            let (from, to) = package_move(&l.path, &r.path, packages);
            moves.entry(from).or_default().insert(to);
        }
    }
    let mut out = Vec::new();
    for (from, to) in moves {
        let whole = to.len() == 1 && !from.is_empty() && !packages.contains(from);
        out.extend(to.into_iter().map(|to| PackageMove { from: from.into(), to: to.into(), elements: 0, whole }));
    }
    out
}

/// Pairs of packages that say something of their own, and that moved as a whole. Of
/// several that went to one package, the one it takes what it says from, if that is clear.
fn carried_packages(left: &[Slot], right: &[Slot], whole: &HashMap<String, String>) -> Vec<(usize, usize)> {
    fn packages(slots: &[Slot]) -> impl Iterator<Item = (usize, &Key, &Definition)> {
        let some = slots.iter().enumerate().filter_map(|(i, slot)| slot.as_ref().map(|(k, d)| (i, k, d)));
        some.filter(|(_, key, _)| key.is_package())
    }
    let theirs: HashMap<&str, (usize, &Definition)> =
        packages(right).map(|(i, key, d)| (key.path.as_str(), (i, d))).collect();
    let mut into: BTreeMap<usize, Vec<(usize, &Key, &Definition)>> = BTreeMap::new();
    for (i, key, definition) in packages(left) {
        let new = followed(&key.path, whole);
        if let Some(&(j, other)) = new.and_then(|new| theirs.get(new.as_str()))
            && (definition.listed() || other.listed())
        {
            into.entry(j).or_default().push((i, key, definition));
        }
    }
    let print = |key: &Key, d: &Definition| fingerprint(&d.json, Some(name(&key.path)));
    into.into_iter()
        .filter_map(|(j, mut from)| {
            if from.len() > 1 {
                from.retain(|(_, _, d)| d.listed());
            }
            if from.len() > 1 {
                let (key, definition) = right[j].as_ref()?;
                let now = print(key, definition);
                let alike: Vec<f64> = from.iter().map(|(_, key, d)| similarity(&print(key, d), &now)).collect();
                let best = alike.iter().copied().fold(0.0, f64::max);
                let mut alike = alike.into_iter();
                from.retain(|_| alike.next() == Some(best));
            }
            let [(i, ..)] = from[..] else { return None };
            Some((i, j))
        })
        .collect()
}

/// Pairs of elements with other names: of one type, and with one UUID or, in the same
/// package, with nearly the same content, where no other element comes close.
fn find_renames(left: &[Slot], right: &[Slot], whole: &HashMap<String, String>) -> Vec<(usize, usize)> {
    /// Less content than this says too little to know an element by.
    const DETAILS: usize = 5;
    const ALIKE: f64 = 0.9;
    const APART: f64 = 0.05;
    fn get(slots: &[Slot], i: usize) -> &(Key, Definition) {
        slots[i].as_ref().expect("not matched yet")
    }
    fn by_uuid<'a>(slots: &'a [Slot], open: &[usize]) -> HashMap<(&'a str, &'a str), Option<usize>> {
        let mut found = HashMap::new();
        for &i in open {
            let (key, definition) = get(slots, i);
            if let Some(uuid) = &definition.uuid {
                found.entry((key.tag.as_str(), uuid.as_str())).and_modify(|at| *at = None).or_insert(Some(i));
            }
        }
        found
    }
    let elements =
        |slots: &[Slot]| -> Vec<usize> { (0..slots.len()).filter(|&i| !get(slots, i).0.is_package()).collect() };
    let (mut ours, mut theirs) = (elements(left), elements(right));
    let uuids = by_uuid(right, &theirs);
    let mut out: Vec<(usize, usize)> =
        by_uuid(left, &ours).into_iter().filter_map(|(uuid, i)| Some((i?, (*uuids.get(&uuid)?)?))).collect();
    let (done_l, done_r): (HashSet<usize>, HashSet<usize>) = out.iter().copied().unzip();
    ours.retain(|i| !done_l.contains(i));
    theirs.retain(|i| !done_r.contains(i));

    type Group = (Vec<usize>, Vec<usize>);
    let mut groups: BTreeMap<(&str, String), Group> = BTreeMap::new();
    for i in ours {
        let key = &get(left, i).0;
        let now = followed(package(&key.path), whole).unwrap_or_else(|| package(&key.path).to_owned());
        groups.entry((&key.tag, now)).or_default().0.push(i);
    }
    for i in theirs {
        let key = &get(right, i).0;
        if let Some(group) = groups.get_mut(&(key.tag.as_str(), package(&key.path).to_owned())) {
            group.1.push(i);
        }
    }
    groups.retain(|_, (_, r)| !r.is_empty());
    let prints = |slots: &[Slot], group: Vec<usize>| -> Vec<(usize, Vec<u64>)> {
        let one = |i: usize| (i, fingerprint(&get(slots, i).1.json, Some(name(&get(slots, i).0.path))));
        group.into_iter().map(one).filter(|(_, print)| print.len() >= DETAILS).collect()
    };
    let by_content: Vec<Vec<(usize, usize)>> = groups
        .into_par_iter()
        .map(|(_, (l, r))| {
            let (mut l, mut r) = (prints(left, l), prints(right, r));
            let mut counts: HashMap<&[u64], [usize; 2]> = HashMap::new();
            l.iter().for_each(|(_, print)| counts.entry(print).or_default()[0] += 1);
            r.iter().for_each(|(_, print)| counts.entry(print).or_default()[1] += 1);
            let once: HashSet<Vec<u64>> =
                counts.into_iter().filter(|(_, n)| *n == [1, 1]).map(|(print, _)| print.to_vec()).collect();
            let place = |of: &[(usize, Vec<u64>)], print| of.iter().find(|(_, p)| p == print).map(|(i, _)| *i);
            let mut found: Vec<_> = once.iter().filter_map(|p| Some((place(&l, p)?, place(&r, p)?))).collect();
            l.retain(|(_, print)| !once.contains(print));
            r.retain(|(_, print)| !once.contains(print));
            if l.len().saturating_mul(r.len()) > 10_000 {
                return found;
            }
            let alike: Vec<Vec<f64>> =
                l.iter().map(|(_, a)| r.iter().map(|(_, b)| similarity(a, b)).collect()).collect();
            for (i, row) in alike.iter().enumerate() {
                for (j, &s) in row.iter().enumerate() {
                    let near = |other: f64| other > s - APART;
                    let doubt = row.iter().enumerate().any(|(k, &other)| k != j && near(other))
                        || alike.iter().enumerate().any(|(k, row)| k != i && near(row[j]));
                    if s >= ALIKE && !doubt {
                        found.push((l[i].0, r[j].0));
                    }
                }
            }
            found
        })
        .collect();
    out.extend(by_content.into_iter().flatten());
    out
}

/// What an element says, detail by detail and without order, UUIDs and the packages
/// that references name, so that it is known again in another package. With its `own`
/// name left out, it is known under another name as well.
fn fingerprint(json: &str, own: Option<&str>) -> Vec<u64> {
    let hash = |key: &str, text: &str| {
        let mut h = DefaultHasher::new();
        let text = if text.starts_with('/') { name(text) } else { text };
        match own {
            Some(own) if text.trim() == own => (key, "\0").hash(&mut h),
            // Names of what belongs to it are often made from its own.
            Some(own) if own.len() > 3 => (key, text.replace(own, "\0")).hash(&mut h),
            _ => (key, text).hash(&mut h),
        }
        h.finish()
    };
    fn add(value: &Value, key: &str, hash: &impl Fn(&str, &str) -> u64, out: &mut Vec<u64>) {
        match value {
            Value::String(text) => out.push(hash(key, text)),
            Value::Array(items) => items.iter().for_each(|v| add(v, key, hash, out)),
            Value::Object(map) => {
                for (k, v) in map {
                    match k.as_str() {
                        "@attributes" => out.extend(
                            v.as_object()
                                .into_iter()
                                .flatten()
                                .filter(|(k, _)| !matches!(k.as_str(), "UUID" | "S" | "T"))
                                .map(|(k, v)| hash(k, v.as_str().unwrap_or_default())),
                        ),
                        "@text" | "@content" | "@named" | "@references" => add(v, key, hash, out),
                        _ if k.starts_with('→') => add(v, key, hash, out),
                        _ => add(v, k, hash, out),
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    match parse(json) {
        Some(value) => add(&value, "", &hash, &mut out),
        None => out.push(0),
    }
    out.sort_unstable();
    out
}

/// The share of two sorted fingerprints that is in both.
fn similarity(a: &[u64], b: &[u64]) -> f64 {
    let (mut i, mut j, mut both) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => (i, j, both) = (i + 1, j + 1, both + 1),
        }
    }
    if a.is_empty() && b.is_empty() { 1.0 } else { 2.0 * both as f64 / (a.len() + b.len()) as f64 }
}

/// What references can follow to another path.
struct Moves {
    /// Elements that were found again. What is in them went along.
    elements: HashMap<String, String>,
    /// Packages that moved as a whole, each with its subpackages. An element that was
    /// in one but was not found again is gone, whatever has its name there now.
    packages: HashMap<String, String>,
}

impl Moves {
    fn target(&self, path: &str) -> Option<String> {
        let package = self.packages.get(path.trim_end()).map(|new| format!("{new}{}", &path[path.trim_end().len()..]));
        package.or_else(|| followed(path, &self.elements))
    }
}

fn follow(value: &mut Value, reference: bool, moves: &Moves) {
    match value {
        Value::String(path) if reference => {
            if let Some(new) = moves.target(path) {
                *path = new;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| follow(v, reference, moves)),
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                match key.as_str() {
                    "@attributes" => {}
                    "@text" | "@content" | "@named" | "@references" => follow(value, reference, moves),
                    _ if key.starts_with('→') => follow(value, reference, moves),
                    _ => follow(value, arxml::is_reference(key), moves),
                }
            }
            // A list matched by target names the targets in its keys.
            if map.keys().any(|k| k.starts_with("→ ")) {
                *map = std::mem::take(map)
                    .into_iter()
                    .map(|(key, value)| match key.strip_prefix("→ ") {
                        Some(targets) => {
                            let new = targets
                                .split(" ▸ ")
                                .map(|t| moves.target(t).unwrap_or_else(|| t.to_owned()))
                                .collect::<Vec<_>>();
                            (format!("→ {}", new.join(" ▸ ")), value)
                        }
                        None => (key, value),
                    })
                    .collect();
            }
        }
        _ => {}
    }
}

/// Where a path leads after `moves`, by the innermost element of it that moved.
fn followed(path: &str, moves: &HashMap<String, String>) -> Option<String> {
    let mut end = path.trim_end().len();
    if !path.starts_with('/') {
        return None;
    }
    while end > 0 {
        if let Some(new) = moves.get(&path[..end]) {
            return Some(format!("{new}{}", &path[end..]));
        }
        end = path[..end].rfind('/')?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{SourceOptions, SourceSpec, open_pair};
    use std::path::Path;

    /// A signal of a package, with a length and what else it says.
    fn signal(name: &str, length: u32, more: &str) -> String {
        format!("<I-SIGNAL><SHORT-NAME>{name}</SHORT-NAME><LENGTH>{length}</LENGTH>{more}</I-SIGNAL>")
    }
    fn package(name: &str, elements: &str) -> String {
        format!("<AR-PACKAGE><SHORT-NAME>{name}</SHORT-NAME><ELEMENTS>{elements}</ELEMENTS></AR-PACKAGE>")
    }
    fn file(packages: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<AUTOSAR xmlns=\"http://autosar.org/schema/r4.0\">\n<AR-PACKAGES>{packages}</AR-PACKAGES>\n</AUTOSAR>\n"
        )
    }
    fn write(root: &Path, files: &[(&str, String)]) {
        for (name, text) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
    fn compare_with(left: &[(&str, String)], right: &[(&str, String)], opts: &CompareOptions) -> Project {
        let dir = tempfile::tempdir().unwrap();
        let sides = ["l", "r"].map(|s| dir.path().join(s));
        sides.iter().for_each(|s| std::fs::create_dir_all(s).unwrap());
        write(&sides[0], left);
        write(&sides[1], right);
        let [l, r] = sides.map(|s| SourceSpec::parse(s.to_str().unwrap()));
        let (l, r) = open_pair(&l, &r, SourceOptions::default(), false).unwrap();
        compare(&l, &r, opts, false, &Control::default()).unwrap()
    }
    fn project(left: &[(&str, String)], right: &[(&str, String)]) -> Project {
        compare_with(left, right, &CompareOptions::default())
    }
    fn shown(p: &Project) -> Vec<(Status, &str)> {
        p.elements.iter().map(|e| (e.status, e.path())).collect()
    }

    #[test]
    fn an_element_in_another_file_is_the_same_model() {
        let (a, b, c) = (signal("A", 1, ""), signal("B", 2, ""), signal("C", 3, ""));
        let p = project(
            &[("one.arxml", file(&package("P", &format!("{a}{b}")))), ("two.arxml", file(&package("P", &c)))],
            &[("one.arxml", file(&package("P", &a))), ("sub/two.arxml", file(&package("P", &format!("{c}{b}"))))],
        );
        // two.arxml is sub/two.arxml now only if most of it is; here half of it is.
        assert!(p.same_model());
        assert!(p.elements.iter().all(|e| e.status == Status::Moved && e.moved_file && !e.moved_package));
        assert!(shown(&p).contains(&(Status::Moved, "/P/B")));
        assert_eq!((p.summary.elements, p.summary.changed + p.summary.left_only), ([3, 3], 0));
    }
    #[test]
    fn a_renamed_file_moves_nothing() {
        let all = |n: u32| file(&package("P", &(0..n).map(|i| signal(&format!("S{i}"), i, "")).collect::<String>()));
        let p = project(&[("System_v1.arxml", all(5))], &[("System_v2.arxml", all(6))]);
        assert_eq!(p.renamed, [(0, 0)]);
        assert_eq!(shown(&p), [(Status::RightOnly, "/P/S5")]);
        assert_eq!(p.summary.same, 5);
    }
    #[test]
    fn a_file_is_renamed_only_when_most_of_it_is_in_the_other() {
        let of = |names: &[&str]| file(&package("P", &names.iter().map(|n| signal(n, 1, "")).collect::<String>()));
        // One element in common says nothing among others that are gone or new.
        let p = project(&[("a.arxml", of(&["A", "B", "C"]))], &[("b.arxml", of(&["A", "D", "E"]))]);
        assert!(p.renamed.is_empty());
        assert!(shown(&p).contains(&(Status::Moved, "/P/A")));
        let p = project(&[("a.arxml", of(&["A", "B", "C"]))], &[("b.arxml", of(&["A", "B", "D"]))]);
        assert_eq!((p.renamed.as_slice(), p.summary.moved), (&[(0, 0)][..], 0));
        // Two files that the same elements are in: neither is the one.
        let p = project(&[("a.arxml", of(&["A"]))], &[("b.arxml", of(&["A"])), ("c.arxml", of(&["A"]))]);
        assert_eq!((p.renamed.as_slice(), shown(&p)), (&[][..], vec![(Status::Moved, "/P/A")]));
        // An element that is split on both sides does not hide which file is which.
        let p = project(
            &[("a_v1.arxml", of(&["A", "S"])), ("b_v1.arxml", of(&["B", "S"]))],
            &[("a_v2.arxml", of(&["A", "S"])), ("b_v2.arxml", of(&["B", "S"]))],
        );
        assert_eq!((p.renamed.as_slice(), p.summary.same), (&[(0, 0), (1, 1)][..], 3));
    }
    #[test]
    fn changes_additions_and_removals_are_found_across_files() {
        let p = project(
            &[("a.arxml", file(&package("P", &(signal("A", 1, "") + &signal("Old", 1, "")))))],
            &[
                ("a.arxml", file(&package("P", &signal("New", 1, "")))),
                ("b.arxml", file(&package("P", &signal("A", 2, "")))),
            ],
        );
        assert_eq!(shown(&p), [(Status::Changed, "/P/A"), (Status::RightOnly, "/P/New"), (Status::LeftOnly, "/P/Old")]);
        assert!(p.elements[0].moved_file && !p.same_model());
        assert_eq!(p.elements[0].text(0).unwrap(), "SHORT-NAME: A\nLENGTH: 1\n");
        assert_eq!(p.elements[0].text(1).unwrap(), "SHORT-NAME: A\nLENGTH: 2\n");
        assert_eq!(p.elements[0].brief.as_deref(), Some("LENGTH 1 → 2"));
    }
    #[test]
    fn references_follow_an_element_to_its_new_package() {
        let reference = |path: &str| format!("<SYSTEM-SIGNAL-REF DEST=\"SYSTEM-SIGNAL\">{path}</SYSTEM-SIGNAL-REF>");
        let target =
            "<SYSTEM-SIGNAL><SHORT-NAME>Speed</SHORT-NAME><DYNAMIC-LENGTH>false</DYNAMIC-LENGTH></SYSTEM-SIGNAL>";
        let side = |home: &str, to: &str, length| {
            vec![(
                "s.arxml",
                file(
                    &(package("I", &signal("A", length, &reference(to)))
                        + &package(home, target)
                        + &package("Z", &signal("Z", 1, ""))),
                ),
            )]
        };
        let p = project(&side("Old", "/Old/Speed", 8), &side("New", "/New/Speed", 8));
        assert_eq!(shown(&p), [(Status::References, "/I/A"), (Status::Moved, "/New/Speed")]);
        assert_eq!(p.elements[1].paths[0].as_deref(), Some("/Old/Speed"));
        assert!(p.elements[1].moved_package && !p.elements[1].moved_file && !p.same_model());
        // Another change besides, or a reference to something else, is a change.
        for other in [side("New", "/New/Speed", 9), side("New", "/New/Other", 8)] {
            assert_eq!(project(&side("Old", "/Old/Speed", 8), &other).elements[0].status, Status::Changed);
        }
        // Matched by target, the reference is in a key as well.
        let list = |to: &str| format!("<SIGNAL-REFS>{}{}</SIGNAL-REFS>", reference(to), reference("/Z/Z"));
        let side = |home: &str, to: &str| {
            vec![("s.arxml", file(&(package("I", &signal("A", 8, &list(to))) + &package(home, target))))]
        };
        let mut opts = CompareOptions::default();
        opts.arxml.reference_order = true;
        let p = compare_with(&side("Old", "/Old/Speed"), &side("Zoo", "/Zoo/Speed"), &opts);
        assert_eq!(shown(&p), [(Status::References, "/I/A"), (Status::Moved, "/Zoo/Speed")]);
    }
    #[test]
    fn references_do_not_follow_an_element_that_is_gone_from_a_moved_package() {
        let values = |n: u32| (0..8).map(|i| format!("<V{i}>{n}</V{i}>")).collect::<String>();
        let user = |to: &str| package("I", &signal("User", 1, &format!("<X-REF DEST=\"X\">{to}</X-REF>")));
        let side = |home: &str, to: &str, other: &str| {
            let sub = format!("<AR-PACKAGES>{}</AR-PACKAGES>", package("Sub", &signal("Deep", 5, "")));
            let moved =
                package(home, &(signal("A", 1, "") + other)).replace("</ELEMENTS>", &format!("</ELEMENTS>{sub}"));
            [("a.arxml", file(&(user(&format!("/{home}{to}")) + &moved)))]
        };
        let status = |to: &str, left: &str, right: &str| {
            let p = project(&side("Old", to, left), &side("New", to, right));
            assert!(p.package_moves[0].whole);
            p.elements.iter().find(|e| e.path() == "/I/User").unwrap().status
        };
        let (b, other) = (signal("B", 1, &values(1)), signal("B", 2, &values(2)));
        let pdu = b.replace("I-SIGNAL>", "PDU>");
        // One of the same name is there now, but it is another element, and so is what is in it.
        for to in ["/B", "/B/Part"] {
            assert_eq!(status(to, &b, &other), Status::Changed);
            assert_eq!(status(to, &b, &pdu), Status::Changed);
            assert_eq!(status(to, &b, &b), Status::References);
        }
        // The package and those in it are the same ones, and so are the elements found again.
        for to in ["", "/Sub", "/Sub/Deep", "/A/Part"] {
            assert_eq!(status(to, &b, &other), Status::References, "{to}");
        }
        // A subpackage that is not there did not move.
        assert_eq!(status("/None", &b, &other), Status::Changed);
    }
    #[test]
    fn packages_that_became_one_are_not_all_paired_with_it() {
        let own = |name: &str, category: &str, element: &str| {
            let category = if category.is_empty() { String::new() } else { format!("<CATEGORY>{category}</CATEGORY>") };
            package(name, &signal(element, 1, "")).replace("<ELEMENTS>", &format!("{category}<ELEMENTS>"))
        };
        let run = |one: &str, two: &str, now: &str| {
            let both = own("New", now, "A").replace("</ELEMENTS>", &(signal("B", 1, "") + "</ELEMENTS>"));
            let p = project(
                &[("a.arxml", file(&(own("One", one, "A") + &own("Two", two, "B"))))],
                &[("a.arxml", file(&both))],
            );
            assert_eq!(p.package_moves.iter().filter(|m| m.whole && m.to == "/New").count(), 2);
            let packages = p.elements.iter().filter(|e| e.tag == PACKAGE);
            packages.map(|e| (e.status, e.paths[0].clone().unwrap_or_default())).collect::<Vec<_>>()
        };
        let (one, two) = (|| "/One".to_owned(), || "/Two".to_owned());
        assert_eq!(run("X", "", "X"), [(Status::Moved, one())]);
        assert_eq!(run("", "X", "X"), [(Status::Moved, two())]);
        assert_eq!(run("X", "Y", "Y"), [(Status::Moved, two()), (Status::LeftOnly, one())]);
        // No telling which of them it is.
        let none = [(Status::RightOnly, String::new()), (Status::LeftOnly, one()), (Status::LeftOnly, two())];
        assert_eq!(run("X", "Y", "Z"), none);
        assert_eq!(run("X", "X", "X"), none);
    }
    #[test]
    fn a_doubtful_move_is_a_removal_and_an_addition() {
        // Same name and type, other content.
        let long = |n: u32| (0..8).map(|i| format!("<V{i}>{n}</V{i}>")).collect::<String>();
        let p = project(
            &[("a.arxml", file(&package("P", &signal("A", 1, &long(1)))))],
            &[("a.arxml", file(&package("Q", &signal("A", 2, &long(2)))))],
        );
        assert_eq!(shown(&p), [(Status::LeftOnly, "/P/A"), (Status::RightOnly, "/Q/A")]);
        // Two that fit equally well.
        let p = project(
            &[("a.arxml", file(&package("P", &signal("A", 1, ""))))],
            &[("a.arxml", file(&(package("Q", &signal("A", 1, "")) + &package("R", &signal("A", 1, "")))))],
        );
        assert_eq!(p.summary.moved, 0);
        assert_eq!((p.summary.left_only, p.summary.right_only), (1, 2));
    }
    #[test]
    fn a_name_used_twice_moves_with_its_package() {
        let ecu = |name: &str, n: u32| package(name, &(signal(&format!("Only{n}"), n, "") + &signal("Speed", 8, "")));
        let p = project(
            &[("a.arxml", file(&(ecu("EcuA", 1) + &ecu("EcuB", 2))))],
            &[("a.arxml", file(&(ecu("NewA", 1) + &ecu("NewB", 2))))],
        );
        let moves: Vec<_> =
            p.elements.iter().map(|e| (e.paths[0].as_deref().unwrap(), e.paths[1].as_deref().unwrap())).collect();
        assert_eq!(p.summary.moved, 4, "{moves:?}");
        assert!(moves.contains(&("/EcuA/Speed", "/NewA/Speed")) && moves.contains(&("/EcuB/Speed", "/NewB/Speed")));
    }
    #[test]
    fn an_element_split_over_files_is_one() {
        let module = |containers: &str| {
            format!("<MODULE><SHORT-NAME>Com</SHORT-NAME><CONTAINERS>{containers}</CONTAINERS></MODULE>")
        };
        let container = |n: u32| format!("<C><SHORT-NAME>C{n}</SHORT-NAME><V>{n}</V></C>");
        let whole = [("a.arxml", file(&package("P", &module(&(container(1) + &container(2) + &container(3))))))];
        let split = |third: u32| {
            [
                ("a.arxml", file(&package("P", &module(&(container(3) + &container(1)))))),
                ("b.arxml", file(&package("P", &module(&container(2).replace("<V>2", &format!("<V>{third}")))))),
            ]
        };
        let p = project(&whole, &split(2));
        assert_eq!(shown(&p), [(Status::Moved, "/P/Com")]);
        assert_eq!((p.elements[0].files[1].as_slice(), p.same_model()), (&[0, 1][..], true));
        assert_eq!(shown(&project(&whole, &split(9))), [(Status::Changed, "/P/Com")]);
        assert!(p.conflicts.is_empty());
        // Unnamed items of a list come together too.
        let list = |items: &[&str]| {
            let items: String = items.iter().map(|i| format!("<X-REF DEST=\"X\">{i}</X-REF>")).collect();
            package("P", &format!("<L><SHORT-NAME>L</SHORT-NAME><X-REFS>{items}</X-REFS></L>"))
        };
        let p = project(
            &[("a.arxml", file(&list(&["/a", "/b"])))],
            &[("a.arxml", file(&list(&["/a"]))), ("b.arxml", file(&list(&["/b"])))],
        );
        assert_eq!(shown(&p), [(Status::Moved, "/P/L")]);
    }
    #[test]
    fn a_split_configuration_module_is_one_despite_its_plural_name() {
        let module = |containers: &str| {
            let tag = "ECUC-MODULE-CONFIGURATION-VALUES";
            let definition = "<DEFINITION-REF DEST=\"ECUC-MODULE-DEF\">/AUTOSAR/EcucDefs/Com</DEFINITION-REF>";
            let com = format!("<SHORT-NAME>Com</SHORT-NAME>{definition}<CONTAINERS>{containers}</CONTAINERS>");
            file(&package("P", &format!("<{tag}>{com}</{tag}>")))
        };
        let container = |n: u32| {
            let id = format!("<ECUC-NUMERICAL-PARAM-VALUE><VALUE>{n}</VALUE></ECUC-NUMERICAL-PARAM-VALUE>");
            let values = format!("<PARAMETER-VALUES>{id}</PARAMETER-VALUES>");
            format!("<ECUC-CONTAINER-VALUE><SHORT-NAME>C{n}</SHORT-NAME>{values}</ECUC-CONTAINER-VALUE>")
        };
        let whole = [("com.arxml", module(&(container(1) + &container(2))))];
        let split = [("a.arxml", module(&container(1))), ("b.arxml", module(&container(2)))];
        let p = project(&whole, &split);
        assert_eq!((shown(&p), p.conflicts.len()), (vec![(Status::Moved, "/P/Com")], 0));
        // The same for properties, which have no name.
        let props = |parts: &str| file(&package("P", &signal("A", 1, &format!("<X-PROPS>{parts}</X-PROPS>"))));
        let (one, other) = ("<INIT><V1>1</V1></INIT>", "<INIT><V2>2</V2></INIT>");
        let whole = [("a.arxml", props("<INIT><V1>1</V1><V2>2</V2></INIT>"))];
        let p = project(&whole, &[("a.arxml", props(one)), ("b.arxml", props(other))]);
        assert!(p.same_model() && p.conflicts.is_empty(), "{:?}", shown(&p));
    }
    #[test]
    fn a_part_without_the_content_of_a_container_contradicts_nothing() {
        // Tools write a container whose content is in another file with a line break in it.
        let desc = "<DESC><L-2 L=\"EN\">Speed</L-2></DESC>";
        let whole = [("a.arxml", file(&package("P", &signal("A", 1, desc))))];
        let split = |empty: &str| {
            [
                ("a.arxml", file(&package("P", &signal("A", 1, empty)))),
                ("b.arxml", file(&package("P", &signal("A", 1, desc)))),
            ]
        };
        for empty in ["<DESC/>", "<DESC></DESC>", "<DESC>\n          </DESC>", "<DESC>\r\n\t</DESC>"] {
            let p = project(&whole, &split(empty));
            assert!(p.conflicts.is_empty() && p.same_model(), "{empty:?}: {:?}", shown(&p));
        }
        // Blanks alone are a value, and so is any other text.
        for text in ["<DESC>  </DESC>", "<DESC>x</DESC>"] {
            assert_eq!(project(&whole, &split(text)).conflicts.len(), 1, "{text:?}");
        }
        let one = |value: &str| file(&package("P", &signal("A", 1, &format!("<VALUE>{value}</VALUE>"))));
        let p = project(&[("a.arxml", one("x"))], &[("a.arxml", one("x")), ("b.arxml", one(""))]);
        assert_eq!((p.summary.changed, p.conflicts.len()), (1, 1));
    }
    #[test]
    fn contradicting_definitions_are_kept_apart_and_reported() {
        let one = |n: u32| file(&package("P", &signal("A", n, "")));
        let left = [("a.arxml", one(1)), ("b.arxml", one(2))];
        let p = project(&left, &[("a.arxml", one(1)), ("b.arxml", one(3))]);
        assert_eq!(shown(&p), [(Status::Changed, "/P/A")]);
        assert_eq!(p.conflicts.len(), 2);
        assert_eq!((p.conflicts[0].side, p.conflicts[0].files.as_slice()), (0, &[0, 1][..]));
        assert_eq!(p.elements[0].brief.as_deref(), Some("contradicting definitions on both sides"));
        let text = p.elements[0].text(0).unwrap();
        assert!(
            text.contains("@definition 2") && text.contains("LENGTH: 1\n") && text.contains("LENGTH: 2\n"),
            "{text}"
        );
        // The same definition twice is no contradiction, wherever it is.
        let p = project(&[("a.arxml", one(1))], &[("a.arxml", one(1)), ("b.arxml", one(1))]);
        assert!(p.conflicts.is_empty() && p.same_model());
        // Nor are they lost within one file.
        let twice = file(&package("P", &(signal("A", 1, "") + &signal("A", 2, ""))));
        assert_eq!(project(&[("a.arxml", twice)], &[("a.arxml", one(1))]).summary.changed, 1);
    }
    #[test]
    fn what_is_outside_the_elements_counts_as_well() {
        let base = file(&package("P", &signal("A", 1, "")));
        let one = |text: String| [("a.arxml", text)];
        for (changed, path) in [
            (base.replace("<ELEMENTS>", "<CATEGORY>STANDARD</CATEGORY><ELEMENTS>"), "/P"),
            (base.replace("</I-SIGNAL>", "</I-SIGNAL><!-- end -->"), "/P"),
            (base.replace("</I-SIGNAL>", "</I-SIGNAL><I-SIGNAL><LENGTH>3</LENGTH></I-SIGNAL>"), "/P"),
            (base.replace("<AR-PACKAGES>", "<ADMIN-DATA><LANGUAGE>EN</LANGUAGE></ADMIN-DATA><AR-PACKAGES>"), ""),
            (base.replace("r4.0", "r5.0"), ""),
            (base.replace("<AUTOSAR", "<!-- tool 2 --><AUTOSAR"), ""),
            (base.replace("</AR-PACKAGES>", "<AR-PACKAGE><LONG-NAME>x</LONG-NAME></AR-PACKAGE></AR-PACKAGES>"), ""),
        ] {
            let p = project(&one(base.clone()), &one(changed));
            assert_eq!(shown(&p), [(Status::Changed, path)]);
        }
        let empty = base.replace("</AR-PACKAGES>", "<AR-PACKAGE><SHORT-NAME>E</SHORT-NAME></AR-PACKAGE></AR-PACKAGES>");
        assert_eq!(shown(&project(&one(base.clone()), &one(empty))), [(Status::RightOnly, "/E")]);
        // Another file of the same kind says nothing new.
        let two = [("a.arxml", base.clone()), ("b.arxml", file(&package("P", &signal("B", 1, ""))))];
        assert_eq!(shown(&project(&one(base), &two)), [(Status::RightOnly, "/P/B")]);
    }
    #[test]
    fn ignored_details_do_not_count() {
        let plain = file(&package("P", &signal("A", 1, "")));
        let noisy =
            plain.replace("<I-SIGNAL>", "<I-SIGNAL UUID=\"1\">").replace("<AUTOSAR", "<!-- exported today --><AUTOSAR");
        let mut opts = CompareOptions::default();
        assert_eq!(
            compare_with(&[("a.arxml", plain.clone())], &[("a.arxml", noisy.clone())], &opts).summary.changed,
            2
        );
        (opts.arxml.uuids, opts.arxml.comments) = (true, true);
        let p = compare_with(&[("a.arxml", plain)], &[("a.arxml", noisy)], &opts);
        assert!(p.elements.is_empty() && p.same_model());
    }
    /// A signal with enough to it to be known by its content.
    fn rich(name: &str, length: u32, more: &str) -> String {
        let details: String = (0..12).map(|i| format!("<D{i}>{i}</D{i}>")).collect();
        let to = format!("<SYSTEM-SIGNAL-REF DEST=\"SYSTEM-SIGNAL\">/S/{name}_Sys</SYSTEM-SIGNAL-REF>");
        signal(name, length, &(details + &to + more))
    }
    #[test]
    fn a_package_has_no_uuid_when_every_file_gives_it_another() {
        let one = |uuid: &str, name: &str| {
            file(&package("P", &signal(name, 1, "")).replace("<AR-PACKAGE>", &format!("<AR-PACKAGE UUID=\"{uuid}\">")))
        };
        let split = [("a.arxml", one("1", "A")), ("b.arxml", one("2", "B"))];
        let again = [("a.arxml", one("3", "A")), ("b.arxml", one("4", "B"))];
        let whole = [("all.arxml", one("5", "A")), ("b.arxml", one("5", "B"))];
        for other in [&again, &whole] {
            let p = project(&split, other);
            assert!(p.same_model() && p.conflicts.is_empty(), "{:?}", shown(&p));
        }
        // The one UUID of a package that is in one file counts, as anywhere else.
        let p = project(&[("a.arxml", one("1", "A"))], &[("a.arxml", one("2", "A"))]);
        assert_eq!((shown(&p), p.summary.only_ids), (vec![(Status::Changed, "/P")], 1));
        assert!(p.elements[0].only_ids && p.elements[0].brief.as_deref().unwrap().starts_with("only UUIDs"));
        // Only what the files do not agree on is left out: here not the timestamp.
        let one = |uuid: &str, time: &str, name: &str| {
            let ids = format!("<AR-PACKAGE UUID=\"{uuid}\" T=\"{time}\">");
            file(&package("P", &signal(name, 1, "")).replace("<AR-PACKAGE>", &ids))
        };
        let two = |[a, b]: [(&str, &str); 2]| [("a.arxml", one(a.0, a.1, "A")), ("b.arxml", one(b.0, b.1, "B"))];
        for (left, right, same) in [
            ([("1", "1"), ("2", "1")], [("3", "2"), ("4", "2")], false),
            ([("1", "1"), ("1", "2")], [("2", "3"), ("2", "4")], false),
            ([("1", "1"), ("1", "2")], [("1", "3"), ("1", "4")], true),
            // One side is at odds about the one, the other about the other.
            ([("1", "1"), ("2", "1")], [("3", "2"), ("3", "3")], true),
        ] {
            let p = project(&two(left), &two(right));
            assert_eq!((p.same_model(), p.summary.only_ids), (same, u64::from(!same)), "{left:?} {right:?}");
            assert!(same || p.elements[0].text(0) != p.elements[0].text(1));
        }
        // Other contradictions are still there.
        let mut other = again.clone();
        other[1].1 = other[1].1.replace("<ELEMENTS>", "<CATEGORY>X</CATEGORY><ELEMENTS>");
        assert_eq!(shown(&project(&split, &other)), [(Status::Changed, "/P")]);
    }
    #[test]
    fn comments_have_no_order_among_files() {
        let (a, b) = (signal("A", 1, ""), signal("B", 2, ""));
        let with = |comments: &str, elements: &str| {
            file(&package("P", &format!("{comments}{elements}"))).replace("<AR-PACKAGES>", "<!-- top --><AR-PACKAGES>")
        };
        let whole = [("a.arxml", with("<!-- z --><!-- a -->", &format!("{a}{b}")))];
        let split = [("a.arxml", with("<!-- a -->", &a)), ("b.arxml", with("<!-- z -->", &b))];
        let p = project(&whole, &split);
        assert!(p.same_model(), "{:?}", shown(&p));
        // One that is new, gone or different still shows.
        let other = [split[0].clone(), ("b.arxml", with("<!-- y -->", &b))];
        let p = project(&whole, &other);
        assert_eq!(p.elements.iter().filter(|e| e.status == Status::Changed).count(), 1);
        assert_eq!((p.elements[0].path(), p.elements[0].brief.as_deref()), ("/P", Some("comments")));
        // Within an element that several files share, too; in one file, they keep their place.
        let l = |parts: &str| file(&package("P", &format!("<L><SHORT-NAME>L</SHORT-NAME>{parts}</L>")));
        let whole = [("a.arxml", l("<!-- x --><V1>1</V1><!-- c --><V2>2</V2>"))];
        let split = [("a.arxml", l("<!-- c --><V2>2</V2>")), ("b.arxml", l("<!-- x --><V1>1</V1>"))];
        assert!(project(&whole, &split).same_model());
        assert_eq!(project(&whole, &[("a.arxml", l("<!-- c --><V1>1</V1><!-- x --><V2>2</V2>"))]).summary.changed, 1);
    }
    #[test]
    fn a_package_moves_as_a_whole_with_what_refers_to_it() {
        let elements = |n: u32| (0..n).map(|i| signal(&format!("S{i}"), i, "")).collect::<String>();
        let own = |name: &str, what: &str, inner: &str| {
            format!("<AR-PACKAGE><SHORT-NAME>{name}</SHORT-NAME><CATEGORY>{what}</CATEGORY>{inner}</AR-PACKAGE>")
        };
        let bases = |to: &str| {
            let to = format!("<PACKAGE-REF DEST=\"AR-PACKAGE\">{to}</PACKAGE-REF>");
            format!(
                "<REFERENCE-BASES><REFERENCE-BASE><SHORT-LABEL>b</SHORT-LABEL>{to}</REFERENCE-BASE></REFERENCE-BASES>"
            )
        };
        let inner = |n: u32, what: &str| {
            let sub = own("Sub", what, &format!("<ELEMENTS>{}</ELEMENTS>", signal("Deep", 9, "")));
            format!("<ELEMENTS>{}</ELEMENTS><AR-PACKAGES>{sub}</AR-PACKAGES>", elements(n))
        };
        let left = [("a.arxml", file(&(own("Old", "X", &inner(3, "Y")) + &own("User", "U", &bases("/Old/Sub")))))];
        let right = |what: &str| {
            let new = own("New", "X", &inner(3, what));
            let shared =
                format!("<AR-PACKAGE><SHORT-NAME>Shared</SHORT-NAME><AR-PACKAGES>{new}</AR-PACKAGES></AR-PACKAGE>");
            [("a.arxml", file(&(shared + &own("User", "U", &bases("/Shared/New/Sub")))))]
        };
        let p = project(&left, &right("Y"));
        let moved = PackageMove { from: "/Old".into(), to: "/Shared/New".into(), elements: 4, whole: true };
        assert_eq!(p.package_moves, [moved]);
        let by = |p: &Project, status| {
            p.elements.iter().filter(|e| e.status == status).map(|e| e.path().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(by(&p, Status::References), ["/User"]);
        assert_eq!(p.elements.iter().filter(|e| e.package_move == Some(0)).count(), 4);
        // The packages go with them, with what they say of their own.
        assert!(by(&p, Status::Moved).contains(&"/Shared/New".to_owned()), "{:?}", shown(&p));
        assert_eq!((p.summary.left_only, p.summary.right_only, p.summary.changed), (0, 0, 0));
        let p = project(&left, &right("Z"));
        assert_eq!(by(&p, Status::Changed), ["/Shared/New/Sub"]);
        assert_eq!(
            p.elements.iter().find(|e| e.status == Status::Changed).unwrap().brief.as_deref(),
            Some("CATEGORY Y → Z")
        );
        // Of a package that is still there, some elements moved, not the package.
        let side = |old: u32, new: u32| {
            let all: Vec<String> = (0..8).map(|i| signal(&format!("S{i}"), i, "")).collect();
            let (old, new) = (all[..old as usize].concat(), all[8 - new as usize..].concat());
            [("a.arxml", file(&(package("Old", &old) + &package("New", &new) + &package("User", &bases("/Old")))))]
        };
        let p = project(&side(8, 0), &side(4, 4));
        assert_eq!((p.package_moves.len(), p.package_moves[0].whole, p.package_moves[0].elements), (1, false, 4));
    }
    #[test]
    fn an_element_with_another_name_is_found_again() {
        let refer = |to: &str| signal("User", 1, &format!("<X-REF DEST=\"I-SIGNAL\">/P/{to}</X-REF>"));
        let side = |name: &str, length, more: &str| {
            let all = rich(name, length, more) + &rich("Other", 3, "<E>1</E><F>2</F>") + &refer(name);
            let system = rich(&format!("{name}_Sys"), 1, "")
                .replace("I-SIGNAL>", "SYSTEM-SIGNAL>")
                .replace("_Sys_Sys", "_Sys/Part");
            [("a.arxml", file(&(package("P", &all) + &package("S", &system))))]
        };
        let p = project(&side("Speed", 8, ""), &side("VehicleSpeed", 8, ""));
        assert_eq!(
            shown(&p),
            [
                (Status::References, "/P/User"),
                (Status::Renamed, "/P/VehicleSpeed"),
                (Status::Renamed, "/S/VehicleSpeed_Sys"),
            ]
        );
        let e = &p.elements[1];
        assert!(e.renamed && !e.moved_package && !p.same_model() && e.paths[0].as_deref() == Some("/P/Speed"));
        // With another change besides, it is a changed element, which says only that.
        let p = project(&side("Speed", 8, ""), &side("VehicleSpeed", 9, ""));
        let e = p.elements.iter().find(|e| e.status == Status::Changed).unwrap();
        assert!(e.renamed, "{:?}", shown(&p));
        assert_eq!(e.brief.as_deref(), Some("LENGTH 8 → 9"));

        // By UUID, whatever else is different, and also when UUIDs are ignored.
        let id = |name: &str, length, uuid: &str| {
            [(
                "a.arxml",
                file(&package(
                    "P",
                    &signal(name, length, "").replace("<I-SIGNAL>", &format!("<I-SIGNAL UUID=\"{uuid}\">")),
                )),
            )]
        };
        let mut opts = CompareOptions::default();
        for ignored in [false, true] {
            opts.arxml.uuids = ignored;
            let p = compare_with(&id("A", 1, "u"), &id("B", 2, "u"), &opts);
            assert_eq!((shown(&p), p.elements[0].renamed), (vec![(Status::Changed, "/P/B")], true));
            let p = compare_with(&id("A", 1, "u"), &id("B", 1, "u"), &opts);
            assert_eq!(shown(&p), [(Status::Renamed, "/P/B")]);
        }
        // Too little content to know it by, or too much alike, is no renaming.
        assert_eq!(project(&id("A", 1, "u"), &id("B", 1, "v")).summary.left_only, 1);
        let two = |a: &str, b: &str| [("a.arxml", file(&package("P", &(rich(a, 1, "") + &rich(b, 1, "")))))];
        let p = project(&two("Abcd", "Bcde"), &two("Cdef", "Defg"));
        assert_eq!((p.summary.left_only, p.summary.right_only, p.summary.renamed), (2, 2, 0));
    }
    #[test]
    fn variants_of_an_element_do_not_contradict_each_other() {
        let point = |label: &str, value: &str| {
            let label = if label.is_empty() { String::new() } else { format!("<SHORT-LABEL>{label}</SHORT-LABEL>") };
            format!(
                "<VARIATION-POINT>{label}<SW-SYSCOND BINDING-TIME=\"PRE-COMPILE-TIME\">{value}</SW-SYSCOND></VARIATION-POINT>"
            )
        };
        for (one, other) in [("Left", "Right"), ("", "")] {
            let side = |a, b| {
                let all = signal("A", a, &point(one, "Driver == 1")) + &signal("A", b, &point(other, "Driver == 2"));
                [("a.arxml", file(&package("P", &all)))]
            };
            let p = project(&side(1, 2), &side(1, 3));
            assert!(p.conflicts.is_empty());
            assert_eq!((shown(&p), p.summary.same), (vec![(Status::Changed, "/P/A")], 1));
            assert_eq!(p.elements[0].variant.as_deref(), Some(if other.is_empty() { "Driver == 2" } else { other }));
            assert_eq!(p.elements[0].brief.as_deref(), Some("LENGTH 2 → 3"));
        }
        // A side with one of two variants has that one, and lacks the other.
        let both = signal("A", 1, &point("L", "1")) + &signal("A", 2, &point("R", "2"));
        let p = project(
            &[("a.arxml", file(&package("P", &both)))],
            &[("a.arxml", file(&package("P", &signal("A", 1, &point("L", "1")))))],
        );
        assert_eq!((shown(&p), p.summary.same), (vec![(Status::LeftOnly, "/P/A")], 1));
        // Alone, an element with another condition is a changed element.
        let alone = |condition: &str| [("a.arxml", file(&package("P", &signal("A", 1, &point("", condition)))))];
        let p = project(&alone("1"), &alone("2"));
        assert_eq!((shown(&p), &p.elements[0].variant), (vec![(Status::Changed, "/P/A")], &None));
        // The same variant twice, with other content, is still a contradiction.
        let twice = signal("A", 1, &point("L", "1")) + &signal("A", 2, &point("L", "1"));
        let p = project(&[("a.arxml", file(&package("P", &twice)))], &alone("1"));
        assert_eq!((p.conflicts.len(), p.conflicts[0].files.as_slice()), (1, &[0][..]));
    }
    #[test]
    fn differences_are_told_in_a_few_words() {
        let id = |uuid: &str| format!("<X UUID=\"{uuid}\"><V>1</V></X>");
        let reference = |to: &str| format!("<X-REF DEST=\"X\">{to}</X-REF>");
        let parameter = |name: &str, value: &str| {
            let definition = format!("<DEFINITION-REF DEST=\"D\">/AUTOSAR/Com/{name}</DEFINITION-REF>");
            format!("<ECUC-NUMERICAL-PARAM-VALUE>{definition}<VALUE>{value}</VALUE></ECUC-NUMERICAL-PARAM-VALUE>")
        };
        let list =
            |items: &[&str]| format!("<X-REFS>{}</X-REFS>", items.iter().map(|i| reference(i)).collect::<String>());
        let container = |name: &str, inner: &str| format!("<CS><C><SHORT-NAME>{name}</SHORT-NAME>{inner}</C></CS>");
        for (left, right, expected) in [
            ("<INIT>1</INIT>".into(), String::new(), "removed INIT 1"),
            (String::new(), "<INIT/>".into(), "added INIT"),
            ("<INIT>1</INIT>".into(), "<INIT/>".into(), "INIT 1 → (empty)"),
            (reference("/A/B"), reference("/A/C"), "X-REF B → C"),
            (reference("/A/B"), reference("/D/B"), "X-REF /A/B → /D/B"),
            (reference("/A/B"), reference("/A/B").replace("\"X\"", "\"Y\""), "X-REF DEST X → Y"),
            (list(&["/a", "/b", "/c"]), list(&["/a", "/n", "/b", "/c"]), "added X-REF /n"),
            (list(&["/a", "/b"]), list(&["/b", "/a"]), "order of X-REFS"),
            (container("One", "<V>1</V>"), container("One", "<V>2</V>"), "One/V 1 → 2"),
            (container("One", "<V>1</V>"), container("Two", "<V>1</V>"), "removed C One, added C Two"),
            (
                container("Sig", &(parameter("Size", "8") + &parameter("Pos", "0"))),
                container("Sig", &(parameter("Size", "16") + &parameter("Pos", "0"))),
                "Sig/Size 8 → 16",
            ),
            (id("1") + "<V>1</V>", id("2") + "<V>2</V>", "V 1 → 2"),
            (id("1"), id("2"), "only UUIDs, timestamps or checksums"),
            (
                "<A>1</A><B>1</B><C>1</C><E>1</E>".into(),
                "<A>2</A><B>2</B><C>2</C><E>2</E>".into(),
                "A 1 → 2, B 1 → 2, C 1 → 2, 1 more",
            ),
        ] {
            let side = |more: &str| [("a.arxml", file(&package("P", &signal("A", 1, more))))];
            let p = project(&side(&left), &side(&right));
            assert_eq!(p.elements[0].brief.as_deref(), Some(expected));
            // Whatever differs shows in the outline as well.
            assert_ne!(p.elements[0].text(0), p.elements[0].text(1), "{expected}");
        }
    }
    #[test]
    fn an_outline_shows_values_that_look_alike_apart() {
        let side = |more: &str| [("a.arxml", file(&package("P", &signal("A", 1, more))))];
        for (left, right) in [
            ("<V/>", "<V>\n</V>"),
            ("<V>a</V>", "<V> a</V>"),
            ("<V>a</V>", "<V>\"a\"</V>"),
            ("<V>a b</V>", "<V>a\nb</V>"),
            ("<V/>", ""),
            ("<V X=\"1\">a</V>", "<V X=\"1]: a\"/>"),
            ("<V>&lt;!-- c --></V>", "<V><!-- c --></V>"),
            ("<V><W>1</W></V>", "<V>W: 1</V>"),
        ] {
            let p = project(&side(left), &side(right));
            assert_eq!(p.summary.changed, 1);
            assert_ne!(p.elements[0].text(0), p.elements[0].text(1), "{left} {right}");
        }
    }
    #[test]
    fn reports_hold_every_difference_and_run_nothing() {
        use report::{Format, write};
        let p = project(
            &[(
                "a.arxml",
                file(&(package("P", &signal("A", 1, "")) + &package("Q", &(rich("X", 1, "") + &rich("Y", 2, ""))))),
            )],
            &[
                (
                    "a.arxml",
                    file(
                        &(package("P", &signal("A", 2, "<V>&lt;script>,\"</V>"))
                            + &package("R", &(rich("X", 1, "") + &rich("Y", 2, "")))),
                    ),
                ),
                ("=1+1.arxml", file(&package("P", &signal("New", 1, "")))),
                ("bad.arxml", "<AUTOSAR>".into()),
            ],
        );
        let csv = write(&p, ["l", "r"], "", Format::Csv);
        assert!(csv.starts_with("\u{feff}Status,") && csv.lines().count() == 1 + p.elements.len() + 1, "{csv}");
        assert!(
            csv.contains("Changed,/P/A,I-SIGNAL,,\"LENGTH 1 → 2, added V <script>,\"\"\",,a.arxml,a.arxml\r\n"),
            "{csv}"
        );
        assert!(csv.contains(",'=1+1.arxml\r\n") && csv.contains("Moved,/R/X,I-SIGNAL,,,/Q/X,"), "{csv}");
        let html = write(&p, ["l<b>", "r"], "comments", Format::Html);
        for part in [
            "l&lt;b&gt;",
            "Ignored: comments.",
            "&lt;script&gt;",
            "<code>/Q</code> → <code>/R</code>, 2 elements",
            "bad.arxml",
        ] {
            assert!(html.contains(part), "{part}\n{html}");
        }
        assert!(!html.contains("<script") && !html.contains("<b>\""));
        assert_eq!(
            [Format::of("a/b.CSV"), Format::of("x.htm"), Format::of("x.txt"), Format::of("csv")],
            [Some(Format::Csv), Some(Format::Html), None, None]
        );
    }
    #[test]
    fn unreadable_files_are_reported_and_the_rest_is_compared() {
        let good = file(&package("P", &signal("A", 1, "")));
        let p = project(
            &[
                ("a.arxml", good.clone()),
                ("bad.arxml", "<AUTOSAR><X></AUTOSAR>".into()),
                ("empty.ARXML", String::new()),
            ],
            &[("a.arxml", good), ("notes.txt", "x".into())],
        );
        assert!(p.elements.is_empty());
        assert_eq!(
            p.problems.iter().map(|p| (p.side, p.path.as_str())).collect::<Vec<_>>(),
            [(0, "bad.arxml"), (0, "empty.ARXML")]
        );
        assert_eq!(p.files[1], ["a.arxml"]);
        // What could not be read may differ, also when that is all there is.
        assert!(!p.same_model());
        let bad = || [("bad.arxml", "<AUTOSAR>".into())];
        assert!(!project(&bad(), &bad()).same_model());
    }
    #[test]
    fn patterns_choose_the_files() {
        let one = |n: &str| file(&package("P", &signal(n, 1, "")));
        let files = [("a.arxml", one("A")), ("gen/b.arxml", one("B")), ("c.arxml", one("C"))];
        let with = |set: fn(&mut CompareOptions)| {
            let mut opts = CompareOptions::default();
            set(&mut opts);
            compare_with(&files, &[], &opts).files[0].clone()
        };
        assert_eq!(with(|_| {}), ["a.arxml", "c.arxml", "gen/b.arxml"]);
        assert_eq!(with(|o| o.excludes = vec!["gen".into()]), ["a.arxml", "c.arxml"]);
        assert_eq!(with(|o| o.includes = vec!["gen/**".into(), "c.*".into()]), ["c.arxml", "gen/b.arxml"]);
    }
    #[test]
    fn deep_structures_stay_within_the_stack() {
        let deep = |v: &str| {
            let nest: String = (0..110).map(|i| format!("<C><SHORT-NAME>N{i}</SHORT-NAME>")).collect();
            file(&package("P", &format!("{nest}<V>{v}</V>{}", "</C>".repeat(110))))
        };
        let p = project(&[("a.arxml", deep("1"))], &[("a.arxml", deep("2")), ("b.arxml", deep("2"))]);
        assert_eq!(shown(&p), [(Status::Changed, "/P/N0")]);
        assert!(p.elements[0].text(1).unwrap().contains("V: 2\n"));
    }
    #[test]
    fn any_spread_over_files_is_the_same_model_and_any_change_is_found() {
        let mut state = 7u64;
        let mut random = move |n: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as usize % n
        };
        for round in 0..30 {
            let elements: Vec<(usize, String)> = (0..20)
                .map(|i| {
                    let refs = format!("<S-REF DEST=\"S\">/P{}/E{}</S-REF>", random(4), random(20));
                    (random(4), signal(&format!("E{i}"), random(3) as u32, &refs))
                })
                .collect();
            let mut spread = |elements: &[(usize, String)]| {
                let mut files = vec![String::new(); 1 + random(4)];
                let mut order: Vec<_> = elements.iter().collect();
                while !order.is_empty() {
                    let (p, e) = order.swap_remove(random(order.len()));
                    let at = random(files.len());
                    files[at] += &package(&format!("P{p}"), e);
                    // Now and then a second file repeats it.
                    if random(5) == 0 {
                        let at = random(files.len());
                        files[at] += &package(&format!("P{p}"), e);
                    }
                }
                files
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (["a.arxml", "b.arxml", "c.arxml", "d.arxml"][i], file(f)))
                    .collect::<Vec<_>>()
            };
            let p = project(&spread(&elements), &spread(&elements));
            assert!(p.same_model() && p.conflicts.is_empty(), "round {round}: {:?}", shown(&p));
            assert_eq!(p.summary.same + p.summary.moved, 20);
            let mut other = elements.clone();
            other[round % 20].1 = other[round % 20].1.replace("<LENGTH>", "<LENGTH>9");
            let p = project(&spread(&elements), &spread(&other));
            let changed: Vec<_> = p.elements.iter().filter(|e| e.status != Status::Moved).map(Element::path).collect();
            assert_eq!(changed, [format!("/P{}/E{}", other[round % 20].0, round % 20)], "round {round}");
        }
    }
    #[test]
    fn a_cancelled_compare_ends() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &[("a.arxml", file(""))]);
        let spec = SourceSpec::parse(dir.path().to_str().unwrap());
        let (l, r) = open_pair(&spec, &spec, SourceOptions::default(), false).unwrap();
        let control = Control::default();
        control.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(compare(&l, &r, &CompareOptions::default(), false, &control), Err(Error::Cancelled)));
    }
}
