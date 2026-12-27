//! Commands of the merge view and of the conflicted-files list.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use parallax_core::conflicts::{self, ConflictKind, FileMode, Resolution};
use parallax_core::edit::Pos;
use parallax_core::highlight::{self, DocHighlighter, ThemeKind};
use parallax_core::merge::{MarkerStyle, MergeOptions};
use parallax_core::merge_session::{Choice, ConflictInfo, MergeSession, MergeStats};
use parallax_core::source::{SourceOptions, SourceSpec};
use parallax_core::syntax_merge::{Engine, Mergiraf};
use parallax_core::text::{self, TextDoc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, blocking, err};
use crate::latest::Latest;

/// The files of a merge given on the command line, as `git mergetool` passes them.
#[derive(Debug, Clone, Default)]
pub struct MergeArgs {
    pub base: String,
    pub local: String,
    pub remote: String,
    pub output: String,
}

pub struct MergeTab {
    session: MergeSession,
    output: PathBuf,
    labels: [String; 3],
    syntax: Option<String>,
    /// Base, local, remote, result.
    highlighters: Option<(ThemeKind, [DocHighlighter; 4])>,
    /// The file as Git wrote it into the work tree, when it differs from this merge.
    git_result: Option<String>,
    /// The merge `git mergetool` started the app for: saving decides the exit status.
    startup: bool,
    /// A conflicted file of a repository: the work tree and the path in it.
    repo: Option<(PathBuf, String)>,
    /// The output file as it was when the merge opened or was last saved here
    /// (`None`: it did not exist), to notice when something else wrote it since.
    on_disk: Option<u64>,
    /// What the syntax-aware merge offered, and its whole result when that is offered as a whole.
    /// With another engine chosen while one runs, the latest choice counts.
    structured: Latest<(StructuredView, Option<String>)>,
}

