// Scroll benchmark of the folder and text views, against the stand-in backend:
// a folder of 60,000 files, and a text comparison of 50,000 highlighted lines.
// Run with `npm run bench` after `npm run build`; `npm run bench -- 4` slows the
// CPU down 4 times, closer to a slow machine or webview.
//
// "step": the time one scroll step takes the page: the scroll event, Svelte's
// update of the rows, style and layout. "frames": scrolling by a fixed amount
// every frame, with the time between frames and the main thread's work per frame.
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium, type CDPSession, type Page } from 'playwright';

const dist = fileURLToPath(new URL('../dist/', import.meta.url));
// The large-file fixture wraps the backend. Playwright does not guarantee
// execution order across separate addInitScript calls.
const backend = await readFile(new URL('./backend.js', import.meta.url), 'utf8');
const largeText = await readFile(new URL('./large-text.js', import.meta.url), 'utf8');
if (!existsSync(join(dist, 'index.html'))) throw new Error('build the web view first: npm run build');
const throttle = Number(process.argv[2] ?? 1);
const types: Record<string, string> = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml' };

const server = createServer(async (request, response) => {
  const path = normalize(decodeURIComponent(new URL(request.url ?? '/', 'http://x').pathname));
  try {
    const body = await readFile(join(dist, path === '/' ? 'index.html' : path));
    response.writeHead(200, { 'content-type': types[extname(path)] ?? 'text/html' }).end(body);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
const address = server.address();
const origin = `http://127.0.0.1:${typeof address === 'object' && address ? address.port : 0}`;
// PLAYWRIGHT_CHROMIUM: a browser installed elsewhere than Playwright's own.
const browser = await chromium.launch({ executablePath: process.env.PLAYWRIGHT_CHROMIUM || undefined });

async function open(query: string): Promise<{ page: Page; cdp: CDPSession }> {
  const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
  page.on('pageerror', (error) => console.error(`error in the page: ${error.message}`));
  await page.addInitScript({ content: backend + '\n' + largeText });
  await page.goto(origin + query);
  await page.getByText('Showing').waitFor();
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Performance.enable');
  if (throttle > 1) await cdp.send('Emulation.setCPUThrottlingRate', { rate: throttle });
  return { page, cdp };
}

type Stats = Record<string, number>;

function step(page: Page, viewport: string, px: number, count: number): Promise<Stats> {
  return page.evaluate(async ([viewport, px, count]) => {
    const el = document.querySelector(viewport) as HTMLElement;
    if (!el.clientHeight || el.scrollHeight < el.clientHeight + px * count) throw new Error(`Too few rows in ${viewport}`);
    // The tight loop only yields to microtasks. Load the whole path first so
    // delayed file_rows replies can arrive before we time highlighted rows.
    if (el.matches('[role=grid]')) {
      for (let top = px * count; top > 0; top -= el.clientHeight) {
        el.scrollTop = top;
        el.dispatchEvent(new Event('scroll'));
        const deadline = performance.now() + 5000;
        do {
          if (performance.now() > deadline) throw new Error('Timed out loading highlighted rows');
          await new Promise(requestAnimationFrame);
        } while (el.querySelector('.row.loading'));
      }
    }
    el.scrollTop = 0;
    await new Promise((done) => setTimeout(done, 200));
    const times: number[] = [];
    for (let i = 0; i < count; i++) {
      const start = performance.now();
      el.scrollTop += px;
      el.dispatchEvent(new Event('scroll'));
      // Svelte updates in a microtask; reading a size makes the engine lay out.
      await new Promise((done) => queueMicrotask(() => done(null)));
      await new Promise((done) => queueMicrotask(() => done(null)));
      void document.body.offsetHeight;
      times.push(performance.now() - start);
      if (el.querySelector('.row.loading')) throw new Error('Timed a loading placeholder');
    }
    times.sort((a, b) => a - b);
    return { mean: times.reduce((a, b) => a + b, 0) / count, p95: times[Math.floor(0.95 * count)] };
  }, [viewport, px, count] as const);
}

// Opening a folder rebuilds the flat list. Measure through layout, including
// any full-list indexing that drawing the first few rows triggers.
async function expandFolder(page: Page): Promise<Stats> {
  const big = page.getByRole('treeitem').filter({ hasText: 'big' }).first();
  return big.evaluate(async (row) => {
    const chevron = row.querySelector<HTMLElement>('.chev')!;
    const times: number[] = [];
    for (let i = -3; i < 20; i++) {
      chevron.click();
      await new Promise(requestAnimationFrame);
      const start = performance.now();
      chevron.click();
      await Promise.resolve();
      void document.body.offsetHeight;
      if (i >= 0) times.push(performance.now() - start);
      if (document.querySelectorAll('[role=treeitem]').length < 30) throw new Error('Folder did not expand');
    }
    times.sort((a, b) => a - b);
    const mid = times.length / 2;
    return { p50: (times[mid - 1] + times[mid]) / 2 };
  });
}

async function frames(page: Page, cdp: CDPSession, viewport: string, px: number, count: number): Promise<Stats> {
  await page.evaluate((viewport) => { (document.querySelector(viewport) as HTMLElement).scrollTop = 0; }, viewport);
  await page.waitForTimeout(300);
  const metrics = async () => Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map((m) => [m.name, m.value]));
  const before = await metrics();
  const stamps = await page.evaluate(([viewport, px, count]) => new Promise<number[]>((done) => {
    const el = document.querySelector(viewport) as HTMLElement;
    const stamps: number[] = [];
    const tick = (time: number) => {
      stamps.push(time);
      if (stamps.length > count) return done(stamps);
      el.scrollTop += px;
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }), [viewport, px, count] as const);
  const after = await metrics();
  const perFrame = (name: string) => ((after[name] - before[name]) * 1000) / count;
  const gaps = stamps.slice(1).map((t, i) => t - stamps[i]).sort((a, b) => a - b);
  return {
    'frame p50': gaps[Math.floor(gaps.length / 2)],
    'frame p95': gaps[Math.floor(gaps.length * 0.95)],
    'frames >20ms': gaps.filter((g) => g > 20).length,
    'script/frame': perFrame('ScriptDuration'),
    'main thread/frame': perFrame('TaskDuration'),
  };
}

const results: [string, Stats][] = [];
{
  const { page, cdp } = await open('/?large');
  await page.getByRole('treeitem').filter({ hasText: 'big' }).first().locator('.chev').first().click();
  await page.waitForFunction(() => document.querySelectorAll('[role=treeitem]').length > 30);
  const viewport = '.viewport[role=tree]';
  for (const px of [22, 110]) results.push([`folder step ${px}px`, await step(page, viewport, px, 300)]);
  for (const px of [40, 120]) results.push([`folder ${px}px/frame`, await frames(page, cdp, viewport, px, 240)]);
  await page.locator(viewport).evaluate((el) => { el.scrollTop = 0; });
  results.push(['folder expand', await expandFolder(page)]);
  await page.close();
}
{
  const { page, cdp } = await open('/');
  await page.getByRole('treeitem').filter({ hasText: 'changed.txt' }).first().dblclick();
  await page.locator('.viewport[role=grid] .row:not(.loading)').first().waitFor();
  const viewport = '.viewport[role=grid]';
  for (const px of [19, 95]) results.push([`text step ${px}px`, await step(page, viewport, px, 300)]);
  for (const px of [40, 120, 400]) results.push([`text ${px}px/frame`, await frames(page, cdp, viewport, px, 240)]);
  await page.close();
}
await browser.close();
server.close();

console.log(`CPU slowed down ${throttle}×, times in ms`);
for (const [name, stats] of results) {
  console.log(name.padEnd(22), Object.entries(stats).map(([k, v]) => `${k} ${Number.isInteger(v) ? v : v.toFixed(2)}`).join('  '));
}
