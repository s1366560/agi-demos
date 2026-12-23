import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { loadTargets } from '../tests/e2e/lib/public_upgrade_catalog.mjs';
import { publicHost } from '../tests/e2e/lib/public_upgrade_host.mjs';
import { businessProbe } from '../tests/e2e/lib/public_upgrade_probes.mjs';

const pkg = { id:'agistack.cua', version:'0.3.6', signer:'1'.repeat(32), spec:'agistack.cua@0.3.6' };
const permissions = [
  'event:subscribe:host.plugin.activated',
  'event:request:skills.register_runtime',
  'event:request:skills.unregister_runtime',
];

test('cloud upgrades exercise the single Sandbox release once', async () => {
  const sandboxId = 'agistack.cloud-sandbox';
  const cloud = [
    { id:'agistack.cloud-edge', version:'0.2.7' },
    { id:sandboxId, version:'0.2.3' },
  ];
  const calls = [];
  const load = async (id, version) => {
    calls.push([id, version]);
    return { id, version, signer:pkg.signer, client:'fixture' };
  };
  const pairs = await loadTargets(cloud, load);
  const edge = pairs.get('agistack.cloud-edge');
  assert.equal(edge.original.version, '0.2.6');
  assert.equal(edge.updated.version, cloud.find(row => row.id === edge.original.id).version);
  const sandbox = pairs.get(sandboxId);
  assert.equal(sandbox.original.version, '0.2.3');
  assert.equal(sandbox.updated, undefined);
  assert.equal(calls.length, 3);
  const next = await loadTargets([{id:sandboxId, version:'0.2.4'}], load);
  assert.equal(next.get(sandboxId).updated.version, '0.2.4');
  await assert.rejects(loadTargets(cloud, async (id, version) => ({
    ...await load(id, version), signer:version,
  })), /agistack.cloud-edge/);
});

test('Cloud Edge checks Web device history through upgrade and rollback', async () => {
  const devices = [];
  const probe = await businessProbe({
    id:'agistack.cloud-edge', profile:'cloud',
    get:async path => path.endsWith('/devices')
      ? { devices } : { runtime_profile:'cloud', connected:false, tunnel_state:'server_mode' },
    post:async (path, body) => {
      assert.ok(path.endsWith('/devices/presence'));
      devices.push(body);
      return body;
    },
  });
  await probe('original');
  await probe('updated');
  devices.shift();
  await assert.rejects(probe('rollback'), /web/);
});

test('cloud probes check stable Desktop identity and active Sandbox provider', async () => {
  let device_id = 'dev-aa1234567890';
  const probe = await businessProbe({
    id:'agistack.cloud-edge', profile:'desktop',
    get:async () => ({ runtime_profile:'desktop', connected:false, tunnel_state:'disconnected', device_id }),
  });
  await probe('original');
  await probe('updated');
  device_id = 'dev-bb1234567890';
  await assert.rejects(probe('rollback'), /device identity/);

  const sandbox = await businessProbe({
    id:'agistack.cloud-sandbox',
    get:async path => path.endsWith('/providers')
      ? { providers:[{provider_id:'docker', active:false}, {provider_id:'cubesandbox', active:true}] }
      : { active_provider:'cubesandbox', fallback_provider:'docker', fallback_enabled:true },
  });
  await sandbox('original');
});

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'release-review-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const sent = [];
  const report = {
    id:pkg.id, version:pkg.version, signer_key_id:pkg.signer, trusted:true, entries_valid:true,
    installed_version:'0.3.2', compatibility:{state:'compatible'}, package_sha256:'2'.repeat(64),
    added_permissions:permissions.toSorted(), removed_permissions:[],
    update_review:{
      plugin_id:pkg.id, current_version:'0.3.2', target_version:pkg.version,
      previous_signer_key_id:pkg.signer, signer_key_id:pkg.signer,
      expected_sha256:'2'.repeat(64), missing_permissions:[...permissions], review_token:'3'.repeat(64),
    },
  };
  const host = {
    child:{pid:1, exitCode:null, signalCode:null},
    async json(method, path, {json}) {
      if (path.endsWith('/inspect')) return report;
      sent.push(json);
      return {id:'test'};
    },
    async pollPluginTask() { return {status:'done', needs_restart:false}; },
  };
  const api = publicHost({t, host, profile:'desktop', dataDir:dir});
  return {api, host, report, sent, root:dir};
}

test('public upgrades pass the exact signed review only when upgrading across the runtime skills change', async t => {
  const {api, report, sent} = fixture(t);
  await api.update(pkg);
  assert.ok(sent[0].approved_review === report.update_review);
  assert.equal(sent[0].expected_sha256, report.package_sha256);
  assert.equal(sent[0].accept_risk, false);
  report.installed_version = '0.3.5';
  report.added_permissions = [];
  report.update_review = undefined;
  await api.update(pkg);
  assert.ok(!('approved_review' in sent[1]));
});

