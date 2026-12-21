// Exact public releases only. Archive verification and the market
// installation run independently and must agree on the signed package digest.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readdirSync } from 'node:fs';
import { createEphemeralDirs } from './env.mjs';
import { onlineProfileEnv, sha256, verifiedIndex, verifiedPackage } from './public_market.mjs';
import { publicHost } from './public_upgrade_host.mjs';
import { distinct, support } from './desktop_dual_packages.mjs';
import { publicRightbar } from './desktop_dual_rightbar.mjs';
import { variants as sessions } from './public_dual_bot_plan.mjs';
import { variants as records } from './public_dual_records.mjs';
import { variants as panels } from './public_dual_panels.mjs';

const variants = { ...sessions, ...records, ...panels, rightbar: publicRightbar };

// Keep this release campaign reproducible when newer stable packages appear.
const versions = {
  bot: ['0.3.1','0.3.2'], 'plan-todo': ['0.3.1','0.3.2'],
  'memory-graph': ['0.3.1','0.3.2'], observability: ['0.3.1','0.3.2'],
  orchestration: ['0.3.2','0.3.3'], workflows: ['0.3.2','0.3.3'],
  'subagent-team': ['0.3.2','0.3.3'], 'skills-rules': ['0.3.1','0.3.2'],
  cua: ['0.3.3','0.3.4'], mcp: ['0.3.1','0.3.2'],
  deliverables: ['0.3.1','0.3.2'], rightbar: ['0.3.0','0.3.1'],
};

export async function publicPairs(t, profile) {
  assert.ok(['desktop','cloud'].includes(profile));
  const cloud = profile === 'cloud';
  if (cloud) assert.ok(process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT, 'Cloud requires PostgreSQL and MinIO fixtures');
  const overrides = cloud ? (await import('./cloud_dual_panels.mjs')).cloudPanels : {};
  assert.deepEqual(Object.keys(variants).sort(), Object.keys(versions).sort());
  const { rootDir: stage, dataDir, workspaceDir, cleanup } = await createEphemeralDirs('signed-'+profile+'-');
  try {
    const options = { profile, workspaceDir, dataDir, env:onlineProfileEnv(profile, stage) };
    const packages = await verifiedIndex(stage);
    assert.deepEqual(readdirSync(dataDir), []);
    async function load(name, version) {
      const id = 'agistack.' + name;
      const { signer, path } = await verifiedPackage(stage, packages, id, version);
      const unpack = file => execFileSync('tar', ['-xzOf', path, file], {maxBuffer:64 * 1024 * 1024});
      const manifest = JSON.parse(unpack('agistack-plugin.json'));
      assert.equal(manifest.id, id);
      assert.equal(manifest.version, version);
      assert.equal(manifest.runtime.parallel, true);
      const guest = unpack('backend/plugin.wasm');
      assert.deepEqual([...guest.subarray(0,4)], [0,97,115,109]);
      const client = unpack('ui/client.mjs');
      assert.ok(client.length > 0);
      // The market hashes the compressed archive. The release ledger hashes
      // each installed path and its contents (crates/plugins/src/diagnostics.rs).
      // The inspection binding returned by the Host is used only for confirmation.
      const entries = execFileSync('tar', ['-tzf', path], {encoding:'utf8'}).trimEnd().split('\n');
      const digest = createHash('sha256');
      for (const entry of entries.filter(e => !e.endsWith('/')).sort()) {
        digest.update(entry).update('\0').update(unpack(entry)).update('\0');
      }
      return { id, signer, version, spec:id+'@'+version, artifact:digest.digest('hex'),
        backend:sha256(guest), client:sha256(client) };
    }
    const pairs = [];
    for (const [name, [old, current]] of Object.entries(versions)) {
      const a = await load(name, old);
      const b = await load(name, current);
      distinct(a, b);
      pairs.push({ a, b, variant:overrides[name] ?? variants[name] });
      t.diagnostic(a.id + ' verified both signed archives, different client and Wasm');
    }
    async function installSupport(host, auth) {
      const api = publicHost({ t, host, profile, auth, dataDir });
      assert.deepEqual((await api.get('/api/v1/plugins')).plugins, []);
      for (const name of support) {
        const id = 'agistack.' + name;
        const pkg = packages.find(row => row.id === id);
        const row = pkg.versions.find(v => v.version === pkg.version);
        const item = {id, version:row.version, signer:row.signer_key_id,
          spec:id+'@'+row.version};
        await api.install(item);
        await api.installed(item);
      }
      return api;
    }
    async function firstInstall(api) {
      for (const {a} of pairs) {
        assert.ok(!(await api.get('/api/v1/plugins')).plugins.some(p => p.id === a.id), a.spec);
        const stable = await api.siblings(a.id);
        await api.install(a);
        await api.installed(a);
        assert.deepEqual(await api.siblings(a.id), stable);
        t.diagnostic((cloud ? 'Chrome' : 'Electron') + ' market first install ' + a.spec);
      }
    }
    return { stage, options, cleanup, installSupport, pairs, firstInstall };
  } catch (error) {
    await cleanup();
    throw error;
  }
}
