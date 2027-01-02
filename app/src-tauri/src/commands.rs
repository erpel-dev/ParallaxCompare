//! Commands invoked by the web UI. Heavy work runs on blocking worker threads;
//! results are kept here and the UI fetches only what is visible.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parallax_core::arxml_project;
use parallax_core::compare::{self, CompareOptions, Control, Excludes, Node, Summary};
use parallax_core::convert::{self, View, syntax};
use parallax_core::edit::{CopyChange, EditSession, Edited, Pos, Side};
use parallax_core::file_view::FULL_COMPARE_LIMIT;
use parallax_core::highlight::{self, DocHighlighter, ThemeKind};
use parallax_core::ops::Removal;
use parallax_core::progress::Progress;
use parallax_core::rows::{self, LineFocus, RowView};
use parallax_core::search::{self, SearchOptions, SearchResult};
use parallax_core::source::{Source, SourceInfo, SourceOptions, SourceSpec, open_pair};
use parallax_core::text::{self, LineEnding, TextDoc};
use parallax_core::textdiff::{self, DiffOptions, DiffStats, RowKind, Section};
use parallax_core::tree::{self, ViewNode};
use parallax_core::vfs::git::{GitRepo, RefList};
use parallax_core::vfs::{Change, Data, EntryKind, split_parent};
use parallax_core::watch::{Watcher, WriteGuard};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

pub(crate) type CmdResult<T> = Result<T, String>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    version: &'static str,
    revision: &'static str,
    os: &'static str,
    arch: &'static str,
    temp_dir: String,
}

#[tauri::command]
pub fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        revision: env!("PARALLAX_BUILD_REVISION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        temp_dir: std::env::temp_dir().to_string_lossy().into_owned(),
    }
}

pub(crate) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Paths from the web view must name entries inside the compared trees; the web
/// view runs with the app's rights, so this is the check that keeps a command from
/// reaching a file the user never opened.
fn check_paths(paths: &[String]) -> CmdResult<()> {
    paths.iter().try_for_each(|path| parallax_core::vfs::check_rel(path).map_err(err))
}

/// The same for paths that are written to or deleted: `""` is the compared root,
/// which is never the target of a copy or a delete.
fn check_writable_paths(paths: &[String]) -> CmdResult<()> {
    check_paths(paths)?;
    if paths.iter().any(String::is_empty) {
        return Err("The compared folder itself cannot be copied or deleted.".into());
    }
    Ok(())
}

/// What the command line asks for: two sources to compare (`git difftool`), a
/// merge (`git mergetool`), or the conflicted files of a repository.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum StartupRequest {
    #[serde(rename_all = "camelCase")]
    Compare { left: SourceSpec, right: SourceSpec, merge_base: bool },
    /// `--merge BASE LOCAL REMOTE --output MERGED`; the files stay in the backend.
    Merge {
        #[serde(skip)]
        args: crate::merge::MergeArgs,
    },
    /// One folder of a repository with conflicted files.
    Conflicts { dir: String },
}

/// Command-line intent only. Parsing this must never inspect files or repositories:
/// it runs before the window exists; resolving it runs on a blocking worker.
pub enum StartupArgs {
    Compare { left: String, right: String, merge_base: bool },
    Merge { args: crate::merge::MergeArgs },
    Conflicts { dir: String },
}

impl StartupArgs {
    pub fn from_args(args: impl Iterator<Item = String>) -> Option<Self> {
        let mut merge_base = false;
        let mut merge = false;
        let mut output: Option<String> = None;
        let mut paths = Vec::new();
        let mut args = args.peekable();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--merge-base" => merge_base = true,
                "--merge" => merge = true,
                "--output" | "-o" => output = args.next(),
                a if a.starts_with('-') => {}
                a => paths.push(a.to_string()),
            }
        }
        if merge {
            // Git passes $BASE empty when there is none (an add/add conflict).
            let [base, local, remote] = <[String; 3]>::try_from(paths).ok()?;
            let output = output.unwrap_or_else(|| local.clone());
            return Some(StartupArgs::Merge { args: crate::merge::MergeArgs { base, local, remote, output } });
        }
        match paths.as_slice() {
            [left, right] => Some(Self::Compare { left: left.clone(), right: right.clone(), merge_base }),
            [dir] => Some(Self::Conflicts { dir: dir.clone() }),
            _ => None,
        }
    }

    fn resolve(self) -> Option<StartupRequest> {
        match self {
            Self::Compare { left, right, merge_base } => Some(StartupRequest::Compare {
                left: SourceSpec::parse(&left),
                right: SourceSpec::parse(&right),
                merge_base,
            }),
            Self::Merge { args } => Some(StartupRequest::Merge { args }),
            Self::Conflicts { dir }
                if std::path::Path::new(&dir).is_dir()
                    && parallax_core::conflicts::repo_conflicts(std::path::Path::new(&dir))
                        .is_ok_and(|c| !c.files.is_empty()) =>
            {
                Some(StartupRequest::Conflicts { dir })
            }
            _ => None,
        }
    }
}

struct Session {
    left: Source,
    right: Source,
    control: Mutex<Arc<Control>>,
    /// The running copy or delete, for cancelling it.
    op: Mutex<Arc<Progress>>,
    /// Watches local sides for changes made outside the app.
    watcher: Mutex<Option<Watcher>>,
    /// The excludes of the last compare: changes there are not reported.
    excludes: Arc<RwLock<Excludes>>,
    exclude_patterns: Mutex<Vec<String>>,
    /// The result of the last finished compare, kept up to date by refreshes.
    /// The web view holds only the part of it that is shown (see [`tree`]).
    tree: Mutex<Option<Node>>,
    /// The running and the last finished compare of its ARXML files as one model, with
    /// the id its elements are asked for by.
    arxml_control: Mutex<Arc<Control>>,
    arxml: Mutex<Option<(u64, Arc<arxml_project::Project>)>>,
}

impl Session {
    /// Marks `paths` as written by the app, so the watcher does not report them back.
    fn writing(&self, paths: &[String]) -> Option<WriteGuard> {
        self.watcher.lock().as_ref().map(|w| w.writing(paths))
    }
}

struct FileDiff {
    session_id: u64,
    session: Arc<Session>,
    path: String,
    edit: EditSession,
    syntax: Option<String>,
    highlighters: Option<(ThemeKind, DocHighlighter, DocHighlighter)>,
    /// Per side: the text can be edited and saved back.
    editable: [bool; 2],
    /// Per side: the file exists (a missing side is created on save).
    exists: [bool; 2],
    /// The view shown; for a converted view that can be saved, the file's
    /// bytes per side, which saving applies the edited text to.
    view: View,
    data: [Option<Data>; 2],
    /// Per editable side: a hash of the file as it was read or last saved, so a save
    /// notices that another program changed it in the meantime.
    on_disk: [Option<u64>; 2],
    /// Per side: the file's size as it was read or last saved.
    sizes: [u64; 2],
    /// Per side: the format the edited text has to keep (XML, JSON …), and
    /// whether the text was well-formed as read or last saved. Only edits that
    /// break a well-formed file are reported.
    checks: [Option<syntax::Format>; 2],
    well_formed: [bool; 2],
}

impl FileDiff {
    /// What the edits made of a side that was well-formed, if it no longer is.
    fn problem(&self, side: Side) -> Option<syntax::Problem> {
        let i = side as usize;
        let format = self.checks[i]?;
        let text = &self.edit.doc(side).text;
        if !self.well_formed[i] || !self.edit.is_dirty(side) || text.len() > syntax::MAX_CHECKED {
            return None;
        }
        syntax::check(format, text)
    }
    fn source(&self, side: Side) -> &Source {
        match side {
            Side::Left => &self.session.left,
            Side::Right => &self.session.right,
        }
    }

    /// Highlighting is stale from the edited line on.
    fn edited(&mut self, edited: Edited) {
        if let Some((_, left, right)) = &mut self.highlighters {
            match edited.side {
                Side::Left => left.invalidate_from(edited.line),
                Side::Right => right.invalidate_from(edited.line),
            }
        }
    }
}

pub struct AppState {
    startup: Mutex<Option<StartupArgs>>,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    diffs: Mutex<HashMap<u64, Arc<Mutex<FileDiff>>>>,
    pub(crate) merges: Mutex<HashMap<u64, Arc<Mutex<crate::merge::MergeTab>>>>,
    /// The merge given on the command line (`git mergetool`), until it is opened.
    pub(crate) startup_merge: Mutex<Option<crate::merge::MergeArgs>>,
    /// Exit status of the process: for a `git mergetool` merge, 0 only once the
    /// result was saved without conflicts.
    pub(crate) exit_code: std::sync::atomic::AtomicI32,
    next_id: AtomicU64,
}