/// The syntax-aware merge of a merge tab.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub struct StructuredView {
    /// The engine and its version: "weave 0.6.1".
    engine: String,
    /// The engine has no result of its own for this file (weave declines files
    /// it cannot parse into units).
    declined: bool,
    /// Conflicts it solved; each is offered on its conflict.
    solved: u32,
    /// Conflicts it made smaller; offered the same way.
    narrowed: u32,
    /// Conflicts its result still has.
    conflicts: u32,
    /// Its result is offered as a whole: it changed text the line merge had merged,
    /// or found conflicts where the line merge has none.
    whole: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum MergeRequest {
    /// Three sources and the file to write.
    #[serde(rename_all = "camelCase")]
    Sources { base: Option<SourceSpec>, local: SourceSpec, remote: SourceSpec, output: String },
    /// A conflicted file of a repository, read from the index.
    #[serde(rename_all = "camelCase")]
    Repo { workdir: String, path: String },
    /// The merge given on the command line.
    Startup,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeInfo {
    id: u64,
    title: String,
    output: String,
    labels: [String; 3],
    syntax: Option<String>,
    input_rows: u32,
    result_rows: u32,
    stats: MergeStats,
    conflicts: Vec<ConflictInfo>,
    /// First input row and first result row of each block.
    block_rows: Vec<(u32, u32)>,
    dirty: bool,
    clean: bool,
    can_undo: bool,
    can_redo: bool,
    /// Git's own result is in the work tree and differs from this merge.
    git_result: bool,
    startup: bool,
    repo: Option<(String, String)>,
    structured: Option<StructuredView>,
    /// The syntax-aware solution of each conflict that has one, by block.
    suggestions: Vec<(u32, String)>,
    encoding: &'static str,
    /// The first result line an edit changed, for placing the caret.
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<u32>,
}

impl MergeTab {
    fn info(&self, id: u64, changed: Option<usize>) -> MergeInfo {
        let s = &self.session;
        MergeInfo {
            id,
            title: self.output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            output: self.output.display().to_string(),
            labels: self.labels.clone(),
            syntax: self.syntax.clone(),
            input_rows: s.input_row_count(),
            result_rows: s.result_row_count(),
            stats: s.stats(),
            conflicts: s.conflicts(),
            block_rows: s.block_rows(),
            dirty: s.is_dirty(),
            clean: s.is_clean(),
            can_undo: s.can_undo(),
            can_redo: s.can_redo(),
            git_result: self.git_result.is_some(),
            startup: self.startup,
            repo: self.repo.as_ref().map(|(w, p)| (w.display().to_string(), p.clone())),
            structured: self.structured.get().map(|s| s.0.clone()),
            suggestions: s
                .conflicts()
                .iter()
                .filter_map(|c| s.syntax_suggestion(c.block as usize).map(|t| (c.block, t.to_string())))
                .collect(),
            encoding: s.result().encoding,
            changed: changed.map(|l| l as u32),
        }
    }

    /// Offers what run `run` of the syntax-aware merge made (`None`: the engine declined
    /// the file), unless a newer run was started.
    fn offer_structured(&mut self, run: u64, engine: String, text: Option<&str>) {
        if !self.structured.is_latest(run) {
            return;
        }
        let offer = self.session.offer_syntax(text);
        let view = match offer.outcome {
            None => StructuredView { engine, declined: true, ..Default::default() },
            Some(outcome) => StructuredView {
                engine,
                solved: outcome.solved,
                narrowed: outcome.narrowed,
                conflicts: outcome.conflicts,
                whole: offer.whole.is_some(),
                declined: false,
            },
        };
        let _ = self.structured.finish(run, (view, offer.whole));
    }

    fn edited(&mut self, line: Option<usize>) {
        if let (Some((_, hl)), Some(line)) = (&mut self.highlighters, line) {
            hl[3].invalidate_from(line);
        }
    }
}

fn read_source(spec: &SourceSpec) -> CmdResult<(Vec<u8>, String)> {
    let source = spec.open(SourceOptions::default()).map_err(err)?;
    if !source.is_file().map_err(err)? {
        return Err(format!("{} is not a file", source.info.display));
    }
    let data = source.vfs.read(&source.root).map_err(err)?.to_vec();
    Ok((data, source.info.display.clone()))
}

fn read_file(path: &str) -> CmdResult<Vec<u8>> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

/// Binary data, or bytes the merge would change, are refused: see
/// [`merge_session::decode_input`](parallax_core::merge_session::decode_input).
fn text_or_error(name: &str, data: &[u8]) -> CmdResult<TextDoc> {
    parallax_core::merge_session::decode_input(name, data)
}

#[allow(clippy::too_many_arguments)]
fn new_tab(
    base: &[u8],
    local: &[u8],
    remote: &[u8],
    output: PathBuf,
    labels: [String; 3],
    git_result: Option<Vec<u8>>,
    startup: bool,
    repo: Option<(PathBuf, String)>,
) -> CmdResult<MergeTab> {
    let (b, l, r) = (text_or_error("base", base)?, text_or_error("local", local)?, text_or_error("remote", remote)?);
    let style = repo.as_ref().map_or(MarkerStyle::Merge, |(workdir, _)| conflicts::conflict_style(workdir));
    let options = MergeOptions { labels: labels.clone().map(Some), style, ..Default::default() };
    let session = MergeSession::new(b, l, r, options);
    let name = output.to_string_lossy().replace('\\', "/");
    let first_line = session.local.lines.first().map(|r| &session.local.text[r.clone()]).unwrap_or_default();
    let syntax = highlight::detect_syntax(&name, first_line).map(|s| s.name.clone());
    // Git's file, when it is not what this merge gives (a merge driver, rerere).
    let git_result = git_result
        .filter(|d| !text::is_binary(d))
        .map(|d| text::decode(&d).text)
        .filter(|t| !parallax_core::merge_session::same_but_labels(t, session.result_text()));
    let on_disk = disk_stamp(&output);
    Ok(MergeTab {
        session,
        output,
        labels,
        syntax,
        highlighters: None,
        git_result,
        startup,
        repo,
        on_disk,
        structured: Latest::default(),
    })
}

#[tauri::command]
pub async fn open_merge(state: State<'_, AppState>, request: MergeRequest) -> CmdResult<MergeInfo> {
    let startup = if matches!(request, MergeRequest::Startup) { state.startup_merge.lock().clone() } else { None };
    let tab = blocking(move || match request {
        MergeRequest::Sources { base, local, remote, output } => {
            let output = PathBuf::from(&output);
            if output.as_os_str().is_empty() || output.is_dir() {
                return Err("Choose a file to write the result to.".into());
            }
            let (base, base_name) = match &base {
                Some(spec) => read_source(spec)?,
                None => (Vec::new(), "base (empty)".into()),
            };
            let (local, local_name) = read_source(&local)?;
            let (remote, remote_name) = read_source(&remote)?;
            new_tab(&base, &local, &remote, output, [local_name, base_name, remote_name], None, false, None)
        }
        MergeRequest::Repo { workdir, path } => {
            let inputs = conflicts::merge_inputs(Path::new(&workdir), &path).map_err(err)?;
            let workdir = inputs.workdir.clone();
            new_tab(
                &inputs.base,
                &inputs.local,
                &inputs.remote,
                inputs.output,
                inputs.labels,
                inputs.git_result,
                false,
                Some((workdir, path)),
            )
        }
        MergeRequest::Startup => {
            let args = startup.ok_or("No merge was given on the command line.")?;
            let output = PathBuf::from(&args.output);
            let (base, local, remote) = (read_file(&args.base)?, read_file(&args.local)?, read_file(&args.remote)?);
            let git_result = std::fs::read(&output).ok();
            let (labels, repo) = match conflicts::conflict_of(&output) {
                Some((state, rel)) => (
                    [state.labels.local.clone(), state.labels.base.clone(), state.labels.remote.clone()],
                    Some((state.workdir, rel)),
                ),
                None => (["local".into(), "base".into(), "remote".into()], None),
            };
            new_tab(&base, &local, &remote, output, labels, git_result, true, repo)
        }
    })
    .await?;
    let id = state.id();
    let info = tab.info(id, None);
    state.merges.lock().insert(id, Arc::new(Mutex::new(tab)));
    Ok(info)
}

fn merge(state: &State<'_, AppState>, id: u64) -> CmdResult<Arc<Mutex<MergeTab>>> {
    state.merges.lock().get(&id).cloned().ok_or_else(|| "merge was closed".to_string())
}

#[tauri::command]
pub fn close_merge(state: State<'_, AppState>, id: u64) {
    state.merges.lock().remove(&id);
}

#[tauri::command]
pub async fn merge_info(state: State<'_, AppState>, id: u64) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    let info = tab.lock().info(id, None);
    Ok(info)
}

pub use parallax_core::rows::{MergeInputRow as InputRowView, MergeResultRow as ResultRowView};

/// The highlighters for the theme, and the session, borrowed side by side.
fn highlighters(tab: &mut MergeTab, theme: ThemeKind) -> (&mut [DocHighlighter; 4], &MergeSession) {
    if tab.highlighters.as_ref().is_none_or(|(t, _)| *t != theme) {
        let syntax = tab.syntax.as_deref().and_then(highlight::find_syntax);
        tab.highlighters = Some((theme, std::array::from_fn(|_| DocHighlighter::new(syntax, theme))));
    }
    (&mut tab.highlighters.as_mut().expect("set above").1, &tab.session)
}

#[tauri::command]
pub async fn merge_input_rows(
    state: State<'_, AppState>,
    id: u64,
    start: u32,
    count: u32,
    theme: ThemeKind,
) -> CmdResult<Vec<InputRowView>> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let (hl, s) = highlighters(&mut tab, theme);
        let [hb, hl_local, hr, _] = hl;
        Ok(parallax_core::rows::merge_input_rows(s, start, count, [hb, hl_local, hr]))
    })
    .await
}

