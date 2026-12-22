import assert from 'node:assert/strict';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, createEphemeralDirs, sleep, waitUntil } from '../lib/env.mjs';
import { createWasmPluginPackage, startLoopbackCanaryServer } from '../lib/fixtures.mjs';
import { readRustNonTestDir } from '../lib/phase_audits.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
  loginSuperadminInTenant,
  startRejectingHttpServer,
} from '../lib/phase_mocks.mjs';
import {
  provisionTenantActors,
  registerCleanup,
} from '../lib/scenario_helpers.mjs';
import {
  connectRawWs,
  connectTicketWs,
  openSseStream,
} from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

test('T2-PSEC-01: F1.1a /api/v1/events/stream blocks member/viewer/wire.* leakage and closes active stream on live demotion', async (t) => {
  const { host, cleanup, adminAuth, adminLogin, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'agent-runtime'],
    withMockLlm: false,
    kit: sharedKit,
  });

  const actors = await provisionTenantActors(host, adminAuth, {
    tenantId: 't-sse-iso',
    tenantName: 'SSE Isolation Tenant',
  });
  const admin2Created = await host.createUser(
    {
      email: 'admin2@t-sse-iso.test',
      display_name: 'Admin 2',
      password: 'Pass_admin2_2026!',
      tenant_id: 't-sse-iso',
      role: 'admin',
    },
    adminAuth,
  );
  const admin2Login = await host.login({
    email: 'admin2@t-sse-iso.test',
    password: 'Pass_admin2_2026!',
    tenant_id: 't-sse-iso',
  });
  assert.equal(admin2Login.status, 200);
  const admin2Auth = { bearer: admin2Login.json.token };

  // 1. member & viewer MUST get 403 on both topics=* and topics=wire.*; admin MUST get 403 on topics=wire.*
  for (const [label, auth] of [['member', actors.member.auth], ['viewer', actors.viewer.auth]]) {
    for (const topic of ['*', 'wire.*']) {
      const s = await openSseStream(`${host.url}/api/v1/events/stream?topics=${encodeURIComponent(topic)}`, {
        headers: host.authHeaders(auth),
      });
      cleanup.add(() => s.close());
      assert.equal(s.status, 403, `F1.1a: ${label} must get 403 on topics=${topic}, got ${s.status}`);
    }
  }
  const adminWire = await openSseStream(`${host.url}/api/v1/events/stream?topics=wire.*`, {
    headers: host.authHeaders(admin2Auth),
  });
  cleanup.add(() => adminWire.close());
  assert.equal(adminWire.status, 403, `F1.1a: tenant admin must get 403 on wire.*, got ${adminWire.status}`);

  // 2. Active admin2 SSE streams: verify cross-session isolation from memberA's private turn
  const adminWild = await openSseStream(`${host.url}/api/v1/events/stream?topics=*`, {
    headers: host.authHeaders(admin2Auth),
  });
  cleanup.add(() => adminWild.close());
  assert.equal(adminWild.status, 200, `Expected 200 for admin2 wildcard SSE, got ${adminWild.status}`);

  const adminDemoteStream = await openSseStream(`${host.url}/api/v1/events/stream?topics=e2e.demote.ping`, {
    headers: host.authHeaders(admin2Auth),
  });
  cleanup.add(() => adminDemoteStream.close());
  assert.equal(adminDemoteStream.status, 200, `Expected 200 for admin2 demote-probe SSE, got ${adminDemoteStream.status}`);

  const { session_id: sidA } = await host.createSession({ title: 'Secret Member A' }, actors.member.auth);
  const turnA = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sidA}/messages`, {
    auth: actors.member.auth,
    json: { message: 'TOP_SECRET_MEMBER_A_PAYLOAD' },
  });
  assert.equal(turnA.reason, 'completed');
  await sleep(300);

  const leaked = adminWild.events.filter(
    (ev) => JSON.stringify(ev).includes('TOP_SECRET_MEMBER_A_PAYLOAD') || JSON.stringify(ev).includes(sidA),
  );
  assert.deepEqual(leaked, [], `F1.1a: admin2 wildcard SSE leaked memberA private session: ${JSON.stringify(leaked)}`);

  // 3. Live demotion of admin2 -> viewer immediately terminates active SSE stream AND invalidates JWT
  const tenantSuperadminAuth = await loginSuperadminInTenant(host, adminAuth, adminLogin, {
    tenantId: 't-sse-iso',
    email: adminEmail,
    password: adminPassword,
  });
  await host.json('POST', '/api/v1/tenants/t-sse-iso/members', {
    auth: adminAuth,
    json: { user_id: admin2Created.user.id, role: 'viewer' },
  });
  await host.json('POST', '/api/v1/events/publish', {
    auth: tenantSuperadminAuth,
    json: { topic: 'e2e.demote.ping', payload: { marker: 'POST_DEMOTION_MUST_NOT_DELIVER' } },
  });

  await assert.rejects(
    () => adminDemoteStream.waitForEvent(() => false, 5_000),
    /SSE stream closed/,
    'F1.1a: active SSE stream must close cleanly upon live membership demotion',
  );
  assert.equal(
    adminDemoteStream.events.some((ev) => JSON.stringify(ev).includes('POST_DEMOTION_MUST_NOT_DELIVER')),
    false,
    'F1.1a: demoted user must receive ZERO post-demotion SSE events',
  );

  const afterDemote = await host.request('GET', '/api/v1/auth/me', { auth: admin2Auth });
  assert.equal(afterDemote.status, 401, 'Demoted user old JWT must be immediately rejected with 401');
});

test('T2-PSEC-02: F1.1b admin catalogs and tenant-wide audit/event logs return 403 for member/viewer and isolate tenants', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-rbac-t2-');
  cleanup.add(() => dirs.cleanup());

  const { host, adminAuth, adminLogin, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    cleanup,
  });
  const tenantA = await provisionTenantActors(host, adminAuth, { tenantId: 't-rbac-a', tenantName: 'Tenant A' });
  const tenantB = await provisionTenantActors(host, adminAuth, { tenantId: 't-rbac-b', tenantName: 'Tenant B' });

  const adminRoutes = [
    '/api/v1/permissions/catalog',
    '/api/v1/permissions/audit?limit=20',
    '/api/v1/events/catalog',
    '/api/v1/events/log?limit=20',
    '/api/v1/routes',
  ];
  for (const role of ['member', 'viewer']) {
    for (const route of adminRoutes) {
      const res = await host.request('GET', route, { auth: tenantA[role].auth });
      assert.equal(res.status, 403, `F1.1b: ${role} must receive 403 on ${route}, got ${res.status}: ${res.text}`);
    }
  }

  // Populate /api/v1/permissions/audit for Tenant B via a real fail-closed plugin capability denial
  const auditProbe = await createWasmPluginPackage(dirs.rootDir, {
    id: 'e2e.audit-probe',
    toolName: 'audit_probe',
    includeStoragePerm: false,
  });
  const probeTask = await sharedKit.installCustom(host, auditProbe.id, auditProbe.dir, adminAuth);
  assert.equal(probeTask.status, 'done', `audit-probe install failed: ${probeTask.error}`);
  const deniedStorage = await host.request('POST', `/api/v1/p/${auditProbe.id}/echo`, {
    auth: tenantB.admin.auth,
    json: { op: 'storage_roundtrip', key: 'k', value: 'v' },
  });
  assert.ok(
    deniedStorage.status >= 400 || deniedStorage.json?.ok === false,
    `Expected fail-closed storage denial for audit probe, got ${deniedStorage.status}: ${deniedStorage.text}`,
  );

  // Populate /api/v1/events/log for Tenant B
  const tenantBSuperadmin = await loginSuperadminInTenant(host, adminAuth, adminLogin, {
    tenantId: 't-rbac-b',
    email: adminEmail,
    password: adminPassword,
  });
  await host.json('POST', '/api/v1/events/publish', {
    auth: tenantBSuperadmin,
    json: { topic: 'e2e.tenant_b.probe', payload: { marker: 't-rbac-b-event' } },
  });

  // Positive controls: Tenant B admin sees its own audit & event records
  const auditB = await host.json('GET', '/api/v1/permissions/audit?limit=100', { auth: tenantB.admin.auth });
  assert.ok(
    Array.isArray(auditB) && auditB.some((r) => r.tenant_id === 't-rbac-b' && r.plugin_id === auditProbe.id && r.allowed === false),
    `Positive control: Tenant B admin must see its own audit records, got: ${JSON.stringify(auditB)}`,
  );
  const logB = await host.json('GET', '/api/v1/events/log?limit=100', { auth: tenantB.admin.auth });
  assert.ok(JSON.stringify(logB).includes('e2e.tenant_b.probe'), 'Positive control: Tenant B admin must see its own event log');

  // Negative controls: Tenant A admin sees ZERO Tenant B entries
  const auditA = await host.json('GET', '/api/v1/permissions/audit?limit=100', { auth: tenantA.admin.auth });
  assert.ok(!JSON.stringify(auditA).includes('t-rbac-b'), 'Tenant A admin audit log must never include Tenant B records');
  const logA = await host.json('GET', '/api/v1/events/log?limit=100', { auth: tenantA.admin.auth });
  const serializedLogA = JSON.stringify(logA);
  assert.ok(!serializedLogA.includes('t-rbac-b') && !serializedLogA.includes('e2e.tenant_b.probe'), 'Tenant A admin event log must never include Tenant B records');
});

test('T2-PSEC-03: F1.1c /api/v1/ws ServerWireFrame Error is strictly scoped to subscribed session clients and drops unscoped bus errors', async (t) => {
  const { host, cleanup, adminAuth, adminLogin, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'agent-runtime'],
    withMockLlm: false,
    kit: sharedKit,
  });

  const actors = await provisionTenantActors(host, adminAuth, { tenantId: 't-ws-err', tenantName: 'WS Error Tenant' });
  const foreign = await provisionTenantActors(host, adminAuth, { tenantId: 't-ws-foreign', tenantName: 'WS Foreign Tenant' });

  const { session_id: sidA } = await host.createSession({ title: 'Session A' }, actors.owner.auth);
  const { session_id: sidB } = await host.createSession({ title: 'Session B' }, actors.member.auth);
  const { session_id: sidC } = await host.createSession({ title: 'Foreign C' }, foreign.owner.auth);

  const tkA = await host.issueWsTicket(actors.owner.auth);
  const tkB = await host.issueWsTicket(actors.member.auth);
  const tkC = await host.issueWsTicket(foreign.owner.auth);
  const wsA = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkA.ticket)}`);
  const wsB = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkB.ticket)}`);
  const wsC = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkC.ticket)}`);
  cleanup.add(() => wsA.close());
  cleanup.add(() => wsB.close());
  cleanup.add(() => wsC.close());

  wsA.sendJson({ type: 'subscribe', session_id: sidA });
  wsB.sendJson({ type: 'subscribe', session_id: sidB });
  wsC.sendJson({ type: 'subscribe', session_id: sidC });
  await wsA.waitForJson((f) => f.wire === 'projection' && f.session_id === sidA);
  await wsB.waitForJson((f) => f.wire === 'projection' && f.session_id === sidB);
  await wsC.waitForJson((f) => f.wire === 'projection' && f.session_id === sidC);

  const tenantSuperadminAuth = await loginSuperadminInTenant(host, adminAuth, adminLogin, {
    tenantId: 't-ws-err',
    email: adminEmail,
    password: adminPassword,
  });

  // Publish both a session-scoped error for sidA and an unscoped (session_id: null) bus error
  await host.json('POST', '/api/v1/events/publish', {
    auth: tenantSuperadminAuth,
    json: {
      topic: 'wire.error',
      payload: { wire: 'error', session_id: sidA, message: 'SESSION_A_SENSITIVE_ERROR_TOKEN' },
    },
  });
  await host.json('POST', '/api/v1/events/publish', {
    auth: tenantSuperadminAuth,
    json: {
      topic: 'wire.error',
      payload: { wire: 'error', session_id: null, message: 'UNSCOPED_SENSITIVE_ERROR_TOKEN' },
    },
  });

  // Positive control: wsA MUST receive its subscribed session error
  const deliveredA = await wsA.waitForJson(
    (f) => f.wire === 'error' && f.session_id === sidA && f.message === 'SESSION_A_SENSITIVE_ERROR_TOKEN',
  );
  assert.equal(deliveredA.message, 'SESSION_A_SENSITIVE_ERROR_TOKEN');

  await sleep(300);

  // Negative controls: wsB & wsC receive ZERO wire errors, and wsA NEVER receives unscoped error
  assert.deepEqual(
    wsB.jsonFrames.filter((f) => f.wire === 'error'),
    [],
    `F1.1c: same-tenant sibling wsB received leaked wire error: ${JSON.stringify(wsB.jsonFrames)}`,
  );
  assert.deepEqual(
    wsC.jsonFrames.filter((f) => f.wire === 'error'),
    [],
    `F1.1c: foreign-tenant wsC received leaked wire error: ${JSON.stringify(wsC.jsonFrames)}`,
  );
  assert.equal(
    wsA.jsonFrames.some((f) => JSON.stringify(f).includes('UNSCOPED_SENSITIVE_ERROR_TOKEN')),
    false,
    'F1.1c: unscoped bus ServerWireFrame::Error (session_id: null) must be dropped for all clients',
  );
});

