//! Git revisions as read-only trees, read straight from the object database.
//!
//! No checkout happens. Every tree and blob entry carries its object id as a
//! [`QuickId`], so identical subtrees between two revisions are recognised
//! without walking them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::objs::tree::EntryKind as GitEntryKind;
use serde::Serialize;

use super::{Data, Entry, EntryKind, QuickId, Vfs, root_entry, split_parent};
use crate::{Error, Result};

static NEXT_REPO_ID: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// `gix::Repository` is not `Sync`; each worker thread keeps its own handle,
    /// until the last `GitRepo` it belongs to is dropped.
    static LOCAL_REPOS: RefCell<HashMap<usize, (Weak<()>, gix::Repository)>> = RefCell::new(HashMap::new());
}

/// A repository handle that can be shared between threads.
#[derive(Clone)]
pub struct GitRepo {
    id: usize,
    shared: gix::ThreadSafeRepository,
    /// Alive while any clone of this handle is: thread handles of dropped
    /// repositories are let go (they hold pack mappings and an object cache).
    alive: Arc<()>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefInfo {
    pub name: String,
    pub short_id: String,
    /// Time of the commit it points to, seconds since the Unix epoch (0 if none).
    pub time: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitInfo {
    pub id: String,
    pub short_id: String,
    pub summary: String,
    /// Commit time, seconds since the Unix epoch.
    pub time: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefList {
    pub head: Option<String>,
    pub branches: Vec<RefInfo>,
    pub remotes: Vec<RefInfo>,
    pub tags: Vec<RefInfo>,
    pub recent_commits: Vec<CommitInfo>,
}

/// What the index says about the working tree: see [`GitRepo::index_info`].
#[derive(Debug, Clone, Default)]
pub struct IndexInfo {
    /// Tracked paths, relative to the work tree.
    pub paths: Vec<String>,
    /// Regular files with their stat data as of `git add`, and their blob id.
    pub clean: HashMap<String, (IndexStat, ObjectId)>,
}

impl IndexInfo {
    /// The same, for the folder `prefix` (relative to the work tree) as the root.
    pub fn below(self, prefix: &str) -> IndexInfo {
        if prefix.is_empty() {
            return self;
        }
        let prefix = format!("{prefix}/");
        IndexInfo {
            paths: self.paths.into_iter().filter_map(|p| p.strip_prefix(&prefix).map(str::to_string)).collect(),
            clean: self
                .clean
                .into_iter()
                .filter_map(|(p, v)| p.strip_prefix(&prefix).map(|p| (p.to_string(), v)))
                .collect(),
        }
    }

    /// The blob id of the file at `rel` when its metadata still matches the index.
    pub fn clean_id(&self, rel: &str, meta: &std::fs::Metadata) -> Option<ObjectId> {
        let (stat, id) = self.clean.get(rel)?;
        stat.matches(meta).then_some(*id)
    }
}

/// The stat data Git keeps per index entry, as far as it tells a changed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexStat {
    mtime: (u32, u32),
    ctime: (u32, u32),
    ino: u32,
    size: u32,
}

impl IndexStat {
    /// Whether a file with this metadata is the file Git recorded (32-bit fields
    /// are compared truncated, as Git stores them).
    fn matches(&self, meta: &std::fs::Metadata) -> bool {
        if !meta.is_file() || meta.len() as u32 != self.size {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (meta.mtime() as u32, meta.mtime_nsec() as u32) == self.mtime
                && (meta.ctime() as u32, meta.ctime_nsec() as u32) == self.ctime
                && meta.ino() as u32 == self.ino
        }
        #[cfg(not(unix))]
        {
            let Ok(mtime) = meta.modified() else { return false };
            let mtime = mtime.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            (mtime.as_secs() as u32, mtime.subsec_nanos()) == self.mtime
        }
    }
}

/// Whether Git may store a working-tree file differently from its bytes on disk:
/// `core.autocrlf`, or a `text`, `eol`, `crlf`, `filter`, `working-tree-encoding` or
/// `ident` attribute in any attributes file that applies. This includes untracked
/// `.gitattributes` in directories containing tracked paths, plus the repository,
/// user and system attribute files. Unset attributes (`-text`, `binary`) convert nothing.
fn may_convert<'a>(repo: &gix::Repository, tracked: impl Iterator<Item = &'a gix::bstr::BStr>) -> bool {
    let config = repo.config_snapshot();
    let autocrlf = config.string("core.autocrlf").map(|v| v.to_string().to_ascii_lowercase());
    if autocrlf.is_some_and(|v| !matches!(v.as_str(), "false" | "no" | "off" | "0" | "")) {
        return true;
    }
    let mut files: Vec<PathBuf> = vec![repo.common_dir().join("info").join("attributes")];
    match config.trusted_path("core.attributesFile") {
        Ok(Some(path)) => files.push(path),
        // Configured but not usable: it may convert.
        Err(_) => return true,
        Ok(None) => files.extend(gix::path::env::xdg_config("attributes", &mut gix::path::env::var)),
    }
    if let Some(prefix) = gix::path::env::installation_config_prefix() {
        files.push(prefix.join("gitattributes"));
    }
    if files.iter().any(|path| attributes_file_may_convert(path, false)) {
        return true;
    }
    let Some(workdir) = repo.workdir() else { return false };
    let mut directories = HashSet::new();
    for path in tracked {
        let Ok(path) = gix::path::from_bstr(path) else { return true };
        // Git falls back to the index if a tracked attributes file is missing.
        if path.file_name().is_some_and(|name| name == ".gitattributes")
            && attributes_file_may_convert(&workdir.join(&path), true)
        {
            return true;
        }
        for dir in path.ancestors().skip(1) {
            if !directories.insert(dir.to_path_buf()) {
                break;
            }
        }
    }
    directories.iter().any(|dir| attributes_file_may_convert(&workdir.join(dir).join(".gitattributes"), false))
}

fn attributes_file_may_convert(path: &Path, fallback_to_index: bool) -> bool {
    match std::fs::read(path) {
        Ok(data) => attributes_convert(&String::from_utf8_lossy(&data)),
        Err(e) => fallback_to_index || e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Whether a `.gitattributes` text sets or defines any attribute that converts
/// file contents between the working tree and the repository.
fn attributes_convert(text: &str) -> bool {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).any(|line| {
        // The first word is the pattern, or the name of an `[attr]` macro.
        line.split_whitespace().skip(1).any(|attr| {
            if attr.starts_with(['-', '!']) {
                return false;
            }
            let name = attr.split_once('=').map_or(attr, |(name, _)| name);
            matches!(name, "text" | "eol" | "crlf" | "filter" | "working-tree-encoding" | "ident")
        })
    })
}

#[derive(Debug, Clone)]
pub struct ResolvedRev {
    pub commit: Option<CommitInfo>,
    pub tree: ObjectId,
}

impl GitRepo {
    /// Opens the repository containing `path` (discovering upwards).
    pub fn discover(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        // For a bare repository reached through `..`, the discovery takes the parent
        // folder for the repository; the resolved path has no such part.
        let has_parent = path.components().any(|c| c == std::path::Component::ParentDir);
        let resolved = has_parent.then(|| std::fs::canonicalize(path).ok()).flatten();
        let shared = gix::ThreadSafeRepository::discover(resolved.as_deref().unwrap_or(path)).map_err(Error::git)?;
        Ok(GitRepo { id: NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed), shared, alive: Arc::new(()) })
    }

    pub fn with<T>(&self, f: impl FnOnce(&gix::Repository) -> Result<T>) -> Result<T> {
        LOCAL_REPOS.with(|repos| {
            let mut repos = repos.borrow_mut();
            repos.retain(|_, (owner, _)| owner.strong_count() > 0);
            let (_, repo) = repos.entry(self.id).or_insert_with(|| {
                let mut repo = self.shared.to_thread_local();
                repo.object_cache_size_if_unset(16 * 1024 * 1024);
                (Arc::downgrade(&self.alive), repo)
            });
            f(repo)
        })
    }

    pub fn workdir(&self) -> Option<PathBuf> {
        self.shared.work_dir().map(Path::to_path_buf)
    }

    /// Paths of all files in the index (tracked files), relative to the worktree root.
    pub fn tracked_paths(&self) -> Result<Vec<String>> {
        self.with(|repo| {
            let index = match repo.open_index() {
                Ok(index) => index,
                // A fresh repository without an index tracks nothing yet.
                Err(_) if !repo.git_dir().join("index").exists() => return Ok(Vec::new()),
                Err(e) => return Err(Error::git(e)),
            };
            // A path that is not valid UTF-8 has no file in the walk to match.
            Ok(index.entries().iter().filter_map(|e| e.path(&index).to_str().ok().map(str::to_owned)).collect())
        })
    }

    /// The tracked files and, for each regular file the index records as it is on
    /// disk now (its stat data can say so), its blob id: like `git status`, a file
    /// whose stat data still matches its index entry has not changed since `git add`.
    pub fn index_info(&self) -> Result<IndexInfo> {
        let index_time = std::fs::metadata(self.git_dir().join("index")).and_then(|m| m.modified()).ok();
        self.with(|repo| {
            let index = match repo.open_index() {
                Ok(index) => index,
                Err(_) if !repo.git_dir().join("index").exists() => return Ok(IndexInfo::default()),
                Err(e) => return Err(Error::git(e)),
            };
            let mut info = IndexInfo { paths: Vec::with_capacity(index.entries().len()), ..Default::default() };
            // A blob id names the bytes after Git's clean conversion (line endings,
            // `working-tree-encoding`, filters, `ident`), not the bytes on disk. Where
            // any such conversion may apply, the id says nothing about the file.
            let converts = may_convert(repo, index.entries().iter().map(|e| e.path(&index)));
            let skip = gix::index::entry::Flags::ASSUME_VALID
                | gix::index::entry::Flags::SKIP_WORKTREE
                | gix::index::entry::Flags::INTENT_TO_ADD;
            for entry in index.entries() {
                let Ok(path) = entry.path(&index).to_str().map(str::to_owned) else {
                    continue;
                };
                let usable = !converts
                    && entry.stage() == gix::index::entry::Stage::Unconflicted
                    && !entry.flags.intersects(skip)
                    && matches!(entry.mode, gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE)
                    // Racily clean: written in the same moment as the index, it may have
                    // changed again without its stat data showing it.
                    && index_time.is_some_and(|t| {
                        let t = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                        (u64::from(entry.stat.mtime.secs), entry.stat.mtime.nsecs) < (t.as_secs(), t.subsec_nanos())
                    });
                if usable {
                    let s = &entry.stat;
                    let stat = IndexStat {
                        mtime: (s.mtime.secs, s.mtime.nsecs),
                        ctime: (s.ctime.secs, s.ctime.nsecs),
                        ino: s.ino,
                        size: s.size,
                    };
                    info.clean.insert(path.clone(), (stat, entry.id));
                }
                info.paths.push(path);
            }
            Ok(info)
        })
    }

    pub fn git_dir(&self) -> PathBuf {
        self.shared.git_dir().to_path_buf()
    }

    pub fn resolve(&self, rev: &str) -> Result<ResolvedRev> {
        self.with(|repo| {
            let id = repo.rev_parse_single(rev).map_err(|e| bad_revision(rev, e))?;
            let object = id.object().map_err(Error::git)?;
            match object.kind {
                gix::objs::Kind::Tree => Ok(ResolvedRev { commit: None, tree: object.id }),
                _ => {
                    let commit = object.peel_to_commit().map_err(Error::git)?;
                    let tree = commit.tree_id().map_err(Error::git)?.detach();
                    Ok(ResolvedRev { commit: Some(commit_info(&commit)), tree })
                }
            }
        })
    }

    /// The best common ancestor of two revisions.
    pub fn merge_base(&self, a: &str, b: &str) -> Result<String> {
        self.with(|repo| {
            let (a, b) = (commit_of(repo, a)?, commit_of(repo, b)?);
            let base = repo.merge_base(a, b).map_err(Error::git)?;
            base.map(|id| id.to_string()).ok_or_else(|| Error::Git("no common ancestor".into()))
        })
    }

    pub fn refs(&self, recent: usize) -> Result<RefList> {
        self.with(|repo| {
            let mut list = RefList {
                head: repo.head_name().ok().flatten().map(|n| n.shorten().to_string()),
                ..Default::default()
            };
            let platform = repo.references().map_err(Error::git)?;
            let collect = |iter: gix::reference::iter::Iter<'_, '_>| -> Vec<RefInfo> {
                let mut out: Vec<RefInfo> = iter
                    .filter_map(|r| r.ok())
                    .filter_map(|mut r| {
                        let name = r.name().shorten().to_string();
                        let id = r.peel_to_id().ok()?;
                        let time = id
                            .object()
                            .ok()
                            .and_then(|o| o.peel_to_commit().ok())
                            .and_then(|c| c.time().ok())
                            .map_or(0, |t| t.seconds);
                        Some(RefInfo { name, short_id: id.shorten_or_id().to_string(), time })
                    })
                    .filter(|r| !r.name.ends_with("/HEAD"))
                    .collect();
                out.sort_by(|a, b| a.name.cmp(&b.name));
                out
            };
            list.branches = collect(platform.local_branches().map_err(Error::git)?);
            list.remotes = collect(platform.remote_branches().map_err(Error::git)?);
            list.tags = collect(platform.tags().map_err(Error::git)?);
            if recent > 0
                && let Ok(head) = repo.head_id()
            {
                let walk = head.ancestors().all().map_err(Error::git)?;
                for info in walk.take(recent).filter_map(|i| i.ok()) {
                    if let Ok(commit) = repo.find_commit(info.id) {
                        list.recent_commits.push(commit_info(&commit));
                    }
                }
            }
            Ok(list)
        })
    }
}

/// A revision that names nothing, said without the parser's internals
/// (`delegate.traverse(NthAncestor(200)) failed`).
fn bad_revision(rev: &str, e: impl std::fmt::Display) -> Error {
    let text = e.to_string();
    let why = if ["NthAncestor", "NthParent", "navigation"].iter().any(|w| text.contains(w)) {
        "the history has no such ancestor or parent"
    } else {
        "no branch, tag or commit has that name"
    };
    Error::Git(format!("no revision \"{rev}\" in this repository: {why}"))
}

/// The commit a revision names, through annotated tags.
fn commit_of(repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
    let object = repo.rev_parse_single(rev).map_err(|e| bad_revision(rev, e))?.object().map_err(Error::git)?;
    Ok(object.peel_to_commit().map_err(Error::git)?.id)
}

impl GitRepo {
    /// The commits reachable from `rev` that changed the file at `path` (added,
    /// modified or deleted it), newest first. Renames are not followed. Stops after
    /// `limit` commits found or `scan` commits looked at.
    pub fn file_log(&self, rev: &str, path: &str, limit: usize, scan: usize) -> Result<Vec<CommitInfo>> {
        self.with(|repo| {
            let start = repo.find_commit(commit_of(repo, rev)?).map_err(Error::git)?.id();
            let entry_at = |id: gix::ObjectId| -> Option<gix::ObjectId> {
                let tree = repo.find_commit(id).ok()?.tree().ok()?;
                tree.lookup_entry_by_path(path).ok().flatten().map(|e| e.object_id())
            };
            let mut out = Vec::new();
            let walk = start.ancestors().all().map_err(Error::git)?;
            for info in walk.take(scan) {
                // A broken walk is an error, not a file without history.
                let info = info.map_err(Error::git)?;
                let here = entry_at(info.id);
                let parent = info.parent_ids().next().map(|p| entry_at(p.detach()));
                let changed = match parent {
                    Some(before) => before != here,
                    None => here.is_some(),
                };
                if changed && let Ok(commit) = repo.find_commit(info.id) {
                    out.push(commit_info(&commit));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            Ok(out)
        })
    }
}

fn commit_info(commit: &gix::Commit<'_>) -> CommitInfo {
    let summary = commit.message().map(|m| m.summary().to_str_lossy().into_owned()).unwrap_or_default();
    let time = commit.time().map(|t| t.seconds).unwrap_or(0);
    CommitInfo { id: commit.id.to_string(), short_id: commit.id().shorten_or_id().to_string(), summary, time }
}

/// One Git tree (usually the tree of a commit) as a read-only VFS.
pub struct GitTreeFs {
    repo: GitRepo,
    tree: ObjectId,
    label: String,
}

impl GitTreeFs {
    pub fn new(repo: GitRepo, tree: ObjectId, label: impl Into<String>) -> Self {
        GitTreeFs { repo, tree, label: label.into() }
    }

    fn tree_at<'r>(&self, repo: &'r gix::Repository, dir: &str) -> Result<gix::Tree<'r>> {
        crate::vfs::check_tree_rel(dir)?;
        let root = repo.find_tree(self.tree).map_err(Error::git)?;
        if dir.is_empty() {
            return Ok(root);
        }
        let entry =
            root.lookup_entry_by_path(dir).map_err(Error::git)?.ok_or_else(|| Error::NotFound(dir.to_string()))?;
        if !entry.mode().is_tree() {
            return Err(Error::NotFound(format!("{dir} is not a folder")));
        }
        repo.find_tree(entry.object_id()).map_err(Error::git)
    }
}

fn to_entry(repo: &gix::Repository, name: String, kind: GitEntryKind, oid: ObjectId) -> Result<Entry> {
    let mode = match kind {
        GitEntryKind::BlobExecutable => Some(0o755),
        GitEntryKind::Blob => Some(0o644),
        _ => None,
    };
    let (kind, size) = match kind {
        GitEntryKind::Tree => (EntryKind::Dir, 0),
        GitEntryKind::Commit => (EntryKind::Submodule, 0),
        GitEntryKind::Link => (EntryKind::Symlink, repo.find_header(oid).map_err(Error::git)?.size()),
        GitEntryKind::Blob | GitEntryKind::BlobExecutable => {
            (EntryKind::File, repo.find_header(oid).map_err(Error::git)?.size())
        }
    };
    Ok(Entry { name, kind, size, mtime: None, quick_id: Some(QuickId::GitOid(oid)), mode, ignored: false })
}

impl Vfs for GitTreeFs {
    fn label(&self) -> String {
        self.label.clone()
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        self.repo.with(|repo| {
            let tree = self.tree_at(repo, dir)?;
            let mut out = Vec::new();
            for entry in tree.iter() {
                let entry = entry.map_err(Error::git)?;
                let Ok(name) = entry.filename().to_str().map(str::to_owned) else {
                    return Err(unusable_name(&entry.filename().to_str_lossy()));
                };
                if !is_plain_name(&name) {
                    return Err(unsafe_name(&name));
                }
                out.push(to_entry(repo, name, entry.mode().kind(), entry.object_id())?);
            }
            Ok(out)
        })
    }

