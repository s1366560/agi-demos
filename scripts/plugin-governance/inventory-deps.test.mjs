import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { loadWorkspaceInventory } from './inventory.mjs';
import {
  MULTI_PLATFORM_TARGETS,
  affectedPluginsForFiles,
  resolvePluginGraph,
} from './dependency-graph.mjs';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');

test('loadWorkspaceInventory discovers all 24 official plugins and 4 curated packages on real repo', () => {
  const inv = loadWorkspaceInventory(REPO_ROOT);
  assert.equal(inv.officialPlugins.length, 24);
  assert.equal(inv.curatedPlugins.length, 4);
  assert.equal(inv.toolchain.rustChannel, '1.100.1');
  assert.equal(inv.toolchain.nodeVersion, '26.15.1');
  assert.equal(inv.toolchain.hostApiVersion, '0.2.0');
  assert.deepEqual(inv.trustedPublisherKeyIds, ['59bd41e38fbcfd96a988853575e5a3e8']);

  const agent = inv.byId.get('agistack.agent-runtime');
  assert.equal(agent.kind, 'wasm_module');
  assert.equal(agent.hasUi, true);
  assert.deepEqual(agent.versionParityErrors, []);

  const browser = inv.byId.get('agistack.browser');
  assert.equal(browser.kind, 'mcp');
  assert.deepEqual(browser.mcpPrograms, ['agistack-browser-mcp']);
  assert.equal(browser.hasUi, true);

  const jsonTools = inv.byId.get('agistack-plugin-json-tools');
  assert.equal(jsonTools.origin, 'curated');
  assert.deepEqual(jsonTools.exportedVersions, ['2.0.0', '2.0.1']);
});