test('T2-PSEC-04: F1.2 + F1.7c UI lease 256 per-tenant 429 quota, reclaim RBAC, and cross-tenant renew-batch denial without cookie leak', async (t) => {
  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'mcp', 'rightbar'],
    kit: sharedKit,
  });

  const tenantA = await provisionTenantActors(host, adminAuth, { tenantId: 't-lease-a', tenantName: 'Lease A' });
  const tenantB = await provisionTenantActors(host, adminAuth, { tenantId: 't-lease-b', tenantName: 'Lease B' });
  await host.createUser(
    { email: 'quota5@t-lease-a.test', display_name: 'Quota 5', password: 'Pass_quota5_2026!', tenant_id: 't-lease-a', role: 'member' },
    adminAuth,
  );
  const u5Login = await host.login({ email: 'quota5@t-lease-a.test', password: 'Pass_quota5_2026!', tenant_id: 't-lease-a' });
  assert.equal(u5Login.status, 200);
  const user5Auth = { bearer: u5Login.json.token };

  const assembly = await host.json('GET', '/api/v1/ui/assembly', { auth: tenantA.member.auth });
  const view = (assembly.views || []).find((v) => v.module_url);
  assert.ok(view, `Expected active UI view with module_url, got: ${JSON.stringify(assembly)}`);

  const leaseA = await host.json('POST', '/api/v1/ui/leases', {
    auth: tenantA.member.auth,
    json: { plugin_id: view.plugin_id, scope: `view:${view.full_view_id}`, entry: view.module_url },
  });
  const leaseB = await host.json('POST', '/api/v1/ui/leases', {
    auth: tenantB.member.auth,
    json: { plugin_id: view.plugin_id, scope: `view:${view.full_view_id}`, entry: view.module_url },
  });

  // Cross-tenant batch renew: Tenant B submits Tenant A's lease + its own valid lease
  const batchRes = await host.request('POST', '/api/v1/ui/leases/renew-batch', {
    auth: tenantB.member.auth,
    json: {
      lease_ids: [leaseA.lease_id, leaseB.lease_id],
    },
  });
  assert.equal(batchRes.status, 200, `renew-batch failed (${batchRes.status}): ${batchRes.text}`);
  const items = batchRes.json?.results ?? batchRes.json?.leases ?? batchRes.json;
  const entryA = items.find((i) => i.lease_id === leaseA.lease_id);
  const entryB = items.find((i) => i.lease_id === leaseB.lease_id);
  assert.ok(entryA && !entryA.lease, `F1.7c: Tenant B must NOT receive Tenant A lease payload: ${JSON.stringify(entryA)}`);
  assert.ok(entryB && entryB.lease?.lease_id === leaseB.lease_id, 'Valid sibling lease B must still renew cleanly');

  const cookies = typeof batchRes.headers.getSetCookie === 'function' ? batchRes.headers.getSetCookie() : [];
  assert.equal(
    cookies.some((c) => c.includes(`agistack_modules_${leaseA.lease_id}=`)),
    false,
    'Must NEVER issue Set-Cookie for cross-tenant denied lease',
  );

  // 5-user MAX_LEASES_PER_TENANT = 256 test (no single user exceeds 60 < MAX_PER_OWNER = 64)
  const allocations = [
    ['owner', tenantA.owner.auth, 60],
    ['admin', tenantA.admin.auth, 60],
    ['viewer', tenantA.viewer.auth, 60],
    ['member', tenantA.member.auth, 59], // +1 existing leaseA = 60
  ];
  for (const [tag, auth, count] of allocations) {
    for (let i = 0; i < count; i += 1) {
      const r = await host.request('POST', '/api/v1/ui/leases', {
        auth,
        json: { plugin_id: view.plugin_id, scope: `tquota-${tag}-${i}`, entry: view.module_url },
      });
      assert.equal(r.status, 200, `Expected 200 for ${tag} lease ${i}, got ${r.status}: ${r.text}`);
    }
  }
  for (let i = 0; i < 16; i += 1) {
    const r = await host.request('POST', '/api/v1/ui/leases', {
      auth: user5Auth,
      json: { plugin_id: view.plugin_id, scope: `tquota-u5-${i}`, entry: view.module_url },
    });
    assert.equal(r.status, 200, `Expected 200 for user5 lease ${i} (tenant total <= 256), got ${r.status}: ${r.text}`);
  }
  const overTenantCap = await host.request('POST', '/api/v1/ui/leases', {
    auth: user5Auth,
    json: { plugin_id: view.plugin_id, scope: 'tquota-u5-overflow', entry: view.module_url },
  });
  assert.equal(overTenantCap.status, 429, `F1.2: 257th tenant lease must return 429, got ${overTenantCap.status}: ${overTenantCap.text}`);

  const tenantBStillOk = await host.request('POST', '/api/v1/ui/leases', {
    auth: tenantB.member.auth,
    json: { plugin_id: view.plugin_id, scope: 'tquota-tenant-b-isolated', entry: view.module_url },
  });
  assert.equal(tenantBStillOk.status, 200, 'F1.2: Tenant A quota exhaustion must NOT starve Tenant B');

  // Landed M1.2 POST /api/v1/ui/leases/reclaim RBAC & reclamation contract
  const reclaimDenied = await host.request('POST', '/api/v1/ui/leases/reclaim', {
    auth: tenantA.member.auth,
    json: { plugin_id: view.plugin_id, idle_ms: 0 },
  });
  assert.equal(reclaimDenied.status, 403, `Expected 403 for member on /ui/leases/reclaim, got ${reclaimDenied.status}`);

  const reclaimOk = await host.request('POST', '/api/v1/ui/leases/reclaim', {
    auth: adminAuth,
    json: { plugin_id: view.plugin_id, idle_ms: 0 },
  });
  assert.equal(reclaimOk.status, 200, `Superadmin /ui/leases/reclaim failed (${reclaimOk.status}): ${reclaimOk.text}`);
  assert.equal(typeof reclaimOk.json?.reclaimed_expired, 'number');
  assert.ok(reclaimOk.json?.reclaimed_idle >= 256, `Expected >= 256 reclaimed_idle, got: ${reclaimOk.text}`);
  assert.equal(reclaimOk.json?.remaining, 0, `Expected 0 remaining leases after reclaim, got: ${reclaimOk.text}`);
});