    fn stat(&self, path: &str) -> Result<Entry> {
        crate::vfs::check_tree_rel(path)?;
        if path.is_empty() {
            let mut root = root_entry();
            root.quick_id = Some(QuickId::GitOid(self.tree));
            return Ok(root);
        }
        self.repo.with(|repo| {
            let root = repo.find_tree(self.tree).map_err(Error::git)?;
            let entry = root
                .lookup_entry_by_path(path)
                .map_err(Error::git)?
                .ok_or_else(|| Error::NotFound(path.to_string()))?;
            let (_, name) = split_parent(path);
            to_entry(repo, name.to_string(), entry.mode().kind(), entry.object_id())
        })
    }

    fn read(&self, path: &str) -> Result<Data> {
        crate::vfs::check_tree_rel(path)?;
        self.repo.with(|repo| {
            let root = repo.find_tree(self.tree).map_err(Error::git)?;
            let entry = root
                .lookup_entry_by_path(path)
                .map_err(Error::git)?
                .ok_or_else(|| Error::NotFound(path.to_string()))?;
            if entry.mode().is_tree() || entry.mode().is_commit() {
                return Err(Error::NotFound(format!("{path} is not a file")));
            }
            let mut blob = repo.find_blob(entry.object_id()).map_err(Error::git)?;
            Ok(Data::from_vec(blob.take_data()))
        })
    }
}

/// The files staged in the index, as a read-only VFS: what `git commit` would
/// commit. Conflicted paths show their local version (stage 2).
pub struct GitIndexFs {
    repo: GitRepo,
    /// Per folder: name, kind and object id of each entry.
    dirs: HashMap<String, Vec<(String, GitEntryKind, ObjectId)>>,
    /// Folders that are not compared because of a name in them, with the reason.
    unusable: HashMap<String, String>,
    label: String,
}

impl GitIndexFs {
    pub fn new(repo: GitRepo, label: impl Into<String>) -> Result<Self> {
        let entries: Vec<(gix::bstr::BString, GitEntryKind, ObjectId)> = repo.with(|r| {
            let index = match r.open_index() {
                Ok(index) => index,
                Err(_) if !r.git_dir().join("index").exists() => return Ok(Vec::new()),
                Err(e) => return Err(Error::git(e)),
            };
            use gix::index::entry::{Mode, Stage};
            Ok(index
                .entries()
                .iter()
                .filter(|e| matches!(e.stage(), Stage::Unconflicted | Stage::Ours))
                .filter_map(|e| {
                    let kind = match e.mode {
                        Mode::FILE => GitEntryKind::Blob,
                        Mode::FILE_EXECUTABLE => GitEntryKind::BlobExecutable,
                        Mode::SYMLINK => GitEntryKind::Link,
                        Mode::COMMIT => GitEntryKind::Commit,
                        _ => return None,
                    };
                    Some((e.path(&index).to_owned(), kind, e.id))
                })
                .collect())
        })?;
        let mut dirs: HashMap<String, Vec<(String, GitEntryKind, ObjectId)>> = HashMap::new();
        let mut unusable = HashMap::new();
        dirs.insert(String::new(), Vec::new());
        for (path, kind, id) in entries {
            // Up to the first part that is not valid UTF-8: its folder is not compared.
            let mut parts = Vec::new();
            let mut bad = None;
            for part in path.split(|&b| b == b'/') {
                match std::str::from_utf8(part) {
                    Ok(part) => parts.push(part),
                    Err(_) => {
                        bad = Some(String::from_utf8_lossy(part).into_owned());
                        break;
                    }
                }
            }
            // Nor one with a part that cannot be a file's name.
            let bad = match parts.iter().position(|part| !is_plain_name(part)) {
                Some(at) => {
                    let name = parts[at].to_string();
                    parts.truncate(at);
                    Some(unsafe_name(&name))
                }
                None => bad.map(|name| unusable_name(&name)),
            };
            let name = match bad {
                Some(error) => {
                    parts.push("");
                    Some(error.to_string())
                }
                None => None,
            };
            // Folders on the way, each listed once in its parent.
            let mut parent = String::new();
            for part in &parts[..parts.len() - 1] {
                let dir = crate::vfs::join(&parent, part);
                if !dirs.contains_key(&dir) {
                    dirs.insert(dir.clone(), Vec::new());
                    dirs.entry(parent.clone()).or_default().push((
                        part.to_string(),
                        GitEntryKind::Tree,
                        ObjectId::null(gix::hash::Kind::Sha1),
                    ));
                }
                parent = dir;
            }
            match name {
                Some(name) => {
                    unusable.entry(parent).or_insert(name);
                }
                None => dirs.entry(parent).or_default().push((parts[parts.len() - 1].to_string(), kind, id)),
            }
        }
        Ok(GitIndexFs { repo, dirs, unusable, label: label.into() })
    }

