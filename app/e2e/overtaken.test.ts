// Answers that come late, or not at all: what was asked for since is what counts.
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
});

const backend = (call: string) => page.evaluate(`window.__backend.${call}`);
const asked = (command: string, times: number) => page.waitForFunction(([c, n]) => (window as any).__backend.taken(c).length === n, [command, times] as const);
/** Lets the page act on what the backend said. */
const settled = () => page.evaluate(() => new Promise((done) => setTimeout(done, 50)));

const syntaxButton = () => page.getByRole('button', { name: /Syntax-aware/ });
const status = () => page.locator('.menu .status, .popover .status, p.status').innerText();

/** Opens a merge whose calls of `command` the test answers, and its syntax menu. */
async function openMerge(command: string) {
  await page.addInitScript(`window.__backend.takeOver('${command}')`);
  await page.goto(app.origin + '/?merge-motion');
  await syntaxButton().click();
  await asked(command, 1);
}

test('a late answer about the engine chosen before is not taken for the one chosen now', async () => {
  await openMerge('syntax_engine');
  await page.getByRole('radio', { name: /^mergiraf/ }).check();
  await asked('syntax_engine', 2);
  await backend(`answer('syntax_engine', 1, { name: 'mergiraf 1', version: '1' })`);
  await page.locator('.status', { hasText: 'mergiraf 1' }).waitFor();
  await backend(`answer('syntax_engine', 0, { name: 'weave 1', version: '1' })`);
  await settled();
  assert.equal(await status(), 'mergiraf 1');
});

test('the engine chosen before not being found says nothing about the one chosen now', async () => {
  await openMerge('syntax_engine');
  await page.getByRole('radio', { name: /^mergiraf/ }).check();
  await asked('syntax_engine', 2);
  await backend(`fail('syntax_engine', 0, 'weave is broken')`);
  await settled();
  assert.equal(await page.getByText('weave is broken').count(), 0);
  await backend(`answer('syntax_engine', 1, { name: 'mergiraf 1', version: '1' })`);
  await page.locator('.status', { hasText: 'mergiraf 1' }).waitFor();
  // Only the run for the engine in force merges.
  await page.waitForFunction(() => (window as any).__backend.count('merge_structured') > 0);
  assert.deepEqual(await page.evaluate(() => (window as any).__backend.calls.filter((c: any) => c.command === 'merge_structured').map((c: any) => c.args.engine)), ['mergiraf']);
});

test('a syntax-aware merge overtaken by another does not end it or show its error', async () => {
  await openMerge('merge_structured');
  await page.getByRole('radio', { name: /^mergiraf/ }).check();
  await asked('merge_structured', 2);
  await backend(`fail('merge_structured', 0, 'weave failed')`);
  await settled();
  assert.match(await syntaxButton().innerText(), /…/, 'the newer one still runs');
  assert.equal(await page.getByText('weave failed').count(), 0);
  await backend(`fail('merge_structured', 1, 'mergiraf failed')`);
  await page.getByText('Syntax-aware merge: mergiraf failed').waitFor();
  assert.doesNotMatch(await syntaxButton().innerText(), /…/);
  // Run again: the error goes, and stays away once that run is done.
  await page.getByRole('button', { name: 'Run again' }).click();
  await asked('merge_structured', 3);
  await backend(`answer('merge_structured', 2, null)`);
  await page.waitForFunction(() => !document.body.innerText.includes('mergiraf failed') && !/Syntax-aware …/.test(document.body.innerText));
});

test('turning the syntax-aware merge off ends the note that it runs in the merge', async () => {
  await openMerge('merge_structured');
  assert.match(await syntaxButton().innerText(), /…/);
  await page.getByRole('radio', { name: /^Off/ }).check();
  assert.doesNotMatch(await syntaxButton().innerText(), /…/);
  await backend(`fail('merge_structured', 0, 'weave failed')`);
  await page.getByRole('radio', { name: /^mergiraf/ }).check();
  await asked('merge_structured', 2);
  assert.equal(await page.getByText('weave failed').count(), 0);
});

test('a view that cannot be loaded leaves the one on screen chosen', async () => {
  await page.goto(app.origin + '/?arxml');
  await page.getByRole('treeitem').filter({ hasText: 'metadata.arxml' }).first().dblclick();
  const view = page.locator('select').filter({ has: page.locator('option', { hasText: 'ECUC values' }) });
  await view.waitFor();
  await page.locator('.code[data-side="left"]', { hasText: 'different' }).waitFor();
  await backend(`takeOver('open_file_diff')`);
  await view.selectOption('ecucValues');
  await asked('open_file_diff', 1);
  await backend(`fail('open_file_diff', 0, 'no ECUC values here')`);
  await page.getByText('no ECUC values here').waitFor();
  assert.equal(await view.inputValue(), 'arxmlStructure');
  // The file changed on disk: the view on screen is loaded again, not the one that failed.
  await backend(`handBack('open_file_diff')`);
  await backend(`touch('metadata.arxml')`);
  await page.getByText('no ECUC values here').waitFor({ state: 'detached' });
  const views = await page.evaluate(() => (window as any).__backend.calls.filter((c: any) => c.command === 'open_file_diff').map((c: any) => c.args.view));
  assert.deepEqual(views, [null, 'ecucValues', 'arxmlStructure']);
  // And the view can be chosen again.
  await view.selectOption('ecucValues');
  await page.waitForFunction(() => (window as any).__backend.calls.filter((c: any) => c.command === 'open_file_diff').length === 4);
  await settled();
  assert.equal(await view.inputValue(), 'ecucValues');
});
