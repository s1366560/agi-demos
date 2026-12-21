import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, createEphemeralDirs, waitUntil } from '../lib/env.mjs';
import { createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  auditPhase4ManifestAndRouting,
  auditWorkspaceEnvironment,
  readRustNonTestFile,
} from '../lib/phase_audits.mjs';
import {
  allowLoopbackNetworkPolicy,
  createLazySignedKit,
  ensureHostWithPlugins,
  scriptHttpErrorWithRetryAfter,
  scriptMaxTokensSse,
  sendWsTurnAndWait,
  startMockCubeSandboxServer,
} from '../lib/phase_mocks.mjs';
import { registerCleanup, waitForPendingApproval } from '../lib/scenario_helpers.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

test('T1-PCONT-01: ENV-01 toolchain readiness, panic unwind release profile, and unified .agistack-data.lock lifecycle', async (t) => {
  const envAudit = auditWorkspaceEnvironment(REPO_ROOT);
  assert.equal(envAudit.ok, true, `ENV-01 failed:\n${envAudit.failures.join('\n')}`);

  const phase4 = auditPhase4ManifestAndRouting(REPO_ROOT);
  const panicFailures = phase4.failures.filter((f) => f.includes('F1.6a'));
  assert.deepEqual(panicFailures, [], panicFailures.join('\n'));

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-lock-t1-');
  cleanup.add(() => dirs.cleanup());

  const host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const lockFile = path.join(dirs.dataDir, '.agistack-data.lock');
  assert.equal(fs.existsSync(lockFile), true, `Expected unified lock file ${lockFile} while host is running`);
  const health = await host.json('GET', '/health', { auth: 'none' });
  assert.equal(health.status, 'ok');
  await host.stop({ keepDirs: true });
});

test('T1-PCONT-02: UI lease acquisition, POST /api/v1/ui/leases/renew-batch with Cloud JWT Set-Cookie, and DELETE revocation', async (t) => {
  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'mcp', 'rightbar'],
    kit: sharedKit,
  });

  const assembly = await host.json('GET', '/api/v1/ui/assembly', { auth: adminAuth });
  const leaseTargets = [
    ...(assembly.views || [])
      .filter((v) => v.module_url)
      .map((v) => ({ plugin_id: v.plugin_id, scope: `view:${v.full_view_id}`, entry: v.module_url })),
    ...(assembly.slots || [])
      .filter((s) => s.module_url)
      .map((s) => ({ plugin_id: s.plugin_id, scope: `slot:${s.slot}:${s.id}`, entry: s.module_url })),
  ];
  assert.ok(leaseTargets.length >= 2, `Expected >= 2 UI lease targets for batch renewal, got: ${JSON.stringify(assembly)}`);

  const acquired = [];
  for (const target of leaseTargets.slice(0, 2)) {
    const res = await host.request('POST', '/api/v1/ui/leases', { auth: adminAuth, json: target });
    assert.equal(res.status, 200, `Acquire lease failed (${res.status}): ${res.text}`);
    assert.ok(res.json?.lease_id, 'Expected lease_id in UiLeaseDto');
    acquired.push(res.json);
  }

  const batchRes = await host.request('POST', '/api/v1/ui/leases/renew-batch', {
    auth: adminAuth,
    json: { lease_ids: acquired.map((l) => l.lease_id) },
  });
  assert.equal(batchRes.status, 200, `renew-batch failed (${batchRes.status}): ${batchRes.text}`);
  assert.match(batchRes.headers.get('cache-control') || '', /no-store/i);

  const items = batchRes.json?.results ?? batchRes.json?.leases ?? (Array.isArray(batchRes.json) ? batchRes.json : null);
  assert.ok(Array.isArray(items), `Expected array of lease results, got: ${batchRes.text}`);
  assert.equal(items.length, acquired.length);

  const setCookies = typeof batchRes.headers.getSetCookie === 'function'
    ? batchRes.headers.getSetCookie()
    : [batchRes.headers.get('set-cookie') || ''];
  for (let i = 0; i < acquired.length; i += 1) {
    const entry = items[i];
    assert.equal(entry.lease_id, acquired[i].lease_id);
    assert.ok(entry.lease?.expires_at_ms >= acquired[i].expires_at_ms, 'Expected renewed expires_at_ms');
    assert.ok(
      setCookies.some((c) => c.includes(`agistack_modules_${acquired[i].lease_id}=`)),
      `Expected Set-Cookie for renewed lease ${acquired[i].lease_id}, got: ${JSON.stringify(setCookies)}`,
    );
  }

  const delRes = await host.request('DELETE', `/api/v1/ui/leases/${acquired[0].lease_id}`, { auth: adminAuth });
  assert.equal(delRes.status, 204);
});

