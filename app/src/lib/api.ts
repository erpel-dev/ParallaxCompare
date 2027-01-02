// Typed wrappers around the Tauri commands in src-tauri/src/commands.rs.
import { invoke } from "@tauri-apps/api/core";

export type SourceSpec =
  | { type: "local"; path: string }
  | { type: "gitRev"; repo: string; rev: string; subpath?: string }
  | { type: "gitWorktree"; repo: string };

export interface PullRequestInfo {
  url: string;
  number: number;
  title: string;
}

/** Something said in a pull request; `body` is Markdown from anyone who can comment. */
export interface PrNote {
  author: string | null;
  bot: boolean;
  body: string;
  created: string;
  url: string;
  /** GraphQL node ID and REST ID. */
  id: string;
  databaseId: number | null;
  canUpdate: boolean;
  canDelete: boolean;
  /** Written by the signed-in user. */
  own: boolean;
  /** Part of the signed-in user's pending review. */
  pending: boolean;
}

export interface PrReview {
  author: string | null;
  bot: boolean;
  state: "APPROVED" | "CHANGES_REQUESTED" | "COMMENTED" | "DISMISSED" | string;
  body: string;
  submitted: string | null;
  url: string;
}

/** Comments on one place of one file; lines are 1-based. */
export interface PrThread {
  path: string;
  side: "left" | "right";
  line: number | null;
  startLine: number | null;
  originalLine: number | null;
  resolved: boolean;
  outdated: boolean;
  fileLevel: boolean;
  severity: "Important" | "Nit" | "Pre-existing" | null;
  comments: PrNote[];
  /** GraphQL node ID; empty for a pending thread known only from REST. */
  id: string;
  canReply: boolean;
  canResolve: boolean;
  canUnresolve: boolean;
  pending: boolean;
}

/** The signed-in user's review that is not submitted yet. */
export interface PrPendingReview {
  id: string;
  body: string;
  commit: string | null;
  comments: number;
}

/** 1-based inclusive line ranges GitHub accepts comments on. */
export interface PrCommentable {
  left: [number, number][];
  right: [number, number][];
}

/** Where a new comment or reply goes: into the pending review (started if `id` is null). */
export interface PrIntoReview {
  id: string | null;
  pull: string;
  head: string;
}

export type PrWrite =
  | { kind: "reply"; thread: string; comment: number; body: string; review: PrIntoReview | null }
  | { kind: "comment"; path: string; side: "left" | "right"; start: number; end: number; body: string; head: string; review: PrIntoReview | null }
  | { kind: "resolve"; thread: string; resolved: boolean }
  | { kind: "edit"; comment: string; body: string }
  | { kind: "delete"; comment: string }
  | { kind: "submit"; review: PrIntoReview; event: "COMMENT" | "APPROVE" | "REQUEST_CHANGES"; body: string }
  | { kind: "discard"; review: string };

/** A finding CI attached to lines of the compared head (1-based). */
export interface PrAnnotation {
  path: string;
  startLine: number;
  endLine: number;
  level: "failure" | "warning" | "notice" | string;
  title: string | null;
  message: string;
  check: string;
  url: string | null;
}

export interface PrConversation {
  url: string;
  number: number;
  title: string;
  author: string | null;
  state: string;
  head: string;
  pinnedHead: string;
  reviews: PrReview[];
  comments: PrNote[];
  threads: PrThread[];
  annotations: PrAnnotation[];
  checks: { passed: number; failed: number; pending: number };
  truncated: boolean;
  id: string;
  viewer: string | null;
  canComment: boolean;
  /** The signed-in user opened the pull request. */
  own: boolean;
  review: PrPendingReview | null;
  /** Changed files and their commentable lines; empty when the head moved. */
  files: Record<string, PrCommentable>;
}

export interface PrCheckDetails {
  checks: PrConversation["checks"];
  annotations: PrAnnotation[];
  checksTruncated: boolean;
  annotationsTruncated: boolean;
}
export interface PrFileDetails { files: PrConversation["files"]; truncated: boolean; }

/** Whether a program the app starts works (see parallax_core::tools). */
export interface ToolCheck {
  name: string;
  state: "ok" | "missing" | "broken";
  detail: string;
}

