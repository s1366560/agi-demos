import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { checkCssHygiene } from '../../../scripts/lib/css-hygiene.mjs';
import {
  HOST_BOOT_TIMEOUT_MS,
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
  randomSecret,
  terminateChildProcess,
  waitUntil,
} from '../lib/env.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  auditCloudPgAndSandboxContracts,
  auditElectronDecision3AndLifecycle,
  auditFrontendResilience,
  auditUnifiedSpecDecision1,
  auditWorkspaceEnvironment,
  readRustNonTestDir,
  readRustNonTestFile,
} from '../lib/phase_audits.mjs';
import {
  auditAllPluginI18n,
  auditPhase5ChatWorkbench,
  auditPhase5NavigationAndShell,
  auditPhase5UiAndPlugins,
  evaluateLayoutColumnsContract,
} from '../lib/phase_audits_ux.mjs';
import { createLazySignedKit, ensureHostWithPlugins, sendWsTurnAndWait, waitForProcessExit } from '../lib/phase_mocks.mjs';
import { pgFixture } from '../lib/plan_pg.mjs';
import { provisionTenantActors, registerCleanup, selectLocalEcho } from '../lib/scenario_helpers.mjs';
import { auditGeneratedDtos, measureWebBundleGzip, runArchConstraintsGuard } from '../lib/static_audit.mjs';
import { connectRawWs, connectRawWsExpectRejection, connectTicketWs, openSseStream } from '../lib/ws_client.mjs';
import { startCloudReplica, verifyDeviceApproval } from './cloud_edge_fixtures.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

const CANONICAL_WIRES = new Set(['session_event', 'stream_frame', 'projection', 'error']);

function assertCanonicalFrames(frames) {
  assert.ok(Array.isArray(frames) && frames.length > 0, 'Expected non-empty WS frames');
  for (const f of frames) {
    assert.ok(CANONICAL_WIRES.has(f.wire), `Non-canonical WS frame: ${JSON.stringify(f)}`);
  }
}

