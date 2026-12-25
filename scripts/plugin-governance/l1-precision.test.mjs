import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { runCli } from './cli.mjs';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { evaluatePrGovernanceGate } from './pr-gate.mjs';

function git(cwd, args) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

function initGitRepo(dir) {
  git(dir, ['init', '-q']);
  git(dir, ['config', 'user.email', 'test@agistack.invalid']);
  git(dir, ['config', 'user.name', 'Test User']);
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'base']);
  return git(dir, ['rev-parse', 'HEAD']);
}

function writeFiles(dir, files) {
  for (const [rel, content] of Object.entries(files)) {
    const abs = path.join(dir, rel);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
}

function buildSyntheticWorkspace(dir, overrides = {}) {
  const cargoLock = overrides.cargoLock ?? [
    'version = 4',
    '[[package]]',
    'name = "agistack-host"',
    'version = "0.2.0"',
    'dependencies = ["agistack-alpha"]',
    '[[package]]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    'dependencies = ["agistack-plugin-sdk", "agistack-alpha-contracts"]',
    '[[package]]',
    'name = "agistack-alpha-contracts"',
    'version = "0.2.0"',
    '[[package]]',
    'name = "agistack-beta"',
    'version = "0.3.0"',
    'dependencies = ["agistack-plugin-sdk"]',
    '[[package]]',
    'name = "agistack-bot"',
    'version = "0.4.0"',
    'dependencies = ["agistack-plugin-sdk"]',
    '[[package]]',
    'name = "agistack-plugin-sdk"',
    'version = "0.2.0"',
    'dependencies = ["serde 1.0.200"]',
    '[[package]]',
    'name = "agistack-browser-mcp"',
    'version = "0.2.0"',
    'dependencies = ["chromiumoxide"]',
    '[[package]]',
    'name = "agistack-lsp-mcp"',
    'version = "0.2.0"',
    'dependencies = ["lsp-types"]',
    '[[package]]',
    'name = "serde"',
    'version = "1.0.200"',
    `checksum = "${'1'.repeat(64)}"`,
    '[[package]]',
    'name = "chromiumoxide"',
    'version = "0.7.0"',
    `checksum = "${'2'.repeat(64)}"`,
    '[[package]]',
    'name = "lsp-types"',
    'version = "0.97.0"',
    `checksum = "${'3'.repeat(64)}"`,
    '[[package]]',
    'name = "host-only-dep"',
    'version = "1.0.0"',
    `checksum = "${'4'.repeat(64)}"`,
  ].join('\n');

  const pnpmLock = overrides.pnpmLock ?? [
    "lockfileVersion: '9.0'",
    'importers:',
    '  apps/web:',
    '    dependencies:',
    '      web-only-pkg:',
    '        specifier: ^1.0.0',
    '        version: 1.0.0',
    '  packages/plugin-bundler:',
    '    dependencies:',
    '      postcss:',
    '        specifier: ^8.5.0',
    '        version: 8.5.34',
    '    devDependencies:',
    '      vite:',
    '        specifier: ^6.3.5',
    '        version: 6.3.5',
    '  packages/plugin-contracts: {}',
    '  plugins/agistack.alpha/contracts: {}',
    '  plugins/agistack.alpha/ui:',
    '    dependencies:',
    "      '@agistack/plugin-contracts':",
    '        specifier: workspace:*',
    '        version: link:../../../packages/plugin-contracts',
    "      '@agistack/alpha-contracts':",
    '        specifier: workspace:*',
    '        version: link:../contracts',
    '      lucide-react:',
    '        specifier: ^0.511.0',
    '        version: 0.511.0(react@19.3.1)',
    '  plugins/agistack.bot/ui:',
    '    dependencies:',
    "      '@agistack/plugin-contracts':",
    '        specifier: workspace:*',
    '        version: link:../../../packages/plugin-contracts',
    'packages:',
    '  lucide-react@0.511.0:',
    '    resolution: {integrity: sha512-lucideV1==}',
    '  postcss@8.5.34:',
    '    resolution: {integrity: sha512-postcssV1==}',
    '  vite@6.3.5:',
    '    resolution: {integrity: sha512-viteV1==}',
    '  web-only-pkg@1.0.0:',
    '    resolution: {integrity: sha512-webV1==}',
    'snapshots:',
    '  lucide-react@0.511.0(react@19.3.1): {}',
    '  postcss@8.5.34: {}',
    '  vite@6.3.5: {}',
    '  web-only-pkg@1.0.0: {}',
  ].join('\n');

  const releaseState = overrides.releaseState ?? {
    schema_version: 1,
    baseline_mode: 'stage4b_bootstrap',
    last_release_source_sha: null,
    generated_from_index_at: '2026-12-25T06:35:18Z',
    live_index_sha256: 'a'.repeat(64),
    trusted_publisher_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    packages: {
      'agistack.alpha': {
        kind: 'official',
        latest_stable_version: '0.3.0',
        latest_prerelease_version: null,
        exported_versions: ['0.3.0'],
        source_sha: null,
        published_at: '2026-12-20T00:00:00Z',
        schema_version: '2.1',
        input_digest: null,
        content_digest: null,
        checksums_sha256: null,
        archive_sha256: 'b'.repeat(64),
        signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        trusted: true,
        corrupted: false,
        release_tag: 'agistack.alpha@0.3.0',
        host_api: '^0.2.0',
      },
      'agistack.beta': {
        kind: 'official',
        latest_stable_version: '0.3.0',
        latest_prerelease_version: null,
        exported_versions: ['0.3.0'],
        source_sha: null,
        published_at: '2026-12-20T00:00:00Z',
        schema_version: '2.1',
        input_digest: null,
        content_digest: null,
        checksums_sha256: null,
        archive_sha256: 'c'.repeat(64),
        signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        trusted: true,
        corrupted: false,
        release_tag: 'agistack.beta@0.3.0',
        host_api: '^0.2.0',
      },
      'agistack.bot': {
        kind: 'official',
        latest_stable_version: '0.4.0',
        latest_prerelease_version: null,
        exported_versions: ['0.4.0'],
        source_sha: null,
        published_at: '2026-12-20T00:00:00Z',
        schema_version: '2.1',
        input_digest: null,
        content_digest: null,
        checksums_sha256: null,
        archive_sha256: 'd'.repeat(64),
        signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        trusted: true,
        corrupted: false,
        release_tag: 'agistack.bot@0.4.0',
        host_api: '^0.2.0',
        service_contracts: { bot: '^2.1.0' },
        service_fingerprints: { bot: `sha256:${'e'.repeat(64)}` },
        min_host_version: '0.3.0',
        min_client_version: '0.3.0',
      },
      'agistack.browser': {
        kind: 'official',
        latest_stable_version: '0.3.10',
        latest_prerelease_version: null,
        exported_versions: ['0.3.10'],
        source_sha: null,
        published_at: '2026-12-20T00:00:00Z',
        schema_version: '2.1',
        input_digest: null,
        content_digest: null,
        checksums_sha256: null,
        archive_sha256: 'f'.repeat(64),
        signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        trusted: true,
        corrupted: false,
        release_tag: 'agistack.browser@0.3.10',
        host_api: '^0.2.0',
      },
      'agistack.lsp': {
        kind: 'official',
        latest_stable_version: '0.3.6',
        latest_prerelease_version: null,
        exported_versions: ['0.3.6'],
        source_sha: null,
        published_at: '2026-12-20T00:00:00Z',
        schema_version: '2.1',
        input_digest: null,
        content_digest: null,
        checksums_sha256: null,
        archive_sha256: '0'.repeat(64),
        signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        trusted: true,
        corrupted: false,
        release_tag: 'agistack.lsp@0.3.6',
        host_api: '^0.2.0',
      },
    },
  };

  writeFiles(dir, {
    'rust-toolchain.toml': '[toolchain]\nchannel = "1.100.1"\n',
    '.node-version': '26.15.1\n',
    'market/trusted-publishers.json': JSON.stringify({
      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
    }),
    'market/release-state.json': JSON.stringify(releaseState, null, 2),
    'market/host-compatibility.json': JSON.stringify({
      schema_version: 1,
      host_releases: [
        {
          id: 'desktop-0.2.0',
          channel: 'stable',
          client_version: '0.2.0',
          host_version: '0.2.0',
          host_api: '0.2.0',
          max_schema_version: '2.1',
          capabilities: [],
          service_contracts: { bot: '2.0.0' },
        },
        {
          id: 'desktop-0.3.0',
          channel: 'stable',
          client_version: '0.3.0',
          host_version: '0.3.0',
          host_api: '0.2.0',
          max_schema_version: '2.2',
          capabilities: [],
          service_contracts: { bot: '2.1.0' },
        },
      ],
      legacy_v1_caps: {},
      legacy_v1_allowed_versions: {},
      legacy_v1_upgrade_notes: {},
      package_overrides: {},
    }, null, 2),
    'Cargo.toml': [
      '[workspace]',
      'members = [',
      '  "apps/host",',
      '  "apps/browser-mcp",',
      '  "apps/lsp-mcp",',
      '  "crates/plugin-sdk",',
      '  "plugins/agistack.alpha/contracts",',
      '  "plugins/agistack.alpha/backend",',
      '  "plugins/agistack.beta/backend",',
      '  "plugins/agistack.bot/backend",',
      ']',
      '[workspace.package]',
      'version = "0.2.0"',
    ].join('\n'),
    'Cargo.lock': cargoLock,
    'pnpm-lock.yaml': pnpmLock,
    'apps/host/Cargo.toml': '[package]\nname = "agistack-host"\nversion = "0.2.0"\n',
    'apps/host/src/main.rs': 'fn main() {}\n',
    'apps/browser-mcp/Cargo.toml': '[package]\nname = "agistack-browser-mcp"\nversion = "0.2.0"\n[dependencies]\nchromiumoxide = "0.7"\n',
    'apps/browser-mcp/src/main.rs': 'fn main() {}\n',
    'apps/lsp-mcp/Cargo.toml': '[package]\nname = "agistack-lsp-mcp"\nversion = "0.2.0"\n[dependencies]\nlsp-types = "0.97"\n',
    'apps/lsp-mcp/src/main.rs': 'fn main() {}\n',
    'crates/plugin-sdk/Cargo.toml': '[package]\nname = "agistack-plugin-sdk"\nversion = "0.2.0"\n[dependencies]\nserde = "1"\n',
    'crates/plugin-sdk/src/lib.rs': 'pub fn sdk() {}\n',
    'packages/plugin-bundler/src/index.mjs': 'export function pluginPreset() {}\n',
    'packages/plugin-contracts/package.json': JSON.stringify({
      name: '@agistack/plugin-contracts',
      version: '0.2.0',
      private: true,
      type: 'module',
      types: './src/index.ts',
      exports: {
        '.': { types: './src/index.ts' },
        './generated/*': { types: './src/generated/*.ts' },
      },
    }, null, 2),
    'packages/plugin-contracts/src/index.ts': 'export type { UiAssemblyDto } from "./generated/UiAssemblyDto";\n',
    'packages/plugin-contracts/src/generated/UiAssemblyDto.ts': [
      '// Generated by ts-rs',
      'import type { UiHostAccessDto } from "./UiHostAccessDto";',
      'export type UiAssemblyDto = { active_plugins: Array<string>, host_access?: UiHostAccessDto, };',
    ].join('\n'),
    'packages/plugin-contracts/src/generated/UiHostAccessDto.ts': 'export type UiHostAccessDto = { mode: string };\n',
    'plugins/agistack.alpha/contracts/Cargo.toml': '[package]\nname = "agistack-alpha-contracts"\nversion = "0.2.0"\n',
    'plugins/agistack.alpha/contracts/src/lib.rs': 'pub struct AlphaDto { pub id: String }\n',
    'plugins/agistack.alpha/contracts/package.json': JSON.stringify({
      name: '@agistack/alpha-contracts',
      version: '0.2.0',
      private: true,
      type: 'module',
      exports: {
        './generated/*': { types: './src/generated/*.ts' },
      },
    }, null, 2),
    'plugins/agistack.alpha/contracts/src/generated/AlphaDto.ts': 'export type AlphaDto = { id: string };\n',
    'plugins/agistack.alpha/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.alpha"',
      'name = "Alpha"',
      'version = "0.3.0"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "wasm_module"',
      'entry = "backend/plugin.wasm"',
      '[assets]',
      'ui_dir = "ui"',
    ].join('\n'),
    'plugins/agistack.alpha/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-alpha"',
      'version = "0.3.0"',
      '[dependencies]',
      'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }',
      'agistack-alpha-contracts = { path = "../contracts" }',
    ].join('\n'),
    'plugins/agistack.alpha/backend/src/lib.rs': 'pub fn run() -> u32 { 1 }\n',
    'plugins/agistack.alpha/ui/package.json': JSON.stringify({
      name: '@agistack/alpha-ui',
      version: '0.3.0',
      dependencies: {
        '@agistack/plugin-contracts': 'workspace:*',
        '@agistack/alpha-contracts': 'workspace:*',
        'lucide-react': '^0.511.0',
      },
    }, null, 2),
    'plugins/agistack.alpha/ui/src/index.tsx': 'export const App = () => null;\n',
    'plugins/agistack.beta/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.beta"',
      'name = "Beta"',
      'version = "0.3.0"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "wasm_module"',
      'entry = "backend/plugin.wasm"',
    ].join('\n'),
    'plugins/agistack.beta/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-beta"',
      'version = "0.3.0"',
      '[dependencies]',
      'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }',
    ].join('\n'),
    'plugins/agistack.beta/backend/src/lib.rs': 'pub fn run() -> u32 { 2 }\n',
    'plugins/agistack.bot/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.bot"',
      'name = "Bot"',
      'version = "0.4.0"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "wasm_module"',
      'entry = "backend/plugin.wasm"',
      '[assets]',
      'ui_dir = "ui"',
      '[[services]]',
      'name = "bot"',
      'description = "Bot service"',
    ].join('\n'),
    'plugins/agistack.bot/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-bot"',
      'version = "0.4.0"',
      '[dependencies]',
      'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }',
    ].join('\n'),
    'plugins/agistack.bot/backend/src/lib.rs': 'pub fn run() -> u32 { 3 }\n',
    'plugins/agistack.bot/ui/package.json': JSON.stringify({
      name: '@agistack/bot-ui',
      version: '0.4.0',
      dependencies: {
        '@agistack/plugin-contracts': 'workspace:*',
      },
    }, null, 2),
    'plugins/agistack.bot/ui/src/index.tsx': 'export const BotApp = () => null;\n',
    'plugins/agistack.browser/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.browser"',
      'name = "Browser"',
      'version = "0.3.10"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "mcp"',
      '[[runtime.mcp_servers]]',
      'name = "browser"',
      'program = "agistack-browser-mcp"',
    ].join('\n'),
    'plugins/agistack.lsp/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.lsp"',
      'name = "LSP"',
      'version = "0.3.6"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "mcp"',
      '[[runtime.mcp_servers]]',
      'name = "lsp"',
      'program = "agistack-lsp-mcp"',
    ].join('\n'),
  });
}

