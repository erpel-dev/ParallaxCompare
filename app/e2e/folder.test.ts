// Smoke tests of the folder and text views in a real browser engine, against the stand-in
// backend in backend.js. They cover what unit tests of helpers cannot: that the
// view asks the backend for the right things and shows what it gets.
// Run with `npm run e2e` after `npm run build`.
import { after, before, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer, type Server } from 'node:http';
import { readFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { extname, join, normalize } from 'node:path';
import { chromium, type Browser, type Page } from 'playwright';

const dist = new URL('../dist/', import.meta.url).pathname;
const types: Record<string, string> = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.wasm': 'application/wasm' };

let server: Server;
let browser: Browser;
let page: Page;
let origin = '';

before(async () => {
  assert.ok(existsSync(join(dist, 'index.html')), 'build the web view first: npm run build');
  server = createServer(async (request, response) => {
    const path = normalize(decodeURIComponent(new URL(request.url ?? '/', 'http://x').pathname));
    try {
      const body = await readFile(join(dist, path === '/' ? 'index.html' : path));
      response.writeHead(200, { 'content-type': types[extname(path)] ?? (path === '/' ? 'text/html' : 'application/octet-stream') }).end(body);
    } catch {
      response.writeHead(404).end();
    }
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  const address = server.address();
  origin = `http://127.0.0.1:${typeof address === 'object' && address ? address.port : 0}`;
  // PLAYWRIGHT_CHROMIUM: a browser installed elsewhere than Playwright's own.
  browser = await chromium.launch({ executablePath: process.env.PLAYWRIGHT_CHROMIUM || undefined });
});

after(async () => {
  await browser?.close();
  server?.close();
});

beforeEach(async () => {
  await page?.close();
  page = await browser.newPage({ viewport: { width: 1400, height: 900 }, locale: 'en-US' });
  page.on('pageerror', (error) => assert.fail(`error in the page: ${error.message}`));
  await page.addInitScript({ path: new URL('./backend.js', import.meta.url).pathname });
  await page.goto(origin);
  await page.getByText('Showing').waitFor();
});

const rows = () => page.getByRole('treeitem');
const row = (name: string) => rows().filter({ hasText: name }).first();
/** The names shown, one per row: the left side's, without the icon and the counts beside it. */
const names = () =>
  rows().evaluateAll((list) =>
    list.map((r) => {
      const name = r.querySelector('.name')!.cloneNode(true) as HTMLElement;
      name.querySelectorAll('span').forEach((s) => s.remove());
      return name.textContent!.trim();
    }),
  );
const count = (command: string) => page.evaluate((c) => (window as any).__backend.count(c), command);
const calls = (command: string) => page.evaluate((c) => (window as any).__backend.calls.filter((x: any) => x.command === c).map((x: any) => x.args), command);
const waitForCount = (command: string, count: number) => page.waitForFunction(
  ([c, n]) => (window as any).__backend.count(c) === n,
  [command, count] as const,
);
/** A button of the filter bar. */
const filter = (label: string) => page.locator('button[aria-pressed]').filter({ hasText: label });
const statusLine = () => page.locator('.status').innerText();

test('PR line drafts survive target switches and edits during submission', async () => {
  const url = 'https://github.com/example/project/pull/42';
  await page.getByTitle('New comparison (Ctrl+T)').click();
  await page.getByRole('textbox', { name: 'Left path' }).fill(url);
  await page.getByRole('button', { name: /Resolve PR/ }).click();
  await page.getByRole('button', { name: /Compare PR/ }).click();
  await row('changed.txt').dblclick();

  const openDraft = async (line: string) => {
    await page.locator('.code[data-side="right"]').getByText(line, { exact: true }).click();
    await page.keyboard.press('c');
    const draft = page.getByRole('textbox', { name: /New comment on right line/ });
    await draft.waitFor();
    return draft;
  };
  const saved = (line: number) => page.evaluate(([url, line]) => localStorage.getItem(`parallax.prText:${url}:new:mixed/changed.txt:right:${line}-${line}`), [url, line] as const);
  const send = async (attempt: number) => {
    await page.getByRole('button', { name: 'Comment now' }).click();
    await waitForCount('pull_request_write', attempt);
  };
  const finish = async () => {
    await page.evaluate(() => (window as any).__backend.finishPrWrite());
    await page.getByRole('textbox', { name: /New comment on right line/ }).waitFor({ state: 'hidden' });
  };

  await (await openDraft('shared')).fill('first line draft');
  await (await openDraft('needle')).fill('second line draft');
  assert.equal(await (await openDraft('shared')).inputValue(), 'first line draft');
  await send(1);
  await finish();
  assert.equal(await saved(1), null);
  assert.equal(await (await openDraft('needle')).inputValue(), 'second line draft');
  await send(2);
  await page.getByRole('textbox', { name: /New comment on right line/ }).fill('edited while posting');
  await finish();
  assert.equal(await saved(2), 'edited while posting');
  assert.equal(await (await openDraft('needle')).inputValue(), 'edited while posting');
  assert.deepEqual((await calls('pull_request_write')).map((call) => call.change.body), ['first line draft', 'second line draft']);
});

test('switching from AUTOSAR structure to ECUC values drops the old row selection', async () => {
  await page.goto(origin + '/?arxml');
  await row('metadata.arxml').dblclick();
  const status = page.locator('.status').filter({ hasText: /of \d+ rows/ });
  await status.getByText('Row 2 of 2', { exact: true }).waitFor();

  await page.getByRole('combobox', { name: 'How the files are shown' }).selectOption('ecucValues');
  await status.getByText('ECUC values', { exact: true }).waitFor();
  assert.match(await status.innerText(), /Showing 1 of 1 rows/);
  assert.doesNotMatch(await status.innerText(), /Row 2 of 1/);
});

test('the ARXML files of a folder comparison are compared as one project', async () => {
  await page.getByRole('button', { name: 'Options' }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'ARXML project' }).count(), 0, 'without ARXML files there is nothing to offer');

  await page.goto(origin + '/?arxml-project');
  await page.getByRole('button', { name: 'ARXML project' }).click();
  const view = page.locator('.page:not([hidden])');
  const elements = view.getByRole('option');
  const listed = () => elements.locator('.name').allInnerTexts();
  await elements.first().waitFor();
  assert.deepEqual(await listed(), ['Speed', 'Diag', 'Wiper', 'Linear']);
  assert.equal((await calls('compare_arxml_project'))[0].options.openArchives, true);
  assert.match(await view.getByRole('alert').innerText(), /broken\.arxml.*unclosed element/s);
  // The first change is shown side by side; a move says where from and where to.
  await waitForCount('open_arxml_element', 1);
  assert.equal((await calls('open_arxml_element'))[0].index, 0);
  assert.match(await elements.nth(1).innerText(), /com\.arxml → diag\.arxml/);
  assert.match(await elements.nth(3).innerText(), /from \/Types/);
  assert.match(await elements.first().innerText(), /LENGTH 3 → 7/);

  // A package that moved is one row, with its elements below it when it is opened.
  const move = view.getByRole('button', { name: '/Units → /Shared/Units' });
  assert.match(await move.innerText(), /2 elements/);
  await move.click();
  assert.deepEqual(await listed(), ['Speed', 'Diag', 'Wiper', 'Linear', 'Kmh', 'Volt']);
  await move.click();
  assert.equal(await elements.count(), 4);

  await page.keyboard.press('F8');
  await waitForCount('open_arxml_element', 2);
  assert.equal(await elements.nth(1).getAttribute('aria-selected'), 'true');
  await view.getByText('another file now').waitFor();
  await view.getByLabel('The element on both sides').locator('.row .code .text').first().waitFor();

  // The filter and the search leave an element of the list selected.
  await view.locator('[data-filter=changed]').click();
  assert.deepEqual(await listed(), ['Speed', 'Wiper']);
  await view.getByLabel('Find elements').fill('signal wiper');
  assert.deepEqual(await listed(), ['Wiper']);
  await view.getByText('1 of 6').waitFor();
  assert.match(await view.locator('[data-filter=moved]').innerText(), /0/);
  assert.equal(await elements.first().getAttribute('aria-selected'), 'true');
  await view.getByLabel('Find elements').press('Escape');
  await view.locator('[data-filter=all]').click();

  // Ignoring a detail compares again and keeps the place.
  await elements.nth(3).click();
  await view.getByRole('button', { name: 'Options' }).click();
  await view.getByLabel('UUIDs, timestamps').check();
  await waitForCount('compare_arxml_project', 2);
  assert.equal((await calls('compare_arxml_project'))[1].options.arxml.uuids, true);
  await page.waitForFunction(() => document.querySelector('.page:not([hidden]) [aria-selected=true] .name')?.textContent === 'Linear');
  await page.keyboard.press('Escape');

  // The result as a file: the name gets an ending when it has none.
  await view.getByRole('button', { name: 'Report…' }).click();
  await waitForCount('save_arxml_report', 1);
  const report = (await calls('save_arxml_report'))[0];
  assert.deepEqual([report.path, report.fresh, report.project, report.options.arxml.uuids], ['/work/result.html', true, 42, true]);
  await page.keyboard.press('?');
  await page.getByRole('dialog', { name: 'Keyboard shortcuts' }).getByText('Previous / next element').waitFor();
  await page.keyboard.press('Escape');

  // The file of an element opens at the element, with the same details ignored; back in
  // the folder comparison, the project is one click away and is not read again.
  await view.getByTitle('Compare types.arxml').last().click();
  await waitForCount('open_file_diff', 1);
  await waitForCount('locate_arxml_element', 1);
  const located = (await calls('locate_arxml_element'))[0];
  assert.deepEqual([located.paths, located.tag], [['/Types/Linear', '/Shared/Linear'], 'COMPU-METHOD']);
  await page.locator('.page:not([hidden]) .status').getByText('Row 2 of 2').waitFor();
  assert.deepEqual([(await calls('open_file_diff'))[0].path, (await calls('open_file_diff'))[0].arxml.uuids], ['types.arxml', true]);
  await page.getByRole('tab').first().getByRole('button').first().click();
  await page.getByRole('button', { name: 'ARXML project' }).click();
  await elements.first().waitFor();
  assert.equal(await count('compare_arxml_project'), 2);
  assert.equal(await page.getByRole('tab').count(), 3);
});

test('all changes separated by large folds load in the ARXML element pane', async () => {
  await page.goto(origin + '/?arxml-project&sparse');
  await page.getByRole('button', { name: 'ARXML project' }).click();
  const pane = page.getByLabel('The element on both sides');
  await pane.getByText('new 999', { exact: true }).waitFor({ timeout: 5000 });
  await page.waitForFunction(() => document.querySelectorAll('.viewport .row.changed .text').length === 8, undefined, { timeout: 5000 });
  assert.deepEqual(await pane.locator('.row.changed .text').allTextContents(), ['value', 'new 999', 'value', 'new 1999', 'value', 'new 2999', 'value', 'new 3999']);
});

test('the ARXML element shown is always one of the list, also after comparing again', async () => {
  await page.goto(origin + '/?arxml-project');
  await page.getByRole('button', { name: 'ARXML project' }).click();
  const view = page.locator('.page:not([hidden])');
  const shown = () => view.locator('[aria-selected=true] .name').allInnerTexts();
  const pane = view.getByLabel('The element on both sides');
  await view.getByRole('option').first().waitFor();
  const find = view.getByLabel('Find elements');
  await find.fill('wiper');
  assert.deepEqual(await shown(), ['Wiper']);
  await find.fill('nothing');
  assert.deepEqual([await shown(), await pane.count()], [[], 0]);
  await find.fill('wiper');
  assert.deepEqual([await shown(), await pane.count()], [['Wiper'], 1]);
  // It is gone from the next result, where the search finds nothing.
  await view.getByRole('button', { name: 'Ignore them' }).click();
  await view.getByText('0 of 5').waitFor();
  assert.deepEqual([await shown(), await pane.count()], [[], 0]);
  await find.fill('');
  assert.deepEqual(await shown(), ['Speed']);
});

test('a file of an ARXML project opens next to the one its element is in now', async () => {
  await page.goto(origin + '/?arxml-project');
  await page.getByRole('button', { name: 'ARXML project' }).click();
  const view = page.locator('.page:not([hidden])');
  const elements = view.getByRole('option');
  await elements.first().waitFor();
  // All that differs in one of the two is its UUID, and one click leaves that out.
  await view.getByText('1 of 2 changed elements differ only in UUIDs').waitFor();
  await elements.nth(1).click();
  await view.getByTitle('Compare com.arxml').click();
  await page.getByRole('tab', { name: 'com.arxml ↔ diag.arxml' }).waitFor();
  assert.deepEqual((await calls('side_source')).filter((c) => c.rel).map((c) => [c.left, c.rel]), [[true, 'com.arxml'], [false, 'diag.arxml']]);
  await waitForCount('locate_arxml_element', 1);

  // Asked for again, it is the same tab, at the element once more.
  await page.getByRole('tab', { name: /^🧬/ }).getByRole('button').first().click();
  await view.getByTitle('Compare diag.arxml').click();
  await waitForCount('locate_arxml_element', 2);
  assert.equal(await page.getByRole('tab').count(), 3);

  await page.getByRole('tab', { name: /^🧬/ }).getByRole('button').first().click();
  await view.getByRole('button', { name: 'Ignore them' }).click();
  await waitForCount('compare_arxml_project', 2);
  assert.equal((await calls('compare_arxml_project'))[1].options.arxml.uuids, true);
  await view.getByText('differ only in UUIDs').waitFor({ state: 'detached' });
});

test('the ARXML project comparison is offered as long as there are ARXML files, and only then', async () => {
  const button = page.getByRole('button', { name: 'ARXML project' });
  const command = page.getByText('Compare all ARXML files as one project');
  const search = async () => {
    await page.keyboard.press('F1');
    await page.getByPlaceholder('Type a command…').fill('compare');
    await page.getByText('Compare again').waitFor();
  };
  await search();
  assert.deepEqual([await button.count(), await command.count()], [0, 0]);

  // The flat list loads the whole tree anew; what it was is still true then.
  await page.goto(origin + '/?arxml-project');
  await button.waitFor();
  await page.getByRole('button', { name: 'Flat' }).click();
  await waitForCount('expand', 1);
  await rows().filter({ hasText: 'a.txt' }).first().waitFor();
  assert.equal(await button.count(), 1);
  await search();
  assert.equal(await command.count(), 1);
});

test('ARXML details ignored in a folder comparison are ignored in the files opened from it', async () => {
  await page.goto(origin + '/?arxml');
  await page.getByRole('button', { name: /^Options/ }).click();
  await page.getByRole('checkbox', { name: /UUIDs/ }).check();
  await waitForCount('run_compare', 2);
  assert.deepEqual((await calls('run_compare'))[1].options.arxml, { uuids: true, adminData: false, comments: false, referenceOrder: false });

  await row('metadata.arxml').dblclick();
  await waitForCount('open_file_diff', 1);
  assert.equal((await calls('open_file_diff'))[0].arxml.uuids, true);
  await page.getByRole('button', { name: /^Options/ }).click();
  await page.getByRole('checkbox', { name: /Order of reference lists/ }).check();
  await waitForCount('open_file_diff', 2);
  assert.deepEqual((await calls('open_file_diff'))[1].arxml, { uuids: true, adminData: false, comments: false, referenceOrder: true });
});

test('firmware images offer to choose the file with symbols', async () => {
  await page.goto(origin + '/?firmware');
  await row('ecu.hex').dblclick();
  await page.getByText('1 symbol changed: K_IdleSpeed (1 byte).').waitFor();
  await page.getByRole('button', { name: /^Symbols/ }).click();
  await page.getByText('Left: Automatic (.elf / .map / .a2l of the same name)').waitFor();
  await page.getByRole('button', { name: 'Right symbols…' }).click();
  await waitForCount('open_file_diff', 2);
  const call = (await calls('open_file_diff'))[1];
  assert.deepEqual([call.view, call.companions], ['firmwareSymbols', [null, '/build/ecu.map']]);
});

test('shows the result, with identical folders closed and counted', async () => {
  const shown = await names();
  // Folders with differences are open; the identical one is a single row.
  for (const name of ['equal', 'mixed', 'quiet', 'changed.txt', 'left-only.txt', 'same.txt', 'odd', 'top.txt']) {
    assert.ok(shown.some((n) => n.startsWith(name)), `${name} in ${JSON.stringify(shown)}`);
  }
  assert.ok(!shown.some((n) => n.startsWith('e00.txt')), 'entries of the identical folder are not loaded');
  // 15 in equal, 5 in mixed, 2 in odd, 1 at the top: also those not loaded.
  assert.match(await statusLine(), /Showing 23 of 23 files/);
  assert.equal(await count('run_compare'), 1);
  assert.equal(await count('expand'), 0);
});

test('loads the entries of an identical folder when it is opened', async () => {
  await row('equal').locator('.chev').first().click();
  await row('e00.txt').waitFor();
  assert.deepEqual((await calls('expand')).map((a) => [a.path, a.deep]), [['equal', false]]);
  // The folder inside it is identical too: a row, loaded when opened.
  assert.equal(await row('i00.txt').count(), 0);
  await row('inner').locator('.chev').first().click();
  await row('i00.txt').waitFor();
  assert.deepEqual((await calls('expand')).map((a) => a.path), ['equal', 'equal/inner']);
  assert.match(await statusLine(), /Showing 23 of 23 files/);
});

test('shows control characters in names as symbols', async () => {
  const shown = await names();
  assert.ok(shown.includes('new␊line.txt') && shown.includes('tab␉here.txt'), JSON.stringify(shown));
});

test('the selection bar counts the selected rows; a filter starts over', async () => {
  const bar = page.getByRole('toolbar', { name: 'Selected entries' });
  await row('changed.txt').click();
  await bar.getByText('1 row selected').waitFor();
  await row('same.txt').click({ modifiers: ['Shift'] });
  await bar.getByText('3 rows selected').waitFor();
  // Another filter shows other rows: no bar, not a count of rows that are gone.
  await filter('Right only').click();
  await bar.waitFor({ state: 'detached' });
  assert.deepEqual(await names(), ['odd', 'tab␉here.txt']);
});

test('deleting a row removes it and the selection with it', async () => {
  await row('left-only.txt').click();
  await page.getByRole('button', { name: 'Delete on the left…' }).click();
  await page.getByRole('button', { name: /^Move to / }).click();
  await row('left-only.txt').waitFor({ state: 'detached' });
  assert.deepEqual((await calls('delete_entries')).map((a) => [a.paths, a.left]), [[['mixed/left-only.txt'], true]]);
  await page.getByRole('toolbar', { name: 'Selected entries' }).waitFor({ state: 'detached' });
  assert.match(await statusLine(), /Showing 22 of 22 files/);
});

test('flat view asks for everything once', async () => {
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByText('e00.txt').first().waitFor();
  const deep = (await calls('expand')).filter((a) => a.deep);
  assert.ok(deep.length >= 1 && deep.length <= 3, JSON.stringify(deep));
  assert.match(await statusLine(), /Showing 23 of 23 files/);
});

async function openMatchedFolder() {
  await page.goto(origin + '/?matched');
  await page.getByText('Showing').waitFor();
}

test('difference navigation follows the active filter and resolved Flat rows', async () => {
  await openMatchedFolder();
  const diffs = page.getByRole('button', { name: /^All differences / });
  const next = page.getByRole('button', { name: /Next difference/ });
  const changed = row('changed-move.txt');
  await diffs.click();
  await next.click();
  await rows().and(page.locator('[aria-selected=true]')).waitFor();
  assert.equal(await diffs.getAttribute('aria-pressed'), 'true');
  await filter('Errors').click();
  assert.equal(await next.isDisabled(), true);

  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByRole('button', { name: 'Different 1', exact: true }).click();
  await next.click();
  assert.equal(await changed.getAttribute('aria-selected'), 'true');
  await diffs.click();
  await next.click();
  assert.equal(await diffs.getAttribute('aria-pressed'), 'true');
  assert.equal(await changed.getAttribute('aria-selected'), 'true');
});

test('opening matched comparisons uses their actual right-hand paths', async () => {
  await openMatchedFolder();
  const same = row('same␊name.txt');
  const changed = row('changed-move.txt');
  const folderTab = page.getByRole('tab', { name: /left.*right/ });
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByRole('button', { name: 'Different 1', exact: true }).waitFor();
  for (const open of [
    () => page.keyboard.press('Enter'),
    () => page.getByRole('button', { name: 'Open comparison (Enter)' }).click(),
    async () => {
      await same.locator('[data-side=right]').click({ button: 'right' });
      await page.getByRole('menuitem', { name: /^Open comparison/ }).click();
    },
  ]) {
    await same.click();
    const before = await count('open_session');
    await open();
    await page.locator('.code:visible').first().waitFor();
    assert.equal(await count('open_session'), before + 1);
    const request = (await calls('open_session')).at(-1);
    assert.equal(request.right.path, '/work/right/after/same\nname.txt');
    await folderTab.click();
  }
  await changed.click();
  await same.click({ modifiers: ['Control'] });
  await page.getByRole('button', { name: /Compare these/ }).click();
  await page.locator('.code:visible').first().waitFor();
  const request = (await calls('open_session')).at(-1);
  assert.equal(request.left.path, '/work/left/before/changed-move.txt');
  assert.equal(request.right.path, '/work/right/after/same\nname.txt');
});

test('a watcher change invalidates a matched filename containing a line break', async () => {
  await openMatchedFolder();
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByRole('button', { name: 'Same 1', exact: true }).waitFor();
  await page.evaluate(() => (window as any).__backend.editMovedFile('same\nname.txt'));
  await page.getByRole('button', { name: 'Different 2', exact: true }).waitFor({ timeout: 5000 });
  assert.deepEqual((await calls('compare_pairs')).at(-1).pairs, [['before/same\nname.txt', 'after/same\nname.txt']]);
});

test('watcher changes keep unaffected results from an in-flight matched batch', async () => {
  await openMatchedFolder();
  await page.evaluate(() => (window as any).__backend.holdNextPairs());
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await waitForCount('compare_pairs', 1);
  await page.evaluate(() => {
    const backend = (window as any).__backend;
    backend.touch('aaa/line-endings.txt');
    backend.editMovedFile('same\nname.txt');
  });
  await waitForCount('refresh_paths', 2);
  await page.evaluate(() => (window as any).__backend.finishPairs());
  await page.getByRole('button', { name: 'Different 2', exact: true }).waitFor();
  assert.deepEqual((await calls('compare_pairs')).map((call) => call.pairs.length), [2, 1]);
  assert.deepEqual((await calls('compare_pairs')).at(-1).pairs, [['before/same\nname.txt', 'after/same\nname.txt']]);
});

test('a failed matched comparison waits for a relevant change or manual refresh', async () => {
  await openMatchedFolder();
  await page.evaluate(() => (window as any).__backend.failNextPairs());
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByText('Matched files could not be compared', { exact: false }).waitFor();
  // The failed rows show as errors, not as still being compared.
  await page.getByRole('button', { name: 'Errors 2', exact: true }).waitFor();
  assert.equal(await page.getByText('Matched files are still being compared').count(), 0);
  assert.equal(await page.locator('.row .mid', { hasText: '…' }).count(), 0);
  await page.evaluate(() => (window as any).__backend.touch('aaa/line-endings.txt'));
  await waitForCount('refresh_paths', 1);
  assert.equal(await count('compare_pairs'), 1);
  await page.getByRole('button', { name: /Refresh/ }).click();
  await page.getByRole('button', { name: 'Same 1', exact: true }).waitFor();
  assert.equal(await count('compare_pairs'), 2);
});

test('refresh preserves open folders and selection, including after a cancelled refresh', async () => {
  await page.setViewportSize({ width: 1400, height: 420 });
  await row('mixed').locator('.chev').first().click();
  await row('equal').locator('.chev').first().click();
  await row('inner').locator('.chev').first().click();
  const selected = row('i02.txt');
  await selected.click();
  const tree = page.getByRole('tree');
  const scrollTop = await tree.evaluate((node) => (node.scrollTop = 80, node.scrollTop));
  assert.ok(scrollTop > 0);
  const refresh = page.getByRole('button', { name: /Refresh/ });

  await page.evaluate(() => (window as any).__backend.holdRefresh());
  await refresh.click();
  await page.evaluate(() => (window as any).__backend.changeFile('top.txt'));
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByText('Showing the results from before the refresh.').waitFor();
  assert.match(await statusLine(), /refresh cancelled · previous results/);
  assert.equal(await selected.getAttribute('aria-selected'), 'true');
  await page.getByRole('button', { name: 'Different 2', exact: true }).waitFor();
  assert.ok((await calls('refresh_paths')).some((call) => call.paths.includes('top.txt')));

  await page.getByRole('button', { name: 'Compare again', exact: true }).click();
  await page.locator('.status').getByText('compared in', { exact: false }).waitFor();
  await selected.waitFor();
  assert.equal(await selected.getAttribute('aria-selected'), 'true');
  assert.equal(await row('mixed').getAttribute('aria-expanded'), 'false');
  assert.equal(await tree.evaluate((node) => node.scrollTop), scrollTop);
  assert.equal((await calls('run_compare')).at(-1).invalidate, true);
});

test('refresh keeps an expansion requested while a lazy folder is loading', async () => {
  await page.evaluate(() => (window as any).__backend.holdNextExpand('equal'));
  await row('equal').locator('.chev').first().click();
  await waitForCount('expand', 1);
  await page.locator('.status').getByText('Loading equal…').waitFor();
  await page.getByRole('button', { name: /Refresh/ }).click();
  await page.getByText('Restoring the comparison view…').waitFor();
  assert.equal(await page.getByRole('button', { name: 'Cancel', exact: true }).count(), 0);
  await page.evaluate(() => (window as any).__backend.finishExpand());
  await page.locator('.status').getByText('compared in', { exact: false }).waitFor();
  await row('e00.txt').waitFor();
  assert.equal(await row('equal').getAttribute('aria-expanded'), 'true');
});

test('Flat refresh restores scroll after the matched rows settle', async () => {
  await page.goto(origin + '/?many-pairs');
  await page.getByText('Showing').waitFor();
  await page.getByRole('button', { name: 'Flat', exact: true }).click();
  await page.getByRole('button', { name: 'Different 24', exact: true }).click();
  await page.setViewportSize({ width: 1400, height: 420 });
  const tree = page.getByRole('tree');
  const scrollTop = await tree.evaluate((node) => {
    node.scrollTop = 120;
    return node.scrollTop;
  });
  assert.ok(scrollTop > 0);
  const refresh = page.getByRole('button', { name: /Refresh/ });
  const comparing = page.getByText('Matched files are still being compared');
  await page.evaluate(() => (window as any).__backend.holdNextPairs());
  await refresh.click();
  await waitForCount('compare_pairs', 2);
  // While the matched files are compared, the view is usable and can be refreshed again.
  await comparing.waitFor();
  await page.locator('.status').getByText('compared in', { exact: false }).waitFor();
  assert.equal(await refresh.isEnabled(), true);
  await page.evaluate(() => (window as any).__backend.finishPairs());
  await comparing.waitFor({ state: 'detached' });
  assert.equal(await tree.evaluate((node) => node.scrollTop), scrollTop);

  // Scrolling while the matched files are compared is not undone when they settle.
  await page.evaluate(() => (window as any).__backend.holdNextPairs());
  await refresh.click();
  await waitForCount('compare_pairs', 3);
  await comparing.waitFor();
  const scrolledByUser = await tree.evaluate((node) => (node.scrollTop = 40, node.scrollTop));
  assert.notEqual(scrolledByUser, scrollTop);
  await page.evaluate(() => (window as any).__backend.finishPairs());
  await comparing.waitFor({ state: 'detached' });
  assert.equal(await tree.evaluate((node) => node.scrollTop), scrolledByUser);
});

test('tree navigation uses display order from a row without a difference', async () => {
  await page.goto(origin + '/?tree-order');
  await page.getByText('Showing').waitFor();
  await row('a-same.txt').click();
  await page.keyboard.press('F7');
  assert.equal(await row('inside.txt').getAttribute('aria-selected'), 'true');
  await row('a-same.txt').click();
  await page.keyboard.press('F8');
  assert.equal(await row('b-later.txt').getAttribute('aria-selected'), 'true');
});

test('scrolling reuses highlighted tokens in overlapping text rows', async () => {
  await page.evaluate(await readFile(new URL('./large-text.js', import.meta.url), 'utf8'));
  await row('changed.txt').dblclick();
  const grid = page.getByRole('grid');
  const line = grid.getByRole('row').filter({ has: page.locator('.ln[data-side=left]', { hasText: /^31$/ }) });
  const token = line.locator('.text span[style]').first();
  const original = await token.elementHandle();
  const top = await original.evaluate((el) => el.getBoundingClientRect().top);
  await grid.evaluate((el) => { el.scrollTop = 700; });
  // The new window has dropped the first line but still contains line 31.
  await grid.locator('.ln[data-side=left]', { hasText: /^1$/ }).waitFor({ state: 'detached' });
  assert.ok(await token.evaluate((el, before) => el === before, original));
  assert.equal(await original.evaluate((el) => el.getBoundingClientRect().top), top - 700);
});

test('highlighted lines preserve literal text and change marks across searches', async () => {
  await page.goto(origin + '/?highlight&motion');
  await row('changed.txt').dblclick();
  const cell = page.locator('.row.changed .code[data-side=right] .text');
  const marked = cell.locator('.mk');
  const color = () => marked.first().evaluate((el) => getComputedStyle(el).color);
  assert.equal(await cell.textContent(), 'needle <b>&</b>');
  assert.equal(await cell.locator('b').count(), 0);
  assert.equal(await color(), 'rgb(18, 52, 86)');
  await page.keyboard.press('Control+f');
  await page.getByPlaceholder('Find in both files').fill('needle');
  await cell.locator('.hit.now').first().waitFor();
  assert.equal((await cell.locator('.hit.now').allTextContents()).join(''), 'needle');
  assert.equal((await marked.allTextContents()).join(''), 'edl');
  assert.notEqual(await color(), 'rgb(18, 52, 86)');
  await page.keyboard.press('Escape');
  assert.equal(await cell.locator('.hit').count(), 0);
  assert.equal(await color(), 'rgb(18, 52, 86)');
  await marked.first().click();
  assert.equal(await page.locator('.code.editing input').inputValue(), 'needle <b>&</b>');
});

test('a superseded find-side search leaves the row filter and selection in place', async () => {
  await row('changed.txt').dblclick();
  await page.getByText('needle', { exact: true }).first().waitFor();
  await page.keyboard.press('Control+f');
  await page.getByPlaceholder('Find in both files').fill('needle');
  const matchCount = page.getByText('1 of 1', { exact: true });
  await matchCount.waitFor();

  const same = page.getByRole('group', { name: 'Filter comparison by status' }).getByRole('button', { name: /^Same\b/ });
  const selected = page.locator('.row.cur .code[data-side=right]');
  await same.click();
  assert.equal(await selected.innerText(), 'shared');

  const sides = page.getByRole('group', { name: 'Side to search' });
  const right = sides.getByRole('button', { name: 'Right', exact: true });
  const left = sides.getByRole('button', { name: 'Left', exact: true });
  const finishSearch = (side: 'left' | 'right') => page.evaluate((s) => (window as any).__backend.finishSearch(s), side);

  await right.click();
  await left.click();
  await finishSearch('right');
  await finishSearch('left');
  await page.getByText('No matches', { exact: true }).waitFor();
  assert.equal(await same.getAttribute('aria-pressed'), 'true');
  assert.equal(await selected.innerText(), 'shared');

  await right.click();
  await finishSearch('right');
  await matchCount.waitFor();
  assert.equal(await same.getAttribute('aria-pressed'), 'false');
  assert.equal(await selected.innerText(), 'needle');
});

test('a filter change on a large tree says so before the rows are rebuilt', async () => {
  await page.goto(origin + '/?large');
  await page.locator('.status').filter({ hasText: 'Showing' }).waitFor();
  await page.evaluate(() => {
    const seen: string[] = ((window as any).__seen = []);
    new MutationObserver(() => seen.push(document.querySelector('.status')?.textContent ?? '')).observe(document.body, {
      subtree: true,
      childList: true,
      characterData: true,
    });
  });
  await filter('Left only').click();
  await page.waitForFunction(() => {
    const text = document.querySelector('.status')?.textContent ?? '';
    return text.includes('Showing') && !text.includes('Filtering');
  });
  const seen: string[] = await page.evaluate(() => (window as any).__seen);
  assert.ok(seen.some((s) => s.includes('Filtering…')), 'the status said it was filtering');
  assert.match(await statusLine(), /Showing 30,000 of 60,000 files/);
});

test('two filter changes in a row on a large tree end at the second', async () => {
  await page.goto(origin + '/?large');
  await page.locator('.status').filter({ hasText: 'Showing' }).waitFor();
  // Both in one task: the second comes while the first waits for its label to show.
  await page.evaluate(() => {
    const button = (label: string) =>
      [...document.querySelectorAll<HTMLButtonElement>('button[aria-pressed]')].find((b) => b.textContent?.includes(label))!;
    button('Left only').click();
    button('All differences').click();
  });
  await page.waitForFunction(() => {
    const text = document.querySelector('.status')?.textContent ?? '';
    return text.includes('Showing') && !text.includes('Filtering');
  });
  assert.match(await statusLine(), /Showing 60,000 of 60,000 files/);
  assert.equal(await filter('All differences').getAttribute('aria-pressed'), 'true');
});

test('jump, copy and undo mark the right rows without moving the source', async () => {
  await page.goto(origin + '/?motion');
  await row('changed.txt').dblclick();
  await page.getByText('needle', { exact: true }).first().waitFor();
  await page.getByRole('grid').focus();
  await page.keyboard.press('F8');
  await page.locator('.overview [data-cue="jump"]').waitFor({ timeout: 2000 });
  assert.equal(await page.locator('.code[data-cue="jump"]').count(), 2);
  const source = page.locator('.code[data-side="left"]').filter({ hasText: 'different' });
  // Finish just the animation, leaving the marker on this reused cell.
  await page.locator('.code[data-side="right"][data-cue="jump"]').evaluate(el => el.getAnimations()[0].finish());
  const originY = await source.evaluate(el => el.getBoundingClientRect().top);
  await page.keyboard.press('Alt+ArrowRight');
  const received = page.locator('.code[data-side="right"][data-cue="received"]');
  await received.waitFor({ timeout: 2000 });
  assert.equal(await received.innerText(), 'different');
  assert.equal(await source.evaluate(el => el.getBoundingClientRect().top), originY);
  const freshFlash = () => received.evaluate(el => {
    const animation = el.getAnimations()[0];
    return animation?.playState === 'running' && Number(animation.currentTime) < 200;
  });
  assert.ok(await freshFlash(), 'copy starts a fresh flash after a finished jump');
  assert.equal(await page.getByText('Contents match · Unsaved edits').count(), 1);
  assert.equal(await page.locator('[data-transfer="right"]').count(), 1);
  assert.equal(await page.locator('.code[data-side="left"][data-cue]').count(), 0);
  await page.keyboard.press('Control+z');
  const restored = page.locator('.code[data-side="right"][data-cue="undo"]');
  await restored.waitFor({ timeout: 2000 });
  assert.equal(await restored.innerText(), 'needle');
  await restored.evaluate(el => el.getAnimations()[0].finish());
  await page.keyboard.press('Control+y');
  await received.waitFor({ timeout: 2000 });
  assert.ok(await freshFlash(), 'redo restarts the flash on the same row');
  await page.keyboard.press('Control+z');
  await restored.waitFor({ timeout: 2000 });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.keyboard.press('Control+y');
  await received.waitFor({ timeout: 2000 });
  assert.equal(await received.evaluate(el => getComputedStyle(el).animationName), 'none');
  await received.waitFor({ state: 'detached', timeout: 2500 });
  await page.keyboard.press('Control+z');
  await page.getByRole('button', { name: 'Copy this difference to the left' }).click();
  const left = page.locator('.code[data-side="left"][data-cue="received"]');
  await left.waitFor({ timeout: 2000 });
  assert.equal(await left.innerText(), 'needle');
  assert.equal(await page.locator('[data-transfer="left"]').count(), 1);
});

test('folder feedback requires a successful copy and matching refreshed node', async () => {
  for (const fail of [true, false]) {
    await page.goto(origin + (fail ? '/?copy-error' : '/'));
    await row('left-only.txt').click();
    await page.getByRole('button', { name: 'Copy left → right' }).click();
    await waitForCount('copy_entries', 1);
    const verified = row('left-only.txt').locator('[data-side="right"][data-cue="verified"]');
    if (fail) {
      await page.getByText('Permission denied', { exact: false }).first().waitFor({ timeout: 2000 });
      assert.equal(await verified.count(), 0);
    } else await verified.waitFor({ timeout: 2000 });
  }
});

test('a merge choice highlights only its input and result, including undo choice', async () => {
  await page.goto(origin + '/?merge-motion');
  await page.getByRole('button', { name: /Take remote/ }).first().click();
  const input = page.locator('.cell[data-cue="choice"]');
  const output = page.locator('.rrow[data-cue="received"]:not(.header)');
  await output.waitFor({ timeout: 2000 });
  assert.equal(await input.count(), 1);
  assert.match(await input.innerText(), /remote text/);
  assert.match(await output.innerText(), /remote text/);
  await page.getByRole('button', { name: 'Undo choice' }).click();
  await page.locator('.rrow.header[data-cue="undo"]').waitFor({ timeout: 2000 });
  assert.equal(await input.count(), 0);
});

test('reduced motion keeps the merge markers visible over the current row and origin tints', async () => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto(origin + '/?merge-motion');
  await page.getByRole('button', { name: /Take remote/ }).first().click();
  await page.locator('.rrow[data-cue="received"]:not(.header)').waitFor({ timeout: 2000 });
  const markers = await page.locator('.merge [data-cue]').evaluateAll(els => els.map(el => {
    const style = getComputedStyle(el);
    const probe = document.createElement('span');
    probe.style.color = style.getPropertyValue('--cue');
    el.append(probe);
    const expected = getComputedStyle(probe).color;
    probe.remove();
    return style.boxShadow.includes(expected + ' 3px 0px') && el.getAnimations().length === 0;
  }));
  assert.deepEqual(markers, [true, true, true]);
});

