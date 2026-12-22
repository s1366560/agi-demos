import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, createEphemeralDirs, randomSecret, waitUntil } from '../lib/env.mjs';
import { createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  auditCloudPgAndSandboxContracts,
  auditPhase4ManifestAndRouting,
  readRustNonTestDir,
  readRustNonTestFile,
} from '../lib/phase_audits.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
  sendWsTurnAndWait,
  waitForProcessExit,
} from '../lib/phase_mocks.mjs';
import { pgFixture } from '../lib/plan_pg.mjs';
import { registerCleanup } from '../lib/scenario_helpers.mjs';
import { connectRawWs, connectRawWsExpectRejection, connectTicketWs } from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

test('T1-PCONT-09: Linear EventJournal multi-turn replay, WireDispatcher SessionMetaCache, bounded jobs, and graceful SIGTERM drain', async (t) => {
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'orchestration'],
    withMockLlm: true,
    kit: sharedKit,
  });

  const { session_id: sid } = await host.createSession({ title: 'Initial Title' });
  for (let i = 1; i <= 10; i += 1) {
    mockLlm.enqueueTurn({ text: `Reply turn ${i}` });
    const res = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
      json: { message: `Prompt turn ${i}` },
    });
    assert.equal(res.reason, 'completed');
  }

  const events = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, {
    query: { limit: 200 },
  });
  for (let i = 1; i < events.length; i += 1) {
    assert.ok(events[i].seq > events[i - 1].seq, 'EventJournal sequences must be strictly monotonic');
  }

  // Metadata update invalidates WireDispatcher SessionMetaCache and WS streaming stays healthy
  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/title`, { json: { title: 'Renamed Title' } });
  const list = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions');
  assert.equal(list.find((s) => s.session_id === sid)?.title, 'Renamed Title');

  mockLlm.enqueueTurn({ text: 'Post-rename wire frame ok.' });
  const wsFrames = await sendWsTurnAndWait(host, { sessionId: sid, message: 'Stream after rename' });
  assert.ok(
    wsFrames.some((f) => JSON.stringify(f).includes('Post-rename wire frame ok')),
    'WireDispatcher must deliver frames cleanly after session metadata update',
  );

  // Verify F2.3a SessionMetaCache + F2.3d JobsService bounded persistence & evict_idle_slots
  const wireSrc = readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/backend/src/plugin/wire.rs'));
  assert.match(wireSrc, /SessionMetaCache/, 'F2.3a: WireDispatcher must implement SessionMetaCache');
  const orchSvcSrc = readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.orchestration/backend/src')).combined;
  assert.match(orchSvcSrc, /MAX_JOBS|max_jobs|prune_jobs|bounded/i, 'F2.3d: JobsService must bound retained jobs');
  const hostSrc = readRustNonTestDir(path.join(REPO_ROOT, 'apps/host/src')).combined;
  assert.match(hostSrc, /evict_idle_slots/, 'F2.3d: apps/host must schedule periodic evict_idle_slots cleanup');

  const jobs = await host.json('GET', '/api/v1/p/agistack.orchestration/jobs', { query: { session_id: sid } });
  assert.ok(Array.isArray(jobs));

  // F2.3e: Graceful SIGTERM drain MUST exit cleanly with code 0 within 10s
  const exitWait = waitForProcessExit(host.child, 10_000, 'graceful SIGTERM drain');
  host.child.kill('SIGTERM');
  const exited = await exitWait;
  assert.equal(exited.code, 0, `F2.3e: SIGTERM graceful drain must exit with code 0, got: ${JSON.stringify(exited)}`);
});

test('T1-PCONT-10: Detached background Workflows GET /runs + cancel and all 7 civil-time ScheduleSpec kinds', async (t) => {
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'workflows', 'orchestration'],
    withMockLlm: true,
    kit: sharedKit,
  });

  // 1. Register and run workflow with valid WorkflowStep tags & object body, verify GET /runs + cancel
  const wf = await host.json('POST', '/api/v1/p/agistack.workflows/workflows', {
    json: {
      id: 'wf-bg-e2e',
      name: 'Background E2E Workflow',
      description: 'Two-step approval workflow',
      steps: [
        { id: 'step-1', kind: 'agent_prompt', prompt: 'Prepare summary' },
        { id: 'step-gate', kind: 'approval_gate', prompt: 'Approve deployment' },
      ],
    },
  });
  assert.equal(wf.id, 'wf-bg-e2e');

  mockLlm.enqueueTurn({ text: 'Summary prepared.' });
  const run = await host.json('POST', '/api/v1/p/agistack.workflows/workflows/wf-bg-e2e/run', { json: {} });
  assert.ok(run?.run_id, `Expected run_id from workflow run, got: ${JSON.stringify(run)}`);

  const runs = await host.json('GET', '/api/v1/p/agistack.workflows/runs');
  const runsList = Array.isArray(runs) ? runs : runs?.runs;
  assert.ok(Array.isArray(runsList) && runsList.some((r) => r.run_id === run.run_id), 'GET /runs must list persisted workflow run');

  const cancelRes = await host.request('POST', `/api/v1/p/agistack.workflows/runs/${run.run_id}/cancel`, { json: {} });
  assert.equal(cancelRes.status, 200, `Cancel workflow run failed (${cancelRes.status}): ${cancelRes.text}`);

  // 2. All 7 civil-time ScheduleSpec kinds
  const nowIso = new Date().toISOString();
  const futureIso = new Date(Date.now() + 3_600_000).toISOString();
  const specs = [
    { title: 's-after', spec: { kind: 'after', after_seconds: 120, created_at_utc: nowIso } },
    { title: 's-at', spec: { kind: 'at', timestamp_utc: futureIso } },
    { title: 's-every', spec: { kind: 'every', every_seconds: 120, anchor_utc: nowIso } },
    { title: 's-daily', spec: { kind: 'daily', time: '09:30', time_zone: 'UTC' } },
    { title: 's-weekly', spec: { kind: 'weekly', time: '10:00', time_zone: 'UTC', weekdays: [1, 3, 5] } },
    { title: 's-cron', spec: { kind: 'cron', expression: '0 8 * * 1-5', time_zone: 'UTC' } },
    { title: 's-rrule', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [2], time: '14:00', time_zone: 'UTC' } },
  ];
  for (const item of specs) {
    const created = await host.json('POST', '/api/v1/p/agistack.orchestration/schedules', {
      json: { title: item.title, prompt: `Run ${item.title}`, spec: item.spec },
    });
    assert.ok(created.id, `Failed to create schedule ${item.title}`);
    assert.equal(created.kind, item.spec.kind);
  }
  const allSchedules = await host.json('GET', '/api/v1/p/agistack.orchestration/schedules');
  assert.equal(allSchedules.length, 7);
});

test('T1-PCONT-11: Multi-replica Cloud PG+S3 storage, cross-replica stateless WS ticket, and memory-graph contracts', async (t) => {
  const staticCheck = auditCloudPgAndSandboxContracts(REPO_ROOT);
  assert.equal(staticCheck.ok, true, `Cloud PG/Sandbox contract failures:\n${staticCheck.failures.join('\n')}`);

  const hasPgMinio = Boolean(
    process.env.TEST_DATABASE_URL &&
    process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT &&
    process.env.AGISTACK_MINIO_FIXTURE_ACCESS &&
    process.env.AGISTACK_MINIO_FIXTURE_SECRET,
  );
  const pgEnv = hasPgMinio ? pgFixture() : undefined;
  const sharedSecretKey = randomSecret(32);
  const cleanup = registerCleanup(t);

  const { host, adminAuth, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['memory-graph'],
    env: pgEnv,
    hostOpts: { secretKey: sharedSecretKey },
    kit: sharedKit,
    cleanup,
  });

  const ticketRes = await host.request('POST', '/api/v1/ws/ticket', { auth: adminAuth, json: {} });
  assert.equal(ticketRes.status, 200);
  assert.match(ticketRes.headers.get('cache-control') || '', /no-store/i);
  assert.ok(ticketRes.json?.ticket && ticketRes.json.expires_in_secs > 0);

  // When PG+MinIO is configured, boot Replica B sharing SECRET_KEY and redeem Replica A ticket cross-replica
  if (hasPgMinio) {
    const replicaB = await startHost({
      profile: 'cloud',
      env: pgEnv,
      secretKey: sharedSecretKey,
      bootstrapAdminEmail: adminEmail,
      bootstrapAdminPassword: adminPassword,
    });
    cleanup.add(() => replicaB.stop());
    const wsB = await connectTicketWs(`${replicaB.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticketRes.json.ticket)}`);
    cleanup.add(() => wsB.close());
    const replayOnA = await connectRawWsExpectRejection(
      `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticketRes.json.ticket)}`,
    );
    assert.equal(replayOnA.status, 401, `F3.1c: cross-replica replayed WS ticket must return 401, got ${replayOnA.status}`);
  }

  const mem = await host.json('POST', '/api/v1/p/agistack.memory-graph/memories', {
    auth: adminAuth,
    json: { title: 'Arch Note', content: 'Stateless multi-replica ticket verification', tags: ['e2e'] },
  });
  assert.ok(mem.id);
  const found = await host.json('GET', '/api/v1/p/agistack.memory-graph/memories', {
    auth: adminAuth,
    query: { q: 'multi-replica', limit: 10 },
  });
  assert.ok(found.some((m) => m.id === mem.id));
  const graph = await host.json('GET', '/api/v1/p/agistack.memory-graph/graph', { auth: adminAuth });
  assert.ok(Array.isArray(graph.nodes) && Array.isArray(graph.edges));
});

test('T1-PCONT-12: agistack.cloud-edge /ws/device-tunnel hello, heartbeat, streaming wire frames, WaitingApproval relay, hybrid tool bridge, and /sync', async (t) => {
  const { host, cleanup, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['cloud-edge'],
    kit: sharedKit,
  });

  const ws = await connectRawWs(`${host.wsUrl}/api/v1/p/agistack.cloud-edge/ws/device-tunnel`, {
    headers: host.authHeaders(adminAuth),
  });
  cleanup.add(() => ws.close());

  ws.sendJson({
    type: 'device_hello',
    device_id: 'dev-tunnel-t1',
    device_name: 'Tunnel Desktop',
    kind: 'desktop',
    platform: process.platform,
    arch: process.arch,
    app_version: '0.3.0',
    capabilities: ['local_agent', 'cua', 'browser', 'lsp'],
    workspaces: ['/tmp/ws'],
  });
  const helloAck = await ws.waitForJson((f) => f.type === 'hello_ack');
  assert.equal(helloAck.type, 'hello_ack');

  ws.sendJson({ type: 'heartbeat', device_id: 'dev-tunnel-t1', active_tasks: 0, ts_ms: Date.now() });
  const hbAck = await ws.waitForJson((f) => f.type === 'heartbeat_ack');
  assert.equal(hbAck.type, 'heartbeat_ack');

  const dispatched = await host.json('POST', '/api/v1/p/agistack.cloud-edge/tasks', {
    auth: adminAuth,
    json: {
      device_id: 'dev-tunnel-t1',
      prompt: 'Run remote check',
      workspace_hint: '/tmp/ws',
      timeout_ms: 15_000,
    },
  });
  assert.ok(dispatched.task_id);
  const taskMsg = await ws.waitForJson((f) => f.type === 'task_dispatch' && f.task_id === dispatched.task_id);
  assert.equal(taskMsg.workspace_hint, '/tmp/ws');
  assert.equal(taskMsg.timeout_ms, 15_000);

  // Acknowledge task -> running, then stream canonical TaskWireFrame and verify WaitingApproval transition (F3.2b)
  ws.sendJson({ type: 'task_ack', task_id: dispatched.task_id, remote_session_id: 'remote-s1' });
  await waitUntil(
    async () => {
      const cur = await host.json('GET', `/api/v1/p/agistack.cloud-edge/tasks/${dispatched.task_id}`, { auth: adminAuth });
      return cur.status === 'running' ? cur : null;
    },
    { timeoutMs: 5_000, intervalMs: 50, label: 'dispatched task running after task_ack' },
  );

  ws.sendJson({
    type: 'task_wire_frame',
    task_id: dispatched.task_id,
    topic: 'wire.stream_frame',
    payload: { wire: 'stream_frame', session_id: 'remote-s1', frame: { frame: 'text_delta', turn: 1, step: 1, text: 'live-delta' } },
  });
  ws.sendJson({
    type: 'task_wire_frame',
    task_id: dispatched.task_id,
    topic: 'wire.projection',
    payload: {
      wire: 'projection',
      session_id: 'remote-s1',
      snapshot: {
        plugin_projections: {},
        session_id: 'remote-s1',
        event_count: 2,
        active_surface_count: 2,
        current_turn: 1,
        total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: ['call_edge_1'],
        last_turn_end_reason: 'awaiting_human',
      },
    },
  });
  ws.sendJson({
    type: 'task_wire_frame',
    task_id: dispatched.task_id,
    topic: 'wire.session_event',
    payload: {
      wire: 'session_event',
      session_id: 'remote-s1',
      event: {
        seq: 1,
        timestamp_ms: Date.now(),
        event_type: 'turn_end',
        text: null,
        payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } },
      },
    },
  });

  const waitingTask = await waitUntil(
    async () => {
      const cur = await host.json('GET', `/api/v1/p/agistack.cloud-edge/tasks/${dispatched.task_id}`, { auth: adminAuth });
      return cur.status === 'waiting_approval' ? cur : null;
    },
    { timeoutMs: 5_000, intervalMs: 50, label: 'F3.2b task status transition to waiting_approval' },
  );
  assert.equal(waitingTask.status, 'waiting_approval');

  const approveRes = await host.request('POST', `/api/v1/p/agistack.cloud-edge/tasks/${dispatched.task_id}/approve`, {
    auth: adminAuth,
    json: { call_id: 'call_edge_1', decision: 'approve_once' },
  });
  assert.equal(approveRes.status, 200, `F3.2b: remote task approve failed (${approveRes.status}): ${approveRes.text}`);
  const approvalRelay = await ws.waitForJson(
    (f) => f.type === 'task_approval_resolve' && f.task_id === dispatched.task_id && f.call_id === 'call_edge_1',
  );
  assert.equal(approvalRelay.decision, 'approve_once');

  ws.sendJson({ type: 'task_completed', task_id: dispatched.task_id, final_text: 'remote-done' });
  await waitUntil(async () => {
    const cur = await host.json('GET', `/api/v1/p/agistack.cloud-edge/tasks/${dispatched.task_id}`, { auth: adminAuth });
    return cur.status === 'completed' ? cur : null;
  });

  const syncStatus = await host.request('GET', '/api/v1/p/agistack.cloud-edge/sync/status', { auth: adminAuth });
  assert.equal(syncStatus.status, 200, `Expected 200 from /sync/status, got ${syncStatus.status}: ${syncStatus.text}`);

  // F3.2c: Fine-grained hybrid tool bridging frames in cloud-edge contracts
  const ceContracts = readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/contracts/src/lib.rs'));
  assert.match(ceContracts, /\bToolInvokeRequest\b/, 'F3.2c: cloud-edge contracts must define ToolInvokeRequest');
  assert.match(ceContracts, /\bToolInvokeResult\b/, 'F3.2c: cloud-edge contracts must define ToolInvokeResult');
});

test('T1-PCONT-13: CapabilityRegistry routing (zero hardcoded plugin IDs) and Wasm instance pool concurrency', async (t) => {
  const audit = auditPhase4ManifestAndRouting(REPO_ROOT);
  assert.equal(audit.ok, true, `Phase 4 manifest/routing audit failed:\n${audit.failures.join('\n')}`);

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pool-t1-');
  cleanup.add(() => dirs.cleanup());

  const { host } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    kit: sharedKit,
    cleanup,
  });

  const health = await host.json('GET', '/health', { auth: 'none' });
  for (const cap of ['capability:agent-runtime', 'capability:dev-workspace', 'capability:workspace-tools']) {
    assert.ok(
      (health.active_capabilities || []).includes(cap),
      `Expected ${cap} in /health active_capabilities: ${JSON.stringify(health.active_capabilities)}`,
    );
  }

  const fixture = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.pool-echo', toolName: 'pool_echo' });
  const installed = await sharedKit.installCustom(host, fixture.id, fixture.dir);
  assert.equal(installed.status, 'done');

  const results = await Promise.all(
    Array.from({ length: 8 }, (_, idx) =>
      host.json('POST', `/api/v1/p/${fixture.id}/echo`, { json: { seq: idx } }),
    ),
  );
  assert.equal(results.length, 8);
  for (const r of results) assert.equal(r.ok, true);
});

test('T1-PCONT-14: Phase 4 plugin check --strict cross-layer parity, wasm_js response headers, GuestHostApi parity, and uninstall purge', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-p4-t1-');
  cleanup.add(() => dirs.cleanup());

  const { host } = await ensureHostWithPlugins(t, { profile: 'desktop', cleanup });

  sharedKit.cli('check', path.join(REPO_ROOT, 'plugins/agistack.cloud-edge'), '--strict');
  sharedKit.cli('check', path.join(REPO_ROOT, 'plugins/agistack.cloud-sandbox'), '--strict');

  const fixture = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.purge-t1', toolName: 'purge_echo' });
  const origEntry = await fsp.readFile(fixture.entryPath, 'utf8');
  await fsp.writeFile(
    fixture.entryPath,
    origEntry.replace(
      'status: 200,\n    body: {',
      "status: 200,\n    headers: { 'x-e2e-wasm-header': 'preserved-ok' },\n    body: {",
    ),
  );

  const installed = await sharedKit.installCustom(host, fixture.id, fixture.dir);
  assert.equal(installed.status, 'done');

  await host.json('PUT', `/api/v1/plugins/${fixture.id}/config`, {
    json: { config: { prefix: 'p4', api_token: 'secret-token-before-purge' } },
  });
  const echoRes = await host.request('POST', `/api/v1/p/${fixture.id}/echo`, { json: { probe: 'headers' } });
  assert.equal(echoRes.status, 200);
  assert.equal(
    echoRes.headers.get('x-e2e-wasm-header'),
    'preserved-ok',
    `F4.3d: wasm_js HTTP response headers must be forwarded, got: ${echoRes.headers.get('x-e2e-wasm-header')}`,
  );
  assert.equal(echoRes.json?.has_secret, true, 'Expected plugin secret before uninstall');

  const kv = await host.json('POST', `/api/v1/p/${fixture.id}/echo`, {
    json: { op: 'storage_roundtrip', key: 'k1', value: 'v1' },
  });
  assert.equal(kv.value, 'v1');

  const uninst = await host.json('DELETE', `/api/v1/plugins/${fixture.id}`);
  const uninstDone = await host.pollPluginTask(uninst.id);
  assert.equal(uninstDone.status, 'done');

  const reinstalled = await sharedKit.installCustom(host, fixture.id, fixture.dir);
  assert.equal(reinstalled.status, 'done');
  const echoAfter = await host.json('POST', `/api/v1/p/${fixture.id}/echo`, { json: { probe: 'after_purge' } });
  assert.equal(echoAfter.has_secret, false, 'F4.3c: uninstall must purge plugin secrets before reinstall');

  const nativeSdkSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/plugin-sdk/src/native.rs'));
  assert.match(nativeSdkSrc, /\bstorage_delete_many\b/, 'F4.3d: GuestHostApi in native.rs must expose storage_delete_many');

  const { host: chatHost, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime'],
    withMockLlm: true,
    kit: sharedKit,
    cleanup,
  });
  const { session_id: sid } = await chatHost.createSession({ title: 'WS Sanity' });
  mockLlm.enqueueTurn({ text: 'WS ok' });
  const frames = await sendWsTurnAndWait(chatHost, { sessionId: sid, message: 'hi' });
  assert.ok(frames.some((f) => f.wire === 'stream_frame' || f.wire === 'session_event'));
});