// ---------------------------------------------------------------------------
// 1. B1: Exact (baseRef, HEAD) Cargo.lock & pnpm-lock.yaml subgraph diffing
// ---------------------------------------------------------------------------

test('B1: host-only Cargo.lock edit (#285 pattern) has 0 plugin impact with baseRef, while linked crate bumps still trigger exact plugins', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-b1-cargo-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir);
  const baseSha = initGitRepo(dir);

  // 1) Simulate #285: add internal crate dep strictly to agistack-host in Cargo.lock
  const lock0 = readFileSync(path.join(dir, 'Cargo.lock'), 'utf8');
  const lockHostOnly = lock0.replace(
    'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha"]',
    'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha", "host-only-dep"]',
  );
  writeFileSync(path.join(dir, 'Cargo.lock'), lockHostOnly);
  writeFileSync(path.join(dir, 'apps/host/src/main.rs'), 'fn main() { /* #285 */ }\n');

  const inv = loadWorkspaceInventory(dir);
  const graph = resolvePluginGraph(dir, inv);

  // With exact baseRef: 0 plugins impacted (no false expansion to wasm or MCP!)
  const preciseImpact = affectedPluginsForFiles(graph, ['Cargo.lock', 'apps/host/src/main.rs'], { baseRef: baseSha });
  assert.equal(preciseImpact.size, 0, `Expected 0 affected plugins, got ${JSON.stringify([...preciseImpact.entries()])}`);

  // Without baseRef (path-only): MUST remain fail-closed conservative (all 5 Rust/MCP plugins)
  const pathOnlyImpact = affectedPluginsForFiles(graph, ['Cargo.lock']);
  assert.equal(pathOnlyImpact.size, 5);

  // Full pr-gate with exact baseRef passes cleanly with 0 affected plugins
  const gateRes = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha });
  assert.equal(gateRes.status, 'PR_GOVERNANCE_OK');
  assert.deepEqual(gateRes.affected_plugins, []);
  assert.deepEqual(gateRes.blockers, []);

  // 2) Real MCP-only Cargo.lock bump (chromiumoxide): ONLY agistack.browser impacted, NOT lsp or wasm plugins
  const lockBrowserBump = lock0.replace(
    'name = "chromiumoxide"\nversion = "0.7.0"',
    'name = "chromiumoxide"\nversion = "0.7.1"',
  );
  writeFileSync(path.join(dir, 'Cargo.lock'), lockBrowserBump);
  const browserGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const browserImpact = affectedPluginsForFiles(browserGraph, ['Cargo.lock'], { baseRef: baseSha });
  assert.deepEqual([...browserImpact.keys()], ['agistack.browser']);

  // 3) Real shared wasm SDK Cargo.lock bump (serde): all 3 wasm plugins impacted, NOT browser/lsp
  const lockSerdeBump = lock0.replace(
    'name = "serde"\nversion = "1.0.200"',
    'name = "serde"\nversion = "1.0.201"',
  );
  writeFileSync(path.join(dir, 'Cargo.lock'), lockSerdeBump);
  const serdeGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const serdeImpact = affectedPluginsForFiles(serdeGraph, ['Cargo.lock'], { baseRef: baseSha });
  assert.deepEqual([...serdeImpact.keys()].sort(), ['agistack.alpha', 'agistack.beta', 'agistack.bot']);

  // 4) Unresolvable baseRef MUST fail closed to all 5 Rust/MCP plugins
  const badRefImpact = affectedPluginsForFiles(serdeGraph, ['Cargo.lock'], { baseRef: 'nonexistent-ref-deadbeef' });
  assert.equal(badRefImpact.size, 5);
});

