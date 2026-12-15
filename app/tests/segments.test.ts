import { test } from 'node:test';
import assert from 'node:assert/strict';
import { segments } from '../src/lib/segments.ts';

test('clipped, overlapping hits retain the current match and syntax colour', () => {
  const hit = (start: number, end: number) => ({ row: 0, side: 0 as const, start, end });
  const current = hit(12, 14);
  const hits = [current, hit(8, 13), hit(15, 20), hit(0, 3)];
  const result = segments({ n: 1, t: 'abcdef', o: 10, s: [[2, 4, 255]], m: [[3, 5], [1, 4]] }, hits, current);
  assert.deepEqual(result.map(s => [s.text, s.mark, s.hit, s.now, s.color]), [
    ['a', false, true, false, null],
    ['b', true, true, false, null],
    ['c', true, true, true, '#0000ff'],
    ['d', true, true, true, '#0000ff'],
    ['e', true, false, false, null],
    ['f', false, true, false, null],
  ]);
});

test('plain text needs no ranges or current match', () => {
  assert.deepEqual(segments({ n: 1, t: 'plain', s: [], m: [] }), [
    { text: 'plain', color: null, mark: false, hit: false, now: false },
  ]);
});
