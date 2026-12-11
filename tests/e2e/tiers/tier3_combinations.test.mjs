import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import {
  assertBinaryExists,
  createEphemeralDirs,
  randomSecret,
  sleep,
} from '../lib/env.mjs';
import { computeSecretFingerprint, createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import { writeMockAnnotatedMcpServer } from '../lib/mcp_stdio.mjs';
import { startMockLlm } from '../lib/mock_llm.mjs';
import {
  assertCloudStdioBlocked,
  assertCredentialScrubbingEcho,
  assertPermRevokeResponse,
  assertPluginAssetSecurityHeaders,
  collectAllPagedEvents,
  createSteerBarrier,
  extractToolResultText,
  findEventsByType,
  findToolResults,
  getEventData,
  installLocalPluginAndWait,
  provisionTenantActors,
  readProfilePatchYaml,
  registerCleanup,
  startCloudWithSuperadmin,
  startDesktopWithMockLlm,
  verifyHitlOutcome,
  waitForPendingApproval,
} from '../lib/scenario_helpers.mjs';
import {
  connectRawWs,
  connectTicketWs,
  openSseStream,
} from '../lib/ws_client.mjs';

test('T3-COMB-01: Cloud multi-tenant full isolation across HTTP sessions, WS tickets, and SSE streams', async (t) => {
  const { host, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const mockLlm = await startMockLlm();
  cleanup.add(() => mockLlm.close());
  await host.configureMockLlm(mockLlm, { auth: adminAuth });
  mockLlm.setDefaultTurn({ text: 'Isolated tenant response' });

  const alpha = await provisionTenantActors(host, adminAuth, {
    tenantId: 'comb-alpha',
    tenantName: 'Comb Alpha',
  });
  const beta = await provisionTenantActors(host, adminAuth, {
    tenantId: 'comb-beta',
    tenantName: 'Comb Beta',
  });

  const { session_id: sessA } = await host.createSession({ title: 'Alpha Sess' }, alpha.owner.auth);
  const { session_id: sessB } = await host.createSession({ title: 'Beta Sess' }, beta.owner.auth);

  const ticketA = await host.issueWsTicket(alpha.owner.auth);
  const ticketB = await host.issueWsTicket(beta.owner.auth);
  const wsA = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticketA.ticket)}`);
  const wsB = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticketB.ticket)}`);
  cleanup.add(() => wsA.close());
  cleanup.add(() => wsB.close());

  wsA.sendJson({ type: 'subscribe', session_id: sessA });
  wsB.sendJson({ type: 'subscribe', session_id: sessB });
  await wsA.waitForJson((f) => f.wire === 'projection' && f.session_id === sessA, 5000);
  await wsB.waitForJson((f) => f.wire === 'projection' && f.session_id === sessB, 5000);

  const sseA = await openSseStream(`${host.url}/api/v1/events/stream?topics=comb.notice`, {
    headers: host.authHeaders(alpha.owner.auth),
  });
  cleanup.add(() => sseA.close());
  assert.equal(sseA.ok, true);

  await Promise.all([
    host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/messages`, {
      auth: alpha.owner.auth,
      json: { message: 'Alpha private prompt' },
    }),
    host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/messages`, {
      auth: beta.owner.auth,
      json: { message: 'Beta private prompt' },
    }),
  ]);

  await host.json('POST', '/api/v1/events/publish', {
    auth: beta.owner.auth,
    json: { topic: 'comb.notice', payload: { secret: 'BETA_ONLY_SECRET' } },
  });
  await host.json('POST', '/api/v1/events/publish', {
    auth: alpha.owner.auth,
    json: { topic: 'comb.notice', payload: { secret: 'ALPHA_ONLY_OK' } },
  });

  await sseA.waitForEvent((ev) => ev.data.includes('ALPHA_ONLY_OK'), 10_000);
  assert.equal(sseA.events.some((e) => e.data.includes('BETA_ONLY_SECRET')), false);
  assert.equal(wsA.jsonFrames.some((f) => f.session_id === sessB), false);
  assert.equal(wsB.jsonFrames.some((f) => f.session_id === sessA), false);

  const listA = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions', {
    auth: alpha.owner.auth,
  });
  assert.equal(listA.some((s) => s.session_id === sessB), false);
});

