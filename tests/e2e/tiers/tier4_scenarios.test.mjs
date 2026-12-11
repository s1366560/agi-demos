import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import {
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
  randomSecret,
  sleep,
} from '../lib/env.mjs';
import {
  computeSecretFingerprint,
  createWasmPluginPackage,
  openSqliteReadOnly,
  startLoopbackCanaryServer,
} from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  McpStdioClient,
  startMockBrowserBridgeServer,
  writeMockAnnotatedMcpServer,
} from '../lib/mcp_stdio.mjs';
import { startMockLlm } from '../lib/mock_llm.mjs';
import {
  assertAttachmentSecurityHeaders,
  assertCloudStdioBlocked,
  assertCredentialScrubbingEcho,
  assertElectronReleaseInvariants,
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
} from '../lib/scenario_helpers.mjs';
import {
  auditClippyExemptions,
  auditDesktopElectron,
  auditDocsAndSymlinks,
  auditGeneratedDtos,
  auditKeychainDependencies,
  findWebHostImportViolations,
  hasCargoDependency,
  measureWebBundleGzip,
  runArchConstraintsGuard,
} from '../lib/static_audit.mjs';
import {
  connectRawWs,
  connectRawWsExpectRejection,
  connectTicketWs,
  openSseStream,
} from '../lib/ws_client.mjs';

