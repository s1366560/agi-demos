import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { checkSigningKeys, checkVersions, officialPlugins, verifyPublication } from '../check-market-publication.mjs';
import { candidates } from '../../tests/e2e/lib/public_upgrade_catalog.mjs';

test('public upgrades cover both cloud plugins and retain all prior targets', () => {
  const { sources, targets, cloud } = candidates();
  assert.equal(targets.length, 21);
  assert.ok(targets.some(row => row.id === 'agistack.opensky'));
  assert.deepEqual(cloud.map(row => row.id).sort(), ['agistack.cloud-edge', 'agistack.cloud-sandbox']);
  assert.equal(sources.length, targets.length + cloud.length + 2);
});

test('main publishing needs both keys before any release and read-only checks need neither', () => {
  assert.doesNotThrow(() => checkSigningKeys({ PUBLISH: 'false' }));
  assert.throws(() => checkSigningKeys({}), /PUBLISH/);
  assert.throws(() => checkSigningKeys({ PUBLISH: 'true', HAS_INDEX_KEY: 'true' }), /PLUGIN_SIGNING_KEY_B64/);
  assert.throws(() => checkSigningKeys({ PUBLISH: 'true', HAS_PACKAGE_KEY: 'true' }), /MARKET_SIGNING_KEY_B64/);
  assert.doesNotThrow(() => checkSigningKeys({ PUBLISH: 'true', HAS_PACKAGE_KEY: 'true', HAS_INDEX_KEY: 'true' }));
});

test('all current official manifests require an unambiguous signed download at the current version', () => {
  const releases = officialPlugins(resolve('plugins'));
  assert.ok(releases.some(({ id }) => id === 'agistack.agent-runtime'));
  const packages = releases.map(({ id, version }) => ({
    id, version, versions: [{ version, signer_key_id: 'a'.repeat(32), sha256: 'b'.repeat(64),
      download_url: `https://example.org/${id}-${version}.agipkg` }],
  }));
  checkVersions({ packages }, releases);
  const [first, ...others] = packages;
  for (const broken of [[], [first, first], [{ ...first, version: '0.0.0' }],
    [{ ...first, versions: [] }], [{ ...first, versions: [{ ...first.versions[0], signer_key_id: '' }] }],
    [{ ...first, versions: [{ ...first.versions[0], download_url: 'https://example.org/old.agipkg' }] }]]) {
    assert.throws(() => checkVersions({ packages: [...others, ...broken] }, releases),
      err => err.message.includes(first.id));
  }
});

test('real CLI rejects unsigned, tampered and stale indexes before Pages upload', (t) => {
  const stage = mkdtempSync(join(tmpdir(), 'market-publication-'));
  t.after(() => rmSync(stage, { recursive: true, force: true }));
  const host = resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug', 'agistack-host');
  const cli = (...args) => execFileSync(host, ['plugin', ...args], { cwd: stage, stdio: 'pipe' });
  const plugins = join(stage, 'plugins');
  const keys = join(stage, 'trusted.json');
  const index = join(stage, 'index.json');
  const options = { host, plugins, keys, index };
  mkdirSync(plugins);
  cli('init', 'plugins/agistack.probe', '--template', 'declarative');
  cli('keygen', '--out', 'publisher.key');
  writeFileSync(keys, JSON.stringify([readFileSync(join(stage, 'publisher.pub'), 'utf8').trim()]));
  cli('pack', 'plugins/agistack.probe', '--out-dir', 'dist');
  const [file] = readdirSync(join(stage, 'dist')).filter(name => name.endsWith('.agipkg'));
  cli('sign', join('dist', file), '--key', 'publisher.key');
  writeFileSync(join(stage, 'sources.yaml'), 'trusted_keys: trusted.json\nsources:\n  - kind: directory\n    path: dist\n    base_url: https://example.org/releases\n');
  const generate = (...flags) => cli('index-gen', '--input', 'sources.yaml', '--output', index, ...flags);
  generate();
  assert.throws(() => verifyPublication(options), /signature|trusted/);
  generate('--sign-key', 'publisher.key');
  verifyPublication(options);
  const untrusted = join(stage, 'empty.json');
  writeFileSync(untrusted, '[]');
  assert.throws(() => verifyPublication({ ...options, keys: untrusted }), /trusted/);
  const valid = readFileSync(index);
  writeFileSync(index, valid + '\n');
  assert.throws(() => verifyPublication(options), /signature/);
  writeFileSync(index, valid);
  const manifest = join(plugins, 'agistack.probe', 'agistack-plugin.toml');
  writeFileSync(manifest, readFileSync(manifest, 'utf8').replace(/^version = .*$/m, 'version = "9.9.9"'));
  assert.throws(() => verifyPublication(options), /agistack.probe@9.9.9/);
});
