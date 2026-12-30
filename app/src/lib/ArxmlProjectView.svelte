<script lang="ts">
  // All ARXML files of both sides as the one model they describe: the elements that
  // differ, whatever file they are in, and the chosen one side by side.
  import { onDestroy, onMount, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { api, noArxmlIgnore, type ArxmlElement, type ArxmlIgnore, type ArxmlProject, type ArxmlStatus, type CompareOptions, type PathsChanged, type SessionInfo } from "./api";
  import ArxmlElementPane from "./ArxmlElementPane.svelte";
  import ArxmlOptions from "./ArxmlOptions.svelte";
  import { elementPath, listRows, nameOf, place, OUTSIDE, type ArxmlFilter } from "./arxmlProject";
  import type { Command } from "./commands";
  import Dropdown from "./Dropdown.svelte";
  import FilterBar, { type CountFilter } from "./FilterBar.svelte";
  import { scaledWheel, scrollScale, spacerHeight, windowPlacement } from "./vscroll";

  let {
    session,
    options: given,
    onFolder,
    onOpenFile,
    onCompareFiles,
  }: {
    session: SessionInfo;
    /** Those of the folder comparison: which files take part, and what is ignored. */
    options: CompareOptions;
    onFolder: () => void;
    onOpenFile: (path: string, arxml: ArxmlIgnore) => void;
    /** Compares two files with other names. */
    onCompareFiles: (left: string, right: string) => void;
  } = $props();

  const ROW = 24;
  let arxml = $state<ArxmlIgnore>(noArxmlIgnore());
  let project = $state.raw<ArxmlProject | null>(null);
  let error = $state("");
  let running = $state(false);
  let progress = $state<{ files: number; listed: number } | null>(null);
  let changedOnDisk = $state(false);
  let filter = $state<ArxmlFilter>("all");
  let search = $state("");
  let searchInput = $state<HTMLInputElement>();
  let selected = $state<number | null>(null);
  let whole = $state(false);
  let showProblems = $state(false);
  let root = $state<HTMLDivElement>();
  let list = $state<HTMLDivElement>();
  let scrollTop = $state(0);
  let viewHeight = $state(300);
  /** The share of the height that the list takes; the element gets the rest. */
  let share = $state(0.42);
  let runs = 0;

  async function run(invalidate = false) {
    const mine = ++runs;
    running = true;
    progress = null;
    error = "";
    changedOnDisk = false;
    const before = selected !== null ? project?.elements[selected] : undefined;
    try {
      const next = await api.compareArxmlProject(session.id, { ...$state.snapshot(given), openArchives: true, arxml: $state.snapshot(arxml) }, invalidate);
      if (mine !== runs) return;
      project = next;
      showProblems = next.problems.length > 0;
      // The element shown stays, if it still differs.
      const same = (e: ArxmlElement) => !!before && elementPath(e) === elementPath(before) && e.tag === before.tag;
      const found = next.elements.findIndex(same);
      const start = next.elements.findIndex((e) => e.status === "changed");
      selected = found >= 0 ? found : start >= 0 ? start : next.elements.length ? 0 : null;
      if (selected !== null) reveal(selected);
    } catch (e) {
      if (mine === runs) error = String(e);
    } finally {
      if (mine === runs) running = false;
    }
  }

  // Opened again from the folder comparison with other options, it compares anew.
  $effect(() => {
    const ignore = { ...given.arxml };
    untrack(() => {
      arxml = ignore;
      run();
    });
  });
  onMount(() => {
    const stops = [
      listen<{ session: number; files: number; listed: number }>("arxml-progress", (e) => {
        if (e.payload.session === session.id && running) progress = e.payload;
      }),
      listen<PathsChanged>("paths-changed", (e) => {
        if (e.payload.session === session.id && (e.payload.full || e.payload.paths.some((p) => !/\.\w+$/.test(p) || /\.arxml$/i.test(p)))) changedOnDisk = true;
      }),
    ];
    return () => stops.forEach((s) => s.then((stop) => stop()));
  });
  onDestroy(() => {
    runs++;
    api.closeArxmlProject(session.id);
  });

  const rows = $derived(project ? listRows(project, filter, search) : []);
  const order = $derived(rows.flatMap((r) => ("index" in r ? [r.index] : [])));
  const current = $derived(project && selected !== null ? project.elements[selected] : null);
  const scale = $derived(scrollScale(rows.length * ROW, viewHeight));
  const first = $derived(Math.max(0, Math.floor((scrollTop * scale) / ROW) - 10));
  const last = $derived(Math.min(rows.length, first + Math.ceil(viewHeight / ROW) + 20));
  const placed = $derived(windowPlacement(scrollTop, scale, first, ROW));

  const labels: Record<ArxmlStatus, { glyph: string; label: string; what: string }> = {
    changed: { glyph: "≠", label: "Changed", what: "The content differs. It may be in another file or package as well." },
    moved: { glyph: "⇄", label: "Moved", what: "Equal content in another file or another package" },
    references: { glyph: "↪", label: "References", what: "Only references differ, and they follow elements that moved to another package" },
    leftOnly: { glyph: "◀", label: "Left only", what: "No file on the right defines it" },
    rightOnly: { glyph: "▶", label: "Right only", what: "No file on the left defines it" },
  };
  const statuses = Object.keys(labels) as ArxmlStatus[];
  const tones = { changed: "different", moved: "moved", references: "similar", leftOnly: "left", rightOnly: "right" } as const;
  const filters = $derived<CountFilter[]>([
    { id: "all", label: "All differences", count: project?.elements.length ?? 0 },
    ...statuses.map((id) => ({ id, label: labels[id].label, count: project?.summary[id] ?? 0, title: labels[id].what, tone: tones[id] })),
  ]);

  function reveal(index: number) {
    requestAnimationFrame(() => {
      const at = rows.findIndex((r) => "index" in r && r.index === index);
      if (at < 0 || !list) return;
      const top = (at * ROW) / scale;
      if (top < list.scrollTop + ROW || top + ROW > list.scrollTop + viewHeight) list.scrollTop = Math.max(0, top - viewHeight / 3);
    });
  }
  function step(by: number) {
    if (!order.length) return;
    const at = selected === null ? -1 : order.indexOf(selected);
    selected = order[Math.max(0, Math.min(order.length - 1, at < 0 ? 0 : at + by))];
    reveal(selected);
  }
  function setFilter(id: string) {
    filter = id as ArxmlFilter;
    keepSelection();
  }
  /** The element shown is always one of the list. */
  function keepSelection() {
    if (selected === null || !order.includes(selected)) selected = order[0] ?? null;
    if (selected !== null) reveal(selected);
  }

  const fileName = (side: 0 | 1, file: number) => project?.files[side][file] ?? "";
  /** Opens the files an element is in: as one comparison when each side has one. */
  function openFiles(e: ArxmlElement) {
    const [l, r] = [e.files[0][0], e.files[1][0]].map((f, side) => (f === undefined ? null : fileName(side as 0 | 1, f)));
    if (l !== null && r !== null && l !== r) onCompareFiles(l, r);
    else onOpenFile((r ?? l)!, $state.snapshot(arxml));
  }

  function onKey(e: KeyboardEvent) {
    if (!root?.offsetParent || e.defaultPrevented) return;
    const typing = e.target instanceof HTMLInputElement && e.target.type !== "checkbox";
    const inList = list?.contains(e.target as Node) || e.target === document.body;
    if (e.key === "F5") run(true);
    else if (e.key === "F7" || (e.key === "ArrowUp" && inList)) step(-1);
    else if (e.key === "F8" || (e.key === "ArrowDown" && inList)) step(1);
    else if (e.key === "Enter" && inList && current) openFiles(current);
    else if (e.key === "PageUp" && inList) step(-Math.floor(viewHeight / ROW));
    else if (e.key === "PageDown" && inList) step(Math.floor(viewHeight / ROW));
    else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") searchInput?.select(), searchInput?.focus();
    else if (e.key === "Escape" && typing && e.target === searchInput) {
      search = "";
      keepSelection();
    } else return;
    e.preventDefault();
  }

  export function commands(): Command[] {
    const group = "ARXML project";
    return [
      { group, title: "Compare again", keys: "F5", run: () => run(true) },
      { group, title: "Next element", keys: "F8", enabled: order.length > 0, run: () => step(1) },
      { group, title: "Previous element", keys: "F7", enabled: order.length > 0, run: () => step(-1) },
      { group, title: "Find elements", keys: "Ctrl+F", run: () => searchInput?.focus() },
      { group, title: "Compare the files of the element", keys: "Enter", enabled: !!current, run: () => current && openFiles(current) },
      { group, title: whole ? "Show only the changed lines of the element" : "Show the whole element", run: () => (whole = !whole) },
      ...filters.map((f) => ({ group, title: `Show: ${f.label.toLowerCase()}`, run: () => setFilter(f.id) })),
      { group, title: "Back to the folder comparison", run: onFolder },
    ];
  }

  function drag(e: PointerEvent) {
    const bar = e.currentTarget as HTMLElement;
    const box = bar.parentElement!.getBoundingClientRect();
    bar.setPointerCapture(e.pointerId);
    const move = (e: PointerEvent) => (share = Math.min(0.85, Math.max(0.12, (e.clientY - box.top) / box.height)));
    bar.addEventListener("pointermove", move);
    bar.addEventListener("lostpointercapture", () => bar.removeEventListener("pointermove", move), { once: true });
  }
  const plural = (n: number, one: string) => `${n.toLocaleString()} ${one}${n === 1 ? "" : "s"}`;
  const side = (s: 0 | 1) => (project ? `${plural(project.summary.elements[s], "element")} in ${plural(project.files[s].length, "file")}` : "");
  const sideLabel = (i: SessionInfo["left"]) => (i.rev ? `${i.display} @ ${i.rev}` : i.display);
</script>

<svelte:window onkeydown={onKey} />

{#snippet legend()}
  {#each statuses as s (s)}<div class="lrow"><span class="g {s}">{labels[s].glyph}</span><b>{labels[s].label}</b><span>{labels[s].what}</span></div>{/each}
  <div class="foot">Elements are matched by AUTOSAR path and type. One that is split over several files counts as one. In another package it is found by type, name and content.</div>
{/snippet}

<div class="view" bind:this={root}>
  <div class="toolbar">
    <button onclick={onFolder} title="Back to the folder comparison">↑ Folders</button>
    <button onclick={() => run(true)} disabled={running} title="Read the files and compare again (F5)">⟳ Refresh</button>
    <span class="sep"></span>
    <button onclick={() => step(-1)} disabled={!order.length} title="Previous element (F7)">‹ Previous</button>
    <button onclick={() => step(1)} disabled={!order.length} title="Next element (F8)">Next element ›</button>
    <span class="sep"></span>
    <input class="find mono" bind:this={searchInput} bind:value={search} oninput={keepSelection} placeholder="Find: name, package, type or file" spellcheck="false" aria-label="Find elements" title="Several words all have to match. Esc clears (Ctrl+F)" />
    <span class="grow"></span>
    <Dropdown label="Options" title="ARXML details to ignore" changed={Object.values(arxml).some(Boolean)}>
      <p class="scope">The files are those of the folder comparison, with its file patterns and exclusions.</p>
      <ArxmlOptions bind:ignore={arxml} onChange={() => run()} />
    </Dropdown>
  </div>
  <div class="sides">
    {#each [session.left, session.right] as info, i (i)}
      <div><b>{sideLabel(info)}</b><span>{side(i as 0 | 1)}</span></div>
    {/each}
  </div>
  <FilterBar items={filters} value={filter} onSelect={setFilter} disabled={!project} {legend} />

  {#if error}<div class="banner err" role="alert">{error}</div>{/if}
  {#if changedOnDisk}<div class="banner warn">Files changed on disk since they were read. <button class="small" onclick={() => run(true)}>Compare again</button></div>{/if}
  {#if project && (project.problems.length || project.conflicts.length)}
    <div class="banner" class:err={project.problems.length} class:warn={!project.problems.length} role="alert">
      <div class="bline">
        <span>{#if project.problems.length}{plural(project.problems.length, "file")} could not be read: {project.problems.length === 1 ? "its" : "their"} elements are missing here, and show as only on the other side.{/if}
          {#if project.conflicts.length}{plural(project.conflicts.length, "element")} {project.conflicts.length === 1 ? "is" : "are"} defined differently by several files of one side.{/if}</span>
        <button class="small" aria-expanded={showProblems} onclick={() => (showProblems = !showProblems)}>{showProblems ? "Hide" : "Show"}</button>
      </div>
      {#if showProblems}
        <ul>
          {#each project.problems.slice(0, 200) as p, i (i)}<li><b>{p.side ? "Right" : "Left"}</b> <span class="mono">{p.path || "/"}</span>: {p.message}</li>{/each}
          {#each project.conflicts.slice(0, 200) as c, i (i)}<li><b>{c.side ? "Right" : "Left"}</b> <span class="mono">{c.path}</span> ({c.tag}): {c.files.map((f) => fileName(c.side, f)).join(", ")}</li>{/each}
        </ul>
      {/if}
    </div>
  {/if}

  <div class="split">
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="list" role="listbox" aria-label="Elements that differ" tabindex="0" style:flex="0 0 {current ? share * 100 : 100}%" bind:this={list} bind:clientHeight={viewHeight}
      onscroll={(e) => (scrollTop = e.currentTarget.scrollTop)}
      onwheel={(e) => list && scaledWheel(list, scale, e, ROW) && e.preventDefault()}>
      {#if running && !project}
        <div class="empty" role="status">Reading ARXML files…{progress?.listed ? ` ${progress.files.toLocaleString()} of ${progress.listed.toLocaleString()}` : ""}</div>
      {:else if project && !project.files[0].length && !project.files[1].length && !project.problems.length}
        <div class="empty">There are no ARXML files on either side.</div>
      {:else if project && !rows.length}
        <div class="empty">{project.elements.length ? "No element matches the filter." : project.problems.length ? "The files that could be read describe the same model." : "Both sides describe the same model, in the same files."}</div>
      {/if}
      <div class="spacer" class:stale={running && project} style:height="{spacerHeight(rows.length * ROW)}px">
        <div class="window" style:transform="translateY({placed.offset}px)">
          {#each rows.slice(first, last) as row, i ("index" in row ? row.index : row.package)}
            {#if "index" in row}
              {@const e = row.element}
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <div class="row" role="option" aria-selected={row.index === selected} tabindex="-1" class:sel={row.index === selected} style:top="{(first + i - placed.origin) * ROW}px"
                onclick={() => { selected = row.index; list?.focus({ preventScroll: true }); }}
                ondblclick={() => openFiles(e)}>
                <span class="g {e.status}" title={labels[e.status].what}>{labels[e.status].glyph}</span>
                <span class="name">{elementPath(e) ? nameOf(elementPath(e)) : "Schema, comments and admin data"}{#if e.status === "changed" && (e.movedFile || e.movedPackage)}<span class="tag">moved</span>{/if}</span>
                <span class="type">{e.tag}</span>
                <span class="where" title={place(project!, e)}>{place(project!, e)}</span>
              </div>
            {:else}
              <div class="row head" style:top="{(first + i - placed.origin) * ROW}px"><span class="pkg" class:mono={row.package !== OUTSIDE}>{row.package}</span><span class="n">{row.count.toLocaleString()}</span></div>
            {/if}
          {/each}
        </div>
      </div>
    </div>
    {#if current && project && selected !== null}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="bar" onpointerdown={drag} ondblclick={() => (share = 0.42)} title="Drag to resize"></div>
      <div class="element">
        <div class="ehead">
          {#each [0, 1] as const as s (s)}
            <div class="eside">
              {#if current.paths[s] === null}
                <span class="none">Not on the {s ? "right" : "left"}</span>
              {:else}
                <span class="mono path" class:was={current.movedPackage}>{current.paths[s] || "Schema, comments and admin data"}</span>
                <span class="files">
                  {#each current.files[s].slice(0, 4) as f (f)}<button class="file" class:was={current.movedFile} title="Open {fileName(s, f)}" onclick={() => onOpenFile(fileName(s, f), $state.snapshot(arxml))}>{fileName(s, f)}</button>{/each}{#if current.files[s].length > 4}<span class="more">and {current.files[s].length - 4} more</span>{/if}
                </span>
              {/if}
            </div>
          {/each}
          <label title="Show the unchanged lines as well"><input type="checkbox" bind:checked={whole} /> Whole element</label>
        </div>
        {#if current.status === "moved" && !current.movedPackage}
          <div class="says">The content is equal. The element is in {current.files[0].length === 1 && current.files[1].length === 1 ? "another file" : "other files"} now.</div>
        {:else if current.status === "moved"}
          <div class="says">The content is equal. The element is in another package now.</div>
        {:else if current.status === "references"}
          <div class="says">Only references differ, and they lead to the same elements, which moved to another package.</div>
        {/if}
        <ArxmlElementPane session={session.id} project={project.id} index={selected} {whole} />
      </div>
    {/if}
  </div>
  <div class="status" role="status">
    {#if running && project}<span>Reading ARXML files…{progress?.listed ? ` ${progress.files.toLocaleString()} of ${progress.listed.toLocaleString()}` : ""}</span>{/if}
    {#if project}
      <span>{plural(project.summary.same, "element")} the same{Object.values(arxml).some(Boolean) ? ", with some details ignored" : ""}</span>
      {#if project.sameModel && project.elements.length && !project.problems.length}<span class="good">Both sides describe the same model, in other files</span>{/if}
      {#if project.renamed.length}<span title={project.renamed.map(([l, r]) => `${fileName(0, l)} → ${fileName(1, r)}`).join("\n")}>{project.renamed.length === 1 ? `Renamed file: ${fileName(0, project.renamed[0][0])} → ${fileName(1, project.renamed[0][1])}` : `${project.renamed.length} files renamed`}</span>{/if}
    {/if}
  </div>
</div>

<style>
  .view { display: flex; flex-direction: column; height: 100%; min-height: 0; }
  .toolbar { display: flex; flex-wrap: wrap; gap: 4px; align-items: center; padding: 6px 8px; background: var(--panel); border-bottom: 1px solid var(--line); }
  .sep { width: 1px; height: 18px; background: var(--line); margin: 0 6px; }
  .grow { flex: 1; }
  .find { width: 320px; font-size: 12px; }
  .scope { margin: 0; max-width: 320px; font-size: 12px; color: var(--dim); }
  .sides { display: grid; grid-template-columns: 1fr 1fr; background: var(--panel-2); border-bottom: 1px solid var(--line); font-size: 12px; }
  .sides > div { display: flex; gap: 12px; align-items: baseline; padding: 6px 10px; min-width: 0; }
  .sides > div + div { border-left: 1px solid var(--line); }
  .sides b { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sides span { color: var(--dim); white-space: nowrap; }
  .banner { padding: 6px 10px; font-size: 12.5px; border-bottom: 1px solid var(--line); background: var(--panel); }
  .banner.err { box-shadow: inset 3px 0 0 var(--error); }
  .banner.warn { box-shadow: inset 3px 0 0 var(--similar); }
  .bline { display: flex; gap: 10px; align-items: center; justify-content: space-between; }
  .banner ul { margin: 6px 0 2px; padding-left: 18px; max-height: 24vh; overflow: auto; }
  .small { font-size: 11.5px; padding: 1px 8px; }
  .split { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .list { position: relative; min-height: 0; overflow-y: auto; overflow-x: hidden; outline: none; }
  .spacer { position: relative; overflow: hidden; }
  .spacer.stale { opacity: 0.55; }
  .window { position: absolute; inset: 0 0 auto; }
  .row { position: absolute; left: 0; right: 0; height: 24px; display: grid; grid-template-columns: 34px minmax(160px, 1.1fr) minmax(120px, 0.8fr) minmax(200px, 1.5fr); gap: 8px; align-items: center; padding: 0 10px 0 6px; font-size: 13px; white-space: nowrap; cursor: default; }
  .row > span { overflow: hidden; text-overflow: ellipsis; }
  .row:not(.head):hover { background: var(--panel-2); }
  .row.sel { background: var(--sel); }
  .row.head { display: flex; gap: 10px; background: var(--panel-2); color: var(--dim); border-top: 1px solid var(--line); padding-left: 12px; font-size: 12px; }
  .pkg { color: var(--text); }
  .n { font-variant-numeric: tabular-nums; }
  .g { text-align: center; font-family: var(--mono); }
  .g.changed { color: var(--diff); }
  .g.moved { color: var(--accent); }
  .g.references { color: var(--similar); }
  .g.leftOnly { color: var(--left-only); }
  .g.rightOnly { color: var(--right-only); }
  .type { color: var(--dim); font-size: 11.5px; font-family: var(--mono); }
  .where { color: var(--dim); font-size: 12px; }
  .tag { margin-left: 8px; font-size: 10.5px; color: var(--accent); border: 1px solid currentColor; border-radius: 8px; padding: 0 6px; }
  .empty { padding: 40px; text-align: center; color: var(--dim); }
  .bar { flex: none; height: 5px; background: var(--line); cursor: row-resize; touch-action: none; }
  .bar:hover { background: var(--accent); }
  .element { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .ehead { position: relative; display: grid; grid-template-columns: 1fr 1fr; background: var(--panel); border-bottom: 1px solid var(--line); font-size: 12px; }
  .ehead > label { position: absolute; right: 10px; top: 6px; display: inline-flex; gap: 6px; align-items: center; background: var(--panel); padding-left: 8px; }
  .eside { display: grid; gap: 2px; padding: 5px 10px; min-width: 0; }
  .eside + .eside { border-left: 1px solid var(--line); padding-right: 140px; }
  .path { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; user-select: text; }
  .none { color: var(--dim); align-self: center; }
  .files { display: flex; flex-wrap: wrap; gap: 2px 10px; }
  .file { border: none; background: none; padding: 0; color: var(--accent); font-size: 11.5px; cursor: pointer; }
  .file:hover { text-decoration: underline; }
  .path.was, .file.was { font-weight: 600; }
  .more { color: var(--dim); }
  .says { padding: 5px 10px; font-size: 12px; color: var(--dim); background: var(--panel-2); border-bottom: 1px solid var(--line); }
  .status { display: flex; gap: 18px; padding: 4px 10px; font-size: 12px; color: var(--dim); background: var(--panel); border-top: 1px solid var(--line); min-height: 25px; white-space: nowrap; overflow: hidden; }
  .good { color: var(--text); }
</style>
