<script lang="ts">
  import { Feedback } from "./feedback.svelte";
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { ask } from "./confirm.svelte";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { LineEditor } from "./lineEditor.svelte";
  import { api, END, type Choice, type InputRowView, type LineView, type MergeInfo, type MergeRequest, type ResultRowView } from "./api";
  import { notify } from "./toast.svelte";
  import { RowPane, ROW } from "./rowPane.svelte";
  import { syntaxMerge } from "./syntaxMerge.svelte";
  import { scaledWheel, spacerHeight, windowOffset } from "./vscroll";

  let {
    request,
    onInfo,
    onDirty,
    onSaved,
  }: {
    request: MergeRequest;
    /** The merge was opened or changed. */
    onInfo?: (info: MergeInfo) => void;
    onDirty?: (dirty: boolean) => void;
    /** The result was written; `clean` without conflict markers. */
    onSaved?: (clean: boolean) => void;
  } = $props();

  // Raw: replaced as a whole after every change.
  let info = $state.raw<MergeInfo | null>(null);
  let error = $state("");
  let loading = $state(true);
  let destroyed = false;
  const feedback = new Feedback<{ block: number; choice: Choice }>();

  function chosen(block: number, column: number) {
    const cue = feedback.value;
    if (!cue || block !== cue.block) return;
    const both = cue.choice === "localRemote" || cue.choice === "remoteLocal";
    if (both ? column !== 1 : cue.choice === ["local", "base", "remote"][column]) return "choice";
  }

  const inputs = new RowPane<InputRowView>((start, count) => (info ? api.mergeInputRows(info.id, start, count) : Promise.resolve([])));
  const results = new RowPane<ResultRowView>((start, count) => (info ? api.mergeResultRows(info.id, start, count) : Promise.resolve([])));

  let topEl = $state<HTMLDivElement>();
  let resultEl = $state<HTMLDivElement>();
  let root = $state<HTMLDivElement>();
  /** Share of the height the inputs take; the result gets the rest. */
  let split = $state(0.5);
  /** The conflict the keyboard acts on (Alt+arrows): its block. */
  let current = $state<number | null>(null);
  let savedNote = $state("");

  // Editing a result line.
  type Line = { line: number; text: string };
  /** Where the caret goes: a column from the line's start, or from its end. */
  type Caret = { line: number; col: number; fromEnd?: boolean };
  const editor = new LineEditor<Line, Caret, MergeInfo>({
    find: findCaret,
    openAt: openEditor,
    reveal: (line) => revealLine(line.line),
    focus: () => root?.focus({ preventScroll: true }),
    leave: () => void sendLine(editor.draft),
    key: (e, typing) => (typing ? editKey(e) : onKey(e)),
    paste: (text, typing) => typing && pasteText(text),
  });
  // Edits run one after another, in the order they were made.
  let queue: Promise<unknown> = Promise.resolve();

  // The syntax-aware merge (built in, or mergiraf), unless it is turned off.
  /** The latest run of the syntax-aware merge; one started before it no longer counts. */
  type StructuredRun = { run: number } & ({ name: "idle" | "running" } | { name: "failed"; error: string });
  let structured = $state.raw<StructuredRun>({ run: 0, name: "idle" });
  let syntaxMenu = $state(false);
  /** The syntax-aware result shown: from the engine chosen now, not one chosen before. */
  const active = $derived(
    syntaxMerge.enabled && !!syntaxMerge.found && !!info?.structured && info.structured.engine === syntaxMerge.found.name,
  );
  /** The syntax-aware solution by block. */
  const suggestionText = $derived(new Map(active ? (info?.suggestions ?? []) : []));
  const conflictOf = $derived(new Map((info?.conflicts ?? []).map((c) => [c.block, c])));
  /** Open conflicts the syntax-aware merge solved completely. */
  const openSuggestions = $derived(
    active ? (info?.conflicts ?? []).filter((c) => c.suggestion && !c.partial && c.choice === "unresolved") : [],
  );

  /** Conflict number (1-based) by block. */
  const conflictNo = $derived(new Map((info?.conflicts ?? []).map((c, i) => [c.block, i + 1])));
  const anyDirty = $derived(!!info?.dirty || editor.unsaved);
  $effect(() => onDirty?.(anyDirty));

  onMount(async () => {
    try {
      const opened = await api.openMerge(request);
      if (destroyed) {
        api.closeMerge(opened.id);
        return;
      }
      apply(opened, true);
      runStructured();
      const first = opened.conflicts.find((c) => c.choice === "unresolved") ?? opened.conflicts[0];
      await tick();
      if (first) goTo(first.block);
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  });

  onDestroy(() => {
    destroyed = true;
    if (info) api.closeMerge(info.id);
  });

  function apply(next: MergeInfo, first = false) {
    feedback.show(null);
    info = next;
    whole = null;
    if (first) inputs.reset(next.inputRows);
    results.reset(next.resultRows);
    onInfo?.(next);
  }

  /** Runs a change in order, and shows its result. */
  function change(run: () => Promise<MergeInfo>): Promise<MergeInfo | undefined> {
    cancelAdvance();
    const next = queue.then(run).then(
      (i) => {
        if (!destroyed) apply(i);
        return i;
      },
      (e) => {
        error = String(e);
        return undefined;
      },
    );
    queue = next;
    return next;
  }

  // ---- conflicts ----

  // Keep the chosen rows in view for the input/result flash. A new
  // interaction takes priority over an outstanding automatic scroll.
  let advance: { block: number; timer: ReturnType<typeof setTimeout> } | undefined;
  let navigation = 0;
  function cancelAdvance() {
    navigation++;
    clearTimeout(advance?.timer);
    advance = undefined;
  }
  onDestroy(cancelAdvance);

  function choose(block: number, choice: Choice) {
    if (!info) return;
    const id = info.id;
    current = block;
    const result = change(() => api.mergeResolve(id, block, choice));
    const request = navigation;
    result.then((i) => {
      if (!i || request !== navigation || !i.conflicts.some((c) => c.block === block && c.choice === choice)) return;
      feedback.show({ block, choice });
      // On to the next open conflict, as F8 would.
      if (choice !== "auto" && choice !== "unresolved") {
        const next = i.conflicts.find((c) => c.choice === "unresolved" && c.block > block) ?? i.conflicts.find((c) => c.choice === "unresolved");
        if (next) {
          const [top, bottom] = i.blockRows[next.block];
          const visible = (pane: RowPane<unknown>, row: number) =>
            row * ROW >= pane.scrollTop * pane.scale && (row + 1) * ROW <= pane.scrollTop * pane.scale + pane.viewHeight;
          if (visible(inputs, top) && visible(results, bottom)) current = next.block;
          else advance = { block: next.block, timer: setTimeout(() => goTo(next.block), 500) };
        }
      }
    });
  }

  // ---- scrolling sideways: each input column and the result on its own ----

  /** How far local, base, remote and the result are scrolled sideways, in pixels. */
  let hx = $state([0, 0, 0, 0]);
  let hbars = $state<(HTMLDivElement | undefined)[]>([undefined, undefined, undefined, undefined]);
  /**
   * How wide each column's scroll range is, in pixels: the widest line in view as
   * drawn, measured rather than counted in characters, since tabs, wide characters
   * and fallback fonts make lines wider or narrower than their length.
   */
  let widest = $state([0, 0, 0, 0]);

  function measureWidths() {
    const w = [0, 0, 0, 0];
    const range = document.createRange();
    const take = (code: Element | null, k: number) => {
      const cell = code?.parentElement;
      if (!code || !cell) return;
      range.selectNodeContents(code);
      // From the cell's left edge (past the line number) to the end of the text, and a little room.
      const start = code.getBoundingClientRect().left - cell.getBoundingClientRect().left;
      w[k] = Math.max(w[k], Math.ceil(start + range.getBoundingClientRect().width + 16));
    };
    for (const row of topEl?.querySelectorAll(".irow") ?? []) {
      row.querySelectorAll(":scope > .cell").forEach((cell, k) => take(cell.querySelector(":scope > .code"), k));
    }
    for (const code of resultEl?.querySelectorAll(".rrow > .code") ?? []) take(code, 3);
    if (w.some((x, k) => x !== widest[k])) widest = w;
  }

  // Measured again whenever other rows are drawn.
  $effect(() => {
    void topRows;
    void resultRows;
    tick().then(measureWidths);
  });

  /** A sideways wheel (or Shift+wheel) scrolls that column; returns whether it did. */
  function wheelSideways(e: WheelEvent, column: number): boolean {
    const dx = e.deltaX || (e.shiftKey ? e.deltaY : 0);
    const bar = hbars[column];
    if (!dx || !bar) return false;
    bar.scrollLeft += dx;
    return true;
  }

  /** The input column under the pointer. */
  function columnAt(e: WheelEvent): number {
    const r = topEl!.getBoundingClientRect();
    return Math.max(0, Math.min(2, Math.floor(((e.clientX - r.left) / r.width) * 3)));
  }

  function wheelTop(e: WheelEvent) {
    if (wheelSideways(e, columnAt(e))) e.preventDefault();
    else onWheel(e, topEl, inputs);
  }

  function wheelResult(e: WheelEvent) {
    if (wheelSideways(e, 3)) e.preventDefault();
    else onWheel(e, resultEl, results);
  }

  /** Starts typing into an empty result. */
  function editEmpty() {
    if (info && editor.state.name === "closed") editor.open({ line: 0, text: "" });
  }

  // ---- syntax-aware merge ----

  /** Asks the syntax-aware merge for solutions, in the background; the line merge stays as it is. */
  async function runStructured(again = false) {
    const run = structured.run + 1;
    structured = { run, name: "idle" };
    const found = await syntaxMerge.detect(again);
    if (!found || !info || destroyed || run !== structured.run) return;
    const id = info.id;
    structured = { run, name: "running" };
    try {
      await api.mergeStructured(id, syntaxMerge.engine, syntaxMerge.program);
      // Read back in order with any edit made meanwhile.
      if (!destroyed && run === structured.run) await change(() => api.mergeInfo(id));
      if (run === structured.run) structured = { run, name: "idle" };
    } catch (e) {
      if (run === structured.run) structured = { run, name: "failed", error: String(e) };
    }
  }

  function applySuggestions() {
    if (!info) return;
    const id = info.id;
    for (const c of openSuggestions) change(() => api.mergeResolve(id, c.block, "syntax"));
  }

  function useStructured() {
    if (!info) return;
    const id = info.id;
    change(() => api.mergeUseStructuredResult(id));
  }

  function settingsChanged() {
    syntaxMerge.save();
    if (syntaxMerge.enabled) runStructured(true);
    else structured = { run: structured.run + 1, name: "idle" };
  }

  function goTo(block: number) {
    cancelAdvance();
    if (!info) return;
    current = block;
    const at = info.blockRows[block];
    if (!at) return;
    scrollPane(topEl, inputs, at[0]);
    scrollPane(resultEl, results, at[1]);
  }

  /** Scrolls so that `row` shows a few rows below the top. */
  function scrollPane(el: HTMLDivElement | undefined, pane: RowPane<unknown>, row: number) {
    if (!el) return;
    const target = Math.max(0, row - 3) * ROW;
    el.scrollTop = target / pane.scale;
    pane.scrollTop = el.scrollTop;
    pane.ensure();
  }

  function step(forward: boolean) {
    if (!info || !info.conflicts.length) return;
    const list = info.conflicts.some((c) => c.choice === "unresolved") ? info.conflicts.filter((c) => c.choice === "unresolved") : info.conflicts;
    const at = current ?? -1;
    const next = forward ? (list.find((c) => c.block > at) ?? list[0]) : ([...list].reverse().find((c) => c.block < at) ?? list[list.length - 1]);
    goTo(next.block);
  }

  // ---- scrolling the panes together, by block ----

  /** The block of a row, and the row's offset in it, by the first rows of the blocks. */
  function blockAt(row: number, which: 0 | 1): [number, number] {
    const rows = info?.blockRows ?? [];
    let lo = 0;
    let hi = rows.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (rows[mid][which] <= row) lo = mid;
      else hi = mid - 1;
    }
    return [lo, row - (rows[lo]?.[which] ?? 0)];
  }

  function onScroll(which: 0 | 1) {
    const [el, pane, other, otherPane] = which === 0 ? [topEl, inputs, resultEl, results] : [resultEl, results, topEl, inputs];
    // A jump sets both scroll positions. Ignore each pane's resulting
    // event independently, since they can clamp at different heights.
    if (!el || pane.scrollTop === el.scrollTop) return;
    pane.scrollTop = el.scrollTop;
    pane.ensure();
    if (!other || !info) return;
    const row = Math.floor((el.scrollTop * pane.scale) / ROW);
    const [block, offset] = blockAt(row, which);
    const start = info.blockRows[block][1 - which];
    const end = info.blockRows[block + 1]?.[1 - which] ?? otherPane.total;
    const target = (start + Math.min(offset, Math.max(0, end - start - 1))) * ROW + (((el.scrollTop * pane.scale) % ROW) as number);
    other.scrollTop = target / otherPane.scale;
    otherPane.scrollTop = other.scrollTop;
    otherPane.ensure();
  }

  function onWheel(e: WheelEvent, el: HTMLDivElement | undefined, pane: RowPane<unknown>) {
    if (el && scaledWheel(el, pane.scale, e, ROW)) e.preventDefault();
  }

  // ---- editing the result ----

  /** The row showing result line `line`; null when there is no such line. */
  function rowOf(line: number): number | null {
    if (!info || line < 0) return null;
    // Each conflict has a header row above its lines.
    let row = line;
    for (const c of info.conflicts) if (c.resultRow <= row) row++;
    return row < results.total ? row : null;
  }

  function revealLine(line: number) {
    const row = rowOf(line);
    if (row === null) return;
    const top = results.scrollTop * results.scale;
    if (row * ROW < top || (row + 1) * ROW > top + results.viewHeight) scrollPane(resultEl, results, row);
  }

  /** Very long lines are shown cut; the whole line is fetched to edit it. Null when that failed. */
  let whole: { line: number; text: string | null | undefined } | null = null;
  async function fetchWhole(line: number) {
    if (!info) return;
    const mine = (whole = { line, text: undefined as string | null | undefined });
    try {
      mine.text = (await api.mergeResultText(info.id, line, line + 1)).replace(/\r?\n$|\r$/, "");
    } catch (e) {
      mine.text = null;
      error = String(e);
    }
    if (whole === mine) editor.place();
  }

  /** The row of the line the caret goes to, once it can be edited. */
  function findCaret({ line }: Caret): number | null | undefined {
    const row = rowOf(line);
    if (row === null) return null;
    if (!results.has(row)) {
      revealLine(line);
      return undefined;
    }
    const shown = results.row(row)?.l;
    if (shown?.n !== line) return null;
    if (shown.x || shown.o) {
      if (whole?.line !== line) fetchWhole(line);
      if (whole?.text === undefined) return undefined;
      if (whole.text === null) {
        // Asked for again by the next click.
        whole = null;
        return null;
      }
    }
    return row;
  }

  function openEditor(at: number, { line, col, fromEnd }: Caret) {
    const row = results.row(at);
    if (!row?.l) return;
    const text = row.l.x || row.l.o ? (whole?.text ?? "") : row.l.t;
    if (row.k === "conflict") current = row.i;
    editor.open({ line, text }, fromEnd ? Math.max(0, text.length - col) : col);
  }

  // The rows of the caret's line arrived.
  $effect(() => {
    void results.version;
    untrack(() => editor.place());
  });

  /** A click on a line puts the caret at its end. */
  function clickLine(line: number) {
    // Also a click into the input itself.
    if (editor.busy || editor.line?.line === line) return;
    const to: Caret = { line, col: END };
    if (editor.changed) sendLine(editor.draft, () => to);
    else editor.moveTo(to);
  }

  /** A changed line is sent by the click on the other one, not already as the button goes
   *  down: that would fetch the rows again, and the click would reach none. */
  function keepEditor(e: MouseEvent, line: number) {
    if (editor.changed && editor.line?.line !== line) e.preventDefault();
  }

  /** Runs a change after which typing goes on at `next`. */
  function caretChange(run: () => Promise<MergeInfo>, next: Caret, leave = false) {
    const id = editor.send(() => next, leave);
    change(run).then((i) => {
      editor.settle(id, i);
      editor.place();
    });
  }

  /** Sends `text` for the line being edited; the caret then goes to `next`, or the line is left. */
  function sendLine(text: string, next?: () => Caret): Promise<unknown> {
    const at = editor.openLine;
    if (!at || !info) return Promise.resolve();
    const id = info.id;
    const run = () => api.mergeEdit(id, { line: at.line, col: 0 }, { line: at.line, col: END }, text);
    if (next) {
      caretChange(run, next());
      return queue;
    }
    editor.close();
    return text === at.text ? Promise.resolve() : change(run);
  }

  function editKey(e: KeyboardEvent) {
    if (editor.hold(e) || editor.state.name !== "typing" || !info) return;
    const id = info.id;
    const { line, text: original } = editor.state.line;
    const { text: draft, from: a, to: b } = editor.typed;
    const mod = e.ctrlKey || e.metaKey;
    if (e.key === "Escape") {
      editor.close();
      root?.focus();
    } else if (e.key === "Enter") {
      // Splits the line; typing goes on in the new line.
      sendLine(draft.slice(0, a) + "\n" + draft.slice(b), () => ({ line: line + 1, col: 0 }));
    } else if ((e.key === "ArrowUp" || e.key === "ArrowDown") && !e.shiftKey && !e.altKey) {
      const to: Caret = { line: line + (e.key === "ArrowUp" ? -1 : 1), col: a };
      if (draft === original) editor.moveTo(to);
      else if (rowOf(to.line) !== null) sendLine(draft, () => to);
      else sendLine(draft);
    } else if (e.key === "Backspace" && a === 0 && b === 0 && line > 0) {
      // Joins the line to the one above.
      caretChange(() => api.mergeEdit(id, { line: line - 1, col: END }, { line, col: END }, draft), { line: line - 1, col: draft.length, fromEnd: true });
    } else if (e.key === "Delete" && a === draft.length && b === a && rowOf(line + 1) !== null) {
      // Joins the line below to this one.
      caretChange(() => api.mergeEdit(id, { line, col: 0 }, { line: line + 1, col: 0 }, draft), { line, col: draft.length });
    } else if (e.key === "Tab" && !mod) {
      editor.insert("\t");
    } else if (mod && e.key === "s") {
      save();
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
  }

  function onPaste(e: ClipboardEvent) {
    if (editor.holdPaste(e)) return;
    const text = e.clipboardData?.getData("text/plain") ?? "";
    if (!/[\r\n]/.test(text)) return;
    e.preventDefault();
    pasteText(text);
  }

  /** Pastes into the line editor; several lines become lines of the result, with the caret after them. */
  function pasteText(text: string) {
    if (!/[\r\n]/.test(text)) return editor.insert(text);
    const line = editor.openLine?.line;
    if (line === undefined) return;
    const { text: draft, from: a, to: b } = editor.typed;
    const tail = draft.slice(b);
    const breaks = text.match(/\r\n|\r|\n/g)?.length ?? 0;
    sendLine(draft.slice(0, a) + text + tail, () => ({ line: line + breaks, col: tail.length, fromEnd: true }));
  }

  // ---- whole input lines ----

  /** A long input line shown whole, read-only: the panes show at most 10,000 characters of it. */
  let inspected = $state<{ title: string; text: string } | null>(null);

  async function inspect(column: number, line: number) {
    if (!info) return;
    try {
      const text = (await api.mergeInputLine(info.id, column, line)).replace(/\r?\n$|\r$/, "");
      const side = ["Local", "Base", "Remote"][column];
      inspected = { title: `${side}, line ${line + 1} · ${text.length.toLocaleString()} characters`, text };
    } catch (e) {
      error = String(e);
    }
  }

  async function copyInspected() {
    if (!inspected) return;
    try {
      await navigator.clipboard.writeText(inspected.text);
      notify("Copied the line.", "info");
    } catch (e) {
      notify(String(e));
    }
  }

  // ---- saving, undo ----

  async function save() {
    if (!info) return;
    await sendLine(editor.draft);
    await queue;
    if (!info) return;
    let markers = false;
    if (!info.clean) {
      const left = info.stats.unresolved;
      markers = await ask(
        `${left ? `${left} of ${info.stats.conflicts} conflicts are` : "Conflict markers are"} still in the result. Save with Git's conflict markers? Git then keeps ${info.title} marked as conflicted.`,
        { title: "Conflicts left", kind: "warning", okLabel: "Save with markers", cancelLabel: "Keep resolving" },
      );
      if (!markers) {
        const open = info.conflicts.find((c) => c.choice === "unresolved");
        if (open) goTo(open.block);
        return;
      }
    }
    try {
      let saved = await api.mergeSave(info.id, markers, false);
      if (saved.stale) {
        const replace = await ask(
          `${info.title} changed on disk since this merge opened or was last saved here, by another program or another merge of the same file. Replace it with this result?`,
          { title: "File changed on disk", kind: "warning", okLabel: "Replace", cancelLabel: "Keep the file" },
        );
        if (!replace) return;
        saved = await api.mergeSave(info.id, markers, true);
      }
      apply(saved.info);
      onSaved?.(saved.clean);
      savedNote = saved.clean
        ? info.startup
          ? "Saved without conflicts. Close this window to return to git mergetool."
          : `Saved ${info.title} without conflicts.`
        : `Saved ${info.title} with conflict markers.`;
      notify(savedNote, "info");
    } catch (e) {
      error = String(e);
    }
  }

  function undo(redo: boolean) {
    if (!info) return;
    const id = info.id;
    editor.close();
    change(() => api.mergeUndo(id, redo));
  }

  function useGitResult() {
    if (!info) return;
    const id = info.id;
    change(() => api.mergeUseGitResult(id));
  }

  function onKey(e: KeyboardEvent) {
    if (e.target instanceof HTMLInputElement || editor.hold(e)) return;
    const mod = e.ctrlKey || e.metaKey;
    if (e.key === "F8" || e.key === "F7") {
      e.preventDefault();
      step(e.key === "F8" && !e.shiftKey);
    } else if (mod && e.key === "s") {
      e.preventDefault();
      save();
    } else if (mod && (e.key === "z" || e.key === "Z")) {
      e.preventDefault();
      undo(e.shiftKey);
    } else if (mod && e.key === "y") {
      e.preventDefault();
      undo(true);
    } else if (e.altKey && current !== null && conflictNo.has(current)) {
      const choice: Choice | null =
        e.key === "ArrowLeft" ? "local" : e.key === "ArrowRight" ? "remote" : e.key === "ArrowUp" ? "base" : e.key === "ArrowDown" ? (e.shiftKey ? "remoteLocal" : "localRemote") : (e.key === "s" || e.key === "S") && suggestionText.has(advance?.block ?? current) ? "syntax" : null;
      if (choice) {
        e.preventDefault();
        // Preserve rapid keyboard choices even during the short visual hold.
        if (advance) goTo(advance.block);
        choose(current, choice);
      }
    }
  }

  // ---- drawing ----

  interface Segment {
    text: string;
    color: string | null;
    mark: boolean;
  }

  function segments(line: LineView): Segment[] {
    const cuts = new Set<number>([0, line.t.length]);
    for (const [a, b] of line.s) cuts.add(a).add(b);
    for (const [a, b] of line.m) cuts.add(a).add(b);
    const points = [...cuts].filter((p) => p <= line.t.length).sort((a, b) => a - b);
    const out: Segment[] = [];
    let si = 0;
    for (let i = 0; i + 1 < points.length; i++) {
      const [a, b] = [points[i], points[i + 1]];
      while (si < line.s.length && line.s[si][1] <= a) si++;
      const span = si < line.s.length && line.s[si][0] <= a ? line.s[si] : null;
      out.push({
        text: line.t.slice(a, b),
        color: span ? "#" + span[2].toString(16).padStart(6, "0") : null,
        mark: line.m.some(([ma, mb]) => ma <= a && b <= mb),
      });
    }
    return out;
  }

  /** Tint of an input cell: which side changed it. */
  function inputTint(row: InputRowView, side: "l" | "b" | "r"): string {
    if (row.k === "unchanged") return "";
    if (row.k === "conflict") return "cf";
    if (side === "b") return "chg-b";
    if (row.k === "same") return side === "l" ? "chg-l" : "chg-r";
    return (row.k === "local" && side === "l") || (row.k === "remote" && side === "r") ? (side === "l" ? "chg-l" : "chg-r") : "";
  }

  function resultTint(row: ResultRowView): string {
    switch (row.c) {
      case "auto":
        return row.k === "local" ? "from-l" : row.k === "remote" ? "from-r" : row.k === "same" ? "from-both" : "";
      case "unresolved":
        return "cf";
      case "local":
        return "from-l";
      case "remote":
        return "from-r";
      case "localRemote":
      case "remoteLocal":
        return "from-both";
      case "base":
        return "from-b";
      case "edited":
        return "from-e";
      case "syntax":
        return "from-s";
    }
  }

  const choiceLabel: Record<Choice, string> = {
    auto: "merged automatically",
    unresolved: "not resolved",
    local: "took local",
    remote: "took remote",
    localRemote: "took both, local first",
    remoteLocal: "took both, remote first",
    base: "kept the base",
    edited: "edited by hand",
    syntax: "took the syntax-aware solution",
  };

  function rowsOf<T>(pane: RowPane<T>): [number, (T | undefined)[]] {
    void pane.version;
    const [first, last] = pane.window;
    const out: (T | undefined)[] = [];
    for (let i = first; i < last; i++) out.push(pane.row(i));
    return [first, out];
  }

  const topRows = $derived(rowsOf(inputs));
  const resultRows = $derived(rowsOf(results));

  function startSplit(e: PointerEvent) {
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    const box = root!.getBoundingClientRect();
    const move = (m: PointerEvent) => {
      split = Math.min(0.85, Math.max(0.15, (m.clientY - box.top) / box.height));
    };
    const up = () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      inputs.viewHeight = topEl?.clientHeight ?? inputs.viewHeight;
      results.viewHeight = resultEl?.clientHeight ?? results.viewHeight;
      inputs.ensure();
      results.ensure();
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
  }
</script>

{#snippet lineInput(n: number)}
  <input
    class="editor"
    bind:value={editor.draft}
    onkeydown={editKey}
    onpaste={onPaste}
    readonly={editor.state.name === "sending"}
    onblur={editor.blur}
    spellcheck="false"
    aria-label="Edit line {n + 1}"
    {@attach editor.attach}
  />
{/snippet}

{#if inspected}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="inspect-back" onclick={() => (inspected = null)}>
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="inspect" role="dialog" aria-label={inspected.title} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.key === "Escape" && (inspected = null)} {@attach (el) => el.focus()}>
      <div class="inspect-head">
        <span>{inspected.title}</span>
        <button onclick={copyInspected}>Copy</button>
        <button onclick={() => (inspected = null)}>Close</button>
      </div>
      <textarea readonly spellcheck="false" value={inspected.text}></textarea>
    </div>
  </div>
{/if}

<!-- Keys that reach no element (after the button that had focus went away) still count while this tab shows. -->
<svelte:window
  onkeydown={(e) => e.target === document.body && root?.offsetParent && onKey(e)}
  onpaste={(e) => e.target === document.body && root?.offsetParent && editor.holdPaste(e)}
/>

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div class="merge" style:--cue-animation={feedback.animation} bind:this={root} tabindex="0" onpointerdown={cancelAdvance} onwheel={cancelAdvance} onkeydown={onKey} role="application" aria-label="Merge">
  <div class="toolbar">
    <button onclick={() => step(false)} disabled={!info?.conflicts.length} title="Previous conflict (F7)">‹ Previous conflict</button>
    <button onclick={() => step(true)} disabled={!info?.conflicts.length} title="Next conflict (F8)">Next conflict ›</button>
    {#if info}
      {#if !info.clean && !info.stats.unresolved}
        <span class="counter open" title="Saving asks whether to keep them">Conflict markers in the result</span>
      {:else if info.stats.conflicts === 0}
        <span class="counter done">No conflicts</span>
      {:else if info.stats.unresolved}
        <span class="counter open">{info.stats.unresolved} of {info.stats.conflicts} conflict{info.stats.conflicts > 1 ? "s" : ""} left</span>
      {:else}
        <span class="counter done">All {info.stats.conflicts} conflict{info.stats.conflicts > 1 ? "s" : ""} resolved</span>
      {/if}
    {/if}
    <span class="sep"></span>
    <button onclick={() => undo(false)} disabled={!info?.canUndo} title="Undo (Ctrl+Z)">↶ Undo</button>
    <button onclick={() => undo(true)} disabled={!info?.canRedo} title="Redo (Ctrl+Y)">↷ Redo</button>
    <span class="sep"></span>
    <div class="syntax">
      <button
        class="sa"
        class:on={syntaxMerge.enabled && !!syntaxMerge.found}
        onclick={() => (syntaxMenu = !syntaxMenu)}
        aria-expanded={syntaxMenu}
        title="Merge by the syntax of the file where lines conflict"
      >✦ Syntax-aware{structured.name === "running" ? " …" : ""} ▾</button>
      {#if syntaxMenu}
        <div class="menu" role="dialog" aria-label="Syntax-aware merging">
          <p class="note">Solutions for conflicts, from merging by the syntax of the file (struct fields, imports, keys) where lines conflict. They are offered, never applied by themselves.</p>
          <div class="choices" role="radiogroup" aria-label="Engine">
            <label>
              <input type="radio" name="syntax-engine" value="builtin" bind:group={syntaxMerge.engine} onchange={settingsChanged} />
              <span><b>Built in</b> <small>weave: merges functions, classes and keys as units</small></span>
            </label>
            <label>
              <input type="radio" name="syntax-engine" value="mergiraf" bind:group={syntaxMerge.engine} onchange={settingsChanged} />
              <span><b>mergiraf</b> <small>installed separately; also merges within a line</small></span>
            </label>
            <label>
              <input type="radio" name="syntax-engine" value="off" bind:group={syntaxMerge.engine} onchange={settingsChanged} />
              <span><b>Off</b> <small>lines only, as Git merges</small></span>
            </label>
          </div>
          {#if syntaxMerge.engine === "mergiraf"}
            <label class="path">
              <span>Program</span>
              <input bind:value={syntaxMerge.path} onchange={settingsChanged} placeholder="mergiraf on PATH" spellcheck="false" />
            </label>
          {/if}
          <p class="status">
            {#if !syntaxMerge.enabled}
              Off: conflicts are merged by lines only.
            {:else if structured.name === "running"}
              Merging with {syntaxMerge.found?.name ?? "the syntax-aware merge"}…
            {:else if syntaxMerge.problem}
              {syntaxMerge.problem}
            {:else if active && info?.structured?.declined}
              {info.structured.engine} does not merge this kind of file; the line merge stands.
            {:else if active && info?.structured}
              {info.structured.engine}: solved {info.structured.solved}{info.structured.narrowed ? `, narrowed ${info.structured.narrowed}` : ""} of {info.stats.conflicts} conflict{info.stats.conflicts === 1 ? "" : "s"}
            {:else if syntaxMerge.found}
              {syntaxMerge.found.name}
            {/if}
          </p>
          {#if syntaxMerge.engine === "mergiraf"}
            <p class="note">mergiraf (GPL-3.0) is run as a separate program, never bundled: <code>cargo install mergiraf</code> or your system's package.</p>
          {/if}
          <div class="row">
            <button onclick={() => runStructured(true)} disabled={!syntaxMerge.enabled || structured.name === "running"}>Run again</button>
            <button onclick={() => (syntaxMenu = false)}>Close</button>
          </div>
        </div>
      {/if}
    </div>
    {#if openSuggestions.length}
      <button class="sa-apply" onclick={applySuggestions} title="Take the syntax-aware solution for every conflict it solved">
        ✦ Apply {openSuggestions.length} solution{openSuggestions.length === 1 ? "" : "s"}
      </button>
    {/if}
    <span class="grow"></span>
    <button class="primary" onclick={save} disabled={!info} title="Write the result (Ctrl+S)">💾 Save result</button>
    {#if info?.startup}
      <button onclick={() => getCurrentWindow().close()} title="Close the window and return to git mergetool; it counts the merge as done once the result is saved without conflicts">Close</button>
    {/if}
  </div>

  {#if error}<div class="banner err">{error}</div>{/if}
  {#if info?.gitResult}
    <div class="banner warn">
      The file in the work tree is not what this merge gives (a merge driver or a recorded resolution may have resolved more).
      <button onclick={useGitResult}>Start from Git's result</button>
    </div>
  {/if}
  {#if structured.name === "failed" && syntaxMerge.enabled}<div class="banner warn">Syntax-aware merge: {structured.error}</div>{/if}
  {#if info?.structured?.whole && active}
    <div class="banner warn">
      {#if info.stats.conflicts === 0 && info.structured.conflicts > 0}
        {info.structured.engine} found {info.structured.conflicts} conflict{info.structured.conflicts === 1 ? "" : "s"} the line merge did not, such as the same key or
        declaration added on both sides.
        <button onclick={useStructured}>Show its result</button>
      {:else}
        {info.structured.engine} merged this file differently from the line merge, also outside the conflicts{info.structured.conflicts
          ? `, and left ${info.structured.conflicts} conflict${info.structured.conflicts === 1 ? "" : "s"}`
          : ""}.
        <button onclick={useStructured}>Start from its result</button>
      {/if}
    </div>
  {/if}
  {#if loading}<div class="banner">Merging…</div>{/if}

  {#if info}
    <div class="heads">
      <div class="ph local"><span class="badge">LOCAL</span><span class="name" title={info.labels[0]}>{info.labels[0]}</span></div>
      <div class="ph base"><span class="badge">BASE</span><span class="name" title={info.labels[1]}>{info.labels[1]}</span></div>
      <div class="ph remote"><span class="badge">REMOTE</span><span class="name" title={info.labels[2]}>{info.labels[2]}</span></div>
    </div>
    <div
      class="pane top"
      style:flex-basis="{split * 100}%"
      bind:this={topEl}
      bind:clientHeight={inputs.viewHeight}
      onscroll={() => onScroll(0)}
      onwheel={wheelTop}
    >
      <div class="spacer" style:height="{spacerHeight(inputs.total * ROW)}px">
        <div class="window" style:transform="translateY({windowOffset(inputs.scrollTop, inputs.scale, topRows[0], ROW)}px)">
          {#each topRows[1] as row, k (topRows[0] + k)}
            {#if row}
              <div class="irow" class:current={row.i === current}>
                {#each [["l", row.l, 0], ["b", row.b, 1], ["r", row.r, 2]] as const as [side, line, column] (side)}
                  <div data-cue={chosen(row.i, column)} class="cell {line ? inputTint(row, side) : 'fill'}">
                    {#if line}
                      <span class="no">{line.n + 1}</span><span class="code" style:text-indent="{-hx[column]}px">{#if line.o}<button class="cut more" onclick={() => inspect(column, line.n)} title="{line.o.toLocaleString()} characters left out before this; click to see the whole line">…</button>{/if}{#each segments(line) as seg, si (si)}<span class:mark={seg.mark} style:color={seg.color}>{seg.text}</span>{/each}{#if line.x}<button class="cut more" onclick={() => inspect(column, line.n)} title="{line.x.toLocaleString()} more characters; click to see the whole line">…</button>{/if}</span>
                    {/if}
                  </div>
                {/each}
              </div>
            {:else}
              <div class="irow loading"></div>
            {/if}
          {/each}
        </div>
      </div>
    </div>

    <div class="hbars three">
      {#each [0, 1, 2] as k (k)}
        <div class="hbar" bind:this={hbars[k]} onscroll={(e) => (hx[k] = e.currentTarget.scrollLeft)}>
          <div style:width="{widest[k]}px"></div>
        </div>
      {/each}
    </div>

    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="splitter" onpointerdown={startSplit} title="Drag to resize"></div>

    <div class="heads one">
      <div class="ph result">
        <span class="badge">RESULT</span><span class="name" title={info.output}>{info.output}</span>
        <span class="legend"><i class="sw l"></i>from local <i class="sw r"></i>from remote <i class="sw both"></i>same on both <i class="sw e"></i>edited{#if active && !info.structured?.declined} <i class="sw s"></i>syntax-aware{/if}</span>
        {#if info.dirty}<span class="dirty">● unsaved</span>{/if}
      </div>
    </div>
    <div
      class="pane bottom"
      bind:this={resultEl}
      bind:clientHeight={results.viewHeight}
      onscroll={() => onScroll(1)}
      onwheel={wheelResult}
    >
      {#if results.total === 0 && !loading}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div class="rrow empty" onclick={editEmpty}>
          <span class="no">1</span>
          {#if editor.line?.line === 0}
            {@render lineInput(0)}
          {:else}
            <span class="code hint">The result is empty. Click to type.</span>
          {/if}
        </div>
      {/if}
      <div class="spacer" style:height="{spacerHeight(results.total * ROW)}px">
        <div class="window" style:transform="translateY({windowOffset(results.scrollTop, results.scale, resultRows[0], ROW)}px)">
          {#each resultRows[1] as row, k (resultRows[0] + k)}
            {#if !row}
              <div class="rrow loading"></div>
            {:else if !row.l}
              {@const narrowed = row.c === "syntax" && !!conflictOf.get(row.i)?.partial}
              <div data-cue={feedback.value?.block === row.i ? (row.c === "unresolved" ? "undo" : "received") : undefined} class="rrow header" class:open={row.c === "unresolved" || narrowed} class:current={row.i === current}>
                <span class="title">Conflict {conflictNo.get(row.i)} of {info.stats.conflicts}</span>
                {#if narrowed}
                  <span class="state" title="Edit the rest by hand, or take a side: that replaces the whole conflict, also what was merged by syntax">narrowed by syntax · a side replaces the whole conflict:</span>
                {/if}
                {#if row.c === "unresolved" || narrowed}
                  <button class="l" onclick={() => choose(row.i, "local")} title="Alt+←">← Take local</button>
                  <button class="r" onclick={() => choose(row.i, "remote")} title="Alt+→">Take remote →</button>
                  <button onclick={() => choose(row.i, "localRemote")} title="Alt+↓">Take both</button>
                  <button onclick={() => choose(row.i, "remoteLocal")} title="Alt+Shift+↓">Both, remote first</button>
                  <button onclick={() => choose(row.i, "base")} title="Alt+↑">Keep base</button>
                  {#if suggestionText.has(row.i) && row.c === "unresolved"}
                    {#if conflictOf.get(row.i)?.partial}
                      <button class="s" onclick={() => choose(row.i, "syntax")} title={`Alt+S · ${info.structured?.engine ?? ""} solves part of this conflict and leaves a smaller one:\n${suggestionText.get(row.i)}`}>✦ Narrow down</button>
                    {:else}
                      <button class="s" onclick={() => choose(row.i, "syntax")} title={`Alt+S · ${info.structured?.engine ?? ""}'s solution:\n${suggestionText.get(row.i)}`}>✦ Syntax-aware</button>
                    {/if}
                  {/if}
                {/if}
                {#if row.c !== "unresolved"}
                  {#if !narrowed}<span class="state">{choiceLabel[row.c]}</span>{/if}
                  <button class="link" onclick={() => choose(row.i, "unresolved")}>Undo choice</button>
                {/if}
              </div>
            {:else}
              {@const line = row.l.n}
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <div data-cue={feedback.value?.block === row.i ? (row.c === "unresolved" ? "undo" : "received") : undefined} class="rrow {resultTint(row)}" class:current={row.i === current && row.k === "conflict"} onmousedown={(e) => keepEditor(e, line)} onclick={() => clickLine(line)}>
                <span class="no">{row.l.n + 1}</span>
                {#if editor.line?.line === row.l.n}
                  {@render lineInput(row.l.n)}
                {:else}
                  <span class="code" style:text-indent="{-hx[3]}px">{#if row.l.o}<span class="cut">…</span>{/if}{#each segments(row.l) as seg, si (si)}<span style:color={seg.color}>{seg.text}</span>{/each}{#if row.l.x}<span class="cut">…</span>{/if}</span>
                {/if}
              </div>
            {/if}
          {/each}
        </div>
      </div>
    </div>

    <div class="hbars">
      <div class="hbar" bind:this={hbars[3]} onscroll={(e) => (hx[3] = e.currentTarget.scrollLeft)}>
        <div style:width="{widest[3]}px"></div>
      </div>
    </div>

    <div class="status">
      <span><b>{info.stats.automatic}</b> change{info.stats.automatic === 1 ? "" : "s"} merged automatically</span>
      <span>{info.stats.conflicts} conflict{info.stats.conflicts === 1 ? "" : "s"}</span>
      <span>{info.encoding}{info.syntax ? ` · ${info.syntax}` : ""}</span>
      <span class="grow"></span>
      {#if savedNote}<span>{savedNote}</span>{/if}
      <span>F7 / F8: previous / next conflict · click a result line to edit · <kbd>?</kbd> all keys</span>
    </div>
  {/if}
</div>

<style>
  .merge {
    --m-local: var(--accent);
    --m-remote: #a27ce8;
    --m-base: var(--similar);
    --m-conflict: var(--diff);
    --m-edited: var(--right-only);
    --t-local: color-mix(in srgb, var(--m-local) 16%, var(--bg));
    --t-remote: color-mix(in srgb, var(--m-remote) 16%, var(--bg));
    --t-base: color-mix(in srgb, var(--m-base) 14%, var(--bg));
    --t-conflict: color-mix(in srgb, var(--m-conflict) 17%, var(--bg));
    --t-both: color-mix(in srgb, var(--m-local) 9%, color-mix(in srgb, var(--m-remote) 12%, var(--bg)));
    --t-edited: color-mix(in srgb, var(--m-edited) 14%, var(--bg));
    --m-syntax: #1f9e7a;
    --t-syntax: color-mix(in srgb, var(--m-syntax) 15%, var(--bg));
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    outline: none;
  }
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-items: center;
    padding: 6px 8px;
    background: var(--panel);
    border-bottom: 1px solid var(--line);
  }
  .grow {
    flex: 1;
  }
  .sep {
    width: 1px;
    height: 18px;
    background: var(--line);
    margin: 0 4px;
  }
  .counter {
    font-size: 12px;
    padding: 2px 10px;
    border-radius: 10px;
    font-weight: 600;
  }
  .counter.open {
    background: var(--t-conflict);
    color: var(--m-conflict);
  }
  .counter.done {
    background: var(--t-edited);
    color: var(--m-edited);
  }
  button.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  .banner {
    padding: 6px 12px;
    background: var(--panel);
    border-bottom: 1px solid var(--line);
  }
  .banner.err {
    color: var(--error);
  }
  .banner.warn {
    color: var(--similar);
  }
  .heads {
    display: grid;
    grid-template-columns: 1fr 1fr 1fr;
    gap: 1px;
    background: var(--line);
    border-bottom: 1px solid var(--line);
  }
  .heads.one {
    grid-template-columns: 1fr;
  }
  .ph {
    background: var(--panel-2, var(--panel));
    padding: 4px 10px;
    display: flex;
    gap: 8px;
    align-items: center;
    min-width: 0;
    font-size: 12px;
    border-top: 2px solid var(--c);
  }
  .ph.local {
    --c: var(--m-local);
  }
  .ph.base {
    --c: var(--m-base);
  }
  .ph.remote {
    --c: var(--m-remote);
  }
  .ph.result {
    --c: var(--m-edited);
  }
  .badge {
    font-size: 9.5px;
    font-weight: 700;
    letter-spacing: 0.7px;
    color: var(--c);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
  }
  .legend {
    margin-left: auto;
    color: var(--dim);
    font-size: 11px;
    display: flex;
    align-items: center;
    gap: 5px;
    white-space: nowrap;
  }
  .sw {
    display: inline-block;
    width: 9px;
    height: 9px;
    border-radius: 2px;
    margin-left: 6px;
  }
  .sw.l {
    background: var(--m-local);
  }
  .sw.r {
    background: var(--m-remote);
  }
  .sw.both {
    background: linear-gradient(90deg, var(--m-local) 50%, var(--m-remote) 50%);
  }
  .sw.e {
    background: var(--m-edited);
  }
  .dirty {
    color: var(--similar);
    white-space: nowrap;
  }
  .pane {
    overflow: auto;
    position: relative;
    min-height: 60px;
    font-family: var(--mono);
    font-size: 12.5px;
    background: var(--bg);
  }
  .pane.top {
    flex: 0 0 50%;
  }
  .pane.bottom {
    flex: 1 1 0;
  }
  .spacer {
    position: relative;
  }
  .window {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
  }
  .splitter {
    height: 6px;
    flex: none;
    cursor: row-resize;
    background: var(--chrome);
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .irow {
    display: grid;
    grid-template-columns: 1fr 1fr 1fr;
    height: 19px;
  }
  .irow.loading,
  .rrow.loading {
    height: 19px;
  }
  .cell,
  .rrow {
    display: flex;
    min-width: 0;
    height: 19px;
    line-height: 19px;
    white-space: pre;
    overflow: hidden;
  }
  .cell + .cell {
    border-left: 1px solid var(--line);
  }
  .cell.fill {
    background: var(--filler);
  }
  .no {
    flex: none;
    width: 46px;
    padding-right: 8px;
    text-align: right;
    color: var(--faint);
    font-size: 11px;
    user-select: none;
  }
  .code {
    display: block;
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: clip;
    tab-size: 8;
  }
  .hbars {
    display: grid;
    flex: none;
    font-family: var(--mono);
    font-size: 12.5px;
  }
  .hbars.three {
    grid-template-columns: 1fr 1fr 1fr;
  }
  .hbar {
    overflow-x: auto;
    overflow-y: hidden;
    min-width: 0;
  }
  .hbar > div {
    height: 1px;
  }
  .rrow.empty .hint {
    color: var(--faint);
    font-style: italic;
  }
  .inspect-back {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: grid;
    place-items: center;
    background: rgb(0 0 0 / 0.35);
  }
  .inspect {
    display: flex;
    flex-direction: column;
    width: min(900px, 90vw);
    height: min(600px, 80vh);
    background: var(--bg);
    border: 1px solid var(--line);
    border-radius: 6px;
    box-shadow: 0 8px 30px rgb(0 0 0 / 0.3);
  }
  .inspect-head {
    display: flex;
    gap: 8px;
    align-items: center;
    padding: 8px 10px;
    border-bottom: 1px solid var(--line);
  }
  .inspect-head span {
    flex: 1;
  }
  .inspect textarea {
    flex: 1;
    margin: 0;
    padding: 8px 10px;
    border: 0;
    resize: none;
    font-family: var(--mono);
    font-size: 12.5px;
    background: transparent;
    color: inherit;
    word-break: break-all;
  }
  button.cut.more {
    border: 0;
    padding: 0 2px;
    background: none;
    font: inherit;
    cursor: pointer;
    text-decoration: underline dotted;
  }
  .cut {
    color: var(--faint);
  }
  .mark {
    background: var(--mark);
    border-radius: 2px;
  }
  .chg-l {
    background: var(--t-local);
  }
  .chg-r {
    background: var(--t-remote);
  }
  .chg-b {
    background: var(--t-base);
  }
  .cf {
    background: var(--t-conflict);
  }
  .irow.current .cell {
    box-shadow: var(--cue-shadow, inset 0 1px 0 var(--m-conflict), inset 0 -1px 0 var(--m-conflict));
  }
  .rrow {
    cursor: text;
  }
  .from-l {
    background: var(--t-local);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-local));
  }
  .from-r {
    background: var(--t-remote);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-remote));
  }
  .from-both {
    background: var(--t-both);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-local), inset 6px 0 0 var(--m-remote));
  }
  .from-b {
    background: var(--t-base);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-base));
  }
  .from-e {
    background: var(--t-edited);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-edited));
  }
  .from-s {
    background: var(--t-syntax);
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-syntax));
  }
  .sw.s {
    background: var(--m-syntax);
  }
  .rrow.header button.s {
    color: var(--m-syntax);
    border-color: var(--m-syntax);
    font-weight: 600;
  }
  .syntax {
    position: relative;
  }
  .sa.on {
    color: var(--m-syntax);
    border-color: var(--m-syntax);
  }
  .sa-apply {
    color: #fff;
    background: var(--m-syntax);
    border-color: var(--m-syntax);
  }
  .syntax .menu {
    position: absolute;
    top: calc(100% + 4px);
    left: 0;
    z-index: 30;
    width: 340px;
    padding: 12px;
    background: var(--panel);
    border: 1px solid var(--line);
    border-radius: 6px;
    box-shadow: 0 6px 24px rgb(0 0 0 / 0.25);
    display: flex;
    flex-direction: column;
    gap: 8px;
    font-size: 12px;
  }
  .menu label {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .menu .path span {
    color: var(--dim);
    flex: none;
  }
  .menu .path input {
    flex: 1;
    min-width: 0;
    font-family: var(--mono);
  }
  .menu p {
    margin: 0;
  }
  .menu .status {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .menu .note {
    color: var(--dim);
  }
  .menu .choices {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .menu .choices label {
    align-items: flex-start;
  }
  .menu .choices small {
    display: block;
    color: var(--dim);
  }
  .menu .row {
    display: flex;
    gap: 6px;
    justify-content: flex-end;
  }
  .rrow.cf .code {
    color: var(--dim);
  }
  .rrow.header {
    font-family: var(--ui);
    font-size: 11.5px;
    gap: 6px;
    align-items: center;
    padding: 0 8px 0 54px;
    background: var(--panel);
    border-top: 1px solid var(--line);
    cursor: default;
    overflow: hidden;
  }
  .rrow.header.open {
    background: var(--t-conflict);
    border-top-color: var(--m-conflict);
  }
  .rrow.header.current {
    box-shadow: var(--cue-shadow, inset 3px 0 0 var(--m-conflict));
  }
  .rrow.header .title {
    font-weight: 700;
    color: var(--m-conflict);
    margin-right: 4px;
  }
  .rrow.header:not(.open) .title {
    color: var(--dim);
  }
  .rrow.header button {
    font-size: 11px;
    padding: 0 7px;
    line-height: 16px;
  }
  .rrow.header button.l {
    color: var(--m-local);
  }
  .rrow.header button.r {
    color: var(--m-remote);
  }
  .rrow.header button.link {
    border: 0;
    background: none;
    color: var(--accent);
    text-decoration: underline;
  }
  .state {
    color: var(--dim);
  }
  .editor {
    flex: 1;
    font: inherit;
    height: 19px;
    border: 0;
    outline: 1px solid var(--accent);
    background: var(--input);
    color: var(--text);
    padding: 0;
  }
  .status {
    display: flex;
    flex-wrap: wrap;
    gap: 14px;
    padding: 4px 10px;
    font-size: 11.5px;
    color: var(--dim);
    border-top: 1px solid var(--line);
    background: var(--panel);
  }
  .status b {
    color: var(--text);
  }
</style>
