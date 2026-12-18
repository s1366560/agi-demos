// Run with a Host built without the distribution's native adapters.
import assert from 'node:assert/strict';
import test from 'node:test';
import {signedPackages} from './lib/signed_packages.mjs';
import {startHost} from './lib/host_process.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';

test('standalone Host runs signed Wasm and rejects missing ports without publishing a route', async t => {
  const kit = signedPackages();
  let host;
  t.after(async () => { await host?.stop(); kit.cleanup(); });
  host = await startHost({...kit.options, skipDefaultPlugins: true});
  const pid = host.child.pid;
  await kit.install(host, ['plugin-tools']);
  const programs = async () => (await host.json('GET', '/api/v1/plugins')).plugins;
  const checkTools = rows => {
    const tools = rows.find(row => row.id === 'agistack.plugin-tools');
    assert.equal(tools?.state, 'active');
    assert.equal(tools.enabled, true);
  };
  checkTools(await programs());
  const job = await installLocalPluginAndWait(host, kit.pack('ptc-wasm'), {acceptRisk: false});
  assert.equal(job.status, 'failed');
  assert.match(job.error, /unavailable guest service: ptc-wasm/);
  const active = await programs();
  assert.ok(!active.some(row => row.id === 'agistack.ptc-wasm'));
  const missing = await host.request('GET', '/api/v1/p/agistack.ptc-wasm/status');
  assert.equal(missing.status, 503);
  assert.equal(missing.json.error, 'plugin_disabled');
  checkTools(active);
  assert.equal(host.child.pid, pid);
});
