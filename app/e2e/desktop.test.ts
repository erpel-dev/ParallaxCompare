import { test } from 'node:test';
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, unlinkSync } from 'node:fs';

test('isolate desktop comparison costs', {skip: process.env.GITHUB_HEAD_REF !== 'perf/index-folder-rows-and-sweep-matches' || process.platform !== 'linux'}, () => {
  const commands='src-tauri/src/commands.rs';
  const src=readFileSync(commands,'utf8');
  const driver=readFileSync('scripts/desktop-bench.mjs','utf8');
  const probe=readFileSync('scripts/desktop-probe.js','utf8');
  const instrumented=src
    .replace('Arc::new(Control::with_partial())','Arc::new(if std::env::var("BENCH_MODE").as_deref()==Ok("full"){ Control::with_partial() } else { Control::default() })')
    .replace('let view = ViewResult { root: tree::view', 'let start = std::time::Instant::now(); let mut view = ViewResult { root: tree::view')
    .replace('*session.tree.lock() = Some(result.root);', `
        eprintln!("PROFILE prepare_us={}",start.elapsed().as_micros());
        if std::env::var("BENCH_MODE").as_deref()==Ok("small"){ view.root.children.truncate(300); }
        *session.tree.lock() = Some(result.root);`)
    .replace('#[derive(Serialize)]\npub struct ViewResult {',`impl Serialize for ViewResult {
      fn serialize<S: serde::Serializer>(&self, serializer:S)->Result<S::Ok,S::Error> {
        #[derive(Serialize)]
        struct Output<'a> { root: &'a ViewNode, summary: &'a Summary }
        let start=std::time::Instant::now();
        let data=Output{root:&self.root,summary:&self.summary}.serialize(serializer);
        eprintln!("PROFILE serialize_us={}",start.elapsed().as_micros());
        data
      }
    }
    pub struct ViewResult {`);
  const bench = driver.replace("await bundle('base');","")
    .replace(/  for\(const \[i,label\].*await run\(label,i\);/, `
    let i=0;
    for(const mode of ['full','quiet','small','small','quiet','full','quiet','full','small','full','small','quiet']){
      console.log('PROFILE mode='+mode);
      process.env.BENCH_MODE=mode;
      await run('pr',i++);
    }`)
    .replace("'--locked',","'--locked',...(process.env.OPT==='yes'?['--config','profile.dev.package.parallax-compare.opt-level=2','--config','profile.dev.package.parallax-core.opt-level=2','--config','profile.dev.package.parallax-compare.debug=0','--config','profile.dev.package.parallax-core.debug=0']:[]),")
    .replace("const res = await call(...args);","const res = await call(...args); if(name==='runCompare') window.payload=res;")
    .replace("'./desktop-probe.js'","'./profile-probe.js'");
  try {
    writeFileSync(commands,instrumented);
    writeFileSync('scripts/profile.mjs',bench);
    writeFileSync('scripts/profile-probe.js',probe.replace('  async function series', '  await report({bytes:JSON.stringify(window.payload).length}); return; async function series'));
    for (const optimized of [false,true]) {
      console.log('PROFILE optimized='+optimized);
      execFileSync('xvfb-run',['-a','-s','-screen 0 1600x1000x24','node','scripts/profile.mjs'],{stdio:'inherit',env:{...process.env,...(optimized?{OPT:'yes'}:{})}});
    }
  } finally {
    writeFileSync(commands,src);
    unlinkSync('scripts/profile.mjs');
    unlinkSync('scripts/profile-probe.js');
  }
});