    fn find(&self, path: &str) -> Result<(GitEntryKind, ObjectId)> {
        crate::vfs::check_tree_rel(path)?;
        let (parent, name) = split_parent(path);
        self.dirs
            .get(parent)
            .and_then(|list| list.iter().find(|(n, ..)| n == name))
            .map(|(_, kind, id)| (*kind, *id))
            .ok_or_else(|| Error::NotFound(path.to_string()))
    }

    fn entry(&self, repo: &gix::Repository, name: &str, kind: GitEntryKind, id: ObjectId) -> Result<Entry> {
        if kind == GitEntryKind::Tree {
            return Ok(Entry {
                name: name.to_string(),
                kind: EntryKind::Dir,
                size: 0,
                mtime: None,
                quick_id: None,
                mode: None,
                ignored: false,
            });
        }
        to_entry(repo, name.to_string(), kind, id)
    }
}

impl Vfs for GitIndexFs {
    fn label(&self) -> String {
        self.label.clone()
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        crate::vfs::check_tree_rel(dir)?;
        let list = self.dirs.get(dir).ok_or_else(|| Error::NotFound(dir.to_string()))?;
        if let Some(name) = self.unusable.get(dir) {
            return Err(Error::Unsupported(name.clone()));
        }
        self.repo.with(|repo| list.iter().map(|(name, kind, id)| self.entry(repo, name, *kind, *id)).collect())
    }