test('resolvePluginGraph matches exact real-repo wasm32 and native MCP workspace dependency matrix', () => {
  const inv = loadWorkspaceInventory(REPO_ROOT);
  const graph = resolvePluginGraph(REPO_ROOT, inv);

  // Verify exact blast radius for shared crates measured during audit:
  // 1) Guest SDK/transport code affects only the 22 wasm_module plugins (not native MCP browser/lsp)
  const sdkImpact = affectedPluginsForFiles(graph, ['crates/plugin-sdk/src/lib.rs']);
  assert.equal(sdkImpact.size, 22);
  assert.equal(sdkImpact.has('agistack.browser'), false);
  assert.equal(sdkImpact.has('agistack.lsp'), false);
  assert.equal(sdkImpact.has('agistack.agent-runtime'), true);

  // 2) Manifest serialization (PluginManifestV2 -> agistack-plugin.json) affects ALL 28 packages including browser & lsp
  const manifestImpact = affectedPluginsForFiles(graph, ['crates/plugin-abi/src/manifest.rs']);
  assert.equal(manifestImpact.size, 28);
  assert.equal(manifestImpact.has('agistack.browser'), true);
  assert.equal(manifestImpact.has('agistack.lsp'), true);
  assert.equal(manifestImpact.has('agistack.agent-runtime'), true);
  const manifestSubImpact = affectedPluginsForFiles(graph, ['crates/plugin-abi/src/manifest/execution.rs']);
  assert.equal(manifestSubImpact.size, 28);
  assert.equal(manifestSubImpact.has('agistack.browser'), true);
  assert.equal(manifestSubImpact.has('agistack.lsp'), true);

  const bundlerImpact = affectedPluginsForFiles(graph, ['packages/plugin-bundler/src/index.mjs']);
  assert.equal(bundlerImpact.size, 18);
  assert.equal(bundlerImpact.has('agistack.browser'), true);
  assert.equal(bundlerImpact.has('agistack.lsp'), false);

  const coreImpact = affectedPluginsForFiles(graph, ['crates/core/src/lib.rs']);
  assert.deepEqual(
    [...coreImpact.keys()].sort(),
    ['agistack.browser', 'agistack.llm-router', 'agistack.lsp', 'agistack.ptc-wasm', 'agistack.subagent-team'],
  );

  const agentContractsImpact = affectedPluginsForFiles(graph, ['plugins/agistack.agent-runtime/contracts/src/lib.rs']);
  assert.deepEqual(
    [...agentContractsImpact.keys()].sort(),
    [
      'agistack.agent-runtime',
      'agistack.deliverables',
      'agistack.memory-graph',
      'agistack.orchestration',
      'agistack.plan-todo',
      'agistack.ptc-wasm',
      'agistack.subagent-team',
      'agistack.workflows',
    ],
  );

  // Unrelated crates and test-only files (including Rust #[cfg(test)] tests.rs / *_tests.rs modules) must have zero plugin blast radius
  assert.equal(affectedPluginsForFiles(graph, ['apps/operator/src/main.rs']).size, 0);
  assert.equal(affectedPluginsForFiles(graph, ['crates/storage-pg/src/lib.rs']).size, 0);
  assert.equal(affectedPluginsForFiles(graph, ['plugins/agistack.agent-runtime/tests/e2e.mjs']).size, 0);
  assert.equal(affectedPluginsForFiles(graph, ['plugins/agistack.agent-runtime/ui/src/App.test.tsx']).size, 0);
  assert.equal(affectedPluginsForFiles(graph, ['crates/plugin-sdk/src/guest/tests.rs']).size, 0);
  assert.equal(affectedPluginsForFiles(graph, ['crates/plugin-abi/src/manifest_tests.rs']).size, 0);

  // Path-only Cargo.lock change conservatively flags plugins with Cargo lock subgraphs
  const lockImpact = affectedPluginsForFiles(graph, ['Cargo.lock']);
  assert.equal(lockImpact.size, 24);
  assert.equal(lockImpact.has('agistack.agent-runtime'), true);
  assert.equal(lockImpact.has('agistack.browser'), true);

  // Multi-platform MCP plugins declare all 6 native platform targets
  assert.deepEqual(graph.nodes.get('agistack.browser').targetVariants, [...MULTI_PLATFORM_TARGETS]);
  assert.deepEqual(graph.nodes.get('agistack.lsp').targetVariants, [...MULTI_PLATFORM_TARGETS]);
  assert.deepEqual(graph.nodes.get('agistack.agent-runtime').targetVariants, ['portable']);

  // Cross-check static workspace crate closure against real cargo tree for representative plugins
  const treeOut = execFileSync(
    'cargo',
    ['tree', '--locked', '-p', 'agistack-subagent-team-plugin', '--no-default-features', '--target', 'wasm32-unknown-unknown', '-e', 'normal', '--prefix', 'none'],
    { cwd: REPO_ROOT, encoding: 'utf8' },
  );
  const cargoWsDirs = new Set();
  for (const line of treeOut.split(/\r?\n/)) {
    for (const m of line.matchAll(/\(([^)]+)\)/g)) {
      if (!path.isAbsolute(m[1])) continue;
      const rel = path.relative(REPO_ROOT, m[1]).split(path.sep).join('/');
      if (!rel.startsWith('..') && rel !== 'plugins/agistack.subagent-team/backend') {
        cargoWsDirs.add(rel);
      }
    }
  }
  const graphWsDirs = new Set(graph.nodes.get('agistack.subagent-team').workspaceCrateDirs);
  assert.deepEqual([...graphWsDirs].sort(), [...cargoWsDirs].sort());
});

