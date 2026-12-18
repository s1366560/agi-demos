import assert from 'node:assert/strict';
import test from 'node:test';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { prepareLocalMarket } from '../../scripts/plugin-local.mjs';
import { randomSecret, waitUntil } from './lib/env.mjs';
import { startHost, startHostExpectFailure } from './lib/host_process.mjs';
import { api, indexId, localId, localProject } from './lib/local_market.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';

test('local market cannot be exposed off loopback or enabled in safe mode', async () => {
  const env = { AGISTACK_LOCAL_MARKET_DIR: tmpdir() };
  const failed = await startHostExpectFailure({ profile: 'cloud', bind: '0.0.0.0:0', env });
  assert.match(failed.stderr, /local market requires a loopback/);
  const safe = await startHost({ profile: 'desktop', disableExternalPlugins: true, env });
  try {
    const indexes = await safe.json('GET', api + '/market/indexes');
    assert.ok(!indexes.some(index => index.kind === 'local_dir'));
  } finally {
    await safe.stop();
  }
});

test('loopback Cloud still rejects untrusted local publishers even with risk acceptance', async t => {
  const { kit, archives, publish } = localProject(t);
  publish(1);
  const { host, adminAuth: auth } = await startCloudWithSuperadmin(t, {
    adminPassword: randomSecret() + '!Aa',
    hostOpts: { ...kit.options, profile: 'cloud', extraArgs: ['--local-market-dir', archives] },
  });
  const search = await host.json('GET', api + '/market/search?index_id=' + indexId, { auth });
  const spec = search.items[0].install_spec;
  const report = await host.json('POST', api + '/inspect', { auth, json: { spec } });
  assert.equal(report.trusted, false);
  const task = await host.json('POST', api + '/install', {
    auth, json: { spec, expected_sha256: report.package_sha256, accept_risk: true },
  });
  const result = await host.pollPluginTask(task.id, { auth });
  assert.equal(result.status, 'failed');
  assert.match(result.error, /untrusted publisher/);
});

test('a fresh development profile seeds its dependencies and trusts a separately published plugin', async t => {
  const home = mkdtempSync(join(tmpdir(), 'agistack-local-boot-'));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const id = 'agistack.plan-todo';
  const options = { home, env: { ...process.env, PLUGIN: id } };
  const published = prepareLocalMarket('publish', [], options);
  const { archives, env } = prepareLocalMarket('desktop', [], options);
  assert.equal(published.archives, archives);
  const host = await startHost({
    profile: 'desktop', dataDir: env.AGISTACK_DATA_DIR, skipDefaultPlugins: false,
    env: {
      HOME: home,
      AGISTACK_LOCAL_MARKET_DIR: env.AGISTACK_LOCAL_MARKET_DIR,
      AGISTACK_SEED_PLUGINS_DIR: env.AGISTACK_SEED_PLUGINS_DIR,
    },
  });
  try {
    const state = await waitUntil(async () => {
      const result = await host.json('GET', api + '/bootstrap');
      return ['completed', 'failed'].includes(result.status) && result;
    }, { label: 'local development profile bootstrap' });
    assert.equal(state.status, 'completed', JSON.stringify(state));
    const search = await host.json('GET', api + '/market/search?index_id=' + indexId);
    assert.deepEqual(search.warnings, []);
    assert.ok(search.items.some(item => item.id === 'agistack.agent-runtime' && item.installed));
    const project = search.items.find(item => item.id === id);
    assert.equal(project.installed, false);
    const spec = project.install_spec;
    const report = await host.json('POST', api + '/inspect', { json: { spec } });
    assert.equal(report.trusted, true);
    const task = await host.json('POST', api + '/install', {
      json: { spec, expected_sha256: report.package_sha256 },
    });
    const result = await host.pollPluginTask(task.id);
    assert.equal(result.status, 'done', result.error);
  } finally {
    await host.stop();
  }
});

test('an identical local reinstall records its selected source and orders numeric prereleases', async t => {
  const { kit, archives, publish } = localProject(t);
  kit.trust(kit.options.dataDir, 'desktop');
  const rc2 = '0.1.0-rc.2';
  const rc10 = '0.1.0-rc.10';
  publish(1, { version: rc2 });
  const host = await startHost({ ...kit.options, extraArgs: ['--local-market-dir', archives] });
  t.after(() => host.stop());
  const file = join(archives, localId + '-' + rc2 + '.agipkg');
  const first = await installLocalPluginAndWait(host, file, { acceptRisk: false });
  assert.equal(first.status, 'done', first.error);
  const select = async () => {
    await host.json('POST', api + '/market/indexes/refresh', { json: { index_id: indexId } });
    const result = await host.json('GET', api + '/market/search?index_id=' + indexId);
    return result.items[0];
  };
  const update = async (item, expected) => {
    const spec = item.install_spec;
    const report = await host.json('POST', api + '/inspect', { json: { spec } });
    const task = await host.json('POST', api + '/' + localId + '/update', {
      json: { local_spec: spec, expected_sha256: report.package_sha256 },
    });
    const result = await host.pollPluginTask(task.id);
    assert.equal(result.status, expected, result.error);
    return result;
  };
  const previous = await select();
  await update(previous, 'done');
  const ledger = JSON.parse(readFileSync(join(host.dataDir, 'profiles/desktop/installed-versions.json')));
  assert.equal(ledger.packages[localId].source, 'market:' + indexId);
  publish(2, { version: rc10 });
  const latest = await select();
  assert.equal(latest.version, rc10);
  assert.equal(latest.update_available, true);
  const toggle = enabled => host.json('POST',api+'/'+localId+'/toggle',{json:{enabled,cascade:false}});
  await toggle(false);
  await update(latest, 'done');
  const hello = '/api/v1/p/'+localId+'/hello';
  assert.equal((await host.request('GET',hello)).status,503);
  assert.match((await update(previous, 'failed')).error, /downgrade rejected/);
  await toggle(true);
  assert.equal((await host.json('GET',hello)).revision,2);
});

