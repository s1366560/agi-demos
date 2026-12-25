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

function captureCli(argv) {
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
}

const VALID_CARGO_LOCK = [
  'version = 4',
  '[[package]]',
  'name = "agistack-host"',
  'version = "0.2.0"',
  'dependencies = ["agistack-alpha"]',
  '[[package]]',
  'name = "agistack-alpha"',
  'version = "0.3.0"',
  'dependencies = ["agistack-plugin-sdk"]',
  '[[package]]',
  'name = "agistack-beta"',
  'version = "0.3.0"',
  'dependencies = ["agistack-plugin-sdk"]',
  '[[package]]',
  'name = "agistack-plugin-sdk"',
  'version = "0.2.0"',
  'dependencies = ["serde 1.0.200"]',
  '[[package]]',
  'name = "agistack-browser-mcp"',
  'version = "0.2.0"',
  'dependencies = ["browser-net"]',
  '[[package]]',
  'name = "agistack-lsp-mcp"',
  'version = "0.2.0"',
  'dependencies = ["lsp-types"]',
  '[[package]]',
  'name = "serde"',
  'version = "1.0.200"',
  `checksum = "${'1'.repeat(64)}"`,
  'dependencies = ["serde_derive"]',
  '[[package]]',
  'name = "serde_derive"',
  'version = "1.0.200"',
  `checksum = "${'2'.repeat(64)}"`,
  '[[package]]',
  'name = "browser-net"',
  'version = "0.7.0"',
  `checksum = "${'3'.repeat(64)}"`,
  '[[package]]',
  'name = "lsp-types"',
  'version = "0.97.0"',
  `checksum = "${'4'.repeat(64)}"`,
  '[[package]]',
  'name = "host-only-dep"',
  'version = "1.0.0"',
  `checksum = "${'5'.repeat(64)}"`,
].join('\n');

