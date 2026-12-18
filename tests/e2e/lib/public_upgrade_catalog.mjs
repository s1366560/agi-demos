import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { checkVersions, officialPlugins } from '../../../scripts/check-market-publication.mjs';
import { createEphemeralDirs, REPO_ROOT } from './env.mjs';
import { verifiedIndex, verifiedPackage } from './public_market.mjs';

const { parse } = createRequire(join(REPO_ROOT, 'packages/plugin-sdk/package.json'))('smol-toml');
export const router = 'agistack.llm-router';
export const agent = 'agistack.agent-runtime';

export function candidates() {
  const root = join(REPO_ROOT, 'plugins');
  const sources = officialPlugins(root);
  const targets = sources.filter(({ id }) => {
    const manifest = parse(readFileSync(join(root, id, 'agistack-plugin.toml'), 'utf8'));
    return manifest.runtime.parallel && id !== router && id !== agent;
  });
  assert.equal(targets.length, 20);
  return { sources, targets };
}

// The first parallel series had different patch levels for CUA, the panel
// shell and plugin tools. Pin it even after later updates enter the market.
export function baseVersion(id) {
  if (id === 'agistack.cua') return '0.3.2';
  if (id === 'agistack.rightbar' || id === 'agistack.plugin-tools') return '0.2.3';
  return '0.3.0';
}

export async function signedCatalog() {
  const { sources, targets } = candidates();
  for (const { id, version } of targets) assert.notEqual(version, baseVersion(id), id);
  const dir = await createEphemeralDirs('public-upgrades-');
  try {
    const packages = await verifiedIndex(dir.rootDir);
    checkVersions({ packages }, sources);
    async function load(id, version) {
      const { path, signer } = await verifiedPackage(dir.rootDir, packages, id, version);
      const unpack = file => execFileSync('tar', ['-xzOf', path, file], { encoding: 'utf8' });
      const manifest = JSON.parse(unpack('agistack-plugin.json'));
      assert.equal(manifest.id, id);
      assert.equal(manifest.version, version);
      assert.equal(manifest.runtime.parallel, true);
      const client = unpack('CHECKSUMS.sha256').match(/^([a-f0-9]{64})  ui\/client\.mjs$/m)?.[1];
      return { id, version, signer, client, spec: id + '@' + version };
    }
    const catalog = new Map();
    for (const id of [router, agent]) {
      catalog.set(id, { original: await load(id, sources.find(row => row.id === id).version) });
    }
    for (const { id, version } of targets) {
      const original = await load(id, baseVersion(id));
      const updated = await load(id, version);
      assert.equal(original.signer, updated.signer, id);
      assert.equal(!!original.client, !!updated.client, id);
      catalog.set(id, { original, updated });
    }
    return catalog;
  } finally {
    await dir.cleanup();
  }
}
