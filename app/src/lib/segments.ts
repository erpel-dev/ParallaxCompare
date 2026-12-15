import type { Hit, LineView } from "./api";

interface Segment {
  text: string;
  color: string | null;
  mark: boolean;
  /** Part of a search match; `now` for the current one. */
  hit: boolean;
  now: boolean;
}

/** Splits a line at every syntax-colour, change-mark and match boundary. */
export function segments(line: LineView, hits: Hit[] = [], currentHit?: Hit): Segment[] {
  // Matches count from the start of the line; a long line is shown from `o` on.
  const o = line.o ?? 0;
  const found = hits
    .map((h) => ({ hit: h, start: Math.max(0, h.start - o), end: Math.min(line.t.length, h.end - o) }))
    .filter((h) => h.start < h.end);
  const cuts = new Set<number>([0, line.t.length]);
  for (const [a, b] of line.s) cuts.add(a).add(b);
  for (const [a, b] of line.m) cuts.add(a).add(b);
  for (const h of found) cuts.add(h.start).add(h.end);
  const points = [...cuts].filter((p) => p <= line.t.length).sort((a, b) => a - b);
  const out: Segment[] = [];
  // Sweep in start order. Every endpoint is a cut, so an active range
  // covers the entire segment. The current hit may overlap another hit.
  const marks = line.m.some(([a], i) => i > 0 && a < line.m[i - 1][0])
    ? [...line.m].sort((a, b) => a[0] - b[0]) : line.m;
  if (found.length > 1) found.sort((a, b) => a.start - b.start);
  const current = currentHit && found.find((h) => h.hit === currentHit);
  let si = 0, mi = 0, hi = 0;
  for (let i = 0; i + 1 < points.length; i++) {
    const [a, b] = [points[i], points[i + 1]];
    while (si < line.s.length && line.s[si][1] <= a) si++;
    while (mi < marks.length && marks[mi][1] <= a) mi++;
    while (hi < found.length && found[hi].end <= a) hi++;
    const span = si < line.s.length && line.s[si][0] <= a ? line.s[si] : null;
    out.push({
      text: line.t.slice(a, b),
      color: span ? "#" + span[2].toString(16).padStart(6, "0") : null,
      mark: mi < marks.length && marks[mi][0] <= a,
      hit: hi < found.length && found[hi].start <= a,
      now: !!current && current.start <= a && b <= current.end,
    });
  }
  return out;
}
