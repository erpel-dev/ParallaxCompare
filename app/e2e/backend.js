// A stand-in for the app's backend, loaded into the page before the web view's
// own code. It keeps two small trees, answers the commands the folder view
// uses the way the app does (identical folders come without their entries),
// and serves a text comparison for changed.txt. Tests can inspect the calls.
(() => {
  const file = (size = 4) => ({ kind: "file", size, mtime: 1700000000 });
  const dir = () => ({ kind: "dir", size: 0, mtime: 1700000000 });
  const names = (n, prefix) => Array.from({ length: n }, (_, i) => `${prefix}${String(i).padStart(2, "0")}.txt`);
  const pair = (name, status = "same") => ({ name, left: file(), right: file(status === "same" ? 4 : 9), status });
  const folder = (name, children) => ({ name, left: dir(), right: dir(), status: "same", children });

  // equal/: identical, with a folder inside. mixed/: one changed file, one only
  // on the left, an identical folder. odd/: names with a tab and a line break.
  const scenario = new URLSearchParams(location.search);
  const project = scenario.has("arxml-project");
  const arxml = scenario.has("arxml") || project;
  const element = (status, tag, left, right, files, more = {}) => ({ status, tag, paths: [left, right], files, movedFile: false, movedPackage: false, renamed: false, variant: null, brief: null, packageMove: null, ...more });
  let projects = 40;
  const firmware = scenario.has("firmware");
  const manyPairs = scenario.has("many-pairs");
  const movedNames = manyPairs ? [...names(24, "a-same-"), ...names(24, "z-changed-")] : ["same\nname.txt", "changed-move.txt"];
  const orphan = (name, left) => ({ name, left: left ? file() : null, right: left ? null : file(), status: left ? "leftOnly" : "rightOnly" });
  // large: 60,000 files, enough that rebuilding the rows takes a visible moment.
  const large = () => folder("", [
    folder("big", Array.from({ length: 60000 }, (_, i) => (i % 2 ? pair(`f${i}.txt`, "different") : orphan(`g${i}.txt`, true)))),
  ]);
  const root = firmware ? folder("", [pair("ecu.hex", "different")]) : arxml ? folder("", [pair("metadata.arxml", "different"), ...(project ? names(9, "lib").map((n) => folder(n, [pair("a.txt")])) : [])]) : scenario.has("large") ? large() : scenario.has("tree-order") ? folder("", [
    folder("z-folder", [pair("inside.txt", "different")]),
    pair("a-same.txt"),
    pair("b-later.txt", "different"),
  ]) : scenario.has("matched") || manyPairs ? folder("", [
    folder("aaa", [pair("line-endings.txt", "similar")]),
    folder("before", movedNames.map((name) => orphan(name, true))),
    folder("after", movedNames.map((name) => orphan(name, false))),
  ]) : folder("", [
    folder("equal", [folder("inner", names(3, "i").map((n) => pair(n))), ...names(12, "e").map((n) => pair(n))]),
    folder("mixed", [
      folder("quiet", names(2, "q").map((n) => pair(n))),
      pair("changed.txt", "different"),
      { name: "left-only.txt", left: file(), right: null, status: "leftOnly" },
      pair("same.txt"),
    ]),
    folder("odd", [
      { name: "new\nline.txt", left: file(), right: null, status: "leftOnly" },
      { name: "tab\there.txt", left: null, right: file(), status: "rightOnly" },
    ]),
    pair("top.txt"),
  ]);

  const container = (n) => n.left?.kind === "dir" || n.right?.kind === "dir";
  function settle(node) {
    if (!node.children) return;
    node.children.forEach(settle);
    if (node.left && node.right) {
      node.status = node.children.every((c) => c.status === "same") ? "same" : "different";
    }
  }
  settle(root);

  const find = (path) => path.split("/").filter(Boolean).reduce((n, part) => n?.children?.find((c) => c.name === part), root);
  const filesBelow = (n) => (n.children ?? []).reduce((sum, c) => sum + (container(c) ? filesBelow(c) : 1), 0);
  const shallow = ({ children, ...rest }) => ({ ...rest });
  /** A node as its folder's listing holds it: an identical folder without its entries. */
  const entry = (n) =>
    container(n) && n.status === "same" && n.children?.length ? { ...shallow(n), unexpanded: true, sameFiles: filesBelow(n) } : view(n, false);
  const view = (n, deep) => ({ ...shallow(n), ...(n.children?.length ? { children: n.children.map((c) => (deep ? view(c, true) : entry(c))) } : {}) });

  function remove(path, left) {
    const parent = find(path.split("/").slice(0, -1).join("/"));
    const node = find(path);
    if (!parent || !node) return null;
    const strip = (n) => {
      if (left) n.left = null;
      else n.right = null;
      n.status = n.left ? "leftOnly" : "rightOnly";
      n.children?.forEach(strip);
    };
    strip(node);
    if (!node.left && !node.right) parent.children = parent.children.filter((c) => c !== node);
    settle(root);
    return find(path) ? entry(find(path)) : null;
  }

  const source = (path) => ({ kind: "folder", display: path, rev: null, commit: null, commitSummary: null, writable: true });
  const summary = () => {
    const s = { files: 0, same: 0, similar: 0, different: 0, leftOnly: 0, rightOnly: 0, errors: 0, identicalSubtrees: 0, elapsedMs: 1 };
    const walk = (n) => (n.children ?? []).forEach((c) => (container(c) ? walk(c) : (s.files++, s[c.status]++)));
    walk(root);
    return s;
  };

  const line = (n, t) => ({ n, t, s: [], m: [] });
  const fileRows = [
    { k: "equal", l: line(0, "shared"), r: line(0, "shared") },
    { k: "changed", l: line(1, "different"), r: line(1, "needle") },
  ];
  if (scenario.has("highlight")) {
    fileRows[1].r = { n: 1, t: "needle <b>&</b>", s: [[0, 3, 0x123456]], m: [[2, 5]] };
  }
  const original = structuredClone(fileRows[1]);
  function editResult(undo, to = "right") {
    const row = fileRows[1];
    if (undo) Object.assign(row, original);
    else {
      row.k = "equal";
      row[to === "left" ? "l" : "r"] = row[to === "left" ? "r" : "l"];
    }
    return {
      rows: 2, sections: undo ? [{ start: 1, end: 2 }] : [],
      rowRuns: fileRows.map((r, i) => ({ start: i, end: i + 1, kind: r.k })),
      stats: { changed: +undo, added: 0, removed: 0, minor: 0 },
      lines: [2, 2], dirty: [!undo && to === "left", !undo && to === "right"], exists: [true, true],
      canUndo: !undo, canRedo: undo, identical: !undo, lineEndings: ["LF", "LF"], focusRow: 1,
      copy: { side: to, first: 1, before: 1, after: 1, undo }, caret: null, sizes: [14, 14], problems: [null, null],
    };
  }
  let copiedTo;
  const fileSide = { exists: true, size: 14, binary: false, encoding: "UTF-8", lineEnding: "LF", bom: false, lines: 2, editable: scenario.has("motion") };
  const ecucRows = [{ k: "equal", l: line(0, "{}"), r: line(0, "{}") }];
  const pendingSearches = new Map();
  const listeners = new Map();
  const changedPairs = new Set(manyPairs ? names(24, "z-changed-") : ["changed-move.txt"]);
  let holdRefresh = false;
  let rejectRefresh;
  let holdExpand;
  let finishExpand;
  let nextPairs;
  let finishPairs;
  let finishPrWrite;
  const pullRequest = { url: "https://github.com/example/project/pull/42", number: 42, title: "Draft test" };
  const checks = { passed: 0, failed: 0, pending: 0 };

  function emitPaths(paths) {
    for (const handler of listeners.get("paths-changed") ?? []) {
      window[`_${handler}`]({ event: "paths-changed", payload: { session: 1, paths } });
    }
  }

  let choice = "unresolved";
  const distant = scenario.has("distant");
  const gap = Array.from({ length: distant ? 249 : 0 }, (_, i) => line(i + 1, "unchanged"));
  const conflict = (n) => ({ k: "conflict", i: n ? 2 : 0, l: line(n, "local text"), b: line(n, "base text"), r: line(n, "remote text") });
  const result = (i, c) => [null, line(i ? 250 : 0, c + " text")].map((l) => ({ l, c, i, k: "conflict" }));
  const merge = () => ({
    id: 8, title: "client.ts", output: "out.ts", labels: ["Local", "Base", "Remote"],
    syntax: null, inputRows: distant ? 251 : 1, resultRows: distant ? 253 : 2,
    blockRows: distant ? [[0, 0], [1, 2], [250, 251]] : [[0, 0]],
    stats: { automatic: 0, conflicts: 1 + Number(distant), unresolved: Number(distant) + Number(choice === "unresolved") },
    conflicts: [
      { block: 0, choice, inputRow: 0, resultRow: 0, suggestion: false, partial: false },
      ...(distant ? [{ block: 2, choice: "unresolved", inputRow: 250, resultRow: 251, suggestion: false, partial: false }] : []),
    ],
    dirty: choice !== "unresolved", clean: !distant && choice !== "unresolved", canUndo: choice !== "unresolved",
    canRedo: false, gitResult: false, startup: false, repo: null, structured: null, suggestions: [], encoding: "UTF-8",
  });

  const calls = [];
  const commands = {
    app_info: () => ({ version: "0.0.0", revision: "test", os: "linux", arch: "x86_64", tempDir: "/tmp" }),
    open_merge: merge,
    merge_input_rows: ({ start, count }) => [
      conflict(0), ...gap.map((l) => ({ l, b: l, r: l, i: 1, k: "unchanged" })), ...(distant ? [conflict(250)] : []),
    ].slice(start, start + count),
    merge_result_rows: ({ start, count }) => [
      ...result(0, choice), ...gap.map((l) => ({ l, c: "auto", i: 1, k: "unchanged" })), ...(distant ? result(2, "unresolved") : []),
    ].slice(start, start + count),
    merge_resolve: (args) => {
      choice = args.choice;
      return merge();
    },
    startup_request: () => scenario.has("merge-motion") ? { kind: "merge" } : ({ kind: "compare", left: { type: "local", path: "/work/left" }, right: { type: "local", path: "/work/right" }, mergeBase: false }),
    pull_request_tools: () => ({ host: "github.com", git: { state: "ok", detail: "git" }, gh: { state: "ok", detail: "gh" }, account: null }),
    resolve_pull_request: () => ({ ...pullRequest, left: { type: "gitRev", repo: "/work/left", rev: "base" }, right: { type: "gitRev", repo: "/work/right", rev: "head" } }),
    pull_request_conversation: () => ({ ...pullRequest, state: "OPEN", head: "head", pinnedHead: "head", reviews: [], comments: [], threads: [], annotations: [], checks, truncated: false, id: "pr42", viewer: "reviewer", canComment: true, own: false, review: null, files: {} }),
    pull_request_checks: () => ({ checks, annotations: [], checksTruncated: false, annotationsTruncated: false }),
    pull_request_files: () => ({ files: { "mixed/changed.txt": { left: [[1, 2]], right: [[1, 2]] } }, truncated: false }),
    pull_request_write: () => new Promise((resolve) => (finishPrWrite = resolve)),
    open_session: ({ left, right }) => left.type === "gitRev" ? ({
      id: 5,
      left: { ...source(left.repo), rev: left.rev, writable: false },
      right: { ...source(right.repo), rev: right.rev, writable: false },
      isFile: false,
    }) : ({
      id: left.path === "/work/left" ? 1 : 3,
      left: source(left.path),
      right: source(right.path),
      isFile: /\.(txt|arxml)$/.test(left.path),
    }),
    close_session: () => null,
    side_source: ({ left, rel }) => ({ type: "local", path: `/work/${left ? "left" : "right"}/${rel}` }),
    run_compare: ({ invalidate }) => {
      if (invalidate && holdRefresh) {
        holdRefresh = false;
        return new Promise((_, reject) => (rejectRefresh = reject));
      }
      return { root: view(root, false), summary: summary(), arxml };
    },
    compare_arxml_project: ({ options }) => ({
      id: ++projects,
      sameModel: false,
      files: [["com.arxml", "types.arxml"], ["com.arxml", "diag.arxml", "types.arxml"]],
      renamed: [],
      packageMoves: [{ from: "/Units", to: "/Shared/Units", elements: 2, whole: true }],
      summary: { elements: [11, 11], same: 5, changed: options.arxml.uuids ? 1 : 2, moved: 4, renamed: 0, references: 0, leftOnly: 0, rightOnly: 0, onlyIds: options.arxml.uuids ? 0 : 1 },
      elements: [
        element("changed", "I-SIGNAL", "/Com/Signals/Speed", "/Com/Signals/Speed", [[0], [0]], { brief: "LENGTH 3 → 7" }),
        element("moved", "I-SIGNAL", "/Com/Signals/Diag", "/Com/Signals/Diag", [[0], [1]], { movedFile: true }),
        ...(options.arxml.uuids ? [] : [element("changed", "I-SIGNAL", "/Com/Signals/Wiper", "/Com/Signals/Wiper", [[0], [0]])]),
        element("moved", "COMPU-METHOD", "/Types/Linear", "/Shared/Linear", [[1], [2]], { movedPackage: true }),
        element("moved", "UNIT", "/Units/Kmh", "/Shared/Units/Kmh", [[1], [2]], { movedPackage: true, packageMove: 0 }),
        element("moved", "UNIT", "/Units/Volt", "/Shared/Units/Volt", [[1], [2]], { movedPackage: true, packageMove: 0 }),
      ],
      problems: [{ side: 1, path: "broken.arxml", message: "ARXML: unclosed element" }],
      conflicts: [],
    }),
    // Moved elements are equal, the others differ in the second line.
    open_arxml_element: ({ index }) => {
      if (scenario.has("sparse")) {
        const rowRuns = [0, 1000, 2000, 3000].flatMap((start) => [
          { start, end: start + 999, kind: "equal" },
          { start: start + 999, end: start + 1000, kind: "changed" },
        ]);
        return { id: 5, rows: 4000, rowRuns, stats: { changed: 4, added: 0, removed: 0, minor: 0 } };
      }
      const equal = index % 2 === 1;
      return {
        id: equal ? 4 : 2,
        rows: equal ? ecucRows.length : fileRows.length,
        rowRuns: [{ start: 0, end: 1, kind: "equal" }, ...(equal ? [] : [{ start: 1, end: 2, kind: "changed" }])],
        stats: { changed: equal ? 0 : 1, added: 0, removed: 0, minor: 0 },
      };
    },
    locate_arxml_element: () => 1,
    save_arxml_report: () => null,
    cancel_compare: () => rejectRefresh?.("cancelled"),
    compare_pairs: ({ pairs }) => {
      const result = pairs.map(([, right]) => ({ status: changedPairs.has(right.split("/").at(-1)) ? "different" : "same", message: null }));
      const action = nextPairs;
      nextPairs = undefined;
      if (action === "fail") throw new Error("Matched files could not be compared");
      if (action === "hold") return new Promise((resolve) => (finishPairs = () => resolve(result)));
      return result;
    },
    expand: ({ path, deep }) => {
      const result = view(find(path), !!deep);
      if (holdExpand === path) {
        holdExpand = undefined;
        return new Promise((resolve) => (finishExpand = () => resolve(result)));
      }
      return result;
    },
    refresh_paths: ({ paths }) => paths.map((p) => (find(p) ? entry(find(p)) : null)),
    copy_rows: ({ to }) => {
      copiedTo = to;
      return editResult(false, to);
    },
    undo: () => editResult(true, copiedTo),
    redo: () => editResult(false, copiedTo),
    copy_entries: ({ paths }) => {
      if (scenario.has("hold-copy")) return new Promise((resolve) => {
        window.__backend.finishCopy = () => resolve({ nodes: paths.map((p) => entry(find(p))), error: null, notTrashed: [] });
      });
      const error = scenario.has("copy-error") ? "Permission denied" : null;
      const nodes = paths.map((p) => {
        const node = find(p);
        if (!error) Object.assign(node, { right: file(), status: "same" });
        return entry(node);
      });
      return { nodes, error, notTrashed: [] };
    },
    delete_entries: ({ paths, left }) => ({ nodes: paths.map((p) => remove(p, left)), error: null, notTrashed: [] }),
    open_file_diff: ({ view: requested }) => {
      const view = arxml ? requested ?? "arxmlStructure" : firmware ? requested ?? "firmwareSymbols" : "text";
      const ecuc = view === "ecucValues";
      const views = [{ id: "text", label: "Text" }];
      if (arxml) views.unshift({ id: "arxmlStructure", label: "AUTOSAR structure" }, { id: "ecucValues", label: "ECUC values" });
      if (firmware) views.unshift({ id: "firmwareSymbols", label: "Firmware by symbol" }, { id: "firmware", label: "Firmware address map" });
      return {
        id: ecuc ? 4 : 2,
        rows: ecuc ? ecucRows.length : fileRows.length,
        sections: ecuc ? [] : [{ start: 1, end: 2 }],
        rowRuns: ecuc ? [{ start: 0, end: 1, kind: "equal" }] : [{ start: 0, end: 1, kind: "equal" }, { start: 1, end: 2, kind: "changed" }],
        stats: { changed: ecuc ? 0 : 1, added: 0, removed: 0, minor: 0 },
        left: fileSide,
        right: fileSide,
        syntax: null,
        identical: ecuc,
        view,
        views,
        image: null,
        note: view === "firmwareSymbols" ? "1 symbol changed: K_IdleSpeed (1 byte)." : null,
        equalView: null,
      };
    },
    "plugin:dialog|open": () => "/build/ecu.map",
    "plugin:dialog|save": () => "/work/result",
    file_rows: ({ id, start, count }) => {
      if (id !== 5) return (id === 4 ? ecucRows : fileRows).slice(start, start + count);
      return Array.from({ length: Math.min(count, 4000 - start) }, (_, i) => {
        const n = start + i;
        const changed = n % 1000 === 999;
        return { k: changed ? "changed" : "equal", l: line(n, "value"), r: line(n, changed ? "new " + n : "value") };
      });
    },
    search_diff: ({ query, options: { side } }) => {
      const hits = query === "needle" && side !== "left" ? [{ row: 1, side: 1, start: 0, end: 6 }] : [];
      const result = { hits, truncated: false };
      if (side === "both") return result;
      return new Promise((resolve) => pendingSearches.set(side, () => resolve(result)));
    },
  };

  let callbacks = 0;
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    transformCallback(callback) {
      const id = ++callbacks;
      window[`_${id}`] = callback;
      return id;
    },
    unregisterCallback() {},
    convertFileSrc: (path) => path,
    async invoke(command, args = {}) {
      calls.push({ command, args });
      if (command in commands) return structuredClone(await commands[command](args));
      if (command === "plugin:event|listen") {
        listeners.set(args.event, [...(listeners.get(args.event) ?? []), args.handler]);
        return ++callbacks;
      }
      return null;
    },
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__backend = {
    calls,
    count: (name) => calls.filter((c) => c.command === name).length,
    emit(event, payload) {
      for (const handler of listeners.get(event) ?? []) window["_" + handler]({ event, payload });
    },
    holdRefresh() { holdRefresh = true; },
    holdNextExpand(path) { holdExpand = path; },
    finishExpand() { finishExpand(); },
    holdNextPairs() { nextPairs = "hold"; },
    failNextPairs() { nextPairs = "fail"; },
    finishPairs() { finishPairs(); },
    finishPrWrite() { finishPrWrite(); },
    touch(path) { emitPaths([path]); },
    changeFile(path) {
      find(path).status = "different";
      settle(root);
      emitPaths([path]);
    },
    editMovedFile(name) {
      changedPairs.add(name);
      emitPaths([`after/${name}`]);
    },
    async finishSearch(side) {
      const finish = pendingSearches.get(side);
      if (!finish) throw new Error(`No pending ${side} search`);
      pendingSearches.delete(side);
      finish();
      // Let the app handle this response before the test delivers another one.
      await new Promise(requestAnimationFrame);
    },
  };
})();
