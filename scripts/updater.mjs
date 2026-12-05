#!/usr/bin/env node
// Builds the Tauri updater manifest (`latest.json`) out of what the CI matrix produced.
//
// The app reads that manifest from
//   https://github.com/<repo>/releases/latest/download/latest.json
// (see `plugins.updater.endpoints` in src-tauri/tauri.conf.json), so the release has to
// carry it, with URLs pointing at the assets of that same release.
//
// Two commands, one per CI job:
//
//   node scripts/updater.mjs stage --platform darwin-aarch64 \
//     --glob 'src-tauri/target/release/bundle/macos/Flock.app.tar.gz'
//       Runs in each matrix job after `tauri build`. Copies the update bundle into
//       updater/ under a name no other platform can collide with (macOS calls both
//       architectures `Flock.app.tar.gz`) and writes updater/<platform>.json with the
//       signature from the `.sig` file next to it.
//
//   node scripts/updater.mjs merge
//       Runs once in the release job. Merges every fragment into release/latest.json.
//       Needs GITHUB_REPOSITORY and GITHUB_REF_NAME, which Actions sets for us.
//
// The version always comes from package.json, the single source (docs/versioning.md).

import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

const UPSTREAM = 'updater';
const KNOWN_PLATFORMS = ['darwin-aarch64', 'darwin-x86_64', 'windows-x86_64', 'linux-x86_64'];

function fail(message) {
  console.error(`updater: ${message}`);
  process.exit(1);
}

function appVersion() {
  const version = JSON.parse(readFileSync('package.json', 'utf8')).version;
  if (!version) fail('package.json has no version');
  return version;
}

function flag(argv, name) {
  const index = argv.indexOf(`--${name}`);
  if (index === -1) fail(`missing --${name}`);
  const value = argv[index + 1];
  if (!value) fail(`--${name} needs a value`);
  return value;
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** Resolves a path that may contain one `*` (e.g. `.../nsis/*-setup.exe`). */
function resolveGlob(pattern) {
  if (!pattern.includes('*')) {
    if (!existsSync(pattern)) fail(`no file at ${pattern} (did the bundle step run?)`);
    return pattern;
  }

  const dir = dirname(pattern);
  const matcher = new RegExp(`^${basename(pattern).split('*').map(escapeRegExp).join('.*')}$`);
  if (!existsSync(dir)) fail(`no directory ${dir}`);
  const matches = readdirSync(dir)
    .filter((entry) => matcher.test(entry))
    .sort();

  if (matches.length === 0) fail(`nothing in ${dir} matches ${basename(pattern)}`);
  if (matches.length > 1) fail(`${pattern} matches more than one file: ${matches.join(', ')}`);
  return join(dir, matches[0]);
}

function stage(argv) {
  const platform = flag(argv, 'platform');
  const source = resolveGlob(flag(argv, 'glob'));
  const version = appVersion();

  const signaturePath = `${source}.sig`;
  if (!existsSync(signaturePath)) {
    fail(`${signaturePath} is missing — is createUpdaterArtifacts on and TAURI_SIGNING_PRIVATE_KEY set?`);
  }
  const signature = readFileSync(signaturePath, 'utf8').trim();
  if (!signature) fail(`${signaturePath} is empty`);

  // macOS names the archive after the bundle only, so both architectures would upload
  // `Flock.app.tar.gz`. Everything else (the NSIS .exe, the AppImage) keeps its name,
  // because it is the same file users download as the installer.
  const arch = platform.split('-')[1] ?? platform;
  const file = source.endsWith('.app.tar.gz')
    ? `Flock_${version}_${arch}.app.tar.gz`
    : basename(source);

  mkdirSync(UPSTREAM, { recursive: true });
  copyFileSync(source, join(UPSTREAM, file));
  writeFileSync(
    join(UPSTREAM, `${platform}.json`),
    `${JSON.stringify({ platform, file, signature }, null, 2)}\n`,
  );

  console.log(`updater: staged ${file} for ${platform}`);
}

/**
 * `download-artifact` keeps the path an artifact was uploaded with relative to the folder
 * its files share, so the updater fragments can end up at release/updater/<platform>.json
 * or several levels deeper. Looking for them anywhere under the root is what makes the
 * release independent of that layout (a flat `gh release ... release/*` used to feed
 * directories to `gh`, which failed).
 */
function fragmentsUnder(root) {
  const fragments = [];
  for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile() || !entry.name.endsWith('.json') || entry.name === 'latest.json') continue;

    const path = join(entry.parentPath ?? entry.path ?? root, entry.name);
    let parsed;
    try {
      parsed = JSON.parse(readFileSync(path, 'utf8'));
    } catch {
      continue;
    }
    // Anything else the release carries (installed.json, package manifests) is not ours.
    if (!parsed || typeof parsed.platform !== 'string' || !parsed.file || !parsed.signature) continue;
    fragments.push(parsed);
  }
  return fragments;
}

function merge(argv) {
  const root = argv.includes('--dir') ? flag(argv, 'dir') : 'release';
  const out = argv.includes('--out') ? flag(argv, 'out') : join('release', 'latest.json');
  const repo = process.env.GITHUB_REPOSITORY;
  const tag = process.env.GITHUB_REF_NAME;
  if (!repo) fail('GITHUB_REPOSITORY is not set');
  if (!tag) fail('GITHUB_REF_NAME is not set');
  if (!existsSync(root)) fail(`no ${root} — did the build jobs upload their updater/ folder?`);

  const fragments = fragmentsUnder(root);
  if (fragments.length === 0) fail(`no platform fragment under ${root}`);

  const base = `https://github.com/${repo}/releases/download/${tag}`;
  const platforms = {};
  for (const fragment of fragments) {
    platforms[fragment.platform] = {
      signature: fragment.signature,
      url: `${base}/${fragment.file}`,
    };
  }

  const manifest = {
    version: appVersion(),
    pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z'),
    platforms,
  };

  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, `${JSON.stringify(manifest, null, 2)}\n`);

  const missing = KNOWN_PLATFORMS.filter((platform) => !platforms[platform]);
  if (missing.length > 0) {
    // Not fatal: the other platforms still get their update.
    console.log(`::warning::latest.json has no entry for ${missing.join(', ')}`);
  }
  console.log(`updater: wrote ${out} for ${Object.keys(platforms).join(', ')}`);
}

const [command, ...rest] = process.argv.slice(2);
if (command === 'stage') stage(rest);
else if (command === 'merge') merge(rest);
else fail('usage: updater.mjs stage|merge [--flag value]');
