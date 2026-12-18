// A second, uncheckpointed request holds the old generation live. This gives
// a deterministic crash window without changing production installer timing.
import assert from 'node:assert/strict';
import { mkdtempSync, readdirSync, renameSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from './env.mjs';
import { startHost } from './host_process.mjs';
import { startMockLlm } from './mock_llm.mjs';
import { findEventsByType, findToolResults, installLocalPluginAndWait } from './scenario_helpers.mjs';

const id = 'agistack.agent-runtime';
const api = '/api/v1/p/' + id;
const path = api + '/sessions/parked';
const receipt = api + '/operations/parked-input?session_id=parked';

export async function verifyUpgradeRestart(kit, next) {
  for (const outcome of ['original', 'published', 'safe-mode']) {
    await crashDuringInstall(kit, next, outcome);
  }
}

async function crashDuringInstall(kit, next, outcome) {
  const options = {
    ...kit.options,
    dataDir: mkdtempSync(join(kit.stage, 'restart-data-')),
    workspaceDir: mkdtempSync(join(kit.stage, 'restart-work-')),
  };
  const witnesses = join(options.dataDir, 'profiles', 'desktop', 'upgrade-witnesses');
  const mock = await startMockLlm();
  const before = Promise.withResolvers();
  const pin = Promise.withResolvers();
  const pending = [];
  let host;
  try {
    host = await startHost(options);
    await kit.install(host, ['llm-router', 'agent-runtime']);
    assert.ok((await host.configureMockLlm(mock)).ok);
    const versions = async () => (await host.json('GET', '/api/v1/plugins')).plugins
      .find(row => row.id === id).version;
    const original = await versions();
    for (const [sid, gate] of [['parked', before], ['pinned', pin]]) {
      await host.createSession({ session_id: sid, title: sid });
      let started = false;
      mock.enqueueTurn({
        toolCalls: [{ id: 'probe-' + sid, name: 'missing_test_tool', arguments: {} }],
        beforeChunk: async () => { started = true; await gate.promise; },
      });
      pending.push(host.request('POST', api + '/sessions/' + sid + '/messages', {
        json: { operation_id: sid + '-input', message: 'checkpoint probe ' + sid }, timeoutMs: 60000,
      }).catch(() => null));
      await waitUntil(() => started, { timeoutMs: 10000, label: 'stream for ' + sid });
    }
    const task = await host.json('POST', '/api/v1/plugins/install', {
      json: { spec: next, allow_incompatible: false, accept_risk: false },
    });
    const stage = async () => (await host.json('GET', '/api/v1/plugins/tasks/' + task.id)).stage;
    await waitUntil(async () => await stage() === 'waiting_for_checkpoint',
      { timeoutMs: 15000, label: 'installer waiting for both operations' });
    before.resolve();
    const checkpoint = await waitUntil(async () => {
      const events = await host.json('GET', path + '/events');
      const tail = events.at(-1)?.payload?.data;
      return tail?.plugin_id === id && tail.event_type === 'upgrade.checkpoint.v1'
        && tail.payload.state === 'paused' && tail.payload;
    }, { timeoutMs: 15000, label: 'durable safe point before unload' });
    assert.equal(checkpoint.step, 2);
    assert.ok(checkpoint.witness, 'upgrade did not arm a recovery witness');
    assert.deepEqual(readdirSync(witnesses), [checkpoint.witness]);
    assert.equal(await stage(), 'waiting_for_checkpoint');
    const exited = new Promise(resolve => host.child.once('exit', resolve));
    host.child.kill('SIGKILL');
    await exited;
    host = undefined;
    pin.resolve();
    await Promise.all(pending);

    const calls = () => mock.requests.filter(r => r.method === 'POST').length;
    const baseline = calls();
    const publish = async () => {
      const retry = await installLocalPluginAndWait(host, next, { acceptRisk: false });
      assert.equal(retry.status, 'done', retry.error);
      assert.notEqual(await versions(), original);
    };
    if (outcome === 'safe-mode') {
      host = await startHost({ ...options, disableExternalPlugins: true });
      assert.deepEqual(readdirSync(witnesses), []);
      await host.stop({ keepDirs: true });
      host = await startHost(options);
      const paused = await host.json('GET', receipt);
      assert.equal(paused.status, 'unknown');
      assert.equal(paused.failure?.code, 'PLUGIN_REVALIDATION_REQUIRED');
      assert.equal(calls(), baseline);
      return;
    }
    if (outcome === 'published') {
      // Fault injection for the post-publication window. Withhold delivery
      // of the original witness until the real signed B installation and
      // ledger transaction have finished. Never edit the ticket or ledger.
      const withheld = witnesses + '-withheld';
      renameSync(witnesses, withheld);
      host = await startHost(options);
      await publish();
      await host.stop({ keepDirs: true });
      renameSync(withheld, witnesses);
      assert.equal(calls(), baseline);
    }
    mock.enqueueTurn({ text: 'confirmed-automatic-restart' });
    host = await startHost(options);
    if (outcome === 'published') assert.notEqual(await versions(), original);
    else assert.equal(await versions(), original);
    await waitUntil(async () => (await host.json('GET', receipt)).status === 'completed',
      { timeoutMs: 20000, label: 'automatic restart on verified ' + outcome + ' package' });
    assert.equal(calls(), baseline + 1);
    const events = await host.json('GET', path + '/events');
    assert.match(JSON.stringify(events), /confirmed-automatic-restart/);
    assert.equal(findEventsByType(events, 'user_message').length, 1);
    assert.equal(findToolResults(events, 'probe-parked').length, 1);
    assert.equal(findEventsByType(await host.json('GET', api + '/sessions/pinned/events'), 'turn_start').length, 1);
    await waitUntil(() => readdirSync(witnesses).length === 0, { timeoutMs: 5000 });
    // Install the same verified B after recovery. Neither the swap nor
    // another fresh host may turn the consumed witness into another input.
    if (outcome === 'original') await publish();
    await host.stop({ keepDirs: true });
    host = await startHost(options);
    assert.equal((await host.json('GET', receipt)).status, 'completed');
    assert.equal(calls(), baseline + 1);
  } finally {
    before.resolve();
    pin.resolve();
    await host?.stop({ keepDirs: true });
    await Promise.all(pending);
    await mock.close();
  }
}