test('T4-PJOURNEY-03: Decoupled plugin-carried Edge-Cloud hybrid, revocable device tokens, canonical proxy, multi-replica PG and S3 parity, and Electron Desktop Host', async (t) => {
  // Step 1: Static architectural preconditions (Decision #3 + Cloud PG/S3 contracts) & multi-host boot
  const elecAudit = auditElectronDecision3AndLifecycle(REPO_ROOT);
  assert.equal(elecAudit.ok, true, `Electron Decision #3 audit failed:\n${elecAudit.failures.join('\n')}`);
  const pgAudit = auditCloudPgAndSandboxContracts(REPO_ROOT);
  assert.equal(pgAudit.ok, true, `Cloud PG/Sandbox audit failed:\n${pgAudit.failures.join('\n')}`);

  const hasPgMinio = Boolean(
    process.env.TEST_DATABASE_URL && process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT &&
    process.env.AGISTACK_MINIO_FIXTURE_ACCESS && process.env.AGISTACK_MINIO_FIXTURE_SECRET,
  );
  const pgEnv = hasPgMinio ? pgFixture() : undefined;

  const cleanup = registerCleanup(t);
  const deskDirs = await createEphemeralDirs('agistack-j03-desk-');
  cleanup.add(() => deskDirs.cleanup());
  const sharedSecretKey = randomSecret(32);

  const cloudPlugins = ['llm-router', 'agent-runtime', 'memory-graph', 'cloud-edge'];
  const { host: cloudHost, adminAuth: cloudAdminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: cloudPlugins,
    withMockLlm: false,
    env: pgEnv,
    hostOpts: { secretKey: sharedSecretKey },
    kit: sharedKit,
    cleanup,
  });
  await selectLocalEcho(cloudHost, cloudAdminAuth);
  const edgeOrg = await provisionTenantActors(cloudHost, cloudAdminAuth, { tenantId: 't-j03-edge', tenantName: 'Edge Org' });

  const { host: deskHost } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'cloud-edge'],
    dataDir: deskDirs.dataDir,
    workspaceDir: deskDirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  // Step 2: Revocable as_dev_ device token RBAC & dual SSRF / profile guards (F1.4c, F1.4d)
  const mintRes = await cloudHost.request('POST', '/api/v1/auth/device-tokens', {
    auth: edgeOrg.member.auth,
    json: { device_id: 'dev-j03-manual', device_name: 'Manual Check' },
  });
  assert.equal(mintRes.status, 200, `Mint device token failed (${mintRes.status}): ${mintRes.text}`);
  assert.match(mintRes.headers.get('cache-control') || '', /no-store/i);
  assert.ok(mintRes.json?.prefix?.startsWith('as_dev_') && mintRes.json?.token?.startsWith('as_dev_'));
  assert.equal(mintRes.json?.role, 'member');

  assert.equal((await cloudHost.request('POST', '/api/v1/auth/device-tokens', { auth: edgeOrg.viewer.auth, json: { device_id: 'dev-viewer' } })).status, 403);
  assert.equal((await cloudHost.request('POST', '/api/v1/auth/device-tokens', { auth: { bearer: mintRes.json.token }, json: { device_id: 'dev-nested' } })).status, 403);
  const revOne = await cloudHost.json('DELETE', `/api/v1/auth/device-tokens/${mintRes.json.key_id}`, { auth: edgeOrg.member.auth });
  assert.equal(revOne.revoked, true);

  assert.equal((await cloudHost.request('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
    auth: edgeOrg.member.auth, json: { cloud_url: cloudHost.url, token: edgeOrg.member.auth.bearer },
  })).status, 403);
  assert.equal((await deskHost.request('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
    json: { cloud_url: 'http://169.254.169.254/latest/meta-data/', token: 'tok' },
  })).status, 400);
  assert.equal(/PrincipalContext::local_desktop\s*\(/.test(readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/backend/src')).combined), false);

  // Step 3: Decoupled Desktop <-> Cloud binding, canonical proxy, restart continuity & live revocation -> auth_required
  const connRes = await deskHost.json('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
    json: { cloud_url: cloudHost.url, token: edgeOrg.member.auth.bearer, device_name: 'J03 Edge Laptop' },
  });
  const connectedDeviceId = connRes.device_id;
  assert.ok(connectedDeviceId, `Expected device_id from /cloud/connect, got: ${JSON.stringify(connRes)}`);
  await waitUntil(async () => {
    const st = await deskHost.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
    return st.connected === true && st.tunnel_state === 'connected' ? st : null;
  }, { timeoutMs: 10_000, intervalMs: 50, label: 'j03 desktop->cloud connected' });

  const cloudDevs = await cloudHost.json('GET', '/api/v1/p/agistack.cloud-edge/devices', { auth: edgeOrg.member.auth });
  assert.ok((cloudDevs.devices || []).some((d) => d.device_id === connectedDeviceId));

  const { session_id: sid } = await deskHost.createSession({ title: 'J03 Cloud Proxy' });
  await deskHost.json('PUT', `/api/v1/p/agistack.cloud-edge/sessions/${sid}/target`, { json: { mode: 'cloud' } });
  const frames1 = await sendWsTurnAndWait(deskHost, { sessionId: sid, message: 'J03_PROXY_TURN_1' });
  assertCanonicalFrames(frames1);
  const delta1 = frames1.filter((f) => f.wire === 'stream_frame' && f.frame?.frame === 'text_delta').map((f) => f.frame.text || '').join('');
  assert.ok(delta1.includes('J03_PROXY_TURN_1'), `Expected J03_PROXY_TURN_1 in text_delta: ${JSON.stringify(frames1)}`);

  const cloudSessList = await cloudHost.json('GET', '/api/v1/p/agistack.agent-runtime/sessions', { auth: edgeOrg.member.auth });
  const remoteSess = (cloudSessList || []).find((s) => typeof s?.session_id === 'string' && s.session_id.startsWith('cloud-'));
  assert.ok(remoteSess, `Expected remote cloud-* session on Cloud: ${JSON.stringify(cloudSessList)}`);
  const remoteSid = remoteSess.session_id;
  assert.ok(JSON.stringify(await cloudHost.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${remoteSid}/events`, { auth: edgeOrg.member.auth, query: { limit: 50 } })).includes('J03_PROXY_TURN_1'));

  // Restart Desktop host and verify deterministic remote_session_id continuity across restart
  await deskHost.stop({ keepDirs: true });
  const deskRestarted = await startHost({ profile: 'desktop', dataDir: deskDirs.dataDir, workspaceDir: deskDirs.workspaceDir });
  cleanup.add(() => deskRestarted.stop({ keepDirs: true }));
  const restoredDevice = await waitUntil(async () => {
    const st = await deskRestarted.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
    return st.connected === true && st.tunnel_state === 'connected' ? st : null;
  }, { timeoutMs: 10_000, intervalMs: 50, label: 'j03 desktop restart auto-reconnect' });
  assert.equal(restoredDevice.device_id, connectedDeviceId);
  assert.deepEqual((await deskRestarted.json('GET', `/api/v1/p/agistack.cloud-edge/sessions/${sid}/target`)).target, { mode: 'cloud' });

  const frames2 = await sendWsTurnAndWait(deskRestarted, { sessionId: sid, message: 'J03_PROXY_TURN_2' });
  assertCanonicalFrames(frames2);
  const delta2 = frames2.filter((f) => f.wire === 'stream_frame' && f.frame?.frame === 'text_delta').map((f) => f.frame.text || '').join('');
  assert.ok(delta2.includes('J03_PROXY_TURN_2'));
  const remoteEvs2 = JSON.stringify(await cloudHost.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${remoteSid}/events`, { auth: edgeOrg.member.auth, query: { limit: 100 } }));
  assert.ok(remoteEvs2.includes('J03_PROXY_TURN_1') && remoteEvs2.includes('J03_PROXY_TURN_2'), 'F1.4a: deterministic remote_session_id must preserve continuity across Desktop restart');

  // Revoke Desktop device tokens on Cloud -> restart Desktop -> must halt in auth_required
  const revAll = await cloudHost.json('DELETE', `/api/v1/auth/devices/${connectedDeviceId}/tokens`, { auth: edgeOrg.member.auth });
  assert.ok(revAll.revoked_count >= 1, `Expected revoked_count >= 1, got: ${JSON.stringify(revAll)}`);
  await deskRestarted.stop({ keepDirs: true });
  const deskRevoked = await startHost({ profile: 'desktop', dataDir: deskDirs.dataDir, workspaceDir: deskDirs.workspaceDir });
  cleanup.add(() => deskRevoked.stop({ keepDirs: true }));
  const halted = await waitUntil(async () => {
    const st = await deskRevoked.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
    return st.tunnel_state === 'auth_required' && st.connected === false ? st : null;
  }, { timeoutMs: 10_000, intervalMs: 50, label: 'j03 auth_required after device token revoke' });
  assert.equal(halted.tunnel_state, 'auth_required');
  assert.equal(halted.connected, false);

  // Step 4: Tunnel replacement, device-local approval, /sync/status and multi-replica PG+S3.
  const tunnelUrl = `${cloudHost.wsUrl}/api/v1/p/agistack.cloud-edge/ws/device-tunnel`;
  const simHello = {
    type: 'device_hello', device_id: 'dev-j03-sim', device_name: 'J03 Sim', kind: 'desktop',
    platform: process.platform, arch: process.arch, app_version: '0.3.0', capabilities: ['cua', 'browser', 'lsp'], workspaces: ['/tmp/j03'],
  };
  const ws1 = await connectRawWs(tunnelUrl, { headers: cloudHost.authHeaders(edgeOrg.member.auth) });
  cleanup.add(() => ws1.close());
  ws1.sendJson(simHello);
  await ws1.waitForJson((f) => f.type === 'hello_ack');

  const ws2 = await connectRawWs(tunnelUrl, { headers: cloudHost.authHeaders(edgeOrg.member.auth) });
  cleanup.add(() => ws2.close());
  ws2.sendJson(simHello);
  await ws2.waitForJson((f) => f.type === 'hello_ack');
  const heartbeat = setInterval(() => {
    if (!ws2.isClosed()) ws2.sendJson({
      type: 'heartbeat', device_id: simHello.device_id, active_tasks: 0, ts_ms: Date.now(),
    });
  }, 5_000);
  cleanup.add(() => clearInterval(heartbeat));
  await waitUntil(() => ws1.isClosed(), { timeoutMs: 5_000, label: 'j03 zombie ws1 eviction' });

  const task = await cloudHost.json('POST', '/api/v1/p/agistack.cloud-edge/tasks', {
    auth: edgeOrg.member.auth,
    json: { device_id: 'dev-j03-sim', prompt: 'J03 remote task', workspace_hint: '/tmp/j03', timeout_ms: 15_000 },
  });
  const disp = await ws2.waitForJson((f) => f.type === 'task_dispatch' && f.task_id === task.task_id);
  assert.equal(disp.workspace_hint, '/tmp/j03');
  assert.equal(disp.timeout_ms, 15_000);
  ws2.sendJson({ type: 'task_ack', task_id: task.task_id, remote_session_id: 'remote-j03' });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.stream_frame', payload: { wire: 'stream_frame', session_id: 'remote-j03', frame: { frame: 'text_delta', turn: 1, step: 1, text: 'j03-delta' } } });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.projection', payload: { wire: 'projection', session_id: 'remote-j03', snapshot: { plugin_projections: {}, session_id: 'remote-j03', event_count: 2, active_surface_count: 2, current_turn: 1, total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 }, tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0, pending_hitl_calls: ['call_j03_approve'], last_turn_end_reason: 'awaiting_human' } } });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.session_event', payload: { wire: 'session_event', session_id: 'remote-j03', event: { seq: 1, timestamp_ms: Date.now(), event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } } } });

  await verifyDeviceApproval({
    host: cloudHost, auth: edgeOrg.member.auth, ws: ws2,
    taskId: task.task_id, callId: 'call_j03_approve', finalText: 'j03-done',
  });

  assert.equal((await cloudHost.request('GET', '/api/v1/p/agistack.cloud-edge/sync/status', { auth: edgeOrg.member.auth })).status, 200);
  const ceContracts = readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/contracts/src/lib.rs'));
  assert.match(ceContracts, /\bToolInvokeRequest\b/);
  assert.match(ceContracts, /\bToolInvokeResult\b/);

  const mem = await cloudHost.json('POST', '/api/v1/p/agistack.memory-graph/memories', {
    auth: edgeOrg.member.auth, json: { title: 'J03 Replica Mem', content: 'J03_REPLICA_CONTENT', tags: ['j03'] },
  });
  const att = await cloudHost.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${remoteSid}/attachments`, {
    auth: edgeOrg.member.auth,
    json: { filename: 'j03.txt', mime_type: 'text/plain', data_base64: Buffer.from('J03_ATTACHMENT_BYTES').toString('base64') },
  });
  assert.ok(mem.id && att.id);

  if (hasPgMinio) {
    const replicaB = await startCloudReplica({
      primary: cloudHost, auth: edgeOrg.member.auth, pgEnv, secretKey: sharedSecretKey, cleanup,
    });
    await sharedKit.install(replicaB, cloudPlugins, cloudAdminAuth);
    const { ticket } = await cloudHost.issueWsTicket(edgeOrg.member.auth);
    const wsB = await connectTicketWs(`${replicaB.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
    cleanup.add(() => wsB.close());
    assert.equal((await connectRawWsExpectRejection(`${cloudHost.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`)).status, 401);

    const repEvs = await replicaB.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${remoteSid}/events`, { auth: edgeOrg.member.auth, query: { limit: 100 } });
    assert.ok(JSON.stringify(repEvs).includes('J03_PROXY_TURN_2'));
    const repAtt = await replicaB.request('GET', `/api/v1/p/agistack.agent-runtime/attachments/${att.id}`, { auth: edgeOrg.member.auth });
    assert.equal(repAtt.status, 200);
    assert.equal(repAtt.text, 'J03_ATTACHMENT_BYTES');
    const repMems = await replicaB.json('GET', '/api/v1/p/agistack.memory-graph/memories', { auth: edgeOrg.member.auth, query: { q: 'J03_REPLICA_CONTENT', limit: 10 } });
    assert.ok(repMems.some((m) => m.id === mem.id));

    const edge = '/api/v1/p/agistack.cloud-edge';
    const auth = edgeOrg.member.auth;
    const web = { device_id: 'web-j03', kind: 'web', device_name: 'Browser' };
    await cloudHost.json('POST', edge + '/devices/presence', { auth, json: web });
    const peerDevices = await replicaB.json('GET', edge + '/devices', { auth });
    assert.equal(peerDevices.devices.find((d) => d.device_id === simHello.device_id)?.status, 'online');
    assert.equal(peerDevices.devices.find((d) => d.device_id === web.device_id)?.status, 'online');
    await replicaB.json('DELETE', edge + '/devices/' + web.device_id, { auth });
    const afterForget = await cloudHost.json('GET', edge + '/devices', { auth });
    assert.ok(!afterForget.devices.some((d) => d.device_id === web.device_id));
    const cross = {
      device_id: simHello.device_id, prompt: 'J03 cross-replica dispatch',
      idempotency_key: 'j03-cross', workspace_hint: '/tmp/j03', timeout_ms: 15_000,
    };
    const crossTask = await replicaB.json('POST', edge + '/tasks', { auth, json: cross });
    assert.equal(crossTask.status, 'dispatched');
    const tid = crossTask.task_id;
    const dispatch = (f) => f.type === 'task_dispatch' && f.task_id === tid;
    const crossDisp = await ws2.waitForJson(dispatch, 10_000);
    assert.equal(crossDisp.prompt, cross.prompt);
    assert.equal(crossDisp.timeout_ms, cross.timeout_ms);
    assert.equal(crossDisp.workspace_hint, cross.workspace_hint);
    assert.equal(crossDisp.idempotency_key, cross.idempotency_key);
    const replay = await cloudHost.json('POST', edge + '/tasks', { auth, json: cross });
    assert.equal(replay.task_id, tid);
    ws2.sendJson({ type: 'task_ack', task_id: tid, remote_session_id: 'j03-cross-session' });
    ws2.sendJson({ type: 'task_completed', task_id: tid, final_text: 'j03-cross-complete' });
    const settled = await waitUntil(async () => {
      const result = await replicaB.json('GET', edge + '/tasks/' + tid, { auth });
      return result.status === 'completed' ? result : null;
    }, { timeoutMs: 5_000, intervalMs: 50, label: 'j03 cross-replica completion' });
    assert.equal(settled.remote_session_id, 'j03-cross-session');
    assert.equal(settled.final_text, 'j03-cross-complete');
    assert.equal(ws2.jsonFrames.filter(dispatch).length, 1);

    // Forget on the peer while the original host still owns the socket.
    clearInterval(heartbeat);
    const forgotten = await replicaB.json('DELETE', edge + '/devices/' + simHello.device_id, { auth });
    assert.equal(forgotten.removed, true);
    for (const host of [replicaB, cloudHost]) {
      const list = await host.json('GET', edge + '/devices', { auth });
      assert.ok(!list.devices.some(d => d.device_id === simHello.device_id));
      const blocked = await host.request('POST', edge + '/tasks', {
        auth, json: { device_id: simHello.device_id, prompt: 'Must stay offline' },
      });
      assert.equal(blocked.status, 400);
      assert.match(blocked.json.error, /offline/);
    }
    await waitUntil(() => ws2.isClosed(), { timeoutMs: 5_000, label: 'forgotten tunnel closed' });
    const finalList = await replicaB.json('GET', edge + '/devices', { auth });
    assert.ok(!finalList.devices.some(d => d.device_id === simHello.device_id));
    assert.equal((await replicaB.json('GET', edge + '/tasks/' + tid, { auth })).status, 'completed');
  }

  // Step 5: Live Desktop stdin-EOF parent-death watchdog (F1.6c, mandatory AGISTACK_IPC_SECRET per F1.6a)
  const wdDirs = await createEphemeralDirs('agistack-j03-wd-');
  cleanup.add(() => wdDirs.cleanup());
  const child = spawn(
    assertBinaryExists('host'),
    ['--profile', 'desktop', '--bind', '127.0.0.1:0', '--data-dir', wdDirs.dataDir, '--workspace', wdDirs.workspaceDir, '--skip-default-plugins'],
    {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { PATH: process.env.PATH || '/usr/bin:/bin', HOME: wdDirs.rootDir, AGISTACK_IPC_SECRET: randomSecret(32), AGISTACK_MODELS_DEV_OFFLINE: '1' },
    },
  );
  cleanup.add(() => terminateChildProcess(child));

  const ready = await new Promise((resolve, reject) => {
    let buf = '';
    const timer = setTimeout(() => reject(new Error('Watchdog host boot timed out')), HOST_BOOT_TIMEOUT_MS);
    timer.unref?.();
    child.stdout.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      for (const line of buf.split(/\r?\n/)) {
        if (!line.trim().startsWith('{')) continue;
        try { const p = JSON.parse(line); if (p.ready === true && p.url) { clearTimeout(timer); resolve(p); } } catch { /* partial line */ }
      }
    });
    child.once('exit', (code, sig) => { clearTimeout(timer); reject(new Error(`Host exited early (${code}, ${sig})`)); });
  });
  assert.equal((await fetch(`${ready.url}/health`)).status, 200);
  const exitWait = waitForProcessExit(child, 5_000, 'j03 stdin-EOF watchdog');
  const wdStart = Date.now();
  child.stdin.end();
  const exited = await exitWait;
  assert.ok(Date.now() - wdStart <= 5_000);
  assert.ok(exited.code === 0 || exited.signal === 'SIGTERM', `Unexpected watchdog exit: ${JSON.stringify(exited)}`);
});

test('T4-PJOURNEY-04: Mission Control Workbench UX, batched lease and SSE resilience, unified Automations, 100 percent i18n, TSX CSS hygiene, and under-500KB release gate', async (t) => {
  // Step 1: ENV-01 & SPEC-01 Decision #1 unified spec
  const envRes = auditWorkspaceEnvironment(REPO_ROOT);
  assert.equal(envRes.ok, true, `ENV-01 failed:\n${envRes.failures.join('\n')}`);
  const specRes = auditUnifiedSpecDecision1(REPO_ROOT);
  assert.equal(specRes.ok, true, `SPEC-01 failed:\n${specRes.failures.join('\n')}`);

  const cleanup = registerCleanup(t);

  // Step 2: Live Mission Control Desktop workbench
  const { host: deskHost, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'orchestration', 'workflows', 'subagent-team', 'mcp', 'lsp', 'memory-graph', 'rightbar'],
    withMockLlm: true,
    kit: sharedKit,
    cleanup,
  });

  const assembly = await deskHost.json('GET', '/api/v1/ui/assembly');
  const groups = new Set((assembly.views || []).map((v) => v.view?.nav_group ?? v.nav_group).filter(Boolean));
  for (const g of ['work', 'automations', 'environment', 'insights']) {
    assert.ok(groups.has(g), `F5.1a: live /api/v1/ui/assembly missing nav_group '${g}'`);
  }
  const sections = assembly.settings_sections || [];
  for (const pid of ['agistack.tools-workspace', 'agistack.lsp']) {
    const sec = sections.find((s) => s.plugin_id === pid);
    assert.ok(sec && sec.placement === 'settings' && sec.category === 'workspace', `F5.3b: ${pid} missing settings/workspace`);
  }

  const { ticket } = await deskHost.issueWsTicket();
  const uiSse = await openSseStream(`${deskHost.url}/api/v1/ui/stream?topics=host.ui.changed&ticket=${encodeURIComponent(ticket)}`, { headers: { 'Last-Event-ID': '0' } });
  const evSse = await openSseStream(`${deskHost.url}/api/v1/events/stream?topics=host.*`, { headers: { ...deskHost.authHeaders(), 'Last-Event-ID': '0' } });
  cleanup.add(() => uiSse.close());
  cleanup.add(() => evSse.close());
  assert.equal(uiSse.status, 200);
  assert.match(uiSse.headers.get('content-type') || '', /text\/event-stream/i);
  assert.equal(evSse.status, 200);
  assert.match(evSse.headers.get('content-type') || '', /text\/event-stream/i);
  await uiSse.close();
  await evSse.close();

  // Live at_seq turn fork (F5.2d)
  const { session_id: sid } = await deskHost.createSession({ title: 'J04 Workbench Fork' });
  mockLlm.enqueueTurn({ text: 'J04_TURN1_KEEP' });
  assert.equal((await deskHost.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Turn 1' } })).reason, 'completed');
  const turn1EndSeq = (await deskHost.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } })).at(-1).seq;
  mockLlm.enqueueTurn({ text: 'J04_TURN2_PRUNE' });
  assert.equal((await deskHost.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Turn 2' } })).reason, 'completed');
  const forked = await deskHost.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/fork`, { json: { at_seq: turn1EndSeq } });
  const childStr = JSON.stringify(await deskHost.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${forked.session_id}/events`, { query: { limit: 200 } }));
  assert.ok(childStr.includes('J04_TURN1_KEEP') && !childStr.includes('J04_TURN2_PRUNE'));

  // Live unified Automations: all 7 civil-time schedules, detached workflow + cancel, jobs & memory-graph
  const nowIso = new Date().toISOString();
  const futureIso = new Date(Date.now() + 3_600_000).toISOString();
  const schedSpecs = [
    { title: 'j04-after', spec: { kind: 'after', after_seconds: 120, created_at_utc: nowIso } },
    { title: 'j04-at', spec: { kind: 'at', timestamp_utc: futureIso } },
    { title: 'j04-every', spec: { kind: 'every', every_seconds: 120, anchor_utc: nowIso } },
    { title: 'j04-daily', spec: { kind: 'daily', time: '09:30', time_zone: 'UTC' } },
    { title: 'j04-weekly', spec: { kind: 'weekly', time: '10:00', time_zone: 'UTC', weekdays: [1, 3, 5] } },
    { title: 'j04-cron', spec: { kind: 'cron', expression: '0 8 * * 1-5', time_zone: 'UTC' } },
    { title: 'j04-rrule', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [2], time: '14:00', time_zone: 'UTC' } },
  ];
  for (const item of schedSpecs) {
    const cr = await deskHost.json('POST', '/api/v1/p/agistack.orchestration/schedules', { json: { title: item.title, prompt: `Run ${item.title}`, spec: item.spec } });
    assert.ok(cr.id && cr.kind === item.spec.kind);
  }
  assert.equal((await deskHost.json('GET', '/api/v1/p/agistack.orchestration/schedules')).length, 7);

  await deskHost.json('POST', '/api/v1/p/agistack.workflows/workflows', {
    json: { id: 'wf-j04', name: 'J04 WF', description: 'Automations WF', steps: [{ id: 's1', kind: 'agent_prompt', prompt: 'Draft' }, { id: 's2', kind: 'approval_gate', prompt: 'Gate' }] },
  });
  mockLlm.enqueueTurn({ text: 'J04 WF draft done.' });
  const wfRun = await deskHost.json('POST', '/api/v1/p/agistack.workflows/workflows/wf-j04/run', { json: {} });
  const wfRunsRaw = await deskHost.json('GET', '/api/v1/p/agistack.workflows/runs');
  const wfRuns = Array.isArray(wfRunsRaw) ? wfRunsRaw : wfRunsRaw?.runs;
  assert.ok(Array.isArray(wfRuns) && wfRuns.some((r) => r.run_id === wfRun.run_id));
  assert.equal((await deskHost.request('POST', `/api/v1/p/agistack.workflows/runs/${wfRun.run_id}/cancel`, { json: {} })).status, 200);
  assert.ok(Array.isArray(await deskHost.json('GET', '/api/v1/p/agistack.orchestration/jobs', { query: { session_id: sid } })));

  assert.ok((await deskHost.json('POST', '/api/v1/p/agistack.memory-graph/memories', { json: { title: 'J04 Mem', content: 'Graph check', tags: ['j04'] } })).id);
  const graph = await deskHost.json('GET', '/api/v1/p/agistack.memory-graph/graph');
  assert.ok(Array.isArray(graph.nodes) && Array.isArray(graph.edges));

  // Step 3: Live Cloud multi-lease renew-batch & cross-tenant cookie isolation (F1.2, F1.7c)
  const { host: cloudHost, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['mcp', 'rightbar', 'memory-graph'],
    kit: sharedKit,
    cleanup,
  });
  const org1 = await provisionTenantActors(cloudHost, adminAuth, { tenantId: 't-j04-1', tenantName: 'J04 Org 1' });
  const org2 = await provisionTenantActors(cloudHost, adminAuth, { tenantId: 't-j04-2', tenantName: 'J04 Org 2' });
  const cAsm = await cloudHost.json('GET', '/api/v1/ui/assembly', { auth: org1.member.auth });
  const leaseTargets = [
    ...(cAsm.views || []).filter((v) => v.module_url).map((v) => ({ plugin_id: v.plugin_id, scope: `view:${v.full_view_id}`, entry: v.module_url })),
    ...(cAsm.slots || []).filter((s) => s.module_url).map((s) => ({ plugin_id: s.plugin_id, scope: `slot:${s.slot}:${s.id}`, entry: s.module_url })),
  ];
  assert.ok(leaseTargets.length >= 2);
  const o1Leases = [
    await cloudHost.json('POST', '/api/v1/ui/leases', { auth: org1.member.auth, json: leaseTargets[0] }),
    await cloudHost.json('POST', '/api/v1/ui/leases', { auth: org1.member.auth, json: leaseTargets[1] }),
  ];
  const o2Lease = await cloudHost.json('POST', '/api/v1/ui/leases', { auth: org2.member.auth, json: leaseTargets[0] });

  const batchOk = await cloudHost.request('POST', '/api/v1/ui/leases/renew-batch', {
    auth: org1.member.auth,
    json: { leases: o1Leases.map((l) => ({ lease_id: l.lease_id, plugin_id: l.plugin_id, scope: l.scope, entry: l.entry })) },
  });
  assert.equal(batchOk.status, 200);
  assert.match(batchOk.headers.get('cache-control') || '', /no-store/i);
  const itemsOk = batchOk.json?.results ?? batchOk.json?.leases ?? batchOk.json;
  const cookiesOk = typeof batchOk.headers.getSetCookie === 'function' ? batchOk.headers.getSetCookie() : [batchOk.headers.get('set-cookie') || ''];
  for (let i = 0; i < 2; i += 1) {
    assert.ok(itemsOk[i]?.lease?.expires_at_ms >= o1Leases[i].expires_at_ms);
    assert.ok(cookiesOk.some((c) => c.includes(`agistack_modules_${o1Leases[i].lease_id}=`)));
  }

  const batchCross = await cloudHost.request('POST', '/api/v1/ui/leases/renew-batch', {
    auth: org2.member.auth,
    json: {
      leases: [
        { lease_id: o1Leases[0].lease_id, plugin_id: o1Leases[0].plugin_id, scope: o1Leases[0].scope, entry: o1Leases[0].entry },
        { lease_id: o2Lease.lease_id, plugin_id: o2Lease.plugin_id, scope: o2Lease.scope, entry: o2Lease.entry },
      ],
    },
  });
  assert.equal(batchCross.status, 200);
  const crossItems = batchCross.json?.results ?? batchCross.json?.leases ?? batchCross.json;
  const crossCookies = typeof batchCross.headers.getSetCookie === 'function' ? batchCross.headers.getSetCookie() : [];
  assert.ok(!crossItems.find((x) => x.lease_id === o1Leases[0].lease_id)?.lease);
  assert.equal(crossItems.find((x) => x.lease_id === o2Lease.lease_id)?.lease?.lease_id, o2Lease.lease_id);
  assert.equal(crossCookies.some((c) => c.includes(`agistack_modules_${o1Leases[0].lease_id}=`)), false);

  // Step 4: Frontend resilience, layout math, full Phase 5 UX/plugin audits, 100% i18n, TSX CSS hygiene & <500 KB release gate
  const resAudit = auditFrontendResilience(REPO_ROOT);
  assert.equal(resAudit.ok, true, `F1.7 audit failed:\n${resAudit.failures.join('\n')}`);
  const navAudit = auditPhase5NavigationAndShell(REPO_ROOT);
  assert.equal(navAudit.ok, true, `F5.1 audit failed:\n${navAudit.failures.join('\n')}`);
  const chatAudit = auditPhase5ChatWorkbench(REPO_ROOT);
  assert.equal(chatAudit.ok, true, `F5.2 audit failed:\n${chatAudit.failures.join('\n')}`);

  const layout = await evaluateLayoutColumnsContract(REPO_ROOT);
  assert.equal(layout.SIDEBAR_AUTO_COLLAPSE, 1024);
  assert.equal(layout.SIDEBAR_DRAWER_BREAKPOINT, 768);
  assert.equal(layout.wide.leftTrack, 260);
  assert.equal(layout.wide.rightAutoFullscreen, false);
  assert.equal(layout.autoCollapse.leftTrack, 0);
  assert.equal(layout.autoCollapse.rightAutoFullscreen, false);
  assert.ok(layout.autoCollapse.rightTrack >= 300);
  assert.equal(layout.narrow.leftDrawer, true);
  assert.equal(layout.narrow.leftTrack, 0);

  const uxAudit = auditPhase5UiAndPlugins(REPO_ROOT);
  assert.equal(uxAudit.ok, true, `Phase 5 UX audit failed:\n${uxAudit.failures.join('\n')}`);
  assert.deepEqual(uxAudit.windowConfirmHits, []);

  const i18n = auditAllPluginI18n(REPO_ROOT);
  assert.equal(i18n.ok, true, `F5.4d i18n audit failed:\n${i18n.failures.join('\n')}`);
  assert.ok(i18n.checkedUiPlugins.includes('agistack.browser'));

  assert.equal(checkCssHygiene(REPO_ROOT).ok, true);
  const cssDirs = await createEphemeralDirs('agistack-j04-css-');
  cleanup.add(() => cssDirs.cleanup());
  const tmpRepo = path.join(cssDirs.rootDir, 'repo');
  await fsp.mkdir(path.join(tmpRepo, 'apps/web/src/styles'), { recursive: true });
  await fsp.writeFile(path.join(tmpRepo, 'apps/web/src/styles/tokens.css'), ':root {\n  --accent: #111111;\n}\n');
  await fsp.writeFile(
    path.join(tmpRepo, 'apps/web/src/CheckInline.tsx'),
    `export function CheckInline() {\n  return <div style={{ color: '#ef4444', border: '1px solid var(--does-not-exist)' }}><span>&#123;ok&#125;</span></div>;\n}\n`,
  );
  const advCss = checkCssHygiene(tmpRepo);
  assert.equal(advCss.ok, false);
  assert.match(advCss.failures.join('\n'), /#ef4444/i);
  assert.match(advCss.failures.join('\n'), /--does-not-exist/);
  assert.equal(advCss.failures.join('\n').includes('&#123;'), false);

  const dtos = auditGeneratedDtos(REPO_ROOT);
  assert.deepEqual(dtos.orphanTsFiles, []);
  assert.deepEqual(dtos.missingTsFiles, []);
  assert.deepEqual(dtos.serverWireVariants, ['error', 'projection', 'session_event', 'stream_frame']);

  const bundle = measureWebBundleGzip(REPO_ROOT);
  assert.equal(bundle.exists, true);
  assert.ok(bundle.totalGzipBytes > 0 && bundle.totalGzipBytes < 512_000, `Gzipped JS ${bundle.totalGzipBytes} exceeds 512,000`);
  assert.equal(fs.existsSync(path.join(REPO_ROOT, 'apps/web/dist/index.html')), true);
  runArchConstraintsGuard(REPO_ROOT);
  const archProc = spawnSync(process.execPath, [path.join(REPO_ROOT, 'scripts/check-arch-constraints.mjs')], {
    cwd: REPO_ROOT, encoding: 'utf8', timeout: 60_000,
  });
  assert.equal(archProc.status, 0, `check-arch-constraints.mjs failed:\n${archProc.stdout}\n${archProc.stderr}`);
});