impl AppState {
    pub fn new(startup: Option<StartupArgs>) -> Self {
        let merge = match &startup {
            Some(StartupArgs::Merge { args }) => Some(args.clone()),
            _ => None,
        };
        AppState {
            exit_code: std::sync::atomic::AtomicI32::new(if merge.is_some() { 1 } else { 0 }),
            startup_merge: Mutex::new(merge),
            startup: Mutex::new(startup),
            sessions: Mutex::new(HashMap::new()),
            diffs: Mutex::new(HashMap::new()),
            merges: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.exit_code.load(Ordering::Relaxed)
    }

    pub(crate) fn id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn session(&self, id: u64) -> CmdResult<Arc<Session>> {
        self.sessions.lock().get(&id).cloned().ok_or_else(|| "comparison was closed".to_string())
    }

    fn diff(&self, id: u64) -> CmdResult<Arc<Mutex<FileDiff>>> {
        self.diffs.lock().get(&id).cloned().ok_or_else(|| "file comparison was closed".to_string())
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> CmdResult<T> + Send + 'static) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

#[tauri::command]
pub async fn startup_request(state: State<'_, AppState>) -> CmdResult<Option<StartupRequest>> {
    let args = state.startup.lock().take();
    blocking(move || Ok(args.and_then(StartupArgs::resolve))).await
}

/// Reads a path typed into a path bar: `repo@rev:sub` is a Git revision. A web
/// link may ask the server for its branch names, so this runs off the main thread.
#[tauri::command]
pub async fn parse_source(text: String) -> CmdResult<SourceSpec> {
    blocking(move || Ok(SourceSpec::parse(&text))).await
}

#[tauri::command]
pub async fn preview_source(
    text: String,
    spec: Option<SourceSpec>,
) -> CmdResult<parallax_core::source_preview::SourcePreview> {
    blocking(move || {
        Ok(spec
            .map_or_else(|| parallax_core::source_preview::inspect(&text), parallax_core::source_preview::inspect_spec))
    })
    .await
}

#[tauri::command]
pub async fn resolve_pull_request(url: String) -> CmdResult<parallax_core::pull_request::PullRequestComparison> {
    blocking(move || parallax_core::pull_request::resolve(&url).map_err(err)).await
}

/// Whether git and gh work for a pull request URL, shown before it is resolved.
#[tauri::command]
pub async fn pull_request_tools(url: String) -> CmdResult<parallax_core::pull_request::Tools> {
    blocking(move || parallax_core::pull_request::tools(&url).map_err(err)).await
}

/// Opens a link or file with the system's default app. Inside an AppImage the
/// opener is started without the app's own libraries, which would break the
/// browser or file manager it starts (see `parallax_core::process::command`).
#[allow(clippy::disallowed_methods)] // the one place links and files are opened
fn open_with_system(target: &str, path: bool) -> CmdResult<()> {
    #[cfg(target_os = "linux")]
    if parallax_core::process::bundle_dir().is_some() {
        use std::process::Stdio;
        let mut child = parallax_core::process::command("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("xdg-open could not be run: {e}"))?;
        // xdg-open hands over and exits; reap it so it does not linger.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }
    if path {
        tauri_plugin_opener::open_path(target, None::<&str>).map_err(err)
    } else {
        tauri_plugin_opener::open_url(target, None::<&str>).map_err(err)
    }
}

/// The comments, reviews and CI findings of a pull request, for the head it was
/// compared at. Read only when a pull request comparison asks for it.
#[tauri::command]
pub async fn pull_request_conversation(
    url: String,
    head: String,
) -> CmdResult<parallax_core::pull_request::Conversation> {
    blocking(move || parallax_core::pull_request::conversation(&url, &head).map_err(err)).await
}

/// CI data can finish or fail independently of comments.
#[tauri::command]
pub async fn pull_request_checks(url: String, head: String) -> CmdResult<parallax_core::pull_request::CheckDetails> {
    blocking(move || parallax_core::pull_request::check_details(&url, &head).map_err(err)).await
}
#[tauri::command]
pub async fn pull_request_files(url: String) -> CmdResult<parallax_core::pull_request::FileDetails> {
    blocking(move || parallax_core::pull_request::file_details(&url).map_err(err)).await
}

/// Changes a pull request's conversation: a reply, a comment, resolving, editing or
/// deleting a comment, or the viewer's pending review. Only on an explicit click.
#[tauri::command]
pub async fn pull_request_write(url: String, change: parallax_core::pull_request::Write) -> CmdResult<()> {
    blocking(move || parallax_core::pull_request::write(&url, change).map_err(err)).await
}

/// Opens a link of a pull request's conversation in the browser: HTTPS links on
/// the pull request's own host only, so text in a comment cannot open anything else.
#[tauri::command]
pub async fn open_pull_request_link(url: String, link: String) -> CmdResult<()> {
    if !parallax_core::pull_request::link_allowed(&url, &link) {
        return Err(format!("only links on the pull request's GitHub host are opened here: {link}"));
    }
    blocking(move || open_with_system(&link, false)).await
}

/// Opens the pull request's *Files changed* page at lines of a file, where GitHub
/// offers to comment on them. Lines are 1-based; `side` is `left` or `right`.
#[tauri::command]
pub async fn open_pull_request_lines(url: String, path: String, side: String, start: u32, end: u32) -> CmdResult<()> {
    let link = parallax_core::pull_request::line_link(&url, &path, &side, start, end).map_err(err)?;
    blocking(move || open_with_system(&link, false)).await
}

/// The rows that show the given 0-based lines of one side of a file comparison.
#[tauri::command]
pub async fn rows_of_lines(state: State<'_, AppState>, id: u64, side: Side, lines: Vec<u32>) -> CmdResult<Vec<u32>> {
    let diff = state.diff(id)?;
    blocking(move || {
        let fd = diff.lock();
        let len = fd.edit.doc(side).len();
        Ok(lines.iter().map(|&l| fd.edit.row_of_line(side, (l as usize).min(len.saturating_sub(1)))).collect())
    })
    .await
}

/// The source of the entry at `rel` on one side of a comparison, so a file opened
/// from a folder comparison can be compared on its own.
#[tauri::command]
pub async fn side_source(state: State<'_, AppState>, id: u64, left: bool, rel: String) -> CmdResult<SourceSpec> {
    let session = state.session(id)?;
    blocking(move || {
        let side = if left { &session.left } else { &session.right };
        side.spec.child(&rel).map_err(err)
    })
    .await
}

/// Completions for a path being typed in a path field.
#[tauri::command]
pub async fn complete_path(text: String) -> CmdResult<Vec<parallax_core::source::Completion>> {
    blocking(move || Ok(parallax_core::source::complete(&text, 40))).await
}

/// The versions a side in a Git repository can be switched to.
#[tauri::command]
pub async fn side_versions(spec: SourceSpec) -> CmdResult<parallax_core::versions::Versions> {
    blocking(move || parallax_core::versions::versions(&spec).map_err(err)).await
}

/// The side `spec` as of another version, at the same path in its repository.
#[tauri::command]
pub async fn version_spec(spec: SourceSpec, version: parallax_core::versions::Version) -> CmdResult<SourceSpec> {
    blocking(move || parallax_core::versions::with_version(&spec, &version).map_err(err)).await
}

/// How many tracked files of a working tree have changes, if Git says so in time.
#[tauri::command]
pub async fn changed_files(repo: String, path: Option<String>) -> CmdResult<Option<u32>> {
    blocking(move || Ok(parallax_core::versions::changed_files(&repo, path.as_deref()))).await
}

/// Fetches the remotes of a repository, on request.
#[tauri::command]
pub async fn git_fetch(repo: String) -> CmdResult<()> {
    blocking(move || parallax_core::versions::fetch(&repo).map_err(err)).await
}

/// The short id of the commit both revisions descend from.
#[tauri::command]
pub async fn git_merge_base(repo: String, a: String, b: String) -> CmdResult<String> {
    blocking(move || parallax_core::versions::merge_base(&repo, &a, &b).map_err(err)).await
}

/// The folder containing a source, for comparing one level up.
#[tauri::command]
pub async fn source_parent(spec: SourceSpec) -> CmdResult<Option<SourceSpec>> {
    blocking(move || Ok(spec.parent())).await
}

/// Opens a source with the system's default app, or with `reveal` shows it in the
/// file manager (for a path inside an archive: the archive).
#[tauri::command]
pub async fn open_source(spec: SourceSpec, reveal: bool) -> CmdResult<()> {
    blocking(move || {
        if reveal {
            let path =
                spec.container_path().ok_or("only files and folders on disk can be shown in the file manager")?;
            tauri_plugin_opener::reveal_item_in_dir(path).map_err(err)
        } else {
            let path = spec.disk_path().ok_or("only files and folders on disk can be opened in another app")?;
            open_with_system(&path.to_string_lossy(), true)
        }
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileHistory {
    /// The file in the working tree, when the repository has one.
    worktree: Option<SourceSpec>,
    /// Each commit that changed the file, newest first, with the file as of that commit.
    commits: Vec<HistoryEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    #[serde(flatten)]
    commit: parallax_core::vfs::git::CommitInfo,
    spec: SourceSpec,
}

/// The commits that changed the file a source points to, starting from its
/// revision (or HEAD for a file in the working tree).
#[tauri::command]
pub async fn file_history(spec: SourceSpec) -> CmdResult<FileHistory> {
    blocking(move || {
        let at = spec.git_location().map_err(err)?;
        let git = GitRepo::discover(&at.repo).map_err(err)?;
        // History of the branch or tag the side is on; for a commit picked from the
        // history, or the working tree, of HEAD, so newer commits stay listed.
        let refs = git.refs(0).map_err(err)?;
        let named = |rev: &str| refs.branches.iter().chain(&refs.tags).chain(&refs.remotes).any(|r| r.name == rev);
        let start = at.rev.as_deref().filter(|r| named(r)).unwrap_or("HEAD");
        let commits = git.file_log(start, &at.path, 300, 50_000).map_err(err)?;
        let worktree = git.workdir().map(|w| SourceSpec::Local { path: w.join(&at.path).display().to_string() });
        let commits = commits
            .into_iter()
            .map(|commit| {
                let spec = SourceSpec::GitRev {
                    repo: at.repo.clone(),
                    rev: commit.short_id.clone(),
                    subpath: at.path.clone(),
                };
                HistoryEntry { commit, spec }
            })
            .collect();
        Ok(FileHistory { worktree, commits })
    })
    .await
}

#[tauri::command]
pub async fn git_refs(repo: String) -> CmdResult<RefList> {
    blocking(move || {
        if parallax_core::remote::is_remote(&repo) {
            return parallax_core::remote::ref_list(&repo).map_err(err);
        }
        GitRepo::discover(&repo).and_then(|r| r.refs(40)).map_err(err)
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    id: u64,
    left: SourceInfo,
    right: SourceInfo,
    /// Both roots are files: show a text compare instead of a folder compare.
    is_file: bool,
}

#[tauri::command]
pub async fn open_session(
    app: AppHandle,
    state: State<'_, AppState>,
    left: SourceSpec,
    right: SourceSpec,
    options: SourceOptions,
    merge_base: bool,
) -> CmdResult<SessionInfo> {
    let (l, r) = blocking(move || open_pair(&left, &right, options, merge_base).map_err(err)).await?;
    let (lf, rf) = (l.is_file().map_err(err)?, r.is_file().map_err(err)?);
    if lf != rf {
        return Err("cannot compare a file with a folder".into());
    }
    let id = state.id();
    let info = SessionInfo { id, left: l.info.clone(), right: r.info.clone(), is_file: lf };
    let excludes = Excludes::new(&CompareOptions::default().excludes).map_err(err)?;
    let session = Arc::new(Session {
        left: l,
        right: r,
        control: Mutex::default(),
        op: Mutex::default(),
        watcher: Mutex::default(),
        excludes: Arc::new(RwLock::new(excludes)),
        exclude_patterns: Mutex::new(CompareOptions::default().excludes),
        tree: Mutex::default(),
        arxml_control: Mutex::default(),
        arxml: Mutex::default(),
    });
    state.sessions.lock().insert(id, session.clone());
    start_watching(app, id, &session);
    Ok(info)
}

/// Starts watching the local sides in the background: on a large tree, setting up
/// the watches takes a moment, and the comparison need not wait for it.
fn start_watching(app: AppHandle, id: u64, session: &Arc<Session>) {
    let roots = [session.left.watch.clone(), session.right.watch.clone()];
    if roots.iter().all(Option::is_none) {
        return;
    }
    let weak = Arc::downgrade(session);
    let excludes = session.excludes.clone();
    std::thread::spawn(move || {
        let ignore = Arc::new(move |rel: &str| excludes.read().covers(rel));
        let watched = weak.clone();
        let emit = move |batch: parallax_core::watch::Batch| {
            if let Some(session) = watched.upgrade() {
                for source in [&session.left, &session.right] {
                    if batch.full {
                        source.vfs.changed(&source.path(""));
                    } else {
                        for path in &batch.paths {
                            source.vfs.changed(&source.path(path));
                        }
                    }
                }
            }
            let changed = PathsChanged { session: id, paths: batch.paths, full: batch.full, origin: None };
            let _ = app.emit("paths-changed", changed);
        };
        match Watcher::new(&roots, ignore, emit) {
            Ok(watcher) => {
                // The session may have been closed meanwhile.
                if let Some(session) = weak.upgrade() {
                    *session.watcher.lock() = Some(watcher);
                }
            }
            // Watching is a convenience: without it, F5 still compares again.
            Err(e) => eprintln!("not watching for changes: {e}"),
        }
    });
}

/// Commands without `async` run on the main thread, where any delay freezes the
/// window; closing frees a lot (watches on a big tree, the opened sources), so
/// it happens on a worker thread.
#[tauri::command]
pub async fn close_session(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    let session = state.sessions.lock().remove(&id);
    if let Some(session) = session {
        session.control.lock().cancel.store(true, Ordering::Relaxed);
        session.arxml_control.lock().cancel.store(true, Ordering::Relaxed);
        blocking(move || {
            session.watcher.lock().take();
            drop(session);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompareProgress {
    session: u64,
    run_id: u32,
    files: u64,
    /// Files found so far in the folders listed.
    listed: u64,
    /// What is known of the result so far, since the last progress event.
    #[serde(skip_serializing_if = "Option::is_none")]
    partial: Option<compare::Partial>,
    /// Slow work going on now, such as "Decompressing release.7z".
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<String>,
}

const PREVIEW_LIMIT: u64 = 4096;

fn preview_ready(entries: u64, elapsed: Duration) -> bool {
    entries < 512 || elapsed >= Duration::from_millis(360)
}

fn report_progress(
    control: &Control,
    stopped: std::sync::mpsc::Receiver<()>,
    mut emit: impl FnMut(Option<compare::Partial>),
) {
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError};

    let start = std::time::Instant::now();
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(120)) {
        // Keep counters live without rendering large previews for fast comparisons.
        let ready = preview_ready(control.preview_entries(), start.elapsed());
        let partial = if ready { control.take_partial() } else { None };
        if stopped.try_recv() != Err(TryRecvError::Empty) {
            if control.cancel.load(Ordering::Relaxed) && partial.is_some() {
                emit(partial);
            }
            break;
        }
        emit(partial);
    }
    // Cancellation keeps the preview, including listings held back during startup.
    if control.cancel.load(Ordering::Relaxed)
        && let Some(partial) = control.take_partial()
    {
        emit(Some(partial));
    }
}

#[tauri::command]
pub async fn run_compare(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    options: CompareOptions,
    invalidate: bool,
    run_id: u32,
) -> CmdResult<ViewResult> {
    let session = state.session(id)?;
    if *session.exclude_patterns.lock() != options.excludes
        && let Ok(excludes) = Excludes::new(&options.excludes)
    {
        *session.excludes.write() = excludes;
        *session.exclude_patterns.lock() = options.excludes.clone();
        // On Linux, which folders are watched depends on the excludes.
        start_watching(app.clone(), id, &session);
    }
    // Refresh keeps the previous tree on screen until its replacement arrives.
    let control = if invalidate { Control::default() } else { Control::with_partial_limit(PREVIEW_LIMIT) };
    let control = Arc::new(control);
    // Until this compare is done there is no result to answer from: what the
    // view asks for meanwhile is compared on the spot.
    *session.tree.lock() = None;
    {
        let mut slot = session.control.lock();
        slot.cancel.store(true, Ordering::Relaxed);
        *slot = control.clone();
    }
    let (stop, stopped) = std::sync::mpsc::channel();
    let reporter = {
        let control = control.clone();
        std::thread::spawn(move || {
            report_progress(&control, stopped, |partial| {
                let progress = CompareProgress {
                    session: id,
                    run_id,
                    files: control.files_done.load(Ordering::Relaxed),
                    listed: control.files_listed.load(Ordering::Relaxed),
                    partial,
                    activity: parallax_core::activity::current(),
                };
                let _ = app.emit("compare-progress", progress);
            });
        })
    };
    blocking(move || {
        // A refresh: archives and folder snapshots may be out of date.
        if invalidate {
            session.left.vfs.changed(&session.left.path(""));
            session.right.vfs.changed(&session.right.path(""));
        }
        let result = compare::compare(&session.left, &session.right, &options, &control);
        drop(stop);
        if matches!(&result, Err(parallax_core::Error::Cancelled)) {
            // Queue the last preview before the UI freezes the cancelled tree.
            let _ = reporter.join();
        }
        let result = result.map_err(err)?;
        let _preparing = parallax_core::activity::begin("Preparing the result");
        let view = ViewResult {
            root: tree::view(&result.root, false),
            summary: result.summary,
            arxml: arxml_project::any_in(&result.root),
        };
        *session.tree.lock() = Some(result.root);
        Ok(view)
    })
    .await
}

/// A compare result as the web view gets it: identical folders come without
/// their entries, which [`expand`] hands out when they are opened.
#[derive(Serialize)]
pub struct ViewResult {
    root: ViewNode,
    summary: Summary,
    /// There are ARXML files, which can be compared as one model.
    arxml: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArxmlProgress {
    session: u64,
    files: u64,
    listed: u64,
}

#[derive(Serialize)]
pub struct ArxmlProjectView {
    /// For [`open_arxml_element`]: elements are named by their place in this result.
    id: u64,
    #[serde(flatten, serialize_with = "shared")]
    project: Arc<arxml_project::Project>,
    #[serde(rename = "sameModel")]
    same_model: bool,
}

fn shared<S: serde::Serializer>(value: &Arc<impl Serialize>, out: S) -> Result<S::Ok, S::Error> {
    value.as_ref().serialize(out)
}

/// Compares the models that the ARXML files of both sides describe, element by element.
#[tauri::command]
pub async fn compare_arxml_project(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    options: CompareOptions,
    invalidate: bool,
) -> CmdResult<ArxmlProjectView> {
    let session = state.session(id)?;
    let project_id = state.id();
    let control = Arc::new(Control::default());
    std::mem::replace(&mut *session.arxml_control.lock(), control.clone()).cancel.store(true, Ordering::Relaxed);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let counted = control.clone();
    std::thread::spawn(move || {
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(150)) {
            let progress = ArxmlProgress {
                session: id,
                files: counted.files_done.load(Ordering::Relaxed),
                listed: counted.files_listed.load(Ordering::Relaxed),
            };
            let _ = app.emit("arxml-progress", progress);
        }
    });
    blocking(move || {
        if invalidate {
            session.left.vfs.changed(&session.left.path(""));
            session.right.vfs.changed(&session.right.path(""));
        }
        let project = arxml_project::compare(&session.left, &session.right, &options, false, &control);
        drop(stop);
        let project = Arc::new(project.map_err(err)?);
        // Check for cancellation under the result lock so an old worker cannot
        // publish after close or overwrite a newer result.
        let previous = {
            let mut slot = session.arxml.lock();
            if control.cancel.load(Ordering::Relaxed) {
                return Err(err(parallax_core::Error::Cancelled));
            }
            slot.replace((project_id, project.clone()))
        };
        drop(previous);
        Ok(ArxmlProjectView { id: project_id, same_model: project.same_model(), project })
    })
    .await
}

/// Stops the compare of ARXML files and lets go of its result.
#[tauri::command]
pub async fn close_arxml_project(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    let Ok(session) = state.session(id) else { return Ok(()) };
    // Detach the result before yielding. The tab may be reopened while the
    // blocking pool is busy, in which case its new result must stay available.
    let previous = {
        let control = session.arxml_control.lock();
        control.cancel.store(true, Ordering::Relaxed);
        session.arxml.lock().take()
    };
    blocking(move || {
        drop(previous);
        Ok(())
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArxmlElementDiff {
    /// A file comparison as [`file_rows`] and [`close_file_diff`] take it.
    id: u64,
    rows: u32,
    row_runs: Vec<RowRun>,
    stats: DiffStats,
}

/// Both sides of one element of an ARXML project, as read-only rows.
#[tauri::command]
pub async fn open_arxml_element(
    state: State<'_, AppState>,
    id: u64,
    project: u64,
    index: usize,
) -> CmdResult<ArxmlElementDiff> {
    let session = state.session(id)?;
    let result = session.arxml.lock().as_ref().filter(|(p, _)| *p == project).map(|(_, p)| p.clone());
    let result = result.ok_or("The ARXML project was compared again.")?;
    let (info, diff) = blocking(move || {
        let element = result.elements.get(index).ok_or("There is no such element.")?;
        let texts = [element.text(0), element.text(1)];
        let exists = [texts[0].is_some(), texts[1].is_some()];
        let [left, right] = texts.map(|t| text::decode(t.unwrap_or_default().as_bytes()));
        let edit = EditSession::new(left, right, DiffOptions { outline: true, ..Default::default() });
        let diff = edit.diff();
        let info = ArxmlElementDiff {
            id: 0,
            rows: diff.rows.len() as u32,
            row_runs: row_runs(&diff.rows),
            stats: diff.stats.clone(),
        };
        let diff = FileDiff {
            session_id: id,
            session: session.clone(),
            path: String::new(),
            edit,
            syntax: Some("YAML".into()),
            highlighters: None,
            editable: [false, false],
            exists,
            view: View::ArxmlStructure,
            data: [None, None],
            on_disk: [None, None],
            sizes: [0, 0],
            checks: [None, None],
            well_formed: [false, false],
        };
        Ok((info, diff))
    })
    .await?;
    let diff_id = state.id();
    state.diffs.lock().insert(diff_id, Arc::new(Mutex::new(diff)));
    Ok(ArxmlElementDiff { id: diff_id, ..info })
}

/// The row of a file comparison that shows an element of an ARXML project, on the right
/// if it is there: `paths` are its AUTOSAR paths on both sides.
#[tauri::command]
pub async fn locate_arxml_element(
    state: State<'_, AppState>,
    id: u64,
    paths: [Option<String>; 2],
    tag: String,
) -> CmdResult<Option<u32>> {
    let diff = state.diff(id)?;
    blocking(move || {
        let fd = diff.lock();
        Ok(SIDES.into_iter().rev().find_map(|side| {
            let line = convert::locate_arxml(&fd.edit.doc(side).text, paths[side as usize].as_ref()?, &tag)?;
            Some(fd.edit.row_of_line(side, line))
        }))
    })
    .await
}

/// Writes the result of an ARXML project comparison to a file, in the format that its
/// ending names. With `fresh`, a file that is there already is left alone: nobody was
/// asked about it.
#[tauri::command]
pub async fn save_arxml_report(
    state: State<'_, AppState>,
    id: u64,
    project: u64,
    path: String,
    fresh: bool,
    options: CompareOptions,
) -> CmdResult<()> {
    use arxml_project::report;
    let session = state.session(id)?;
    let result = session.arxml.lock().as_ref().filter(|(p, _)| *p == project).map(|(_, p)| p.clone());
    let result = result.ok_or("The ARXML project was compared again.")?;
    blocking(move || {
        let format = report::Format::of(&path).ok_or("A report is a .html or a .csv file.")?;
        let names = [session.left.info.label(), session.right.info.label()];
        let text = report::write(&result, [&names[0], &names[1]], &options.arxml.describe(), format);
        report::save(path.as_ref(), &text, fresh).map_err(|e| format!("{path}: {e}"))
    })
    .await
}

#[tauri::command]
pub fn cancel_compare(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    state.session(id)?.control.lock().cancel.store(true, Ordering::Relaxed);
    Ok(())
}

/// The entries of the folder at `path`: from the kept result, or compared now
/// when the folder was not walked (identical by Git tree id, or a closed
/// archive). With `deep`, everything below it, for views that show all files.
#[tauri::command]
pub async fn expand(
    state: State<'_, AppState>,
    id: u64,
    path: String,
    options: CompareOptions,
    deep: Option<bool>,
) -> CmdResult<ViewNode> {
    check_paths(std::slice::from_ref(&path))?;
    let session = state.session(id)?;
    let deep = deep.unwrap_or(false);
    blocking(move || {
        let walk = |path: &str| {
            compare::compare_path(&session.left, &session.right, path, &options, &Control::default())
                .map(|r| r.root)
                .map_err(err)
        };
        // What was not walked at or below the path, when all of it is wanted.
        let pending = match session.tree.lock().as_ref() {
            Some(root) => match tree::find(root, &path) {
                Some(_) if deep => tree::unwalked(root, &path),
                Some(node) if node.unexpanded() => vec![path.clone()],
                Some(_) => Vec::new(),
                // Not in the kept result (a compare is running, or it is new): as before.
                None => return walk(&path).map(|node| tree::view(&node, deep)),
            },
            None => return walk(&path).map(|node| tree::view(&node, deep)),
        };
        let mut pending = pending;
        // Folders that were not walked can hold more of them.
        while let Some(at) = pending.pop() {
            let fresh = walk(&at)?;
            let mut slot = session.tree.lock();
            let Some(root) = slot.as_mut() else { break };
            tree::replace(root, &at, Some(fresh));
            if deep {
                pending.extend(tree::unwalked(root, &at));
            }
        }
        let slot = session.tree.lock();
        match slot.as_ref().and_then(|root| tree::find(root, &path)) {
            Some(node) => Ok(tree::view(node, deep)),
            None => Err(format!("not found: {path}")),
        }
    })
    .await
}

/// The result of a copy or delete: the refreshed rows, also after a failure or a
/// cancel, since part of the work may be done.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpResult {
    /// Per path: the node, or `None` when it is gone from both sides.
    nodes: Vec<Option<ViewNode>>,
    error: Option<String>,
    /// Paths that could not be moved to the trash and are still there.
    not_trashed: Vec<String>,
}

// One folder tab can issue several writes in sequence. Events from
// the previous write may arrive after its command has returned.
#[derive(Clone, Copy, Serialize, serde::Deserialize)]
pub struct Operation {
    session: u64,
    sequence: u64,
}

#[derive(Clone, Serialize)]
struct OpProgress {
    #[serde(flatten)]
    operation: Operation,
    done: u64,
    total: u64,
}

/// Runs a copy or delete with progress events and a cancel handle.
async fn run_op(
    app: AppHandle,
    operation: Operation,
    session: Arc<Session>,
    paths: Vec<String>,
    options: CompareOptions,
    op: impl FnOnce(&Session, &[String], &Progress) -> parallax_core::Result<Vec<String>> + Send + 'static,
) -> CmdResult<OpResult> {
    let progress = Arc::new(Progress::default());
    *session.op.lock() = progress.clone();
    let done = Arc::new(AtomicBool::new(false));
    {
        let (done, progress, app) = (done.clone(), progress.clone(), app.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(150));
                let (d, t) = (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
                let _ = app.emit("op-progress", OpProgress { operation, done: d, total: t.max(d) });
            }
        });
    }
    let result = blocking(move || {
        let guard = session.writing(&paths);
        let outcome = op(&session, &paths, &progress);
        drop(guard);
        if outcome.is_ok() {
            let _ = app.emit("op-checking", operation);
        }
        let (error, not_trashed) = match outcome {
            Ok(not_trashed) => (None, not_trashed),
            Err(e) => (Some(err(e)), Vec::new()),
        };
        Ok(OpResult { nodes: refresh(&session, &paths, &options), error, not_trashed })
    })
    .await;
    done.store(true, Ordering::Relaxed);
    result
}

/// Compares `paths` again and brings the kept result up to date; `None` for a
/// path that is gone from both sides.
fn refresh(session: &Session, paths: &[String], options: &CompareOptions) -> Vec<Option<ViewNode>> {
    paths
        .iter()
        .map(|path| {
            let node =
                compare::refresh_path(&session.left, &session.right, path, options, &Control::default()).ok().flatten();
            let view = node.as_ref().map(tree::entry);
            if let Some(root) = session.tree.lock().as_mut() {
                // The root goes only when a full compare replaces it.
                if !path.is_empty() || node.is_some() {
                    tree::replace(root, path, node);
                }
            }
            view
        })
        .collect()
}

/// Copies `paths` to the other side.
#[tauri::command]
pub async fn copy_entries(
    app: AppHandle,
    state: State<'_, AppState>,
    operation: Operation,
    paths: Vec<String>,
    to_right: bool,
    options: CompareOptions,
) -> CmdResult<OpResult> {
    check_writable_paths(&paths)?;
    let session = state.session(operation.session)?;
    let filter = compare::Filter::new(&options).map_err(err)?;
    run_op(app, operation, session, paths, options, move |s, paths, progress| {
        let (from, to) = if to_right { (&s.left, &s.right) } else { (&s.right, &s.left) };
        parallax_core::ops::copy(from, to, paths, &filter, progress).map(|_| Vec::new())
    })
    .await
}

/// The status of a file on the left compared with a file at another path on the right.
#[derive(Serialize)]
pub struct PairStatus {
    status: compare::Status,
    message: Option<String>,
}

/// Compares files across folders, as `[left path, right path]` pairs: files of the
/// same name that are only on one side each, matched in the flat view.
#[tauri::command]
pub async fn compare_pairs(
    state: State<'_, AppState>,
    id: u64,
    pairs: Vec<(String, String)>,
    options: CompareOptions,
) -> CmdResult<Vec<PairStatus>> {
    let checked: Vec<String> = pairs.iter().flat_map(|(l, r)| [l.clone(), r.clone()]).collect();
    check_paths(&checked)?;
    let session = state.session(id)?;
    blocking(move || {
        Ok(pairs
            .iter()
            .map(|(l, r)| match compare::compare_pair(&session.left, &session.right, l, r, &options) {
                Ok((status, reason)) => PairStatus { status, message: reason.map(str::to_string) },
                Err(e) => PairStatus { status: compare::Status::Error, message: Some(err(e)) },
            })
            .collect())
    })
    .await
}

/// Copies the file at `from` over the file at `to` on the other side, for a file
/// matched with one in another folder.
#[tauri::command]
pub async fn copy_file_as(
    app: AppHandle,
    state: State<'_, AppState>,
    operation: Operation,
    from: String,
    to: String,
    to_right: bool,
    options: CompareOptions,
) -> CmdResult<OpResult> {
    check_writable_paths(&[from.clone(), to.clone()])?;
    let session = state.session(operation.session)?;
    run_op(app, operation, session, vec![to.clone()], options, move |s, _, progress| {
        let (src, dst) = if to_right { (&s.left, &s.right) } else { (&s.right, &s.left) };
        parallax_core::ops::copy_file_as(src, dst, &from, &to, progress).map(|_| Vec::new())
    })
    .await
}

/// Deletes `paths` on one side: into the trash, or for good with `permanent`.
#[tauri::command]
pub async fn delete_entries(
    app: AppHandle,
    state: State<'_, AppState>,
    operation: Operation,
    paths: Vec<String>,
    left: bool,
    permanent: bool,
    options: CompareOptions,
) -> CmdResult<OpResult> {
    check_writable_paths(&paths)?;
    let session = state.session(operation.session)?;
    let removal = if permanent { Removal::Permanent } else { Removal::Trash };
    run_op(app, operation, session, paths, options, move |s, paths, progress| {
        parallax_core::ops::delete(if left { &s.left } else { &s.right }, paths, removal, progress)
    })
    .await
}

#[tauri::command]
pub fn cancel_op(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    state.session(id)?.op.lock().cancel.store(true, Ordering::Relaxed);
    Ok(())
}

/// Compares `paths` again after they changed outside the app (or in a file tab).
///
/// The web view holds identical folders without their entries, so for a change
/// inside one it can only name the folder. With `changed`, the changes
/// themselves, the kept result is updated where they are and `paths` are
/// answered from it, instead of comparing such a folder as a whole.
#[tauri::command]
pub async fn refresh_paths(
    state: State<'_, AppState>,
    id: u64,
    paths: Vec<String>,
    options: CompareOptions,
    changed: Option<Vec<String>>,
) -> CmdResult<Vec<Option<ViewNode>>> {
    check_paths(&paths)?;
    let changed = changed.unwrap_or_default();
    check_paths(&changed)?;
    let session = state.session(id)?;
    blocking(move || {
        for path in paths.iter().chain(&changed) {
            session.left.vfs.changed(&session.left.path(path));
            session.right.vfs.changed(&session.right.path(path));
        }
        // Where the changes are, in the kept result; the view's paths are answered from it.
        let updated = !changed.is_empty()
            && match session.tree.lock().as_mut() {
                Some(root) => {
                    tree::refresh_changed(root, &session.left, &session.right, &changed, &options).unwrap_or(false)
                }
                None => false,
            };
        if !updated {
            return Ok(refresh(&session, &paths, &options));
        }
        let slot = session.tree.lock();
        Ok(paths.iter().map(|p| slot.as_ref().and_then(|root| tree::find(root, p)).map(tree::entry)).collect())
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SideInfo {
    exists: bool,
    size: u64,
    binary: bool,
    /// Encoding of the shown text; for converted views, the view's name.
    encoding: String,
    line_ending: LineEnding,
    bom: bool,
    lines: u32,
    editable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewOption {
    id: View,
    label: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSideView {
    /// `data:` URL the web view can show directly.
    url: String,
    width: u32,
    height: u32,
    format: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageView {
    left: Option<ImageSideView>,
    right: Option<ImageSideView>,
    mask: Option<String>,
    /// SVG paths of the differing areas and their outline, in image pixels.
    area: Option<String>,
    outline: Option<String>,
    different_pixels: u64,
    total_pixels: u64,
    bounds: Option<[u32; 4]>,
    /// What differs besides the pixels shown, such as later frames.
    note: Option<String>,
}

/// Compact row-kind ranges let the GUI filter before fetching highlighted text.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RowRun {
    start: u32,
    end: u32,
    kind: RowKind,
}

fn row_runs(rows: &[textdiff::Row]) -> Vec<RowRun> {
    let mut runs: Vec<RowRun> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if let Some(last) = runs.last_mut()
            && last.kind == row.kind
        {
            last.end = i as u32 + 1;
        } else {
            runs.push(RowRun { start: i as u32, end: i as u32 + 1, kind: row.kind });
        }
    }
    runs
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffInfo {
    id: u64,
    rows: u32,
    sections: Vec<Section>,
    row_runs: Vec<RowRun>,
    stats: DiffStats,
    left: SideInfo,
    right: SideInfo,
    syntax: Option<String>,
    /// Byte-identical files.
    identical: bool,
    /// The view shown and the views that can be chosen for this pair.
    view: View,
    views: Vec<ViewOption>,
    image: Option<ImageView>,
    /// Something the user should know, e.g. why a requested view is not shown.
    note: Option<String>,
    /// Shown in its bytes (Text, Hex): the view in which the files are equal.
    equal_view: Option<ViewOption>,
}

fn missing_side() -> SideInfo {
    SideInfo {
        exists: false,
        size: 0,
        binary: false,
        encoding: String::new(),
        line_ending: LineEnding::None,
        bom: false,
        lines: 0,
        editable: false,
    }
}

/// The file's bytes as read: a memory map for large local files, so that views of
/// a header (GGUF models) touch only the start of a multi-gigabyte file.
fn load_side(source: &Source, path: &str) -> CmdResult<(SideInfo, Option<Data>)> {
    let full = source.path(path);
    // Opening/reloading a file must not reuse a container from an earlier read,
    // even if an external replacement kept its size and modification time.
    source.vfs.changed(&full);
    let entry = match source.vfs.stat(&full) {
        Ok(entry) => entry,
        Err(parallax_core::Error::NotFound(_)) => return Ok((missing_side(), None)),
        Err(e) => return Err(err(e)),
    };
    let data = source.vfs.read(&full).map_err(err)?;
    let info = SideInfo {
        exists: true,
        size: entry.size.max(data.len() as u64),
        binary: text::is_binary(&data),
        ..missing_side()
    };
    Ok((info, Some(data)))
}

fn empty_doc() -> TextDoc {
    text::decode(b"")
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    use base64::Engine as _;
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Explains why byte-different files show no differences in the text view.
fn eol_name(e: LineEnding) -> &'static str {
    match e {
        LineEnding::Lf => "LF",
        LineEnding::CrLf => "CRLF",
        LineEnding::Cr => "CR",
        LineEnding::Mixed => "mixed",
        LineEnding::None => "no line break",
    }
}

fn invisible_difference(left: &TextDoc, right: &TextDoc, l: &[u8], r: &[u8], minor: u32) -> String {
    let mut reasons = Vec::new();
    if left.encoding != right.encoding {
        reasons.push(format!("encoding ({} vs {})", left.encoding, right.encoding));
    }
    if left.bom != right.bom {
        reasons.push("byte order mark".to_string());
    }
    if left.line_ending != right.line_ending {
        reasons.push(format!("line endings ({} vs {})", eol_name(left.line_ending), eol_name(right.line_ending)));
    }
    if l.ends_with(b"\n") != r.ends_with(b"\n") {
        reasons.push("newline at end of file".to_string());
    }
    if minor > 0 {
        let lines = if minor == 1 { "line" } else { "lines" };
        reasons.push(format!("{minor} {lines} with whitespace or case differences that the current rules ignore"));
    }
    if reasons.is_empty() {
        "The files differ in bytes that the text view does not show.".into()
    } else {
        format!("The files differ only in: {}.", reasons.join(", "))
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn open_file_diff(
    state: State<'_, AppState>,
    id: u64,
    path: String,
    options: DiffOptions,
    syntax: Option<String>,
    view: Option<View>,
    companions: Option<[Option<String>; 2]>,
    arxml: Option<convert::ArxmlIgnore>,
) -> CmdResult<FileDiffInfo> {
    check_paths(std::slice::from_ref(&path))?;
    let session = state.session(id)?;
    let (info, file_diff) = blocking(move || {
        let (mut left_info, left_data) = load_side(&session.left, &path)?;
        let (mut right_info, right_data) = load_side(&session.right, &path)?;
        // The name to pick views and grammars from: the compared path, or the root file name.
        let name = if path.is_empty() {
            let root = if session.left.root.is_empty() { &session.right.root } else { &session.left.root };
            split_parent(root).1.to_string()
        } else {
            path.clone()
        };
        let companions = companions.unwrap_or_default();
        let chosen = parallax_core::file_view::choose(
            [&session.left, &session.right],
            &path,
            &name,
            [left_data.as_deref(), right_data.as_deref()],
            left_info.binary || right_info.binary,
            view,
            [companions[0].as_deref(), companions[1].as_deref()],
            arxml.unwrap_or_default(),
        );
        let parallax_core::file_view::Chosen { view: chosen, views, mut note, equal_view, identical, unread, image, texts } =
            chosen;
        let [left_text, right_text] = texts;
        let equal_view = equal_view.map(|v| ViewOption { id: v, label: v.label() });
        let view_options = views.iter().map(|&v| ViewOption { id: v, label: v.label() }).collect();
        let image = image.map(|d| {
            let side = |s: &Option<convert::ImageSide>| {
                s.as_ref().map(|s| ImageSideView {
                    url: data_url(&s.mime, &s.bytes),
                    width: s.width,
                    height: s.height,
                    format: s.format.clone(),
                })
            };
            ImageView {
                left: side(&d.left),
                right: side(&d.right),
                mask: d.mask.as_deref().map(|m| data_url("image/png", m)),
                area: d.area.clone(),
                outline: d.outline.clone(),
                different_pixels: d.different_pixels,
                total_pixels: d.total_pixels,
                bounds: d.bounds,
                note: d.note.clone(),
            }
        });

        let make_doc = |data: &Option<Data>,
                        converted: Option<Result<String, String>>,
                        info: &mut SideInfo|
         -> CmdResult<TextDoc> {
            let doc = match (chosen, data, converted) {
                (View::Image, _, _) | (_, None, _) => return Ok(empty_doc()),
                (View::Text, Some(bytes), _) => {
                    let doc = text::decode(bytes);
                    info.encoding = doc.encoding.to_string();
                    doc
                }
                (_, Some(_), Some(Ok(text))) => {
                    info.encoding = chosen.label().to_string();
                    text::decode(text.as_bytes())
                }
                (_, Some(_), Some(Err(e))) => return Err(e),
                (_, Some(_), None) => empty_doc(),
            };
            info.line_ending = doc.line_ending;
            info.bom = doc.bom;
            info.lines = doc.len() as u32;
            Ok(doc)
        };
        let mut left = make_doc(&left_data, left_text, &mut left_info)?;
        let mut right = make_doc(&right_data, right_text, &mut right_info)?;
        // Plain text can be edited where the source can be written and saving
        // would give back the same bytes for unedited text. Views that write
        // back into their file (ECUC values) need the file to exist.
        let editable = |source: &Source, data: &Option<Data>, doc: &TextDoc, other: &Option<Data>| {
            let text = chosen == View::Text
                && match data {
                    Some(bytes) => !text::is_binary(bytes) && doc.encode().is_ok_and(|e| e[..] == bytes[..]),
                    None => other.as_ref().is_some_and(|o| !text::is_binary(o)),
                };
            let converted = convert::can_write_back(chosen) && data.is_some();
            (text || converted) && source.info.writable && source.vfs.writable()
        };
        let editable = [
            editable(&session.left, &left_data, &left, &right_data),
            editable(&session.right, &right_data, &right, &left_data),
        ];
        // A missing side is created like the other file: encoding, BOM, line endings.
        if left_data.is_none() {
            left = TextDoc::empty_like(&right);
        } else if right_data.is_none() {
            right = TextDoc::empty_like(&left);
        }
        let options = DiffOptions { keyed: convert::keyed_view(chosen), ..options };
        let edit = EditSession::new(left, right, options);
        // A side that does not exist yet has nothing to break.
        let checks = SIDES.map(|s| convert::syntax::format_of(chosen, &name, &edit.doc(s).text));
        let well_formed = SIDES.map(|s| {
            let text = &edit.doc(s).text;
            let exists = if s == Side::Left { left_data.is_some() } else { right_data.is_some() };
            !exists
                || text.len() > convert::syntax::MAX_CHECKED
                || checks[s as usize].is_none_or(|f| convert::syntax::check(f, text).is_none())
        });
        let diff = edit.diff();
        let (left, right) = (edit.doc(Side::Left), edit.doc(Side::Right));

        let first_line = if left.is_empty() { right.lines.first().map(|_| right.line(0)) } else { Some(left.line(0)) };
        let syntax = match chosen {
            View::Text => syntax
                .or_else(|| highlight::detect_syntax(&name, first_line.unwrap_or_default()).map(|s| s.name.clone())),
            View::PrettyXml | View::AndroidXml => Some("XML".into()),
            View::PrettyJson | View::ScoreConfiguration | View::FlatbufferData => Some("JSON".into()),
            View::Definitions => highlight::detect_syntax(&name, "").map(|s| s.name.clone()),
            View::NormalizedYaml => Some("YAML".into()),
            View::NormalizedToml => Some("TOML".into()),
            View::ReflowedText => syntax.or_else(|| Some("reStructuredText".into())),
            View::TemplateOutline => Some("FreeMarker".into()),
            View::NormalizedConan => Some("Conan".into()),
            View::PythonOutline => Some("Python".into()),
            View::PerlOutline => Some("Perl".into()),
            View::RustOutline => Some("Rust".into()),
            View::EcucValues | View::ArxmlStructure => Some("JSON".into()),
            View::XpandOutline => Some("Xpand".into()),
            View::XtendOutline if name.to_ascii_lowercase().ends_with(".chk") => Some("Check (oAW)".into()),
            View::XtendOutline => Some("Xtend (oAW)".into()),
            View::JsOutline => {
                highlight::detect_syntax(&name, "").map(|s| s.name.clone()).or_else(|| Some("JavaScript".into()))
            }
            View::ChatTemplate => syntax.or_else(|| Some("Jinja2".into())),
            View::Image => None,
            _ => Some(highlight::view_syntax().name.clone()),
        };
        if note.is_none() && unread && diff.sections.is_empty() && !matches!(chosen, View::Text | View::Hex) {
            note = Some(format!(
                "“{}” shows no difference. The files are over {} MB, so their contents were not compared byte for byte; “Hex” compares them.",
                chosen.label(),
                FULL_COMPARE_LIMIT >> 20
            ));
        }
        if note.is_none()
            && !identical
            && diff.sections.is_empty()
            && chosen == View::Text
            && let (Some(l), Some(r)) = (&left_data, &right_data)
        {
            note = Some(invisible_difference(left, right, l, r, diff.stats.minor));
        }
        left_info.editable = editable[0];
        right_info.editable = editable[1];
        let exists = [left_data.is_some(), right_data.is_some()];
        let on_disk = [(editable[0], &left_data), (editable[1], &right_data)]
            .map(|(editable, data)| data.as_deref().filter(|_| editable).map(crate::merge::stamp_of));
        let sizes = [left_info.size, right_info.size];
        let info = FileDiffInfo {
            id: 0,
            rows: diff.rows.len() as u32,
            sections: diff.sections.clone(),
            row_runs: row_runs(&diff.rows),
            stats: diff.stats.clone(),
            left: left_info,
            right: right_info,
            syntax: syntax.clone(),
            identical,
            view: chosen,
            views: view_options,
            image,
            note,
            equal_view,
        };
        Ok((
            info,
            FileDiff {
                session_id: id,
                session: session.clone(),
                path,
                edit,
                syntax,
                highlighters: None,
                editable,
                exists,
                view: chosen,
                data: if convert::can_write_back(chosen) { [left_data, right_data] } else { [None, None] },
                on_disk,
                sizes,
                checks,
                well_formed,
            },
        ))
    })
    .await?;
    let diff_id = state.id();
    state.diffs.lock().insert(diff_id, Arc::new(Mutex::new(file_diff)));
    Ok(FileDiffInfo { id: diff_id, ..info })
}

#[tauri::command]
pub async fn file_rows(
    state: State<'_, AppState>,
    id: u64,
    start: u32,
    count: u32,
    theme: ThemeKind,
    focus: Option<LineFocus>,
) -> CmdResult<Vec<RowView>> {
    let diff = state.diff(id)?;
    blocking(move || {
        let mut fd = diff.lock();
        let fd = &mut *fd;
        if fd.highlighters.as_ref().is_none_or(|(t, _, _)| *t != theme) {
            let syntax = fd.syntax.as_deref().and_then(highlight::find_syntax);
            fd.highlighters = Some((theme, DocHighlighter::new(syntax, theme), DocHighlighter::new(syntax, theme)));
        }
        let (_, hl_left, hl_right) = fd.highlighters.as_mut().expect("highlighters set above");
        let (left, right) = (fd.edit.doc(Side::Left), fd.edit.doc(Side::Right));
        Ok(rows::side_by_side(
            left,
            right,
            &fd.edit.diff().rows,
            start as usize,
            count as usize,
            [hl_left, hl_right],
            focus,
        ))
    })
    .await
}

/// Matches in both sides of a file comparison, as it is now (with unsaved edits).
#[tauri::command]
pub async fn search_diff(
    state: State<'_, AppState>,
    id: u64,
    query: String,
    options: SearchOptions,
) -> CmdResult<SearchResult> {
    let diff = state.diff(id)?;
    blocking(move || {
        let re = search::pattern(&query, &options)?;
        let fd = diff.lock();
        let docs = [fd.edit.doc(Side::Left), fd.edit.doc(Side::Right)];
        Ok(search::search(&fd.edit.diff().rows, docs, &re, options.side, 20_000))
    })
    .await
}

/// Frees both texts and the diff on a worker thread: for files of millions of
/// lines that takes long enough to stall the window.
#[tauri::command]
pub async fn close_file_diff(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    let diff = state.diffs.lock().remove(&id);
    blocking(move || {
        drop(diff);
        Ok(())
    })
    .await
}

/// The first call loads the syntax definitions, so it runs on a worker thread.
#[tauri::command]
pub async fn syntax_names() -> CmdResult<Vec<String>> {
    blocking(|| Ok(highlight::syntax_names())).await
}

/// Why an edited side would not be a well-formed file, and where.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemAt {
    message: String,
    /// The row of the line the problem is on, to bring it into view.
    row: Option<u32>,
}

/// The state of a file comparison after an edit, undo or save.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditInfo {
    rows: u32,
    sections: Vec<Section>,
    row_runs: Vec<RowRun>,
    stats: DiffStats,
    lines: [u32; 2],
    dirty: [bool; 2],
    exists: [bool; 2],
    can_undo: bool,
    can_redo: bool,
    identical: bool,
    /// The line endings of each side as they are now.
    line_endings: [LineEnding; 2],
    /// The row where the edit happened, to bring it into view.
    focus_row: Option<u32>,
    copy: Option<CopyChange>,
    /// Where typing continues after an edit from the line editor.
    caret: Option<Caret>,
    /// Per side: why the edited text would not be a well-formed file of its kind.
    problems: [Option<ProblemAt>; 2],
    /// The size of each file as it was read or last saved.
    sizes: [u64; 2],
    /// A save found the file changed on disk since it was read, and wrote nothing.
    stale: bool,
}

#[derive(Serialize)]
pub struct Caret {
    row: u32,
    line: u32,
    col: u32,
}

const SIDES: [Side; 2] = [Side::Left, Side::Right];

fn edit_info(fd: &FileDiff, focus: Option<Edited>, caret: Option<(Side, usize)>) -> EditInfo {
    let e = &fd.edit;
    let diff = e.diff();
    let caret = caret.map(|(side, at)| {
        let doc = e.doc(side);
        let line = doc.lines.partition_point(|r| r.end < at).min(doc.len().saturating_sub(1));
        let start = doc.lines.get(line).map_or(0, |r| r.start);
        let col = text::utf16_len(&doc.text[start..at.clamp(start, doc.text.len())]) as u32;
        Caret { row: e.row_of_line(side, line), line: line as u32, col }
    });
    EditInfo {
        rows: diff.rows.len() as u32,
        sections: diff.sections.clone(),
        row_runs: row_runs(&diff.rows),
        stats: diff.stats.clone(),
        lines: SIDES.map(|s| e.doc(s).len() as u32),
        dirty: SIDES.map(|s| e.is_dirty(s)),
        exists: fd.exists,
        can_undo: e.can_undo(),
        can_redo: e.can_redo(),
        // Equal text of a converted view says nothing about the bytes.
        identical: fd.view == View::Text && e.doc(Side::Left).text == e.doc(Side::Right).text,
        line_endings: SIDES.map(|s| e.doc(s).line_ending),
        focus_row: focus.map(|f| f.copy.map_or_else(|| e.row_of_line(f.side, f.line), |c| e.copy_row(c))),
        copy: focus.and_then(|f| f.copy),
        caret,
        sizes: fd.sizes,
        stale: false,
        problems: SIDES.map(|s| {
            fd.problem(s).map(|p| ProblemAt {
                message: p.message,
                row: p.line.map(|l| e.row_of_line(s, (l as usize).min(e.doc(s).len().saturating_sub(1)))),
            })
        }),
    }
}

/// Runs an edit on a file comparison and reports the new state.
async fn with_diff(
    state: State<'_, AppState>,
    id: u64,
    f: impl FnOnce(&mut FileDiff) -> CmdResult<(Option<Edited>, Option<(Side, usize)>)> + Send + 'static,
) -> CmdResult<EditInfo> {
    let diff = state.diff(id)?;
    blocking(move || {
        let mut fd = diff.lock();
        let (edited, caret) = f(&mut fd)?;
        if let Some(edited) = edited {
            fd.edited(edited);
        }
        Ok(edit_info(&fd, edited, caret))
    })
    .await
}

fn check_editable(fd: &FileDiff, side: Side) -> CmdResult<()> {
    if fd.editable[side as usize] {
        Ok(())
    } else {
        Err(format!("The {} side cannot be edited here.", if side == Side::Left { "left" } else { "right" }))
    }
}

/// Replaces text between two positions; `caret` counts UTF-16 units into `text`
/// and says where typing continues.
#[tauri::command]
pub async fn edit_text(
    state: State<'_, AppState>,
    id: u64,
    side: Side,
    from: Pos,
    to: Pos,
    text: String,
    caret: Option<u32>,
) -> CmdResult<EditInfo> {
    with_diff(state, id, move |fd| {
        check_editable(fd, side)?;
        let doc = fd.edit.doc(side);
        let start = doc.offset(from.line as usize, from.col);
        // The caret's byte offset in the inserted text, whose line breaks become the file's.
        let caret = caret.map(|units| {
            let mut count = 0u32;
            let cut = text.char_indices().find(|(_, c)| {
                count += c.len_utf16() as u32;
                count > units
            });
            let prefix = &text[..cut.map_or(text.len(), |(i, _)| i)];
            let prefix = prefix.replace("\r\n", "\n").replace('\r', "\n");
            start + prefix.len() + prefix.matches('\n').count() * (doc.newline.len() - 1)
        });
        let edited = fd.edit.replace(side, from, to, &text);
        Ok((Some(edited), caret.map(|c| (side, c))))
    })
    .await
}

/// Types a new line where `side` shows a filler at `row`.
#[tauri::command]
pub async fn insert_line(
    state: State<'_, AppState>,
    id: u64,
    side: Side,
    row: u32,
    text: String,
) -> CmdResult<EditInfo> {
    with_diff(state, id, move |fd| {
        check_editable(fd, side)?;
        let line = fd.edit.line_at_row(side, row);
        let edited = fd.edit.insert_line(side, row, &text);
        // Typing continues at the end of the inserted text, which may span lines.
        let last = text.rsplit(['\n', '\r']).next().unwrap_or_default();
        let caret_line = line + text.split('\n').count() - 1;
        let doc = fd.edit.doc(side);
        let caret = doc.lines.get(caret_line).map_or(doc.text.len(), |r| r.start + last.len());
        Ok((Some(edited), Some((side, caret))))
    })
    .await
}

/// Copies the lines of `rows` (end exclusive) to the `to` side.
#[tauri::command]
pub async fn copy_rows(state: State<'_, AppState>, id: u64, start: u32, end: u32, to: Side) -> CmdResult<EditInfo> {
    with_diff(state, id, move |fd| {
        check_editable(fd, to)?;
        Ok((fd.edit.copy_rows(start..end, to), None))
    })
    .await
}

/// The text of the lines of `side` in `rows` (end exclusive), for the clipboard.
#[tauri::command]
pub async fn rows_text(state: State<'_, AppState>, id: u64, side: Side, start: u32, end: u32) -> CmdResult<String> {
    let diff = state.diff(id)?;
    blocking(move || Ok(diff.lock().edit.rows_text(side, start..end))).await
}

/// Replaces the lines of `side` in `rows` with `text` (empty deletes them), or
/// with `replace` false inserts `text` before the line at `start`.
#[tauri::command]
pub async fn replace_rows(
    state: State<'_, AppState>,
    id: u64,
    side: Side,
    start: u32,
    end: u32,
    text: String,
    replace: bool,
) -> CmdResult<EditInfo> {
    with_diff(state, id, move |fd| {
        check_editable(fd, side)?;
        Ok((fd.edit.replace_rows(side, start..end, &text, replace), None))
    })
    .await
}

/// Writes every line break of `side` as `ending` ("LF", "CRLF" or "CR").
#[tauri::command]
pub async fn set_line_endings(state: State<'_, AppState>, id: u64, side: Side, ending: String) -> CmdResult<EditInfo> {
    let newline = match ending.as_str() {
        "LF" => "\n",
        "CRLF" => "\r\n",
        "CR" => "\r",
        other => return Err(format!("Unknown line ending {other}.")),
    };
    with_diff(state, id, move |fd| {
        check_editable(fd, side)?;
        Ok((fd.edit.set_line_endings(side, newline), None))
    })
    .await
}

#[tauri::command]
pub async fn undo(state: State<'_, AppState>, id: u64) -> CmdResult<EditInfo> {
    with_diff(state, id, |fd| Ok((fd.edit.undo(), None))).await
}

#[tauri::command]
pub async fn redo(state: State<'_, AppState>, id: u64) -> CmdResult<EditInfo> {
    with_diff(state, id, |fd| Ok((fd.edit.redo(), None))).await
}

/// Diffs again with other rules or highlights with another grammar, keeping edits.
#[tauri::command]
pub async fn update_diff(
    state: State<'_, AppState>,
    id: u64,
    options: DiffOptions,
    syntax: Option<String>,
) -> CmdResult<EditInfo> {
    with_diff(state, id, move |fd| {
        fd.edit.set_options(options);
        if let Some(syntax) = syntax
            && fd.syntax.as_deref() != Some(&syntax)
        {
            fd.syntax = Some(syntax);
            fd.highlighters = None;
        }
        Ok((None, None))
    })
    .await
}

/// Writes one side back to its file (or into its archive). Unless `overwrite` is
/// set, a file that another program changed (or created or deleted) since it was
/// read is left alone, and the result says it is stale.
#[tauri::command]
pub async fn save_side(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    side: Side,
    overwrite: Option<bool>,
) -> CmdResult<EditInfo> {
    let stale = Arc::new(AtomicBool::new(false));
    let found_stale = stale.clone();
    let info = with_diff(state, id, move |fd| {
        check_editable(fd, side)?;
        let source = fd.source(side);
        source.vfs.changed(&source.path(&fd.path));
        let now = source.vfs.read(&source.path(&fd.path)).ok().map(|d| crate::merge::stamp_of(&d));
        if now != fd.on_disk[side as usize] && !overwrite.unwrap_or(false) {
            found_stale.store(true, Ordering::Relaxed);
            return Ok((None, None));
        }
        let bytes = if fd.view == View::Text {
            fd.edit.doc(side).encode().map_err(|e| format!("Cannot save: {e}."))?
        } else {
            let original = fd.data[side as usize].as_deref().ok_or("The file to save into is missing.")?;
            let other = fd.data[side.other() as usize].as_deref();
            convert::write_back(fd.view, original, &fd.edit.doc(side).text, other)
                .map_err(|e| format!("Cannot save: {e}."))?
        };
        let source = fd.source(side);
        // A symlink shows its target path, and saving it changes the target; it stays a link.
        let kind = match source.stat(&fd.path) {
            Ok(e) if e.kind == EntryKind::Symlink => EntryKind::Symlink,
            _ => EntryKind::File,
        };
        let bytes = if kind == EntryKind::Symlink { link_target(bytes)? } else { bytes };
        let written = Data::from_vec(bytes);
        let _guard = fd.session.writing(std::slice::from_ref(&fd.path));
        let change = Change::Put { path: source.path(&fd.path), kind, data: written.clone(), mtime: None };
        source.vfs.apply(vec![change], &Progress::default()).map_err(err)?;
        fd.on_disk[side as usize] = Some(crate::merge::stamp_of(&written));
        fd.sizes[side as usize] = written.len() as u64;
        if fd.data[side as usize].is_some() {
            fd.data[side as usize] = Some(written);
        }
        fd.edit.mark_saved(side);
        fd.exists[side as usize] = true;
        // Saved as it is: from now on, only new breakage is reported.
        let text = &fd.edit.doc(side).text;
        fd.well_formed[side as usize] = text.len() > syntax::MAX_CHECKED
            || fd.checks[side as usize].is_none_or(|f| syntax::check(f, text).is_none());
        Ok((None, None))
    })
    .await?;
    if stale.load(Ordering::Relaxed) {
        return Ok(EditInfo { stale: true, ..info });
    }
    if let Some(fd) = app.state::<AppState>().diffs.lock().get(&id) {
        let fd = fd.lock();
        let changed =
            PathsChanged { session: fd.session_id, paths: vec![fd.path.clone()], full: false, origin: Some(id) };
        let _ = app.emit("paths-changed", changed);
    }
    Ok(info)
}

/// The edited target path of a symlink: one line, without the line break an editor adds.
fn link_target(mut bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    while bytes.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
        bytes.pop();
    }
    if bytes.is_empty() || bytes.iter().any(|&b| b == 0 || b == b'\n' || b == b'\r') {
        return Err("Cannot save: a symlink target is one line of text.".into());
    }
    Ok(bytes)
}

/// Paths of a comparison that changed on disk or were saved from a file tab.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathsChanged {
    pub session: u64,
    pub paths: Vec<String>,
    /// Too much changed, or the root itself: compare everything again.
    pub full: bool,
    /// The file comparison whose save this was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<u64>,
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    fn args(values: &[&str]) -> Option<StartupArgs> {
        StartupArgs::from_args(values.iter().map(|v| v.to_string()))
    }

    #[test]
    fn startup_keeps_source_text_unresolved_until_requested() {
        let parsed = args(&["--merge-base", "repo@main:src", "archive.zip!/nested"]).unwrap();
        let StartupArgs::Compare { left, right, merge_base } = parsed else { panic!("comparison intent") };
        assert_eq!(left, "repo@main:src");
        assert_eq!(right, "archive.zip!/nested");
        assert!(merge_base);
        // Even a missing single path remains uninspected during argument parsing.
        let missing = std::env::temp_dir().join(format!("parallax-missing-startup-{}", std::process::id()));
        let StartupArgs::Conflicts { dir } = args(&[missing.to_str().unwrap()]).unwrap() else {
            panic!("deferred repository inspection")
        };
        assert_eq!(dir, missing.to_string_lossy());
        assert!(StartupArgs::Conflicts { dir }.resolve().is_none());
    }

    #[test]
    fn deferred_comparison_retains_the_frontend_contract() {
        let request = args(&["left.txt", "right.txt"]).unwrap().resolve().unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "kind":"compare", "left":{"type":"local","path":"left.txt"},
                "right":{"type":"local","path":"right.txt"}, "mergeBase":false
            })
        );
        assert!(args(&[]).is_none());
        assert!(args(&["a", "b", "c"]).is_none());
        assert!(args(&["--merge", "a", "b"]).is_none());
    }

    #[test]
    fn merge_startup_keeps_unsaved_exit_status_and_empty_base() {
        let state = AppState::new(args(&["--merge", "", "local", "remote", "--output", "result"]));
        assert_eq!(state.exit_code(), 1, "closing before saving must fail git mergetool");
        let merge = state.startup_merge.lock().clone().unwrap();
        assert_eq!(
            (merge.base.as_str(), merge.local.as_str(), merge.remote.as_str(), merge.output.as_str()),
            ("", "local", "remote", "result")
        );
        let request = state.startup.lock().take().unwrap().resolve().unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), serde_json::json!({"kind":"merge"}));
        let StartupArgs::Merge { args: merge } = args(&["--merge", "base", "local", "remote"]).unwrap() else {
            panic!("merge intent")
        };
        assert_eq!(merge.output, "local");
        assert_eq!(AppState::new(None).exit_code(), 0);
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn only_cancellation_flushes_a_preview_before_the_first_tick() {
        for cancelled in [false, true] {
            let control = Control::with_partial_limit(PREVIEW_LIMIT);
            control
                .partial
                .as_ref()
                .unwrap()
                .lock()
                .listed
                .push(compare::Listing { dir: String::new(), entries: Vec::new() });
            control.cancel.store(cancelled, Ordering::Relaxed);
            let (stop, stopped) = std::sync::mpsc::channel();
            drop(stop);
            let mut batches = Vec::new();
            report_progress(&control, stopped, |partial| batches.push(partial.unwrap()));
            assert_eq!(batches.len(), usize::from(cancelled));
            if cancelled {
                assert_eq!(batches[0].listed.len(), 1);
                assert!(control.take_partial().is_none());
            }
        }
    }

    #[test]
    fn small_previews_are_immediate_and_large_ones_wait_three_ticks() {
        assert!(preview_ready(32, Duration::from_millis(120)));
        assert!(!preview_ready(512, Duration::from_millis(240)));
        assert!(preview_ready(PREVIEW_LIMIT, Duration::from_millis(360)));
    }

    #[test]
    fn row_runs_cover_original_rows_and_keep_kind_boundaries() {
        use RowKind::*;
        let kinds = [Equal, Equal, Changed, Removed, Equal, Added, Added, Minor];
        let rows: Vec<_> = kinds.iter().map(|&kind| textdiff::Row { left: None, right: None, kind }).collect();
        let runs = row_runs(&rows);
        assert_eq!(runs.len(), 6);
        let reconstructed: Vec<_> = runs.iter().flat_map(|r| (r.start..r.end).map(|_| r.kind)).collect();
        assert_eq!(reconstructed, kinds);
        assert_eq!(runs.first().unwrap().start, 0);
        assert_eq!(runs.last().unwrap().end, rows.len() as u32);
        for pair in runs.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
            assert_ne!(pair[0].kind, pair[1].kind);
        }
        assert!(row_runs(&[]).is_empty());
        assert_eq!(serde_json::to_value(&runs[1]).unwrap(), serde_json::json!({"start":2,"end":3,"kind":"changed"}));
    }
}
