import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { checkVersions, officialPlugins } from '../../../scripts/check-market-publication.mjs';
import { createEphemeralDirs, REPO_ROOT } from './env.mjs';
import { verifiedIndex, verifiedPackage } from './public_market.mjs';

export const router = 'agistack.llm-router';
export const agent = 'agistack.agent-runtime';

export function candidates() {
  const { parse } = createRequire(join(REPO_ROOT, 'packages/plugin-sdk/package.json'))('smol-toml');
  const root = join(REPO_ROOT, 'plugins');
  const sources = officialPlugins(root);
  const parallel = sources.filter(({ id }) => {
    const manifest = parse(readFileSync(join(root, id, 'agistack-plugin.toml'), 'utf8'));
    return manifest.runtime.parallel && id !== router && id !== agent;
  });
  const cloudIds = new Set(['agistack.cloud-edge', 'agistack.cloud-sandbox']);
  const targets = parallel.filter(row => !cloudIds.has(row.id));
  const cloud = parallel.filter(row => cloudIds.has(row.id));
  assert.equal(targets.length, 21);
  assert.equal(cloud.length, cloudIds.size);
  return { sources, targets, cloud };
}

// The first parallel series had different patch levels for CUA, the panel
// shell and plugin tools. Pin it even after later updates enter the market.
export function baseVersion(id) {
  if (id === 'agistack.cloud-edge') return '0.2.6';
  if (id === 'agistack.cloud-sandbox') return '0.2.3';
  if (id === 'agistack.opensky') return '0.1.0';
  if (id === 'agistack.cua') return '0.3.2';
  if (id === 'agistack.rightbar' || id === 'agistack.plugin-tools') return '0.2.3';
  return '0.3.0';
}

// These services changed their guest contract. Keep exercising rejection of
// the original signed release, then start live turns at the first usable one.
const compatibleSince = new Map([
  ['agistack.cua', '0.3.7'],
  ['agistack.workflows', '0.3.6'],
]);

export async function loadTargets(targets, load) {
  const pairs = new Map();
  for (const { id, version } of targets) {
    const first = baseVersion(id);
    const base = compatibleSince.get(id) ?? first;
    const rejected = first !== base ? await load(id, first) : undefined;
    const original = await load(id, base);
    if (rejected) assert.equal(rejected.signer, original.signer, id);
    if ((rejected || id === 'agistack.cloud-sandbox' || id === 'agistack.opensky') && version === base) {
      pairs.set(id, { original, rejected });
      continue;
    }
    assert.notEqual(version, base, id);
    const updated = await load(id, version);
    assert.equal(original.signer, updated.signer, id);
    if (id === 'agistack.browser') {
      assert.equal(original.client, undefined, id);
      assert.ok(updated.client, id);
    } else {
      assert.equal(!!original.client, !!updated.client, id);
    }
    pairs.set(id, { original, updated, rejected });
  }
  return pairs;
}

export async function signedCatalog({ cloudOnly = false } = {}) {
  const { sources, targets, cloud } = candidates();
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
    const pairs = await loadTargets(cloudOnly ? cloud : targets, load);
    return new Map([...catalog, ...pairs]);
  } finally {
    await dir.cleanup();
  }
}
