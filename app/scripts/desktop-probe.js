// Runs in the actual desktop WebView. The driver supplies window.timings.
const now = () => performance.now();
const q = s => document.querySelector(s);
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
async function waitFor(fn, label) {
  const start = now();
  while (!fn()) {
    if (now() - start > 20000) throw Error(label + ' timed out: ' + document.body.innerText.slice(0, 250));
    await pause(10);
  }
  await frame();
  await frame();
}
async function report(data) {
  await fetch('/metrics', { method: 'POST', body: JSON.stringify(data) });
}
async function measure() {
  await waitFor(() => q('[role=treeitem]') && document.body.innerText.includes('compared in'), 'folder');
  const tree = q('[role=tree]');
  const key = name => tree.dispatchEvent(new KeyboardEvent('keydown', {key:name, bubbles:true, cancelable:true}));
  const selected = () => q('[role=treeitem].sel .name')?.textContent.trim();
  const total = now();
  await report({folder: total, timings: window.timings, rows: tree.querySelectorAll('[role=treeitem]').length});
  async function series(name, action, n) {
    const times = [], frames = [];
    for (let i=0; i<n+2; i++) {
      await frame();
      const prev = selected();
      const start = now();
      action(i);
      // Allow Svelte ticks, then flush layout before reading the selected row.
      for (let j=0; j<12; j++) await Promise.resolve();
      tree.getBoundingClientRect();
      const elapsed = now()-start;
      await frame();
      const latency = now()-start;
      if (!selected() || prev === selected()) throw Error(name+' selection did not move: '+prev);
      if (i>=2) { times.push(elapsed); frames.push(latency); }
    }
    await report({name,times,frames});
  }
  tree.focus();
  key('End');
  await waitFor(() => selected()?.includes('zz'), 'End');
  await series('arrows', () => key('ArrowUp'), 30);
  await series('F8', () => key('F8'), 15);
  await series('jumps', i => key(i%2 ? 'End':'Home'), 10);
  const flat = q('button[title^="All files in one list"]');
  for (const name of ['flat','tree']) {
    const start = now();
    flat.click();
    await waitFor(() => flat.classList.contains('on') === (name==='flat'), name);
    await report({name,elapsed:now()-start});
  }
  key('End');
  await waitFor(() => selected()?.includes('zz'), 'text selection');
  window.timings.length=0;
  let start=now();
  key('Enter');
  await waitFor(() => q('.code .text')?.textContent.includes('needle'), 'text');
  await report({text:now()-start,timings:window.timings,spans:document.querySelectorAll('.code .text span').length});
  q('button[title^="Find in both"]').click();
  await waitFor(() => q('.findbar input'), 'findbar');
  const input=q('.findbar input');
  window.timings.length=0;
  input.value='needle';
  start=now();
  input.dispatchEvent(new Event('input',{bubbles:true}));
  await waitFor(() => q('.code .hit'), 'hits');
  await report({search:now()-start,timings:window.timings,hits:document.querySelectorAll('.code .hit').length});
}
measure().then(() => report({done:true})).catch(e => report({error:String(e),stack:e.stack}));
