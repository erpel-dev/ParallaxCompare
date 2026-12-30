// The list of an ARXML project comparison: elements that differ, below their package.
import type { ArxmlElement, ArxmlProject, ArxmlStatus } from "./api";

export type ArxmlFilter = "all" | ArxmlStatus;

export type ArxmlRow =
  | { package: string; count: number }
  /** A package that moved, for the elements that did nothing but go with it. */
  | { move: number; from: string; to: string; count: number; open: boolean }
  | { index: number; element: ArxmlElement };

/** An element to show in the comparison of its files. */
export interface ArxmlPlace {
  paths: [string | null, string | null];
  tag: string;
  /** Makes each request new. */
  n: number;
}

export const elementPath = (e: ArxmlElement): string => e.paths[1] ?? e.paths[0] ?? "";

const cut = (path: string) => path.lastIndexOf("/");
export const packageOf = (path: string): string => path.slice(0, Math.max(0, cut(path)));
export const nameOf = (path: string): string => path.slice(cut(path) + 1);

/** What the files hold outside their packages has no path. */
export const OUTSIDE = "Outside the packages";

/**
 * The elements that `text` finds: in paths (also the one before a move), types, file
 * names, and what changed. Several words all have to be found.
 */
export function find(project: ArxmlProject, text: string): number[] {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const all = project.elements.map((_, i) => i);
  if (!words.length) return all;
  return all.filter((i) => {
    const e = project.elements[i];
    const files = e.files.flatMap((list, side) => list.map((f) => project.files[side][f]));
    const said = [...e.paths, e.tag, e.variant, e.brief, ...files].join("\n").toLowerCase();
    return words.every((w) => said.includes(w));
  });
}

/** How many of the elements found each filter shows. */
export function countByStatus(project: ArxmlProject, found: number[]): Record<ArxmlFilter, number> {
  const counts: Record<ArxmlFilter, number> = { all: found.length, changed: 0, moved: 0, renamed: 0, references: 0, leftOnly: 0, rightOnly: 0 };
  for (const i of found) counts[project.elements[i].status]++;
  return counts;
}

/**
 * The rows for the elements found, in order, each group headed by its package. With
 * `open`, elements that only went with their package are one row, unless that package
 * move is among the open ones.
 */
export function listRows(project: ArxmlProject, filter: ArxmlFilter, found: number[], open: ReadonlySet<number> | null = null): ArxmlRow[] {
  type Listed = { index: number; element: ArxmlElement };
  const groups = new Map<string | number, Listed[]>();
  for (const index of found) {
    const element = project.elements[index];
    if (filter !== "all" && element.status !== filter) continue;
    const path = elementPath(element);
    const key = (open && element.packageMove) ?? (path ? packageOf(path) || "/" : OUTSIDE);
    const group = groups.get(key);
    if (group) group.push({ index, element });
    else groups.set(key, [{ index, element }]);
  }
  return [...groups].flatMap(([key, elements]): ArxmlRow[] => {
    if (typeof key === "string") return [{ package: key, count: elements.length }, ...elements];
    const { from, to } = project.packageMoves[key];
    // One alone is as well shown itself.
    if (elements.length === 1) return [{ package: packageOf(elementPath(elements[0].element)) || "/", count: 1 }, ...elements];
    const shown = !!open?.has(key);
    return [{ move: key, from: from || "/", to: to || "/", count: elements.length, open: shown }, ...(shown ? elements : [])];
  });
}

/** What the list says about an element besides its status: what changed, or where it was. */
export function says(e: ArxmlElement): string {
  const parts: string[] = [];
  const was = e.paths[0];
  if (e.renamed && was) parts.push(`was ${nameOf(was)}`);
  if (e.movedPackage && was) parts.push(`from ${packageOf(was) || "/"}`);
  if (e.brief) parts.push(e.brief);
  return parts.join(" · ");
}

/** The files an element is in, or how they changed. */
export function place(project: ArxmlProject, e: ArxmlElement): string {
  const names = (side: 0 | 1) => {
    const files = e.files[side].map((f) => project.files[side][f]);
    return files.length > 3 ? `${files.length} files` : files.join(" + ");
  };
  if (e.status === "leftOnly") return names(0);
  if (e.status === "rightOnly") return names(1);
  return e.movedFile ? `${names(0)} → ${names(1)}` : names(1);
}

/**
 * The files to compare for an element, by their paths on both sides: `file` of `side`,
 * or the one that fits best, next to the file it is in on the other side. A file by
 * the same name comes first, then the one it was renamed to.
 */
export function filesToCompare(project: ArxmlProject, e: ArxmlElement, side?: 0 | 1, file?: number): [string, string] | null {
  const pair = (l: number, r: number): [string, string] => [project.files[0][l], project.files[1][r]];
  const renamed = (l: number, r: number) => project.renamed.some(([a, b]) => a === l && b === r);
  const [left, right] = e.files.map((files, s) => (s === side && file !== undefined ? [file] : files));
  const pairs = left.flatMap((l) => right.map((r): [number, number] => [l, r]));
  const best = pairs.find(([l, r]) => project.files[0][l] === project.files[1][r]) ?? pairs.find(([l, r]) => renamed(l, r)) ?? pairs[0];
  if (best) return pair(...best);
  // On one side only: the file may still be on both.
  const alone = left[0] ?? right[0];
  if (alone === undefined) return null;
  const mine = left.length ? 0 : 1;
  const now = project.renamed.find((r) => r[mine] === alone);
  const path = project.files[mine][alone];
  return now && !project.files[1 - mine].includes(path) ? pair(...now) : [path, path];
}

/** Whether two sets of options read the same files the same way. */
export const sameOptions = (a: unknown, b: unknown): boolean => JSON.stringify(a) === JSON.stringify(b);
