// The list of an ARXML project comparison: elements that differ, below their package.
import type { ArxmlElement, ArxmlProject, ArxmlStatus } from "./api";

export type ArxmlFilter = "all" | ArxmlStatus;

export type ArxmlRow = { package: string; count: number } | { index: number; element: ArxmlElement };

export const elementPath = (e: ArxmlElement): string => e.paths[1] ?? e.paths[0] ?? "";

const cut = (path: string) => path.lastIndexOf("/");
export const packageOf = (path: string): string => path.slice(0, Math.max(0, cut(path)));
export const nameOf = (path: string): string => path.slice(cut(path) + 1);

/** What the files hold outside their packages has no path. */
export const OUTSIDE = "Outside the packages";

/**
 * The elements to list, in order, each group headed by its package. `text` is looked
 * for in paths (also the one before a move), types and file names; several words all
 * have to be found.
 */
export function listRows(project: ArxmlProject, filter: ArxmlFilter, text: string): ArxmlRow[] {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (e: ArxmlElement) => {
    if (!words.length) return true;
    const files = e.files.flatMap((list, side) => list.map((f) => project.files[side][f]));
    const all = [...e.paths, e.tag, ...files].join("\n").toLowerCase();
    return words.every((w) => all.includes(w));
  };
  const groups = new Map<string, { index: number; element: ArxmlElement }[]>();
  project.elements.forEach((element, index) => {
    if ((filter !== "all" && element.status !== filter) || !matches(element)) return;
    const path = elementPath(element);
    const key = path ? packageOf(path) || "/" : OUTSIDE;
    const group = groups.get(key);
    if (group) group.push({ index, element });
    else groups.set(key, [{ index, element }]);
  });
  return [...groups].flatMap(([name, elements]) => [{ package: name, count: elements.length }, ...elements]);
}

/** What the list says about where an element is: its file, or how it moved. */
export function place(project: ArxmlProject, e: ArxmlElement): string {
  const names = (side: 0 | 1) => {
    const files = e.files[side].map((f) => project.files[side][f]);
    return files.length > 3 ? `${files.length} files` : files.join(" + ");
  };
  if (e.status === "leftOnly") return names(0);
  if (e.status === "rightOnly") return names(1);
  const parts = [e.movedFile ? `${names(0)} → ${names(1)}` : names(1)];
  if (e.movedPackage && e.paths[0]) parts.unshift(`from ${packageOf(e.paths[0]) || "/"}`);
  return parts.join(" · ");
}

/** Whether two sets of options read the same files the same way. */
export const sameOptions = (a: unknown, b: unknown): boolean => JSON.stringify(a) === JSON.stringify(b);
