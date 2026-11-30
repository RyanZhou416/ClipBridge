import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const assets = path.resolve(root, '../ClipBridgeShell_CS/Assets/LogDocument');
const readAsset = (name) => readFile(path.join(assets, name), 'utf8');

test('shipped bundle carries DOMPurify 3.4.18, not the Monaco-vendored 3.4.15', async () => {
  const editor = await readAsset('editor.js');
  assert.match(editor, /DOMPurify 3\.4\.18/);
  assert.equal(editor.includes('DOMPurify 3.4.15'), false);
  assert.equal(editor.includes('3.4.15'), false);
});

test('third-party notices include the chosen Apache-2.0 DOMPurify text', async () => {
  const notices = await readAsset('Notices.txt');
  assert.match(notices, /DOMPurify 3\.4\.18/);
  assert.match(notices, /SPDX-License-Identifier: \(MPL-2\.0 OR Apache-2\.0\)/);
  assert.match(notices, /This distribution uses the Apache License 2\.0 option/);
  assert.match(notices, /Apache License/);
  assert.match(notices, /Cure53/);
});

test('the exact Monaco import replacement is guarded, not a broad package alias', async () => {
  const build = await readFile(path.join(root, 'build.mjs'), 'utf8');
  assert.match(build, /exact-monaco-dompurify/);
  assert.match(build, /VENDORED_DOMPURIFY/);
  assert.match(build, /DOM_SANITIZE/);
  assert.match(build, /aliasHits, 1/);
  assert.match(build, /vendored\.length, 0/);
  assert.match(build, /patched\.length, 1/);
  assert.doesNotMatch(build, /rm\(target/);
});