#[tauri::command]
pub async fn merge_result_rows(
    state: State<'_, AppState>,
    id: u64,
    start: u32,
    count: u32,
    theme: ThemeKind,
) -> CmdResult<Vec<ResultRowView>> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let (hl, s) = highlighters(&mut tab, theme);
        Ok(parallax_core::rows::merge_result_rows(s, start, count, &mut hl[3]))
    })
    .await
}

#[tauri::command]
pub async fn merge_resolve(state: State<'_, AppState>, id: u64, block: u32, choice: Choice) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let line = tab.session.resolve(block as usize, choice);
        tab.edited(line);
        Ok(tab.info(id, line))
    })
    .await
}

#[tauri::command]
pub async fn merge_edit(state: State<'_, AppState>, id: u64, from: Pos, to: Pos, text: String) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let line = tab.session.replace(from, to, &text);
        tab.edited(Some(line));
        Ok(tab.info(id, Some(line)))
    })
    .await
}

/// The text of result lines, for copying.
#[tauri::command]
pub async fn merge_result_text(state: State<'_, AppState>, id: u64, start: u32, end: u32) -> CmdResult<String> {
    let tab = merge(&state, id)?;
    let tab = tab.lock();
    let doc = tab.session.result();
    let (a, b) = (doc.line_start(start as usize), doc.line_start(end as usize));
    Ok(doc.text[a..b].to_string())
}

