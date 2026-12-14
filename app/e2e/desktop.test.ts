import { test } from 'node:test';
import { execFileSync } from 'node:child_process';

test('desktop performance comparison', {skip: process.env.GITHUB_HEAD_REF !== 'perf/index-folder-rows-and-sweep-matches' || process.platform !== 'linux'}, () => {
  execFileSync('git',['fetch','--depth=1','origin','d002780063b67df8aaad70929cedf4aa7b8b632b'],{stdio:'inherit'});
  execFileSync('xvfb-run',['-a','-s','-screen 0 1600x1000x24','node','scripts/desktop-bench.mjs'],{stdio:'inherit'});
});
