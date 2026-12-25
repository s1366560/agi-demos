import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import { checkToolchains } from './check-toolchains.mjs';

function write(root, rel, content) {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, content);
}

function makeFixtureRepo(t) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'agistack-toolchains-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));

  write(root, 'rust-toolchain.toml', `[toolchain]
channel = "1.100.1"
profile = "minimal"
components = ["rustfmt", "clippy"]
targets = ["wasm32-unknown-unknown"]
`);
  write(root, '.node-version', '26.15.1\n');
  write(root, 'Cargo.toml', `[workspace]
resolver = "2"
members = [
    "crates/core",
    "apps/host",
    "plugins/agistack.demo/backend",
    "plugins/agistack.demo/contracts",
]

[workspace.package]
edition = "2021"
version = "0.2.0"
license = "MIT"
rust-version = "1.100.1"
`);
  write(root, 'crates/core/Cargo.toml', `[package]
name = "agistack-core"
edition.workspace = true
version.workspace = true
license.workspace = true
rust-version.workspace = true
`);
  write(root, 'apps/host/Cargo.toml', `[package]
name = "agistack-host"
edition.workspace = true
version.workspace = true
license.workspace = true
rust-version.workspace = true
`);
  write(root, 'plugins/agistack.demo/backend/Cargo.toml', `[package]
name = "agistack-demo"
version = "0.2.0"
edition = "2021"
rust-version = "1.100.1"
license = "MIT"
`);
  write(root, 'plugins/agistack.demo/contracts/Cargo.toml', `[package]
name = "agistack-demo-contracts"
version = "0.2.0"
edition = "2021"
rust-version = "1.100.1"
license = "MIT"
`);
  write(root, 'apps/web/package.json', JSON.stringify({
    name: '@agistack/web',
    devDependencies: { '@types/node': '^26.6.12' },
  }, null, 2));
  write(root, 'apps/desktop/package.json', JSON.stringify({
    name: '@agistack/desktop',
    devDependencies: { electron: '^35.2.0' },
  }, null, 2));
  write(root, 'pnpm-workspace.yaml', `packages:
  - "apps/web"
  - "apps/desktop"

overrides:
  "@types/node": "^26.6.12"
  "extract-zip>yauzl": "3.4.0"
`);
  write(root, 'Dockerfile', `FROM node:26-slim AS web-builder
RUN npm install -g pnpm@12.30.1 --no-audit --no-fund
COPY plugins plugins
FROM rust:1.100.1-trixie AS rust-builder
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/host apps/host
COPY plugins plugins
FROM debian:trixie-slim AS runtime
`);
  write(root, '.github/workflows/ci.yml', `jobs:
  rust:
    steps:
      - uses: actions/checkout@v7
      - uses: dtolnay/rust-toolchain@1.100.1
      - uses: pnpm/action-setup@v6
        with:
          version: 12.30.1
      - uses: actions/setup-node@v7
        with:
          node-version-file: .node-version
          cache: pnpm
`);
  write(root, 'README.md', `### Prerequisites

- Rust 1.100.1 (pinned via \`rust-toolchain.toml\`)
- Node.js 26 LTS (26.15.1+, pinned via \`.node-version\`) and \`pnpm\` 12 (12.30.1+)
`);
  return root;
}

test('accepts a fully aligned workspace', (t) => {
  const root = makeFixtureRepo(t);
  const result = checkToolchains(root);
  assert.equal(result.ok, true, result.failures.join('\n'));
  assert.deepEqual(result.failures, []);
});

test('rejects empty rust-toolchain.toml or empty/malformed .node-version', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'rust-toolchain.toml', '');
  write(root, '.node-version', '');
  const empty = checkToolchains(root);
  assert.equal(empty.ok, false);
  const emptyText = empty.failures.join('\n');
  assert.match(emptyText, /rust-toolchain\.toml.*channel/);
  assert.match(emptyText, /\.node-version.*semantic version/);

  write(root, 'rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write(root, '.node-version', '26.foo\n');
  const malformed = checkToolchains(root);
  assert.equal(malformed.ok, false);
  assert.match(malformed.failures.join('\n'), /\.node-version.*semantic version/);
});

test('rejects root Cargo.toml rust-version drifting from rust-toolchain.toml', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'Cargo.toml', `[workspace]
resolver = "2"
members = ["crates/core", "apps/host", "plugins/agistack.demo/backend", "plugins/agistack.demo/contracts"]

[workspace.package]
edition = "2021"
rust-version = "1.85"
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  assert.match(result.failures.join('\n'), /Cargo\.toml.*1\.100\.1/);
});

test('rejects non-plugin crate missing rust-version.workspace = true', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'crates/core/Cargo.toml', `[package]
name = "agistack-core"
edition.workspace = true
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  assert.match(result.failures.join('\n'), /crates\/core\/Cargo\.toml.*rust-version\.workspace/);
});

