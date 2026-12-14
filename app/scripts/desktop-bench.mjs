// Run from app/ on Linux with Node 22+, npm ci, Rust, Tauri build dependencies and Xvfb.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync, linkSync, copyFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { build, preview } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const base = 'd002780063b67df8aaad70929cedf4aa7b8b632b';
const dir = mkdtempSync(join(tmpdir(), 'parallax-'));
let paths = ['left','right'].map(name=>join(dir,name));
const probe = readFileSync(new URL('./desktop-probe.js',import.meta.url),'utf8');
const timing = `
window.timings = [];
for (const name of ['openSession','runCompare','openFileDiff','fileRows','searchDiff']) {
  const call = api[name];
  api[name] = async (...args) => {
    const start = performance.now();
    const res = await call(...args);
    if(name==='runCompare') {
      window.timings.push({name,start,end:performance.now(),engine:res.summary.elapsedMs,files:res.summary.files});
      window.lastResult = res;
    }
    return res;
  };
}`;
async function bundle(label) {
  const outDir = join(dir,label);
  const overrides = new Map();
  if (label==='base') {
    for (const file of ['FolderView.svelte','api.ts']) {
      const path = 'src/lib/'+file;
      overrides.set(resolve(path),execFileSync('git',['show',base+':app/'+path],{encoding:'utf8'}));
    }
  }
  await build({configFile:false,plugins:[{
    name:'desktop-timings',enforce:'pre',
    load(id) { return overrides.get(id); },
    transform(code,id) { if(id===resolve('src/lib/api.ts')) return code+timing; },
  },svelte()],build:{target:'es2022',outDir}});
  const html = join(outDir,'index.html');
  writeFileSync(html,readFileSync(html,'utf8').replace('</body>','<script type="module" src="/probe.js"></script></body>'));
  writeFileSync(join(outDir,'probe.js'),probe);
}
async function run(label, round) {
  let finish;
  const done = new Promise(resolve=>{finish=resolve;});
  const server = await preview({configFile:false,build:{outDir:join(dir,label)},preview:{host:'127.0.0.1',port:1420,strictPort:true},
    plugins:[{name:'report',configurePreviewServer(server){
      server.middlewares.use('/metrics', (req,res)=>{
        let body='';
        req.on('data',chunk=>{body+=chunk;});
        req.on('end',()=>{
          res.end('ok');
          console.log('DESKTOP',label,round,body);
          const result=JSON.parse(body);
          if(result.done || result.error) finish(result);
        });
      });
    }}]});
  const app = spawn(join(dir,label+'-app'),paths,{stdio:'inherit',
    env:{...process.env,NO_AT_BRIDGE:'1',GTK_USE_PORTAL:'0',XDG_DATA_HOME:join(dir,label+round+'data'),XDG_CONFIG_HOME:join(dir,label+round+'config'),WEBKIT_DISABLE_DMABUF_RENDERER:'1'}});
  app.on('exit',code=>finish({error:'exit '+code}));
  const timeout=setTimeout(()=>finish({error:'timeout'}),90000);
  try {
    const result=await done;
    if(result.error) throw Error(result.error);
  } finally {
    clearTimeout(timeout);
    app.kill();
    server.httpServer.closeAllConnections();
    await server.close();
  }
}
try {
  const before=join(dir,'before');
  const target=resolve('../target');
  const args=['build','--locked','-p','parallax-compare','--target-dir',target];
  for(const name of ['parallax-compare','parallax-core']) {
    args.push('--config','profile.dev.package.'+name+'.opt-level=2','--config','profile.dev.package.'+name+'.debug=0');
  }
  execFileSync('git',['worktree','add','--detach',before,base],{stdio:'inherit'});
  try {
    for(const label of ['pr','base']){
      const cwd=label==='pr'?resolve('..'):before;
      // Shared target keeps dependency builds warm. Rebuild both local crates per checkout.
      execFileSync('cargo',['clean','--target-dir',target,'-p','parallax-core','-p','parallax-compare'],{cwd,stdio:'inherit'});
      execFileSync('cargo',args,{cwd,stdio:'inherit'});
      copyFileSync(join(target,'debug/parallax-compare'),join(dir,label+'-app'));
    }
  } finally { execFileSync('git',['worktree','remove','--force',before]); }
  await bundle('pr');
  await bundle('base');
  for(const p of paths) mkdirSync(p);
  for(let i=0;i<30000;i++) {
    const file = 'f'+String(i).padStart(6,'0')+'.txt';
    writeFileSync(join(paths[0],file),'before '+i);
    if(i%10===0) writeFileSync(join(paths[1],file),'after '+i);
    else linkSync(join(paths[0],file),join(paths[1],file));
  }
  paths.forEach((p,i)=>writeFileSync(join(p,'zz.txt'),('needle '+(i?'b':'a')+' ').repeat(300)+'\n'+Array.from({length:50000},(_,n)=>'line '+n+' '+(n%20===0?i:0)).join('\n')));
  for(const [i,label] of ['pr','base','base','pr','pr','base'].entries()) await run(label,i);
  paths=['nestedLeft','nestedRight'].map(name=>join(dir,name));
  for(const p of paths) mkdirSync(p);
  for(let n=0;n<80;n++) {
    const dirs=paths.map(p=>join(p,'folder'+n));
    dirs.forEach(p=>mkdirSync(p));
    for(let i=0;i<1000;i++) {
      const file='item'+i+'.txt';
      writeFileSync(join(dirs[0],file),'before '+i);
      if(i%10===0) writeFileSync(join(dirs[1],file),'after '+i);
      else linkSync(join(dirs[0],file),join(dirs[1],file));
    }
  }
  for(const [i,label] of ['base','pr','pr','base','base','pr'].entries()) await run(label,i+6);
} finally { rmSync(dir,{recursive:true,force:true}); }
