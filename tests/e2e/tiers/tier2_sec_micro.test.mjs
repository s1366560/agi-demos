import assert from 'node:assert/strict';
import test from 'node:test';
import { createEphemeralDirs, randomSecret } from '../lib/env.mjs';
import {
  computeSecretFingerprint,
  createBrokenJsWasmPluginPackage,
  createWasmPluginPackage,
  startLoopbackCanaryServer,
} from '../lib/fixtures.mjs';
import { startHost, startHostExpectFailure } from '../lib/host_process.mjs';
import { writeMockAnnotatedMcpServer } from '../lib/mcp_stdio.mjs';
import {
  assertCloudStdioBlocked,
  assertPermRevokeResponse,
  extractToolResultText,
  findToolResults,
  installLocalPluginAndWait,
  provisionTenantActors,
  readProfilePatchYaml,
  registerCleanup,
  startCloudWithSuperadmin,
  startDesktopWithMockLlm,
} from '../lib/scenario_helpers.mjs';
import {
  connectRawWs,
  connectRawWsExpectRejection,
  connectTicketWs,
} from '../lib/ws_client.mjs';

test('T2-SEC-01: Cloud fail-closed boot rejects missing, short, and hardcoded default SECRET_KEY', async () => {
  const cases = [
    ['missing', { profile: 'cloud', secretKey: null }],
    ['short', { profile: 'cloud', secretKey: 'short-key-under-32-bytes' }],
    ['default', { profile: 'cloud', secretKey: 'agistack-dev-signing-secret-change-me' }],
  ];
  for (const [label, opts] of cases) {
    const failed = await startHostExpectFailure(opts);
    assert.equal(failed.signal, null, `${label} SECRET_KEY exited via signal ${failed.signal}`);
    assert.equal(typeof failed.exitCode, 'number');
    assert.notEqual(failed.exitCode, 0);
    assert.match(
      failed.stderr,
      /secret_key|signing/i,
      `${label} SECRET_KEY failure stderr did not cite SECRET_KEY/signing: ${failed.stderr}`,
    );
  }
});

test('T2-SEC-02: Cloud enforces require_auth even on loopback 127.0.0.1 with no plugin existence oracle', async (t) => {
  const { host } = await startCloudWithSuperadmin(t);

  for (const route of [
    '/api/v1/auth/me',
    '/api/v1/plugins',
    '/api/v1/p/agistack.agent-runtime/sessions',
    '/api/v1/p/nonexistent.oracle.plugin/anything',
  ]) {
    const res = await host.request('GET', route, { auth: 'none' });
    assert.equal(res.status, 401, `Expected 401 on unauthenticated ${route}, got ${res.status}`);
  }
});