test('B1: unrelated pnpm-lock.yaml edit has 0 UI impact with baseRef, while bundled dep or vite bump flags exact UI plugins', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-b1-pnpm-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir);
  const baseSha = initGitRepo(dir);

  const pnpm0 = readFileSync(path.join(dir, 'pnpm-lock.yaml'), 'utf8');

  // 1) apps/web-only dep bump -> 0 UI plugins impacted
  const pnpmWebOnly = pnpm0
    .replace('web-only-pkg:\n        specifier: ^1.0.0\n        version: 1.0.0', 'web-only-pkg:\n        specifier: ^1.0.0\n        version: 1.0.1')
    .replace('web-only-pkg@1.0.0:', 'web-only-pkg@1.0.1:')
    .replace('web-only-pkg@1.0.0: {}', 'web-only-pkg@1.0.1: {}');
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), pnpmWebOnly);
  const webGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.equal(affectedPluginsForFiles(webGraph, ['pnpm-lock.yaml'], { baseRef: baseSha }).size, 0);
  // Path-only without baseRef still fails closed to both UI plugins
  assert.deepEqual([...affectedPluginsForFiles(webGraph, ['pnpm-lock.yaml']).keys()].sort(), ['agistack.alpha', 'agistack.bot']);

  // 2) lucide-react bump (only in agistack.alpha/ui) -> ONLY agistack.alpha impacted
  const pnpmLucide = pnpm0
    .replace('lucide-react@0.511.0:', 'lucide-react@0.511.0:')
    .replace('sha512-lucideV1==', 'sha512-lucideV2==');
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), pnpmLucide);
  const lucideGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual([...affectedPluginsForFiles(lucideGraph, ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()], ['agistack.alpha']);

  // 3) vite bump in packages/plugin-bundler -> BOTH UI plugins impacted
  const pnpmVite = pnpm0.replace('sha512-viteV1==', 'sha512-viteV2==');
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), pnpmVite);
  const viteGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual([...affectedPluginsForFiles(viteGraph, ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()].sort(), ['agistack.alpha', 'agistack.bot']);
});