test('T3-COMB-02: Plugin secret persistence + [REDACTED] echo + host restart + Cloud RBAC denial for viewer', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-comb02-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-comb-secret' });
  const secretKey = randomSecret(32);
  const adminEmail = 'root@comb02.test';
  const adminPassword = 'RootPass#Comb02';

  let host = await startHost({
    profile: 'cloud',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    secretKey,
    bootstrapAdminEmail: adminEmail,
    bootstrapAdminPassword: adminPassword,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const adminLogin = await host.login({ email: adminEmail, password: adminPassword });
  const adminAuth = { bearer: adminLogin.json.token };
  const actors = await provisionTenantActors(host, adminAuth, {
    tenantId: 'comb02-org',
    tenantName: 'Comb02 Org',
  });

  const task = await installLocalPluginAndWait(host, pkg.dir, { auth: adminAuth });
  assert.equal(task.status, 'done');

  const viewerPut = await host.request('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    auth: actors.viewer.auth,
    json: { config: { prefix: 'hacked', api_token: 'stolen' } },
  });
  assert.equal(viewerPut.status, 403);

  const secretVal = 'cloud-vault-secret-comb02';
  const expectedHash = computeSecretFingerprint(secretVal);
  await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    auth: adminAuth,
    json: { config: { prefix: 'stage1', api_token: secretVal } },
  });
  await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    auth: adminAuth,
    json: { config: { prefix: 'stage2', api_token: '[REDACTED]' } },
  });

  await host.stop({ keepDirs: true });

  host = await startHost({
    profile: 'cloud',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    secretKey,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const relogin = await host.login({ email: adminEmail, password: adminPassword });
  const postAuth = { bearer: relogin.json.token };
  const echo = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    auth: postAuth,
    json: {},
  });
  assert.equal(echo.prefix, 'stage2');
  assert.equal(echo.secret_hash, expectedHash);

  const patchYaml = await readProfilePatchYaml(dirs.dataDir, 'cloud');
  assert.ok(patchYaml !== null);
  assert.equal(patchYaml.includes(secretVal), false);
  assert.equal(patchYaml.includes('[REDACTED]'), false);
});