    fn stat(&self, path: &str) -> Result<Entry> {
        if path.is_empty() {
            return Ok(root_entry());
        }
        let (kind, id) = self.find(path)?;
        self.repo.with(|repo| self.entry(repo, split_parent(path).1, kind, id))
    }

    fn read(&self, path: &str) -> Result<Data> {
        let (kind, id) = self.find(path)?;
        if matches!(kind, GitEntryKind::Tree | GitEntryKind::Commit) {
            return Err(Error::NotFound(format!("{path} is not a file")));
        }
        self.repo.with(|repo| {
            let mut blob = repo.find_blob(id).map_err(Error::git)?;
            Ok(Data::from_vec(blob.take_data()))
        })
    }
}

/// Why a folder holding a name that is not valid UTF-8 is not compared: shown
/// with replacement characters, two such names could look like one, and a
/// changed file would hide behind an unchanged one.
fn unusable_name(name: &str) -> Error {
    Error::Unsupported(format!("holds a name that is not valid UTF-8 ({name}), so this folder is not compared"))
}

/// Whether an entry's name can be one part of a path. A hand-crafted tree can name
/// an entry `..` or `a/b`; Git itself refuses to check those out, and they must not
/// become path parts here. A `\` is an ordinary character of a name, except on
/// Windows, where it separates folders and Git refuses it as well.
fn is_plain_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains('/')
        && !(cfg!(windows) && (name.contains('\\') || crate::vfs::check_rel(name).is_err()))
}

