import { test } from "node:test";
import assert from "node:assert/strict";
import { countByStatus, filesToCompare, find, listRows as list, nameOf, packageOf, place, says, OUTSIDE, type ArxmlFilter } from "../src/lib/arxmlProject.ts";
import type { ArxmlElement, ArxmlProject } from "../src/lib/api.ts";

const element = (status: ArxmlElement["status"], left: string | null, right: string | null, more: Partial<ArxmlElement> = {}): ArxmlElement => ({
  status, tag: "I-SIGNAL", paths: [left, right], files: [left === null ? [] : [0], right === null ? [] : [0]], movedFile: false, movedPackage: false,
  renamed: false, variant: null, brief: null, packageMove: null, ...more,
});
const project = (...elements: ArxmlElement[]) =>
  ({ elements, files: [["a.arxml", "b.arxml"], ["a.arxml", "c.arxml"]], renamed: [], packageMoves: [{ from: "/Old", to: "/New", elements: 2, whole: true }] }) as unknown as ArxmlProject;
const listRows = (p: ArxmlProject, filter: ArxmlFilter, text: string, open: ReadonlySet<number> | null = null) => list(p, filter, find(p, text), open);
const label = (r: ReturnType<typeof list>[number]) => ("index" in r ? r.index : "move" in r ? `${r.from} → ${r.to} ${r.count}` : `${r.package} ${r.count}`);

test("elements are listed below their package, in order", () => {
  const p = project(
    element("changed", "", "", { tag: "AUTOSAR" }),
    element("changed", "/P/A", "/P/A"),
    element("leftOnly", "/P/B", null),
    element("rightOnly", null, "/P/Sub/C"),
    element("rightOnly", null, "/Top", { tag: "AR-PACKAGE" }),
  );
  const shown = (filter: ArxmlFilter, text = "") => listRows(p, filter, text).map(label);
  assert.deepEqual(shown("all"), [`${OUTSIDE} 1`, 0, "/P 2", 1, 2, "/P/Sub 1", 3, "/ 1", 4]);
  assert.deepEqual(shown("rightOnly"), ["/P/Sub 1", 3, "/ 1", 4]);
  assert.deepEqual(shown("all", "signal /p/b"), ["/P 1", 2]);
  assert.deepEqual(shown("all", "nothing"), []);
});

test("a move is found by its old package and by its files, and says both", () => {
  const p = project(element("moved", "/Old/A", "/New/A", { files: [[0, 1], [1]], movedFile: true, movedPackage: true }));
  for (const text of ["/old", "/new", "b.arxml", "c.arxml"]) assert.equal(listRows(p, "moved", text).length, 2, text);
  assert.equal(place(p, p.elements[0]), "a.arxml + b.arxml → c.arxml");
  assert.equal(says(p.elements[0]), "from /Old");
  assert.equal(says(element("changed", "/P/A", "/Q/B", { renamed: true, movedPackage: true, brief: "LENGTH 3 → 7" })), "was A · from /P · LENGTH 3 → 7");
  assert.equal(place(p, element("leftOnly", "/P/A", null)), "a.arxml");
  assert.equal(place(p, element("changed", "/P/A", "/P/A", { files: [[0], [0, 1, 0, 1]] })), "4 files");
});

test("a path splits into package and name", () => {
  assert.deepEqual([packageOf("/P/Sub/A"), nameOf("/P/Sub/A"), packageOf("/A"), nameOf("/A")], ["/P/Sub", "A", "", "A"]);
});

test("elements that only went with their package are one row until it is opened", () => {
  const gone = { movedPackage: true, packageMove: 0 };
  const p = project(
    element("moved", "/Old/A", "/New/A", gone),
    element("moved", "/Old/B", "/New/B", gone),
    element("changed", "/Old/C", "/New/C", { movedPackage: true, brief: "LENGTH 3 → 7" }),
  );
  const shown = (open: ReadonlySet<number> | null, text = "") => listRows(p, "all", text, open).map(label);
  assert.deepEqual(shown(new Set()), ["/Old → /New 2", "/New 1", 2]);
  assert.deepEqual(shown(new Set([0])), ["/Old → /New 2", 0, 1, "/New 1", 2]);
  // Without the set, as when searching, each is listed itself; so is one alone.
  assert.deepEqual(shown(null), ["/New 3", 0, 1, 2]);
  assert.deepEqual(shown(new Set(), "/new/b"), ["/New 1", 1]);
  assert.deepEqual(find(p, "length 7"), [2]);
  const { all, moved, changed, renamed } = countByStatus(p, find(p, "/old/"));
  assert.deepEqual([all, moved, changed, renamed], [3, 2, 1, 0]);
});

test("a file is compared with the one its element is in on the other side", () => {
  const p = project();
  p.files = [["a.arxml", "b_v1.arxml"], ["a.arxml", "b_v2.arxml", "c.arxml"]];
  p.renamed = [[1, 1]];
  const open = (left: number[], right: number[], ...file: [] | [0 | 1, number]) =>
    filesToCompare(p, element("moved", left.length ? "/P/A" : null, right.length ? "/P/A" : null, { files: [left, right] }), ...file);
  // By the same name first, then the renamed one, then where it went.
  assert.deepEqual(open([0, 1], [2, 0]), ["a.arxml", "a.arxml"]);
  assert.deepEqual(open([1], [2, 1]), ["b_v1.arxml", "b_v2.arxml"]);
  assert.deepEqual(open([0], [2]), ["a.arxml", "c.arxml"]);
  // The file asked for stays.
  assert.deepEqual(open([0, 1], [0, 2], 1, 2), ["a.arxml", "c.arxml"]);
  // An element of one side: its file may still be on the other.
  assert.deepEqual(open([1], []), ["b_v1.arxml", "b_v2.arxml"]);
  assert.deepEqual(open([], [2]), ["c.arxml", "c.arxml"]);
  assert.equal(open([], []), null);
});
