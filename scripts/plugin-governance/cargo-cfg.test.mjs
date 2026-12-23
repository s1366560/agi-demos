import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';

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