/// One whole line of local (0), base (1) or remote (2), which the inputs pane may show cut.
#[tauri::command]
pub async fn merge_input_line(state: State<'_, AppState>, id: u64, column: u8, line: u32) -> CmdResult<String> {
    let tab = merge(&state, id)?;
    let tab = tab.lock();
    let doc = match column {
        0 => &tab.session.local,
        1 => &tab.session.base,
        2 => &tab.session.remote,
        _ => return Err(format!("no input column {column}")),
    };
    if line as usize >= doc.len() {
        return Err(format!("no line {}", line + 1));
    }
    Ok(doc.line(line as usize).to_string())
}

#[tauri::command]
pub async fn merge_undo(state: State<'_, AppState>, id: u64, redo: bool) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let line = if redo { tab.session.redo() } else { tab.session.undo() };
        // Undo can change any line count: highlight from the change on.
        tab.edited(line.or(Some(0)));
        Ok(tab.info(id, line))
    })
    .await
}

/// Replaces the result with the file Git wrote into the work tree.
#[tauri::command]
pub async fn merge_use_git_result(state: State<'_, AppState>, id: u64) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let text = tab.git_result.clone().ok_or("Git's result is the same as this merge.")?;
        tab.session.replace_all(&text);
        tab.edited(Some(0));
        Ok(tab.info(id, Some(0)))
    })
    .await
}

/// How long mergiraf may take in the app before it falls back to a line merge.
const MERGIRAF_TIMEOUT: Duration = Duration::from_secs(5);

