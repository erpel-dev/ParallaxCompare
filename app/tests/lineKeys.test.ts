import { test } from 'node:test';
import assert from 'node:assert/strict';
import { isHeld, pressKey, type Typed } from '../src/lib/lineKeys.ts';

const key = (key: string, mods = '') => ({ key, shiftKey: mods.includes('s'), ctrlKey: mods.includes('c'), metaKey: false, altKey: mods.includes('a') });
/** An input written with its caret as |, or its selection as [ ] (] first: backwards). */
const parse = (s: string): Typed => {
  const marks = [...s].flatMap((c, i) => ('|[]'.includes(c) ? [i] : []));
  const [from, to] = [marks[0], (marks[1] ?? marks[0] + 1) - 1];
  return { text: s.replace(/[|[\]]/g, ''), from, to, back: s[marks[0]] === ']' };
};
const show = ({ text, from, to, back }: Typed) =>
  from === to ? text.slice(0, from) + '|' + text.slice(from) : text.slice(0, from) + (back ? ']' : '[') + text.slice(from, to) + (back ? '[' : ']') + text.slice(to);
const press = (input: string, name: string, mods = '') => {
  const typed = pressKey(parse(input), key(name, mods));
  return typed && show(typed);
};

test('held keys change the text as an input does', () => {
  assert.equal(press('ab|c', 'x'), 'abx|c');
  assert.equal(press('a[bc]d', 'x'), 'ax|d');
  assert.equal(press('ab|c', 'Backspace'), 'a|c');
  assert.equal(press('|abc', 'Backspace'), '|abc');
  assert.equal(press('a[bc]d', 'Backspace'), 'a|d');
  assert.equal(press('ab|c', 'Delete'), 'ab|');
  assert.equal(press('abc|', 'Delete'), 'abc|');
  assert.equal(press('a[bc]d', 'Delete'), 'a|d');
});

test('held keys move the caret and the selection as an input does', () => {
  assert.equal(press('ab|c', 'ArrowLeft'), 'a|bc');
  assert.equal(press('a[bc]d', 'ArrowLeft'), 'a|bcd');
  assert.equal(press('a[bc]d', 'ArrowRight'), 'abc|d');
  assert.equal(press('ab|c', 'ArrowLeft', 's'), 'a]b[c');
  assert.equal(press('a]b[c', 'ArrowLeft', 's'), ']ab[c');
  assert.equal(press('a]b[c', 'ArrowRight', 's'), 'ab|c');
  assert.equal(press('ab|c', 'Home'), '|abc');
  assert.equal(press('ab|c', 'End', 's'), 'ab[c]');
  assert.equal(press('ab|c', 'a', 'c'), '[abc]');
  assert.equal(press('ab|c', 's', 'c'), null);
});

test('only keys the editor handles are held', () => {
  for (const k of ['x', ' ', 'Enter', 'ArrowDown', 'F2']) assert.ok(isHeld(key(k)), k);
  for (const k of ['s', 'z', 'a']) assert.ok(isHeld(key(k, 'c')), k);
  for (const e of [key('c', 'c'), key('w', 'c'), key('F8'), key('ArrowLeft', 'a'), key('Shift')]) assert.ok(!isHeld(e), e.key);
});
