import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { dirname, join, basename, resolve } from 'node:path';

const project = new URL('../', import.meta.url);

test('build structure: packaged JS stays external and deferred, standalone is self-contained', async () => {
  const outputs = new Map();
  const context = vm.createContext({
    build: async (options) => ({
      outputFiles: [
        { text: basename(options.entryPoints[0]) === 'app.css' ? 'body{color:black}' : '/* fixture bundle */' },
      ],
    }),
    readFile: async (path) => readFileSync(path, 'utf8'),
    writeFile: async (path, text) => outputs.set(basename(path), text),
    mkdir: async () => {},
    resolve,
    rm: async () => {},
    fileURLToPath,
    dirname,
    join,
    Buffer,
    console: { log() {} },
  });
  const buildSource = readFileSync(new URL('build.mjs', project), 'utf8')
    .replace(/^import\s+[^;]+;\s*$/gm, '')
    .replace('import.meta.url', JSON.stringify(new URL('build.mjs', project).href));
  await vm.runInContext('(async () => {\n' + buildSource + '\n})()', context);
  const packaged = outputs.get('index.html');
  const standalone = outputs.get('Night Light.html');
  assert.deepEqual([...outputs.keys()].sort(), ['Night Light.html', 'app.css', 'app.js', 'index.html']);
  assert.match(packaged, /<script src="app\.js" defer><\/script>/);
  assert.match(packaged, /<link rel="stylesheet" href="app\.css">/);
  assert.ok(standalone.includes('/* fixture bundle */'));
  for (const html of [packaged, standalone]) assert.doesNotMatch(html, /__(?:CSS|JS)__/);
  assert.doesNotMatch(standalone, /<script[^>]+src=/, 'no external script required by standalone');
  assert.match(standalone, /http-equiv="Content-Security-Policy"[^>]+default-src 'none'/, 'standalone build injects a zero-network CSP');
  assert.doesNotMatch(packaged, /http-equiv="Content-Security-Policy"/, 'packaged build relies on Tauri CSP');
  const config = JSON.parse(readFileSync(new URL('src-tauri/tauri.conf.json', project), 'utf8'));
  assert.match(config.app.security.csp, /script-src 'self'/);
  assert.doesNotMatch(config.app.security.csp.split('script-src')[1].split(';')[0], /unsafe-inline/);
});
