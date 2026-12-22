import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { publicHost } from '../tests/e2e/lib/public_upgrade_host.mjs';

const pkg = { id:'agistack.cua', version:'0.3.6', signer:'1'.repeat(32), spec:'agistack.cua@0.3.6' };
const permissions = [
  'event:subscribe:host.plugin.activated',
  'event:request:skills.register_runtime',
  'event:request:skills.unregister_runtime',
];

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