/** git and gh for a pull request's host, checked before it is resolved. */
export interface PullRequestTools {
  host: string;
  git: ToolCheck;
  gh: ToolCheck;
  account: ToolCheck | null;
}

export interface PullRequestComparison extends PullRequestInfo {
  left: SourceSpec;
  right: SourceSpec;
}

/** Whether the text is a pull request URL `pull_request::PullRequestUrl` accepts. */
export function isPullRequestUrl(text: string): boolean {
  try {
    const url = new URL(text.trim());
    if (url.protocol !== "https:" || url.username || url.password) return false;
    const parts = url.pathname.split("/").filter(Boolean);
    const segment = (s: string | undefined) => !!s && /^[A-Za-z0-9._-]+$/.test(s) && s !== "." && s !== "..";
    if (!segment(parts[0]) || !segment(parts[1]) || parts[2] !== "pull") return false;
    const digits = parts[3] ?? "";
    if (!/^\d+$/.test(digits)) return false;
    const number = BigInt(digits);
    return number > 0n && number <= 0xffffffffffffffffn &&
      (parts.length === 4 || ["files", "commits", "checks", "changes", "overview"].includes(parts[4] ?? ""));
  } catch {
    return false;
  }
}

/** A source as text, the form the CLI and the path bars read: `repo@rev:sub` for Git. */
export function sourceText(spec: SourceSpec): string {
  switch (spec.type) {
    case "local":
      return spec.path;
    case "gitRev":
      return `${spec.repo}@${spec.rev}${spec.subpath ? `:${spec.subpath}` : ""}`;
    case "gitWorktree":
      return spec.repo;
  }
}

export interface FileHistory {
  /** The file in the working tree, when the repository has one. */
  worktree: SourceSpec | null;
  /** The commits that changed the file, newest first. */
  commits: (CommitInfo & { spec: SourceSpec })[];
}

/** The last `depth` parts of a source's path (a file or folder name by default), or its Git revision. */
/** A revision as people know it: the staged files are "staged", not their internal name. */
export const revLabel = (rev: string) => (rev === "~staged" ? "staged" : rev);

export function sourceName(spec: SourceSpec, depth = 1): string {
  if (spec.type === "gitRev") {
    const rev = revLabel(spec.rev);
    if (!spec.subpath) return rev;
    const repo = spec.repo.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "";
    const parts = [repo, ...spec.subpath.split("/")].filter(Boolean);
    return `${parts.slice(-depth).join("/")} (${rev})`;
  }
  const parts = sourceText(spec).replace(/[\\/]+$/, "").split(/[\\/:!]/).filter(Boolean);
  return parts.slice(-depth).join("/");
}

/** Files ignored by `.gitignore` rules: compared and marked, left out, or the rules not read. */
export type IgnoredFiles = "mark" | "hide" | "off";

export interface SourceOptions {
  expandArchives: boolean;
  ignored: IgnoredFiles;
}

export interface SourceInfo {
  kind: "folder" | "file" | "archive" | "gitRev" | "gitWorktree";
  display: string;
  rev: string | null;
  commit: string | null;
  commitSummary: string | null;
  writable: boolean;
}

export interface SessionInfo {
  id: number;
  left: SourceInfo;
  right: SourceInfo;
  isFile: boolean;
}

export type EntryKind = "file" | "dir" | "archive" | "symlink" | "submodule";
/** `pending` only while a compare runs: listed, not compared yet. */
export type Status = "same" | "similar" | "different" | "leftOnly" | "rightOnly" | "error" | "pending";

export interface Side {
  kind: EntryKind;
  size: number;
  mtime: number | null;
  /** Ignored by Git: matched by ignore rules and not tracked. */
  ignored?: boolean;
}

export interface Node {
  name: string;
  left: Side | null;
  right: Side | null;
  status: Status;
  children?: Node[];
  /**
   * The entries are not here and are loaded when the folder is opened: an
   * identical folder (the app holds only what differs), one skipped by its Git
   * tree id, or an archive not opened yet.
   */
  unexpanded?: boolean;
  /** For an identical folder sent without its entries: the files in it. */
  sameFiles?: number;
  message?: string;
}

