/** Selected paths in display order, with descendants of selected entries pruned. */
export function selectionTargets(paths: string[]): string[] {
  const selected = new Set(paths);
  return paths.filter((path) => {
    if (path && selected.has("")) return false;
    for (let slash = path.indexOf("/"); slash !== -1; slash = path.indexOf("/", slash + 1)) {
      if (selected.has(path.slice(0, slash))) return false;
    }
    return true;
  });
}

/** Reuse one index for navigation and row lookup until the displayed rows change. */
export function indexRows(rows: { path: string }[]): Map<string, number> {
  const index = new Map<string, number>();
  for (let i = 0; i < rows.length; i++) index.set(rows[i].path, i);
  return index;
}

export function visibleSelection(rows: { path: string }[], index: ReadonlyMap<string, number>, selection: ReadonlySet<string>): string[] {
  if (selection.size === 1) {
    const [path] = selection;
    return index.has(path) ? [path] : [];
  }
  return rows.filter((r) => selection.has(r.path)).map((r) => r.path);
}