test('T4-SCEN-01: Desktop Workbench full session lifecycle with WS ticket, FsObservation, steer, attachments, workspace switch, export, and restart resume', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-scen01-');
  const altWs = await createEphemeralDirs('agistack-scen01-alt-');
  cleanup.add(() => dirs.cleanup());
  cleanup.add(() => altWs.cleanup());

  await fsp.writeFile(path.join(dirs.workspaceDir, 'app.txt'), 'line-1\nline-2\n', 'utf8');
  await fsp.writeFile(path.join(altWs.workspaceDir, 'alt_marker.txt'), 'ALT_WORKSPACE_READY\n', 'utf8');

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

  const { session_id: sessionId } = await host.createSession({ title: 'Desktop Workbench Flow' });

  // Connect WS via one-time ticket.
  const { ticket } = await host.issueWsTicket();
  const ws = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
  cleanup.add(() => ws.close());
  ws.sendJson({ type: 'subscribe', session_id: sessionId });
  await ws.waitForJson((f) => f.wire === 'projection' && f.session_id === sessionId, 5000);

  // Step 1: read -> edit -> write respecting FsObservationPolicy.
  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 's1_read', name: 'read', arguments: { path: 'app.txt' } }] },
    {
      toolCalls: [
        {
          id: 's1_edit',
          name: 'edit',
          arguments: { path: 'app.txt', old_text: 'line-2', new_text: 'line-2-edited' },
        },
        {
          id: 's1_write',
          name: 'write',
          arguments: { path: 'summary.md', content: '# Workbench Summary\nphoenixtoken99\n' },
        },
      ],
    },
    { text: 'Edited app.txt and wrote summary.md (phoenixtoken99).' },
  ]);
  const r1 = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Inspect and update app.txt, then create summary.md' } },
  );
  assert.equal(r1.reason, 'completed');
  assert.equal(
    await fsp.readFile(path.join(dirs.workspaceDir, 'app.txt'), 'utf8'),
    'line-1\nline-2-edited\n',
  );

  // Step 2: mid-stream live steer (deterministic barrier gate).
  const barrier = createSteerBarrier(5000);
  mockLlm.enqueueTurns([
    {
      text: ['drafting ', 'more ', 'tokens '],
      chunkDelayMs: 20,
      onChunkSent: barrier.onChunkSent,
    },
    { text: 'Incorporated live steer cleanly.' },
  ]);
  const steerTurn = host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Draft detailed notes' } },
  );
  await barrier.firstChunkSent;
  try {
    await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/steer`, {
      json: { message: 'Keep it concise' },
      timeoutMs: 2500,
    });
  } finally {
    barrier.release();
  }
  const steerResult = await steerTurn;
  assert.equal(steerResult.reason, 'completed');
  assert.match(steerResult.final_text || '', /Incorporated live steer/i);

  // Step 3: upload & download HTML attachment with sandbox headers.
  const att = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    {
      json: {
        filename: 'preview.html',
        mime_type: 'text/html',
        data_base64: Buffer.from('<p>preview</p>').toString('base64'),
      },
    },
  );
  const attDownload = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/attachments/${att.id}`,
  );
  assert.equal(attDownload.status, 200);
  assertAttachmentSecurityHeaders(attDownload, { expectDisposition: 'attachment' });

  // Step 4: switch per-session workspace root and verify isolated read.
  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/meta`, {
    json: { workspace_root: altWs.workspaceDir },
  });
  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 's1_alt_read', name: 'read', arguments: { path: 'alt_marker.txt' } }] },
    { text: 'Read alt workspace marker' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Read alt_marker.txt' },
  });

  // Step 5: FTS5 search & Markdown/JSONL export.
  const hits = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions/search', {
    query: { q: 'phoenixtoken99', limit: 5 },
  });
  assert.ok(hits.some((h) => h.session_id === sessionId));

  const mdExport = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/export`,
    { query: { format: 'md' } },
  );
  assert.equal(mdExport.status, 200);
  assert.match(mdExport.text, /phoenixtoken99/);

  const jsonlExport = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/export`,
    { query: { format: 'jsonl' } },
  );
  assert.equal(jsonlExport.status, 200);
  assert.ok(jsonlExport.text.trim().split('\n').length >= 5);

  const preRestartEvents = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const checkpointSeq = preRestartEvents[preRestartEvents.length - 2].seq;
  await ws.close();

  // Step 6: restart host and resume via WS Subscribe { after_seq }.
  await host.stop({ keepDirs: true });
  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const wsResume = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
  cleanup.add(() => wsResume.close());
  wsResume.sendJson({ type: 'subscribe', session_id: sessionId, after_seq: checkpointSeq });
  const tailEv = await wsResume.waitForJson(
    (f) => f.wire === 'session_event' && f.event?.seq > checkpointSeq,
    10_000,
  );
  assert.ok(tailEv.event.seq > checkpointSeq);
});

test('T4-SCEN-02: Cloud multi-tenant enterprise workspace with isolated orgs, roles, WS, SSE, and audit logs', async (t) => {
  const { host, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const mockLlm = await startMockLlm();
  cleanup.add(() => mockLlm.close());
  await host.configureMockLlm(mockLlm, { auth: adminAuth });
  mockLlm.setDefaultTurn({ text: 'Enterprise tenant response OK' });

  const orgAlpha = await provisionTenantActors(host, adminAuth, {
    tenantId: 'org-alpha',
    tenantName: 'Org Alpha',
  });
  const orgBeta = await provisionTenantActors(host, adminAuth, {
    tenantId: 'org-beta',
    tenantName: 'Org Beta',
  });

  // Disabled dev-workspace & blocked stdio MCP (real MCP server) in Cloud.
  assert.equal(
    (await host.request('GET', '/api/v1/p/agistack.dev-workspace/workspace', { auth: adminAuth })).status,
    503,
  );
  const mcpDirs = await createEphemeralDirs('agistack-scen02-mcp-');
  cleanup.add(() => mcpDirs.cleanup());
  const mockMcp = await writeMockAnnotatedMcpServer(mcpDirs.rootDir);
  const stdioRes = await host.request('POST', '/api/v1/p/agistack.mcp/servers', {
    auth: adminAuth,
    json: { name: 'forbidden_stdio', transport: 'stdio', command: mockMcp.command, args: mockMcp.args },
  });
  assertCloudStdioBlocked(stdioRes);

  // Concurrent sessions + isolated WS + isolated SSE.
  const { session_id: alphaSess } = await host.createSession(
    { title: 'Alpha Boardroom' },
    orgAlpha.member.auth,
  );
  const { session_id: betaSess } = await host.createSession(
    { title: 'Beta Boardroom' },
    orgBeta.member.auth,
  );

  const [tAlpha, tBeta] = await Promise.all([
    host.issueWsTicket(orgAlpha.member.auth),
    host.issueWsTicket(orgBeta.member.auth),
  ]);
  const wsAlpha = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tAlpha.ticket)}`);
  const wsBeta = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tBeta.ticket)}`);
  cleanup.add(() => wsAlpha.close());
  cleanup.add(() => wsBeta.close());
  wsAlpha.sendJson({ type: 'subscribe', session_id: alphaSess });
  wsBeta.sendJson({ type: 'subscribe', session_id: betaSess });
  await wsAlpha.waitForJson((f) => f.wire === 'projection' && f.session_id === alphaSess, 5000);
  await wsBeta.waitForJson((f) => f.wire === 'projection' && f.session_id === betaSess, 5000);

  const sseAlpha = await openSseStream(`${host.url}/api/v1/events/stream?topics=org.audit`, {
    headers: host.authHeaders(orgAlpha.owner.auth),
  });
  cleanup.add(() => sseAlpha.close());
  assert.equal(sseAlpha.ok, true);

  await Promise.all([
    host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${alphaSess}/messages`, {
      auth: orgAlpha.member.auth,
      json: { message: 'Alpha turn' },
    }),
    host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${betaSess}/messages`, {
      auth: orgBeta.member.auth,
      json: { message: 'Beta turn' },
    }),
  ]);

  await host.json('POST', '/api/v1/events/publish', {
    auth: orgBeta.owner.auth,
    json: { topic: 'org.audit', payload: { org: 'BETA_CONFIDENTIAL' } },
  });
  await host.json('POST', '/api/v1/events/publish', {
    auth: orgAlpha.owner.auth,
    json: { topic: 'org.audit', payload: { org: 'ALPHA_CONFIRMED' } },
  });
  await sseAlpha.waitForEvent((ev) => ev.data.includes('ALPHA_CONFIRMED'), 10_000);
  assert.equal(sseAlpha.events.some((e) => e.data.includes('BETA_CONFIDENTIAL')), false);

  // RBAC + cross-tenant enforcement.
  assert.equal(
    (await host.request('POST', '/api/v1/p/agistack.agent-runtime/sessions', {
      auth: orgAlpha.viewer.auth,
      json: { title: 'Viewer Denied' },
    })).status,
    403,
  );
  const crossRead = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${betaSess}`,
    { auth: orgAlpha.owner.auth },
  );
  assert.ok(crossRead.status === 403 || crossRead.status === 404);

  // Tenant-scoped audit logs must not contain other tenant entries.
  const alphaAudit = await host.json('GET', '/api/v1/events/log', {
    auth: orgAlpha.owner.auth,
    query: { limit: 100 },
  });
  assert.equal(
    alphaAudit.some((entry) => entry.tenant_id === 'org-beta'),
    false,
    'Tenant Alpha event audit log leaked Org Beta records',
  );
});

