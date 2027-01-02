//! Folder compare engine.
//!
//! Both trees are walked in parallel. Files are compared with the cheapest test
//! that gives a definite answer:
//!
//! 1. Git tree ids: an identical subtree is marked identical without being walked.
//! 2. Git blob ids / archive CRC32 values: equal ids mean equal content.
//! 3. Size (and in quick mode, modification time).
//! 4. Git blob id of a local file, so a worktree file is checked against a
//!    revision without decompressing the Git object.
//! 5. Byte comparison of the contents, optionally ignoring line-ending differences.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use rayon::prelude::*;
use regex::{RegexSet, RegexSetBuilder};
use serde::{Deserialize, Serialize};

use crate::convert;
use crate::source::Source;
use crate::text::is_binary;
use crate::vfs::{Data, Entry, EntryKind, QuickId, join};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum CompareMode {
    /// Size and modification time only; falls back to content where there are no times (Git).
    Quick,
    /// Contents, using stored hashes and CRCs where possible.
    #[default]
    Content,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompareOptions {
    pub mode: CompareMode,
    /// Text files that differ only in CRLF vs. LF count as the same.
    pub ignore_line_endings: bool,
    /// Glob patterns matched against names and relative paths, e.g. `.git`, `*.o`, `build/**`.
    pub excludes: Vec<String>,
    /// When not empty, only files matching one of these globs are compared and
    /// shown, and folders without such files are left out. A pattern matches the
    /// file name (`*.java`), or the relative path when it has a `/` (`src/**/*.rs`);
    /// a matching folder or archive takes everything in it. Case does not matter.
    pub includes: Vec<String>,
    /// Documents (PDF, Office, OpenDocument) with equal text and images with equal
    /// pixels count as similar even when their bytes differ.
    pub compare_contents: bool,
    /// Archive entries with equal CRC32 and size are decompressed and compared byte
    /// for byte. Off, an equal CRC32 counts as equal content: different data shares
    /// a CRC32 only by a one-in-four-billion chance or by design, and verifying
    /// decompresses every equal entry (a large solid 7z takes seconds instead of a
    /// tenth of one). Verifying also checks each zip and 7z entry it reads, and every
    /// entry on one side only, against the CRC32 its archive stores, so a damaged
    /// entry is an error even when the other side is damaged the same way.
    pub verify_checksums: bool,
    /// Archives (also nested ones) are opened and compared entry by entry. Off,
    /// an archive is compared as a file (by size, stored CRC32 or bytes) and left
    /// unexpanded, to be compared with [`compare_path`] when it is opened. An
    /// archive at the root, or next to a folder, is always opened.
    pub open_archives: bool,
    /// For backups: files with equal content but other permission bits or another
    /// modification time are different. Times count when they differ by more than
    /// 2 seconds (zip stores them in 2-second steps, and without a time zone: they
    /// are read as UTC). Git knows only whether a file is executable, so against a
    /// Git revision only that counts. Ownership, ACLs and extended attributes are
    /// not compared.
    pub compare_metadata: bool,
    /// Details of ARXML files that do not count: files that differ only in them are similar.
    pub arxml: convert::ArxmlIgnore,
}

impl Default for CompareOptions {
    fn default() -> Self {
        CompareOptions {
            mode: CompareMode::Content,
            ignore_line_endings: true,
            excludes: vec![".git".into(), ".svn".into(), ".hg".into()],
            includes: Vec::new(),
            compare_contents: true,
            verify_checksums: false,
            open_archives: true,
            compare_metadata: false,
            arxml: convert::ArxmlIgnore::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Same,
    /// The bytes differ but the content is equal under the active rules
    /// (line endings, document text, image pixels).
    Similar,
    Different,
    LeftOnly,
    RightOnly,
    Error,
}

/// One side of a compared entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Side {
    pub kind: EntryKind,
    pub size: u64,
    pub mtime: Option<i64>,
    /// Ignored by Git on this side (see [`Entry::ignored`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
}

impl From<&Entry> for Side {
    fn from(e: &Entry) -> Self {
        Side { kind: e.kind, size: e.size, mtime: e.mtime, ignored: e.ignored }
    }
}

/// A compared entry and, for a folder, the entries below it.
///
/// A large comparison holds millions of these, so the layout is compact: 72
/// bytes, with short names stored inline and no allocation for a file without
/// a message. Read it through the accessors.
#[derive(Debug, Clone)]
pub struct Node {
    name: smol_str::SmolStr,
    sizes: [u64; 2],
    /// [`NO_MTIME`] where the side has none.
    mtimes: [i64; 2],
    /// Per side: present, kind, ignored; and whether the node is unexpanded.
    bits: u16,
    pub status: Status,
    /// What only folders and a few files have: children and a message.
    extra: Option<Box<Extra>>,
}

#[derive(Debug, Clone, Default)]
struct Extra {
    children: Vec<Node>,
    message: Option<Box<str>>,
}

const NO_MTIME: i64 = i64::MIN;
const PRESENT: u16 = 1;
const KIND_SHIFT: u16 = 1;
const KIND_MASK: u16 = 0b111;
const IGNORED: u16 = 1 << 4;
/// Bits per side; the right side's follow the left's.
const SIDE_BITS: u16 = 5;
const UNEXPANDED: u16 = 1 << 10;

const KINDS: [EntryKind; 5] =
    [EntryKind::File, EntryKind::Dir, EntryKind::Archive, EntryKind::Symlink, EntryKind::Submodule];

impl Node {
    pub fn new(name: &str, left: Option<Side>, right: Option<Side>) -> Self {
        let mut node = Node {
            name: name.into(),
            sizes: [0; 2],
            mtimes: [NO_MTIME; 2],
            bits: 0,
            status: Status::Same,
            extra: None,
        };
        for (i, side) in [left, right].into_iter().enumerate() {
            let Some(side) = side else { continue };
            let kind = KINDS.iter().position(|k| *k == side.kind).unwrap_or(0) as u16;
            let bits = PRESENT | kind << KIND_SHIFT | if side.ignored { IGNORED } else { 0 };
            node.bits |= bits << (SIDE_BITS * i as u16);
            node.sizes[i] = side.size;
            // A real time of i64::MIN does not occur; it would read as none.
            node.mtimes[i] = side.mtime.unwrap_or(NO_MTIME);
        }
        node
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = name.into();
    }

    fn side(&self, i: usize) -> Option<Side> {
        let bits = self.bits >> (SIDE_BITS * i as u16);
        (bits & PRESENT != 0).then(|| Side {
            kind: KINDS[((bits >> KIND_SHIFT) & KIND_MASK) as usize],
            size: self.sizes[i],
            mtime: (self.mtimes[i] != NO_MTIME).then_some(self.mtimes[i]),
            ignored: bits & IGNORED != 0,
        })
    }

    pub fn left(&self) -> Option<Side> {
        self.side(0)
    }

    pub fn right(&self) -> Option<Side> {
        self.side(1)
    }

    /// Whether either side is a folder or an archive.
    pub fn is_container(&self) -> bool {
        [self.left(), self.right()].into_iter().flatten().any(|s| s.kind.is_container())
    }

    pub fn children(&self) -> &[Node] {
        self.extra.as_ref().map_or(&[], |e| &e.children)
    }

    pub fn children_mut(&mut self) -> &mut Vec<Node> {
        &mut self.extra.get_or_insert_default().children
    }

    pub fn set_children(&mut self, mut children: Vec<Node>) {
        if children.is_empty() && self.extra.is_none() {
            return;
        }
        children.shrink_to_fit();
        self.extra.get_or_insert_default().children = children;
    }

    pub fn message(&self) -> Option<&str> {
        self.extra.as_ref()?.message.as_deref()
    }

    pub fn set_message(&mut self, message: Option<&str>) {
        if message.is_none() && self.extra.is_none() {
            return;
        }
        self.extra.get_or_insert_default().message = message.map(Into::into);
    }

    /// An identical subtree or closed archive that was not walked; its children
    /// are compared on demand.
    pub fn unexpanded(&self) -> bool {
        self.bits & UNEXPANDED != 0
    }

    pub fn set_unexpanded(&mut self, on: bool) {
        if on { self.bits |= UNEXPANDED } else { self.bits &= !UNEXPANDED }
    }
}

impl Serialize for Node {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("name", self.name())?;
        map.serialize_entry("left", &self.left())?;
        map.serialize_entry("right", &self.right())?;
        map.serialize_entry("status", &self.status)?;
        if !self.children().is_empty() {
            map.serialize_entry("children", self.children())?;
        }
        if self.unexpanded() {
            map.serialize_entry("unexpanded", &true)?;
        }
        if let Some(message) = self.message() {
            map.serialize_entry("message", message)?;
        }
        map.end()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub files: u64,
    pub same: u64,
    pub similar: u64,
    pub different: u64,
    pub left_only: u64,
    pub right_only: u64,
    pub errors: u64,
    /// Folders found identical by their Git tree id without being walked.
    pub identical_subtrees: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareResult {
    pub root: Node,
    pub summary: Summary,
}

// Globset validates glob syntax, but its byte regexes make `?` count UTF-8 bytes.
// Decode escaped UTF-8 literals and enable Unicode before compiling the regexes.
fn glob_regex(pattern: &str, by_path: bool) -> Result<String> {
    let glob = globset::GlobBuilder::new(pattern)
        .literal_separator(by_path)
        .backslash_escape(true)
        .build()
        .map_err(|e| Error::InvalidSource(format!("file pattern: {e}")))?;
    let raw = glob.regex().replace("(?-u)", "");
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        if chars.peek() != Some(&'x') {
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        let mut bytes = Vec::new();
        loop {
            chars.next(); // x
            let hex: String = chars.by_ref().take(2).collect();
            bytes.push(u8::from_str_radix(&hex, 16).map_err(|e| Error::InvalidSource(e.to_string()))?);
            let mut ahead = chars.clone();
            if ahead.next() == Some('\\') && ahead.next() == Some('x') {
                chars.next(); // backslash of next byte
            } else {
                break;
            }
        }
        let literal = String::from_utf8(bytes).map_err(|e| Error::InvalidSource(format!("file pattern: {e}")))?;
        out.push_str(&regex::escape(&literal));
    }
    Ok(out)
}

fn pattern_set(patterns: Vec<String>, insensitive: bool) -> Result<RegexSet> {
    RegexSetBuilder::new(patterns)
        .case_insensitive(insensitive)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| Error::InvalidSource(format!("file pattern: {e}")))
}

/// A pattern as it is matched: `build/`, as `.gitignore` files write a folder, and
/// `./build`, as shells complete it, name the same entry as `build`.
fn folder_pattern(pattern: &str) -> &str {
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    let trimmed = pattern.trim_end_matches('/');
    // An odd number of backslashes escapes the separator after them.
    let backslashes = trimmed.bytes().rev().take_while(|&b| b == b'\\').count();
    if backslashes % 2 == 1 { pattern } else { trimmed }
}

/// Include patterns: those without `/` match names, the others relative paths.
pub struct Includes {
    names: RegexSet,
    paths: RegexSet,
}

impl Includes {
    pub fn new(patterns: &[String]) -> Result<Self> {
        let (mut names, mut paths) = (Vec::new(), Vec::new());
        for pattern in patterns.iter().map(|p| folder_pattern(p)).filter(|p| !p.is_empty()) {
            let by_path = pattern.contains('/');
            let regex = glob_regex(pattern.trim_start_matches('/'), by_path)?;
            if by_path {
                paths.push(regex)
            } else {
                names.push(regex)
            };
        }
        Ok(Includes { names: pattern_set(names, true)?, paths: pattern_set(paths, true)? })
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty()
    }

    /// Whether the entry at `rel`, or a folder above it, matches a pattern.
    pub fn covers(&self, rel: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let mut end = 0;
        for part in rel.split('/') {
            end += part.len();
            if self.names.is_match(part) || self.paths.is_match(&rel[..end]) {
                return true;
            }
            end += 1;
        }
        false
    }
}

/// Exclude patterns, matched against entry names and relative paths; those that
/// start with `/` against paths only.
pub struct Excludes {
    anywhere: RegexSet,
    from_root: RegexSet,
}

impl Excludes {
    pub fn new(patterns: &[String]) -> Result<Self> {
        let (mut anywhere, mut from_root) = (Vec::new(), Vec::new());
        for pattern in patterns.iter().map(|p| folder_pattern(p)).filter(|p| !p.is_empty()) {
            match pattern.strip_prefix('/') {
                // A path from the top, where `*` stays within one folder.
                Some(rest) => from_root.push(glob_regex(rest, true)?),
                None => anywhere.push(glob_regex(pattern, false)?),
            }
        }
        Ok(Excludes { anywhere: pattern_set(anywhere, false)?, from_root: pattern_set(from_root, false)? })
    }

    fn is_empty(&self) -> bool {
        self.anywhere.is_empty() && self.from_root.is_empty()
    }

    /// Whether the entry at `rel`, named `name`, is excluded.
    pub fn matches(&self, rel: &str, name: &str) -> bool {
        !self.is_empty()
            && (self.anywhere.is_match(name) || self.anywhere.is_match(rel) || self.from_root.is_match(rel))
    }

    /// Whether `rel` or a folder above it is excluded, so the compare never sees it.
    pub fn covers(&self, rel: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let mut end = 0;
        for part in rel.split('/') {
            end += part.len();
            if self.matches(&rel[..end], part) {
                return true;
            }
            end += 1;
        }
        false
    }
}

/// Which entries a comparison shows, by its exclude and include patterns, so that
/// operations on a folder touch only what was compared.
pub struct Filter {
    excludes: Excludes,
    includes: Includes,
}

impl Filter {
    pub fn new(opts: &CompareOptions) -> Result<Self> {
        Ok(Filter { excludes: Excludes::new(&opts.excludes)?, includes: Includes::new(&opts.includes)? })
    }

    /// Whether this path is excluded, including by an ancestor folder.
    pub fn excluded(&self, rel: &str) -> bool {
        self.excludes.covers(rel)
    }

    /// Whether a pattern covers this entry, including a matching ancestor.
    pub fn included(&self, rel: &str) -> bool {
        self.includes.covers(rel)
    }

    /// Everything.
    pub fn none() -> Self {
        Filter {
            excludes: Excludes::new(&[]).expect("no patterns"),
            includes: Includes::new(&[]).expect("no patterns"),
        }
    }

    /// Whether the entry at `rel` takes part: not excluded, and a folder or a file the
    /// include patterns cover. An archive is copied whole, so it needs to be covered.
    pub fn keeps(&self, rel: &str, entry: &Entry) -> bool {
        !self.excludes.matches(rel, &entry.name) && (entry.kind == EntryKind::Dir || self.includes.covers(rel))
    }
}

/// Cancellation and progress shared with the caller.
#[derive(Debug, Default)]
pub struct Control {
    pub cancel: AtomicBool,
    pub files_done: AtomicU64,
    /// Files found so far in the folders listed: what `files_done` is heading for.
    /// It grows while folders are still being listed.
    pub files_listed: AtomicU64,
    /// When set, the folders listed and the entries finished so far, in the top
    /// [`PARTIAL_DEPTH`] levels, for showing the result while it is computed.
    /// The caller takes them out as it shows them.
    pub partial: Option<parking_lot::Mutex<Partial>>,
    /// Entries reserved against `partial_limit`, including those clipped by the limit.
    partial_entries: AtomicU64,
    partial_limit: u64,
}

/// How deep [`Control::partial`] reports: the levels a user sees first.
pub const PARTIAL_DEPTH: usize = 4;

/// How many entries [`Control::partial`] reports by default, including the root listing: enough to
/// show a tree growing, without sending a large tree a second time.
pub const PARTIAL_ENTRIES: u64 = 20_000;

/// A compare in progress: what is known of the result so far.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Partial {
    /// Folders whose entries were listed, with the entries (not compared yet).
    pub listed: Vec<Listing>,
    /// Entries compared, with their status.
    pub done: Vec<Finished>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub dir: String,
    pub entries: Vec<ListedEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedEntry {
    pub name: String,
    pub left: Option<Side>,
    pub right: Option<Side>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finished {
    pub path: String,
    pub status: Status,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unexpanded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Control {
    /// A control that also collects [`Partial`] results.
    pub fn with_partial() -> Self {
        Self::with_partial_limit(PARTIAL_ENTRIES)
    }

    /// Limit the preview only. Comparison and final results always include every entry.
    pub fn with_partial_limit(limit: u64) -> Self {
        let partial = Some(parking_lot::Mutex::new(Partial::default()));
        Control { partial, partial_limit: limit, ..Default::default() }
    }

    fn reserve_preview(&self, len: usize) -> usize {
        let used = self.partial_entries.fetch_add(len as u64, Ordering::Relaxed);
        self.partial_limit.saturating_sub(used).min(len as u64) as usize
    }

    /// Includes directories, which are absent from the file counters.
    pub fn preview_entries(&self) -> u64 {
        self.partial_entries.load(Ordering::Relaxed).min(self.partial_limit)
    }

    /// Takes the partial results collected since the last call.
    pub fn take_partial(&self) -> Option<Partial> {
        let partial = std::mem::take(&mut *self.partial.as_ref()?.lock());
        (!partial.listed.is_empty() || !partial.done.is_empty()).then_some(partial)
    }
}

fn depth(rel: &str) -> usize {
    if rel.is_empty() { 0 } else { rel.matches('/').count() + 1 }
}

#[derive(Default)]
struct Counters {
    same: AtomicU64,
    similar: AtomicU64,
    different: AtomicU64,
    left_only: AtomicU64,
    right_only: AtomicU64,
    errors: AtomicU64,
    identical_subtrees: AtomicU64,
}

struct Engine<'a> {
    left: &'a Source,
    right: &'a Source,
    opts: &'a CompareOptions,
    excludes: Excludes,
    includes: Includes,
    control: &'a Control,
    counters: Counters,
}

/// Compares the two sources completely.
pub fn compare(left: &Source, right: &Source, opts: &CompareOptions, control: &Control) -> Result<CompareResult> {
    compare_path(left, right, "", opts, control)
}

/// Compares the subtree at `rel` (relative to both roots), e.g. to expand an
/// identical Git subtree or to refresh one folder.
pub fn compare_path(
    left: &Source,
    right: &Source,
    rel: &str,
    opts: &CompareOptions,
    control: &Control,
) -> Result<CompareResult> {
    let started = Instant::now();
    let (left, right) = (left.read_operation(), right.read_operation());
    let engine = Engine::new(&left, &right, opts, control)?;
    let l = left.stat(rel).ok();
    let r = right.stat(rel).ok();
    if l.is_none() && r.is_none() {
        return Err(Error::NotFound(rel.to_string()));
    }
    let name = rel.rsplit('/').next().unwrap_or_default().to_string();
    let mut root = engine.node(rel, name, l.map(as_container), r.map(as_container), true, false);
    if control.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    root.set_unexpanded(false);
    let c = &engine.counters;
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let summary = Summary {
        files: control.files_done.load(Ordering::Relaxed),
        same: get(&c.same),
        similar: get(&c.similar),
        different: get(&c.different),
        left_only: get(&c.left_only),
        right_only: get(&c.right_only),
        errors: get(&c.errors),
        identical_subtrees: get(&c.identical_subtrees),
        elapsed_ms: started.elapsed().as_millis() as u64,
    };
    Ok(CompareResult { root, summary })
}

/// Refreshes a displayed path, applying the same filters as a full tree walk.
/// A missing or filtered-out path has no replacement node.
pub fn refresh_path(
    left: &Source,
    right: &Source,
    rel: &str,
    opts: &CompareOptions,
    control: &Control,
) -> Result<Option<Node>> {
    let includes = Includes::new(&opts.includes)?;
    if !rel.is_empty() && Excludes::new(&opts.excludes)?.covers(rel) {
        return Ok(None);
    }
    let entries = [left.stat(rel).ok(), right.stat(rel).ok()];
    if entries.iter().all(Option::is_none) {
        return Ok(None);
    }
    let container = entries.iter().flatten().any(|e| e.kind.is_container());
    if !rel.is_empty() && !container && !includes.covers(rel) {
        return Ok(None);
    }
    let root = compare_path(left, right, rel, opts, control)?.root;
    if !rel.is_empty()
        && container
        && root.children().is_empty()
        && !root.unexpanded()
        && root.status != Status::Error
        && !includes.covers(rel)
    {
        return Ok(None);
    }
    Ok(Some(root))
}

/// Compares the file at `lrel` on the left with the one at `rrel` on the right,
/// e.g. a file that moved to another folder. Returns its status and, when it is
/// similar, why.
pub fn compare_pair(
    left: &Source,
    right: &Source,
    lrel: &str,
    rrel: &str,
    opts: &CompareOptions,
) -> Result<(Status, Option<&'static str>)> {
    let control = Control::default();
    let (left, right) = (left.read_operation(), right.read_operation());
    let engine = Engine::new(&left, &right, opts, &control)?;
    let (l, r) = (left.stat(lrel)?, right.stat(rrel)?);
    if l.kind == EntryKind::Dir || r.kind == EntryKind::Dir {
        return Err(Error::Unsupported("only files are compared across folders".into()));
    }
    engine.compare_files(lrel, rrel, &l, &r)
}

/// A root that is an archive file is compared as a folder.
fn as_container(mut e: Entry) -> Entry {
    if e.kind == EntryKind::File && crate::vfs::archive::detect_format(&e.name).is_some() {
        e.kind = EntryKind::Archive;
    }
    e
}

impl<'a> Engine<'a> {
    fn new(left: &'a Source, right: &'a Source, opts: &'a CompareOptions, control: &'a Control) -> Result<Self> {
        let excludes = Excludes::new(&opts.excludes)?;
        let includes = Includes::new(&opts.includes)?;
        Ok(Engine { left, right, opts, excludes, includes, control, counters: Counters::default() })
    }

    fn excluded(&self, rel: &str, name: &str) -> bool {
        self.excludes.matches(rel, name)
    }

    /// `report`: the folder holding this entry was reported as listed, so its
    /// outcome is reported too.
    fn node(&self, rel: &str, name: String, l: Option<Entry>, r: Option<Entry>, is_root: bool, report: bool) -> Node {
        let mut node = Node::new(&name, l.as_ref().map(Side::from), r.as_ref().map(Side::from));
        let result = match (&l, &r) {
            (Some(l), Some(r)) => self.fill_both(&mut node, rel, l, r, is_root),
            (Some(l), None) => self.fill_orphan(&mut node, rel, l, true, is_root),
            (None, Some(r)) => self.fill_orphan(&mut node, rel, r, false, is_root),
            (None, None) => Ok(()),
        };
        if let Err(e) = result {
            self.counters.errors.fetch_add(1, Ordering::Relaxed);
            node.status = Status::Error;
            node.set_message(Some(&e.to_string()));
        }
        if let Some(partial) = &self.control.partial
            && !is_root
            && report
        {
            partial.lock().done.push(Finished {
                path: rel.to_string(),
                status: node.status,
                unexpanded: node.unexpanded(),
                message: node.message().map(str::to_string),
            });
        }
        node
    }

    fn fill_both(&self, node: &mut Node, rel: &str, l: &Entry, r: &Entry, is_root: bool) -> Result<()> {
        let (lc, rc) = (l.kind.is_container(), r.kind.is_container());
        if lc && rc {
            if !is_root
                && self.includes.covers(rel)
                && let (Some(a), Some(b)) = (&l.quick_id, &r.quick_id)
                && a.matches(b) == Some(true)
                // A Git tree id; or the CRC32 of a nested archive, unless verifying.
                && self.trusts(a)
            {
                self.counters.identical_subtrees.fetch_add(1, Ordering::Relaxed);
                node.set_unexpanded(true);
                return Ok(());
            }
            if !is_root && self.lazy_archive(rel, l) && self.lazy_archive(rel, r) {
                // Compared as files; opened when expanded.
                self.control.files_done.fetch_add(1, Ordering::Relaxed);
                node.status = self.compare_archive_files(rel, l, r)?;
                node.set_unexpanded(true);
                // Compared as a file, it is checked as a file: equal bytes with other
                // permissions or times are different when metadata counts.
                if self.opts.compare_metadata
                    && node.status == Status::Same
                    && let Some(change) = metadata_change(l, r)
                {
                    node.status = Status::Different;
                    node.set_message(Some(change));
                    self.counters.different.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                let counter = if node.status == Status::Same { &self.counters.same } else { &self.counters.different };
                counter.fetch_add(1, Ordering::Relaxed);
                if node.status == Status::Different {
                    node.set_message(Some("the archives differ; open to compare their contents"));
                }
                return Ok(());
            }
            node.set_children(self.children(rel, true, true)?);
            node.status = folder_status(node.children());
        } else if !lc && !rc {
            self.control.files_done.fetch_add(1, Ordering::Relaxed);
            let (status, reason) = self.compare_files(rel, rel, l, r)?;
            node.status = status;
            node.set_message(reason);
            let counter = match status {
                Status::Same => &self.counters.same,
                Status::Similar => &self.counters.similar,
                _ => &self.counters.different,
            };
            counter.fetch_add(1, Ordering::Relaxed);
        } else {
            node.status = Status::Different;
            node.set_message(Some("a file on one side, a folder on the other"));
            node.set_children(self.children(rel, lc, rc)?);
            self.counters.different.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn fill_orphan(&self, node: &mut Node, rel: &str, e: &Entry, left: bool, is_root: bool) -> Result<()> {
        node.status = if left { Status::LeftOnly } else { Status::RightOnly };
        let source = if left { self.left } else { self.right };
        if e.kind.is_container() && !is_root && self.lazy_archive(rel, e) {
            node.set_unexpanded(true);
            self.control.files_done.fetch_add(1, Ordering::Relaxed);
            // An archive inside an archive, compared as a file: checked like one.
            self.check_entry(source, rel, e)?;
            let counter = if left { &self.counters.left_only } else { &self.counters.right_only };
            counter.fetch_add(1, Ordering::Relaxed);
        } else if e.kind.is_container() {
            node.set_children(self.children(rel, left, !left)?);
        } else {
            self.control.files_done.fetch_add(1, Ordering::Relaxed);
            // Verifying checks every archive entry against its stored CRC32, also
            // those on one side only: a damaged entry is an error, not "left only".
            self.check_entry(source, rel, e)?;
            let counter = if left { &self.counters.left_only } else { &self.counters.right_only };
            counter.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn children(&self, rel: &str, has_left: bool, has_right: bool) -> Result<Vec<Node>> {
        if self.control.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut pairs: BTreeMap<String, (Option<Entry>, Option<Entry>)> = BTreeMap::new();
        let mut collect = |source: &Source, is_left: bool| -> Result<()> {
            for entry in source.vfs.list(&source.path(rel))? {
                let child = join(rel, &entry.name);
                // Files outside the include patterns are not compared; folders are
                // walked for files that match.
                if self.excluded(&child, &entry.name) || (!entry.kind.is_container() && !self.includes.covers(&child)) {
                    continue;
                }
                let slot = pairs.entry(entry.name.clone()).or_default();
                if is_left { slot.0 = Some(entry) } else { slot.1 = Some(entry) }
            }
            Ok(())
        };
        if has_left {
            collect(self.left, true)?;
        }
        if has_right {
            collect(self.right, false)?;
        }
        let mut pairs: Vec<_> = pairs.into_iter().collect();
        // Stable sorting preserves the BTreeMap's original spelling order for ties.
        pairs.sort_by_cached_key(|(name, (l, r))| {
            let container = l.as_ref().or(r.as_ref()).is_some_and(|e| e.kind.is_container());
            (!container, name.to_lowercase())
        });
        let files =
            pairs.iter().filter(|(_, (l, r))| l.as_ref().or(r.as_ref()).is_some_and(|e| e.kind != EntryKind::Dir));
        self.control.files_listed.fetch_add(files.count() as u64, Ordering::Relaxed);
        // Reserve before descending. If a folder is clipped, no budget remains
        // for its descendants, so the preview never refers to a missing parent.
        let mut preview = 0;
        if let Some(partial) = &self.control.partial
            && depth(rel) < PARTIAL_DEPTH
            && self.control.preview_entries() < self.control.partial_limit
        {
            preview = self.control.reserve_preview(pairs.len());
            let entries = pairs
                .iter()
                .take(preview)
                .map(|(name, (l, r))| ListedEntry {
                    name: name.clone(),
                    left: l.as_ref().map(Side::from),
                    right: r.as_ref().map(Side::from),
                })
                .collect();
            if preview > 0 || pairs.is_empty() {
                partial.lock().listed.push(Listing { dir: rel.to_string(), entries });
            }
        }
        let filtered = !self.includes.is_empty();
        Ok(pairs
            .into_par_iter()
            .enumerate()
            .filter_map(|(index, (name, (l, r)))| {
                let child = join(rel, &name);
                let node = self.node(&child, name, l, r, false, index < preview);
                // With include patterns, folders without matching files are left out.
                let empty = node.children().is_empty() && !node.unexpanded() && node.status != Status::Error;
                let container = node.is_container();
                (!(filtered && container && empty && !self.includes.covers(&child))).then_some(node)
            })
            .collect())
    }

    /// Whether the archive at `rel` is left closed: archives are opened on demand, and
    /// the include patterns take all of it (else it is searched for matching files).
    fn lazy_archive(&self, rel: &str, e: &Entry) -> bool {
        e.kind == EntryKind::Archive && !self.opts.open_archives && self.includes.covers(rel)
    }

    /// Two archives compared as files: by size, by the CRC32 an outer archive stores
    /// for them, else byte for byte, stopping at the first difference.
    fn compare_archive_files(&self, rel: &str, l: &Entry, r: &Entry) -> Result<Status> {
        if l.size != r.size {
            return Ok(Status::Different);
        }
        if let (Some(a), Some(b)) = (&l.quick_id, &r.quick_id)
            && let Some(equal) = a.matches(b)
            && (!equal || self.trusts(a))
        {
            return Ok(if equal { Status::Same } else { Status::Different });
        }
        let left = self.open_checked(self.left, rel, l)?;
        let right = self.open_checked(self.right, rel, r)?;
        Ok(match compare_streams(left, right, false, &self.control.cancel).map_err(|e| self.stream_error(rel, e))? {
            Streams::Same => Status::Same,
            _ => Status::Different,
        })
    }

    /// A failed stream comparison: cancelled, or the read error.
    fn stream_error(&self, rel: &str, e: std::io::Error) -> Error {
        if self.control.cancel.load(Ordering::Relaxed) { Error::Cancelled } else { Error::io(rel, e) }
    }

    /// Whether equal ids settle equal content: Git ids always, CRC32 unless verifying.
    fn trusts(&self, id: &QuickId) -> bool {
        id.proves_equality() || !self.opts.verify_checksums
    }

    /// The CRC32 an archive stores for `entry`, when verifying: every read of the
    /// entry is checked against it, so a damaged entry is an error even when the
    /// other side is damaged the same way.
    fn stored_crc(&self, entry: &Entry) -> Option<u32> {
        match entry.quick_id {
            Some(QuickId::Crc32(crc)) if self.opts.verify_checksums => Some(crc),
            _ => None,
        }
    }

    /// Opens `rel` of `source` as a stream, checked against its stored CRC32 at the end.
    fn open_checked(&self, source: &Source, rel: &str, entry: &Entry) -> Result<Box<dyn std::io::Read + Send>> {
        let reader = source.vfs.open(&source.path(rel))?;
        Ok(match self.stored_crc(entry) {
            Some(crc) => Box::new(CrcCheck::new(reader, crc)),
            None => reader,
        })
    }

    /// Reads `rel` of `source` whole, checked against its stored CRC32.
    fn read_checked(&self, source: &Source, rel: &str, entry: &Entry) -> Result<Data> {
        let data = source.vfs.read(&source.path(rel))?;
        match self.stored_crc(entry) {
            Some(crc) if crc32fast::hash(&data) != crc => Err(Error::io(rel, damaged())),
            _ => Ok(data),
        }
    }

    /// Reads an entry to its end only to check it against its stored CRC32, when
    /// verifying: for entries on one side only, which nothing else reads.
    fn check_entry(&self, source: &Source, rel: &str, entry: &Entry) -> Result<()> {
        if self.stored_crc(entry).is_none() {
            return Ok(());
        }
        let mut reader = self.open_checked(source, rel, entry)?;
        let mut buf = vec![0u8; 64 << 10];
        loop {
            if self.control.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if reader.read(&mut buf).map_err(|e| self.stream_error(rel, e))? == 0 {
                return Ok(());
            }
        }
    }

    /// `Same`, `Different`, or `Similar` with the reason when the bytes differ but
    /// the active rules consider the content equal.
    fn compare_files(&self, lrel: &str, rrel: &str, l: &Entry, r: &Entry) -> Result<(Status, Option<&'static str>)> {
        let (status, reason) = self.compare_data(lrel, rrel, l, r)?;
        if status == Status::Same
            && let Some(change) = self.schema_change(lrel, rrel, l, r)?
        {
            return Ok((Status::Different, Some(change)));
        }
        if self.opts.compare_metadata
            && matches!(status, Status::Same | Status::Similar)
            && let Some(change) = metadata_change(l, r)
        {
            return Ok((Status::Different, Some(change)));
        }
        Ok((status, reason))
    }

    /// For FlatBuffers data with a schema beside it on both sides, when the bytes are
    /// the same: whether the schemas read them differently, as the file view does.
    /// The same bytes under another schema are other data.
    fn schema_change(&self, lrel: &str, rrel: &str, l: &Entry, r: &Entry) -> Result<Option<&'static str>> {
        if l.kind != EntryKind::File
            || r.kind != EntryKind::File
            || !self.opts.compare_contents
            || self.opts.mode == CompareMode::Quick
            || !convert::flatbuffers::has_schema(self.left, lrel)
            || !convert::flatbuffers::has_schema(self.right, rrel)
        {
            return Ok(None);
        }
        let data = self.read_checked(self.left, lrel, l)?;
        let left = convert::flatbuffers::data(self.left, lrel, &data, None);
        let right = convert::flatbuffers::data(self.right, rrel, &data, None);
        let differ = match (left, right) {
            (Ok(a), Ok(b)) => a != b,
            (Err(_), Err(_)) => false,
            _ => true,
        };
        Ok(differ.then_some("same bytes, but the FlatBuffers schemas beside them read them differently"))
    }

    /// The content part of [`compare_files`](Self::compare_files).
    fn compare_data(&self, lrel: &str, rrel: &str, l: &Entry, r: &Entry) -> Result<(Status, Option<&'static str>)> {
        const SAME: Result<(Status, Option<&'static str>)> = Ok((Status::Same, None));
        const DIFFERENT: Result<(Status, Option<&'static str>)> = Ok((Status::Different, None));
        // A symlink whose target text equals a file's bytes is still not that file.
        if l.kind != r.kind {
            return Ok((Status::Different, Some(kind_change(l.kind, r.kind))));
        }
        if self.opts.mode == CompareMode::Quick
            && let (Some(a), Some(b)) = (l.mtime, r.mtime)
        {
            return if l.size == r.size && a == b { SAME } else { DIFFERENT };
        }
        // A symlink's target is a path: every byte of it counts, line endings too.
        let file = l.kind == EntryKind::File;
        let eol = self.opts.ignore_line_endings && file;
        let flatbuffers = file
            && self.opts.compare_contents
            && convert::flatbuffers::has_schema(self.left, lrel)
            && convert::flatbuffers::has_schema(self.right, rrel);
        let content = file && self.opts.compare_contents && (convert::has_content_rule(&l.name) || flatbuffers);
        // Without content rules, differing ids or sizes settle it without reading.
        // A format told only by its data (small, without extension): the start of
        // both files decides whether they are read whole, so that any other such
        // file is still compared as a stream.
        let sniff = file
            && self.opts.compare_contents
            && !content
            && convert::may_sniff_content_rule(&l.name, l.size)
            && convert::may_sniff_content_rule(&r.name, r.size);
        let must_read = eol || content || sniff;
        if let (Some(a), Some(b)) = (&l.quick_id, &r.quick_id)
            && let Some(equal) = a.matches(b)
        {
            if equal && l.size == r.size && self.trusts(a) {
                return Ok(by_id(a));
            }
            if !equal && !must_read {
                return DIFFERENT;
            }
        }
        if l.size != r.size && !must_read {
            return DIFFERENT;
        }
        // Every whole read is checked against a stored CRC32 when verifying, the
        // fallbacks after a stream comparison included.
        let read_left = || self.read_checked(self.left, lrel, l);
        let read_right = || self.read_checked(self.right, rrel, r);
        // A Git object or archive entry on one side, a plain file on the other: hash the
        // plain file the way the id was made instead of inflating the stored data.
        // Not when verifying a CRC32: both sides are read then, as streams, so an
        // entry too large to read whole is still compared.
        let (left_data, right_data) = match (&l.quick_id, &r.quick_id) {
            (Some(id), None) if self.trusts(id) => {
                let data = read_right()?;
                if l.size == r.size && id.matches_data(&data) {
                    // A CRC match still needs the bytes compared below.
                    if self.trusts(id) {
                        return Ok(by_id(id));
                    }
                } else if !must_read {
                    return DIFFERENT;
                }
                (None, Some(data))
            }
            (None, Some(id)) if self.trusts(id) => {
                let data = read_left()?;
                if l.size == r.size && id.matches_data(&data) {
                    // A CRC match still needs the bytes compared below.
                    if self.trusts(id) {
                        return Ok(by_id(id));
                    }
                } else if !must_read {
                    return DIFFERENT;
                }
                (Some(data), None)
            }
            _ => {
                // Both sides decode much before they are read (solid 7z blocks): at once.
                let (left, right) = (self.left.path(lrel), self.right.path(rrel));
                if self.left.vfs.slow_to_read(&left) && self.right.vfs.slow_to_read(&right) {
                    std::thread::scope(|s| {
                        s.spawn(|| self.left.vfs.warm(&left));
                        self.right.vfs.warm(&right);
                    });
                }
                (None, None)
            }
        };
        // Compared as streams that stop at the first difference and hold one chunk
        // at a time: decompressed entries, and large files on disk too, which are
        // not mapped, so a file truncated meanwhile reads short instead of crashing
        // the process. Small files on disk are read whole, which is quicker (and
        // never mapped either). Content rules need all of both.
        let on_disk = |source: &Source, rel: &str| source.vfs.local_path(&source.path(rel)).is_some();
        let small = l.size < READ_WHOLE && r.size < READ_WHOLE && on_disk(self.left, lrel) && on_disk(self.right, rrel);
        let streamed = !content && !small;
        if streamed {
            // Read data is from a plain file (the side without an id), already whole.
            let open = |source: &Source,
                        rel: &str,
                        data: Option<Data>,
                        entry: &Entry|
             -> Result<Box<dyn std::io::Read + Send>> {
                match data {
                    Some(data) => Ok(Box::new(std::io::Cursor::new(data))),
                    None => self.open_checked(source, rel, entry),
                }
            };
            let io = |e| Error::io(lrel, e);
            let head = if sniff { convert::SNIFF } else { 4 };
            let (left_head, left_stream) = peek(open(self.left, lrel, left_data, l)?, head).map_err(io)?;
            let (right_head, right_stream) = peek(open(self.right, rrel, right_data, r)?, head).map_err(io)?;
            return match compare_streams(left_stream, right_stream, eol, &self.control.cancel)
                .map_err(|e| self.stream_error(lrel, e))?
            {
                Streams::Same => SAME,
                Streams::LineEndings => Ok((Status::Similar, Some("only line endings differ"))),
                // Text with a byte order mark is compared as the text view shows it, whole.
                Streams::Different
                    if file && self.opts.compare_contents && (has_bom(&left_head) || has_bom(&right_head)) =>
                {
                    Ok(match same_text(&read_left()?, &read_right()?, eol) {
                        true => (Status::Similar, Some(ENCODING_ONLY)),
                        false => (Status::Different, None),
                    })
                }
                Streams::Different
                    if sniff
                        && convert::sniffs_content_rule(&l.name, &left_head)
                        && convert::sniffs_content_rule(&r.name, &right_head) =>
                {
                    Ok(match convert::content_equal_ignoring(&l.name, &read_left()?, &read_right()?, self.opts.arxml) {
                        Some(reason) => (Status::Similar, Some(reason)),
                        None => (Status::Different, None),
                    })
                }
                Streams::Different => DIFFERENT,
            };
        }
        let left_data = match left_data {
            Some(data) => data,
            None => read_left()?,
        };
        let right_data = match right_data {
            Some(data) => data,
            None => read_right()?,
        };
        if *left_data == *right_data {
            return SAME;
        }
        if eol && !is_binary(&left_data) && !is_binary(&right_data) && equal_ignoring_cr(&left_data, &right_data) {
            return Ok((Status::Similar, Some("only line endings differ")));
        }
        if file && self.opts.compare_contents && same_text(&left_data, &right_data, eol) {
            return Ok((Status::Similar, Some(ENCODING_ONLY)));
        }
        if (content || sniff)
            && let Some(reason) = convert::content_equal_ignoring(&l.name, &left_data, &right_data, self.opts.arxml)
        {
            return Ok((Status::Similar, Some(reason)));
        }
        if flatbuffers
            && let (Ok(a), Ok(b)) = (
                convert::flatbuffers::data(self.left, lrel, &left_data, None),
                convert::flatbuffers::data(self.right, rrel, &right_data, None),
            )
            && a == b
        {
            return Ok((Status::Similar, Some("same FlatBuffers data and schema, only binary layout differs")));
        }
        DIFFERENT
    }
}

/// How two files of equal content differ in their metadata, if they do: their
/// permission bits (only the executable bit against a Git revision) or
/// modification times.
pub fn metadata_change(l: &Entry, r: &Entry) -> Option<&'static str> {
    if let (Some(a), Some(b)) = (l.mode, r.mode) {
        // An entry of a Git tree knows only the executable bit, and has no time. A
        // clean worktree file carries a blob id too, but its full mode from disk.
        let git = [l, r].iter().any(|e| matches!(e.quick_id, Some(QuickId::GitOid(_))) && e.mtime.is_none());
        if git && (a & 0o111 != 0) != (b & 0o111 != 0) {
            return Some("same content, but executable on one side only");
        }
        if !git && a != b {
            return Some("same content, but other permissions");
        }
    }
    if let (Some(a), Some(b)) = (l.mtime, r.mtime)
        && a.abs_diff(b) > 2
    {
        return Some("same content, but another modification time");
    }
    None
}

/// The error for an archive entry whose data does not match its stored CRC32.
fn damaged() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "damaged in the archive: the data does not match the CRC32 stored for it",
    )
}

/// Passes an archive entry's data through and checks it against the CRC32 its
/// archive stores once the end is reached.
struct CrcCheck<R> {
    inner: R,
    hasher: crc32fast::Hasher,
    expected: u32,
    checked: bool,
}

impl<R> CrcCheck<R> {
    fn new(inner: R, expected: u32) -> Self {
        CrcCheck { inner, hasher: crc32fast::Hasher::new(), expected, checked: false }
    }
}

impl<R: std::io::Read> std::io::Read for CrcCheck<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
        } else if !buf.is_empty() && !self.checked {
            self.checked = true;
            if self.hasher.clone().finalize() != self.expected {
                return Err(damaged());
            }
        }
        Ok(n)
    }
}

/// Files on disk smaller than this are read whole for a comparison, larger ones
/// as streams. Below the size from which `LocalFs` maps files.
const READ_WHOLE: u64 = 128 * 1024;

/// `Same` by equal ids: a Git id proves it; a stored CRC32 is taken as proof
/// without decompressing, which the result says (`--verify-archives` reads them).
fn by_id(id: &QuickId) -> (Status, Option<&'static str>) {
    (Status::Same, (!id.proves_equality()).then_some("same size and stored CRC32; contents not decompressed"))
}

const ENCODING_ONLY: &str = "same text, only the encoding or byte order mark differs";

/// Whether `data` starts with a UTF-8 or UTF-16 byte order mark.
fn has_bom(data: &[u8]) -> bool {
    encoding_rs::Encoding::for_bom(data).is_some()
}

/// Whether two texts, at least one with a byte order mark, decode to the same
/// text (with `ignore_cr`, also once `\r\n` counts as `\n`). Files without one
/// are left to the byte comparison: guessing an encoding is no proof.
fn same_text(a: &[u8], b: &[u8], ignore_cr: bool) -> bool {
    if !(has_bom(a) || has_bom(b)) || is_binary(a) || is_binary(b) {
        return false;
    }
    let (a, b) = (crate::text::decode(a), crate::text::decode(b));
    a.text == b.text || ignore_cr && equal_ignoring_cr(a.text.as_bytes(), b.text.as_bytes())
}

/// The first `n` bytes of a stream, and the stream as a whole again.
fn peek(mut r: Box<dyn std::io::Read + Send>, n: u64) -> std::io::Result<(Vec<u8>, Box<dyn std::io::Read + Send>)> {
    use std::io::Read;
    let mut head = Vec::new();
    r.by_ref().take(n).read_to_end(&mut head)?;
    Ok((head.clone(), Box::new(std::io::Cursor::new(head).chain(r))))
}

#[derive(Debug, PartialEq, Eq)]
enum Streams {
    Same,
    /// Equal once `\r\n` counts as `\n`, as [`equal_ignoring_cr`] decides it.
    LineEndings,
    Different,
}

/// Compares two streams, reading only up to the first difference. With
/// `ignore_cr`, text (not binary, judged like [`is_binary`] by its start) that
/// differs only in line endings is [`Streams::LineEndings`].
fn compare_streams(
    a: Box<dyn std::io::Read + Send>,
    b: Box<dyn std::io::Read + Send>,
    ignore_cr: bool,
    cancel: &AtomicBool,
) -> std::io::Result<Streams> {
    let cancelled = || {
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    };
    use std::io::{BufRead, BufReader, Cursor, Read};
    const HEAD: u64 = 8000;
    let head = |r: &mut Box<dyn Read + Send>| -> std::io::Result<Vec<u8>> {
        let mut head = Vec::new();
        r.by_ref().take(HEAD).read_to_end(&mut head)?;
        Ok(head)
    };
    let (mut a, mut b) = (a, b);
    let (head_a, head_b) = (head(&mut a)?, head(&mut b)?);
    let ignore_cr = ignore_cr && !is_binary(&head_a) && !is_binary(&head_b);
    let mut a = BufReader::with_capacity(64 << 10, Cursor::new(head_a).chain(a));
    let mut b = BufReader::with_capacity(64 << 10, Cursor::new(head_b).chain(b));
    // Byte for byte while both are equal.
    let mut ends_with_cr = false;
    loop {
        cancelled()?;
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        if x.is_empty() && y.is_empty() {
            return Ok(Streams::Same);
        }
        let n = x.len().min(y.len());
        let equal = if x[..n] == y[..n] { n } else { x.iter().zip(y).take_while(|(p, q)| p == q).count() };
        if equal > 0 {
            ends_with_cr = x[equal - 1] == b'\r';
        }
        a.consume(equal);
        b.consume(equal);
        if equal < n || n == 0 {
            break;
        }
    }
    if !ignore_cr {
        return Ok(Streams::Different);
    }
    // From the first difference on, with `\r` before `\n` left out, a chunk at a
    // time. A `\r` that ended the equal part counts by what follows it on each side.
    let pending = ends_with_cr;
    let (mut a, mut b) = (Stripped::new(a, pending), Stripped::new(b, pending));
    loop {
        cancelled()?;
        let (x, y) = (a.available()?, b.available()?);
        if x.is_empty() || y.is_empty() {
            return Ok(if x.is_empty() && y.is_empty() { Streams::LineEndings } else { Streams::Different });
        }
        let n = x.len().min(y.len());
        if x[..n] != y[..n] {
            return Ok(Streams::Different);
        }
        a.take(n);
        b.take(n);
    }
}

/// A stream with every `\r` that comes right before `\n` left out, read in chunks.
struct Stripped<R> {
    r: R,
    /// A `\r` at the end of the last chunk, kept until the next byte shows whether
    /// a `\n` follows.
    held_cr: bool,
    out: Vec<u8>,
    at: usize,
}

impl<R: std::io::BufRead> Stripped<R> {
    fn new(r: R, held_cr: bool) -> Self {
        Stripped { r, held_cr, out: Vec::new(), at: 0 }
    }

    /// The stripped bytes not taken yet; empty at the end of the stream.
    fn available(&mut self) -> std::io::Result<&[u8]> {
        while self.at == self.out.len() {
            self.out.clear();
            self.at = 0;
            let buf = self.r.fill_buf()?;
            if buf.is_empty() {
                if std::mem::take(&mut self.held_cr) {
                    self.out.push(b'\r');
                }
                break;
            }
            let mut rest = buf;
            if std::mem::take(&mut self.held_cr) && rest[0] != b'\n' {
                self.out.push(b'\r');
            }
            while let Some(i) = memchr::memchr(b'\r', rest) {
                self.out.extend_from_slice(&rest[..i]);
                match rest.get(i + 1) {
                    Some(b'\n') => {}
                    Some(_) => self.out.push(b'\r'),
                    None => self.held_cr = true,
                }
                rest = &rest[i + 1..];
            }
            self.out.extend_from_slice(rest);
            let n = buf.len();
            self.r.consume(n);
        }
        Ok(&self.out[self.at..])
    }

    fn take(&mut self, n: usize) {
        self.at += n;
    }
}

fn kind_change(l: EntryKind, r: EntryKind) -> &'static str {
    match (l, r) {
        (EntryKind::Symlink, EntryKind::File) => "a symlink on the left, a file on the right",
        (EntryKind::File, EntryKind::Symlink) => "a file on the left, a symlink on the right",
        _ => "a different kind of entry on each side",
    }
}

pub(crate) fn folder_status(children: &[Node]) -> Status {
    if children.iter().all(|c| c.status == Status::Same) {
        Status::Same
    } else if children.iter().all(|c| matches!(c.status, Status::Same | Status::Similar)) {
        Status::Similar
    } else {
        Status::Different
    }
}

/// Compares two byte strings treating `\r\n` and `\n` as equal.
fn equal_ignoring_cr(a: &[u8], b: &[u8]) -> bool {
    fn strip(data: &[u8]) -> impl Iterator<Item = u8> + '_ {
        data.iter()
            .enumerate()
            .filter(move |&(i, &c)| !(c == b'\r' && data.get(i + 1) == Some(&b'\n')))
            .map(|(_, &c)| c)
    }
    strip(a).eq(strip(b))
}

/// Flattens a result tree into `(path, status)` pairs, for the CLI and tests.
pub fn flatten(node: &Node) -> Vec<(String, Status)> {
    fn walk(node: &Node, prefix: &str, out: &mut Vec<(String, Status)>) {
        for child in node.children() {
            let path = join(prefix, child.name());
            out.push((path.clone(), child.status));
            walk(child, &path, out);
        }
    }
    let mut out = Vec::new();
    walk(node, "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_for_folders() {
        let excludes = |p: &str| Excludes::new(&[p.to_string()]).unwrap();
        for pattern in ["build", "build/", "./build", "./build/"] {
            assert!(excludes(pattern).covers("build/out.o"), "{pattern}");
            assert!(excludes(pattern).covers("lib/build/out.o"), "{pattern}");
            assert!(!excludes(pattern).covers("rebuild/out.o"), "{pattern}");
        }
        for pattern in ["/build", "/build/"] {
            assert!(excludes(pattern).covers("build/out.o"), "{pattern}");
            assert!(!excludes(pattern).covers("lib/build/out.o"), "only at the top: {pattern}");
        }
        assert!(excludes("/*.log").covers("a.log") && !excludes("/*.log").covers("sub/b.log"));
        assert!(excludes("/lib/**").covers("lib/a/b"));
        assert!(excludes(r"a\\/").covers(r"a\/f"), "a folder named with a backslash");
        assert!(excludes("lib/build/").covers("lib/build/out.o"));
        assert!(!excludes("/").covers("a"));
        let includes = |p: &str| Includes::new(&[p.to_string()]).unwrap();
        assert!(includes("src/").covers("src/a.c") && !includes("src/").covers("doc/a.c"));
    }

    #[test]
    fn preview_lists_empty_folders_while_budget_remains() {
        use crate::source::SourceSpec;

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        std::fs::write(dir.path().join("file"), b"same").unwrap();
        let spec = SourceSpec::Local { path: dir.path().display().to_string() };
        let left = spec.open(Default::default()).unwrap();
        let right = spec.open(Default::default()).unwrap();
        for limit in [2, 3] {
            let control = Control::with_partial_limit(limit);
            compare(&left, &right, &CompareOptions::default(), &control).unwrap();
            let partial = control.take_partial().unwrap();
            assert_eq!(control.preview_entries(), 2);
            assert_eq!(partial.listed.iter().any(|l| l.dir == "empty" && l.entries.is_empty()), limit > 2);
        }
    }

    #[test]
    fn preview_limits_listings_and_statuses_but_not_final_results() {
        use crate::source::SourceSpec;

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        for path in ["a", "b", "sub/c", "sub/d"] {
            std::fs::write(dir.path().join(path), b"same").unwrap();
        }
        let spec = SourceSpec::Local { path: dir.path().display().to_string() };
        let left = spec.open(Default::default()).unwrap();
        let right = spec.open(Default::default()).unwrap();
        // Clip the root, stop exactly at the root, then clip inside the folder.
        for limit in [2, 3, 4] {
            let control = Control::with_partial_limit(limit);
            let result = compare(&left, &right, &CompareOptions::default(), &control).unwrap();
            assert_eq!(result.summary.same, 4);
            assert_eq!(result.root.children().len(), 3);
            assert_eq!(result.root.children()[0].children().len(), 2);

            let partial = control.take_partial().unwrap();
            let mut paths = Vec::new();
            for listing in partial.listed {
                assert!(listing.dir.is_empty() || paths.contains(&listing.dir));
                for entry in listing.entries {
                    paths.push(join(&listing.dir, &entry.name));
                }
            }
            assert_eq!(paths.len(), limit as usize);
            assert_eq!(partial.done.len(), paths.len());
            assert!(partial.done.iter().all(|entry| paths.contains(&entry.path)));
            assert!(control.take_partial().is_none());
        }
    }

    /// Against Git only the executable bit counts; elsewhere every permission bit
    /// and times more than 2 seconds apart.
    #[test]
    fn metadata_changes() {
        let file = |mode: u32, mtime: Option<i64>, git: bool| Entry {
            name: "f".into(),
            kind: EntryKind::File,
            size: 1,
            mtime,
            quick_id: git.then(|| QuickId::GitOid(gix::ObjectId::empty_blob(gix::hash::Kind::Sha1))),
            mode: Some(mode),
            ignored: false,
        };
        assert_eq!(metadata_change(&file(0o644, Some(10), false), &file(0o644, Some(12), false)), None);
        assert!(metadata_change(&file(0o644, Some(10), false), &file(0o664, Some(10), false)).is_some());
        assert!(metadata_change(&file(0o644, Some(10), false), &file(0o644, Some(13), false)).is_some());
        // A worktree file 0o664 against Git's 0o644: not executable either way.
        assert_eq!(metadata_change(&file(0o664, Some(10), false), &file(0o644, None, true)), None);
        assert_eq!(
            metadata_change(&file(0o755, Some(10), false), &file(0o644, None, true)),
            Some("same content, but executable on one side only")
        );
        // A clean worktree file has a blob id, but all its permission bits count.
        assert_eq!(
            metadata_change(&file(0o644, Some(10), true), &file(0o600, Some(10), false)),
            Some("same content, but other permissions")
        );
    }

    #[test]
    fn crlf_equality() {
        assert!(equal_ignoring_cr(b"a\r\nb\r\n", b"a\nb\n"));
        assert!(!equal_ignoring_cr(b"a\rb", b"ab"));
        assert!(!equal_ignoring_cr(b"a\n", b"a\nb"));
    }

    /// Hands out data a few bytes at a time, so chunk boundaries fall everywhere.
    struct Trickle(Vec<u8>, usize, u64);

    impl std::io::Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.2 = self.2.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = (1 + (self.2 >> 60) as usize).min(buf.len()).min(self.0.len() - self.1);
            buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
            self.1 += n;
            Ok(n)
        }
    }

    /// The streaming comparison decides exactly like the one on whole buffers.
    #[test]
    fn streams_compare_like_buffers() {
        let mut seed = 7u64;
        let mut random = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let alphabet = b"ab\r\n\r\n\0";
        for round in 0..20_000 {
            let make = |random: &mut dyn FnMut(u64) -> u64| {
                let len = random(12);
                (0..len).map(|_| alphabet[random(alphabet.len() as u64) as usize]).collect::<Vec<u8>>()
            };
            let a = make(&mut random);
            // Often a variant of `a`: CRs added or removed, or a byte changed.
            let b = match round % 4 {
                0 => make(&mut random),
                1 => a.iter().flat_map(|&c| if c == b'\n' { vec![b'\r', b'\n'] } else { vec![c] }).collect(),
                2 => a.iter().copied().filter(|&c| c != b'\r').collect(),
                _ => a.clone(),
            };
            let expected = |ignore_cr: bool| {
                if a == b {
                    Streams::Same
                } else if ignore_cr && !is_binary(&a) && !is_binary(&b) && equal_ignoring_cr(&a, &b) {
                    Streams::LineEndings
                } else {
                    Streams::Different
                }
            };
            for ignore_cr in [false, true] {
                let got = compare_streams(
                    Box::new(Trickle(a.clone(), 0, round)),
                    Box::new(Trickle(b.clone(), 0, round + 1)),
                    ignore_cr,
                    &AtomicBool::new(false),
                )
                .unwrap();
                assert_eq!(got, expected(ignore_cr), "{a:?} vs {b:?}, ignore_cr: {ignore_cr}");
            }
        }
        // Binary data is judged by its start, like is_binary.
        let mut a = vec![b'x'; 9000];
        a.extend_from_slice(b"\0\r\n");
        let b: Vec<u8> = a.iter().copied().filter(|&c| c != b'\r').collect();
        assert_eq!(
            compare_streams(
                Box::new(std::io::Cursor::new(a)),
                Box::new(std::io::Cursor::new(b)),
                true,
                &AtomicBool::new(false)
            )
            .unwrap(),
            Streams::LineEndings
        );
    }

    /// A cancelled comparison stops between chunks, not at the end of a slow stream.
    #[test]
    fn stream_comparison_stops_when_cancelled() {
        struct Endless;
        impl std::io::Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'x');
                Ok(buf.len())
            }
        }
        let cancel = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            let got = compare_streams(Box::new(Endless), Box::new(Endless), false, &cancel);
            assert_eq!(got.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        });
    }
}