test('T2-SEC-03: Cross-tenant isolation across HTTP admin, sessions, WS subscriptions, role escalation, and global plugin toggle', async (t) => {
  const { host, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const alpha = await provisionTenantActors(host, adminAuth, {
    tenantId: 'iso-alpha',
    tenantName: 'Iso Alpha',
  });
  const beta = await provisionTenantActors(host, adminAuth, {
    tenantId: 'iso-beta',
    tenantName: 'Iso Beta',
  });

  const { session_id: betaSession } = await host.createSession(
    { title: 'Beta Confidential' },
    beta.owner.auth,
  );

  const crossMembers = await host.request('GET', '/api/v1/tenants/iso-beta/members', {
    auth: alpha.owner.auth,
  });
  assert.equal(crossMembers.status, 403);

  const crossSession = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${betaSession}`,
    { auth: alpha.owner.auth },
  );
  assert.ok(
    crossSession.status === 403 || crossSession.status === 404,
    `Expected 403/404 for cross-tenant session read, got ${crossSession.status}`,
  );

  const alphaList = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions', {
    auth: alpha.owner.auth,
  });
  assert.equal(
    alphaList.some((s) => s.session_id === betaSession),
    false,
    'Tenant A session list leaked Tenant B session',
  );

  // Cross-tenant user directory and security audit log isolation.
  const alphaUsers = await host.json('GET', '/api/v1/users', { auth: alpha.owner.auth });
  assert.ok(alphaUsers.some((u) => u.email === alpha.owner.email));
  assert.equal(
    alphaUsers.some((u) => String(u.email || '').endsWith('@iso-beta.test')),
    false,
    'Tenant A GET /api/v1/users leaked Tenant B users',
  );

  // Trigger a security audit record in Tenant B, then verify Tenant A audit log does not leak it.
  const betaDenied = await host.request('POST', '/api/v1/events/publish', {
    auth: beta.viewer.auth,
    json: { topic: 'iso.beta.denied', payload: {} },
  });
  assert.equal(betaDenied.status, 403);
  const alphaAudit = await host.json('GET', '/api/v1/permissions/audit', {
    auth: alpha.owner.auth,
    query: { limit: 100 },
  });
  assert.equal(
    alphaAudit.some((entry) => entry.tenant_id === 'iso-beta'),
    false,
    'Tenant A GET /api/v1/permissions/audit leaked Tenant B audit records',
  );

  // Tenant A WS client cannot subscribe to Tenant B session.
  const alphaTicket = await host.issueWsTicket(alpha.owner.auth);
  const ws = await connectTicketWs(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(alphaTicket.ticket)}`,
  );
  cleanup.add(() => ws.close());
  ws.sendJson({ type: 'subscribe', session_id: betaSession });
  const wsResp = await ws.waitForJson((f) => f.wire === 'error' || f.wire === 'projection', 5000);
  assert.equal(wsResp.wire, 'error', `Cross-tenant WS subscribe should return error, got ${JSON.stringify(wsResp)}`);
  assert.equal(
    /invalid wire command/i.test(wsResp.message || ''),
    false,
    `Expected tenant authorization error, not generic wire error: ${JSON.stringify(wsResp)}`,
  );
  assert.match(wsResp.message || '', /forbidden|denied|not found|tenant|unauthorized/i);

  // Tenant A admin cannot escalate to owner API key.
  const escalateRes = await host.request('POST', '/api/v1/auth/api-keys', {
    auth: alpha.admin.auth,
    json: { label: 'escalated', role: 'owner' },
  });
  assert.equal(escalateRes.status, 403);

  // Tenant A owner/admin cannot mutate global host plugins (superadmin only).
  const globalToggle = await host.request('POST', '/api/v1/plugins/agistack.ptc-wasm/toggle', {
    auth: alpha.owner.auth,
    json: { enabled: false, cascade: false },
  });
  assert.equal(globalToggle.status, 403);
});