test('T4-SCEN-03: Plugin developer end-to-end lifecycle from inspect and install through vault hydration, Safe Mode, and uninstall', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-scen03-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-dev-plugin' });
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

  // 1. Inspect before install.
  const inspect = await host.json('POST', '/api/v1/plugins/inspect', {
    json: { spec: pkg.dir },
  });
  assert.equal(inspect.id, pkg.id);
  assert.equal(inspect.entries_valid, true);

  // 2. Install & verify route, tool, UI asset, host.storage.
  const task = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(task.status, 'done');

  const uiAsset = await host.request('GET', `/api/v1/plugins/${pkg.id}/assets/ui/index.html`);
  assert.equal(uiAsset.status, 200);
  assertPluginAssetSecurityHeaders(uiAsset);

  const storageRes = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { op: 'storage_roundtrip', key: 'dev_key', value: 'dev_val' },
  });
  assert.equal(storageRes.value, 'dev_val');

  const { session_id: sessionId } = await host.createSession({ title: 'Plugin Dev Tool' });
  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 'dev_tool_1', name: 'e2e_echo', arguments: { msg: 'plugin-dev-ok' } }] },
    { text: 'Plugin tool worked' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Run e2e_echo' },
  });
  const evs = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`);
  assert.equal(findToolResults(evs, 'dev_tool_1')[0].is_error, false);

  // 3. Persist secret, update with [REDACTED], restart & confirm hydration + clean patch YAML.
  const token = 'plugin-dev-vault-secret-2026';
  const expectedHash = computeSecretFingerprint(token);
  await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    json: { config: { prefix: 'dev-v1', api_token: token } },
  });
  await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    json: { config: { prefix: 'dev-v2', api_token: '[REDACTED]' } },
  });

  await host.stop({ keepDirs: true });

  // 4. Restart normal mode -> secret hydrated.
  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));
  const hydrated = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} });
  assert.equal(hydrated.prefix, 'dev-v2');
  assert.equal(hydrated.secret_hash, expectedHash);
  const patchYaml = await readProfilePatchYaml(dirs.dataDir, 'desktop');
  assert.equal(patchYaml.includes(token), false);
  assert.equal(patchYaml.includes('[REDACTED]'), false);

  // 5. Boot Safe Mode -> external plugin suppressed.
  await host.stop({ keepDirs: true });
  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
    disableExternalPlugins: true,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));
  assert.equal((await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} })).status, 503);

  // 6. Return to normal mode, revoke permissions, and uninstall cleanly.
  await host.stop({ keepDirs: true });
  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));
  const revokeRes = await host.request('PUT', `/api/v1/plugins/${pkg.id}/permissions`, {
    json: { granted_permissions: [] },
  });
  assertPermRevokeResponse(revokeRes);
  const afterRevoke = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} });
  assert.ok(
    afterRevoke.status === 403 || afterRevoke.status === 404 || afterRevoke.status === 503,
    `Expected strict 403/404/503 after permission revocation, got ${afterRevoke.status}`,
  );

  const unTask = await host.json('DELETE', `/api/v1/plugins/${pkg.id}`);
  assert.equal((await host.pollPluginTask(unTask.id)).status, 'done');
});

test('T4-SCEN-04: Adversarial security and SSRF red-team sweep across Cloud, Desktop, WASM plugin, and sidecars', async (t) => {
  const { host: cloud, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const org1 = await provisionTenantActors(cloud, adminAuth, { tenantId: 'red-1', tenantName: 'Red 1' });
  const org2 = await provisionTenantActors(cloud, adminAuth, { tenantId: 'red-2', tenantName: 'Red 2' });
  const { session_id: org2Sess } = await cloud.createSession({ title: 'Target' }, org2.owner.auth);

  // Vector 1: forged JWT & unauthenticated dynamic router enumeration oracle.
  assert.equal((await cloud.request('GET', '/api/v1/p/nonexistent/probe', { auth: 'none' })).status, 401);
  assert.equal(
    (await cloud.request('GET', '/api/v1/auth/me', { auth: { bearer: 'forged.jwt.signature' } })).status,
    401,
  );

  // Vector 2: WS ticket replay & cross-tenant WS hijack.
  const { ticket } = await cloud.issueWsTicket(org1.owner.auth);
  const ws1 = await connectTicketWs(`${cloud.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
  cleanup.add(() => ws1.close());
  ws1.sendJson({ type: 'subscribe', session_id: org2Sess });
  const hijackResp = await ws1.waitForJson((f) => f.wire === 'error' || f.wire === 'projection', 5000);
  assert.equal(hijackResp.wire, 'error');
  assert.equal(/invalid wire command/i.test(hijackResp.message || ''), false);
  assert.match(hijackResp.message || '', /forbidden|denied|not found|tenant|unauthorized/i);
  await ws1.close();
  const replay = await connectRawWsExpectRejection(
    `${cloud.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`,
  );
  assert.equal(replay.status, 401);

  // Vector 3: Viewer privilege escalation.
  assert.equal(
    (await cloud.request('POST', '/api/v1/auth/api-keys', {
      auth: org1.viewer.auth,
      json: { label: 'esc', role: 'owner' },
    })).status,
    403,
  );

  // Vector 4-7 on Desktop: traversal, HTML XSS headers, SSRF canary, and WASM credential scrubbing.
  const { host: desktop, mockLlm, cleanup: desktopCleanup } = await startDesktopWithMockLlm(t);
  const canary = await startLoopbackCanaryServer();
  desktopCleanup.add(() => canary.close());

  assert.equal(
    (await desktop.request('GET', '/api/v1/p/agistack.dev-workspace/files/content', {
      query: { path: '../../etc/passwd' },
    })).status,
    400,
  );

  const { session_id: dSess } = await desktop.createSession({ title: 'RedTeam Desktop' });
  const xssAtt = await desktop.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${dSess}/attachments`,
    {
      json: {
        filename: 'evil.html',
        mime_type: 'text/html',
        data_base64: Buffer.from('<svg onload=alert(1)>').toString('base64'),
      },
    },
  );
  assertAttachmentSecurityHeaders(
    await desktop.request('GET', `/api/v1/p/agistack.agent-runtime/attachments/${xssAtt.id}`),
    { expectDisposition: 'attachment' },
  );

  for (const ssrfUrl of [
    canary.url,
    'http://100.64.0.1/idx.json',
    'http://169.254.169.254/latest/meta-data/',
    'http://[::ffff:127.0.0.1]/idx.json',
  ]) {
    const r = await desktop.request('PUT', '/api/v1/plugins/market/indexes', {
      json: [{ id: 'x', name: 'x', url: ssrfUrl, kind: 'dsh_v1', enabled: true, priority: 1 }],
    });
    assert.equal(r.status, 400);
  }

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        { id: 'rt_ssrf_canary', name: 'web_fetch', arguments: { url: canary.url } },
        { id: 'rt_ssrf_meta', name: 'web_fetch', arguments: { url: 'http://169.254.169.254/latest/meta-data/' } },
      ],
    },
    { text: 'SSRF blocked' },
  ]);
  await desktop.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${dSess}/messages`, {
    json: { message: 'Fetch canary and metadata' },
  });
  const dEvents = await desktop.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${dSess}/events`);
  assert.equal(canary.getHitCount(), 0, 'Live loopback SSRF canary was contacted!');
  for (const callId of ['rt_ssrf_canary', 'rt_ssrf_meta']) {
    const tr = findToolResults(dEvents, callId)[0];
    assert.equal(tr.is_error, true);
    assert.match(extractToolResultText(tr), /ssrf|blocked|denied|private|loopback|scheme|not allowed/i);
  }

  const pkgDirs = await createEphemeralDirs('agistack-rt-pkg-');
  desktopCleanup.add(() => pkgDirs.cleanup());
  const pkg = await createWasmPluginPackage(pkgDirs.rootDir, { id: 'e2e-rt-scrub' });
  assert.equal((await installLocalPluginAndWait(desktop, pkg.dir)).status, 'done');
  const rtNonce = `rt-${randomSecret(8)}`;
  const scrub = await desktop.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    headers: {
      Authorization: `Bearer ${desktop.ipcSecret}`,
      'X-AgiStack-IPC-Secret': desktop.ipcSecret,
      'X-API-Key': 'as_sk_leak_test',
      Cookie: 'sid=leak_test',
      'X-Safe-Header': 'keep-me',
    },
    json: { probe: 'headers', nonce: rtNonce },
  });
  assertCredentialScrubbingEcho(scrub, {
    expectedNonce: rtNonce,
    forbiddenSecrets: [desktop.ipcSecret, 'as_sk_leak_test', 'leak_test'],
  });

  // Vector 8: sidecar confinement (execd closes BEFORE desktop.workspaceDir removal via desktopCleanup LIFO).
  const execdClient = new McpStdioClient({
    command: assertBinaryExists('execd'),
    args: ['--workspace', desktop.workspaceDir],
  });
  desktopCleanup.add(() => execdClient.close());
  await execdClient.initialize();
  assert.equal((await execdClient.callTool('read', { path: '../../../etc/passwd' })).result.isError, true);

  const cuaClient = new McpStdioClient({ command: assertBinaryExists('cua-mcp'), args: [] });
  desktopCleanup.add(() => cuaClient.close());
  await cuaClient.initialize();
  const cuaDeny = await cuaClient.callTool('computer_get_app_state', { app: 'Keychain Access' });
  assert.equal(cuaDeny.result.isError, true);
  assert.match(cuaDeny.result.content[0].text, /cua_target_forbidden/i);
});

test('T4-SCEN-05: High-throughput streaming, mid-stream cancel, backward pagination, WS catch-up, WAL readers, and blob GC', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  mockLlm.setDefaultTurn({ text: ['alpha ', 'beta ', 'gamma'], chunkDelayMs: 15 });

  const dbPath = path.join(host.dataDir, 'agistack.db');
  const sessions = await Promise.all(
    Array.from({ length: 4 }, (_, i) => host.createSession({ title: `Throughput ${i}` })),
  );
  const primaryId = sessions[0].session_id;

  const readerStop = { done: false };
  const walReader = (async () => {
    const db = openSqliteReadOnly(dbPath);
    try {
      let okReads = 0;
      while (!readerStop.done) {
        const cnt = db.prepare('SELECT COUNT(*) AS c FROM segment_events').get().c;
        assert.ok(cnt >= 0);
        okReads += 1;
        await sleep(15);
      }
      return okReads;
    } finally {
      db.close();
    }
  })();

  try {
    // Run 2 turns across 4 sessions concurrently.
    for (let round = 0; round < 2; round += 1) {
      const results = await Promise.all(
        sessions.map((s) =>
          host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${s.session_id}/messages`, {
            json: { message: `Round ${round} prompt` },
          }),
        ),
      );
      for (const r of results) assert.equal(r.reason, 'completed');
    }

    // Mid-stream cancel on primary session synchronized via host-side WS text_delta receipt.
    const preCancelEvents = await host.json(
      'GET',
      `/api/v1/p/agistack.agent-runtime/sessions/${primaryId}/events`,
    );
    const pivotSeq = preCancelEvents[preCancelEvents.length - 1].seq;

    const wsCancel = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
    cleanup.add(() => wsCancel.close());
    wsCancel.sendJson({ type: 'subscribe', session_id: primaryId });
    await wsCancel.waitForJson((f) => f.wire === 'projection' && f.session_id === primaryId, 5000);

    mockLlm.enqueueTurn({
      text: Array.from({ length: 30 }, (_, i) => `tok-${i} `),
      chunkDelayMs: 60,
    });
    const cancelTurn = host.json(
      'POST',
      `/api/v1/p/agistack.agent-runtime/sessions/${primaryId}/messages`,
      { json: { message: 'Long cancellable stream' } },
    );
    await wsCancel.waitForJson(
      (f) =>
        f.wire === 'stream_frame' &&
        f.session_id === primaryId &&
        f.frame?.frame === 'text_delta' &&
        typeof f.frame?.text === 'string' &&
        f.frame.text.includes('tok-0'),
      10_000,
    );
    assert.equal(
      (await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${primaryId}/cancel`, { json: {} }))
        .cancelled,
      true,
    );
    assert.equal((await cancelTurn).reason, 'aborted');
    await wsCancel.close();

    // Verify interrupted assistant_message, WS after_seq catch-up, and backward pagination to seq 1.
    const ws = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
    cleanup.add(() => ws.close());
    ws.sendJson({ type: 'subscribe', session_id: primaryId, after_seq: pivotSeq });
    await ws.waitForJson(
      (f) => f.wire === 'session_event' && f.event?.seq > pivotSeq && f.event?.event_type === 'turn_end',
      10_000,
    );

    const walked = await collectAllPagedEvents(host, primaryId, { limit: 4, maxPages: 30 });
    assert.equal(walked[0].seq, 1);
    const interrupted = findEventsByType(walked, 'assistant_message')
      .map(getEventData)
      .find((m) => m.interrupted === true);
    assert.ok(interrupted, 'Expected interrupted assistant_message after cancel');

    // Upload blob then delete session and verify GC.
    const att = await host.json(
      'POST',
      `/api/v1/p/agistack.agent-runtime/sessions/${primaryId}/attachments`,
      {
        json: {
          filename: 'gc_final.txt',
          mime_type: 'text/plain',
          data_base64: Buffer.from('scen05-gc-blob').toString('base64'),
        },
      },
    );
    const blobPath = path.join(host.dataDir, 'blobs', att.sha256);
    assert.equal(fs.existsSync(blobPath), true);
    await host.json('DELETE', `/api/v1/p/agistack.agent-runtime/sessions/${primaryId}`);
    assert.equal(fs.existsSync(blobPath), false);
  } finally {
    readerStop.done = true;
  }

  assert.ok((await walReader) >= 1);
});

test('T4-SCEN-06: Full architecture, 3 standalone sidecars, pure boundaries, web bundle, Electron, CI guard, and doc sync release gate', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-scen06-');
  cleanup.add(() => dirs.cleanup());

  // 1. All 3 standalone MCP stdio sidecars.
  const execd = new McpStdioClient({
    command: assertBinaryExists('execd'),
    args: ['--workspace', dirs.workspaceDir],
  });
  cleanup.add(() => execd.close());
  assert.equal((await execd.initialize()).result.serverInfo.name, 'agistack-execd');
  assert.equal((await execd.listTools()).result.tools.length, 10);

  const bridge = await startMockBrowserBridgeServer({ expectedToken: 'rel-gate-tok' });
  cleanup.add(() => bridge.close());
  const browser = new McpStdioClient({
    command: assertBinaryExists('browser-mcp'),
    args: ['--bridge-url', bridge.wsUrl],
    env: { AGISTACK_BROWSER_BRIDGE_TOKEN: 'rel-gate-tok' },
  });
  cleanup.add(() => browser.close());
  assert.equal((await browser.initialize()).result.serverInfo.name, 'agistack-browser-mcp');
  assert.equal((await browser.listTools()).result.tools.length, 15);

  const cua = new McpStdioClient({ command: assertBinaryExists('cua-mcp'), args: [] });
  cleanup.add(() => cua.close());
  assert.equal((await cua.initialize()).result.serverInfo.name, 'agistack-cua-mcp');
  assert.equal((await cua.listTools()).result.tools.length, 29);

  // 2. Cargo decoupling, zero keychain, zero Clippy exemptions.
  assert.equal(hasCargoDependency(path.join(REPO_ROOT, 'apps/host/Cargo.toml'), 'agistack-adapters-browser'), false);
  assert.equal(hasCargoDependency(path.join(REPO_ROOT, 'apps/host/Cargo.toml'), 'agistack-adapters-cua'), false);
  assert.equal(hasCargoDependency(path.join(REPO_ROOT, 'crates/api/Cargo.toml'), 'agistack-core'), false);
  assert.deepEqual(auditKeychainDependencies(REPO_ROOT).findings, []);
  assert.deepEqual(auditClippyExemptions(REPO_ROOT).violations, []);

  // 3. Web purity, 1:1 DTO parity, <500 KB gzipped bundle.
  assert.deepEqual(findWebHostImportViolations(REPO_ROOT).violations, []);
  const dtos = auditGeneratedDtos(REPO_ROOT);
  assert.deepEqual(dtos.orphanTsFiles, []);
  assert.deepEqual(dtos.missingTsFiles, []);
  assert.deepEqual(dtos.serverWireVariants, ['error', 'projection', 'session_event', 'stream_frame']);
  const bundle = measureWebBundleGzip(REPO_ROOT);
  assert.equal(bundle.exists, true);
  assert.ok(bundle.totalGzipBytes < 512_000);

  // 4. Electron build & security invariants.
  assertElectronReleaseInvariants(auditDesktopElectron(REPO_ROOT));

  // 5. CI arch constraints guard & synced documentation.
  const guard = runArchConstraintsGuard(REPO_ROOT);
  assert.equal(guard.exists, true);
  assert.equal(guard.hasMakefileTarget, true);
  assert.equal(guard.exitCode, 0, `${guard.stdout}\n${guard.stderr}`);

  const docs = auditDocsAndSymlinks(REPO_ROOT);
  assert.deepEqual(docs.productForbidden, []);
  assert.deepEqual(docs.productRequiredMissing, []);
  assert.deepEqual(docs.agentsForbidden, []);
  assert.deepEqual(docs.agentsRequiredMissing, []);
});