export interface Summary {
  files: number;
  same: number;
  similar: number;
  different: number;
  leftOnly: number;
  rightOnly: number;
  errors: number;
  identicalSubtrees: number;
  elapsedMs: number;
}

export interface CompareResult {
  root: Node;
  summary: Summary;
  /** There are ARXML files, which can be compared as one model. */
  arxml?: boolean;
}

export type ArxmlStatus = "changed" | "moved" | "renamed" | "references" | "leftOnly" | "rightOnly";

/** An element that differs between two ARXML projects. */
export interface ArxmlElement {
  status: ArxmlStatus;
  /** The XML element, e.g. `I-SIGNAL`; `AUTOSAR` for what is outside the packages. */
  tag: string;
  paths: [string | null, string | null];
  /** Places in `ArxmlProject.files`. */
  files: [number[], number[]];
  movedFile: boolean;
  movedPackage: boolean;
  renamed: boolean;
  /** The label or condition of its variation point, when it has several variants. */
  variant: string | null;
  /** What differs, in a few words: `LENGTH 3 → 7`. */
  brief: string | null;
  /** The package it moved with, as a place in `ArxmlProject.packageMoves`. */
  packageMove: number | null;
}

/** All ARXML files of each side, compared as the one model they describe. */
export interface ArxmlProject {
  id: number;
  /** Never when there are `problems`: what could not be read may differ. */
  sameModel: boolean;
  files: [string[], string[]];
  renamed: [number, number][];
  packageMoves: { from: string; to: string; elements: number; whole: boolean }[];
  summary: {
    elements: [number, number];
    same: number;
    changed: number;
    moved: number;
    renamed: number;
    references: number;
    leftOnly: number;
    rightOnly: number;
    /** Of the changed ones, those that differ only in UUIDs, timestamps and checksums. */
    onlyIds: number;
  };
  elements: ArxmlElement[];
  /** Files that could not be read; their elements are missing. */
  problems: { side: 0 | 1; path: string; message: string }[];
  /** Elements that one side defines more than once, differently. */
  conflicts: { side: 0 | 1; path: string; tag: string; files: number[] }[];
}

export interface ArxmlElementDiff {
  /** For `fileRows` and `closeFileDiff`. */
  id: number;
  rows: number;
  rowRuns: RowRun[];
  stats: { changed: number; added: number; removed: number; minor: number };
}

export interface CompareOptions {
  mode: "quick" | "content";
  ignoreLineEndings: boolean;
  excludes: string[];
  /** Only files matching one of these globs are compared and shown; empty for all. */
  includes: string[];
  compareContents: boolean;
  /** Archive entries with equal CRC32 are decompressed and compared byte for byte. */
  verifyChecksums: boolean;
  /** Archives are opened during the compare; off, they are compared as files and opened when expanded. */
  openArchives: boolean;
  /** Files with equal content but other permissions or modification times are different. */
  compareMetadata: boolean;
  /** Details of ARXML files that do not count as differences. */
  arxml: ArxmlIgnore;
}

export interface ArxmlIgnore {
  /** UUID attributes, timestamps and checksums. */
  uuids: boolean;
  /** ADMIN-DATA elements: document revisions and vendor data. */
  adminData: boolean;
  comments: boolean;
  /** Lists that hold only references are matched by target. */
  referenceOrder: boolean;
}

export interface DiffOptions {
  whitespace: "exact" | "normalize" | "ignoreAll";
  ignoreCase: boolean;
  histogram: boolean;
}

export type RowKind = "equal" | "minor" | "changed" | "removed" | "added";

export interface LineView {
  n: number;
  t: string;
  /** Syntax colours: [start, end, 0xRRGGBB], UTF-16 offsets. */
  s: [number, number, number][];
  /** Changed character ranges. */
  m: [number, number][];
  /** Characters cut from the end of a very long line. */
  x?: number;
  /** Characters cut from the start of a very long line, so its first change shows. */
  o?: number;
  /** The file's last line, without the line break the other file has. */
  nn?: boolean;
}

export interface SearchOptions {
  matchCase: boolean;
  wholeWord: boolean;
  regex: boolean;
  /** The side searched. */
  side: "both" | "left" | "right";
}

/** A match: its row, side (0 left, 1 right) and UTF-16 offsets in the line. */
export interface Hit {
  row: number;
  side: 0 | 1;
  start: number;
  end: number;
}