/// The syntax-aware engine a request names: "builtin" (weave) or "mergiraf"
/// (at `mergiraf`, else from `PARALLAX_MERGIRAF` or `PATH`).
fn engine(kind: &str, mergiraf: Option<String>) -> CmdResult<Engine> {
    match kind {
        "builtin" => Ok(Engine::Builtin),
        "mergiraf" => Mergiraf::find(mergiraf.as_deref().map(Path::new)).map(Engine::Mergiraf).map_err(|e| match e {
            parallax_core::Error::Unsupported(message) => message,
            e => e.to_string(),
        }),
        other => Err(format!("unknown merge engine: {other}")),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineView {
    /// With its version: "weave 0.6.1".
    name: String,
    /// The program, for mergiraf.
    path: Option<String>,
}

/// The syntax-aware engine that would run, or why it cannot.
#[tauri::command]
pub async fn syntax_engine(engine: String, mergiraf: Option<String>) -> CmdResult<EngineView> {
    blocking(move || {
        let e = self::engine(&engine, mergiraf)?;
        let path = match &e {
            Engine::Mergiraf(m) => Some(m.path.display().to_string()),
            Engine::Builtin => None,
        };
        Ok(EngineView { name: e.name(), path })
    })
    .await
}

/// Runs the syntax-aware merge on the merge's three versions and offers its
/// solutions: per conflict where its result lines up with this merge, else as a
/// whole. The result is not changed.
#[tauri::command]
pub async fn merge_structured(
    state: State<'_, AppState>,
    id: u64,
    engine: String,
    mergiraf: Option<String>,
) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let run = tab.lock().structured.start();
        let e = self::engine(&engine, mergiraf)?;
        // The lock is not held while the engine runs.
        let (base, local, remote, name, labels) = {
            let t = tab.lock();
            let s = &t.session;
            // With a side unchanged (or both sides the same) the merge is that side:
            // there is nothing for syntax to add, and copying large texts is wasted.
            if s.syntax_has_nothing_to_add() {
                return Ok(t.info(id, None));
            }
            (s.base.text.clone(), s.local.text.clone(), s.remote.text.clone(), t.output.clone(), t.labels.clone())
        };
        let labels = [labels[0].as_str(), labels[1].as_str(), labels[2].as_str()];
        let out =
            e.merge_text(&base, &local, &remote, &name.to_string_lossy(), labels, MERGIRAF_TIMEOUT).map_err(err)?;
        let mut t = tab.lock();
        t.offer_structured(run, e.name(), out.as_ref().map(|(text, _)| text.as_str()));
        Ok(t.info(id, None))
    })
    .await
}

/// Replaces the result by the syntax-aware merge's whole result.
#[tauri::command]
pub async fn merge_use_structured_result(state: State<'_, AppState>, id: u64) -> CmdResult<MergeInfo> {
    let tab = merge(&state, id)?;
    blocking(move || {
        let mut tab = tab.lock();
        let text = tab.structured.get().and_then(|s| s.1.clone()).ok_or("There is no whole result to take.")?;
        tab.session.replace_all(&text);
        tab.edited(Some(0));
        Ok(tab.info(id, Some(0)))
    })
    .await
}

/// Merges a conflicted file of a repository by syntax, from the versions in the
/// index. With `write`, a result without conflicts goes into the work tree (not
/// staged). Returns the number of conflicts left, or `None` when the engine
/// declined the file.
#[tauri::command]
pub async fn structured_merge_conflict(
    workdir: String,
    path: String,
    engine: String,
    mergiraf: Option<String>,
    write: bool,
) -> CmdResult<Option<u32>> {
    blocking(move || {
        let e = self::engine(&engine, mergiraf)?;
        // One `git ls-files` instead of the whole state: this runs for every file of the list.
        let workdir = Path::new(&workdir);
        let file = conflicts::conflict_file(workdir, &path)
            .map_err(err)?
            .ok_or_else(|| format!("{path} is not conflicted"))?;
        let [base, Some(local), Some(remote)] = &file.stages else {
            return Err(format!("{path} was deleted on one side; keep or delete it as a whole file."));
        };
        let mut stages = conflicts::StageReader::new(workdir);
        let mut read = |s: &conflicts::Stage| stages.read(s).map_err(err);
        let base = match base {
            Some(b) => read(b)?,
            None => Vec::new(),
        };
        let (local, remote) = (read(local)?, read(remote)?);
        // Only a clean result is written, so the labels of conflicts do not matter.
        let labels = ["local", "base", "remote"];
        let Some(out) = e.merge_file(&base, &local, &remote, &path, labels, MERGIRAF_TIMEOUT).map_err(err)? else {
            return Ok(None);
        };
        if write && out.conflicts == 0 {
            let target = workdir.join(&file.path);
            parallax_core::vfs::local::replace_file(&target, &out.data, None, None).map_err(err)?;
        }
        Ok(Some(out.conflicts as u32))
    })
    .await
}