// ---------------------------------------------------------------------------
// 3. B2: Fail-closed type-only TS contracts & .rs/.ts boundary (#309 pattern)
// ---------------------------------------------------------------------------

test('B2: pure-type UiAssemblyDto.ts edit (#309 pattern) has 0 UI impact, preserves Bot contract gate for real Bot edits, and fails closed on runtime smuggling', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-b2-ts-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir);
  const baseSha = initGitRepo(dir);
  const baseGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const baseAlphaDigest = baseGraph.nodes.get('agistack.alpha').contentDigest;
  const baseBotDigest = baseGraph.nodes.get('agistack.bot').contentDigest;

  // 1) Simulate #309: add optional field on_demand_views?: Array<string> to pure-type UiAssemblyDto.ts
  writeFileSync(
    path.join(dir, 'packages/plugin-contracts/src/generated/UiAssemblyDto.ts'),
    [
      '// Generated by ts-rs',
      'import type { UiHostAccessDto } from "./UiHostAccessDto";',
      'export type UiAssemblyDto = { on_demand_views?: Array<string>, active_plugins: Array<string>, host_access?: UiHostAccessDto, };',
    ].join('\n'),
  );
  const graph309 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));

  // Both steady-state contentDigest AND exact (baseRef, HEAD) impact stay unchanged
  assert.equal(graph309.nodes.get('agistack.alpha').contentDigest, baseAlphaDigest);
  assert.equal(graph309.nodes.get('agistack.bot').contentDigest, baseBotDigest);
  const impact309 = affectedPluginsForFiles(
    graph309,
    ['packages/plugin-contracts/src/generated/UiAssemblyDto.ts'],
    { baseRef: baseSha },
  );
  assert.equal(impact309.size, 0);

  // Full pr-gate passes cleanly (does NOT falsely drag agistack.bot into BLOCK_DROPPED_SERVICE_CONTRACT)
  const gate309 = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha });
  assert.equal(gate309.status, 'PR_GOVERNANCE_OK');
  assert.deepEqual(gate309.affected_plugins, []);

  // Path-only without baseRef MUST still fail closed conservatively
  const pathOnly309 = affectedPluginsForFiles(graph309, ['packages/plugin-contracts/src/generated/UiAssemblyDto.ts']);
  assert.deepEqual([...pathOnly309.keys()].sort(), ['agistack.alpha', 'agistack.bot']);

  // 2) Real Bot backend edit without explicit [compatibility.service_contracts] bot = "^2.1.0" MUST STILL FAIL BLOCK_DROPPED_SERVICE_CONTRACT
  writeFileSync(path.join(dir, 'plugins/agistack.bot/backend/src/lib.rs'), 'pub fn run() -> u32 { 4 }\n');
  writeFiles(dir, {
    '.changesets/bot-change.json': JSON.stringify({
      schema_version: 1,
      id: 'bot-change',
      summary: 'Touch bot',
      changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
    }),
  });
  const botGate = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha });
  assert.equal(botGate.status, 'BLOCKED');
  assert.ok(
    botGate.blockers.some((b) => b.code === 'BLOCK_DROPPED_SERVICE_CONTRACT' && b.plugin_id === 'agistack.bot'),
    `Expected BLOCK_DROPPED_SERVICE_CONTRACT for agistack.bot, got ${JSON.stringify(botGate.blockers)}`,
  );
  // Revert bot edit for remaining checks
  git(dir, ['checkout', '--', 'plugins/agistack.bot/backend/src/lib.rs']);
  unlinkSync(path.join(dir, '.changesets/bot-change.json'));

  // 3) Adversarial runtime smuggling into UiAssemblyDto.ts (ASI export const) -> FAIL CLOSED
  writeFileSync(
    path.join(dir, 'packages/plugin-contracts/src/generated/UiAssemblyDto.ts'),
    'export type UiAssemblyDto = { active_plugins: Array<string> }\nexport const RUNTIME = 1\n',
  );
  const smuggleGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.notEqual(smuggleGraph.nodes.get('agistack.alpha').contentDigest, baseAlphaDigest);
  assert.deepEqual(
    [...affectedPluginsForFiles(smuggleGraph, ['packages/plugin-contracts/src/generated/UiAssemblyDto.ts'], { baseRef: baseSha }).keys()].sort(),
    ['agistack.alpha', 'agistack.bot'],
  );

  // 4) Adding runtime export to package.json -> FAIL CLOSED
  git(dir, ['checkout', '--', 'packages/plugin-contracts/src/generated/UiAssemblyDto.ts']);
  writeFileSync(
    path.join(dir, 'packages/plugin-contracts/package.json'),
    JSON.stringify({
      name: '@agistack/plugin-contracts',
      version: '0.2.0',
      exports: { '.': { types: './src/index.ts', import: './src/index.ts' } },
    }, null, 2),
  );
  const pkgGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.notEqual(pkgGraph.nodes.get('agistack.alpha').contentDigest, baseAlphaDigest);
  assert.deepEqual(
    [...affectedPluginsForFiles(pkgGraph, ['packages/plugin-contracts/package.json'], { baseRef: baseSha }).keys()].sort(),
    ['agistack.alpha', 'agistack.bot'],
  );

  // 5) Mixed plugins/agistack.alpha/contracts/: .ts pure-type edit -> 0 impact; .rs edit -> ONLY Rust consumer impacted
  git(dir, ['checkout', '--', 'packages/plugin-contracts/package.json']);
  writeFileSync(
    path.join(dir, 'plugins/agistack.alpha/contracts/src/generated/AlphaDto.ts'),
    'export type AlphaDto = { id: string, extra?: boolean };\n',
  );
  const tsContractGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.equal(tsContractGraph.nodes.get('agistack.alpha').contentDigest, baseAlphaDigest);
  assert.equal(
    affectedPluginsForFiles(tsContractGraph, ['plugins/agistack.alpha/contracts/src/generated/AlphaDto.ts'], { baseRef: baseSha }).size,
    0,
  );

  writeFileSync(
    path.join(dir, 'plugins/agistack.alpha/contracts/src/lib.rs'),
    'pub struct AlphaDto { pub id: String, pub extra: bool }\n',
  );
  const rsContractGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.notEqual(rsContractGraph.nodes.get('agistack.alpha').contentDigest, baseAlphaDigest);
  const rsImpact = affectedPluginsForFiles(rsContractGraph, ['plugins/agistack.alpha/contracts/src/lib.rs'], { baseRef: baseSha });
  assert.deepEqual([...rsImpact.keys()], ['agistack.alpha']);
  assert.ok(rsImpact.get('agistack.alpha').some((r) => r.startsWith('shared_crate:')));
});

