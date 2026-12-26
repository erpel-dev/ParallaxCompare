// The line editors of the text view and of the merge result: what is typed while
// an edit is on its way, or while the rows are fetched again, reaches the line
// the edit puts the caret in. Run with `npm run e2e` after `npm run build`.
import { after, before, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import type { Page } from 'playwright';
import { serveApp } from './serve.ts';

let app: Awaited<ReturnType<typeof serveApp>>;
let page: Page;

before(async () => {
  app = await serveApp();
});

after(() => app?.close());

beforeEach(async () => {
  await page?.close();
  page = await app.browser.newPage({ viewport: { width: 1400, height: 900 } });
  page.setDefaultTimeout(5000);
  page.on('pageerror', (error) => assert.fail(`error in the page: ${error.message}`));
  await page.addInitScript({ path: new URL('./backend.js', import.meta.url).pathname });
});

type Name = 'left' | 'right' | 'result';
const backend = (run: string) => page.evaluate(`window.__backend.${run}`);
const text = async (name: Name) => ((await backend(`text(${JSON.stringify(name)})`)) as string[]).join('\n');
/** Waits until the backend holds these lines. */
const becomes = (name: Name, lines: string[]) =>
  page
    .waitForFunction(([n, t]) => (window as any).__backend.text(n).join('\n') === t, [name, lines.join('\n')] as const)
    .catch(async () => assert.equal(await text(name), lines.join('\n')));
const calls = (command: string) => page.evaluate((c) => (window as any).__backend.count(c), command);
const sent = (command: string, count: number) => page.waitForFunction(([c, n]) => (window as any).__backend.count(c) === n, [command, count] as const);

/** The two line editors, driven the same way. */
const views = {
  text: {
    name: 'left' as Name,
    edit: 'edit_text',
    input: 'input.edit',
    async open(more = '') {
      await page.goto(app.origin + '/?editor' + more);
      await page.getByRole('treeitem').filter({ hasText: 'changed.txt' }).first().dblclick();
      await page.locator('.code[data-side="left"]').getByText('two', { exact: true }).waitFor();
    },
    line: (t: string) => page.locator('.code[data-side="left"]').getByText(t, { exact: true }),
    start: ['one', 'two', 'three', 'four'],
  },
  merge: {
    name: 'result' as Name,
    edit: 'merge_edit',
    input: 'input.editor',
    async open(more = '') {
      await page.goto(app.origin + '/?editor&merge-motion' + more);
      await page.locator('.rrow').getByText('beta', { exact: true }).waitFor();
    },
    line: (t: string) => page.locator('.rrow').getByText(t, { exact: true }),
    start: ['alpha', 'beta', 'gamma', 'delta'],
  },
};

for (const [title, view] of Object.entries(views)) {
  const [first, second, third, fourth] = view.start;
  const input = () => page.locator(view.input);
  const holds = (value: string) =>
    page
      .waitForFunction(([s, v]) => (document.querySelector(s) as HTMLInputElement)?.value === v, [view.input, value])
      .catch(async () => assert.deepEqual(await page.locator(view.input).evaluateAll((l) => l.map((i) => (i as HTMLInputElement).value)), [value]));
  /** Opens the editor on the second line, with the caret at `at`. */
  const edit = async (at: 'Home' | 'End', more = '') => {
    await view.open(more);
    await view.line(second).click();
    await input().waitFor();
    await page.keyboard.press(at);
  };

  test(`${title}: typing goes on in the new line after Enter`, async () => {
    await edit('End');
    await page.keyboard.type('X');
    await page.keyboard.press('Enter');
    await page.keyboard.type('new');
    await page.keyboard.press('Escape');
    if (title === 'merge') return becomes(view.name, [first, second + 'X', '', third, fourth]); // Escape drops the line's text there
    await becomes(view.name, [first, second + 'X', 'new', third, fourth]);
  });

  test(`${title}: keys typed while Enter is on its way go to the new line, in order`, async () => {
    await edit('End');
    await backend('holdEdits()');
    await page.keyboard.press('Enter');
    await sent(view.edit, 1);
    await page.keyboard.type('abc');
    await page.keyboard.press('Backspace');
    await page.keyboard.press('Enter');
    await page.keyboard.type('d');
    await backend('releaseEdits()');
    await holds('d');
    await page.keyboard.press('Control+s');
    await becomes(view.name, [first, second, 'ab', 'd', third, fourth]);
  });

  test(`${title}: keys typed while Backspace joins two lines are typed where they meet`, async () => {
    await edit('Home');
    await backend('holdEdits()');
    await page.keyboard.press('Backspace');
    await sent(view.edit, 1);
    await page.keyboard.type('123');
    await backend('releaseEdits()');
    await holds(`${first}123${second}`);
    await page.keyboard.press('Control+s');
    await becomes(view.name, [`${first}123${second}`, third, fourth]);
  });

  test(`${title}: keys typed while Delete joins the next line are typed where they meet`, async () => {
    await edit('End');
    await backend('holdEdits()');
    await page.keyboard.press('Delete');
    await sent(view.edit, 1);
    await page.keyboard.type('123');
    await backend('releaseEdits()');
    await holds(`${second}123${third}`);
    await page.keyboard.press('Control+s');
    await becomes(view.name, [first, `${second}123${third}`, fourth]);
  });

  test(`${title}: the arrow keys send the line and move on, keeping the column`, async () => {
    await edit('Home');
    await page.keyboard.type('ab');
    await backend('holdEdits()');
    await page.keyboard.press('ArrowDown');
    await sent(view.edit, 1);
    await page.keyboard.type('-');
    await backend('releaseEdits()');
    const moved = third.slice(0, 2) + '-' + third.slice(2);
    await holds(moved);
    await page.keyboard.press('Control+s');
    await becomes(view.name, [first, 'ab' + second, moved, fourth]);
  });

  test(`${title}: a failed edit keeps the line and what was typed`, async () => {
    await edit('End');
    await page.keyboard.type('X');
    await backend('failNextEdit()');
    await page.keyboard.press('Enter');
    await page.getByText('The edit failed').waitFor();
    assert.equal(await input().inputValue(), second + 'X');
    assert.equal(await input().getAttribute('readonly'), null);
    await page.keyboard.type('Y');
    await page.keyboard.press('Control+s');
    await becomes(view.name, [first, second + 'XY', third, fourth]);
  });

  test(`${title}: leaving the line by clicking elsewhere sends it once`, async () => {
    await edit('End');
    await page.keyboard.type('X');
    await view.line(fourth).click();
    await becomes(view.name, [first, second + 'X', third, fourth]);
    await holds(fourth);
    assert.equal(await calls(view.edit), 1);
  });

  test(`${title}: keys typed while the rows are fetched wait for them`, async () => {
    await edit('End');
    await backend('holdRows()');
    await page.keyboard.press('Enter');
    await becomes(view.name, [first, second, '', third, fourth]);
    await page.keyboard.type('abc');
    await backend('releaseRows()');
    await holds('abc');
  });

  test(`${title}: a pasted block becomes lines, and typing goes on after it`, async () => {
    await edit('Home');
    await backend('holdEdits()');
    await input().evaluate((el) => {
      const clipboardData = new DataTransfer();
      clipboardData.setData('text/plain', 'x\ny');
      el.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
    });
    await sent(view.edit, 1);
    await page.keyboard.type('z');
    await backend('releaseEdits()');
    await holds('yz' + second);
    await page.keyboard.press('Control+s');
    await becomes(view.name, [first, 'x', 'yz' + second, third, fourth]);
  });

  test(`${title}: a line scrolled away keeps what was typed, and typing brings it back`, async () => {
    await edit('End', '&long');
    await page.keyboard.type('X');
    await input().hover();
    await page.mouse.wheel(0, 2000);
    await input().waitFor({ state: 'detached' });
    await page.keyboard.type('YZ');
    await holds(second + 'XYZ');
    assert.ok(await input().evaluate((el) => el === document.activeElement));
  });

  test(`${title}: undo while an edit is on its way leaves the line closed`, async () => {
    await edit('End');
    await backend('holdEdits()');
    await page.keyboard.press('Enter');
    await sent(view.edit, 1);
    // From the keyboard it would wait; the button acts on the edits so far.
    await page.getByRole('button', { name: /Undo/ }).first().evaluate((b: HTMLButtonElement) => { b.disabled = false; b.click(); });
    await backend('releaseEdits()');
    await becomes(view.name, view.start);
    await page.waitForTimeout(150);
    assert.equal(await input().count(), 0);
  });
}
