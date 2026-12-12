#!/usr/bin/env node
/**
 * Offline deterministic bundler for the editxr --web static client (F-060, D5).
 * Produces exactly three static assets under web-client/dist/:
 *   - index.html (served at /)
 *   - app.js     (served at /app.js)
 *   - app.css    (served at /app.css)
 *
 * Usage:
 *   node scripts/build.mjs          # write dist/{index.html,app.js,app.css}
 *   node scripts/build.mjs --check  # verify dist/* matches a fresh build byte-for-byte
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const REPO_ROOT = path.resolve(ROOT, '..');
const SRC = path.join(ROOT, 'src');
const DIST = path.join(ROOT, 'dist');
const RUST_ASSETS = path.join(REPO_ROOT, 'crates', 'editxr-web', 'assets');
const checkOnly = process.argv.includes('--check');

function normalizeText(raw) {
  const lf = raw.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const trimmedLines = lf.split('\n').map((line) => line.replace(/[ \t]+$/g, ''));
  while (trimmedLines.length > 0 && trimmedLines[trimmedLines.length - 1] === '') {
    trimmedLines.pop();
  }
  return trimmedLines.join('\n') + '\n';
}

function assertCleanBytes(name, content) {
  for (let i = 0; i < content.length; i += 1) {
    const code = content.charCodeAt(i);
    if ((code < 0x20 && code !== 0x09 && code !== 0x0a && code !== 0x0d) || code === 0x7f) {
      throw new Error(`${name}: stray control character 0x${code.toString(16)} at offset ${i}`);
    }
  }
}

async function buildAssets() {
  const jsResult = await esbuild.build({
    entryPoints: [path.join(SRC, 'app.js')],
    bundle: true,
    minify: true,
    charset: 'ascii',
    format: 'iife',
    platform: 'browser',
    target: ['es2022'],
    legalComments: 'none',
    write: false,
  });

  const cssResult = await esbuild.build({
    entryPoints: [path.join(SRC, 'app.css')],
    bundle: true,
    minify: true,
    charset: 'ascii',
    target: ['es2022'],
    legalComments: 'none',
    write: false,
  });

  const htmlRaw = fs.readFileSync(path.join(SRC, 'index.html'), 'utf8');
  const outputs = new Map([
    ['index.html', normalizeText(htmlRaw)],
    ['app.js', normalizeText(jsResult.outputFiles[0].text)],
    ['app.css', normalizeText(cssResult.outputFiles[0].text)],
  ]);

  for (const [name, content] of outputs) {
    assertCleanBytes(name, content);
  }
  return outputs;
}

const outputs = await buildAssets();
const syncRustAssets = fs.existsSync(path.join(REPO_ROOT, 'crates', 'editxr-web', 'Cargo.toml'));
const targetDirs = syncRustAssets ? [DIST, RUST_ASSETS] : [DIST];

if (checkOnly) {
  let mismatches = 0;
  for (const dir of targetDirs) {
    const label = path.relative(REPO_ROOT, dir) || dir;
    for (const [name, expected] of outputs) {
      const target = path.join(dir, name);
      if (!fs.existsSync(target)) {
        console.error(`MISSING: ${label}/${name}`);
        mismatches += 1;
        continue;
      }
      const actual = fs.readFileSync(target, 'utf8');
      if (actual !== expected) {
        console.error(`DRIFT: ${label}/${name} does not match deterministic offline rebuild`);
        mismatches += 1;
      }
    }
  }
  if (mismatches > 0) {
    process.exit(1);
  }
  console.log(`web-client build check OK (${outputs.size * targetDirs.length} assets match byte-for-byte)`);
  process.exit(0);
}

for (const dir of targetDirs) {
  const label = path.relative(REPO_ROOT, dir) || dir;
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, content] of outputs) {
    const target = path.join(dir, name);
    fs.writeFileSync(target, content, 'utf8');
    const size = Buffer.byteLength(content, 'utf8');
    console.log(`built ${label}/${name} (${size} bytes)`);
  }
}