test('T3-COMB-03: Isolated per-session WorkspaceRootChanged + FsObservationPolicy + SQLite persistence across restart', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-comb03-');
  const wsA = await createEphemeralDirs('agistack-comb03-a-');
  const wsB = await createEphemeralDirs('agistack-comb03-b-');
  cleanup.add(() => dirs.cleanup());
  cleanup.add(() => wsA.cleanup());
  cleanup.add(() => wsB.cleanup());

  await fsp.writeFile(path.join(wsA.workspaceDir, 'shared.txt'), 'A-v1\n', 'utf8');
  await fsp.writeFile(path.join(wsB.workspaceDir, 'shared.txt'), 'B-v1\n', 'utf8');

  const mockLlm = await startMockLlm();
  cleanup.add(() => mockLlm.close());
  const ipcSecret = randomSecret(32);

  let host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));
  await host.configureMockLlm(mockLlm);

  const { session_id: sessA } = await host.createSession({ title: 'Root A' });
  const { session_id: sessB } = await host.createSession({ title: 'Root B' });
  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/meta`, {
    json: { workspace_root: wsA.workspaceDir },
  });
  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/meta`, {
    json: { workspace_root: wsB.workspaceDir },
  });

  // Session A: unread edit fails, then read + edit succeeds in wsA.
  mockLlm.enqueueTurns([
    {
      toolCalls: [
        { id: 'a_unread', name: 'edit', arguments: { path: 'shared.txt', old_text: 'A-v1', new_text: 'fail' } },
      ],
    },
    { toolCalls: [{ id: 'a_read', name: 'read', arguments: { path: 'shared.txt' } }] },
    {
      toolCalls: [
        { id: 'a_edit', name: 'edit', arguments: { path: 'shared.txt', old_text: 'A-v1', new_text: 'A-v2' } },
      ],
    },
    { text: 'Updated A to A-v2' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/messages`, {
    json: { message: 'Edit shared.txt in A' },
  });

  // Session B remains untouched in wsB and reads B-v1.
  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 'b_read', name: 'read', arguments: { path: 'shared.txt' } }] },
    { text: 'Confirmed B-v1' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/messages`, {
    json: { message: 'Read shared.txt in B' },
  });

  assert.equal(await fsp.readFile(path.join(wsA.workspaceDir, 'shared.txt'), 'utf8'), 'A-v2\n');
  assert.equal(await fsp.readFile(path.join(wsB.workspaceDir, 'shared.txt'), 'utf8'), 'B-v1\n');

  await host.stop({ keepDirs: true });

  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const persistedA = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/events`);
  assert.equal(findToolResults(persistedA, 'a_unread')[0].is_error, true);
  assert.equal(findToolResults(persistedA, 'a_edit')[0].is_error, false);
});

test('T3-COMB-04: Mock Annotated MCP server enforces dynamic ToolRiskMetadata in Plan Mode and read_only preset', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const dirs = await createEphemeralDirs('agistack-annot-mcp-');
  cleanup.add(() => dirs.cleanup());

  const srv = await writeMockAnnotatedMcpServer(dirs.rootDir);
  const connected = await host.json('POST', '/api/v1/p/agistack.mcp/servers', {
    json: {
      name: 'annot',
      transport: 'stdio',
      command: srv.command,
      args: srv.args,
      call_timeout_ms: 10_000,
    },
  });
  assert.equal(connected.tool_count, 2);

  const { session_id: sessionId } = await host.createSession({ title: 'Dynamic MCP Risk' });
  await host.json('PUT', `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`, {
    json: { mode: 'plan' },
  });
  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', {
    json: { preset: 'read_only' },
  });

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        { id: 'mcp_ro', name: 'mcp__annot__probe_read', arguments: { key: 'safe' } },
        { id: 'mcp_mut', name: 'mcp__annot__probe_mutate', arguments: { key: 'danger', value: '1' } },
      ],
    },
    { text: 'Evaluated annotated MCP tools' },
  ]);

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Call probe_read and probe_mutate' },
  });

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const roRes = findToolResults(events, 'mcp_ro')[0];
  const mutRes = findToolResults(events, 'mcp_mut')[0];
  assert.ok(roRes && mutRes);
  assert.equal(
    roRes.is_error,
    false,
    `readOnlyHint:true MCP tool should succeed in Plan/ReadOnly mode: ${JSON.stringify(roRes)}`,
  );
  assert.equal(mutRes.is_error, true, 'destructiveHint:true MCP tool must be blocked');
  assert.match(extractToolResultText(mutRes), /PLAN_MODE_ACTIVE|PERMISSION_READ_ONLY/);
});

test('T3-COMB-05: Mid-lifecycle agistack.ptc-wasm toggle disables and restores run_code across turns', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'PTC Mid-Lifecycle' });

  const runPtcTurn = async (callId, expectedErr) => {
    mockLlm.enqueueTurns([
      {
        toolCalls: [
          {
            id: callId,
            name: 'run_code',
            arguments: { source: 'return 21 + 21;' },
          },
        ],
      },
      { text: `Done ${callId}` },
    ]);
    await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
      json: { message: `Execute ${callId}` },
    });
    const events = await host.json(
      'GET',
      `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
    );
    const tr = findToolResults(events, callId)[0];
    assert.ok(tr, `Expected tool_result for ${callId}`);
    const trText = extractToolResultText(tr);
    assert.equal(tr.is_error, expectedErr, `Unexpected is_error for ${callId}: ${JSON.stringify(tr)}`);
    if (expectedErr) {
      assert.equal(/SyntaxError/i.test(trText), false, `Unexpected SyntaxError for ${callId}: ${trText}`);
      assert.match(
        trText,
        /not registered|no active plugin|unknown|disabled|not found|unavailable|unregistered|no tool/i,
      );
    } else {
      assert.match(trText, /\b42\b/, `Expected run_code output 42 for ${callId}, got: ${trText}`);
    }
  };

  await runPtcTurn('ptc_step_1_on', false);

  await host.json('POST', '/api/v1/plugins/agistack.ptc-wasm/toggle', {
    json: { enabled: false, cascade: false },
  });
  await runPtcTurn('ptc_step_2_off', true);

  await host.json('POST', '/api/v1/plugins/agistack.ptc-wasm/toggle', {
    json: { enabled: true, cascade: false },
  });
  await runPtcTurn('ptc_step_3_on', false);
});