const VALID_PNPM_LOCK = [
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
  '  plugins/agistack.alpha/ui:',
  '    dependencies:',
  "      '@agistack/plugin-contracts':",
  '        specifier: workspace:*',
  '        version: link:../../../packages/plugin-contracts',
  '      lucide-react:',
  '        specifier: ^0.511.0',
  '        version: 0.511.0(react@19.3.1)',
  '  plugins/agistack.beta/ui:',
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

function createWorkspace(dir, { cargoLock = VALID_CARGO_LOCK, pnpmLock = VALID_PNPM_LOCK } = {}) {
  const pkgState = (id, ver, sha) => ({
    kind: 'official',
    latest_stable_version: ver,
    latest_prerelease_version: null,
    exported_versions: [ver],
    source_sha: null,
    published_at: '2026-12-20T00:00:00Z',
    schema_version: '2.1',
    input_digest: null,
    content_digest: null,
    checksums_sha256: null,
    archive_sha256: sha.repeat(64),
    signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    trusted: true,
    corrupted: false,
    release_tag: `${id}@${ver}`,
    host_api: '^0.2.0',
  });

  const files = {
    'rust-toolchain.toml': '[toolchain]\nchannel = "1.100.1"\n',
    '.node-version': '26.15.1\n',
    'market/trusted-publishers.json': JSON.stringify({
      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
    }),
    'market/release-state.json': JSON.stringify({
      schema_version: 1,
      baseline_mode: 'stage4b_bootstrap',
      last_release_source_sha: null,
      generated_from_index_at: '2026-12-25T06:35:18Z',
      live_index_sha256: 'a'.repeat(64),
      trusted_publisher_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      packages: {
        'agistack.alpha': pkgState('agistack.alpha', '0.3.0', 'b'),
        'agistack.beta': pkgState('agistack.beta', '0.3.0', 'c'),
        'agistack.browser': pkgState('agistack.browser', '0.3.10', 'd'),
        'agistack.lsp': pkgState('agistack.lsp', '0.3.6', 'e'),
      },
    }, null, 2),
    'Cargo.toml': [
      '[workspace]',
      'members = ["apps/host", "apps/browser-mcp", "apps/lsp-mcp", "crates/plugin-sdk", "plugins/agistack.alpha/backend", "plugins/agistack.beta/backend"]',
      '[workspace.package]',
      'version = "0.2.0"',
    ].join('\n'),
    'apps/host/Cargo.toml': '[package]\nname = "agistack-host"\nversion = "0.2.0"\n',
    'apps/host/src/main.rs': 'fn main() {}\n',
    'apps/browser-mcp/Cargo.toml': '[package]\nname = "agistack-browser-mcp"\nversion = "0.2.0"\n[dependencies]\nbrowser-net = "0.7"\n',
    'apps/browser-mcp/src/main.rs': 'fn main() {}\n',
    'apps/lsp-mcp/Cargo.toml': '[package]\nname = "agistack-lsp-mcp"\nversion = "0.2.0"\n[dependencies]\nlsp-types = "0.97"\n',
    'apps/lsp-mcp/src/main.rs': 'fn main() {}\n',
    'crates/plugin-sdk/Cargo.toml': '[package]\nname = "agistack-plugin-sdk"\nversion = "0.2.0"\n[dependencies]\nserde = "1"\n',
    'crates/plugin-sdk/src/lib.rs': 'pub fn sdk() {}\n',
    'packages/plugin-bundler/package.json': JSON.stringify({ name: '@agistack/plugin-bundler', version: '0.2.0', devDependencies: { vite: '^6.3.5' } }),
    'packages/plugin-bundler/src/index.mjs': 'export function pluginPreset() {}\n',
    'packages/plugin-contracts/package.json': JSON.stringify({ name: '@agistack/plugin-contracts', version: '0.2.0', exports: { '.': { types: './src/index.ts' } } }),
    'packages/plugin-contracts/src/index.ts': 'export type Demo = { ok: boolean };\n',
    'plugins/agistack.alpha/agistack-plugin.toml': 'schema_version = "2.1"\nid = "agistack.alpha"\nname = "Alpha"\nversion = "0.3.0"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "wasm_module"\nentry = "backend/plugin.wasm"\n[assets]\nui_dir = "ui"\n',
    'plugins/agistack.alpha/backend/Cargo.toml': '[package]\nname = "agistack-alpha"\nversion = "0.3.0"\n[dependencies]\nagistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }\n',
    'plugins/agistack.alpha/backend/src/lib.rs': 'pub fn run() -> u32 { 1 }\n',
    'plugins/agistack.alpha/ui/package.json': JSON.stringify({ name: '@agistack/alpha-ui', version: '0.3.0', dependencies: { '@agistack/plugin-contracts': 'workspace:*', 'lucide-react': '^0.511.0' } }),
    'plugins/agistack.alpha/ui/src/index.tsx': 'export const App = () => null;\n',
    'plugins/agistack.beta/agistack-plugin.toml': 'schema_version = "2.1"\nid = "agistack.beta"\nname = "Beta"\nversion = "0.3.0"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "wasm_module"\nentry = "backend/plugin.wasm"\n[assets]\nui_dir = "ui"\n',
    'plugins/agistack.beta/backend/Cargo.toml': '[package]\nname = "agistack-beta"\nversion = "0.3.0"\n[dependencies]\nagistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }\n',
    'plugins/agistack.beta/backend/src/lib.rs': 'pub fn run() -> u32 { 2 }\n',
    'plugins/agistack.beta/ui/package.json': JSON.stringify({ name: '@agistack/beta-ui', version: '0.3.0', dependencies: { '@agistack/plugin-contracts': 'workspace:*' } }),
    'plugins/agistack.beta/ui/src/index.tsx': 'export const BetaApp = () => null;\n',
    'plugins/agistack.browser/agistack-plugin.toml': 'schema_version = "2.1"\nid = "agistack.browser"\nname = "Browser"\nversion = "0.3.10"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "mcp"\n[[runtime.mcp_servers]]\nname = "browser"\nprogram = "agistack-browser-mcp"\n',
    'plugins/agistack.lsp/agistack-plugin.toml': 'schema_version = "2.1"\nid = "agistack.lsp"\nname = "LSP"\nversion = "0.3.6"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "mcp"\n[[runtime.mcp_servers]]\nname = "lsp"\nprogram = "agistack-lsp-mcp"\n',
  };
  if (cargoLock !== null) files['Cargo.lock'] = cargoLock;
  if (pnpmLock !== null) files['pnpm-lock.yaml'] = pnpmLock;
  writeFiles(dir, files);
}

const ALL_CARGO_PLUGINS = ['agistack.alpha', 'agistack.beta', 'agistack.browser', 'agistack.lsp'];
const ALL_UI_PLUGINS = ['agistack.alpha', 'agistack.beta'];

test('Cargo.lock HEAD missing, unparseable, headerless, or truncated fails closed on all affected plugins while preserving positive controls', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-cargo-head-fc-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  createWorkspace(dir);
  const baseSha = initGitRepo(dir);
  const validGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));

  // Positive control 1: host-only Cargo.lock edit -> 0 affected
  writeFileSync(
    path.join(dir, 'Cargo.lock'),
    VALID_CARGO_LOCK.replace('dependencies = ["agistack-alpha"]', 'dependencies = ["agistack-alpha", "host-only-dep"]'),
  );
  assert.equal(
    affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['Cargo.lock'], { baseRef: baseSha }).size,
    0,
  );

  // Positive control 2: real linked dep bump (browser-net) -> strictly agistack.browser
  writeFileSync(path.join(dir, 'Cargo.lock'), VALID_CARGO_LOCK.replace('version = "0.7.0"', 'version = "0.7.1"'));
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['Cargo.lock'], { baseRef: baseSha }).keys()],
    ['agistack.browser'],
  );

  // 1) HEAD Cargo.lock deleted/missing -> ALL 4 Cargo plugins MUST be flagged (never 0!)
  unlinkSync(path.join(dir, 'Cargo.lock'));
  const missingHeadGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(missingHeadGraph, ['Cargo.lock'], { baseRef: baseSha }).keys()].sort(),
    ALL_CARGO_PLUGINS,
  );
  assert.notEqual(
    missingHeadGraph.nodes.get('agistack.alpha').contentDigest,
    validGraph.nodes.get('agistack.alpha').contentDigest,
  );
  const missingHeadPlan = captureCli(['plan', '--root', dir, '--base-ref', baseSha]);
  assert.equal(missingHeadPlan.code, 1);
  assert.equal(missingHeadPlan.json.status, 'BLOCKED');
  const missingHeadGate = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha });
  assert.deepEqual(missingHeadGate.affected_plugins, ALL_CARGO_PLUGINS);

  // 2) HEAD Cargo.lock unparseable TOML -> ALL 4 Cargo plugins flagged (never 0!)
  writeFileSync(path.join(dir, 'Cargo.lock'), '[[package\nbroken toml');
  const corruptHeadGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(corruptHeadGraph, ['Cargo.lock'], { baseRef: baseSha }).keys()].sort(),
    ALL_CARGO_PLUGINS,
  );
  const corruptHeadPlan = captureCli(['plan', '--root', dir, '--base-ref', baseSha]);
  assert.equal(corruptHeadPlan.code, 1);
  assert.equal(corruptHeadPlan.json.status, 'BLOCKED');

  // 3) HEAD Cargo.lock valid TOML but missing `version` header -> ALL 4 Cargo plugins flagged
  writeFileSync(path.join(dir, 'Cargo.lock'), VALID_CARGO_LOCK.replace('version = 4\n', ''));
  const noVerGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(noVerGraph, ['Cargo.lock'], { baseRef: baseSha }).keys()].sort(),
    ALL_CARGO_PLUGINS,
  );

  // 4) HEAD Cargo.lock truncated (has version=4 + agistack-host only; drops plugin crates) -> ALL 4 Cargo plugins flagged
  writeFileSync(path.join(dir, 'Cargo.lock'), 'version = 4\n[[package]]\nname = "agistack-host"\nversion = "0.2.0"\n');
  const truncHeadGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(truncHeadGraph, ['Cargo.lock'], { baseRef: baseSha }).keys()].sort(),
    ALL_CARGO_PLUGINS,
  );

  // 5) HEAD Cargo.lock drops transitive external dep (serde_derive) -> alpha & beta MUST be flagged
  const missingTransitive = VALID_CARGO_LOCK.replace(
    '[[package]]\nname = "serde_derive"\nversion = "1.0.200"\nchecksum = "' + '2'.repeat(64) + '"\n',
    '',
  );
  writeFileSync(path.join(dir, 'Cargo.lock'), missingTransitive);
  const missingTransGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(missingTransGraph, ['Cargo.lock'], { baseRef: baseSha }).keys()].sort(),
    ['agistack.alpha', 'agistack.beta'],
  );
});

