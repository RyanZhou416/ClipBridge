import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (name) => readFile(path.join(root, name), 'utf8');

test('fixed dependency metadata and lock version agree', async () => {
  const pkg = JSON.parse(await read('package.json'));
  const lock = JSON.parse(await read('package-lock.json'));
  assert.equal(pkg.version, '1.0.0');
  assert.equal(lock.version, pkg.version);
  assert.equal(lock.packages[''].version, pkg.version);
  assert.equal(pkg.dependencies['monaco-editor'], '0.57.0');
  assert.equal(pkg.dependencies.dompurify, '3.4.18');
  assert.equal(pkg.overrides.dompurify, '3.4.18');
  assert.equal(pkg.devDependencies.esbuild, '0.25.12');
  assert.equal(pkg.scripts.audit, 'npm audit --audit-level=low');
  assert.equal(lock.packages['node_modules/monaco-editor'].version, '0.57.0');
  assert.equal(lock.packages['node_modules/dompurify'].version, '3.4.18');
  assert.equal(lock.packages['node_modules/esbuild'].version, '0.25.12');
});

test('index is a self-contained page with the fixed action menu and strict CSP', async () => {
  const html = await read('index.html');
  for (const action of ['copySelection', 'copyRecords', 'copyMessages', 'inspect', 'deleteSelected']) {
    assert.match(html, new RegExp(`data-action="${action}"`));
  }
  assert.match(html, /default-src 'none'/);
  assert.match(html, /script-src 'self'/);
  assert.match(html, /worker-src 'self'/);
  assert.match(html, /connect-src 'none'/);
  assert.match(html, /base-uri 'none'/);
  assert.match(html, /form-action 'none'/);
  assert.doesNotMatch(html, /<script(?![^>]*\bsrc=)/i);
  assert.doesNotMatch(html, /\b(?:src|href)="https?:/i);
});

test('page source carries no probe, clipboard API, network, or full text egress', async () => {
  const source = (await read('editor.js')) + (await read('protocol.js')) + (await read('projection.js'));
  for (const term of ['diagnostics', 'probeResult', 'probeOffline', 'navigator.clipboard', 'fetch(', 'XMLHttpRequest',
    'WebSocket', 'localStorage', 'sessionStorage', 'AddHostObjectToScript', 'window.open']) {
    assert.equal(source.includes(term), false, term);
  }
  assert.equal(source.includes('getValue()'), false, 'page must not read or send the full document text');
  const html = await read('index.html');
  assert.doesNotMatch(html, /\b(?:probe|diagnostic)\b/i);
});

test('worker entry is local and the virtual host URL is exact', async () => {
  assert.equal((await read('worker.js')).trim(), "import 'monaco-editor/editor/editor.worker.js';");
  const editor = await read('editor.js');
  assert.match(editor, /const HOST_URL = 'https:\/\/clipbridge-log\.invalid\/index\.html'/);
  assert.match(editor, /location\.href !== HOST_URL/);
  assert.doesNotMatch(editor, /navigator\.clipboard|document\.execCommand/);
});