test('unreviewed grants, changed signer or artifact prevent the update request', async t => {
  for (const alter of [
    r => { r.update_review.missing_permissions.push('sandbox:exec'); },
    r => { r.update_review.previous_signer_key_id = '4'.repeat(32); },
    r => { r.update_review.expected_sha256 = '5'.repeat(64); },
    r => { r.update_review = undefined; },
  ]) {
    const {api, report, sent} = fixture(t);
    alter(report);
    await assert.rejects(api.update(pkg));
    assert.equal(sent.length, 0);
  }
});

test('Skills rollback checks the untouched release before approving the two old tools', async t => {
  const id = 'agistack.skills-rules';
  const original = {id, version:'0.3.0', signer:pkg.signer, spec:id+'@0.3.0'};
  const updated = {id, version:'0.3.4', signer:pkg.signer};
  const next = {artifact:'candidate', revision:'2', previous_artifact:'original'};
  const {api, host, report, root} = fixture(t);
  Object.assign(report, {id, version:original.version});
  await api.install(original);
  const profile = join(root, 'profiles', 'desktop');
  mkdirSync(profile, {recursive:true});
  writeFileSync(join(profile, 'installed-versions.json'), JSON.stringify({packages:{[id]:{
    source:'market:agistack-github', version:updated.version, sha256:next.artifact,
    package_trust:{trusted:true, signer_key_id:pkg.signer},
  }}}));
  const review = {
    plugin_id:id, current_version:updated.version, target_version:original.version,
    previous_signer_key_id:pkg.signer, signer_key_id:pkg.signer, expected_sha256:report.package_sha256,
    missing_permissions:['event:handle:tools.invoke.load_skill', 'event:handle:tools.invoke.read_skill_resource'],
    review_token:'6'.repeat(64),
  };
  const requests = [];
  host.json = async (method, path, {json}) => {
    if (path.endsWith('/plugins')) return {plugins:[{...updated, enabled:true, state:'active'}]};
    if (path.endsWith('/release')) return next;
    assert.ok(path.endsWith('/rollback/2'));
    requests.push(method);
    if (method === 'GET') return review;
    if (json) assert.ok(json === review);
    return {id:json ? 'approved' : 'plain'};
  };
  host.pollPluginTask = async job => job === 'plain'
    ? {status:'failed', error:'parallel release requires additional permissions'}
    : {status:'done', needs_restart:false};
  await api.rollback(id, next.revision, {original, updated, next});
  assert.deepEqual(requests, ['POST', 'GET', 'POST']);
  review.missing_permissions.push('sandbox:exec');
  await assert.rejects(api.rollback(id, next.revision, {original, updated, next}));
  assert.deepEqual(requests.slice(3), ['POST', 'GET']);
});

test('catalog upgrades review only the new journal or layout grant', async t => {
  for (const [name, from, version, permission] of [
    ['orchestration', '0.3.0', '0.3.5', 'storage:journal:self'],
    ['workflows', '0.3.0', '0.3.5', 'storage:journal:self'],
    ['rightbar', '0.2.3', '0.3.2', 'route:register:/layout'],
  ]) {
    const {api, report, sent} = fixture(t);
    const id = 'agistack.' + name;
    const target = {id, version, signer:pkg.signer, spec:id+'@'+version};
    Object.assign(report, {id, version, installed_version:from, added_permissions:[permission]});
    Object.assign(report.update_review, {
      plugin_id:id, current_version:from, target_version:version, missing_permissions:[permission],
    });
    await api.update(target);
    assert.ok(sent[0].approved_review === report.update_review, name);
    report.update_review.missing_permissions.push('storage:kv:self');
    await assert.rejects(api.update(target));
    assert.equal(sent.length, 1);
  }
});

test('Skills adds just the settings view when upgrading from the single-tool release', async t => {
  const {api, report, sent} = fixture(t);
  const id = 'agistack.skills-rules';
  const target = {id, version:'0.3.5', signer:pkg.signer, spec:id+'@0.3.5'};
  Object.assign(report, {id, version:target.version, installed_version:'0.3.4', added_permissions:['ui:view']});
  Object.assign(report.update_review, {
    plugin_id:id, current_version:'0.3.4', target_version:target.version, missing_permissions:['ui:view'],
  });
  await api.update(target);
  assert.ok(sent[0].approved_review === report.update_review);
  report.added_permissions.push('event:handle:tools.invoke.skill');
  report.update_review.missing_permissions.push('event:handle:tools.invoke.skill');
  await assert.rejects(api.update(target));
  assert.equal(sent.length, 1);
});

