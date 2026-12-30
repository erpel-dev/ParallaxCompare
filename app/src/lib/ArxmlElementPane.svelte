<script lang="ts">
  // Both sides of one element of an ARXML project: its structure, side by side.
  import { onDestroy, untrack } from "svelte";
  import { api, theme, type ArxmlElementDiff, type LineView, type RowView } from "./api";
  import { prefs } from "./prefs.svelte";
  import { RowProjection, type Fold } from "./rowFilter";
  import { ROW, RowPane } from "./rowPane.svelte";
  import { segments } from "./segments";
  import { scaledWheel, scrollScale, spacerHeight, windowPlacement } from "./vscroll";

  let { session, project, index, whole }: { session: number; project: number; index: number; whole: boolean } = $props();

  let info = $state.raw<ArxmlElementDiff | null>(null);
  let error = $state("");
  let opened = $state.raw<Fold[]>([]);
  let viewport = $state<HTMLDivElement>();
  let scrollTop = $state(0);
  let viewHeight = $state(300);
  let hscroll = $state(0);
  let run = 0;
  // Rows come in chunks around the ones asked for, which folding spreads out.
  const pane = new RowPane<RowView>((start, count) => (info ? api.fileRows(info.id, start, count, theme()) : Promise.resolve([])));

  $effect(() => {
    const [p, i] = [project, index];
    const mine = ++run;
    api.openArxmlElement(session, p, i).then(
      (next) => {
        if (mine !== run) return void api.closeFileDiff(next.id);
        const last = info;
        info = next;
        error = "";
        opened = [];
        hscroll = 0;
        if (viewport) viewport.scrollTop = 0;
        pane.reset(next.rows);
        if (last) api.closeFileDiff(last.id);
      },
      (e) => mine === run && (error = String(e)),
    );
  });
  onDestroy(() => {
    run++;
    if (info) api.closeFileDiff(info.id);
  });

  // Of an element that only moved, there is nothing to fold away.
  const equal = $derived(!info?.rowRuns.some((r) => r.kind !== "equal" && r.kind !== "minor"));
  const projection = $derived(new RowProjection(info?.rowRuns ?? [], whole || equal ? "all" : "diffs", prefs.context, opened));
  const scale = $derived(scrollScale(projection.length * ROW, viewHeight));
  const first = $derived(Math.max(0, Math.floor((scrollTop * scale) / ROW) - 10));
  const last = $derived(Math.min(projection.length, first + Math.ceil(viewHeight / ROW) + 20));
  const placed = $derived(windowPlacement(scrollTop, scale, first, ROW));
  const visible = $derived.by(() => {
    void pane.version;
    const out: { pos: number; row: RowView | undefined; fold: Fold | null }[] = [];
    for (let pos = first; pos < last; pos++) {
      const at = projection.source(pos);
      out.push({ pos, row: at === null ? undefined : pane.row(at), fold: at === null ? projection.fold(pos) : null });
    }
    return out;
  });
  // The rows on screen are loaded wherever they are in the element.
  $effect(() => {
    void pane.version;
    const wanted = [first, Math.max(first, last - 1), Math.floor((first + last) / 2)].map((pos) => projection.source(pos)).filter((r) => r !== null);
    untrack(() => {
      for (const row of wanted) {
        if (pane.row(row) || !info) continue;
        pane.viewHeight = viewHeight;
        pane.scrollTop = (row * ROW) / scrollScale(pane.total * ROW, viewHeight);
        pane.ensure();
      }
    });
  });

  function draw(el: HTMLElement, line: LineView) {
    el.replaceChildren(
      ...segments(line).map((s) => {
        const span = document.createElement("span");
        span.textContent = s.text;
        if (s.mark) span.className = "mk";
        if (s.color) span.style.color = s.color;
        return span;
      }),
    );
  }
</script>