test('B2: deleting a formerly runtime TS file from a contract package fails closed as impacted', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-b2-del-runtime-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir);
  writeFileSync(path.join(dir, 'packages/plugin-contracts/src/generated/LegacyConst.ts'), 'export const LEGACY = 1;\n');
  const baseSha = initGitRepo(dir);

  unlinkSync(path.join(dir, 'packages/plugin-contracts/src/generated/LegacyConst.ts'));
  const graph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const impact = affectedPluginsForFiles(
    graph,
    ['packages/plugin-contracts/src/generated/LegacyConst.ts'],
    { baseRef: baseSha },
  );
  assert.deepEqual([...impact.keys()].sort(), ['agistack.alpha', 'agistack.bot']);
});

test('CLI deps and plan honor --base-ref for precise L1 lockfile/type-only diffing while failing closed without --base-ref', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-cli-l1-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir);
  const baseSha = initGitRepo(dir);

  const lock0 = readFileSync(path.join(dir, 'Cargo.lock'), 'utf8');
  writeFileSync(
    path.join(dir, 'Cargo.lock'),
    lock0.replace(
      'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha"]',
      'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha", "host-only-dep"]',
    ),
  );

  const captureCli = (argv) => {
    let stdout = '';
    const orig = process.stdout.write.bind(process.stdout);
    process.stdout.write = (chunk) => {
      stdout += String(chunk);
      return true;
    };
    try {
      const code = runCli(argv);
      return { code, json: JSON.parse(stdout) };
    } finally {
      process.stdout.write = orig;
    }
  };

  // deps with --base-ref: 0 affected
  const depsPrecise = captureCli(['deps', '--root', dir, '--base-ref', baseSha, '--changed-files', 'Cargo.lock']);
  assert.equal(depsPrecise.code, 0);
  assert.equal(depsPrecise.json.affected_count, 0);

  // deps without --base-ref: fail-closed (5 affected)
  const depsFallback = captureCli(['deps', '--root', dir, '--changed-files', 'Cargo.lock']);
  assert.equal(depsFallback.code, 0);
  assert.equal(depsFallback.json.affected_count, 5);

  // plan with --base-ref: NO_CHANGES (0 publish, 5 reuse, 0 blocked)
  const planPrecise = captureCli(['plan', '--root', dir, '--base-ref', baseSha]);
  assert.equal(planPrecise.code, 0);
  assert.equal(planPrecise.json.status, 'NO_CHANGES');
  assert.equal(planPrecise.json.summary.publish, 0);
  assert.equal(planPrecise.json.summary.reuse, 5);
  assert.equal(planPrecise.json.summary.blocked, 0);

  // pr-gate --changed-files Cargo.lock WITHOUT --base-ref MUST fail closed even when HEAD^1 exists
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'host-only lock update']);
  const gatePathOnly = captureCli(['pr-gate', '--root', dir, '--changed-files', 'Cargo.lock']);
  assert.equal(gatePathOnly.json.affected_plugins.length, 5);
});

