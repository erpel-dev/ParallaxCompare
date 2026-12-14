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
  let first,initial;
  function check(){
    if(q('[role=treeitem]')) {
      first=now();
      initial=!!q('.progress');
    } else requestAnimationFrame(check);
  }
  check();
  const ready=()=>q('[role=treeitem]') && document.body.innerText.includes('compared in');
  await waitFor(ready,'folder');
  function reportTree(kind){
    const time=now();
    const t=window.timings.at(-1);
    const {root,summary}=window.lastResult;
    const files=root.children.reduce((sum,n)=>sum+(n.children?.length || 1),0);
    if(files!==t.files || ![30001,80000].includes(files)) throw Error('Wrong file count '+files);
    return report({kind,...t,first:kind==="open"?first-t.start:null,initial:kind==="open"?initial:null,total:time-t.start,after:time-t.end,files,diff:summary.different,same:summary.same});
  }
  await reportTree('open');
  q('button[title^="Compare again (F5)"]').click();
  await waitFor(()=>window.timings.length===2 && ready(),'refresh');
  await reportTree('refresh');
}
measure().then(() => report({done:true})).catch(e => report({error:String(e),stack:e.stack}));