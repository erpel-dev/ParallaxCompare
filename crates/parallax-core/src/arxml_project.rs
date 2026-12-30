//! Compares two AUTOSAR projects, each a tree with any number of ARXML files, as the
//! two models those files describe together.
//!
//! AUTOSAR spreads one model over files at will: a package, and even one element, can
//! be split over several of them, and tools move elements between files on export. So
//! the files of each side are taken apart into elements by AUTOSAR path, the parts of
//! split elements are put together, and the elements are matched by path and type,
//! whatever file they are in. An element in another package is found by its type, its
//! name and what it holds, and references that follow it there are not changes of
//! their own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::Ordering;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::compare::{CompareOptions, Control, Filter};
use crate::convert::ArxmlIgnore;
use crate::convert::arxml::{self, PACKAGE, Parts};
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
    /// Only references differ, and they follow elements that moved to another package.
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
    #[serde(skip)]
    json: [Option<String>; 2],
}

impl Element {
    /// The path to show it at: where it is now.
    pub fn path(&self) -> &str {
        self.paths[1].as_deref().or(self.paths[0].as_deref()).unwrap_or_default()
    }

    /// Its structure on one side, as in the AUTOSAR structure view of a file. Not kept
    /// for an element that is the same on both sides.
    pub fn text(&self, side: usize) -> Option<String> {
        serde_json::to_string_pretty(&self.structure(side)?).ok().map(|s| s + "\n")
    }

    /// The same as a value.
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

/// An element that several files of one side define in ways that contradict each other.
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
    pub references: u64,
    pub left_only: u64,
    pub right_only: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// The ARXML files read on each side, relative to its root.
    pub files: [Vec<String>; 2],
    /// Files that go by another name on the right, as places in `files`.
    pub renamed: Vec<(u32, u32)>,
    pub summary: Summary,
    /// By path.
    pub elements: Vec<Element>,
    pub problems: Vec<Problem>,
    pub conflicts: Vec<Conflict>,
}

