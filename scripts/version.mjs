#!/usr/bin/env node
// Bumps Flock's app version in every place a build reads it.
//
// Usage:
//   node scripts/version.mjs patch          # 0.1.0 -> 0.1.1
//   node scripts/version.mjs minor          # 0.1.0 -> 0.2.0
//   node scripts/version.mjs major          # 0.1.0 -> 1.0.0
//   node scripts/version.mjs 1.2.0          # set an explicit version
//   node scripts/version.mjs                # print the current version
//
// `package.json` is the source of truth: `src-tauri/tauri.conf.json` reads its
// version from there (`"version": "../package.json"`), so the bundled app, the
// installers and the bundle metadata all follow this one file. `package-lock.json`,
// `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock` are kept in step because `npm ci`
// and `cargo` record their own version fields.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const PRERELEASE = /^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$/;
const RELEASE = /^(\d+)\.(\d+)\.(\d+)$/;

const USAGE = "usage: node scripts/version.mjs [patch|minor|major|x.y.z]";

function fail(message) {
  console.error(`version: ${message}`);
  process.exit(1);
}

function readJson(path) {
  const file = join(ROOT, path);
  if (!existsSync(file)) fail(`${path} not found`);
  try {
    return JSON.parse(readFileSync(file, "utf8"));
  } catch (error) {
    return fail(`cannot parse ${path}: ${error.message}`);
  }
}

// Files npm and Tauri read; rewritten only when they actually change.
const writes = new Map();

function stage(path, contents) {
  const file = join(ROOT, path);
  const before = existsSync(file) ? readFileSync(file, "utf8") : null;
  if (before !== contents) writes.set(path, contents);
}

function jsonText(value) {
  return `${JSON.stringify(value, null, 2)}\n`;
}

function nextVersion(current, arg) {
  if (arg === undefined || arg === "-h" || arg === "--help") return null;
  const match = RELEASE.exec(current);
  if (!match) fail(`package.json version "${current}" is not major.minor.patch; pass an explicit version`);
  const [major, minor, patch] = match.slice(1).map(Number);

  if (arg === "patch") return `${major}.${minor}.${patch + 1}`;
  if (arg === "minor") return `${major}.${minor + 1}.0`;
  if (arg === "major") return `${major + 1}.0.0`;
  if (PRERELEASE.test(arg)) return arg;
  fail(`unknown version "${arg}"\n${USAGE}`);
}

const arg = process.argv[2];
const pkg = readJson("package.json");
const current = pkg.version;
if (typeof current !== "string" || !PRERELEASE.test(current)) {
  fail(`package.json version "${current}" is not a semver version`);
}

const next = nextVersion(current, arg);
if (next === null) {
  console.log(current);
  if (arg !== undefined) console.log(USAGE);
  process.exit(0);
}
if (next === current) fail(`already at ${current}`);

// 1. package.json — the source of truth.
pkg.version = next;
stage("package.json", jsonText(pkg));

// 2. package-lock.json — the root package carries its own version copy.
if (existsSync(join(ROOT, "package-lock.json"))) {
  const lock = readJson("package-lock.json");
  lock.version = next;
  if (lock.packages?.[""]) lock.packages[""].version = next;
  stage("package-lock.json", jsonText(lock));
}

// 3. src-tauri/tauri.conf.json — normally a path to package.json, but a literal
// version is honoured too, so this repo keeps working whichever form it uses.
if (existsSync(join(ROOT, "src-tauri/tauri.conf.json"))) {
  const conf = readJson("src-tauri/tauri.conf.json");
  if (typeof conf.version === "string" && RELEASE.test(conf.version)) {
    conf.version = next;
    stage("src-tauri/tauri.conf.json", jsonText(conf));
  }
}

// 4. src-tauri/Cargo.toml — only the `version` line of the [package] section.
if (existsSync(join(ROOT, "src-tauri/Cargo.toml"))) {
  const toml = readFileSync(join(ROOT, "src-tauri/Cargo.toml"), "utf8");
  const patched = toml.replace(
    /(\[package\][^[]*?^version\s*=\s*)"[^"]*"/m,
    `$1"${next}"`,
  );
  if (patched === toml && !toml.includes(`version = "${next}"`)) {
    fail("could not find the [package] version in src-tauri/Cargo.toml");
  }
  stage("src-tauri/Cargo.toml", patched);
}

// 5. src-tauri/Cargo.lock — cargo records the crate's own version there too, so
// a bump would otherwise leave the lockfile dirty as soon as the app is compiled.
if (existsSync(join(ROOT, "src-tauri/Cargo.lock"))) {
  const lock = readFileSync(join(ROOT, "src-tauri/Cargo.lock"), "utf8");
  const patched = lock.replace(
    /(\[\[package\]\]\nname = "flock"\nversion = )"[^"]*"/,
    `$1"${next}"`,
  );
  if (patched !== lock) stage("src-tauri/Cargo.lock", patched);
}

for (const [path, contents] of writes) {
  writeFileSync(join(ROOT, path), contents);
  console.log(`  updated ${relative(ROOT, join(ROOT, path))}`);
}

console.log(`${current} -> ${next}`);
console.log("Next: build the installers, then commit and tag:");
console.log(`  npm run build:macos   # or build:windows / build:linux on those systems`);
console.log(`  git commit -am "chore: release v${next}" && git tag v${next}`);
