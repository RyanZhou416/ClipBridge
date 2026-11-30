import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const root = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
const verify = argv.includes('--verify');
const outIndex = argv.indexOf('--outdir');
const outArg = outIndex >= 0 ? argv[outIndex + 1] : undefined;
assert.ok(outIndex < 0 || (outArg && !outArg.startsWith('--')), '--outdir requires a directory');
const target = path.resolve(root, outArg ?? (verify ? '../ClipBridgeShell_CS/Assets/LogDocument' : 'dist'));

const EDITIONS = Object.freeze([
  'editor.js', 'editor.css', 'worker.js', 'index.html', 'page.css', 'LICENSE', 'Notices.txt'
]);
const SCRATCH_PREFIX = 'clipbridge-log-build-';
const MONACO_DIR = path.join(root, 'node_modules/monaco-editor');
const VENDORED_DOMPURIFY = path.join(MONACO_DIR, 'esm/vs/base/browser/dompurify/dompurify.js');
const DOM_SANITIZE = path.join(MONACO_DIR, 'esm/vs/base/browser/domSanitize.js');
const DOMPURIFY_SHIM = path.join(root, 'dompurify-shim.js');

const samePath = (a, b) => path.normalize(a).toLowerCase() === path.normalize(b).toLowerCase();

async function readJson(file) {
  return JSON.parse(await readFile(file, 'utf8'));
}

async function sha256(file) {
  return createHash('sha256').update(await readFile(file)).digest('hex').toUpperCase();
}

function assertOwnedScratch(dir) {
  const resolved = path.resolve(dir);
  const temporary = path.resolve(os.tmpdir());
  const relative = path.relative(temporary, resolved);
  assert.ok(relative && !relative.startsWith('..' + path.sep) && relative !== '..' && !path.isAbsolute(relative),
    'scratch directory must be under the OS temp directory');
  assert.ok(path.basename(resolved).startsWith(SCRATCH_PREFIX), 'scratch directory name must be owned by this build');
}

async function cleanupScratch(dir) {
  assertOwnedScratch(dir);
  // The only recursive delete in this script is the owned mkdtemp scratch.
  await rm(dir, { recursive: true, force: true });
}

async function fixedInputs() {
  const pkg = await readJson(path.join(root, 'package.json'));
  const lock = await readJson(path.join(root, 'package-lock.json'));
  assert.equal(pkg.dependencies?.['monaco-editor'], '0.57.0', 'Monaco must stay at 0.57.0');
  assert.equal(pkg.dependencies?.dompurify, '3.4.18', 'direct DOMPurify must stay at 3.4.18');
  assert.equal(pkg.overrides?.dompurify, '3.4.18', 'DOMPurify override must stay at 3.4.18');
  assert.equal(pkg.devDependencies?.esbuild, '0.25.12', 'esbuild must stay at 0.25.12');
  assert.equal(lock.packages?.['node_modules/monaco-editor']?.version, '0.57.0', 'lock Monaco mismatch');
  assert.equal(lock.packages?.['node_modules/dompurify']?.version, '3.4.18', 'lock DOMPurify mismatch');

  const dompurify = await readJson(path.join(root, 'node_modules/dompurify/package.json'));
  assert.equal(dompurify.version, '3.4.18', 'installed DOMPurify mismatch');
  const spdx = String(dompurify.license ?? '');
  assert.match(spdx, /MPL-2\.0/, 'DOMPurify SPDX must include MPL-2.0');
  assert.match(spdx, /Apache-2\.0/, 'DOMPurify SPDX must include Apache-2.0');
  return pkg;
}

function assertAliasMetafile(result, aliasHits) {
  assert.equal(aliasHits, 1, 'exactly one Monaco vendored DOMPurify import must be replaced');
  const inputs = Object.keys(result.metafile.inputs);
  const resolved = inputs.map((input) => path.isAbsolute(input) ? path.normalize(input) : path.resolve(root, input));
  const vendored = resolved.filter((input) => samePath(input, VENDORED_DOMPURIFY));
  const patched = resolved.filter((input) => /node_modules[\\/]dompurify[\\/]dist[\\/]purify\.es\.mjs$/i.test(input));
  assert.equal(vendored.length, 0, 'vendored Monaco DOMPurify must not be bundled');
  assert.equal(patched.length, 1, 'exactly one patched npm DOMPurify dist must be bundled');

  const editorOutput = Object.entries(result.metafile.outputs)
    .find(([name]) => path.basename(name) === 'editor.js')?.[1];
  assert.ok(editorOutput, 'editor.js metafile output missing');
  const editorInputs = Object.keys(editorOutput.inputs)
    .map((input) => path.isAbsolute(input) ? path.normalize(input) : path.resolve(root, input));
  assert.equal(editorInputs.filter((input) => samePath(input, VENDORED_DOMPURIFY)).length, 0,
    'editor.js must not contain vendored Monaco DOMPurify');
  assert.equal(editorInputs.filter((input) => /node_modules[\\/]dompurify[\\/]dist[\\/]purify\.es\.mjs$/i.test(input)).length, 1,
    'editor.js must contain exactly the patched npm DOMPurify dist');

  const languageServices = inputs.filter((input) =>
    /vs[\\/](language[\\/]|languageFeatures[\\/]|languageServices[\\/]|languages[\\/](features|definitions)[\\/])/.test(input));
  assert.equal(languageServices.length, 0, 'unexpected Monaco language service inputs: ' + languageServices.slice(0, 5).join(', '));
}