export interface AppInfo {
  version: string;
  revision: string;
  os: string;
  arch: string;
  tempDir: string;
}

export interface SearchResult {
  hits: Hit[];
  truncated: boolean;
}

export interface RowView {
  k: RowKind;
  l: LineView | null;
  r: LineView | null;
}

export interface FileSide {
  exists: boolean;
  size: number;
  binary: boolean;
  encoding: string;
  lineEnding: "LF" | "CRLF" | "CR" | "Mixed" | "None";
  bom: boolean;
  lines: number;
  editable: boolean;
}

export type View =
  | "text"
  | "document"
  | "executable"
  | "firmware"
  | "firmwareSymbols"
  | "prettyXml"
  | "arxmlStructure"
  | "prettyJson"
  | "hex"
  | "image"
  | "model"
  | "chatTemplate"
  | "chatPreview"
  | "metadata"
  | "tokenizer"
  | "tensors"
  | "classOutline"
  | "bytecode"
  | "bytecodeLines"
  | "databaseSchema"
  | "databaseRows"
  | "dataSummary"
  | "modelGraph"
  | "wasmOutline"
  | "wasmText"
  | "assemblyOutline"
  | "il"
  | "androidXml"
  | "canDatabase"
  | "a2lObjects"
  | "memoryMap"
  | "debugSymbols"
  | "measurement"
  | "calibration"
  | "diagnostics"
  | "scoreConfiguration"
  | "definitions"
  | "flatbufferData"
  | "imageMetadata"
  | "mediaSummary"
  | "dependencies"
  | "notebook"
  | "notebookCode"
  | "normalizedYaml"
  | "normalizedToml"
  | "reflowedText"
  | "needs"
  | "templateOutline"
  | "conanGraph"
  | "normalizedConan"
  | "pythonOutline"
  | "perlOutline"
  | "rustOutline"
  | "jsOutline"
  | "xpandOutline"
  | "xtendOutline"
  | "ecucValues"
  | "table"
  | "certificate"
  | "email";

export interface ImageSideView {
  url: string;
  width: number;
  height: number;
  format: string;
}

export interface ImageView {
  left: ImageSideView | null;
  right: ImageSideView | null;
  mask: string | null;
  area: string | null;
  outline: string | null;
  differentPixels: number;
  totalPixels: number;
  bounds: [number, number, number, number] | null;
  /** What differs besides the pixels shown, such as later frames. */
  note: string | null;
}

export interface RowRun { start: number; end: number; kind: RowKind }

export interface FileDiffInfo {
  id: number;
  rows: number;
  sections: { start: number; end: number }[];
  rowRuns: RowRun[];
  stats: { changed: number; added: number; removed: number; minor: number };
  left: FileSide;
  right: FileSide;
  syntax: string | null;
  identical: boolean;
  view: View;
  views: { id: View; label: string }[];
  image: ImageView | null;
  note: string | null;
  /** Shown in its bytes: the view in which the files are equal. */
  equalView: { id: View; label: string } | null;
}

export type SideName = "left" | "right";

/** A position as JavaScript counts: line and UTF-16 column. */
export interface Pos {
  line: number;
  col: number;
}

/** A column past the end of the line: the end of the line. */
export const END = 0xffffffff;

export interface EditInfo {
  rows: number;
  sections: { start: number; end: number }[];
  rowRuns: RowRun[];
  stats: { changed: number; added: number; removed: number; minor: number };
  lines: [number, number];
  dirty: [boolean, boolean];
  exists: [boolean, boolean];
  canUndo: boolean;
  canRedo: boolean;
  identical: boolean;
  lineEndings: [FileSide["lineEnding"], FileSide["lineEnding"]];
  focusRow: number | null;
  copy: { side: "left" | "right"; first: number; before: number; after: number; undo: boolean } | null;
  caret: { row: number; line: number; col: number } | null;
  /** The size of each file as it was read or last saved. */
  sizes: [number, number];
  /** A save found the file changed on disk since it was read, and wrote nothing. */
  stale: boolean;
  /** Per side: why the edited text would no longer be a well-formed file (XML, JSON …). */
  problems: [EditProblem | null, EditProblem | null];
}