test('T2-PSEC-05: F1.4b agistack.cloud-edge zombie-tunnel eviction on reconnect and 401 auth_required halt without storm', async (t) => {
  const cleanup = registerCleanup(t);
  const rejectServer = await startRejectingHttpServer({
    status: 401,
    body: { error: 'unauthorized' },
    routes: {
      'GET /api/v1/auth/me': {
        status: 200,
        body: {
          project_id: 'proj-auth-halt',
          tenant_id: 't-auth-halt',
          user_id: 'u-auth-halt',
          email: 'auth-halt@agistack.test',
          role: 'member',
          permissions: [],
          auth_method: 'jwt',
        },
      },
    },
  });
  cleanup.add(() => rejectServer.close());

  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['cloud-edge'],
    kit: sharedKit,
    cleanup,
  });

  const wsUrl = `${host.wsUrl}/api/v1/p/agistack.cloud-edge/ws/device-tunnel`;
  const hello = {
    type: 'device_hello',
    device_id: 'dev-zombie-evict',
    device_name: 'Zombie Probe',
    kind: 'desktop',
    platform: process.platform,
    arch: process.arch,
    app_version: '0.3.0',
    capabilities: ['local_agent'],
    workspaces: [],
  };

  const ws1 = await connectRawWs(wsUrl, { headers: host.authHeaders(adminAuth) });
  cleanup.add(() => ws1.close());
  ws1.sendJson(hello);
  await ws1.waitForJson((f) => f.type === 'hello_ack');

  const ws2 = await connectRawWs(wsUrl, { headers: host.authHeaders(adminAuth) });
  cleanup.add(() => ws2.close());
  ws2.sendJson(hello);
  await ws2.waitForJson((f) => f.type === 'hello_ack');
  await waitUntil(() => ws1.isClosed(), { timeoutMs: 5_000, label: 'stale tunnel ws1 close' });

  const task = await host.json('POST', '/api/v1/p/agistack.cloud-edge/tasks', {
    auth: adminAuth,
    json: { device_id: 'dev-zombie-evict', prompt: 'Dispatch after replacement' },
  });
  const arrived = await ws2.waitForJson((f) => f.type === 'task_dispatch' && f.task_id === task.task_id);
  assert.equal(arrived.task_id, task.task_id);

  // Verify 401 on /api/v1/ws/ticket inside run_tunnel_loop halts with tunnel_state='auth_required' without retry storm
  const { host: deskHost } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['cloud-edge'],
    kit: sharedKit,
    cleanup,
  });
  const connectRes = await deskHost.request('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
    json: { cloud_url: rejectServer.url, token: 'revoked-after-me-token' },
  });
  assert.equal(
    connectRes.status,
    200,
    `Expected /cloud/connect to pass /api/v1/auth/me and launch run_tunnel_loop, got ${connectRes.status}: ${connectRes.text}`,
  );
  assert.ok(
    rejectServer.requests.some((r) => r.method === 'GET' && r.path === '/api/v1/auth/me'),
    'Positive control: connect must verify /api/v1/auth/me',
  );

  const haltedStatus = await waitUntil(
    async () => {
      const st = await deskHost.json('GET', '/api/v1/p/agistack.cloud-edge/cloud/status');
      return st.tunnel_state === 'auth_required' && st.connected === false ? st : null;
    },
    { timeoutMs: 8_000, intervalMs: 50, label: 'F1.4c tunnel_state === auth_required on 401 ws ticket' },
  );
  assert.equal(haltedStatus.tunnel_state, 'auth_required');
  assert.equal(haltedStatus.connected, false);

  await sleep(1_200);
  const wsTicketHits = rejectServer.requests.filter(
    (r) => r.path === '/api/v1/ws/ticket' || r.path.includes('/ws/device-tunnel'),
  ).length;
  assert.ok(wsTicketHits >= 1, `Positive control: run_tunnel_loop must hit /api/v1/ws/ticket, saw ${wsTicketHits}`);
  assert.ok(
    wsTicketHits <= 2,
    `F1.4c: 401 on /api/v1/ws/ticket must halt reconnect loop without retry storm (saw ${wsTicketHits} hits)`,
  );
});