test('T1-PCONT-03: PluginTaskQueue drains >100 tasks without worker deadlock and preserves transactional route edits', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-tq-t1-');
  cleanup.add(() => dirs.cleanup());

  const { host } = await ensureHostWithPlugins(t, { profile: 'desktop', cleanup });

  const taskIds = [];
  for (let i = 0; i < 105; i += 1) {
    const task = await host.json('POST', '/api/v1/plugins/install', {
      json: { spec: path.join(dirs.rootDir, `missing-plugin-${i}.agipkg`), accept_risk: false },
    });
    assert.ok(task?.id, `Missing task id on iteration ${i}`);
    taskIds.push(task.id);
  }

  const lastFailed = await host.pollPluginTask(taskIds[taskIds.length - 1], { timeoutMs: 30_000 });
  assert.equal(lastFailed.status, 'failed');

  const listed = await host.json('GET', '/api/v1/plugins/tasks');
  assert.ok(Array.isArray(listed) && listed.length <= 100, `Expected <= 100 retained tasks, got ${listed.length}`);

  const fixture = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.tq-valid', toolName: 'tq_echo' });
  const okTask = await sharedKit.installCustom(host, fixture.id, fixture.dir);
  assert.equal(okTask.status, 'done', `Post-burst install failed: ${okTask.error}`);

  const echoOk = await host.request('POST', `/api/v1/p/${fixture.id}/echo`, { json: { ping: 1 } });
  assert.equal(echoOk.status, 200);

  const off = await host.json('POST', `/api/v1/plugins/${fixture.id}/toggle`, { json: { enabled: false } });
  assert.equal(off.enabled, false);
  const echoOff = await host.request('POST', `/api/v1/p/${fixture.id}/echo`, { json: { ping: 3 } });
  assert.equal(echoOff.status, 503);

  const on = await host.json('POST', `/api/v1/plugins/${fixture.id}/toggle`, { json: { enabled: true } });
  assert.equal(on.enabled, true);
  const echoBack = await host.request('POST', `/api/v1/p/${fixture.id}/echo`, { json: { ping: 4 } });
  assert.equal(echoBack.status, 200);
});