test('T3-COMB-06: Live steering + WS after_seq reconnect + backward pagination agree on exact monotonic seqs', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Seq Consistency' });

  const ws1 = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
  cleanup.add(() => ws1.close());
  ws1.sendJson({ type: 'subscribe', session_id: sessionId });
  await ws1.waitForJson((f) => f.wire === 'projection' && f.session_id === sessionId, 5000);

  const barrier = createSteerBarrier(5000);
  mockLlm.enqueueTurns([
    {
      text: ['s1 ', 's2 ', 's3 '],
      chunkDelayMs: 20,
      onChunkSent: barrier.onChunkSent,
    },
    { text: 'Steered step 2 finished' },
  ]);

  const turnPromise = host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Run steered turn' } },
  );
  await barrier.firstChunkSent;
  try {
    await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/steer`, {
      json: { message: 'Finish quickly' },
      timeoutMs: 2500,
    });
  } finally {
    barrier.release();
  }
  await turnPromise;

  const end1 = await ws1.waitForJson(
    (f) => f.wire === 'session_event' && f.event?.event_type === 'turn_end',
    10_000,
  );
  const pivotSeq = end1.event.seq;
  await ws1.close();

  mockLlm.enqueueTurn({ text: 'Post-disconnect turn' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Second turn' },
  });

  const ws2 = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
  cleanup.add(() => ws2.close());
  ws2.sendJson({ type: 'subscribe', session_id: sessionId, after_seq: pivotSeq });
  await ws2.waitForJson(
    (f) => f.wire === 'session_event' && f.event?.seq > pivotSeq && f.event?.event_type === 'turn_end',
    10_000,
  );
  const replayedSeqs = ws2.jsonFrames
    .filter((f) => f.wire === 'session_event')
    .map((f) => f.event.seq);

  // Walk full backward pagination and compare monotonic seqs.
  const paged = await collectAllPagedEvents(host, sessionId, { limit: 3, maxPages: 20 });
  const allSeqs = paged.map((e) => e.seq);
  for (let i = 1; i < allSeqs.length; i += 1) {
    assert.equal(allSeqs[i], allSeqs[i - 1] + 1, 'Sequence numbers must be strictly contiguous');
  }
  assert.deepEqual(
    replayedSeqs,
    allSeqs.filter((s) => s > pivotSeq),
  );
});

test('T3-COMB-07: External wasm_js plugin sandboxed UI asset, permission revocation, and Safe Mode suppression', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-comb07-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-comb-ui-perm' });
  const ipcSecret = randomSecret(32);

  let host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const task = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(task.status, 'done');

  const assetRes = await host.request('GET', `/api/v1/plugins/${pkg.id}/assets/ui/index.html`);
  assert.equal(assetRes.status, 200);
  assertPluginAssetSecurityHeaders(assetRes);

  const echoBefore = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: { pre: 1 } });
  assert.equal(echoBefore.status, 200, `Expected 200 before revoking route permission, got ${echoBefore.status}`);
  assert.equal(echoBefore.json?.ok, true);

  const revokeRes = await host.request('PUT', `/api/v1/plugins/${pkg.id}/permissions`, {
    json: { granted_permissions: ['ui:view'] },
  });
  assertPermRevokeResponse(revokeRes);
  const revokedEcho = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} });
  assert.ok(
    revokedEcho.status === 403 || revokedEcho.status === 404 || revokedEcho.status === 503,
    `Expected strict 403/404/503 after revoking route permission, got ${revokedEcho.status}`,
  );

  await host.stop({ keepDirs: true });

  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
    disableExternalPlugins: true,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const health = await host.json('GET', '/health', { auth: 'none' });
  assert.equal(health.active_plugins.includes(pkg.id), false);
});

test('T3-COMB-08: HITL approval flow enforces agent-runtime:write RBAC (viewer denied 403, member approves)', async (t) => {
  // Part 1: Cloud HITL RBAC (viewer denied 403, member resolves with deny — no Docker daemon dependency).
  const { host: cloud, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const cloudLlm = await startMockLlm();
  cleanup.add(() => cloudLlm.close());
  await cloud.configureMockLlm(cloudLlm, { auth: adminAuth });
  await cloud.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', {
    auth: adminAuth,
    json: { preset: 'workspace_write' },
  });

  const actors = await provisionTenantActors(cloud, adminAuth, {
    tenantId: 'hitl-tenant',
    tenantName: 'HITL Tenant',
  });
  const { session_id: cloudSess } = await cloud.createSession({ title: 'HITL RBAC' }, actors.member.auth);
  cloudLlm.enqueueTurns([
    { toolCalls: [{ id: 'hitl_cloud_bash', name: 'bash', arguments: { command: 'echo denied' } }] },
    { text: 'Command denied cleanly' },
  ]);
  const cloudTurn = cloud.request(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${cloudSess}/messages`,
    { auth: actors.member.auth, json: { message: 'Attempt bash in Cloud' } },
  );
  const cloudPending = await waitForPendingApproval(cloud, cloudSess, { auth: actors.member.auth });
  assert.equal(cloudPending[0].tool_name, 'bash');

  const viewerAttempt = await cloud.request(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${cloudSess}/approvals/${cloudPending[0].call_id}`,
    { auth: actors.viewer.auth, json: { decision: 'approve_once' } },
  );
  assert.equal(viewerAttempt.status, 403);

  await cloud.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${cloudSess}/approvals/${cloudPending[0].call_id}`,
    { auth: actors.member.auth, json: { decision: 'deny' } },
  );
  const cloudTurnRes = await cloudTurn;
  assert.equal(cloudTurnRes.status, 200);
  assert.equal(cloudTurnRes.json?.reason, 'completed');
  await verifyHitlOutcome(cloud, cloudSess, 'hitl_cloud_bash', {
    auth: actors.member.auth,
    expectError: true,
  });

  // Part 2: Desktop HITL execution (workspace_write + bash -> approve_once -> hitl_ok).
  const { host: desktop, mockLlm: deskLlm } = await startDesktopWithMockLlm(t);
  await desktop.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', {
    json: { preset: 'workspace_write' },
  });
  const { session_id: deskSess } = await desktop.createSession({ title: 'Desktop HITL Approve' });
  deskLlm.enqueueTurns([
    { toolCalls: [{ id: 'hitl_desk_bash', name: 'bash', arguments: { command: 'echo hitl_ok' } }] },
    { text: 'Command executed after approval' },
  ]);
  const deskTurn = desktop.request(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${deskSess}/messages`,
    { json: { message: 'Run echo hitl_ok' } },
  );
  const deskPending = await waitForPendingApproval(desktop, deskSess);
  assert.equal(deskPending[0].tool_name, 'bash');
  await desktop.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${deskSess}/approvals/${deskPending[0].call_id}`,
    { json: { decision: 'approve_once' } },
  );
  const deskTurnRes = await deskTurn;
  assert.equal(deskTurnRes.status, 200);
  assert.equal(deskTurnRes.json?.reason, 'completed');
  await verifyHitlOutcome(desktop, deskSess, 'hitl_desk_bash', {
    expectError: false,
    expectOutputMatch: /hitl_ok/,
  });
});