test('a distant conflict advances after the choice is visible and undo choice cancels the advance', async () => {
  await page.goto(origin + '/?merge-motion&distant');
  const take = page.getByRole('button', { name: /Take remote/ }).first();
  const result = page.locator('.rrow[data-cue="received"]:not(.header)');
  await take.click();
  await result.waitFor({ timeout: 1500 });
  await page.getByRole('button', { name: 'Undo choice' }).click();
  await page.locator('.rrow.header[data-cue="undo"]').waitFor({ timeout: 1500 });
  await page.waitForTimeout(600);
  assert.equal(await page.getByText('Conflict 1 of 2').count(), 1);
  await take.click();
  await result.waitFor({ timeout: 1500 });
  assert.ok(await result.isVisible());
  assert.equal(await page.locator('.cell[data-cue="choice"]').count(), 1);
  await page.getByText('Conflict 2 of 2').waitFor({ timeout: 2000 });
  assert.equal(await result.count(), 0);
});

test('late progress and checking events cannot affect a subsequent folder copy', async () => {
  await page.goto(origin + '/?hold-copy');
  await row('left-only.txt').click();
  const copy = page.getByRole('button', { name: 'Copy left → right' });
  await copy.click();
  await waitForCount('copy_entries', 1);
  const [first] = await calls('copy_entries');
  await page.evaluate(() => (window as any).__backend.finishCopy());
  await copy.click();
  await waitForCount('copy_entries', 2);
  const [, second] = await calls('copy_entries');
  assert.notDeepEqual(first.operation, second.operation);
  await page.evaluate(([old, current]) => {
    const backend = (window as any).__backend;
    backend.emit('op-progress', { ...current, done: 2, total: 10 });
    backend.emit('op-progress', { ...old, done: 9, total: 10 });
    backend.emit('op-checking', old);
  }, [first.operation, second.operation]);
  await page.getByText(/Copying .*2 \/ 10/).waitFor({ timeout: 1500 });
  assert.ok(await page.getByRole('button', { name: 'Cancel', exact: true }).isVisible());
  await page.evaluate(operation => (window as any).__backend.emit('op-checking', operation), second.operation);
  await page.getByText('Checking updated files…').waitFor({ timeout: 1500 });
  await page.evaluate(() => (window as any).__backend.finishCopy());
});