test('input_digest ignores non-packaged tests and unrelated Cargo.lock entries, but reacts to linked lock entries', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-graph-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const write = (rel, content) => {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  };

  write('rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write('.node-version', '26.15.1\n');
  write('market/trusted-publishers.json', JSON.stringify({
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
  }));
  write('Cargo.toml', [
    '[workspace]',
    'members = ["crates/plugin-sdk", "plugins/agistack.alpha/backend", "apps/unrelated"]',
    '[workspace.package]',
    'version = "0.2.0"',
    '[profile.release]',
    'opt-level = "z"',
  ].join('\n'));
  write('crates/plugin-sdk/Cargo.toml', '[package]\nname = "agistack-plugin-sdk"\nversion = "0.2.0"\n[dependencies]\nserde = "1"\n');
  write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk() {}\n');
  write('apps/unrelated/Cargo.toml', '[package]\nname = "agistack-unrelated"\nversion = "0.2.0"\n[dependencies]\nkube = "1"\n');
  write('apps/unrelated/src/main.rs', 'fn main() {}\n');
  write('plugins/agistack.alpha/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.alpha"',
    'name = "Alpha"',
    'version = "0.3.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "wasm_module"',
    'entry = "backend/plugin.wasm"',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/Cargo.toml', [
    '[package]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    '[dependencies]',
    'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');
  write('plugins/agistack.alpha/tests/smoke.mjs', '// test v1\n');
  const lockBase = (kubeVer, serdeVer) => [
    'version = 4',
    '[[package]]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    'dependencies = ["agistack-plugin-sdk"]',
    '[[package]]',
    'name = "agistack-plugin-sdk"',
    'version = "0.2.0"',
    'dependencies = ["serde"]',
    '[[package]]',
    'name = "agistack-unrelated"',
    'version = "0.2.0"',
    'dependencies = ["kube"]',
    '[[package]]',
    'name = "serde"',
    `version = "${serdeVer}"`,
    `checksum = "${'1'.repeat(64)}"`,
    '[[package]]',
    'name = "kube"',
    `version = "${kubeVer}"`,
    `checksum = "${'2'.repeat(64)}"`,
  ].join('\n');
  write('Cargo.lock', lockBase('1.0.0', '1.0.200'));

  const digest0 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha').inputDigest;

  // Edit test files (JS + Rust #[cfg(test)] tests.rs / *_tests.rs) + unrelated Cargo.lock package: inputDigest MUST stay identical!
  write('plugins/agistack.alpha/tests/smoke.mjs', '// test v2\n');
  write('crates/plugin-sdk/src/guest/tests.rs', '#[test] fn t() {}\n');
  write('crates/plugin-sdk/src/sdk_tests.rs', '#[test] fn t2() {}\n');
  write('Cargo.lock', lockBase('1.0.1', '1.0.200'));
  const digest1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha').inputDigest;
  assert.equal(digest1, digest0);

  // Edit linked external crate serde in Cargo.lock: inputDigest MUST change!
  write('Cargo.lock', lockBase('1.0.1', '1.0.201'));
  const digest2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha').inputDigest;
  assert.notEqual(digest2, digest0);

  // Non-UTF-8 binary asset change (0x80 -> 0x81) MUST change BOTH inputDigest and contentDigest
  const binPath = path.join(dir, 'plugins/agistack.alpha/docs/asset.bin');
  mkdirSync(path.dirname(binPath), { recursive: true });
  writeFileSync(binPath, Buffer.from([0x80, 0x01, 0xfe]));
  const binNode1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  writeFileSync(binPath, Buffer.from([0x81, 0x01, 0xfe]));
  const binNode2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(binNode2.inputDigest, binNode1.inputDigest);
  assert.notEqual(binNode2.contentDigest, binNode1.contentDigest);

  // Packaged assets under docs/tests/ or docs/__tests__/ are staged by project.rs stage_assets and MUST affect digests + changed-file impact
  write('plugins/agistack.alpha/docs/tests/example.json', '{"v":1}\n');
  write('plugins/agistack.alpha/docs/__tests__/spec.json', '{"s":1}\n');
  const assetGraph1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const assetNode1 = assetGraph1.nodes.get('agistack.alpha');
  write('plugins/agistack.alpha/docs/tests/example.json', '{"v":2}\n');
  const assetNode2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(assetNode2.contentDigest, assetNode1.contentDigest);
  write('plugins/agistack.alpha/docs/__tests__/spec.json', '{"s":2}\n');
  const assetNode3 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(assetNode3.contentDigest, assetNode2.contentDigest);
  assert.equal(affectedPluginsForFiles(assetGraph1, ['plugins/agistack.alpha/docs/tests/example.json']).has('agistack.alpha'), true);
  assert.equal(affectedPluginsForFiles(assetGraph1, ['plugins/agistack.alpha/docs/__tests__/spec.json']).has('agistack.alpha'), true);

  // Workspace crate switching between two retained external versions in Cargo.lock MUST change contentDigest
  const dualSerdeLock = (sdkSerdeSpec) => [
    'version = 4',
    '[[package]]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    'dependencies = ["agistack-plugin-sdk"]',
    '[[package]]',
    'name = "agistack-plugin-sdk"',
    'version = "0.2.0"',
    `dependencies = ["${sdkSerdeSpec}"]`,
    '[[package]]',
    'name = "agistack-unrelated"',
    'version = "0.2.0"',
    'dependencies = ["serde 1.0.200", "serde 2.0.0"]',
    '[[package]]',
    'name = "serde"',
    'version = "1.0.200"',
    `checksum = "${'1'.repeat(64)}"`,
    '[[package]]',
    'name = "serde"',
    'version = "2.0.0"',
    `checksum = "${'3'.repeat(64)}"`,
  ].join('\n');
  write('Cargo.lock', dualSerdeLock('serde 1.0.200'));
  const edge1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  write('Cargo.lock', dualSerdeLock('serde 2.0.0'));
  const edge2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(edge2.contentDigest, edge1.contentDigest);
  assert.notEqual(edge2.inputDigest, edge1.inputDigest);

  // Git-sourced Cargo dependency updating only its source commit revision (no checksum) MUST change contentDigest
  const gitDepLock = (rev) => [
    'version = 4',
    '[[package]]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    'dependencies = ["agistack-plugin-sdk"]',
    '[[package]]',
    'name = "agistack-plugin-sdk"',
    'version = "0.2.0"',
    'dependencies = ["serde"]',
    '[[package]]',
    'name = "serde"',
    'version = "1.0.200"',
    `source = "git+https://github.com/serde-rs/serde#${rev}"`,
  ].join('\n');
  write('Cargo.lock', gitDepLock('1'.repeat(40)));
  const gitNode1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  write('Cargo.lock', gitDepLock('2'.repeat(40)));
  const gitNode2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(gitNode2.contentDigest, gitNode1.contentDigest);
  assert.notEqual(gitNode2.inputDigest, gitNode1.inputDigest);
});

