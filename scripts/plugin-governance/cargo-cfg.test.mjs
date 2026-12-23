import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { detectChanges } from './change-detector.mjs';
import { loadChangesets } from './changesets.mjs';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { buildReleasePlan } from './version-planner.mjs';

test('resolvePluginGraph resolves inherited { workspace = true } paths and features from [workspace.dependencies]', (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), 'gov-ws-deps-'));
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
    'members = ["crates/plugin-sdk", "crates/sdk-extra", "crates/default-only", "plugins/agistack.alpha/backend"]',
    '[workspace.package]',
    'version = "0.2.0"',
    '[workspace.dependencies]',
    'agistack-plugin-sdk = { path = "crates/plugin-sdk", default-features = false, features = ["ws_feat"] }',
    'sdk-extra = { path = "crates/sdk-extra" }',
    'default-only = { path = "crates/default-only" }',
  ].join('\n'));

  write('crates/sdk-extra/Cargo.toml', '[package]\nname = "sdk-extra"\nversion = "0.2.0"\n');
  write('crates/sdk-extra/src/lib.rs', 'pub fn extra() -> u32 { 1 }\n');
  write('crates/default-only/Cargo.toml', '[package]\nname = "default-only"\nversion = "0.2.0"\n');
  write('crates/default-only/src/lib.rs', 'pub fn def_only() -> u32 { 1 }\n');

  write('crates/plugin-sdk/Cargo.toml', [
    '[package]',
    'name = "agistack-plugin-sdk"',
    'version = "0.2.0"',
    '[features]',
    'default = ["dep:default-only"]',
    'ws_feat = ["dep:sdk-extra"]',
    '[dependencies]',
    'sdk-extra = { workspace = true, optional = true }',
    'default-only = { workspace = true, optional = true }',
  ].join('\n'));
  write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk() -> u32 { 1 }\n');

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
    'agistack-plugin-sdk = { workspace = true }',
  ].join('\n'));
  write('plugins/agistack.alpha/backend/src/lib.rs', 'pub fn run() -> u32 { 1 }\n');

  const graph1 = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const node1 = graph1.nodes.get('agistack.alpha');

  // Must inherit workspace-root-relative path + features = ["ws_feat"], and respect default-features = false
  assert.ok(node1.workspaceCrateDirs.includes('crates/plugin-sdk'));
  assert.ok(node1.workspaceCrateDirs.includes('crates/sdk-extra'));
  assert.equal(node1.workspaceCrateDirs.includes('crates/default-only'), false);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/plugin-sdk/src/lib.rs']).has('agistack.alpha'), true);
  assert.equal(affectedPluginsForFiles(graph1, ['crates/sdk-extra/src/lib.rs']).has('agistack.alpha'), true);

  write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk() -> u32 { 2 }\n');
  const node2 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node2.contentDigest, node1.contentDigest);
  assert.notEqual(node2.inputDigest, node1.inputDigest);

  write('crates/sdk-extra/src/lib.rs', 'pub fn extra() -> u32 { 2 }\n');
  const node3 = resolvePluginGraph(dir, loadWorkspaceInventory(dir)).nodes.get('agistack.alpha');
  assert.notEqual(node3.contentDigest, node2.contentDigest);
  assert.notEqual(node3.inputDigest, node2.inputDigest);
});

test('supplied MCP binaries under programs/<os>-<arch>/ affect digests, changed-file impact, and release planning', (t) => {
  const fx = createSyntheticWorkspace(t);
  const binRel = 'plugins/agistack.lsp/programs/linux-x86_64/agistack-lsp-mcp';
  const binAbs = path.join(fx.root, binRel);
  mkdirSync(path.dirname(binAbs), { recursive: true });
  writeFileSync(binAbs, Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x01, 0x80]));

  const inv1 = loadWorkspaceInventory(fx.root);
  const graph1 = resolvePluginGraph(fx.root, inv1);
  const baseline = fx.buildBaseline();
  const lspNode1 = graph1.nodes.get('agistack.lsp');

  assert.equal(affectedPluginsForFiles(graph1, [binRel]).has('agistack.lsp'), true);
  assert.equal(affectedPluginsForFiles(graph1, [binRel]).has('agistack.agent-runtime'), false);

  // Mutate the supplied binary bytes without touching Rust source
  writeFileSync(binAbs, Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x81]));
  const inv2 = loadWorkspaceInventory(fx.root);
  const graph2 = resolvePluginGraph(fx.root, inv2);
  const lspNode2 = graph2.nodes.get('agistack.lsp');

  assert.notEqual(lspNode2.contentDigest, lspNode1.contentDigest);
  assert.notEqual(lspNode2.inputDigest, lspNode1.inputDigest);

  // Without a changeset, direct supplied-binary change is detected (never silently REUSE_PUBLISHED)
  const emptyChangesets = loadChangesets(fx.root, inv2);
  const detNoCs = detectChanges({
    inventory: inv2,
    graph: graph2,
    baseline,
    changesets: emptyChangesets,
  });
  assert.notEqual(detNoCs.get('agistack.lsp').verdict, 'REUSE_PUBLISHED');

  // With a patch changeset, planner schedules a clean release bump 0.3.6 -> 0.3.7
  fx.writeChangeset('lsp-program-bin.json', {
    schema_version: 1,
    id: 'lsp-program-bin',
    summary: 'Update supplied Linux LSP MCP binary',
    changes: [{ plugin_id: 'agistack.lsp', bump: 'patch' }],
  });
  const changesets = loadChangesets(fx.root, inv2);
  const detections = detectChanges({
    inventory: inv2,
    graph: graph2,
    baseline,
    changesets,
  });
  const plan = buildReleasePlan({
    inventory: inv2,
    graph: graph2,
    baseline,
    detections,
    changesets,
    mode: 'plan',
  });
  assert.equal(plan.status, 'READY');
  const lspItem = plan.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.equal(lspItem.action, 'publish');
  assert.equal(lspItem.to_version, '0.3.7');
});