test('Bot 0.3.0 -> 0.4.0 reviews only the exact 14 new route grants', async t => {
  const {api, report, sent} = fixture(t);
  const id = 'agistack.bot';
  const target = {id, version:'0.4.0', signer:pkg.signer, spec:id+'@0.4.0'};
  const added = [
    'route:register:/bootstrap',
    'route:register:/sections',
    'route:register:/privacy/release',
    'route:register:/rooms/stop',
    'route:register:/rooms/todos',
    'route:register:/rooms/tasks',
    'route:register:/rooms/goal',
    'route:register:/memories/journal',
    'route:register:/memories/undo',
    'route:register:/search',
    'route:register:/side',
    'route:register:/side/{id}',
    'route:register:/usage',
    'route:register:/bots/batch-model',
  ];
  Object.assign(report, {
    id,
    version: target.version,
    installed_version: '0.3.0',
    added_permissions: added.toSorted(),
    removed_permissions: [],
  });
  Object.assign(report.update_review, {
    plugin_id: id,
    current_version: '0.3.0',
    target_version: target.version,
    missing_permissions: [...added],
  });
  await api.update(target);
  assert.ok(sent[0].approved_review === report.update_review);

  report.added_permissions.push('sandbox:exec');
  report.update_review.missing_permissions.push('sandbox:exec');
  await assert.rejects(api.update(target));
  assert.equal(sent.length, 1);

  report.installed_version = '0.4.0';
  report.added_permissions = [];
  report.update_review = undefined;
  await api.update(target);
  assert.ok(!('approved_review' in sent[1]));
});

test('public upgrade baselines isolate obsolete guest contracts and verify Browser gains a UI', async () => {
  const load = async (id,version) => ({id,version,signer:pkg.signer,
    client: id === 'agistack.browser' && version === '0.3.0' ? undefined : 'client'});
  for (const [id, obsolete, first] of [
    ['agistack.cua','0.3.2','0.3.7'],
    ['agistack.workflows','0.3.0','0.3.6'],
  ]) {
    const pair = (await loadTargets([{id,version:first}], load)).get(id);
    assert.equal(pair.rejected.version, obsolete);
    assert.equal(pair.original.version, first);
    assert.equal(pair.updated, undefined);
    const next = (await loadTargets([{id,version:'0.3.8'}], load)).get(id);
    assert.equal(next.original.version, first);
    assert.equal(next.updated.version, '0.3.8');
    await assert.rejects(loadTargets([{id,version:first}], async (id,version) => ({
      ...await load(id,version), signer:version,
    })), new RegExp(id));
  }
  const browser = [{id:'agistack.browser',version:'0.3.9'}];
  const pair = (await loadTargets(browser,load)).get(browser[0].id);
  assert.equal(pair.original.client, undefined);
  assert.equal(pair.updated.client, 'client');
  await assert.rejects(loadTargets(browser, async (id,version) => ({
    ...await load(id,version),client:undefined,
  })), /agistack.browser/);
});

test('Browser verifies the active MCP client bytes and removes the slot after rollback', async t => {
  const {createHash} = await import('node:crypto');
  const {createServer} = await import('node:http');
  const body = 'export const browser = true;';
  const client = createHash('sha256').update(body).digest('hex');
  const id = 'agistack.browser';
  const entry = '/api/v1/plugins/' + id + '/assets/ui/client.mjs?rev=test';
  const assembly = {
    parallel_plugins:[], views:[], settings_sections:[], slots:[{plugin_id:id, module_url:entry}],
  };
  const server = createServer((req, res) => {
    res.writeHead(req.url === entry ? 200 : 404).end(body);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => server.close());
  const host = {
    child:{pid:1}, url:'http://127.0.0.1:' + server.address().port,
    json:async () => assembly, authHeaders:() => ({}),
  };
  const api = publicHost({t,host,profile:'desktop',dataDir:tmpdir()});
  assert.equal(await api.acquire({id,client}), undefined);
  await assert.rejects(api.acquire({id,client:'0'.repeat(64)}));
  await assert.rejects(api.acquire({id}));
  assembly.slots = [];
  assert.equal(await api.acquire({id}), undefined);
});

test('public client and catalog tests only opt loopback Cloud into market Fake DNS', async () => {
  const { publicMarketArgs } = await import('../tests/e2e/lib/public_market.mjs');
  for (const setting of [undefined, '0', '1']) {
    const env = { DEV_MARKET_FAKE_DNS: setting };
    assert.deepEqual(publicMarketArgs('desktop', env), []);
    assert.deepEqual(publicMarketArgs('cloud', env), setting === '1' ? ['--dev-market-fake-dns'] : []);
  }
});

test('Opensky debuts with a single 0.1.0 release and retains workflows across probe stages', async () => {
  const id = 'agistack.opensky';
  const load = async (pluginId, version) => ({ id: pluginId, version, signer: pkg.signer, client: 'client' });
  const debut = (await loadTargets([{ id, version: '0.1.0' }], load)).get(id);
  assert.equal(debut.original.version, '0.1.0');
  assert.equal(debut.updated, undefined);
  const upgraded = (await loadTargets([{ id, version: '0.1.1' }], load)).get(id);
  assert.equal(upgraded.original.version, '0.1.0');
  assert.equal(upgraded.updated.version, '0.1.1');

  const workflows = [];
  const probe = await businessProbe({
    id, profile: 'desktop',
    get: async path => path.endsWith('/status') ? { mounted: true } : workflows,
    post: async (path, body) => {
      assert.ok(path.endsWith('/workflows'));
      const saved = { id: 'wf-' + workflows.length, name: body.name };
      workflows.push(saved);
      return saved;
    },
  });
  await probe('original');
  await probe('updated');
  workflows.shift();
  await assert.rejects(probe('rollback'));
});