test('T3-COMB-09: agistack.mcp execd/mount succeeds in desktop (10 tools) while cloud blocks stdio MCP', async (t) => {
  const execdBin = assertBinaryExists('execd');
  const cleanup = registerCleanup(t);

  const desktopHost = await startHost({ profile: 'desktop' });
  cleanup.add(() => desktopHost.stop());

  const mounted = await desktopHost.json('POST', '/api/v1/p/agistack.mcp/execd/mount', {
    json: {
      name: 'desktop_execd',
      mode: 'local',
      workspace_root: desktopHost.workspaceDir,
      binary_path: execdBin,
      call_timeout_ms: 10_000,
    },
  });
  assert.equal(mounted.name, 'desktop_execd');
  assert.equal(mounted.tool_count, 10);

  const servers = await desktopHost.json('GET', '/api/v1/p/agistack.mcp/servers');
  assert.ok(servers.some((s) => s.name === 'desktop_execd' && s.tool_count === 10));

  const removed = await desktopHost.json('DELETE', '/api/v1/p/agistack.mcp/servers/desktop_execd');
  assert.equal(removed.removed, true);

  const { host: cloudHost, adminAuth } = await startCloudWithSuperadmin(t);
  const blockedStdio = await cloudHost.request('POST', '/api/v1/p/agistack.mcp/servers', {
    auth: adminAuth,
    json: { name: 'cloud_execd', transport: 'stdio', command: execdBin, args: [] },
  });
  assertCloudStdioBlocked(blockedStdio);
});