impl Project {
    /// Whether both sides describe the same model. The files it is spread over are not
    /// part of the model; the package an element is in is, as it is in its path.
    pub fn same_model(&self) -> bool {
        self.elements.iter().all(|e| match e.status {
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
        let model = merge_files(files, parts);
        conflicts.extend(model.elements.iter().filter(|(_, d)| d.conflict).map(|((path, tag), d)| Conflict {
            side,
            path: path.clone(),
            tag: tag.clone(),
            files: d.files.clone(),
        }));
        models.push(model);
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

/// AUTOSAR path and XML element: two elements of one path but other types are two.
type Key = (String, String);

#[derive(Default)]
struct Definition {
    json: String,
    files: Vec<u32>,
    holds: bool,
    extra: bool,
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

struct Model {
    files: Vec<String>,
    headers: BTreeSet<String>,
    elements: BTreeMap<Key, Definition>,
}

fn merge_files(files: Vec<String>, parts: Vec<Parts>) -> Model {
    let mut headers = BTreeSet::new();
    let mut pieces: BTreeMap<Key, (Vec<String>, Definition)> = BTreeMap::new();
    for (file, parts) in parts.into_iter().enumerate() {
        headers.insert(parts.header);
        for f in parts.fragments {
            let (jsons, definition) = pieces.entry((f.path, f.tag)).or_default();
            jsons.push(f.json);
            definition.holds |= f.holds;
            definition.extra |= f.extra;
            if definition.files.last() != Some(&(file as u32)) {
                definition.files.push(file as u32);
            }
        }
    }
    let elements = pieces
        .into_par_iter()
        .map(|(key, (jsons, mut definition))| {
            (definition.json, definition.conflict) = merge_pieces(&key.1, jsons);
            (key, definition)
        })
        .collect();
    Model { files, headers, elements }
}

/// Puts the parts of one element together, and whether they contradict each other.
fn merge_pieces(tag: &str, mut jsons: Vec<String>) -> (String, bool) {
    // By content, so that the result does not depend on the names of the files.
    jsons.sort();
    jsons.dedup();
    if jsons.len() == 1 {
        return (jsons.pop().expect("one part"), false);
    }
    let mut merged: Vec<Value> = Vec::new();
    for json in &jsons {
        let Some(value) = parse(json) else { return (jsons.concat(), true) };
        match merged.iter_mut().find_map(|m| merge(tag, m, &value).map(|new| (m, new))) {
            Some((slot, new)) => *slot = new,
            None => merged.push(value),
        }
    }
    if merged.len() == 1 {
        return (merged.pop().expect("one part").to_string(), false);
    }
    let all = Map::from_iter([("@definitions".to_owned(), Value::Array(merged))]);
    (Value::Object(all).to_string(), true)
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
    // An element whose content is in another file: nothing in it, or only a line break.
    let empty = |v: &Value| v.as_str().is_some_and(|s| s.is_empty() || s.contains('\n') && s.trim().is_empty());
    if empty(a) || empty(b) {
        return Some(if empty(a) { b } else { a }.clone());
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

fn match_models(left: Model, right: Model, all: bool) -> Project {
    let mut summary = Summary { elements: [count(&left), count(&right)], ..Default::default() };
    let mut pairs: Vec<(Slot, Slot)> = Vec::new();
    let mut only_left = Vec::new();
    let mut theirs = right.elements;
    for (key, definition) in left.elements {
        match theirs.remove_entry(&key) {
            Some(other) => pairs.push((Some((key, definition)), Some(other))),
            None if definition.listed() => only_left.push(Some((key, definition))),
            None => {}
        }
    }
    let mut only_right: Vec<_> = theirs.into_iter().filter(|(_, d)| d.listed()).map(Some).collect();
    for (l, r) in find_moves(&only_left, &only_right) {
        pairs.push((only_left[l].take(), only_right[r].take()));
    }
    let moves: HashMap<String, String> = pairs
        .iter()
        .filter_map(|(l, r)| {
            let ((l, _), (r, _)) = (l.as_ref()?, r.as_ref()?);
            (l.0 != r.0 && l.1 != PACKAGE).then(|| (l.0.clone(), r.0.clone()))
        })
        .collect();
    let renamed = renamed_files(&left.files, &right.files, &pairs);
    let now: HashMap<u32, u32> = renamed.iter().copied().collect();
    // Where each left file is on the right, by name or as the renamed file.
    let places: HashMap<&str, u32> = right.files.iter().enumerate().map(|(i, f)| (f.as_str(), i as u32)).collect();
    let on_right: Vec<Option<u32>> = left
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| now.get(&(i as u32)).copied().or_else(|| places.get(f.as_str()).copied()))
        .collect();
    pairs.extend(only_left.into_iter().flatten().map(|l| (Some(l), None)));
    pairs.extend(only_right.into_iter().flatten().map(|r| (None, Some(r))));

    let mut elements: Vec<Element> = pairs
        .into_par_iter()
        .map(|(l, r)| {
            let mut e = Element {
                status: Status::Same,
                tag: String::new(),
                paths: [None, None],
                files: [Vec::new(), Vec::new()],
                moved_file: false,
                moved_package: false,
                json: [None, None],
            };
            match (&l, &r) {
                (Some((lk, ld)), Some((rk, rd))) => {
                    e.moved_package = lk.0 != rk.0;
                    // Which files a package is spread over goes with its elements.
                    e.moved_file = lk.1 != PACKAGE && {
                        let was: BTreeSet<_> = ld.files.iter().map(|&f| on_right[f as usize]).collect();
                        was != rd.files.iter().map(|&f| Some(f)).collect()
                    };
                    let moved = e.moved_file || e.moved_package;
                    e.status = if ld.json != rd.json && !follows(&ld.json, &rd.json, &moves) {
                        Status::Changed
                    } else if moved {
                        Status::Moved
                    } else if ld.json != rd.json {
                        Status::References
                    } else {
                        Status::Same
                    };
                }
                (Some(_), None) => e.status = Status::LeftOnly,
                _ => e.status = Status::RightOnly,
            }
            for (side, found) in [l, r].into_iter().enumerate() {
                if let Some(((path, tag), definition)) = found {
                    e.paths[side] = Some(path);
                    e.files[side] = definition.files;
                    e.json[side] = (e.status != Status::Same).then_some(definition.json);
                    e.tag = tag;
                }
            }
            e
        })
        .collect();
    if left.headers != right.headers {
        elements.push(headers(&left.headers, &right.headers, [left.files.len(), right.files.len()]));
    }
    for e in &elements {
        // Packages without a word of their own are not elements to count.
        if e.tag == PACKAGE && e.status == Status::Same {
            continue;
        }
        *match e.status {
            Status::Same => &mut summary.same,
            Status::Changed => &mut summary.changed,
            Status::Moved => &mut summary.moved,
            Status::References => &mut summary.references,
            Status::LeftOnly => &mut summary.left_only,
            Status::RightOnly => &mut summary.right_only,
        } += 1;
    }
    elements.retain(|e| e.status != Status::Same || (all && e.tag != PACKAGE));
    elements.sort_by(|a, b| (a.path(), &a.tag, &a.paths[0]).cmp(&(b.path(), &b.tag, &b.paths[0])));
    Project {
        files: [left.files, right.files],
        renamed,
        summary,
        elements,
        problems: Vec::new(),
        conflicts: Vec::new(),
    }
}

fn count(model: &Model) -> u64 {
    model.elements.keys().filter(|(_, tag)| tag != PACKAGE).count() as u64
}

/// What the files say outside their packages, compared as a set: how often a schema
/// or a comment is repeated depends only on the number of files.
fn headers(left: &BTreeSet<String>, right: &BTreeSet<String>, files: [usize; 2]) -> Element {
    let list = |headers: &BTreeSet<String>| {
        (!headers.is_empty()).then(|| Value::Array(headers.iter().filter_map(|h| parse(h)).collect()).to_string())
    };
    let json = [list(left), list(right)];
    let present = |side: usize| json[side].is_some();
    Element {
        status: match (present(0), present(1)) {
            (true, true) => Status::Changed,
            (true, false) => Status::LeftOnly,
            _ => Status::RightOnly,
        },
        tag: "AUTOSAR".into(),
        paths: [present(0).then(String::new), present(1).then(String::new)],
        files: files.map(|n| (0..n as u32).collect()),
        moved_file: false,
        moved_package: false,
        json,
    }
}

/// Files whose elements all went to one new file, which got them from nowhere else:
/// the same file by another name, such as `System_v1.arxml` and `System_v2.arxml`.
fn renamed_files(left: &[String], right: &[String], pairs: &[(Slot, Slot)]) -> Vec<(u32, u32)> {
    let [was, is]: [HashSet<&String>; 2] = [left.iter().collect(), right.iter().collect()];
    let mut shared: HashMap<(u32, u32), u64> = HashMap::new();
    let (mut from, mut to) = (HashMap::<u32, u64>::new(), HashMap::<u32, u64>::new());
    for (l, r) in pairs {
        let (Some((key, l)), Some((_, r))) = (l, r) else { continue };
        if key.1 == PACKAGE {
            continue;
        }
        for &f in &l.files {
            *from.entry(f).or_default() += 1;
        }
        for &f in &r.files {
            *to.entry(f).or_default() += 1;
        }
        for (&a, &b) in l.files.iter().flat_map(|a| r.files.iter().map(move |b| (a, b))) {
            *shared.entry((a, b)).or_default() += 1;
        }
    }
    let mut out: Vec<_> = shared
        .into_iter()
        .filter(|&((a, b), n)| {
            // More than half of either file: at most one other file can be that.
            !is.contains(&left[a as usize]) && !was.contains(&right[b as usize]) && 2 * n > from[&a] && 2 * n > to[&b]
        })
        .map(|(pair, _)| pair)
        .collect();
    out.sort_unstable();
    out
}

/// Pairs of elements that are in another package on the right: of one type and name,
/// with at least half of their content in common, and no doubt about which is which.
fn find_moves(left: &[Slot], right: &[Slot]) -> Vec<(usize, usize)> {
    type Group = (Vec<usize>, Vec<usize>);
    let mut groups: BTreeMap<(&str, &str), Group> = BTreeMap::new();
    for (i, slot) in left.iter().enumerate() {
        let ((path, tag), _) = slot.as_ref().expect("not matched yet");
        groups.entry((tag, name(path))).or_default().0.push(i);
    }
    for (i, slot) in right.iter().enumerate() {
        let ((path, tag), _) = slot.as_ref().expect("not matched yet");
        if let Some(group) = groups.get_mut(&(tag.as_str(), name(path))) {
            group.1.push(i);
        }
    }
    groups.retain(|_, (l, r)| !r.is_empty() && l.len().saturating_mul(r.len()) <= 1_000_000);
    let prints = |slots: &[Slot], side: fn(&Group) -> &Vec<usize>| -> HashMap<usize, Vec<u64>> {
        let wanted: Vec<usize> = groups.values().flat_map(|g| side(g).iter().copied()).collect();
        wanted.into_par_iter().map(|i| (i, fingerprint(&slots[i].as_ref().expect("not matched yet").1.json))).collect()
    };
    let (lp, rp) = (prints(left, |g| &g.0), prints(right, |g| &g.1));
    let package_of = |slot: &Slot| package(&slot.as_ref().expect("not matched yet").0.0).to_owned();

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

/// What an element says, detail by detail and without order, UUIDs and the packages
/// that references name, so that it is known again in another package.
fn fingerprint(json: &str) -> Vec<u64> {
    fn hash(key: &str, text: &str) -> u64 {
        let mut h = DefaultHasher::new();
        (key, if text.starts_with('/') { name(text) } else { text }).hash(&mut h);
        h.finish()
    }
    fn add(value: &Value, key: &str, out: &mut Vec<u64>) {
        match value {
            Value::String(text) => out.push(hash(key, text)),
            Value::Array(items) => items.iter().for_each(|v| add(v, key, out)),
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
                        "@text" | "@content" | "@named" | "@references" => add(v, key, out),
                        _ if k.starts_with('→') => add(v, key, out),
                        _ => add(v, k, out),
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    match parse(json) {
        Some(value) => add(&value, "", &mut out),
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

/// Whether the left element becomes the right one when its references follow `moves`.
fn follows(left: &str, right: &str, moves: &HashMap<String, String>) -> bool {
    if moves.is_empty() {
        return false;
    }
    let (Some(mut l), Some(r)) = (parse(left), parse(right)) else { return false };
    follow(&mut l, false, moves);
    l == r
}

fn follow(value: &mut Value, reference: bool, moves: &HashMap<String, String>) {
    match value {
        Value::String(path) if reference => {
            if let Some(new) = followed(path, moves) {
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
                                .map(|t| followed(t, moves).unwrap_or_else(|| t.to_owned()))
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
        assert!(p.elements[0].text(0).unwrap().contains("\"LENGTH\": \"1\""));
        assert!(p.elements[0].text(1).unwrap().contains("\"LENGTH\": \"2\""));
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
    }
    #[test]
    fn contradicting_definitions_are_kept_apart_and_reported() {
        let one = |n: u32| file(&package("P", &signal("A", n, "")));
        let left = [("a.arxml", one(1)), ("b.arxml", one(2))];
        let p = project(&left, &[("a.arxml", one(1)), ("b.arxml", one(3))]);
        assert_eq!(shown(&p), [(Status::Changed, "/P/A")]);
        assert_eq!(p.conflicts.len(), 2);
        assert_eq!((p.conflicts[0].side, p.conflicts[0].files.as_slice()), (0, &[0, 1][..]));
        let text = p.elements[0].text(0).unwrap();
        assert!(text.contains("@definitions") && text.contains("\"1\"") && text.contains("\"2\""));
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
        assert!(p.elements[0].text(1).unwrap().contains("\"V\": \"2\""));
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