test('T1-PCONT-04: agistack.cloud-edge canonical cloud_proxy WS turn, presence, and persisted binding across restart', async (t) => {
  const cleanup = registerCleanup(t);
  const deskDirs = await createEphemeralDirs('agistack-ce-t1-');
  cleanup.add(() => deskDirs.cleanup());

  const { host: cloudHost, adminAuth: cloudAdminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'agent-runtime', 'cloud-edge'],
    withMockLlm: false,
    kit: sharedKit,
    cleanup,
  });

  const { host: deskHost } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'cloud-edge'],
    dataDir: deskDirs.dataDir,
    workspaceDir: deskDirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  const status = await deskHost.json('GET', '/api/v1/p/agistack.cloud-edge/status');
  assert.equal(status.runtime_profile, 'desktop');
  assert.equal(typeof status.connected, 'boolean');

  // Connect Desktop -> Cloud and wait for async reverse tunnel handshake to reach connected
  const connected = await deskHost.json('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
    json: { cloud_url: cloudHost.url, token: cloudAdminAuth.bearer, device_name: 'E2E Edge Laptop' },
  });
  assert.equal(connected.cloud_url, cloudHost.url, `Expected desktop->cloud connect cloud_url, got: ${JSON.stringify(connected)}`);
  assert.ok(connected.device_id, `Expected desktop device_id from connect, got: ${JSON.stringify(connected)}`);
  const cloudStatus = await waitUntil(
    async () => {
      const st = await deskHost.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
      return st.connected === true && st.tunnel_state === 'connected' ? st : null;
    },
    { timeoutMs: 10_000, intervalMs: 50, label: 'desktop->cloud tunnel connected' },
  );
  assert.equal(cloudStatus.connected, true);
  assert.equal(cloudStatus.tunnel_state, 'connected');

  const deviceId = 'web-e2e-edge-01';
  const presence = await cloudHost.json('POST', '/api/v1/p/agistack.cloud-edge/devices/presence', {
    auth: cloudAdminAuth,
    json: {
      device_id: deviceId, device_name: 'E2E Web Client', kind: 'web',
      platform: process.platform, arch: process.arch, app_version: '0.3.0',
      capabilities: ['browser', 'lsp'], workspaces: [deskDirs.workspaceDir],
    },
  });
  assert.equal(presence.device_id, deviceId);
  const devices = await waitUntil(
    async () => {
      const res = await deskHost.json('GET', '/api/v1/p/agistack.cloud-edge/devices');
      const list = Array.isArray(res?.devices) ? res.devices : [];
      const hasPresence = list.some((d) => d.device_id === deviceId);
      const hasTunnel = list.some((d) => d.device_id === connected.device_id);
      return hasPresence && hasTunnel ? res : null;
    },
    { timeoutMs: 10_000, intervalMs: 50, label: 'deskHost proxied GET /devices with presence and tunnel device' },
  );
  assert.ok(devices.devices.some((d) => d.device_id === deviceId));
  assert.ok(devices.devices.some((d) => d.device_id === connected.device_id));

  // Route a Desktop session to Cloud and verify canonical ServerWireFrame streaming proxy + remote cloud-* execution (F1.4a)
  const { session_id: sid } = await deskHost.createSession({ title: 'Cloud Proxy Turn' });
  const setTarget = await deskHost.json('PUT', `/api/v1/p/agistack.cloud-edge/sessions/${sid}/target`, {
    json: { mode: 'cloud' },
  });
  assert.deepEqual(setTarget.target, { mode: 'cloud' });

  const frames = await sendWsTurnAndWait(deskHost, { sessionId: sid, message: 'CLOUD_PROXY_WIRE_MARKER' });
  const textDeltaFrames = frames.filter(
    (f) => f.wire === 'stream_frame' && f.session_id === sid && f.frame?.frame === 'text_delta',
  );
  const streamedText = textDeltaFrames.map((f) => String(f.frame?.text || '')).join('');
  assert.ok(
    textDeltaFrames.length > 0 && streamedText.includes('CLOUD_PROXY_WIRE_MARKER'),
    `F1.4a: cloud_proxy must publish canonical ServerWireFrame::StreamFrame(text_delta) with turn content, got: ${JSON.stringify(frames)}`,
  );

  const cloudSessions = await cloudHost.json('GET', '/api/v1/p/agistack.agent-runtime/sessions', { auth: cloudAdminAuth });
  const remoteSession = Array.isArray(cloudSessions)
    ? cloudSessions.find((s) => typeof s?.session_id === 'string' && s.session_id.startsWith('cloud-'))
    : null;
  assert.ok(
    remoteSession,
    `F1.4a: expected cloudHost to create/execute a remote cloud-* session, got: ${JSON.stringify(cloudSessions)}`,
  );
  const remoteEvents = await cloudHost.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${remoteSession.session_id}/events`,
    { auth: cloudAdminAuth, query: { limit: 50 } },
  );
  assert.ok(
    JSON.stringify(remoteEvents).includes('CLOUD_PROXY_WIRE_MARKER'),
    `F1.4a: remote session ${remoteSession.session_id} must contain proxied turn marker`,
  );

  // Restart Desktop host on the same dataDir and verify target + cloud binding persist (F1.4c)
  await deskHost.stop({ keepDirs: true });
  const restarted = await startHost({
    profile: 'desktop',
    dataDir: deskDirs.dataDir,
    workspaceDir: deskDirs.workspaceDir,
  });
  cleanup.add(() => restarted.stop({ keepDirs: true }));

  const persistedTarget = await restarted.json('GET', `/api/v1/p/agistack.cloud-edge/sessions/${sid}/target`);
  assert.deepEqual(persistedTarget.target, { mode: 'cloud' });
  const persistedCloud = await restarted.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
  assert.equal(persistedCloud.cloud_url, cloudHost.url, `F1.4c: cloud binding must persist across restart: ${JSON.stringify(persistedCloud)}`);
});

test('T1-PCONT-05: User Decision #4 agistack.cloud-sandbox defaults to cubesandbox with docker fallback, Strict SSRF gate, and persisted configure', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-csbx-t1-');
  cleanup.add(() => dirs.cleanup());
  const cubeMock = await startMockCubeSandboxServer({ mode: 'healthy' });
  cleanup.add(() => cubeMock.close());

  const { host, adminAuth, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['cloud-sandbox'],
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  const initial = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status', { auth: adminAuth });
  assert.equal(initial.active_provider, 'cubesandbox', 'Decision #4: default active_provider must be cubesandbox');
  assert.equal(initial.fallback_provider, 'docker', 'Decision #4: default fallback_provider must be docker');
  assert.equal(initial.fallback_enabled, true, 'Decision #4: fallback_enabled must default to true');
  assert.equal(initial.effective_provider, 'cubesandbox', 'Decision #4: healthy default effective_provider must be cubesandbox');
  assert.equal(initial.degraded, false, 'Decision #4: default degraded must be false');
  assert.equal(initial.fallback_reason, null, 'Decision #4: default fallback_reason must be null');

  const providers = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/providers', { auth: adminAuth });
  assert.ok(providers.providers.some((p) => p.provider_id === 'cubesandbox'));
  assert.ok(providers.providers.some((p) => p.provider_id === 'docker'));

  const configured = await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/configure', {
    auth: adminAuth,
    json: {
      active_provider: 'cubesandbox',
      cubesandbox_api_url: cubeMock.url,
      cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp,
      cubesandbox_proxy_port: cubeMock.proxyPort,
      idle_timeout_secs: 420,
    },
  });
  assert.equal(configured.ok, true);

  // Strict SSRF check BEFORE relaxing Cloud network policy: net-guard must block loopback probe
  const strictTest = await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/test', { auth: adminAuth, json: {} });
  assert.equal(strictTest.healthy, false, 'F1.5d: Strict Cloud policy must block loopback CubeSandbox probe');
  assert.equal(cubeMock.requests.length, 0, 'F1.5d: agistack-net-guard must prevent HTTP hit under Strict policy');

  // Explicitly permit loopback 127.0.0.1 for mock -> POST /test succeeds and hits cubeMock
  await allowLoopbackNetworkPolicy(host, adminAuth);
  const okTest = await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/test', { auth: adminAuth, json: {} });
  assert.equal(okTest.provider_id, 'cubesandbox');
  assert.equal(okTest.healthy, true, `Expected healthy CubeSandbox probe after loopback permit: ${JSON.stringify(okTest)}`);
  assert.equal(
    cubeMock.requests.some((r) => r.method === 'GET' && r.path === '/sandboxes'),
    true,
    'Expected POST /test to hit GET /sandboxes on mock CubeSandbox',
  );

  const list = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/sandboxes', { auth: adminAuth });
  assert.ok(Array.isArray(list.sandboxes), 'GET /sandboxes must return sandboxes array');

  // Restart host against the same dataDir to verify POST /configure persistence (F1.5b)
  await host.stop({ keepDirs: true });
  const restarted = await startHost({
    profile: 'cloud',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    bootstrapAdminEmail: adminEmail,
    bootstrapAdminPassword: adminPassword,
  });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  const login = await restarted.login({ email: adminEmail, password: adminPassword });
  assert.equal(login.status, 200);
  const afterRestart = await restarted.json('GET', '/api/v1/p/agistack.cloud-sandbox/status', {
    auth: { bearer: login.json.token },
  });
  assert.equal(afterRestart.cubesandbox_api_url, cubeMock.url);
  assert.equal(afterRestart.idle_timeout_secs, 420);
});

test('T1-PCONT-06: Cloud profile defaults to NetworkPolicyMode Strict and honors AGISTACK_CORS_ORIGINS', async (t) => {
  const allowedOrigin = 'https://console.agistack.example';
  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    env: { AGISTACK_CORS_ORIGINS: allowedOrigin },
  });

  const policy = await host.json('GET', '/api/v1/security/network-policy', { auth: adminAuth });
  assert.equal(policy.policy?.mode, 'strict', `Cloud network policy must default to strict, got: ${JSON.stringify(policy)}`);

  const ssrfMeta = await host.json('POST', '/api/v1/security/network-policy/test', {
    auth: adminAuth,
    json: { url: 'http://169.254.169.254/latest/meta-data/' },
  });
  assert.equal(ssrfMeta.allowed, false, 'Strict policy must block cloud metadata SSRF');

  const ssrfLoop = await host.json('POST', '/api/v1/security/network-policy/test', {
    auth: adminAuth,
    json: { url: 'http://127.0.0.1:9000/internal' },
  });
  assert.equal(ssrfLoop.allowed, false, 'Strict policy must block loopback SSRF');

  const preflight = await host.request('OPTIONS', '/health', {
    auth: 'none',
    headers: { Origin: allowedOrigin, 'Access-Control-Request-Method': 'GET' },
  });
  assert.equal(
    preflight.headers.get('access-control-allow-origin'),
    allowedOrigin,
    `Expected AGISTACK_CORS_ORIGINS header ${allowedOrigin}, got: ${preflight.headers.get('access-control-allow-origin')}`,
  );
});

test('T1-PCONT-07: LLM HTTP 429 Retry-After and 503 auto-retry to completion, and StopReason MaxTokens preserves text', async (t) => {
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime'],
    withMockLlm: true,
    kit: sharedKit,
  });
  const { session_id: sid } = await host.createSession({ title: 'Retry and MaxTokens' });

  mockLlm.enqueueScript(scriptHttpErrorWithRetryAfter({ status: 429, retryAfter: '1' }));
  mockLlm.enqueueScript(scriptHttpErrorWithRetryAfter({ status: 503, retryAfter: null, errorType: 'server_error', message: 'overloaded' }));
  mockLlm.enqueueTurn({ text: 'Recovered cleanly after 429 and 503.' });

  const turn1 = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Trigger transient retries' },
  });
  assert.equal(turn1.reason, 'completed');
  assert.match(turn1.final_text, /Recovered cleanly after 429 and 503/);
  assert.ok(mockLlm.requests.length >= 3, `Expected >= 3 LLM attempts, got ${mockLlm.requests.length}`);
  const retryDeltaMs = mockLlm.requests[1].timestampMs - mockLlm.requests[0].timestampMs;
  assert.ok(retryDeltaMs >= 800, `F2.1a: Retry-After: 1 must delay retry >= 800ms, got ${retryDeltaMs}ms`);

  mockLlm.enqueueScript(scriptMaxTokensSse({ format: 'openai', text: 'Partial output preserved before length ceiling.' }));
  const turn2 = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Generate long answer hitting max_tokens' },
  });
  assert.notEqual(turn2.reason, 'error', `MaxTokens turn must not fail as hard error: ${JSON.stringify(turn2)}`);
  assert.match(turn2.final_text || '', /Partial output preserved/);
});

test('T1-PCONT-08: Durable HITL approval suspends awaiting_human across restart and resumes cleanly with usage & CostBudget', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-hitl-t1-');
  cleanup.add(() => dirs.cleanup());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true,
    env: { AGISTACK_HITL_INLINE_PARK_MS: '1500' },
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'workspace_write' } });
  const { session_id: sid } = await host.createSession({ title: 'Durable HITL' });

  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_hitl_durable', name: 'bash', arguments: { command: 'printf persisted-ok > approved.txt' } }],
    usage: { prompt_tokens: 120, completion_tokens: 40 },
  });

  const turnPromise = host.request('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Run bash to write approved.txt' },
  });
  const [pending] = await waitForPendingApproval(host, sid);
  assert.equal(pending?.call_id, 'call_hitl_durable');

  const firstRes = await turnPromise;
  assert.equal(firstRes.status, 200);
  assert.equal(firstRes.json?.reason, 'awaiting_human', `Expected awaiting_human suspend, got: ${firstRes.text}`);

  await host.stop({ keepDirs: true });
  const restarted = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  await restarted.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });

  const afterRestartApprovals = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/approvals`);
  assert.ok(afterRestartApprovals.some((a) => a.call_id === 'call_hitl_durable'), 'Pending HITL approval must survive restart');

  mockLlm.enqueueTurn({ text: 'Bash approved and completed.', usage: { prompt_tokens: 160, completion_tokens: 25 } });
  const resolved = await restarted.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sid}/approvals/call_hitl_durable`,
    { json: { decision: 'approve_once' } },
  );
  assert.equal(resolved.reason, 'completed');
  assert.equal(await fsp.readFile(path.join(dirs.workspaceDir, 'approved.txt'), 'utf8'), 'persisted-ok');

  const snap = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}`);
  assert.ok((snap.total_usage?.input_tokens || snap.total_usage?.prompt_tokens || 0) > 0, 'Expected tracked token usage');

  const doomLoopSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/core/src/agent/doom_loop.rs'));
  assert.match(doomLoopSrc, /\bmax_cost_micros\b/, 'F2.2d: CostBudget in doom_loop.rs must define max_cost_micros');
  assert.match(doomLoopSrc, /\bmax_wall_ms\b/, 'F2.2d: CostBudget in doom_loop.rs must define max_wall_ms');
});
