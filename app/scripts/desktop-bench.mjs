// Run from app/ on Linux with Node 22+, npm ci, Rust, Tauri build dependencies and Xvfb.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync, linkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { build, preview } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const base = 'e1da4066b806caeb172cabf51e3ed8007c15f1bb';
const dir = mkdtempSync(join(tmpdir(), 'parallax-'));
const paths = ['left','right'].map(name=>join(dir,name));
const probe = readFileSync(new URL('./desktop-probe.js',import.meta.url),'utf8');
const timing = `
window.timings = [];
for (const name of ['openSession','runCompare','openFileDiff','fileRows','searchDiff']) {
  const call = api[name];
  api[name] = async (...args) => {
    const start = performance.now();
    const res = await call(...args);
    window.timings.push({name,start,end:performance.now(),engine:res?.summary?.elapsedMs});
    return res;
  };
}`;
async function bundle(label) {
  const outDir = join(dir,label);
  const overrides = new Map();
  if (label==='base') {
    for (const file of ['FolderView.svelte','TextView.svelte','selection.ts']) {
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
  const app = spawn(resolve('../target/debug/parallax-compare'),paths,{stdio:'inherit',
    env:{...process.env,XDG_DATA_HOME:join(dir,label+round+'data'),XDG_CONFIG_HOME:join(dir,label+round+'config'),WEBKIT_DISABLE_DMABUF_RENDERER:'1'}});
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
  execFileSync('cargo',['build','--locked','-p','parallax-compare'],{stdio:'inherit'});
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
} finally { rmSync(dir,{recursive:true,force:true}); }
