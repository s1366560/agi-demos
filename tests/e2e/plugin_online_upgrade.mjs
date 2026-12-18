// Explicit public-market test. Both releases must already be signed and published.
// Only the upstream Chat Completions gateway is simulated. Installs use signed
// index specs, with all compatibility, authorization and trust checks enabled.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { createEphemeralDirs, randomSecret, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { onlineProfileEnv, sha256, verifiedIndex, verifiedPackage } from './lib/public_market.mjs';
import { findEventsByType, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { connectRawWs, connectTicketWs } from './lib/ws_client.mjs';

const router = 'agistack.llm-router';
const agent = 'agistack.agent-runtime';
const tools = 'agistack.tools-workspace';
const plugins = '/api/v1/plugins';
const leases = '/api/v1/ui/leases';
const control = plugins + '/' + router;
const original = '0.3.0';
const patched = '0.3.1';

async function releases() {
  const dir = await createEphemeralDirs('online-release-');
  try {
    const index = await verifiedIndex(dir.rootDir);
    const verify = async (id, version) => {
      const { signer, path } = await verifiedPackage(dir.rootDir, index, id, version);
      const pkg = { id, version, signer, spec: id + '@' + version };
      if (id === router) {
        const sums = execFileSync('tar', ['-xzOf', path, 'CHECKSUMS.sha256'], { encoding: 'utf8' });
        const client = sums.match(/^([a-f0-9]{64})  ui\/client\.mjs$/m);
        assert.ok(client, 'missing signed model settings entry');
        pkg.client = client[1];
      }
      return pkg;
    };
    const one = await verify(router, original);
    const two = await verify(router, patched);
    const unchanged = [await verify(agent, original), await verify(tools, original)];
    return { one, two, unchanged };
  } finally {
    await dir.cleanup();
  }
}

// 0.3.1 normalizes arrays of text parts. Deliver the second array after
// rollback, so finishing with 0.3.0 would lose text or fail the request.
function segmented(gate, first, last) {
  return async (_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
    function send(parts, finish_reason) {
      const content = parts.map(text => ({ type: 'text', text }));
      const choices = [{ index: 0, delta: { content }, finish_reason }];
      response.write('data: ' + JSON.stringify({ id: 'chatcmpl-parts', choices }) + '\n\n');
    }
    send(first, null);
    await gate.promise;
    if (response.destroyed) return;
    send(last, 'stop');
    response.end('data: [DONE]\n\n');
  };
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
      env: onlineProfileEnv(profile, rootDir),
    };
    if (profile === 'desktop') host = await startHost(options);
    else ({ host, adminAuth: auth } = await startCloudWithSuperadmin(t, {
      hostOpts: options, adminPassword: randomSecret() + '!Aa',
    }));
    mock = await startMockLlm();
    const pid = host.child.pid;
    const get = url => host.json('GET', url, { auth });
    const post = (url, json) => host.json('POST', url, { auth, json, timeoutMs: 90000 });
    const ledger = join(dataDir, 'profiles', profile, 'installed-versions.json');
    const records = () => JSON.parse(readFileSync(ledger, 'utf8')).packages;
    const release = id => get(plugins + '/' + id + '/release');
    async function apply(path, body) {
      const job = await post(path, body);
      const result = await host.pollPluginTask(job.id, { auth, timeoutMs: 120000 });
      assert.equal(result.status, 'done', result.error);
      assert.equal(result.needs_restart, false);
      assert.equal(host.child.pid, pid);
      assert.equal(host.child.exitCode, null);
    }
    async function inspect(pkg) {
      const report = await post(plugins + '/inspect', { spec: pkg.spec });
      assert.equal(report.id, pkg.id);
      assert.equal(report.version, pkg.version);
      assert.equal(report.signer_key_id, pkg.signer);
      assert.equal(report.trusted, true);
      assert.equal(report.entries_valid, true);
      assert.equal(report.compatibility.state, 'compatible');
      assert.match(report.package_sha256, /^[0-9a-f]{64}$/);
      return { expected_sha256: report.package_sha256, allow_incompatible: false, accept_risk: false };
    }
    async function active({ id, version, signer }) {
      const record = records()[id];
      assert.equal(record.version, version);
      assert.equal(record.source, 'market:agistack-github');
      assert.ok(record.package_trust.trusted && !record.package_trust.risk_accepted);
      assert.equal(record.package_trust.signer_key_id, signer);
      const plugin = (await get(plugins)).plugins.find(p => p.id === id);
      assert.equal(plugin?.state, 'active', id);
      assert.equal(plugin.version, version);
      const current = await release(id);
      assert.equal(current.artifact, record.sha256);
      return current;
    }
    for (const pkg of [one, ...unchanged]) {
      await apply(plugins + '/install', { spec: pkg.spec, ...await inspect(pkg) });
    }
    const before = await active(one);
    const expected = Object.keys(records()).sort();
    assert.deepEqual(expected, [router, agent, tools].sort());
    const others = await Promise.all(unchanged.map(active));
    async function checkOthers() {
      assert.deepEqual(Object.keys(records()).sort(), expected);
      assert.deepEqual(await Promise.all(unchanged.map(active)), others);
    }
    const reviewed = await inspect(two);
    assert.ok((await host.configureMockLlm(mock, { auth })).ok);
    const leaseVersion = lease => lease.graph.plugins.find(row => row.plugin_id === router)?.version;
    async function verifyEntry(page) {
      const pkg = [one, two].find(item => item.version === leaseVersion(page));
      assert.ok(pkg);
      const response = await fetch(host.url + page.entry, {
        headers: host.authHeaders(auth), redirect: 'error', signal: AbortSignal.timeout(15000),
      });
      assert.equal(response.status, 200);
      assert.equal(sha256(Buffer.from(await response.arrayBuffer())), pkg.client);
    }
    async function acquire(version) {
      const assembly = await get('/api/v1/ui/assembly');
      assert.ok(assembly.parallel_plugins.includes(router));
      const entry = assembly.settings_sections.find(row => row.plugin_id === router).settings_module_url;
      const page = await post(leases, { plugin_id: router, scope: 'page-' + randomUUID(), entry });
      assert.equal(leaseVersion(page), version);
      assert.equal(page.generation, page.assembly.plugin_generations[router]);
      assert.ok(page.entry.startsWith(control + '/leases/' + page.lease_id + '/modules/'));
      await verifyEntry(page);
      return page;
    }
    async function verifyLease(page) {
      const renewed = await post(leases + '/' + page.lease_id + '/renew');
      assert.equal(renewed.entry, page.entry);
      assert.equal(renewed.generation, page.generation);
      assert.equal(leaseVersion(renewed), leaseVersion(page));
      await verifyEntry(renewed);
    }
    async function pause(id, parts = false) {
      await host.createSession({ session_id: id, title: id }, auth);
      const url = host.wsUrl + '/api/v1/ws';
      const ws = auth
        ? await connectTicketWs(url + '?ticket=' + encodeURIComponent((await host.issueWsTicket(auth)).ticket))
        : await connectRawWs(url, { headers: host.authHeaders() });
      sockets.push(ws);
      ws.sendJson({ type: 'subscribe', session_id: id });
      const projection = f => f.wire === 'projection' && f.session_id === id;
      await ws.waitForJson(projection, 10000);
      const gate = Promise.withResolvers();
      gates.push(gate);
      const first = [id, '-start'], last = ['-after', '-switch'];
      const prefix = first.join(''), suffix = last.join('');
      const command = { type: 'send_message', session_id: id, message: 'request-' + id, operation_id: 'op-' + id };
      if (parts) mock.enqueueScript(segmented(gate, first, last));
      else mock.enqueueTurn({ text: [prefix, suffix], beforeChunk: i => i === 1 ? gate.promise : undefined });
      const frames = () => ws.jsonFrames.filter(f => f.session_id === id);
      const text = () => frames().filter(f => f.wire === 'stream_frame' && f.frame.frame === 'text_delta')
        .map(f => f.frame.text).join('');
      ws.sendJson(command);
      await waitUntil(() => text() === prefix, { label: 'initial streamed text ' + id, timeoutMs: 15000 });
      const body = mock.requests.filter(r => r.body?.messages).at(-1).body;
      assert.equal(body.stream, true);
      assert.equal(body.model, 'mock-gpt-4');
      assert.ok(JSON.stringify(body.messages.findLast(m => m.role === 'user')).includes(command.message));
      const events = () => get('/api/v1/p/' + agent + '/sessions/' + id + '/events');
      return {
        async pending() {
          assert.equal(text(), prefix);
          assert.equal(findEventsByType(await events(), 'turn_end').length, 0);
        },
        async finish() {
          gate.resolve();
          await ws.waitForJson(f => projection(f) && f.snapshot.last_turn_end_reason === 'completed', 15000);
          assert.equal(text(), prefix + suffix);
          const rows = await events();
          assert.equal(findEventsByType(rows, 'user_message').length, 1);
          assert.equal(findEventsByType(rows, 'turn_end').length, 1);
          const answers = findEventsByType(rows, 'assistant_message');
          assert.equal(answers.length, 1);
          assert.ok(JSON.stringify(answers[0]).includes(prefix + suffix));
          assert.deepEqual(frames().filter(f => f.wire === 'session_event').map(f => f.event.seq), rows.map(r => r.seq));
        },
      };
    }

    const oldPage = await acquire(original);
    const old = await pause('old');
    await apply(control + '/update', { target_version: patched, ...reviewed });
    const next = await active(two);
    // Release revisions are u64 decimal strings on the wire.
    assert.ok(BigInt(next.revision) > BigInt(before.revision));
    assert.equal(next.previous_artifact, before.artifact);
    assert.notEqual(next.artifact, before.artifact);
    await checkOthers();
    const newPage = await acquire(patched);
    assert.notEqual(newPage.generation, oldPage.generation);
    await verifyLease(oldPage);
    const newer = await pause('new', true);
    await old.pending();
    await newer.pending();
    await apply(control + '/rollback/' + next.revision);
    const back = await active(one);
    assert.ok(BigInt(back.revision) > BigInt(next.revision));
    assert.equal(back.artifact, before.artifact);
    assert.equal(back.previous_artifact, next.artifact);
    await checkOthers();
    await verifyLease(oldPage);
    await verifyLease(newPage);
    const restored = await acquire(original);
    await (await pause('restored')).finish();
    await old.pending();
    await newer.pending();
    await newer.finish();
    await old.finish();
    assert.equal(mock.requests.filter(r => r.body?.messages).length, 3);
    for (const ws of sockets) assert.equal(ws.jsonFrames.filter(f => f.wire === 'error').length, 0);
    for (const page of [oldPage, newPage, restored]) {
      const reply = await host.request('DELETE', leases + '/' + page.lease_id, { auth });
      assert.ok(reply.status >= 200 && reply.status < 300);
    }
    assert.equal(host.child.pid, pid);
    assert.equal(host.child.exitCode, null);
    t.diagnostic('LLM Router ' + original + ' -> ' + patched + ' -> ' + original +
      ', 3 complete streams, both UI leases retained, Agent and Workspace unchanged');
  } finally {
    for (const gate of gates) gate.resolve();
    for (const ws of sockets) await ws.close();
    await host?.stop();
    await mock?.close();
    await dirs.cleanup();
  }
}

test('live signed LLM Router upgrade keeps streams and UI leases across rollback', { timeout: 900000 }, async t => {
  const packages = await releases();
  for (const profile of ['desktop', 'cloud']) await t.test(profile, child => run(child, profile, packages));
});
