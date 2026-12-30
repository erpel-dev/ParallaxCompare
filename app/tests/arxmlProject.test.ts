import { test } from "node:test";
import assert from "node:assert/strict";
import { listRows, nameOf, packageOf, place, OUTSIDE } from "../src/lib/arxmlProject.ts";
import type { ArxmlElement, ArxmlProject } from "../src/lib/api.ts";

const element = (status: ArxmlElement["status"], left: string | null, right: string | null, more: Partial<ArxmlElement> = {}): ArxmlElement => ({
  status, tag: "I-SIGNAL", paths: [left, right], files: [left === null ? [] : [0], right === null ? [] : [0]], movedFile: false, movedPackage: false, ...more,
});
const project = (...elements: ArxmlElement[]) =>
  ({ elements, files: [["a.arxml", "b.arxml"], ["a.arxml", "c.arxml"]] }) as unknown as ArxmlProject;

test("elements are listed below their package, in order", () => {
  const p = project(
    element("changed", "", "", { tag: "AUTOSAR" }),
    element("changed", "/P/A", "/P/A"),
    element("leftOnly", "/P/B", null),
    element("rightOnly", null, "/P/Sub/C"),
    element("rightOnly", null, "/Top", { tag: "AR-PACKAGE" }),
  );
  const shown = (filter: Parameters<typeof listRows>[1], text = "") =>
    listRows(p, filter, text).map((r) => ("index" in r ? r.index : `${r.package} ${r.count}`));
  assert.deepEqual(shown("all"), [`${OUTSIDE} 1`, 0, "/P 2", 1, 2, "/P/Sub 1", 3, "/ 1", 4]);
  assert.deepEqual(shown("rightOnly"), ["/P/Sub 1", 3, "/ 1", 4]);
  assert.deepEqual(shown("all", "signal /p/b"), ["/P 1", 2]);
  assert.deepEqual(shown("all", "nothing"), []);
});

test("a move is found by its old package and by its files, and says both", () => {
  const p = project(element("moved", "/Old/A", "/New/A", { files: [[0, 1], [1]], movedFile: true, movedPackage: true }));
  for (const text of ["/old", "/new", "b.arxml", "c.arxml"]) assert.equal(listRows(p, "moved", text).length, 2, text);
  assert.equal(place(p, p.elements[0]), "from /Old · a.arxml + b.arxml → c.arxml");
  assert.equal(place(p, element("leftOnly", "/P/A", null)), "a.arxml");
  assert.equal(place(p, element("changed", "/P/A", "/P/A", { files: [[0], [0, 1, 0, 1]] })), "4 files");
});

test("a path splits into package and name", () => {
  assert.deepEqual([packageOf("/P/Sub/A"), nameOf("/P/Sub/A"), packageOf("/A"), nameOf("/A")], ["/P/Sub", "A", "", "A"]);
});
