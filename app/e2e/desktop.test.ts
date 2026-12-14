import { test } from 'node:test';
import { execFileSync } from 'node:child_process';

test('desktop performance comparison', {skip: process.env.GITHUB_HEAD_REF !== 'perf/index-folder-rows-and-sweep-matches' || process.platform !== 'linux'}, () => {
  execFileSync('git',['fetch','--depth=1','origin','e1da4066b806caeb172cabf51e3ed8007c15f1bb'],{stdio:'inherit'});
  execFileSync('xvfb-run',['-a','-s','-screen 0 1600x1000x24','node','scripts/desktop-bench.mjs'],{stdio:'inherit'});
});
