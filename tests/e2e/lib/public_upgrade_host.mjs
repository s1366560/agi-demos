import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { heldTurns } from './public_upgrade_stream.mjs';
import { sha256 } from './public_market.mjs';

const plugins = '/api/v1/plugins';
const leases = '/api/v1/ui/leases';
const networkFailure = /MARKET_DNS_FAILED|MARKET_UNAVAILABLE(?!: \S+ HTTP 4\d\d)|error sending request|failed to download/;

// Only approve the exact changes between the pinned public baselines
// and the new releases. A different permission set needs a fresh review.
const grantChanges = new Map([
  ['agistack.bot', {
    from: '0.3.0',
    added: [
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
    ],
    removed: [],
  }],
  ['agistack.browser', {
    from:'0.3.0', to:'0.3.9', added:['ui:client_module', 'ui:slot:rightbar.tab.body'], removed:[],
  }],
  ['agistack.orchestration', {from:'0.3.0', added:['storage:journal:self'], removed:[]}],
  ['agistack.workflows', {from:'0.3.0', added:['storage:journal:self'], removed:[]}],
  ['agistack.rightbar', {from:'0.2.3', added:['route:register:/layout'], removed:[]}],
  ['agistack.cua', {
    from: '0.3.2',
    added: [
      'event:subscribe:host.plugin.activated',
      'event:request:skills.register_runtime',
      'event:request:skills.unregister_runtime',
    ],
    removed: [],
  }],
  ['agistack.skills-rules', {
    added: [
      'event:intercept:agent.pre_step',
      'event:handle:tools.invoke.skill',
      'event:handle:skills.register_runtime',
      'event:handle:skills.unregister_runtime',
      'event:handle:skills.register_provider',
      'event:handle:skills.unregister_provider',
      'event:subscribe:workspace.file_mutated',
      'event:subscribe:skills.provider.invalidate',
      'event:publish:skills.changed',
      'event:publish:skills.activated',
    ],
    removed: ['event:handle:tools.invoke.load_skill', 'event:handle:tools.invoke.read_skill_resource'],
  }],
]);

function grantsFor(id, from, to) {
  const change = grantChanges.get(id);
  if (id !== 'agistack.skills-rules') {
    return change?.from === from && (!change.to || change.to === to) ? change : undefined;
  }

  // Published 0.3.0–0.3.3 use the two-tool contract. 0.3.4 unifies the
  // tools, and 0.3.5 adds the settings view without changing tools again.
  const settings = ['0.3.5', '0.3.6'].includes(to);
  if (from === '0.3.4' && settings) return { added: ['ui:view'], removed: [] };
  if (!['0.3.0', '0.3.1', '0.3.2', '0.3.3'].includes(from)) return undefined;
  if (to === '0.3.4') return change;
  if (settings) return { added: [...change.added, 'ui:view'], removed: change.removed };
}

function checkReview(review, from, target, digest, permissions) {
  assert.ok(review, 'Missing signed release review for ' + target.id);
  assert.equal(review.plugin_id, target.id);
  assert.equal(review.current_version, from.version);
  assert.equal(review.target_version, target.version);
  assert.equal(review.previous_signer_key_id, from.signer);
  assert.equal(review.signer_key_id, target.signer);
  assert.match(digest, /^[0-9a-f]{64}$/);
  assert.equal(review.expected_sha256, digest);
  assert.deepEqual(review.missing_permissions.toSorted(), permissions.toSorted());
}

function approvedGrantChange(pkg, report) {
  const expected = grantsFor(pkg.id, report.installed_version, pkg.version);
  if (!expected) return {};
  assert.deepEqual(report.added_permissions.toSorted(), expected.added.toSorted());
  assert.deepEqual(report.removed_permissions.toSorted(), expected.removed.toSorted());
  const from = { version: report.installed_version, signer: pkg.signer };
  checkReview(report.update_review, from, pkg, report.package_sha256, expected.added);
  return { approved_review: report.update_review };
}

export async function allowMarketWithLoopbackModel(host, auth) {
  const devMarketDns = process.env.DEV_MARKET_FAKE_DNS === '1';
  // The model runs on loopback, but upgrades still fetch signed releases from the market.
  const path = '/api/v1/security/network-policy';
  const current = await host.json('GET', path, { auth });
  assert.equal(current.policy.mode, 'strict');
  assert.equal(current.dev_market_fake_dns ?? false, devMarketDns);
  const updated = await host.json('PUT', path, { auth, json: {
    revision: current.revision,
    policy: {
      ...current.policy, mode: 'custom', allow_loopback: true,
      allowed_hosts: ['127.0.0.1', 's1366560.github.io', 'github.com', 'release-assets.githubusercontent.com'],
    },
  } });
  assert.equal(updated.policy.allow_synthetic_dns, false);
}