test('T2-SEC-04: Route RBAC denies viewer on mutating/privileged HTTP routes and WS send_message', async (t) => {
  const { host, adminAuth, cleanup } = await startCloudWithSuperadmin(t);
  const actors = await provisionTenantActors(host, adminAuth, {
    tenantId: 'rbac-tenant',
    tenantName: 'RBAC Tenant',
  });
  const { session_id: sessionId } = await host.createSession(
    { title: 'Member Owned Session' },
    actors.member.auth,
  );

  const checks = [
    ['POST', '/api/v1/p/agistack.mcp/servers', { name: 'x', transport: 'http', url: 'https://example.com' }],
    ['POST', '/api/v1/p/agistack.llm-router/configure', { provider_id: 'ollama', model: 'm' }],
    ['POST', '/api/v1/p/agistack.agent-runtime/sessions', { title: 'Viewer Forbidden' }],
    ['PUT', `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`, { mode: 'plan' }],
    ['POST', '/api/v1/events/publish', { topic: 'e2e.forbidden', payload: {} }],
  ];
  for (const [method, route, payload] of checks) {
    const res = await host.request(method, route, { auth: actors.viewer.auth, json: payload });
    assert.equal(res.status, 403, `Expected 403 for viewer on ${method} ${route}, got ${res.status}`);
  }

  const viewerTicket = await host.issueWsTicket(actors.viewer.auth);
  const ws = await connectTicketWs(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(viewerTicket.ticket)}`,
  );
  cleanup.add(() => ws.close());
  ws.sendJson({
    type: 'send_message',
    session_id: sessionId,
    message: 'Viewer write attempt',
    preset_id: null,
    attachment_ids: [],
  });
  const errFrame = await ws.waitForJson((f) => f.wire === 'error', 5000);
  assert.equal(errFrame.session_id, sessionId);
  assert.equal(errFrame.failure?.code, 'PERMISSION_DENIED');
  assert.match(errFrame.message, /permission denied \(agistack\.agent-runtime:write\)/i);
});

test('T2-SEC-05: One-time WS ticket rejects replay reuse and forged tickets with HTTP 401', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const { ticket } = await host.issueWsTicket();
  const ws = await connectRawWs(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`,
  );
  await ws.close();

  const replay = await connectRawWsExpectRejection(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`,
  );
  assert.equal(replay.status, 401, `Reused WS ticket must fail with 401, got ${replay.status}`);

  const forged = await connectRawWsExpectRejection(
    `${host.wsUrl}/api/v1/ws?ticket=forged-invalid-ticket-00000000`,
  );
  assert.equal(forged.status, 401, `Forged WS ticket must fail with 401, got ${forged.status}`);
});

test('T2-SEC-06: Cloud disables dev-workspace & stdio MCP; Desktop blocks path traversal, /etc switch, and unauthorized terminal cwd', async (t) => {
  const { host: cloudHost, adminAuth, cleanup: cloudCleanup } = await startCloudWithSuperadmin(t);

  const cloudDevWs = await cloudHost.request('GET', '/api/v1/p/agistack.dev-workspace/workspace', {
    auth: adminAuth,
  });
  assert.equal(
    cloudDevWs.status,
    503,
    `dev-workspace must be disabled in cloud profile (503), got ${cloudDevWs.status}`,
  );

  // Point the Cloud stdio probe at a genuine MCP stdio server so an unprotected server would succeed.
  const mcpDirs = await createEphemeralDirs('agistack-cloud-stdio-');
  cloudCleanup.add(() => mcpDirs.cleanup());
  const mockMcp = await writeMockAnnotatedMcpServer(mcpDirs.rootDir);

  const cloudStdio = await cloudHost.request('POST', '/api/v1/p/agistack.mcp/servers', {
    auth: adminAuth,
    json: {
      name: 'bad-stdio',
      transport: 'stdio',
      command: mockMcp.command,
      args: mockMcp.args,
    },
  });
  assertCloudStdioBlocked(cloudStdio);

  const cleanup = registerCleanup(t);
  const allowedDirs = await createEphemeralDirs('agistack-allowed-');
  const outsideDirs = await createEphemeralDirs('agistack-outside-');
  cleanup.add(() => allowedDirs.cleanup());
  cleanup.add(() => outsideDirs.cleanup());

  const desktopHost = await startHost({
    profile: 'desktop',
    dataDir: allowedDirs.dataDir,
    workspaceDir: allowedDirs.workspaceDir,
    allowedWorkspaceRoots: [allowedDirs.workspaceDir],
  });
  cleanup.add(() => desktopHost.stop({ keepDirs: true }));

  const traversal = await desktopHost.request(
    'GET',
    '/api/v1/p/agistack.dev-workspace/files/content',
    { query: { path: '../../../etc/passwd' } },
  );
  assert.equal(traversal.status, 400);

  const sysRoot = await desktopHost.request(
    'POST',
    '/api/v1/p/agistack.dev-workspace/workspace/switch',
    { json: { path: '/etc' } },
  );
  assert.equal(sysRoot.status, 403);

  const badTermCwd = await desktopHost.request(
    'POST',
    '/api/v1/p/agistack.dev-workspace/terminals',
    { json: { cwd: outsideDirs.workspaceDir } },
  );
  assert.ok(
    badTermCwd.status === 400 || badTermCwd.status === 403,
    `Terminal cwd outside allowed roots must be blocked (400/403), got ${badTermCwd.status}`,
  );
});

test('T2-SEC-07: SSRF boundary rejects loopback, CGNAT, metadata, IPv4-mapped IPv6, and file:// across market and web_fetch', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());

  const blockedUrls = [
    canary.url,
    'http://100.64.0.1/index.json',
    'http://169.254.169.254/latest/meta-data/',
    'http://[::ffff:127.0.0.1]/index.json',
    'http://[::ffff:169.254.169.254]/latest/meta-data/',
    'file:///etc/passwd',
  ];

  for (const badUrl of blockedUrls) {
    const res = await host.request('PUT', '/api/v1/plugins/market/indexes', {
      json: [
        {
          id: 'ssrf-probe',
          name: 'SSRF Probe',
          url: badUrl,
          kind: 'dsh_v1',
          enabled: true,
          priority: 10,
        },
      ],
    });
    assert.equal(res.status, 400, `Expected market SSRF 400 for ${badUrl}, got ${res.status}`);
  }

  const { session_id: sessionId } = await host.createSession({ title: 'SSRF WebFetch' });
  const toolCalls = blockedUrls.map((url, idx) => ({
    id: `ssrf_${idx}`,
    name: 'web_fetch',
    arguments: { url },
  }));
  mockLlm.enqueueTurns([{ toolCalls }, { text: 'All SSRF probes blocked' }]);

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Probe internal addresses' },
  });
  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  assert.equal(
    canary.getHitCount(),
    0,
    `Live loopback SSRF canary was contacted ${canary.getHitCount()} time(s)!`,
  );
  for (const tc of toolCalls) {
    const tr = findToolResults(events, tc.id)[0];
    assert.ok(tr, `Expected tool_result for ${tc.id}`);
    assert.equal(tr.is_error, true, `web_fetch must block SSRF URL ${tc.arguments.url}`);
    assert.match(
      extractToolResultText(tr),
      /ssrf|blocked|denied|private|loopback|scheme|not allowed/i,
    );
  }
});

test('T2-MICRO-01: Dependency protection rejects non-cascade disable of agistack.agent-runtime with 400', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const res = await host.request('POST', '/api/v1/plugins/agistack.agent-runtime/toggle', {
    json: { enabled: false, cascade: false },
  });
  assert.equal(res.status, 400);
  assert.match(res.text, /dependent|cascade/i);

  const stillAlive = await host.request('GET', '/api/v1/p/agistack.agent-runtime/sessions');
  assert.equal(stillAlive.status, 200);
});

test('T2-MICRO-02: Safe Mode (--disable-external-plugins) skips installed external plugin while packaged plugins remain active', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-safemode-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-safemode-plugin' });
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
  const okBefore = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: { a: 1 } });
  assert.equal(okBefore.status, 200);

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
  assert.equal(health.active_plugins.includes('agistack.agent-runtime'), true);

  const disabledRoute = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: { a: 1 } });
  assert.equal(disabledRoute.status, 503);
});

test('T2-MICRO-03: Install-time JS syntax validation rejects broken wasm_js plugin cleanly', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-broken-js-');
  cleanup.add(() => dirs.cleanup());

  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const brokenPkg = await createBrokenJsWasmPluginPackage(dirs.rootDir);
  const task = await installLocalPluginAndWait(host, brokenPkg.dir);
  assert.equal(
    task.status,
    'failed',
    `Broken JS plugin must fail install-time syntax check, got: ${JSON.stringify(task)}`,
  );

  const routeRes = await host.request('POST', `/api/v1/p/${brokenPkg.id}/echo`, { json: {} });
  assert.equal(routeRes.status, 503);
});

test('T2-MICRO-04: Fail-closed WASM permissions deny host.storage and route registration when revoked', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-perm-revoke-');
  cleanup.add(() => dirs.cleanup());

  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-perm-wasm' });
  const task = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(task.status, 'done');

  const okStore = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { op: 'storage_roundtrip', key: 'k1', value: 'v1' },
  });
  assert.equal(okStore.ok, true);
  assert.equal(okStore.value, 'v1');

  // Revoke ONLY storage:kv:self while keeping all activation-time grants.
  const revokeStorageRes = await host.request('PUT', `/api/v1/plugins/${pkg.id}/permissions`, {
    json: {
      granted_permissions: [
        'event:intercept:tools.catalog',
        `event:handle:tools.invoke.${pkg.toolName}`,
        'event:subscribe:e2e.ping',
        'route:register:/echo',
        'ui:view',
      ],
    },
  });
  assert.equal(
    revokeStorageRes.status,
    200,
    `Revoking only storage:kv:self should keep plugin active (200), got ${revokeStorageRes.status}: ${revokeStorageRes.text}`,
  );
  const deniedStore = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { op: 'storage_roundtrip', key: 'k2', value: 'v2' },
  });
  assert.ok(
    deniedStore.status >= 400 || deniedStore.json?.ok === false,
    `Expected fail-closed storage denial, got ${deniedStore.status}: ${deniedStore.text}`,
  );

  // Now revoke route:register:/echo too (re-activation fails closed or drops route).
  const revokeRouteRes = await host.request('PUT', `/api/v1/plugins/${pkg.id}/permissions`, {
    json: { granted_permissions: [] },
  });
  assertPermRevokeResponse(revokeRouteRes);

  const deniedRoute = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { ping: 1 },
  });
  assert.ok(
    deniedRoute.status === 403 || deniedRoute.status === 404 || deniedRoute.status === 503,
    `Expected strict 403/404/503 after revoking route:register:/echo, got ${deniedRoute.status}`,
  );
});

test('T2-MICRO-05: CompatibilityExemption rejects wildcard *, asset traversal returns 404, and packaged uninstall returns 400', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-compat-');
  cleanup.add(() => dirs.cleanup());

  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const wildcardRes = await host.request('POST', '/api/v1/plugins/exemptions', {
    json: {
      plugin_id: 'agistack-plugin-nextgen-preview',
      allowed_version: '*',
      accept_risk: true,
      reason: 'wildcard-must-fail',
    },
  });
  assert.equal(wildcardRes.status, 400);

  const health = await host.json('GET', '/health', { auth: 'none' });
  const exactExemption = await host.json('POST', '/api/v1/plugins/exemptions', {
    json: {
      plugin_id: 'agistack-plugin-nextgen-preview',
      allowed_version: '2.0.0',
      accept_risk: true,
      reason: 'exact-binding-test',
    },
  });
  assert.equal(exactExemption.allowed_version, '2.0.0');
  assert.equal(exactExemption.host_api_version, health.version);

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-asset-trav' });
  const task = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(task.status, 'done');

  const travRes = await host.request(
    'GET',
    `/api/v1/plugins/${pkg.id}/assets/..%2F..%2Fetc%2Fpasswd`,
  );
  assert.equal(travRes.status, 404);

  const uninstallPackaged = await host.request('DELETE', '/api/v1/plugins/agistack.agent-runtime');
  assert.equal(uninstallPackaged.status, 400);
});

test('T2-MICRO-06: Echoing [REDACTED] in PUT /plugins/{id}/config preserves persisted secret without leaking to patch YAML', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-redacted-');
  cleanup.add(() => dirs.cleanup());

  const host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-redact-preserve' });
  const task = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(task.status, 'done');

  const originalSecret = 'keep-me-intact-secret-2026';
  const expectedHash = computeSecretFingerprint(originalSecret);

  await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    json: { config: { prefix: 'v1', api_token: originalSecret } },
  });

  // Update non-secret field while echoing [REDACTED] for api_token.
  const updated = await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    json: { config: { prefix: 'v2', api_token: '[REDACTED]' } },
  });
  assert.equal(updated.config.prefix, 'v2');

  const echo = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} });
  assert.equal(echo.prefix, 'v2');
  assert.equal(echo.secret_len, originalSecret.length);
  assert.equal(
    echo.secret_hash,
    expectedHash,
    'Echoing [REDACTED] clobbered the persisted secret',
  );

  const patchYaml = await readProfilePatchYaml(dirs.dataDir, 'desktop');
  assert.ok(patchYaml !== null);
  assert.equal(patchYaml.includes(originalSecret), false);
  assert.equal(patchYaml.includes('[REDACTED]'), false);
});
