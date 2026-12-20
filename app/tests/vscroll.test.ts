import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MAX_SCROLL_HEIGHT, scrollScale, windowOffset, windowPlacement } from '../src/lib/vscroll.ts';

const ROW = 22;

/** Where row `i` of a window starting at `first` lands inside the spacer. */
function rowAt(scrollTop: number, scale: number, first: number, i: number): number {
  const { offset, origin } = windowPlacement(scrollTop, scale, first, ROW);
  return offset + (i - origin) * ROW;
}

test('content that fits keeps every row at its own place while the window moves', () => {
  for (const first of [0, 1, 37, 5000]) {
    assert.deepEqual(windowPlacement(first * ROW + 7, 1, first, ROW), { offset: 0, origin: 0 });
    assert.equal(rowAt(first * ROW + 7, 1, first, first + 3), (first + 3) * ROW);
  }
});

test('rows land where the moving window put them before', () => {
  const viewHeight = 800;
  for (const rows of [1_000, 2_000_000]) {
    const scale = scrollScale(rows * ROW, viewHeight);
    for (const scrollTop of [0, 12_345, Math.min(rows * ROW, MAX_SCROLL_HEIGHT) - viewHeight]) {
      const first = Math.max(0, Math.floor((scrollTop * scale) / ROW) - 10);
      for (const k of [0, 5, 40]) {
        assert.equal(rowAt(scrollTop, scale, first, first + k), windowOffset(scrollTop, scale, first, ROW) + k * ROW);
      }
    }
  }
});