export function publicHost({ t, host, auth, profile, dataDir }) {
  const get = path => host.json('GET', path, { auth });
  const post = (path, json) => host.json('POST', path, { auth, json, timeoutMs: 90000 });
  const pid = host.child.pid;
  const installedDigests = new Map();
  const ledger = join(dataDir, 'profiles', profile, 'installed-versions.json');
  const records = () => existsSync(ledger) ? JSON.parse(readFileSync(ledger, 'utf8')).packages : {};
  const release = id => get(plugins + '/' + id + '/release');
  function running() {
    assert.equal(host.child.pid, pid);
    assert.equal(host.child.exitCode, null);
    assert.equal(host.child.signalCode, null);
  }

  // Only retry reads or a definitively failed download with no installed
  // changes. Never resubmit an ambiguous job or a rollback.
  async function inspect(pkg, updating = false, expectedCompatibility = 'compatible') {
    let report;
    for (let i = 0; ; i++) {
      try {
        report = await post(plugins + '/inspect', { spec: pkg.spec });
        break;
      } catch (err) {
        if (i >= 2 || !networkFailure.test(err.message)) throw err;
        t.diagnostic('Retrying market lookup for ' + pkg.spec);
        await delay(1000 * (i + 1));
      }
    }
    assert.equal(report.id, pkg.id);
    assert.equal(report.version, pkg.version);
    assert.equal(report.signer_key_id, pkg.signer);
    assert.equal(report.trusted, true);
    assert.equal(report.entries_valid, true);
    assert.equal(report.compatibility.state, expectedCompatibility);
    assert.match(report.package_sha256, /^[0-9a-f]{64}$/);
    return {
      expected_sha256: report.package_sha256, allow_incompatible: false, accept_risk: false,
      ...(updating ? approvedGrantChange(pkg, report) : {}),
    };
  }

  async function change(path, json, rejection) {
    const before = records();
    for (let i = 0; ; i++) {
      const job = await post(path, json);
      const task = await host.pollPluginTask(job.id, { auth, timeoutMs: 120000 });
      running();
      if (task.status === 'failed' && !path.includes('/rollback/') && networkFailure.test(task.error) && i < 2) {
        assert.deepEqual(records(), before);
        t.diagnostic('Retrying failed download for ' + path);
        await delay(1000 * (i + 1));
        continue;
      }
      if (rejection) {
        assert.equal(task.status, 'failed');
        assert.match(task.error, rejection);
        assert.deepEqual(records(), before);
        return;
      }
      assert.equal(task.status, 'done', task.error);
      assert.equal(task.needs_restart, false);
      return;
    }
  }

  async function install(pkg) {
    const checked = await inspect(pkg);
    await change(plugins + '/install', { spec: pkg.spec, ...checked });
    installedDigests.set(pkg.spec, checked.expected_sha256);
  }
  const update = async (pkg, rejection) => change(plugins + '/' + pkg.id + '/update',
    { target_version: pkg.version, ...await inspect(pkg, true) }, rejection);
  async function rollback(id, revision, pair) {
    const path = plugins + '/' + id + '/rollback/' + revision;
    if (!pair) return change(path);
    const { original, updated, next } = pair;
    const removed = grantsFor(id, original.version, updated.version)?.removed;
    if (!removed?.length) return change(path);

    // The retired tools lost their grants during upgrade. A rollback must
    // leave the active release untouched until the admin reviews both tools.
    await change(path, undefined, /parallel release requires additional permissions/);
    assert.deepEqual(await installed(updated), next);
    const review = await get(path);
    checkReview(review, updated, original, installedDigests.get(original.spec), removed);
    await change(path, review);
  }

  async function installed(pkg, enabled = true) {
    running();
    const { id, version, signer } = pkg;
    const record = records()[id];
    assert.equal(record.version, version);
    if (pkg.artifact) assert.equal(record.sha256, pkg.artifact, pkg.spec);
    assert.equal(record.source, 'market:agistack-github');
    assert.ok(record.package_trust.trusted && !record.package_trust.risk_accepted);
    assert.equal(record.package_trust.signer_key_id, signer);
    const row = (await get(plugins)).plugins.find(p => p.id === id);
    assert.equal(row?.enabled, enabled, id);
    assert.equal(row.state, enabled ? 'active' : 'disposed', id);
    assert.equal(row.version, version);
    const current = await release(id);
    assert.equal(current.artifact, record.sha256);
    return current;
  }

  async function siblings(target) {
    const installed = records();
    const rows = (await get(plugins)).plugins.filter(p => p.id !== target);
    assert.deepEqual(rows.map(p => p.id).sort(), Object.keys(installed).filter(id => id !== target).sort());
    return Promise.all(rows.sort((a, b) => a.id.localeCompare(b.id)).map(async row => {
      assert.equal(row.state, 'active', row.id);
      const current = await release(row.id);
      assert.equal(current.artifact, installed[row.id].sha256);
      return [row.id, row.version, row.permissions_granted, current.revision, current.artifact];
    }));
  }

  async function acquire(pkg, sessionId) {
    const browser = pkg.id === 'agistack.browser';
    if (!pkg.client && !browser) return;
    const assembly = await get('/api/v1/ui/assembly');
    const entry = [...assembly.views, ...assembly.slots]
      .find(row => row.plugin_id === pkg.id && row.module_url)?.module_url ??
      assembly.settings_sections.find(row => row.plugin_id === pkg.id)?.settings_module_url;
    // MCP programs switch in parallel but their UI is served from the
    // active package. The original Browser release has no client module.
    if (browser) {
      assert.ok(!assembly.parallel_plugins.includes(pkg.id));
      if (!pkg.client) {
        assert.equal(entry, undefined);
        return;
      }
      assert.ok(entry?.startsWith(plugins + '/' + pkg.id + '/assets/ui/client.mjs?rev='));
      await verifyClient(entry, pkg.client);
      return;
    }
    assert.ok(assembly.parallel_plugins.includes(pkg.id));
    assert.ok(entry, pkg.id + ' requires a published client entry');
    const request = { plugin_id: pkg.id, scope: 'page-' + randomUUID(), entry };
    if (assembly.session_plugins.includes(pkg.id)) {
      assert.ok(sessionId, pkg.id + ' requires the creating session');
      request.session_id = sessionId;
    }
    const page = await post(leases, request);
    assert.equal(page.generation, page.assembly.plugin_generations[pkg.id]);
    assert.ok(page.entry.startsWith(plugins + '/' + pkg.id + '/leases/' + page.lease_id + '/modules/'));
    const path = leases + '/' + page.lease_id;
    async function verify(snapshot) {
      assert.equal(snapshot.entry, page.entry);
      assert.equal(snapshot.generation, page.generation);
      assert.equal(snapshot.graph.plugins.find(row => row.plugin_id === pkg.id)?.version, pkg.version);
      await verifyClient(snapshot.entry, pkg.client);
    }
    await verify(page);
    return {
      generation: page.generation,
      renew: async () => verify(await post(path + '/renew')),
      close: async () => {
        const reply = await host.request('DELETE', path, { auth });
        assert.ok(reply.status >= 200 && reply.status < 300);
      },
    };
  }

  async function verifyClient(entry, digest) {
    const response = await fetch(host.url + entry, {
      headers: host.authHeaders(auth), redirect: 'error', signal: AbortSignal.timeout(15000),
    });
    assert.equal(response.status, 200);
    assert.equal(sha256(Buffer.from(await response.arrayBuffer())), digest);
  }

  return { get, post, inspect, install, update, rollback, installed, siblings, acquire, running };
}

