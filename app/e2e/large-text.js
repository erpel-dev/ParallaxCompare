// For the scroll benchmark, loaded after backend.js: changed.txt becomes a large
// highlighted file with a difference every few lines (?lines=50000), and every
// command answers after a delay like an IPC round trip (?ipc=2, in ms).
(() => {
  const q = new URLSearchParams(location.search);
  const LINES = +(q.get("lines") ?? 50000);
  const DELAY = +(q.get("ipc") ?? 2);
  const words = ["let", "const", "value", "return", "if", "else", "for", "while", "function", "result", "index", "count", "buffer", "string", "number"];
  const colors = [0x569cd6, 0xce9178, 0x4ec9b0, 0xdcdcaa, 0x9cdcfe, 0x6a9955, 0xd4d4d4];
  function mk(n, variant) {
    let t = "    ".repeat(n % 4);
    const s = [];
    const parts = 6 + (n % 7);
    for (let i = 0; i < parts; i++) {
      const w = words[(n * 7 + i * 3 + variant) % words.length];
      const a = t.length;
      t += w;
      s.push([a, t.length, colors[(n + i) % colors.length]]);
      t += i % 3 === 2 ? "(" : " ";
    }
    t += `${n}); // line ${n}`;
    s.push([t.length - 12, t.length, 0x6a9955]);
    return { n, t, s, m: variant ? [[4, 12], [20, 26]] : [] };
  }
  const kinds = (i) => (i % 10 === 3 ? "changed" : i % 37 === 5 ? "added" : "equal");
  const row = (i) => {
    const k = kinds(i);
    if (k === "added") return { k, l: null, r: mk(i, 0) };
    return { k, l: mk(i, 0), r: mk(i, k === "changed" ? 1 : 0) };
  };
  const runs = [];
  const sections = [];
  for (let i = 0; i < LINES; i++) {
    const k = kinds(i);
    if (runs.length && runs[runs.length - 1].kind === k && runs[runs.length - 1].end === i) runs[runs.length - 1].end++;
    else runs.push({ start: i, end: i + 1, kind: k });
    if (k !== "equal") sections.push({ start: i, end: i + 1 });
  }
  const side = { exists: true, size: LINES * 60, binary: false, encoding: "UTF-8", lineEnding: "LF", bom: false, lines: LINES, editable: true, path: "x", display: "x" };
  const inner = window.__TAURI_INTERNALS__.invoke;
  window.__TAURI_INTERNALS__.invoke = async (command, args = {}) => {
    if (DELAY) await new Promise((r) => setTimeout(r, DELAY));
    if (command === "open_file_diff") {
      const base = await inner(command, args);
      return { ...base, id: 77, rows: LINES, sections, rowRuns: runs, stats: { changed: sections.length, added: 0, removed: 0, minor: 0 }, left: { ...base.left, lines: LINES }, right: { ...base.right, lines: LINES }, syntax: "C" };
    }
    if (command === "file_rows" && args.id === 77) {
      const out = [];
      for (let i = args.start; i < Math.min(LINES, args.start + args.count); i++) out.push(row(i));
      return JSON.parse(JSON.stringify(out));
    }
    return inner(command, args);
  };
})();