{#if error}<div class="banner err" role="alert">{error}</div>{/if}
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="viewport mono" role="region" aria-label="The element on both sides" tabindex="0" bind:this={viewport} bind:clientHeight={viewHeight}
  onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
  onwheel={(e) => {
    if (viewport && scaledWheel(viewport, scale, e, ROW)) e.preventDefault();
    const across = e.deltaX || (e.shiftKey ? e.deltaY : 0);
    if (across) hscroll = Math.max(0, hscroll + across);
  }}>
  <div class="spacer" style:height="{spacerHeight(projection.length * ROW)}px">
    <div class="window" style:transform="translateY({placed.offset}px)">
      {#each visible as { pos, row, fold } (pos)}
        {#if fold}
          {@const hidden = fold.end - fold.start}
          <div class="row foldbar" style:top="{(pos - placed.origin) * ROW}px">
            <span>⋯ {hidden.toLocaleString()} unchanged {hidden === 1 ? "line" : "lines"}</span>
            <button onclick={() => (opened = [...opened, fold])}>Show</button>
          </div>
        {:else}
          <div class="row {row?.k ?? 'equal'}" style:top="{(pos - placed.origin) * ROW}px">
            {#each [row?.l, row?.r] as line, side (side)}
              {#if side}<div class="mid">{row && row.k !== "equal" ? { minor: "≈", changed: "≠", removed: "−", added: "+" }[row.k] : ""}</div>{/if}
              <div class="ln" class:fill={row && !line}>{line ? line.n + 1 : ""}</div>
              <div class="code" class:fill={row && !line}>{#if line}<span class="text" style:transform={hscroll ? `translateX(${-hscroll}px)` : null} {@attach (el) => draw(el as HTMLElement, line)}></span>{#if line.x}<span class="cut">… {line.x.toLocaleString()} more characters</span>{/if}{/if}</div>
            {/each}
          </div>
        {/if}
      {/each}
    </div>
  </div>
</div>

<style>
  .viewport { flex: 1; min-height: 0; overflow-y: auto; overflow-x: hidden; font-size: 12.5px; line-height: 19px; outline: none; }
  .spacer { position: relative; overflow: hidden; }
  .window { position: absolute; inset: 0 0 auto; }
  .row { position: absolute; left: 0; right: 0; display: grid; grid-template-rows: 100%; grid-template-columns: 48px minmax(0, 1fr) 36px 48px minmax(0, 1fr); height: 19px; white-space: pre; }
  .row.foldbar { display: flex; align-items: center; gap: 10px; padding: 0 12px; font-family: var(--ui); font-size: 11.5px; color: var(--dim); background: var(--panel); }
  .foldbar button { border: none; background: none; padding: 0 2px; color: var(--accent); font-size: 11.5px; line-height: 1; cursor: pointer; }
  .foldbar button:hover { text-decoration: underline; }
  .ln { color: var(--faint); text-align: right; padding-right: 8px; background: var(--panel-2); user-select: none; }
  .code { overflow: clip; padding-left: 6px; }
  .text { display: inline-block; }
  .mid { text-align: center; color: var(--dim); background: var(--panel-2); user-select: none; }
  .fill { background: var(--filler); }
  .cut { color: var(--dim); font-family: var(--ui); font-size: 11px; margin-left: 8px; }
  .changed > .code, .changed > .mid { background: var(--row-changed); }
  .changed > .ln, .changed > .mid { background: var(--row-changed-gutter); }
  .added > :is(.code, .ln):not(.fill) { background: var(--row-added); }
  .removed > :is(.code, .ln):not(.fill) { background: var(--row-removed); }
  .changed > .mid { color: var(--diff); }
  .added > .mid { color: var(--right-only); }
  .removed > .mid { color: var(--left-only); }
  .code :global(.mk) { background: var(--mark); border-radius: 2px; }
  .banner { padding: 6px 10px; color: var(--error); border-bottom: 1px solid var(--line); }
</style>