/// Why a folder holding such a name is not compared: left out, a changed file
/// would go unseen.
fn unsafe_name(name: &str) -> Error {
    Error::Unsupported(format!(
        "holds a name that cannot be a file's name here ({name}), so this folder is not compared"
    ))
}

/// The Git blob id a file with this content would get, for comparing local files
/// against Git objects without reading the object.
pub fn blob_id(data: &[u8]) -> Option<ObjectId> {
    gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .args(["-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "init.defaultBranch=main"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn conversion_attributes() {
        for text in [
            "* text=auto",
            "*.txt eol=crlf",
            "*.c filter=lfs",
            "*.x working-tree-encoding=UTF-16",
            "*.c ident",
            "[attr]mine text",
            "x crlf",
        ] {
            assert!(attributes_convert(text), "{text}");
        }
        for text in
            ["", "# * text", "*.png binary", "*.png -text -diff", "*.txt !eol", "*.md diff=markdown linguist-vendored"]
        {
            assert!(!attributes_convert(text), "{text}");
        }
    }

    /// A repository with two commits and an annotated tag on the first.
    fn repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        if !git(d, &["init", "-q"]) {
            return None;
        }
        std::fs::write(d.join("file.txt"), "one\n").unwrap();
        assert!(git(d, &["add", "."]) && git(d, &["commit", "-qm", "first"]));
        assert!(git(d, &["tag", "-a", "annotated", "-m", "tag"]));
        std::fs::write(d.join("file.txt"), "two\n").unwrap();
        assert!(git(d, &["commit", "-qam", "second"]));
        Some(dir)
    }

    #[test]
    fn annotated_tags_work_like_their_commits() {
        let Some(dir) = repo() else { return };
        let repo = GitRepo::discover(dir.path()).unwrap();
        let first = repo.resolve("annotated").unwrap().commit.unwrap().id;
        assert_eq!(repo.merge_base("annotated", "main").unwrap(), first);
        let log = repo.file_log("annotated", "file.txt", 10, 100).unwrap();
        assert_eq!(log.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["first"]);
        assert_eq!(repo.file_log("main", "file.txt", 10, 100).unwrap().len(), 2);
    }

    #[test]
    fn dropped_repositories_release_their_thread_handles() {
        let Some(dir) = repo() else { return };
        let count = || LOCAL_REPOS.with(|r| r.borrow().len());
        let kept = GitRepo::discover(dir.path()).unwrap();
        kept.resolve("HEAD").unwrap();
        for _ in 0..20 {
            let repo = GitRepo::discover(dir.path()).unwrap();
            let clone = repo.clone();
            repo.resolve("HEAD").unwrap();
            drop(repo);
            clone.resolve("HEAD").unwrap();
        }
        kept.resolve("HEAD").unwrap();
        // The kept repository and at most the one dropped last.
        assert!(count() <= 2, "{}", count());
    }
}
