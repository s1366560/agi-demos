// Real market packages. Native peers and the upstream model are confined to
// the test profile. The same Host process serves the entire sequence.
import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import test from 'node:test';
import { createEphemeralDirs, randomSecret } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { publicMarketArgs, onlineProfileEnv } from './lib/public_market.mjs';
import { agent, router, signedCatalog } from './lib/public_upgrade_catalog.mjs';
import { allowMarketWithLoopbackModel, exerciseRelease, publicHost } from './lib/public_upgrade_host.mjs';
import { businessProbe, publicProbeEnv } from './lib/public_upgrade_probes.mjs';
import { prepareProcesses, processProbe } from './lib/public_upgrade_process.mjs';
import { heldTurns } from './lib/public_upgrade_stream.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';


const workspace = 'agistack.dev-workspace';
const opensky = 'agistack.opensky';
const processIds = new Set(['browser', 'lsp', 'dev-workspace', 'mcp', 'cua', 'rightbar', 'tools-workspace']
  .map(name => 'agistack.' + name));

async function exercise(t, ctx, { original, updated }) {
  const { host, auth, api: { get, post } } = ctx;
  const { id } = original;
  const name = id.slice('agistack.'.length);
  const sessionId = 'probe-' + name;
  await host.createSession({ session_id: sessionId, title: sessionId }, auth);
  const probe = await (processIds.has(id) ? processProbe : businessProbe)({
    ...ctx, get, post, id, sessionId,
  });
  if (!updated) {
    await probe('original');
    const page = await ctx.api.acquire(original, sessionId);
    try {
      await page?.renew();
    } finally {
      await page?.close();
    }
    return;
  }
  await exerciseRelease(t, ctx, { original, updated }, probe);
}

async function restricted(t, ctx, { original, updated }) {
  const { host, auth, mock, api, gates, sockets } = ctx;
  const { get, post, inspect, installed, update, rollback, siblings } = api;
  const { id } = original;
  const stable = await siblings(id);
  const pause = heldTurns({ host, auth, get, mock, gates, sockets });
  const old = await pause('blocked-' + id.slice('agistack.'.length));
  if (id === workspace) {
    for (const pkg of [original, updated]) {
      await assert.rejects(inspect(pkg), /unavailable guest service: dev-workspace/);
    }
    assert.ok(!(await get('/api/v1/plugins')).plugins.some(p => p.id === id));
  } else if (id === opensky) {
    for (const pkg of [original, ...(updated ? [updated] : [])]) {
      await inspect(pkg, false, 'incompatible');
    }
    assert.ok(!(await get('/api/v1/plugins')).plugins.some(p => p.id === id));
  } else {
    const reason = id === 'agistack.browser' ? 'permission_denied' : 'workspace_unavailable';
    const toggle = enabled => post('/api/v1/plugins/' + id + '/toggle', { enabled, cascade: false });
    const status = '/api/v1/p/' + id + '/status';
    async function isolated() {
      const state = await get(status);
      assert.equal(state.connected, false);
      assert.equal(state.servers[0].error, reason);
      assert.deepEqual(await get('/api/v1/p/agistack.mcp/servers'), []);
    }
    await isolated();
    const before = await installed(original);
    await update(updated, new RegExp(reason));
    assert.deepEqual(await installed(original), before);
    await isolated();
    await old.pending();

    // A disabled package can change on disk without launching its executable.
    // This is a separate check from the rejected live replacement above.
    await toggle(false);
    await installed(original, false);
    await update(updated);
    const next = await installed(updated, false);
    assert.equal(next.previous_artifact, before.artifact);
    assert.notEqual(next.artifact, before.artifact);
    assert.notEqual((await host.request('GET', status, { auth })).status, 200);
    await toggle(true);
    await installed(updated);
    await isolated();
    await toggle(false);
    const disabled = await installed(updated, false);
    await rollback(id, disabled.revision);
    const back = await installed(original, false);
    assert.equal(back.artifact, before.artifact);
    assert.equal(back.previous_artifact, next.artifact);
    await toggle(true);
    await installed(original);
    await isolated();
    t.diagnostic(id + ' disabled package upgrade and rollback preserved process restrictions');
  }
  assert.deepEqual(await siblings(id), stable);
  await old.pending();
  await old.finish();
  api.running();
  t.diagnostic('Cloud blocked live replacement of ' + id + ' and the turn completed');
}