export interface EditProblem {
  /** "not valid XML: line 12, column 5: </B> closes <A>" */
  message: string;
  /** The row of the line the problem is on. */
  row: number | null;
}

export interface Operation {
  session: number;
  sequence: number;
}

export interface OpResult {
  nodes: (Node | null)[];
  error: string | null;
  notTrashed: string[];
}

export interface PathsChanged {
  session: number;
  paths: string[];
  full: boolean;
  /** The file comparison that saved, when the change came from a save. */
  origin?: number;
}

export interface RefInfo {
  name: string;
  shortId: string;
  /** Commit time, seconds since the Unix epoch (0 if unknown). */
  time: number;
}

/** A version of a side in a Git repository. */
export type Version = { type: "worktree" } | { type: "staged" } | { type: "rev"; rev: string };

/** What a side in a Git repository can be switched to. */
export interface Versions {
  repo: string;
  /** The side's path inside the repository; empty for its root. */
  path: string;
  current: Version;
  head: string | null;
  headShort: string | null;
  upstream: { name: string; shortId: string; fetched: number | null } | null;
  branches: RefInfo[];
  tags: RefInfo[];
  remotes: RefInfo[];
  hasWorktree: boolean;
}

/** A path completion; Tab enters an archive. */
export interface Completion {
  text: string;
  kind: "dir" | "archive" | "file" | "ref";
  detail?: string;
}

export interface CommitInfo {
  id: string;
  shortId: string;
  summary: string;
  time: number;
}

export interface RefList {
  head: string | null;
  branches: RefInfo[];
  remotes: RefInfo[];
  tags: RefInfo[];
  recentCommits: CommitInfo[];
}

export interface SourcePreview {
  kind: "empty" | "folder" | "file" | "archive" | "archivePath" | "gitRev" | "remote" | "needsRepository" | "error";
  spec: SourceSpec | null;
  gitRoot: string | null;
  gitSubpath: string;
  isFile: boolean | null;
  message: string | null;
}

/** What the command line asked for: a comparison (`git difftool`), a merge (`git mergetool`) or a repository's conflicts. */
export type StartupRequest =
  | { kind: "compare"; left: SourceSpec; right: SourceSpec; mergeBase: boolean }
  | { kind: "merge" }
  | { kind: "conflicts"; dir: string };

export type BlockKind = "unchanged" | "local" | "remote" | "same" | "conflict";
/** What a block of the merge result holds. */
export type Choice = "auto" | "unresolved" | "local" | "remote" | "localRemote" | "remoteLocal" | "base" | "edited" | "syntax";

export type MergeRequest =
  | { kind: "sources"; base: SourceSpec | null; local: SourceSpec; remote: SourceSpec; output: string }
  | { kind: "repo"; workdir: string; path: string }
  | { kind: "startup" };

export interface ConflictInfo {
  block: number;
  choice: Choice;
  inputRow: number;
  resultRow: number;
  /** The syntax-aware merge has a solution for it. */
  suggestion: boolean;
  /** That solution still holds smaller conflicts. */
  partial: boolean;
}

/** What the syntax-aware merge offered for a merge. */
export interface StructuredMerge {
  /** The engine and its version: "weave 0.6.1". */
  engine: string;
  /** The engine has no result of its own for this file. */
  declined: boolean;
  /** Conflicts it solved; each is offered on its conflict. */
  solved: number;
  /** Conflicts it made smaller; offered the same way. */
  narrowed: number;
  /** Conflicts its result still has. */
  conflicts: number;
  /** Its result is offered as a whole only. */
  whole: boolean;
}

/** A syntax-aware merge engine: "weave 0.6.1", or mergiraf and its program. */
export interface SyntaxEngine {
  name: string;
  path: string | null;
}

export interface MergeInfo {
  id: number;
  title: string;
  output: string;
  /** Local, base, remote. */
  labels: [string, string, string];
  syntax: string | null;
  inputRows: number;
  resultRows: number;
  stats: { automatic: number; conflicts: number; unresolved: number };
  conflicts: ConflictInfo[];
  /** First input row and first result row of each block. */
  blockRows: [number, number][];
  dirty: boolean;
  clean: boolean;
  canUndo: boolean;
  canRedo: boolean;
  /** Git's own result is in the work tree and differs from this merge. */
  gitResult: boolean;
  /** Started as `git mergetool`. */
  startup: boolean;
  repo: [string, string] | null;
  structured: StructuredMerge | null;
  /** The syntax-aware solution by conflict block. */
  suggestions: [number, string][];
  encoding: string;
  changed?: number;
}