test('T3-COMB-10: Anthropic cached turn + attachment + fork + FTS5 special search + child/parent blob GC', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t, {
    providerId: 'anthropic',
    model: 'claude-sonnet-4-6',
    apiKey: 'sk-ant-comb10',
  });

  const { session_id: parentId } = await host.createSession({ title: 'Anthropic Fork GC' });
  mockLlm.enqueueTurn({
    thinking: 'Checking cache math',
    signature: 'sig_comb10',
    text: 'Indexed alpha-beta:gamma token',
    usage: {
      input_tokens: 40,
      cache_read_input_tokens: 600,
      cache_creation_input_tokens: 100,
      output_tokens: 20,
    },
  });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/messages`, {
    json: { message: 'Record alpha-beta:gamma' },
  });

  const parentEvents = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/events`,
  );
  const assistantData = getEventData(findEventsByType(parentEvents, 'assistant_message')[0]);
  assert.equal(assistantData.usage.prompt_tokens, 740);
  assert.equal(assistantData.usage.cached_tokens, 600);
  assert.equal(assistantData.usage.cache_write_tokens, 100);
  const thinkingBlock = (assistantData.content || []).find((b) => b.kind === 'thinking');
  assert.ok(thinkingBlock, 'Expected preserved ContentBlock::Thinking in Anthropic turn');
  assert.match(thinkingBlock.text, /Checking cache math/);
  assert.equal(thinkingBlock.signature, 'sig_comb10');

  const att = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/attachments`,
    {
      json: {
        filename: 'report.txt',
        mime_type: 'text/plain',
        data_base64: Buffer.from('comb10-blob-payload').toString('base64'),
      },
    },
  );
  const blobPath = path.join(host.dataDir, 'blobs', att.sha256);
  assert.equal(fs.existsSync(blobPath), true);

  const { session_id: childId } = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/fork`,
    { json: {} },
  );

  const searchRes = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions/search', {
    query: { q: 'alpha-beta:gamma', limit: 10 },
  });
  assert.ok(
    Array.isArray(searchRes) && searchRes.length >= 1 && searchRes.some((h) => h.session_id === parentId),
    `Expected >= 1 FTS5 hit matching ${parentId} for 'alpha-beta:gamma', got: ${JSON.stringify(searchRes)}`,
  );

  await host.json('DELETE', `/api/v1/p/agistack.agent-runtime/sessions/${childId}`);
  assert.equal(fs.existsSync(blobPath), true, 'Child deletion must keep parent blob alive');

  await host.json('DELETE', `/api/v1/p/agistack.agent-runtime/sessions/${parentId}`);
  assert.equal(fs.existsSync(blobPath), false, 'Parent deletion must GC orphaned blob file');
});

