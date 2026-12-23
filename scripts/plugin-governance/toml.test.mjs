import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { parseCargoLock, parseToml } from './toml.mjs';

test('parseToml parses real agistack-plugin.toml manifests with tables, arrays, and inline tables', () => {
  const browserToml = parseToml(readFileSync(join('plugins/agistack.browser/agistack-plugin.toml'), 'utf8'));
  assert.equal(browserToml.id, 'agistack.browser');
  assert.equal(browserToml.version, '0.3.10');
  assert.equal(browserToml.schema_version, '2.1');
  assert.equal(browserToml.runtime.kind, 'mcp');
  assert.equal(browserToml.runtime.parallel, true);
  assert.equal(browserToml.runtime.mcp_servers[0].program, 'agistack-browser-mcp');
  assert.equal(browserToml.dependencies[0].target, 'agistack.mcp');
  assert.equal(browserToml.dependencies[0].optional, false);
  assert.equal(browserToml.assets.ui_dir, 'ui');
  assert.equal(browserToml.compatibility.host_api, '^0.2.0');

  const obsToml = parseToml(readFileSync(join('plugins/agistack.observability/agistack-plugin.toml'), 'utf8'));
  assert.equal(obsToml.schema_version, '2.2');
  assert.equal(obsToml.runtime.execution, 'process');
  assert.equal(obsToml.runtime.activation, 'on_request');
});

test('parseToml parses backend Cargo.toml features, inline deps, and workspace root Cargo.toml', () => {
  const rootCargo = parseToml(readFileSync('Cargo.toml', 'utf8'));
  assert.equal(rootCargo.workspace.package.version, '0.2.0');
  assert.equal(rootCargo.workspace.package['rust-version'], '1.100.1');
  assert.ok(Array.isArray(rootCargo.workspace.members));
  assert.ok(rootCargo.workspace.members.includes('plugins/agistack.agent-runtime/backend'));
  assert.equal(rootCargo.profile.release['opt-level'], 'z');

  const agentCargo = parseToml(readFileSync('plugins/agistack.agent-runtime/backend/Cargo.toml', 'utf8'));
  assert.equal(agentCargo.package.name, 'agistack-agent-runtime');
  assert.equal(agentCargo.package.version, '0.3.13');
  assert.deepEqual(agentCargo.features.default, ['in-host']);
  assert.equal(agentCargo.dependencies['agistack-plugin-sdk'].path, '../../../crates/plugin-sdk');
  assert.equal(agentCargo.dependencies['agistack-harness'].optional, true);
});

test('parseCargoLock parses real workspace Cargo.lock packages, versions, checksums, and dependencies', () => {
  const lock = parseCargoLock(readFileSync('Cargo.lock', 'utf8'));
  assert.ok(lock.packages.length > 100);
  const agent = lock.packages.find((p) => p.name === 'agistack-agent-runtime');
  assert.equal(agent.version, '0.3.13');
  assert.ok(agent.dependencies.includes('agistack-plugin-sdk'));
  const serde = lock.packages.find((p) => p.name === 'serde');
  assert.ok(serde && typeof serde.checksum === 'string' && serde.checksum.length === 64);
});