test('uiLockSubgraph captures resolved non-external pnpm UI dependencies and detects pnpm-lock.yaml changes in digests', (t) => {
  // 1) Verify real repository resolved UI subgraphs
  const realInv = loadWorkspaceInventory(REPO_ROOT);
  const realGraph = resolvePluginGraph(REPO_ROOT, realInv);
  const agentNode = realGraph.nodes.get('agistack.agent-runtime');
  const devWsNode = realGraph.nodes.get('agistack.dev-workspace');
  const lspNode = realGraph.nodes.get('agistack.lsp');

  assert.ok(Array.isArray(agentNode.uiLockSubgraph));
  assert.ok(agentNode.uiLockSubgraph.some((e) => e.name === 'lucide-react'));
  assert.equal(agentNode.uiLockSubgraph.some((e) => e.name === '@xterm/xterm'), false);
  assert.equal(agentNode.uiLockSubgraph.some((e) => e.name === 'react'), false);
  assert.ok(devWsNode.uiLockSubgraph.some((e) => e.name === '@xterm/xterm'));
  assert.ok(devWsNode.uiLockSubgraph.some((e) => e.name === '@xterm/addon-fit'));
  assert.deepEqual(lspNode.uiLockSubgraph, []);

  // 2) Synthetic workspace: changing bundled lucide-react in pnpm-lock.yaml MUST change inputDigest/contentDigest,
  // while changing unrelated vitest or externalized react MUST NOT.
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-pnpm-lock-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel, content) => {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  };

  write('rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write('.node-version', '26.15.1\n');
  write('market/trusted-publishers.json', JSON.stringify({
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
  }));
  write('Cargo.toml', '[workspace]\nmembers = ["plugins/agistack.alpha/backend"]\n[workspace.package]\nversion = "0.2.0"\n');
  write('plugins/agistack.alpha/agistack-plugin.toml', [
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
  ].join('\n'));
  write('plugins/agistack.alpha/backend/Cargo.toml', '[package]\nname = "agistack-alpha"\nversion = "0.3.0"\n');
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');
  write('plugins/agistack.alpha/ui/package.json', JSON.stringify({
    name: '@agistack/alpha-ui',
    version: '0.3.0',
    dependencies: { '@agistack/plugin-ui-sdk': 'workspace:*', 'lucide-react': '^0.511.0' },
  }, null, 2));
  write('plugins/agistack.alpha/ui/src/index.tsx', 'export const App = () => null;\n');
  write('packages/plugin-bundler/src/index.mjs', 'export function pluginPreset() {}\n');

  const pnpmLock = ({ lucideVer, lucideIntegrity, vitestVer, reactVer }) => [
    "lockfileVersion: '9.0'",
    'importers:',
    '  packages/plugin-bundler:',
    '    dependencies:',
    '      postcss:',
    '        specifier: ^8.5.0',
    '        version: 8.5.34',
    '  plugins/agistack.alpha/ui:',
    '    dependencies:',
    "      '@agistack/plugin-ui-sdk':",
    '        specifier: workspace:*',
    '        version: link:../../../packages/plugin-ui-sdk',
    '      lucide-react:',
    '        specifier: ^0.511.0',
    `        version: ${lucideVer}(react@${reactVer})`,
    '    devDependencies:',
    '      vitest:',
    '        specifier: ^3.1.4',
    `        version: ${vitestVer}`,
    'packages:',
    `  lucide-react@${lucideVer}:`,
    `    resolution: {integrity: ${lucideIntegrity}}`,
    '  postcss@8.5.34:',
    '    resolution: {integrity: sha512-postcssAAA==}',
    `  react@${reactVer}:`,
    '    resolution: {integrity: sha512-reactAAA==}',
    `  vitest@${vitestVer}:`,
    '    resolution: {integrity: sha512-vitestAAA==}',
    'snapshots:',
    `  lucide-react@${lucideVer}(react@${reactVer}):`,
    '    dependencies:',
    `      react: ${reactVer}`,
    '  postcss@8.5.34: {}',
    `  react@${reactVer}: {}`,
    `  vitest@${vitestVer}: {}`,
  ].join('\n');

  write('pnpm-lock.yaml', pnpmLock({
    lucideVer: '0.511.0', lucideIntegrity: 'sha512-lucideV1==', vitestVer: '3.2.7', reactVer: '19.3.1',
  }));
  const node0 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');

  // Unrelated vitest bump + externalized react peer version bump: contentDigest MUST stay identical
  write('pnpm-lock.yaml', pnpmLock({
    lucideVer: '0.511.0', lucideIntegrity: 'sha512-lucideV1==', vitestVer: '3.2.8', reactVer: '19.3.2',
  }));
  const node1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.equal(node1.contentDigest, node0.contentDigest);

  // Bundled lucide-react version bump: contentDigest AND inputDigest MUST change
  write('pnpm-lock.yaml', pnpmLock({
    lucideVer: '0.512.0', lucideIntegrity: 'sha512-lucideV2==', vitestVer: '3.2.8', reactVer: '19.3.2',
  }));
  const node2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node2.contentDigest, node0.contentDigest);
  assert.notEqual(node2.inputDigest, node0.inputDigest);

  // Transitive dependency edge swap (a->c@1, b->c@2 swapped to a->c@2, b->c@1) MUST change contentDigest
  const pnpmEdgeSwap = (aDepC, bDepC) => [
    "lockfileVersion: '9.0'",
    'importers:',
    '  plugins/agistack.alpha/ui:',
    '    dependencies:',
    '      pkg-a:',
    '        specifier: ^1.0.0',
    '        version: 1.0.0',
    '      pkg-b:',
    '        specifier: ^1.0.0',
    '        version: 1.0.0',
    'packages:',
    '  pkg-a@1.0.0:',
    '    resolution: {integrity: sha512-a==}',
    '  pkg-b@1.0.0:',
    '    resolution: {integrity: sha512-b==}',
    '  pkg-c@1.0.0:',
    '    resolution: {integrity: sha512-c1==}',
    '  pkg-c@2.0.0:',
    '    resolution: {integrity: sha512-c2==}',
    'snapshots:',
    '  pkg-a@1.0.0:',
    '    dependencies:',
    `      pkg-c: ${aDepC}`,
    '  pkg-b@1.0.0:',
    '    dependencies:',
    `      pkg-c: ${bDepC}`,
    '  pkg-c@1.0.0: {}',
    '  pkg-c@2.0.0: {}',
  ].join('\n');

  write('pnpm-lock.yaml', pnpmEdgeSwap('1.0.0', '2.0.0'));
  const swap1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  write('pnpm-lock.yaml', pnpmEdgeSwap('2.0.0', '1.0.0'));
  const swap2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(swap2.contentDigest, swap1.contentDigest);
  assert.notEqual(swap2.inputDigest, swap1.inputDigest);
});