/** A row of the inputs: base, local and remote lines side by side. */
export interface InputRowView {
  k: BlockKind;
  i: number;
  b: LineView | null;
  l: LineView | null;
  r: LineView | null;
}

/** A row of the result: a line, or (l = null) the header above a conflict. */
export interface ResultRowView {
  k: BlockKind;
  c: Choice;
  i: number;
  l: LineView | null;
}

export type ConflictKind = "bothModified" | "bothAdded" | "deletedByUs" | "deletedByThem" | "addedByUs" | "addedByThem" | "bothDeleted";

/** The kind of file a Git mode records. */
export type FileMode = "regular" | "executable" | "symlink" | "gitlink";

export interface RepoConflicts {
  workdir: string;
  summary: string;
  labels: { local: string; base: string; remote: string };
  /** `special`: a link or a submodule rather than a file, on either side. */
  files: { path: string; kind: ConflictKind; text: boolean; special: FileMode | null }[];
}

export const noArxmlIgnore = (): ArxmlIgnore => ({ uuids: false, adminData: false, comments: false, referenceOrder: false });

export const defaultCompareOptions = (): CompareOptions => ({
  mode: "content",
  ignoreLineEndings: true,
  excludes: [".git", ".svn", ".hg"],
  includes: [],
  compareContents: true,
  verifyChecksums: false,
  openArchives: false,
  compareMetadata: false,
  arxml: noArxmlIgnore(),
});

