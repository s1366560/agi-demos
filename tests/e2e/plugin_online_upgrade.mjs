// Explicit public-market test. Both releases must already be signed and published.
// Only the upstream Chat Completions gateway is simulated. Installs use signed
// index specs, with all compatibility, authorization and trust checks enabled.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readdirSync } from 'node:fs';
import test from 'node:test';
import { createEphemeralDirs, randomSecret } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { publicMarketArgs, onlineProfileEnv, verifiedIndex, verifiedPackage } from './lib/public_market.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { allowMarketWithLoopbackModel, exerciseRelease, publicHost } from './lib/public_upgrade_host.mjs';

const router = 'agistack.llm-router';
const agent = 'agistack.agent-runtime';
const tools = 'agistack.tools-workspace';
const first = '0.3.0';
const routerPatch = '0.3.1';
const agentPatch = '0.3.2';

async function releases(target) {
  const dir = await createEphemeralDirs('online-release-');
  try {
    const index = await verifiedIndex(dir.rootDir);
    const verify = async (id, version) => {
      const { signer, path } = await verifiedPackage(dir.rootDir, index, id, version);
      const pkg = { id, version, signer, spec: id + '@' + version };
      if (id === target) {
        const sums = execFileSync('tar', ['-xzOf', path, 'CHECKSUMS.sha256'], { encoding: 'utf8' });
        const client = sums.match(/^([a-f0-9]{64})  ui\/client\.mjs$/m);
        assert.ok(client, id + ' missing signed UI entry');
        pkg.client = client[1];
      }
      return pkg;
    };
    const one = await verify(target, target === agent ? '0.3.1' : first);
    const two = await verify(target, target === agent ? agentPatch : routerPatch);
    if (target === agent) assert.notEqual(one.client, two.client, 'the signed Agent UI must change');
    const other = target === router ? await verify(agent, agentPatch) : await verify(router, routerPatch);
    return { one, two, unchanged: [other, await verify(tools, first)] };
  } finally {
    await dir.cleanup();
  }
}

async function run(t, profile, { one, two, unchanged }) {
  const dirs = await createEphemeralDirs('online-upgrade-' + profile + '-');
  const { rootDir, dataDir, workspaceDir } = dirs;
  const sockets = [], gates = [];
  let host, auth, mock;
  try {
    assert.deepEqual(readdirSync(dataDir), []);
    const options = {
      profile, dataDir, workspaceDir, skipDefaultPlugins: true,
      env: onlineProfileEnv(profile, rootDir), extraArgs: publicMarketArgs(profile),
    };
    if (profile === 'desktop') host = await startHost(options);
    else ({ host, adminAuth: auth } = await startCloudWithSuperadmin(t, {
      hostOpts: options, adminPassword: randomSecret() + '!Aa',
    }));
    mock = await startMockLlm();
    const api = publicHost({ t, host, auth, profile, dataDir });
    const initial = new Map([one, ...unchanged].map(pkg => [pkg.id, pkg]));
    for (const id of [router, agent, tools]) {
      await api.install(initial.get(id));
      await api.installed(initial.get(id));
    }
    if (profile === 'cloud') await allowMarketWithLoopbackModel(host, auth);
    assert.ok((await host.configureMockLlm(mock, { auth })).ok);
    const ctx = { host, auth, mock, api, gates, sockets };
    await exerciseRelease(t, ctx, { original: one, updated: two }, undefined, true);
    assert.equal(mock.requests.filter(r => r.body?.messages).length, 3);
    for (const ws of sockets) assert.ok(!ws.jsonFrames.some(f => f.wire === 'error'));
    for (const pkg of unchanged) await api.installed(pkg);
  } finally {
    for (const gate of gates) gate.resolve();
    for (const ws of sockets) await ws.close();
    await host?.stop();
    await mock?.close();
    await dirs.cleanup();
  }
}

for (const target of [router, agent]) {
  test('live signed ' + target + ' upgrade keeps streams and UI leases across rollback', { timeout: 900000 }, async t => {
    const packages = await releases(target);
    for (const profile of ['desktop', 'cloud']) await t.test(profile, child => run(child, profile, packages));
  });
}