test('resolvePluginGraph unifies Cargo features across dependency paths before traversal', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-cargo-unify-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel, content) => {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  };

  write('rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write('.node-version', '26.15.1\n');
  write('market/trusted-publishers.json', JSON.stringify({
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
  }));
  write('Cargo.toml', [
    '[workspace]',
    'members = ["crates/path-left", "crates/path-right", "crates/shared", "crates/leaf", "crates/extra", "plugins/agistack.alpha/backend"]',
    '[workspace.package]',
    'version = "0.2.0"',
  ].join('\n'));
  write('crates/extra/Cargo.toml', '[package]\nname = "extra"\nversion = "0.2.0"\n');
  write('crates/extra/src/lib.rs', 'pub fn extra() -> u32 { 1 }\n');
  write('crates/leaf/Cargo.toml', [
    '[package]',
    'name = "leaf"',
    'version = "0.2.0"',
    '[features]',
    'y = ["dep:extra"]',
    '[dependencies]',
    'extra = { path = "../extra", optional = true }',
  ].join('\n'));
  write('crates/leaf/src/lib.rs', 'pub fn leaf() {}\n');
  write('crates/shared/Cargo.toml', [
    '[package]',
    'name = "shared"',
    'version = "0.2.0"',
    '[features]',
    'left = ["dep:leaf"]',
    'right = ["leaf?/y"]',
    '[dependencies]',
    'leaf = { path = "../leaf", optional = true }',
  ].join('\n'));
  write('crates/shared/src/lib.rs', 'pub fn shared() {}\n');
  write('crates/path-left/Cargo.toml', [
    '[package]',
    'name = "path-left"',
    'version = "0.2.0"',
    '[dependencies]',
    'shared = { path = "../shared", features = ["left"] }',
  ].join('\n'));
  write('crates/path-left/src/lib.rs', 'pub fn left() {}\n');
  write('crates/path-right/Cargo.toml', [
    '[package]',
    'name = "path-right"',
    'version = "0.2.0"',
    '[dependencies]',
    'shared = { path = "../shared", features = ["right"] }',
  ].join('\n'));
  write('crates/path-right/src/lib.rs', 'pub fn right() {}\n');
  write('plugins/agistack.alpha/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.alpha"',
    'name = "Alpha"',
    'version = "0.3.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "wasm_module"',
    'entry = "backend/plugin.wasm"',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/Cargo.toml', [
    '[package]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    '[dependencies]',
    'path-left = { path = "../../../crates/path-left" }',
    'path-right = { path = "../../../crates/path-right" }',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');

  const graph1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const node1 = graph1.nodes.get('agistack.alpha');
  assert.ok(
    node1.workspaceCrateDirs.includes('crates/extra'),
    `Expected unified features to include crates/extra, got: ${JSON.stringify(node1.workspaceCrateDirs)}`,
  );
  assert.equal(affectedPluginsForFiles(graph1, ['crates/extra/src/lib.rs']).has('agistack.alpha'), true);

  write('crates/extra/src/lib.rs', 'pub fn extra() -> u32 { 2 }\n');
  const node2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node2.contentDigest, node1.contentDigest);
  assert.notEqual(node2.inputDigest, node1.inputDigest);
});