test('fail-closed fallback on malformed base Cargo.lock/pnpm-lock.yaml and real --pr-merge commit', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-l1-edge-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  buildSyntheticWorkspace(dir, { cargoLock: '[[package\nbroken toml', pnpmLock: 'not: valid: lock' });
  const badBaseSha = initGitRepo(dir);

  // Restore valid HEAD lockfiles so only baseRef is malformed -> MUST fail closed
  buildSyntheticWorkspace(dir);
  const validGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.equal(affectedPluginsForFiles(validGraph, ['Cargo.lock'], { baseRef: badBaseSha }).size, 5);
  assert.deepEqual(
    [...affectedPluginsForFiles(validGraph, ['pnpm-lock.yaml'], { baseRef: badBaseSha }).keys()].sort(),
    ['agistack.alpha', 'agistack.bot'],
  );

  // Real GitHub PR synthetic merge commit (--pr-merge: HEAD^1=base, HEAD^2=PR)
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'valid main base']);
  const mainBranch = git(dir, ['rev-parse', '--abbrev-ref', 'HEAD']);
  git(dir, ['checkout', '-q', '-b', 'pr-branch']);
  const lock0 = readFileSync(path.join(dir, 'Cargo.lock'), 'utf8');
  writeFileSync(
    path.join(dir, 'Cargo.lock'),
    lock0.replace(
      'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha"]',
      'name = "agistack-host"\nversion = "0.2.0"\ndependencies = ["agistack-alpha", "host-only-dep"]',
    ),
  );
  writeFileSync(
    path.join(dir, 'packages/plugin-contracts/src/generated/UiAssemblyDto.ts'),
    'export type UiAssemblyDto = { on_demand_views?: Array<string>, active_plugins: Array<string> };\n',
  );
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'pr host-only lock and pure type dto']);
  git(dir, ['checkout', '-q', mainBranch]);
  git(dir, ['merge', '--no-ff', '-q', 'pr-branch', '-m', 'Merge PR']);

  const mergeGate = evaluatePrGovernanceGate({ repoRoot: dir, prMerge: true });
  assert.equal(mergeGate.status, 'PR_GOVERNANCE_OK');
  assert.deepEqual(mergeGate.affected_plugins, []);
  assert.deepEqual(mergeGate.blockers, []);
});
