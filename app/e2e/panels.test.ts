// Forms, popovers and progress notes that must not outlive what they are about.
// Run with `npm run e2e` after `npm run build`.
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
  await page.goto(app.origin);
  await page.getByText('Showing').waitFor();
});

const shown = () => page.locator('.page:not([hidden])');
const newComparison = () => page.getByTitle('New comparison (Ctrl+T)').click();

test('turning the syntax-aware merge off ends the note that it runs in the conflicts list', async () => {
  await newComparison();
  await page.getByRole('button', { name: /Resolve conflicts in a repository/ }).click();
  await shown().locator('.extra input').fill('/work/repo');
  await page.keyboard.press('Enter');
  const note = page.getByText('Merging by syntax…');
  await note.waitFor();
  await page.getByRole('button', { name: 'Open merge' }).click();
  await page.getByRole('button', { name: /Syntax-aware/ }).click();
  await page.getByRole('radio', { name: /^Off/ }).check();
  await page.evaluate(() => (window as any).__backend.finishSyntax());
  // The conflicts list is in a tab behind this one.
  await note.waitFor({ state: 'detached' });
  // Turned on again, the files are merged again, and the note ends with that.
  await page.getByRole('radio', { name: /^Built in/ }).check();
  await note.waitFor({ state: 'attached' });
  await page.evaluate(() => (window as any).__backend.finishSyntax());
  await note.waitFor({ state: 'detached' });
});

test('a side shows one panel at a time, also when opened from the command palette', async () => {
  await page.getByRole('treeitem').filter({ hasText: 'changed.txt' }).first().dblclick();
  await page.getByText('needle').first().waitFor();
  const run = async (command: string) => {
    await page.keyboard.press('Control+k');
    await page.keyboard.type(command);
    await page.keyboard.press('Enter');
  };
  const popovers = shown().locator('.pathbars .popover');
  await run('Git history of this file');
  await popovers.filter({ hasText: 'Git history · Left side' }).waitFor();
  await run('Change source');
  await popovers.filter({ hasText: 'Left side source' }).waitFor();
  assert.equal(await popovers.count(), 1);
  await run('Git history of this file');
  await popovers.filter({ hasText: 'Git history · Left side' }).waitFor();
  assert.equal(await popovers.count(), 1);
  await run('Edit path');
  await page.getByRole('textbox', { name: 'Left path' }).waitFor();
  assert.equal(await popovers.count(), 0);
});

test('a recent comparison put into the form shows, also from the merge form', async () => {
  await newComparison();
  await page.getByRole('button', { name: /Merge three files/ }).click();
  await shown().locator('.extra').first().waitFor();
  await shown().getByTitle('Put into the form above to change it').first().click();
  await page.getByRole('textbox', { name: 'Left path' }).last().waitFor();
  assert.equal(await shown().locator('.extra').count(), 0);
  assert.equal(await shown().getByRole('textbox', { name: 'Left path' }).inputValue(), '/work/left');
});

test('paths dropped on the window show in the form, also from the merge form', async () => {
  await newComparison();
  await page.getByRole('button', { name: /Merge three files/ }).click();
  await shown().locator('.extra').first().waitFor();
  await page.evaluate(() => {
    const position = { x: 700, y: 300 };
    (window as any).__backend.emit('tauri://drag-enter', { paths: ['/work/a', '/work/b'], position });
    (window as any).__backend.emit('tauri://drag-drop', { paths: ['/work/a', '/work/b'], position });
  });
  await shown().getByRole('textbox', { name: 'Left path' }).waitFor();
  assert.equal(await shown().getByRole('textbox', { name: 'Left path' }).inputValue(), '/work/a');
  assert.equal(await shown().getByRole('textbox', { name: 'Right path' }).inputValue(), '/work/b');
});
