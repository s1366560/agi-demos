// Keep the second source outside the checkout. The guest compiler reads the
// version from its own manifest, so editing an already packaged archive cannot
// accidentally make this a signature-only test.
import assert from 'node:assert/strict';
import { cpSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';
import { REPO_ROOT, waitUntil } from './env.mjs';
import { startHost } from './host_process.mjs';
import { startMockLlm } from './mock_llm.mjs';
import { findEventsByType, findToolResults, installLocalPluginAndWait } from './scenario_helpers.mjs';

const plugin = 'agistack.agent-runtime';
const api = '/api/v1/p/' + plugin;

export function agentRevision(kit, broken = false) {
  const source = join(REPO_ROOT, 'plugins', plugin);
  const copy = join(kit.stage, broken ? 'incompatible-agent' : 'next-agent');
  cpSync(source, copy, {
    recursive: true,
    filter: file => !['node_modules', 'target', 'dist'].includes(basename(file)),
  });
  symlinkSync(join(source, 'ui/node_modules'), join(copy, 'ui/node_modules'), 'junction');
  const cargo = join(copy, 'backend/Cargo.toml');
  cpSync(join(REPO_ROOT, 'Cargo.lock'), join(copy, 'backend/Cargo.lock'));
  writeFileSync(cargo, readFileSync(cargo, 'utf8').replace(/path = "([^"]+)"/g,
    (_, path) => 'path = ' + JSON.stringify(resolve(source, 'backend', path))));
  const file = join(copy, 'agistack-plugin.toml');
  const toml = readFileSync(file, 'utf8').replace(/^version = ".*"$/m,
    broken ? 'version = "0.2.902"' : 'version = "0.2.901"');
  // Changing the manifest fails preflight before a swap. Keep the exact
  // contract and fail in the signed guest after the old fiber is unloaded.
  if (broken) writeFileSync(join(copy, 'backend/src/guest.rs'), `
use agistack_plugin_sdk::{agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError, PluginManifestV2};

#[agistack_plugin(FailingFactory)]
#[derive(Default)]
pub struct FailingGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for FailingGuest {
    fn manifest() -> PluginManifestV2 { Self::build_manifest() }
    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Err(PluginError::new("activation_failed", "injected activation fault"))
    }
    fn service(&self, _: &str) -> Option<&'static str> { Some("agent-runtime") }
}

#[unsafe(export_name = "__agistack_service_v1_agent-runtime")]
pub extern "C" fn service_marker() {}
`);
  writeFileSync(file, toml);
  return kit.pack(plugin, copy);
}

export async function verifyAgentReplacement(kit, next, incompatible) {
  const mock = await startMockLlm();
  const block = Promise.withResolvers();
  const late = Promise.withResolvers();
  const host = await startHost(kit.options);
  try {
    await kit.install(host, ['llm-router', 'agent-runtime']);
    assert.equal((await host.configureMockLlm(mock)).ok, true);
    const { session_id: sid } = await host.createSession({ title: 'Upgrade checkpoint' });
    const path = api + '/sessions/' + sid;
    let started = false;
    mock.enqueueTurn({
      toolCalls: [{ id: 'before-upgrade', name: 'missing_test_tool', arguments: {} }],
      beforeChunk: async () => { started = true; await block.promise; },
    });
    mock.enqueueTurn({ text: 'after-replacement' });
    const pending = host.json('POST', path + '/messages', {
      json: { message: 'single-input' }, timeoutMs: 60000,
    });
    await waitUntil(() => started, { timeoutMs: 10000 });
    const task = await host.json('POST', '/api/v1/plugins/install', {
      json: { spec: next, allow_incompatible: false, accept_risk: false },
    });
    await waitUntil(async () => {
      const status = await host.json('GET', '/api/v1/plugins/tasks/' + task.id);
      return status.stage === 'waiting_for_checkpoint';
    }, { timeoutMs: 15000, label: 'old generation pinned while streaming' });
    block.resolve();
    const result = await host.pollPluginTask(task.id);
    assert.equal(result.status, 'done', result.error);
    assert.match((await pending).final_text, /after-replacement/);
    const history = await host.json('GET', path + '/events');
    assert.equal(findEventsByType(history, 'user_message').length, 1);
    assert.equal(findToolResults(history, 'before-upgrade').length, 1);
    // Rollback loads both the failing guest and the last valid package.
    const failure = await installLocalPluginAndWait(host, incompatible, {
      acceptRisk: false, timeoutMs: 120000,
    });
    assert.equal(failure.status, 'failed');
    assert.match(failure.error, /rolled back cleanly/);
    mock.enqueueTurn({ text: 'rollback-confirmed' });
    const answer = await host.json('POST', path + '/messages', { json: { message: 'after-rollback' } });
    assert.match(answer.final_text, /rollback-confirmed/);

    // Revocation cannot wait behind a model or an installer. Release the
    // simulated provider after restoring grants to probe stale callbacks.
    const row = (await host.json('GET', '/api/v1/plugins')).plugins.find(p => p.id === plugin);
    const grants = row.permissions_granted;
    const service = 'event:request:host.service.agent-runtime';
    assert.ok(grants.includes(service));
    started = false;
    mock.enqueueTurn({
      text: 'stale-generation-answer',
      beforeChunk: async () => { started = true; await late.promise; },
    });
    const old = host.request('POST', path + '/messages', {
      json: { message: 'revoke-during-replacement' }, timeoutMs: 60000,
    });
    await waitUntil(() => started, { timeoutMs: 10000 });
    const reinstall = await host.json('POST', '/api/v1/plugins/install', {
      json: { spec: next, allow_incompatible: false, accept_risk: false },
    });
    await waitUntil(async () => {
      const item = await host.json('GET', '/api/v1/plugins/tasks/' + reinstall.id);
      return item.stage === 'waiting_for_checkpoint';
    }, { timeoutMs: 15000 });
    const permissions = '/api/v1/plugins/' + plugin + '/permissions';
    await host.request('PUT', permissions, {
      json: { granted_permissions: grants.filter(cap => cap !== service) }, timeoutMs: 8000,
    });
    assert.ok(!(await host.request('GET', api + '/sessions')).ok);
    assert.equal((await host.pollPluginTask(reinstall.id)).status, 'failed');
    await host.json('PUT', permissions, { json: { granted_permissions: grants } });
    late.resolve();
    await old;
    assert.doesNotMatch(JSON.stringify(await host.json('GET', path + '/events')), /stale-generation-answer/);
  } finally {
    block.resolve();
    late.resolve();
    await host.stop({ keepDirs: true });
    await mock.close();
  }
}