test('Cargo.lock missing at base or incomplete on both base and HEAD still fails closed (never compares incomplete equal)', (t) => {
  const dir1 = mkdtempSync(path.join(tmpdir(), 'gov-cargo-base-missing-'));
  t.after(() => rmSync(dir1, { recursive: true, force: true }));
  createWorkspace(dir1, { cargoLock: null });
  const baseMissingSha = initGitRepo(dir1);
  writeFileSync(path.join(dir1, 'Cargo.lock'), VALID_CARGO_LOCK);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir1, loadWorkspaceInventory(dir1)), ['Cargo.lock'], { baseRef: baseMissingSha }).keys()].sort(),
    ALL_CARGO_PLUGINS,
  );

  // Both base and HEAD identically truncated (missing serde_derive) -> MUST STILL flag alpha & beta!
  const dir2 = mkdtempSync(path.join(tmpdir(), 'gov-cargo-both-trunc-'));
  t.after(() => rmSync(dir2, { recursive: true, force: true }));
  const truncatedLock = VALID_CARGO_LOCK.replace(
    '[[package]]\nname = "serde_derive"\nversion = "1.0.200"\nchecksum = "' + '2'.repeat(64) + '"\n',
    '',
  );
  createWorkspace(dir2, { cargoLock: truncatedLock });
  const baseTruncSha = initGitRepo(dir2);
  writeFileSync(
    path.join(dir2, 'Cargo.lock'),
    truncatedLock.replace('dependencies = ["agistack-alpha"]', 'dependencies = ["agistack-alpha", "host-only-dep"]'),
  );
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir2, loadWorkspaceInventory(dir2)), ['Cargo.lock'], { baseRef: baseTruncSha }).keys()].sort(),
    ['agistack.alpha', 'agistack.beta'],
  );
});