async function appendDompurifyNotice(scratch) {
  const monacoNotices = await readFile(path.join(MONACO_DIR, 'ThirdPartyNotices.txt'), 'utf8');
  const apache = await readFile(path.join(root, 'node_modules/dompurify/LICENSE'), 'utf8');
  const notice = [
    '',
    '='.repeat(78),
    'DOMPurify 3.4.18',
    'Copyright (c) Cure53 and other contributors',
    'SPDX-License-Identifier: (MPL-2.0 OR Apache-2.0)',
    'This distribution uses the Apache License 2.0 option.',
    'https://github.com/cure53/DOMPurify',
    '',
    apache.trimEnd(),
    ''
  ].join('\n');
  await writeFile(path.join(scratch, 'Notices.txt'), monacoNotices.trimEnd() + '\n' + notice);
}

async function main() {
  assert.ok(target !== root, 'target must not be the source directory');
  const targetRelativeToRoot = path.relative(target, root);
  assert.ok(targetRelativeToRoot.startsWith('..' + path.sep) || targetRelativeToRoot === '..' || path.isAbsolute(targetRelativeToRoot),
    'target must not contain the source tree');

  await fixedInputs();

  let scratch;
  try {
    scratch = await mkdtemp(path.join(os.tmpdir(), SCRATCH_PREFIX));
    assertOwnedScratch(scratch);

    let aliasHits = 0;
    const exactMonacoDompurifyAlias = {
      name: 'exact-monaco-dompurify',
      setup(buildApi) {
        buildApi.onResolve({ filter: /[\\/]dompurify[\\/]dompurify\.js$/ }, (args) => {
          if (args.path !== './dompurify/dompurify.js') return null;
          const importer = path.resolve(args.importer);
          const resolved = path.resolve(args.resolveDir, args.path);
          if (!samePath(importer, DOM_SANITIZE) || !samePath(resolved, VENDORED_DOMPURIFY)) return null;
          aliasHits++;
          return { path: DOMPURIFY_SHIM };
        });
      }
    };

    const result = await build({
      absWorkingDir: root,
      bundle: true,
      minify: true,
      format: 'esm',
      target: 'chrome120',
      entryPoints: ['editor.js', 'worker.js'],
      outdir: scratch,
      metafile: true,
      loader: { '.ttf': 'file' },
      legalComments: 'eof',
      plugins: [exactMonacoDompurifyAlias]
    });

    assertAliasMetafile(result, aliasHits);

    for (const file of ['index.html', 'page.css']) {
      await copyFile(path.join(root, file), path.join(scratch, file));
    }
    await copyFile(path.join(MONACO_DIR, 'LICENSE'), path.join(scratch, 'LICENSE'));
    await appendDompurifyNotice(scratch);

    const actual = (await readdir(scratch)).sort();
    assert.deepEqual(actual, [...EDITIONS].sort(), 'build scratch must contain exactly the fixed file set');

    const hashes = {};
    for (const file of EDITIONS) hashes[file] = await sha256(path.join(scratch, file));

    if (verify) {
      const targetActual = (await readdir(target)).sort();
      assert.deepEqual(targetActual, [...EDITIONS].sort(), 'verify target must contain exactly the fixed file set');
      let failed = false;
      for (const file of EDITIONS) {
        const published = await sha256(path.join(target, file)).catch(() => '');
        const ok = published === hashes[file];
        console.log(`--verify ${ok ? 'ok  ' : 'FAIL'} ${file}`);
        if (!ok) failed = true;
      }
      if (failed) process.exitCode = 1;
    } else {
      const existing = await readdir(target).catch((error) => {
        if (error.code === 'ENOENT') return null;
        throw error;
      });
      if (existing) {
        const unexpected = existing.filter((file) => !EDITIONS.includes(file));
        assert.equal(unexpected.length, 0,
          'target contains an unexpected file; refusing to modify it: ' + unexpected.join(', '));
      }
      await mkdir(target, { recursive: true });
      for (const file of EDITIONS) await copyFile(path.join(scratch, file), path.join(target, file));
      const targetActual = (await readdir(target)).sort();
      assert.deepEqual(targetActual, [...EDITIONS].sort(),
        'target must contain exactly the fixed file set; it was not recursively deleted');
      for (const file of EDITIONS) console.log(`${hashes[file]}  ${file}`);
    }
    console.log(`# lock sha256 ${await sha256(path.join(root, 'package-lock.json'))}`);
  } finally {
    if (scratch) await cleanupScratch(scratch);
  }
}

main().catch((error) => {
  console.error(error?.stack ?? error);
  process.exitCode = 1;
});