test('local market pins inspected archives, replaces the same version and restores failed updates', async t => {
  const { kit, archives, publish } = localProject(t);
  const trust = kit.trust(kit.options.dataDir, 'desktop');
  const opts = { ...kit.options, extraArgs: ['--local-market-dir', archives] };
  let host = await startHost(opts);
  t.after(() => host.stop());
  const get = path => host.json('GET', api + path);
  const post = (path, json) => host.json('POST', api + path, {json});
  const bad = async (path, json) =>
    assert.equal((await host.request('POST', api + path, {json})).status, 400);
  const run = async (path, json, expected = 'done') => {
    const task = await post(path, json);
    assert.equal(task.plugin_id, localId);
    const result = await host.pollPluginTask(task.id);
    assert.equal(result.status, expected, result.error);
    return result;
  };
  const hello = async () => (await host.json('GET', '/api/v1/p/' + localId + '/hello')).revision;
  const refresh = async () => {
    const [status] = await post('/market/indexes/refresh', {index_id: indexId});
    assert.equal(status.id, indexId);
    assert.equal(status.ok, true, status.error);
    const {items} = await get('/market/search?index_id=' + indexId);
    assert.equal(items.length, 1);
    return items[0];
  };
  const inspect = spec => post('/inspect', {spec});
  const update = '/' + localId + '/update';
  const config = '/' + localId + '/config';
  const indexes = await get('/market/indexes');
  const local = indexes.find(i => i.kind === 'local_dir');
  assert.equal(local?.id, indexId);
  assert.ok(!JSON.stringify(indexes).includes(archives));
  assert.equal((await host.request('PUT', api + '/market/indexes', {
    json: [{...local, url: 'file:///tmp'}],
  })).status, 400);
  assert.equal((await get('/market/search?index_id=' + indexId)).total, 0);
  publish(1);
  const one = await refresh();
  const spec = one.install_spec;
  assert.equal(one.versions[0].install_spec, spec);
  const initial = await inspect(spec);
  assert.equal(initial.trusted, true);
  await bad('/install', {spec});
  await run('/install', {spec, expected_sha256: initial.package_sha256});
  assert.equal(await hello(), 1);
  await host.json('PUT', api + config, {json:{config:{label:'preserved'}}});

  // A replacement between preview and confirmation must never silently install.
  publish(2);
  const request = {local_spec:spec, target_version:one.version, expected_sha256:initial.package_sha256};
  await run(update, request, 'failed');
  const two = await refresh();
  assert.equal(two.installed, true);
  assert.equal(two.version, one.version);
  assert.notEqual(two.install_spec, spec);
  await bad('/inspect', {spec});
  const replacement = await inspect(two.install_spec);
  assert.notEqual(replacement.package_sha256, initial.package_sha256);
  const next = { ...request, local_spec:two.install_spec, expected_sha256:replacement.package_sha256 };
  await bad(update, {...next, target_version:'1.0.0'});
  await bad(update, {...next, local_spec:two.install_spec.replace(localId, 'demo.other')});
  await bad(update, {...next, local_spec:'../file.agipkg'});
  await run(update, {...next, expected_sha256:initial.package_sha256}, 'failed');
  const keys = readFileSync(trust);
  writeFileSync(trust, '[]');
  await run(update, {...next, accept_risk:true}, 'failed');
  writeFileSync(trust, keys);
  assert.equal(await hello(), 1);
  await run(update, next);
  assert.equal(await hello(), 2);
  assert.equal((await get(config)).label, 'preserved');
  const ledger = JSON.parse(readFileSync(join(host.dataDir, 'profiles/desktop/installed-versions.json')));
  assert.equal(ledger.packages[localId].source, 'market:' + indexId);
  await bad(update, {});
  publish(3, {fail:true});
  const broken = await refresh();
  const result = await run(update, {...next, local_spec:broken.install_spec,
    expected_sha256:(await inspect(broken.install_spec)).package_sha256}, 'failed');
  assert.match(result.error, /rolled back/);
  assert.equal(await hello(), 2);
  assert.equal((await get(config)).label, 'preserved');

  publish(4, {version:'0.0.9'});
  const older = (await refresh()).versions.find(v => v.version === '0.0.9');
  assert.equal(older.install_spec, undefined);
  // The installer also defends against replaying a selection from before the upgrade.
  const olderSpec = `local-market:${localId}@${older.version}#${older.sha256}`;
  const preview = await inspect(olderSpec);
  await run(update, {target_version:older.version, local_spec:olderSpec,
    expected_sha256:preview.package_sha256}, 'failed');
  await run('/install', {spec:olderSpec, expected_sha256:preview.package_sha256}, 'failed');
  assert.equal(await hello(), 2);

  await host.stop({keepDirs:true});
  host = await startHost(kit.options);
  assert.ok(!(await get('/market/indexes')).some(i => i.id === indexId));
  await bad('/inspect', {spec:two.install_spec});
  await bad('/install', {spec:two.install_spec, expected_sha256:replacement.package_sha256});
  await bad(update, next);
  assert.equal(await hello(), 2);
  assert.equal((await get(config)).label, 'preserved');
});