test('T2-PSEC-06: F1.4c-F1.4d agistack.cloud-edge SSRF net-guard block and cross-user Cloud binding isolation', async (t) => {
  const cleanup = registerCleanup(t);
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());

  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['cloud-edge'],
    kit: sharedKit,
    cleanup,
  });

  const tenant = await provisionTenantActors(host, adminAuth, { tenantId: 't-edge-sec', tenantName: 'Edge Sec' });
  const user2 = await host.createUser(
    { email: 'member2@t-edge-sec.test', display_name: 'M2', password: 'Pass_m2_2026!', tenant_id: 't-edge-sec', role: 'member' },
    adminAuth,
  );
  const login2 = await host.login({ email: 'member2@t-edge-sec.test', password: 'Pass_m2_2026!', tenant_id: 't-edge-sec' });
  const user2Auth = { bearer: login2.json.token };
  assert.ok(user2.user.id);

  for (const targetUrl of [canary.url, 'http://169.254.169.254/latest/meta-data/']) {
    const res = await host.request('POST', '/api/v1/p/agistack.cloud-edge/cloud/connect', {
      auth: tenant.member.auth,
      json: { cloud_url: targetUrl, token: 'tok-ssrf' },
    });
    assert.ok(res.status === 400 || res.status === 403, `F1.4d: SSRF connect to ${targetUrl} must fail 400/403, got ${res.status}`);
  }
  assert.equal(canary.getHitCount(), 0, 'F1.4d: agistack-net-guard must prevent any outbound HTTP hit to loopback canary');

  await host.json('POST', '/api/v1/p/agistack.cloud-edge/devices/presence', {
    auth: tenant.member.auth,
    json: { device_id: 'web-user1-only', device_name: 'U1', kind: 'web', platform: 'linux', arch: 'x64', app_version: '0.3.0', capabilities: [], workspaces: [] },
  });
  const u2Devices = await host.json('GET', '/api/v1/p/agistack.cloud-edge/devices', { auth: user2Auth });
  assert.equal(u2Devices.devices.some((d) => d.device_id === 'web-user1-only'), false, 'User 2 must not see User 1 devices');

  const tunnelSrc = readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/backend/src')).combined;
  assert.match(
    tunnelSrc,
    /inbound_execution_principal\s*\(/,
    'F1.4d: agistack.cloud-edge must attenuate inbound tool invocations with inbound_execution_principal()',
  );
});