test('rejects plugin Cargo.toml using workspace inheritance or stale rust-version', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'plugins/agistack.demo/backend/Cargo.toml', `[package]
name = "agistack-demo"
edition.workspace = true
rust-version.workspace = true
`);
  write(root, 'plugins/agistack.demo/contracts/Cargo.toml', `[package]
name = "agistack-demo-contracts"
edition = "2021"
rust-version = "1.85"
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  const text = result.failures.join('\n');
  assert.match(text, /plugins\/agistack\.demo\/backend\/Cargo\.toml.*explicit/i);
  assert.match(text, /plugins\/agistack\.demo\/contracts\/Cargo\.toml.*1\.100\.1/);
});

test('rejects Dockerfile drift, corepack usage, debian mismatch, and missing rust-builder COPY', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'Dockerfile', `FROM node:22-slim AS web-builder
RUN corepack enable && corepack prepare pnpm@12.21.0 --activate
COPY plugins plugins
FROM rust:1.96-bookworm AS rust-builder
COPY Cargo.toml Cargo.lock ./
COPY crates crates
FROM debian:bookworm-slim AS runtime
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  const text = result.failures.join('\n');
  assert.match(text, /Dockerfile.*node:26-slim/);
  assert.match(text, /Dockerfile.*corepack/i);
  assert.match(text, /Dockerfile.*rust:1\.100\.1-trixie/);
  assert.match(text, /Dockerfile.*debian:trixie-slim/);
  assert.match(text, /Dockerfile.*apps\/host/);
  assert.match(text, /Dockerfile.*plugins/);
});

test('rejects workflow floating rust-toolchain, id/if-prefixed setup steps, outdated actions, and pnpm drift', (t) => {
  const root = makeFixtureRepo(t);
  write(root, '.github/workflows/ci.yml', `jobs:
  rust:
    steps:
      - uses: actions/checkout@v3
      - uses: dtolnay/rust-toolchain@stable
      - id: setup-pnpm
        if: always()
        uses: pnpm/action-setup@v4
        with:
          version: 12
      - id: setup-node
        uses: actions/setup-node@v4
        with:
          cache: pnpm
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  const text = result.failures.join('\n');
  assert.match(text, /ci\.yml.*dtolnay\/rust-toolchain@1\.100\.1/);
  assert.match(text, /ci\.yml.*node-version-file/);
  assert.match(text, /ci\.yml.*12\.30\.1/);
  assert.match(text, /ci\.yml.*outdated.*actions\/checkout@v3/i);
  assert.match(text, /ci\.yml.*outdated.*pnpm\/action-setup@v4/i);
  assert.match(text, /ci\.yml.*outdated.*actions\/setup-node@v4/i);
});

test('rejects @types/node major version mismatch in package.json or pnpm-workspace.yaml', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'apps/web/package.json', JSON.stringify({
    name: '@agistack/web',
    devDependencies: { '@types/node': '^22.15.2' },
  }, null, 2));
  write(root, 'pnpm-workspace.yaml', `packages:
  - "apps/web"

overrides:
  "@types/node": "^22.15.2"
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  const text = result.failures.join('\n');
  assert.match(text, /apps\/web\/package\.json.*@types\/node.*26/);
  assert.match(text, /pnpm-workspace\.yaml.*@types\/node.*26/);
});

test('rejects README.md prerequisites drifting from Rust or Node versions', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'README.md', `### Prerequisites

- Rust 1.94.1+
- Node.js 22+ and \`pnpm\`
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  const text = result.failures.join('\n');
  assert.match(text, /README\.md.*1\.100\.1/);
  assert.match(text, /README\.md.*Node\.js 26/);
});

test('rejects Electron < 40 on Node 26 without a yauzl 3 override', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'pnpm-workspace.yaml', `packages:
  - "apps/web"
  - "apps/desktop"

overrides:
  "@types/node": "^26.6.12"
`);
  const result = checkToolchains(root);
  assert.equal(result.ok, false);
  assert.match(result.failures.join('\n'), /extract-zip@2.*yauzl.*3\.4\.0/);
});

test('accepts Electron 40+ on Node 26 without a yauzl override', (t) => {
  const root = makeFixtureRepo(t);
  write(root, 'pnpm-workspace.yaml', `packages:
  - "apps/web"
  - "apps/desktop"

overrides:
  "@types/node": "^26.6.12"
`);
  write(root, 'apps/desktop/package.json', JSON.stringify({
    name: '@agistack/desktop',
    devDependencies: { electron: '^40.0.0' },
  }, null, 2));
  const result = checkToolchains(root);
  assert.equal(result.ok, true, result.failures.join('\n'));
});