/// A hash of a file's bytes, or `None` when it does not exist.
fn disk_stamp(path: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let data = std::fs::read(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    Some(h.finish())
}

pub(crate) fn stamp_of(data: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSaved {
    info: MergeInfo,
    /// Saved without conflicts.
    clean: bool,
    /// Not saved: the file changed on disk since the merge opened or was last
    /// saved here (another program, or another merge of the same file).
    stale: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSavedEvent {
    workdir: String,
    path: String,
    clean: bool,
}

/// Writes the result. With conflicts left, only when `with_markers` is set: the
/// file then keeps Git's markers and the merge is not reported as resolved.
#[tauri::command]
pub async fn merge_save(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    with_markers: bool,
    overwrite: bool,
) -> CmdResult<MergeSaved> {
    let tab = merge(&state, id)?;
    let saved = blocking(move || {
        let mut tab = tab.lock();
        let clean = tab.session.is_clean();
        if !clean && !with_markers {
            return Err("The result still has conflicts.".into());
        }
        if !overwrite && disk_stamp(&tab.output) != tab.on_disk {
            return Ok(None);
        }
        let data = tab.session.result().encode().map_err(|e| format!("Cannot save: {e}."))?;
        parallax_core::vfs::local::replace_file(&tab.output, &data, None, None)
            .map_err(|e| format!("{}: {e}", tab.output.display()))?;
        tab.on_disk = Some(stamp_of(&data));
        tab.session.mark_saved();
        Ok(Some((tab.info(id, None), clean, tab.startup, tab.repo.clone())))
    })
    .await?;
    let Some((info, clean, startup, repo)) = saved else {
        let info = merge(&state, id)?.lock().info(id, None);
        return Ok(MergeSaved { info, clean: false, stale: true });
    };
    if startup {
        state.exit_code.store(if clean { 0 } else { 1 }, Ordering::Relaxed);
    }
    if let Some((workdir, path)) = repo {
        let _ = app.emit("merge-saved", MergeSavedEvent { workdir: workdir.display().to_string(), path, clean });
    }
    Ok(MergeSaved { info, clean, stale: false })
}

// ---- conflicted files of a repository ----

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictFileView {
    path: String,
    kind: ConflictKind,
    /// Both versions are text, so it can be merged line by line.
    text: bool,
    /// A link or a submodule rather than a file, on either side.
    special: Option<FileMode>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoConflictsView {
    workdir: String,
    summary: String,
    labels: conflicts::Labels,
    files: Vec<ConflictFileView>,
}

#[tauri::command]
pub async fn repo_conflicts(dir: String) -> CmdResult<RepoConflictsView> {
    blocking(move || {
        let state = conflicts::repo_conflicts(Path::new(&dir)).map_err(err)?;
        let mut stages = conflicts::StageReader::new(&state.workdir);
        let files = state
            .files
            .iter()
            .map(|f| {
                let special = f
                    .stages
                    .iter()
                    .flatten()
                    .map(|s| s.file_mode())
                    .find(|m| matches!(m, FileMode::Symlink | FileMode::Gitlink));
                // A link's target is text too, but not something to merge by lines.
                let text = special.is_none()
                    && matches!(f.kind, ConflictKind::BothModified | ConflictKind::BothAdded)
                    && f.stages.iter().flatten().all(|s| stages.read(s).is_ok_and(|d| !text::is_binary(&d)));
                ConflictFileView { path: f.path.clone(), kind: f.kind, text, special }
            })
            .collect();
        Ok(RepoConflictsView {
            workdir: state.workdir.display().to_string(),
            summary: state.summary,
            labels: state.labels,
            files,
        })
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakenSide {
    /// That side deleted the file, so it was removed.
    deleted: bool,
    /// The kind of file written, to record when staging.
    mode: Option<FileMode>,
}

/// Resolves a conflicted file as a whole: the local or the remote version goes
/// into the work tree as the kind of file it is (link, executable, plain file),
/// or the file is removed when that side deleted it.
#[tauri::command]
pub async fn take_conflict_side(workdir: String, path: String, remote: bool) -> CmdResult<TakenSide> {
    blocking(move || {
        let state = conflicts::repo_conflicts(Path::new(&workdir)).map_err(err)?;
        let file = state.files.iter().find(|f| f.path == path).ok_or_else(|| format!("{path} is not conflicted"))?;
        let target = state.workdir.join(&file.path);
        match &file.stages[if remote { 2 } else { 1 }] {
            Some(stage) => {
                conflicts::write_stage(&state.workdir, &file.path, stage).map_err(err)?;
                Ok(TakenSide { deleted: false, mode: Some(stage.file_mode()) })
            }
            None => {
                if std::fs::symlink_metadata(&target).is_ok() {
                    std::fs::remove_file(&target).map_err(err)?;
                }
                Ok(TakenSide { deleted: true, mode: None })
            }
        }
    })
    .await
}

/// Stages resolved files: `git add`, or `git rm` for those resolved by deleting.
#[tauri::command]
pub async fn stage_conflicts(workdir: String, paths: Vec<(String, bool, Option<FileMode>)>) -> CmdResult<()> {
    blocking(move || {
        let paths: Vec<(String, Resolution)> = paths
            .into_iter()
            .map(|(p, delete, mode)| (p, if delete { Resolution::Delete } else { Resolution::WorkTree(mode) }))
            .collect();
        conflicts::stage(Path::new(&workdir), &paths).map_err(err)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version with bytes its encoding cannot read is not opened, since saving
    /// would change them; one that reads back exactly is.
    #[test]
    fn merge_refuses_inputs_it_would_change() {
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let (base, local) = (utf16("\u{feff}a\r\nb\r\nc\r\n"), utf16("\u{feff}A\r\nb\r\nc\r\n"));
        let labels = || ["local".to_string(), "base".to_string(), "remote".to_string()];
        let out = PathBuf::from("out.txt");
        let tab = |remote: &[u8]| new_tab(&base, &local, remote, out.clone(), labels(), None, false, None);
        let err = tab(b"\xff\xfea\x00\r\x00\n\x00X").err().expect("refused");
        assert!(err.contains("The remote version has bytes its encoding cannot read"), "{err}");
        let tab = tab(&utf16("\u{feff}a\r\nb\r\nC\r\n")).unwrap();
        assert!(tab.session.is_clean());
        assert_eq!(tab.session.result().encode().unwrap(), utf16("\u{feff}A\r\nb\r\nC\r\n"));
    }

    /// Another engine was chosen while the first still ran: what the first one makes
    /// of the merge is dropped, also when it is ready last.
    #[test]
    fn an_overtaken_syntax_merge_is_not_offered() {
        let labels = ["local".to_string(), "base".to_string(), "remote".to_string()];
        let mut tab =
            new_tab(b"a\nb\nc\n", b"a\nB\nc\n", b"a\nX\nc\n", "out.txt".into(), labels, None, false, None).unwrap();
        let (old, new) = (tab.structured.start(), tab.structured.start());
        tab.offer_structured(new, "new".into(), Some("a\nnew\nc\n"));
        let offered = |tab: &MergeTab| {
            let info = tab.info(1, None);
            (info.structured.unwrap().engine, info.suggestions)
        };
        let expected = ("new".to_string(), vec![(tab.session.conflicts()[0].block, "new\n".to_string())]);
        assert_eq!(offered(&tab), expected);
        tab.offer_structured(old, "old".into(), Some("a\nold\nc\n"));
        assert_eq!(offered(&tab), expected);
    }
}
