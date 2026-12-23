import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { parseSemver } from './semver.mjs';
import { parseCargoLock, parseToml } from './toml.mjs';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');

test('parseToml parses inline manifests and real agistack-plugin.toml files with tables, arrays, and inline tables', () => {
  const inlineManifest = parseToml([
    'schema_version = "2.2"',
    'id = "agistack.sample"',
    'version = "0.3.14"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "mcp"',
    'parallel = true',
    '[[dependencies]]',
    'target = "agistack.mcp"',
    'optional = false',
  ].join('\n'));
  assert.equal(inlineManifest.schema_version, '2.2');
  assert.equal(inlineManifest.id, 'agistack.sample');
  assert.equal(inlineManifest.version, '0.3.14');
  assert.equal(inlineManifest.compatibility.host_api, '^0.2.0');
  assert.equal(inlineManifest.runtime.kind, 'mcp');
  assert.equal(inlineManifest.runtime.parallel, true);
  assert.equal(inlineManifest.dependencies[0].target, 'agistack.mcp');
  assert.equal(inlineManifest.dependencies[0].optional, false);

  const browserToml = parseToml(readFileSync(path.join(REPO_ROOT, 'plugins/agistack.browser/agistack-plugin.toml'), 'utf8'));
  assert.equal(browserToml.id, 'agistack.browser');
  assert.ok(parseSemver(browserToml.version));
  assert.match(browserToml.schema_version, /^2\.\d+$/);
  assert.equal(browserToml.runtime.kind, 'mcp');
  assert.equal(browserToml.runtime.parallel, true);
  assert.equal(browserToml.runtime.mcp_servers[0].program, 'agistack-browser-mcp');
  assert.equal(browserToml.dependencies[0].target, 'agistack.mcp');
  assert.equal(browserToml.dependencies[0].optional, false);
  assert.equal(browserToml.assets.ui_dir, 'ui');
  assert.match(browserToml.compatibility.host_api, /^\^\d+\.\d+\.\d+$/);

  const obsToml = parseToml(readFileSync(path.join(REPO_ROOT, 'plugins/agistack.observability/agistack-plugin.toml'), 'utf8'));
  assert.equal(obsToml.id, 'agistack.observability');
  assert.ok(parseSemver(obsToml.version));
  assert.match(obsToml.schema_version, /^2\.\d+$/);
  assert.equal(obsToml.runtime.execution, 'process');
  assert.equal(obsToml.runtime.activation, 'on_request');
});

test('parseToml parses backend Cargo.toml features, inline deps, and workspace root Cargo.toml', () => {
  const rootCargo = parseToml(readFileSync(path.join(REPO_ROOT, 'Cargo.toml'), 'utf8'));
  assert.ok(parseSemver(rootCargo.workspace.package.version));
  assert.ok(parseSemver(rootCargo.workspace.package['rust-version']));
  assert.ok(Array.isArray(rootCargo.workspace.members));
  assert.ok(rootCargo.workspace.members.includes('plugins/agistack.agent-runtime/backend'));
  assert.equal(rootCargo.profile.release['opt-level'], 'z');

  const agentManifest = parseToml(readFileSync(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/agistack-plugin.toml'), 'utf8'));
  const agentCargo = parseToml(readFileSync(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/backend/Cargo.toml'), 'utf8'));
  assert.equal(agentCargo.package.name, 'agistack-agent-runtime');
  assert.ok(parseSemver(agentCargo.package.version));
  assert.equal(agentCargo.package.version, agentManifest.version);
  assert.deepEqual(agentCargo.features.default, ['in-host']);
  assert.equal(agentCargo.dependencies['agistack-plugin-sdk'].path, '../../../crates/plugin-sdk');
  assert.equal(agentCargo.dependencies['agistack-harness'].optional, true);
});

test('parseCargoLock parses real workspace Cargo.lock packages, versions, checksums, and dependencies', () => {
  const agentCargo = parseToml(readFileSync(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/backend/Cargo.toml'), 'utf8'));
  const lock = parseCargoLock(readFileSync(path.join(REPO_ROOT, 'Cargo.lock'), 'utf8'));
  assert.ok(lock.packages.length > 100);
  const agent = lock.packages.find((p) => p.name === 'agistack-agent-runtime');
  assert.equal(agent.version, agentCargo.package.version);
  assert.ok(agent.dependencies.includes('agistack-plugin-sdk'));
  const serde = lock.packages.find((p) => p.name === 'serde');
  assert.ok(serde && typeof serde.checksum === 'string' && serde.checksum.length === 64);
});
