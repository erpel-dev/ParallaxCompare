import { test } from 'node:test';
import assert from 'node:assert/strict';
import { indexRows, selectionTargets, visibleSelection } from '../src/lib/selection.ts';

test('prunes ancestors regardless of display order, preserving unrelated paths', () => {
  assert.deepEqual(selectionTargets(['a/b/c', 'a-b', 'a/b', 'z/child', 'a', 'z']), ['a-b', 'a', 'z']);
  assert.deepEqual(selectionTargets(['folder/file', 'folder2/file']), ['folder/file', 'folder2/file']);
  assert.deepEqual(selectionTargets(['leaf', '', 'other']), ['']);
  assert.deepEqual(selectionTargets([]), []);
});

test('bulk sibling selection and mixed selected folders remain practical', () => {
  const siblings = Array.from({ length: 100000 }, (_, i) => `file-${i}.txt`);
  assert.deepEqual(selectionTargets(siblings), siblings);
  const mixed = siblings.flatMap((p) => [p, `${p}/child`, `${p}/child/leaf`]);
  assert.deepEqual(selectionTargets(mixed), siblings);
});

test('selection follows display order and excludes hidden paths after a refresh', () => {
  const rows = ['z', 'a', 'b'].map(path => ({ path }));
  const index = indexRows(rows);
  assert.equal(index.get('z'), 0);
  assert.equal(index.get('b'), 2);
  assert.deepEqual(visibleSelection(rows, index, new Set(['z'])), ['z']);
  assert.deepEqual(visibleSelection(rows, index, new Set(['b', 'gone', 'z'])), ['z', 'b']);
  const filtered = rows.slice(1);
  assert.deepEqual(visibleSelection(filtered, indexRows(filtered), new Set(['z'])), []);
});