test('resolvePluginGraph traverses target-specific Cargo dependencies and build-dependencies per packaged target', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-cargo-target-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel, content) => {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  };

  write('rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write('.node-version', '26.15.1\n');
  write('market/trusted-publishers.json', JSON.stringify({
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
  }));
  write('Cargo.toml', [
    '[workspace]',
    'members = ["crates/wasm-only", "crates/wasm-build", "crates/native-only", "crates/shared-bridge", "crates/wasm-extra", "apps/demo-mcp", "plugins/agistack.alpha/backend"]',
    '[workspace.package]',
    'version = "0.2.0"',
  ].join('\n'));
  write('crates/wasm-only/Cargo.toml', '[package]\nname = "wasm-only"\nversion = "0.2.0"\n');
  write('crates/wasm-only/src/lib.rs', 'pub fn w() -> u32 { 1 }\n');
  write('crates/wasm-build/Cargo.toml', '[package]\nname = "wasm-build"\nversion = "0.2.0"\n');
  write('crates/wasm-build/src/lib.rs', 'pub fn wb() -> u32 { 1 }\n');
  write('crates/native-only/Cargo.toml', '[package]\nname = "native-only"\nversion = "0.2.0"\n');
  write('crates/native-only/src/lib.rs', 'pub fn n() -> u32 { 1 }\n');
  write('crates/wasm-extra/Cargo.toml', '[package]\nname = "wasm-extra"\nversion = "0.2.0"\n');
  write('crates/wasm-extra/src/lib.rs', 'pub fn we() -> u32 { 1 }\n');
  write('crates/shared-bridge/Cargo.toml', [
    '[package]',
    'name = "shared-bridge"',
    'version = "0.2.0"',
    '[features]',
    'wasm_feat = ["dep:wasm-extra"]',
    '[dependencies]',
    'wasm-extra = { path = "../wasm-extra", optional = true }',
    '[target.\'cfg(target_arch = "wasm32")\'.dependencies]',
    'wasm-only = { path = "../wasm-only" }',
    '[target.\'cfg(target_arch = "wasm32")\'.build-dependencies]',
    'wasm-build = { path = "../wasm-build" }',
    '[target.\'cfg(not(target_arch = "wasm32"))\'.dependencies]',
    'native-only = { path = "../native-only" }',
  ].join('\n'));
  write('crates/shared-bridge/src/lib.rs', 'pub fn bridge() {}\n');

  write('plugins/agistack.alpha/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.alpha"',
    'name = "Alpha"',
    'version = "0.3.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "wasm_module"',
    'entry = "backend/plugin.wasm"',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/Cargo.toml', [
    '[package]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    '[dependencies]',
    'shared-bridge = { path = "../../../crates/shared-bridge" }',
    '[target.\'cfg(target_arch = "wasm32")\'.dependencies]',
    'shared-bridge = { path = "../../../crates/shared-bridge", features = ["wasm_feat"] }',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');

  write('plugins/agistack.mcp-demo/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.mcp-demo"',
    'name = "MCP Demo"',
    'version = "0.3.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "mcp"',
    '[[runtime.mcp_servers]]',
    'name = "demo"',
    'program = "demo-mcp"',
  ].join('\n'));
  write('apps/demo-mcp/Cargo.toml', [
    '[package]',
    'name = "demo-mcp"',
    'version = "0.3.0"',
    '[dependencies]',
    'shared-bridge = { path = "../../crates/shared-bridge" }',
  ].join('\n'));
  write('apps/demo-mcp/src/main.rs', 'fn main() {}\n');

  const graph1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const wasmNode1 = graph1.nodes.get('agistack.alpha');
  const mcpNode1 = graph1.nodes.get('agistack.mcp-demo');

  // wasm_module plugin includes wasm-only, wasm-build, and wasm-extra (via target-merged feature), NOT native-only
  assert.ok(wasmNode1.workspaceCrateDirs.includes('crates/wasm-only'));
  assert.ok(wasmNode1.workspaceCrateDirs.includes('crates/wasm-build'));
  assert.ok(wasmNode1.workspaceCrateDirs.includes('crates/wasm-extra'));
  assert.equal(wasmNode1.workspaceCrateDirs.includes('crates/native-only'), false);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/wasm-only/src/lib.rs']).has('agistack.alpha'), true);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/wasm-only/src/lib.rs']).has('agistack.mcp-demo'), false);

  // native MCP plugin includes native-only, NOT wasm-only/wasm-build/wasm-extra
  assert.ok(mcpNode1.workspaceCrateDirs.includes('crates/native-only'));
  assert.equal(mcpNode1.workspaceCrateDirs.includes('crates/wasm-only'), false);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/native-only/src/lib.rs']).has('agistack.mcp-demo'), true);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/native-only/src/lib.rs']).has('agistack.alpha'), false);

  // Editing wasm-only changes wasm plugin's contentDigest, NOT mcp plugin's
  write('crates/wasm-only/src/lib.rs', 'pub fn w() -> u32 { 2 }\n');
  const graph2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.notEqual(graph2.nodes.get('agistack.alpha').contentDigest, wasmNode1.contentDigest);
  assert.equal(graph2.nodes.get('agistack.mcp-demo').contentDigest, mcpNode1.contentDigest);
});