export async function exerciseRelease(t, ctx, { original, updated }, probe, segmented = false) {
  const { host, auth, mock, api, gates, sockets } = ctx;
  const { get, acquire, installed, siblings, update, rollback } = api;
  const { id } = original;
  const name = id.slice('agistack.'.length);
  const stable = await siblings(id);
  const pause = heldTurns({ host, auth, get, mock, gates, sockets });
  const before = await installed(original);
  const a = await acquire(original, await probe?.('original'));
  const old = await pause('before-' + name);
  await update(updated);
  const next = await installed(updated);
  assert.ok(BigInt(next.revision) > BigInt(before.revision));
  assert.equal(next.previous_artifact, before.artifact);
  assert.notEqual(next.artifact, before.artifact);
  assert.deepEqual(await siblings(id), stable);
  const newer = await pause('during-' + name, segmented);
  const b = await acquire(updated, await probe?.('updated'));
  if (a) {
    assert.notEqual(a.generation, b.generation);
    await a.renew();
  }
  await old.pending();
  await newer.pending();

  await rollback(id, next.revision, { original, updated, next });
  const back = await installed(original);
  assert.ok(BigInt(back.revision) > BigInt(next.revision));
  assert.equal(back.artifact, before.artifact);
  assert.equal(back.previous_artifact, next.artifact);
  assert.deepEqual(await siblings(id), stable);
  await a?.renew();
  await b?.renew();
  const restored = await acquire(original, await probe?.('rollback'));
  await (await pause('after-' + name)).finish();
  await old.pending();
  await newer.pending();
  await newer.finish();
  await old.finish();
  for (const page of [a, b, restored]) await page?.close();
  api.running();
  t.diagnostic(id + ' ' + original.version + ' -> ' + updated.version + ' -> ' + original.version +
    ', three complete streams, unchanged siblings' + (a ? ', both signed UI leases retained' : ''));
}
