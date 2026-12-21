// Exact public releases only. Archive verification and the Desktop market
// installation run independently and must agree on the signed package digest.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';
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

export async function publicDesktop(t) {
  assert.deepEqual(Object.keys(variants).sort(), Object.keys(versions).sort());
  const { rootDir: stage, dataDir, workspaceDir, cleanup } = await createEphemeralDirs('signed-desktop-');
  try {
    const packages = await verifiedIndex(stage);
    const options = { profile:'desktop', workspaceDir, dataDir, env:onlineProfileEnv('desktop', stage) };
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
      return { id, signer, version, spec:id+'@'+version, sha256:sha256(readFileSync(path)),
        backend:sha256(guest), client:sha256(client) };
    }
    const pairs = [];
    for (const [name, [old, current]] of Object.entries(versions)) {
      const a = await load(name, old);
      const b = await load(name, current);
      distinct(a, b);
      pairs.push({ a, b, variant:variants[name] });
      t.diagnostic(a.id + ' verified both signed archives, different client and Wasm');
    }
    async function install(host) {
      const api = publicHost({ t, host, profile:'desktop', dataDir });
      assert.deepEqual((await api.get('/api/v1/plugins')).plugins, []);
      for (const name of support) {
        const id = 'agistack.' + name;
        const pkg = packages.find(row => row.id === id);
        const row = pkg.versions.find(v => v.version === pkg.version);
        const item = {id, version:row.version, signer:row.signer_key_id,
          sha256:row.sha256, spec:id+'@'+row.version};
        await api.install(item);
        await api.installed(item);
      }
    }
    async function firstInstall(api) {
      for (const {a} of pairs) {
        assert.ok(!(await api.get('/api/v1/plugins')).plugins.some(p => p.id === a.id), a.spec);
        const stable = await api.siblings(a.id);
        await api.install(a);
        await api.installed(a);
        assert.deepEqual(await api.siblings(a.id), stable);
        t.diagnostic('Electron market first install ' + a.spec);
      }
    }
    return { stage, options, cleanup, install, pairs, firstInstall };
  } catch (error) {
    await cleanup();
    throw error;
  }
}