test('resolvePluginGraph evaluates build-dependency and proc-macro descendants in host context', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-cargo-host-ctx-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel, content) => {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content);
  };

  write('rust-toolchain.toml', '[toolchain]\nchannel = "1.100.1"\n');
  write('.node-version', '26.15.1\n');
  write('market/trusted-publishers.json', JSON.stringify({
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
  }));
  write('Cargo.toml', [
    '[workspace]',
    'members = ["crates/host-gen-helper", "crates/build-gen", "crates/host-macro-helper", "crates/my-macro", "crates/target-native-only", "crates/shared-target", "plugins/agistack.alpha/backend"]',
    '[workspace.package]',
    'version = "0.2.0"',
  ].join('\n'));

  write('crates/host-gen-helper/Cargo.toml', '[package]\nname = "host-gen-helper"\nversion = "0.2.0"\n');
  write('crates/host-gen-helper/src/lib.rs', 'pub const GEN_CONST: u32 = 1;\n');
  write('crates/build-gen/Cargo.toml', [
    '[package]',
    'name = "build-gen"',
    'version = "0.2.0"',
    '[target.\'cfg(not(target_arch = "wasm32"))\'.dependencies]',
    'host-gen-helper = { path = "../host-gen-helper" }',
  ].join('\n'));
  write('crates/build-gen/src/lib.rs', 'pub fn gen() {}\n');

  write('crates/host-macro-helper/Cargo.toml', '[package]\nname = "host-macro-helper"\nversion = "0.2.0"\n');
  write('crates/host-macro-helper/src/lib.rs', 'pub const MACRO_CONST: u32 = 1;\n');
  write('crates/my-macro/Cargo.toml', [
    '[package]',
    'name = "my-macro"',
    'version = "0.2.0"',
    '[lib]',
    'proc-macro = true',
    '[target.\'cfg(not(target_arch = "wasm32"))\'.dependencies]',
    'host-macro-helper = { path = "../host-macro-helper" }',
  ].join('\n'));
  write('crates/my-macro/src/lib.rs', 'pub fn expand() {}\n');

  write('crates/target-native-only/Cargo.toml', '[package]\nname = "target-native-only"\nversion = "0.2.0"\n');
  write('crates/target-native-only/src/lib.rs', 'pub fn native() {}\n');
  write('crates/shared-target/Cargo.toml', [
    '[package]',
    'name = "shared-target"',
    'version = "0.2.0"',
    '[target.\'cfg(not(target_arch = "wasm32"))\'.dependencies]',
    'target-native-only = { path = "../target-native-only" }',
  ].join('\n'));
  write('crates/shared-target/src/lib.rs', 'pub fn target_only() {}\n');

  write('plugins/agistack.alpha/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.alpha"',
    'name = "Alpha"',
    'version = "0.3.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "wasm_module"',
    'entry = "backend/plugin.wasm"',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/Cargo.toml', [
    '[package]',
    'name = "agistack-alpha"',
    'version = "0.3.0"',
    '[dependencies]',
    'my-macro = { path = "../../../crates/my-macro" }',
    'shared-target = { path = "../../../crates/shared-target" }',
    '[build-dependencies]',
    'build-gen = { path = "../../../crates/build-gen" }',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');

  const graph1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const node1 = graph1.nodes.get('agistack.alpha');
  assert.ok(node1.workspaceCrateDirs.includes('crates/host-gen-helper'));
  assert.ok(node1.workspaceCrateDirs.includes('crates/host-macro-helper'));
  assert.equal(node1.workspaceCrateDirs.includes('crates/target-native-only'), false);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/host-gen-helper/src/lib.rs']).has('agistack.alpha'), true);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/host-macro-helper/src/lib.rs']).has('agistack.alpha'), true);

  write('crates/host-gen-helper/src/lib.rs', 'pub const GEN_CONST: u32 = 2;\n');
  const node2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node2.contentDigest, node1.contentDigest);
  assert.notEqual(node2.inputDigest, node1.inputDigest);

  write('crates/host-macro-helper/src/lib.rs', 'pub const MACRO_CONST: u32 = 2;\n');
  const node3 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node3.contentDigest, node2.contentDigest);
  assert.notEqual(node3.inputDigest, node2.inputDigest);
});
