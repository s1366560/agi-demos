// Exercise every release, including optional plugins outside first boot.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { checkVersions, publishedOfficialPlugins } from '../../scripts/check-market-publication.mjs';
import { REPO_ROOT, createEphemeralDirs } from './lib/env.mjs';
import { verifiedIndex, verifiedPackage } from './lib/public_market.mjs';

const { parse } = createRequire(join(REPO_ROOT, 'packages/plugin-sdk/package.json'))('smol-toml');

test('public packages match their signed index, publisher and source versions', { timeout: 900000 }, async t => {
  const dirs = await createEphemeralDirs('public-packages-');
  try {
    const packages = await verifiedIndex(dirs.rootDir);
    const releases = publishedOfficialPlugins(join(REPO_ROOT, 'plugins'), join(REPO_ROOT, 'market/release-state.json'));
    checkVersions({ packages }, releases);
    for (const { id, version } of releases) {
      await t.test(id + '@' + version, async () => {
        const pkg = await verifiedPackage(dirs.rootDir, packages, id, version);
        const signed = JSON.parse(execFileSync('tar', ['-xzOf', pkg.path, 'agistack-plugin.json'], { encoding: 'utf8' }));
        const source = parse(readFileSync(join(REPO_ROOT, 'plugins', id, 'agistack-plugin.toml'), 'utf8'));
        assert.equal(signed.id, id);
        assert.equal(signed.version, version);
        assert.equal(signed.runtime.kind, source.runtime.kind);
        assert.equal(signed.runtime.parallel ?? false, source.runtime.parallel ?? false);
      });
    }
  } finally {
    await dirs.cleanup();
  }
});