test('T3-COMB-11: Dynamic router scrubs Authorization, IPC secret, API key, and Cookie headers before plugin handleRoute', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-comb11-');
  cleanup.add(() => dirs.cleanup());
  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-header-scrub' });

  // Desktop IPC check.
  const desktop = await startHost({ profile: 'desktop' });
  cleanup.add(() => desktop.stop());
  assert.equal((await installLocalPluginAndWait(desktop, pkg.dir)).status, 'done');

  const deskNonce = `desk-${randomSecret(8)}`;
  const deskResp = await desktop.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    headers: {
      Authorization: `Bearer ${desktop.ipcSecret}`,
      'X-AgiStack-IPC-Secret': desktop.ipcSecret,
      'X-API-Key': 'as_sk_dummy_should_be_stripped',
      Cookie: 'session=should_be_stripped',
      'X-Safe-Header': 'keep-me',
    },
    json: { probe: 'headers', nonce: deskNonce },
  });
  assertCredentialScrubbingEcho(deskResp, {
    expectedNonce: deskNonce,
    forbiddenSecrets: [desktop.ipcSecret, 'as_sk_dummy_should_be_stripped', 'should_be_stripped'],
  });

  // Cloud auth + RBAC + Bearer JWT/Cookie scrubbing check.
  const { host: cloud, adminAuth } = await startCloudWithSuperadmin(t);
  assert.equal((await installLocalPluginAndWait(cloud, pkg.dir, { auth: adminAuth })).status, 'done');
  const actors = await provisionTenantActors(cloud, adminAuth, {
    tenantId: 'comb11-org',
    tenantName: 'Comb11 Org',
  });

  assert.equal(
    (await cloud.request('POST', `/api/v1/p/${pkg.id}/echo`, { auth: 'none', json: {} })).status,
    401,
  );
  assert.equal(
    (await cloud.request('POST', `/api/v1/p/${pkg.id}/echo`, { auth: actors.viewer.auth, json: {} })).status,
    403,
  );

  const cloudNonce = `cloud-${randomSecret(8)}`;
  const cloudResp = await cloud.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    auth: actors.member.auth,
    headers: {
      'X-API-Key': 'as_sk_dummy_should_be_stripped',
      Cookie: 'session=should_be_stripped',
      'X-Safe-Header': 'keep-me',
    },
    json: { probe: 'headers', nonce: cloudNonce },
  });
  assertCredentialScrubbingEcho(cloudResp, {
    expectedNonce: cloudNonce,
    forbiddenSecrets: [actors.member.token, 'as_sk_dummy_should_be_stripped', 'should_be_stripped'],
    expectedRole: 'member',
    expectedTenantId: 'comb11-org',
  });
});

test('T3-COMB-12: Cascade disable of agent-runtime returns 503 on runtime & plan-todo while preserving SQLite sessions after re-enable', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Durable Across Cascade' });

  mockLlm.enqueueTurn({ text: 'Stored before cascade disable' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Persist before disable' },
  });

  const down = await host.json('POST', '/api/v1/plugins/agistack.agent-runtime/toggle', {
    json: { enabled: false, cascade: true },
  });
  assert.equal(down.enabled, false);

  const runtimeDown = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}`,
  );
  const planDown = await host.request(
    'GET',
    `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`,
  );
  assert.equal(runtimeDown.status, 503);
  assert.equal(planDown.status, 503);

  await host.json('POST', '/api/v1/plugins/agistack.agent-runtime/toggle', {
    json: { enabled: true, cascade: true },
  });
  await host.json('POST', '/api/v1/plugins/agistack.plan-todo/toggle', {
    json: { enabled: true, cascade: false },
  });
  await sleep(50);

  const eventsAfter = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  assert.ok(eventsAfter.length >= 3);
  assert.match(JSON.stringify(eventsAfter), /Stored before cascade disable/);

  const modeAfter = await host.json(
    'GET',
    `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`,
  );
  assert.equal(modeAfter.mode, 'execute');
});