async function run(t, profile, catalog) {
  const dirs = await createEphemeralDirs('public-catalog-' + profile + '-');
  const { rootDir, dataDir, workspaceDir } = dirs;
  let host, auth, mock;
  const gates = [], sockets = [];
  try {
    assert.deepEqual(readdirSync(dataDir), []);
    const env = { ...onlineProfileEnv(profile, rootDir), ...publicProbeEnv(workspaceDir) };
    const processes = catalog.has(workspace)
      ? await prepareProcesses({ profile, dataDir, workspaceDir, env, t })
      : undefined;
    const options = { profile, dataDir, workspaceDir, env, skipDefaultPlugins: true, extraArgs: publicMarketArgs(profile) };
    if (profile === 'desktop') host = await startHost(options);
    else ({ host, adminAuth: auth } = await startCloudWithSuperadmin(t, {
      hostOpts: options, adminPassword: randomSecret() + '!Aa',
    }));
    mock = await startMockLlm();
    const api = publicHost({ t, host, auth, profile, dataDir });
    const first = processes ? [router, agent, 'agistack.tools-workspace', 'agistack.mcp', workspace] : [router, agent];
    const order = new Set([...first, ...catalog.keys()]);
    for (const id of order) {
      if (profile === 'cloud' && (id === workspace || id === opensky)) continue;
      const { original, rejected } = catalog.get(id);
      if (rejected) {
        const service = id.slice('agistack.'.length);
        await assert.rejects(api.inspect(rejected), new RegExp('incompatible guest service contract: ' + service));
        t.diagnostic('Rejected obsolete service contract for ' + rejected.spec);
      }
      await api.install(original);
      await api.installed(original);
    }
    if (profile === 'cloud') await allowMarketWithLoopbackModel(host, auth);
    assert.ok((await host.configureMockLlm(mock, { auth })).ok);
    for (const [id, pair] of catalog) {
      if (id === router || id === agent) continue;
      const blocked = profile === 'cloud' && [workspace, opensky, 'agistack.browser', 'agistack.lsp'].includes(id);
      const label = blocked ? 'Cloud restriction ' : pair.updated ? 'Upgrade and rollback ' : 'Single release ';
      await t.test(label + id, async child => {
        const ctx = { host, auth, api, profile, mock, processes, workspaceDir, gates, sockets };
        try {
          await (blocked ? restricted : exercise)(child, ctx, pair);
          for (const ws of sockets) assert.ok(!ws.jsonFrames.some(f => f.wire === 'error'));
        } finally {
          for (const gate of gates.splice(0)) gate.resolve();
          for (const ws of sockets.splice(0)) await ws.close();
        }
      });
      // Do not allow a failed switch to change the starting point for a later test.
      if ((id !== workspace && id !== opensky) || !blocked) await api.installed(pair.original);
    }
  } finally {
    await host?.stop();
    await mock?.close();
    await dirs.cleanup();
  }
}

// Use fresh profiles so the sandbox provider cannot affect local process
// fixtures, and a failed historical upgrade cannot block either cloud probe.
test('public Cloud Edge and Cloud Sandbox releases', { timeout: 300000 }, async t => {
  const catalog = await signedCatalog({ cloudOnly: true });
  for (const profile of ['desktop', 'cloud']) {
    await t.test(profile, child => run(child, profile, catalog));
  }
});

test('public catalog upgrades one signed plugin at a time', { timeout: 1800000 }, async t => {
  const catalog = await signedCatalog();
  for (const profile of ['desktop', 'cloud']) {
    await t.test(profile, child => run(child, profile, catalog));
  }
});