export const defaultDiffOptions = (): DiffOptions => ({ whitespace: "exact", ignoreCase: false, histogram: false });

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  startupRequest: () => invoke<StartupRequest | null>("startup_request"),
  openMerge: (request: MergeRequest) => invoke<MergeInfo>("open_merge", { request }),
  closeMerge: (id: number) => invoke<void>("close_merge", { id }),
  mergeInfo: (id: number) => invoke<MergeInfo>("merge_info", { id }),
  mergeInputRows: (id: number, start: number, count: number) =>
    invoke<InputRowView[]>("merge_input_rows", { id, start, count, theme: theme() }),
  mergeResultRows: (id: number, start: number, count: number) =>
    invoke<ResultRowView[]>("merge_result_rows", { id, start, count, theme: theme() }),
  mergeResolve: (id: number, block: number, choice: Choice) => invoke<MergeInfo>("merge_resolve", { id, block, choice }),
  mergeEdit: (id: number, from: { line: number; col: number }, to: { line: number; col: number }, text: string) =>
    invoke<MergeInfo>("merge_edit", { id, from, to, text }),
  mergeResultText: (id: number, start: number, end: number) => invoke<string>("merge_result_text", { id, start, end }),
  mergeInputLine: (id: number, column: number, line: number) => invoke<string>("merge_input_line", { id, column, line }),
  mergeUndo: (id: number, redo: boolean) => invoke<MergeInfo>("merge_undo", { id, redo }),
  mergeUseGitResult: (id: number) => invoke<MergeInfo>("merge_use_git_result", { id }),
  syntaxEngine: (engine: string, mergiraf: string | null) => invoke<SyntaxEngine>("syntax_engine", { engine, mergiraf }),
  mergeStructured: (id: number, engine: string, mergiraf: string | null) =>
    invoke<MergeInfo>("merge_structured", { id, engine, mergiraf }),
  mergeUseStructuredResult: (id: number) => invoke<MergeInfo>("merge_use_structured_result", { id }),
  /** Conflicts left, or `null` when the engine declined the file. */
  structuredMergeConflict: (workdir: string, path: string, engine: string, mergiraf: string | null, write: boolean) =>
    invoke<number | null>("structured_merge_conflict", { workdir, path, engine, mergiraf, write }),
  /** `stale`: not saved, the file changed on disk since; `overwrite` saves anyway. */
  mergeSave: (id: number, withMarkers: boolean, overwrite: boolean) =>
    invoke<{ info: MergeInfo; clean: boolean; stale: boolean }>("merge_save", { id, withMarkers, overwrite }),
  repoConflicts: (dir: string) => invoke<RepoConflicts>("repo_conflicts", { dir }),
  takeConflictSide: (workdir: string, path: string, remote: boolean) =>
    invoke<{ deleted: boolean; mode: FileMode | null }>("take_conflict_side", { workdir, path, remote }),
  /** Each path with whether it is deleted, and the kind of file to record when a whole version was taken. */
  stageConflicts: (workdir: string, paths: [string, boolean, FileMode | null][]) => invoke<void>("stage_conflicts", { workdir, paths }),
  gitRefs: (repo: string) => invoke<RefList>("git_refs", { repo }),
  parseSource: (text: string) => invoke<SourceSpec>("parse_source", { text }),
  previewSource: (text: string, spec: SourceSpec | null = null) => invoke<SourcePreview>("preview_source", { text, spec }),
  pullRequestTools: (url: string) => invoke<PullRequestTools>("pull_request_tools", { url }),
  resolvePullRequest: (url: string) => invoke<PullRequestComparison>("resolve_pull_request", { url }),
  pullRequestChecks: (url: string, head: string) => invoke<PrCheckDetails>("pull_request_checks", { url, head }),
  pullRequestFiles: (url: string) => invoke<PrFileDetails>("pull_request_files", { url }),
  pullRequestConversation: (url: string, head: string) => invoke<PrConversation>("pull_request_conversation", { url, head }),
  pullRequestWrite: (url: string, change: PrWrite) => invoke<void>("pull_request_write", { url, change }),
  openPullRequestLink: (url: string, link: string) => invoke<void>("open_pull_request_link", { url, link }),
  /** Opens Files changed at lines of a file (1-based), where GitHub offers to comment on them. */
  openPullRequestLines: (url: string, path: string, side: SideName, start: number, end: number) =>
    invoke<void>("open_pull_request_lines", { url, path, side, start, end }),
  rowsOfLines: (id: number, side: SideName, lines: number[]) => invoke<number[]>("rows_of_lines", { id, side, lines }),
  sideSource: (id: number, left: boolean, rel: string) => invoke<SourceSpec>("side_source", { id, left, rel }),
  completePath: (text: string) => invoke<Completion[]>("complete_path", { text }),
  sideVersions: (spec: SourceSpec) => invoke<Versions>("side_versions", { spec }),
  versionSpec: (spec: SourceSpec, version: Version) => invoke<SourceSpec>("version_spec", { spec, version }),
  changedFiles: (repo: string, path: string | null = null) => invoke<number | null>("changed_files", { repo, path }),
  gitMergeBase: (repo: string, a: string, b: string) => invoke<string>("git_merge_base", { repo, a, b }),
  gitFetch: (repo: string) => invoke<void>("git_fetch", { repo }),
  sourceParent: (spec: SourceSpec) => invoke<SourceSpec | null>("source_parent", { spec }),
  openSource: (spec: SourceSpec, reveal: boolean) => invoke<void>("open_source", { spec, reveal }),
  fileHistory: (spec: SourceSpec) => invoke<FileHistory>("file_history", { spec }),
  openSession: (left: SourceSpec, right: SourceSpec, options: SourceOptions, mergeBase: boolean) =>
    invoke<SessionInfo>("open_session", { left, right, options, mergeBase }),
  closeSession: (id: number) => invoke<void>("close_session", { id }),
  /** `invalidate`: a refresh, which reads cached archives and folder snapshots again. */
  runCompare: (id: number, options: CompareOptions, invalidate = false, runId = 0) =>
    invoke<CompareResult>("run_compare", { id, options, invalidate, runId }),
  compareArxmlProject: (id: number, options: CompareOptions, invalidate = false) =>
    invoke<ArxmlProject>("compare_arxml_project", { id, options, invalidate }),
  closeArxmlProject: (id: number) => invoke<void>("close_arxml_project", { id }),
  openArxmlElement: (id: number, project: number, index: number) =>
    invoke<ArxmlElementDiff>("open_arxml_element", { id, project, index }),
  /** The row of a file comparison that shows an element. */
  locateArxmlElement: (id: number, paths: [string | null, string | null], tag: string) =>
    invoke<number | null>("locate_arxml_element", { id, paths, tag }),
  /** `fresh`: only as a new file. */
  saveArxmlReport: (id: number, project: number, path: string, fresh: boolean, options: CompareOptions) =>
    invoke<void>("save_arxml_report", { id, project, path, fresh, options }),
  cancelCompare: (id: number) => invoke<void>("cancel_compare", { id }),
  /** The entries of a folder that came without them; `deep`: with everything below it. */
  expand: (id: number, path: string, options: CompareOptions, deep = false) =>
    invoke<Node>("expand", { id, path, options, deep }),
  copyEntries: (operation: Operation, paths: string[], toRight: boolean, options: CompareOptions) =>
    invoke<OpResult>("copy_entries", { operation, paths, toRight, options }),
  deleteEntries: (operation: Operation, paths: string[], left: boolean, permanent: boolean, options: CompareOptions) =>
    invoke<OpResult>("delete_entries", { operation, paths, left, permanent, options }),
  cancelOp: (id: number) => invoke<void>("cancel_op", { id }),
  /** `changed`: the changes themselves, which may lie inside folders whose entries are not loaded. */
  refreshPaths: (id: number, paths: string[], options: CompareOptions, changed: string[] = []) =>
    invoke<(Node | null)[]>("refresh_paths", { id, paths, options, changed }),
  openFileDiff: (id: number, path: string, options: DiffOptions, syntax: string | null, view: View | null, companions: [string | null, string | null] | null = null, arxml: ArxmlIgnore | null = null) =>
    invoke<FileDiffInfo>("open_file_diff", { id, path, options, syntax, view, companions, arxml }),
  fileRows: (id: number, start: number, count: number, theme: "dark" | "light", focus: Hit | null = null) =>
    invoke<RowView[]>("file_rows", { id, start, count, theme, focus }),
  searchDiff: (id: number, query: string, options: SearchOptions) =>
    invoke<SearchResult>("search_diff", { id, query, options }),
  closeFileDiff: (id: number) => invoke<void>("close_file_diff", { id }),
  editText: (id: number, side: SideName, from: Pos, to: Pos, text: string, caret: number | null) =>
    invoke<EditInfo>("edit_text", { id, side, from, to, text, caret }),
  insertLine: (id: number, side: SideName, row: number, text: string) =>
    invoke<EditInfo>("insert_line", { id, side, row, text }),
  copyRows: (id: number, start: number, end: number, to: SideName) =>
    invoke<EditInfo>("copy_rows", { id, start, end, to }),
  rowsText: (id: number, side: SideName, start: number, end: number) =>
    invoke<string>("rows_text", { id, side, start, end }),
  replaceRows: (id: number, side: SideName, start: number, end: number, text: string, replace: boolean) =>
    invoke<EditInfo>("replace_rows", { id, side, start, end, text, replace }),
  comparePairs: (id: number, pairs: [string, string][], options: CompareOptions) =>
    invoke<{ status: Node["status"]; message: string | null }[]>("compare_pairs", { id, pairs, options }),
  copyFileAs: (operation: Operation, from: string, to: string, toRight: boolean, options: CompareOptions) =>
    invoke<OpResult>("copy_file_as", { operation, from, to, toRight, options }),
  setLineEndings: (id: number, side: SideName, ending: "LF" | "CRLF" | "CR") =>
    invoke<EditInfo>("set_line_endings", { id, side, ending }),
  undo: (id: number) => invoke<EditInfo>("undo", { id }),
  redo: (id: number) => invoke<EditInfo>("redo", { id }),
  updateDiff: (id: number, options: DiffOptions, syntax: string | null) =>
    invoke<EditInfo>("update_diff", { id, options, syntax }),
  saveSide: (id: number, side: SideName, overwrite: boolean) => invoke<EditInfo>("save_side", { id, side, overwrite }),
  syntaxNames: () => invoke<string[]>("syntax_names"),
};

export function theme(): "dark" | "light" {
  // The theme chosen in Preferences wins over the system's.
  const chosen = document.documentElement.dataset.theme;
  if (chosen === "light" || chosen === "dark") return chosen;
  return window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
}