test('pnpm-lock.yaml missing, unparseable, headerless, or truncated on HEAD, base, or both fails closed while preserving positive controls', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-pnpm-fc-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  createWorkspace(dir);
  const baseSha = initGitRepo(dir);

  // Positive control 1: apps/web-only pnpm-lock.yaml edit -> 0 UI plugins affected
  writeFileSync(
    path.join(dir, 'pnpm-lock.yaml'),
    VALID_PNPM_LOCK.replace('sha512-webV1==', 'sha512-webV2=='),
  );
  assert.equal(
    affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).size,
    0,
  );

  // Positive control 2: lucide-react change -> strictly agistack.alpha
  writeFileSync(
    path.join(dir, 'pnpm-lock.yaml'),
    VALID_PNPM_LOCK.replace('sha512-lucideV1==', 'sha512-lucideV2=='),
  );
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()],
    ['agistack.alpha'],
  );

  // 1) HEAD pnpm-lock.yaml deleted/missing -> ALL UI plugins flagged, plan NOT NO_CHANGES
  unlinkSync(path.join(dir, 'pnpm-lock.yaml'));
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()].sort(),
    ALL_UI_PLUGINS,
  );
  const missingPnpmPlan = captureCli(['plan', '--root', dir, '--base-ref', baseSha]);
  assert.equal(missingPnpmPlan.json.summary.publish, 2);

  // 2) HEAD pnpm-lock.yaml missing lockfileVersion header -> ALL UI plugins flagged
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), VALID_PNPM_LOCK.replace("lockfileVersion: '9.0'\n", ''));
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()].sort(),
    ALL_UI_PLUGINS,
  );

  // 3) HEAD pnpm-lock.yaml truncated (drops snapshots: section) -> ALL UI plugins flagged
  const noSnapshots = VALID_PNPM_LOCK.split('snapshots:')[0];
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), noSnapshots);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()].sort(),
    ALL_UI_PLUGINS,
  );

  // 4) HEAD pnpm-lock.yaml drops packages/plugin-bundler importer -> ALL UI plugins flagged
  const noBundler = VALID_PNPM_LOCK.replace(
    /  packages\/plugin-bundler:[\s\S]*?(?=  packages\/plugin-contracts:)/,
    '',
  );
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), noBundler);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()].sort(),
    ALL_UI_PLUGINS,
  );

  // 5) HEAD pnpm-lock.yaml drops lucide-react resolution in packages: -> agistack.alpha MUST be flagged
  const noLucidePkg = VALID_PNPM_LOCK.replace(
    '  lucide-react@0.511.0:\n    resolution: {integrity: sha512-lucideV1==}\n',
    '',
  );
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), noLucidePkg);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()],
    ['agistack.alpha'],
  );

  // 6) Both base and HEAD identically missing lucide-react resolution -> MUST STILL fail closed on agistack.alpha!
  const dirBoth = mkdtempSync(path.join(tmpdir(), 'gov-pnpm-both-trunc-'));
  t.after(() => rmSync(dirBoth, { recursive: true, force: true }));
  createWorkspace(dirBoth, { pnpmLock: noLucidePkg });
  const bothBaseSha = initGitRepo(dirBoth);
  writeFileSync(path.join(dirBoth, 'pnpm-lock.yaml'), noLucidePkg.replace('sha512-webV1==', 'sha512-webV2=='));
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dirBoth, loadWorkspaceInventory(dirBoth)), ['pnpm-lock.yaml'], { baseRef: bothBaseSha }).keys()],
    ['agistack.alpha'],
  );

  // 7) Base pnpm-lock.yaml missing -> ALL UI plugins flagged
  const dirBaseMissing = mkdtempSync(path.join(tmpdir(), 'gov-pnpm-base-missing-'));
  t.after(() => rmSync(dirBaseMissing, { recursive: true, force: true }));
  createWorkspace(dirBaseMissing, { pnpmLock: null });
  const pnpmBaseMissingSha = initGitRepo(dirBaseMissing);
  writeFileSync(path.join(dirBaseMissing, 'pnpm-lock.yaml'), VALID_PNPM_LOCK);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dirBaseMissing, loadWorkspaceInventory(dirBaseMissing)), ['pnpm-lock.yaml'], { baseRef: pnpmBaseMissingSha }).keys()].sort(),
    ALL_UI_PLUGINS,
  );

  // 8) Codex P2: importer dependency declaring specifier without resolved version on HEAD or both sides MUST fail closed
  const unresolvedDep = VALID_PNPM_LOCK.replace(
    '      lucide-react:\n        specifier: ^0.511.0\n        version: 0.511.0(react@19.3.1)',
    '      lucide-react:\n        specifier: ^0.511.0\n        version: 0.511.0(react@19.3.1)\n      unpinned-helper:\n        specifier: ^1.0.0',
  );
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), unresolvedDep);
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dir, loadWorkspaceInventory(dir)), ['pnpm-lock.yaml'], { baseRef: baseSha }).keys()],
    ['agistack.alpha'],
  );

  const dirBothUnresolved = mkdtempSync(path.join(tmpdir(), 'gov-pnpm-both-unresolved-'));
  t.after(() => rmSync(dirBothUnresolved, { recursive: true, force: true }));
  createWorkspace(dirBothUnresolved, { pnpmLock: unresolvedDep });
  const unresolvedBaseSha = initGitRepo(dirBothUnresolved);
  writeFileSync(path.join(dirBothUnresolved, 'pnpm-lock.yaml'), unresolvedDep.replace('sha512-webV1==', 'sha512-webV2=='));
  assert.deepEqual(
    [...affectedPluginsForFiles(resolvePluginGraph(dirBothUnresolved, loadWorkspaceInventory(dirBothUnresolved)), ['pnpm-lock.yaml'], { baseRef: unresolvedBaseSha }).keys()],
    ['agistack.alpha'],
  );
});
