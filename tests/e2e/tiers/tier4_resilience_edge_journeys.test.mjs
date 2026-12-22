import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, createEphemeralDirs, randomSecret, sleep, waitUntil } from '../lib/env.mjs';
import { createWasmPluginPackage, startLoopbackCanaryServer } from '../lib/fixtures.mjs';
import { startHost, startHostExpectFailure } from '../lib/host_process.mjs';
import { auditCloudPgAndSandboxContracts, auditPhase4ManifestAndRouting, readRustNonTestDir, readRustNonTestFile } from '../lib/phase_audits.mjs';
import {
  allowLoopbackNetworkPolicy, createLazySignedKit, ensureHostWithPlugins, loginSuperadminInTenant,
  scriptAutoBrokerFault, scriptContextOverflow, scriptHttpErrorWithRetryAfter, scriptMaxTokensSse,
  startMockCatalogServer, startMockCubeSandboxServer, waitForProcessExit,
} from '../lib/phase_mocks.mjs';
import {
  extractToolResultText, findToolResults, provisionTenantActors, readProfilePatchYaml,
  registerCleanup, selectLocalEcho, waitForPendingApproval,
} from '../lib/scenario_helpers.mjs';
import { connectRawWsExpectRejection, connectTicketWs, openSseStream } from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

const AGENT = '/api/v1/p/agistack.agent-runtime';
const SBX = '/api/v1/p/agistack.cloud-sandbox';
const LLM = '/api/v1/p/agistack.llm-router';
const MG = '/api/v1/p/agistack.memory-graph';
const WF = '/api/v1/p/agistack.workflows';
const ORCH = '/api/v1/p/agistack.orchestration';
const CANONICAL_WIRES = new Set(['session_event', 'stream_frame', 'projection', 'error']);
const isSummarizerRequest = (rec) => JSON.stringify(rec.body?.messages || []).includes('Summarize the conversation above');
const isRouterRequest = (rec) => (rec.body?.tools || []).some((tool) => (tool.function?.name || tool.name) === 'route_request');

const assertCanonicalFrames = (frames) => {
  assert.ok(Array.isArray(frames) && frames.length > 0, 'Expected non-empty WS frames');
  for (const f of frames) assert.ok(CANONICAL_WIRES.has(f.wire), `Non-canonical WS wire frame: ${JSON.stringify(f)}`);
};
const msgText = (m) => (typeof m?.content === 'string' ? m.content
  : Array.isArray(m?.content) ? m.content.map((p) => (typeof p?.text === 'string' ? p.text : '')).join('\n') : '');
const extractChildId = (text) => {
  if (!text) return null;
  try {
    const p = JSON.parse(text);
    if (typeof p?.child_session_id === 'string' && p.child_session_id.length > 0) return p.child_session_id;
  } catch { /* regex fallback */ }
  const m = /"child_session_id"\s*:\s*"([^"]+)"/.exec(text);
  return m ? m[1] : null;
};
const sendMsg = (h, sid, message, extra = {}, auth) =>
  h.json('POST', `${AGENT}/sessions/${sid}/messages`, { auth, json: { message, ...extra } });
const getEvents = (h, sid, limit = 150, auth) =>
  h.json('GET', `${AGENT}/sessions/${sid}/events`, { auth, query: { limit } });

async function installThrowingInterceptor(host, dirs, id, topic, auth) {
  const dir = path.join(dirs.rootDir, id);
  await fsp.mkdir(path.join(dir, 'backend'), { recursive: true });
  await fsp.writeFile(path.join(dir, 'agistack-plugin.json'), JSON.stringify({
    schema_version: '2.1', id, name: `Throwing ${topic}`, version: '1.0.0',
    runtime: { kind: 'wasm_js', entry: 'backend/entry.mjs', limits: { max_fuel: 10_000_000, max_wall_ms: 2000 } },
    permissions: { required: [`event:intercept:${topic}`] },
    events: { intercepts: [{ topic, priority: 10 }] },
  }));
  await fsp.writeFile(path.join(dir, 'backend/entry.mjs'), `async function interceptEvent(env, cfg) {\n  throw new Error('simulated ${topic} failure');\n}\n`);
  const task = await sharedKit.installCustom(host, id, dir, auth);
  assert.equal(task.status, 'done', `Install ${id} failed: ${task.error}`);
}

test('T4-PJOURNEY-01: Multi-tenant Cloud security, lease reclaim, CubeSandbox to Docker fallback, sandbox-local bans, and zero-privilege plugin lifecycle', async (t) => {
  const cleanup = registerCleanup(t);
  const cloudDirs = await createEphemeralDirs('agistack-j01-cloud-');
  const deskDirs = await createEphemeralDirs('agistack-j01-desk-');
  cleanup.add(() => cloudDirs.cleanup());
  cleanup.add(() => deskDirs.cleanup());
  const cubeMock = await startMockCubeSandboxServer({ mode: 'healthy' });
  cleanup.add(() => cubeMock.close());
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());

  const cloudSecretKey = randomSecret(32);
  const allowedOrigin = 'https://ops.agistack.example';

  // Step 1: Boot hardened Cloud host (never withMockLlm on Cloud; use local/echo for Cloud turns)
  const { host, adminAuth, adminLogin, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['llm-router', 'agent-runtime', 'tools-workspace', 'mcp', 'rightbar', 'memory-graph', 'cloud-sandbox'],
    withMockLlm: false, dataDir: cloudDirs.dataDir, workspaceDir: cloudDirs.workspaceDir,
    env: { AGISTACK_CORS_ORIGINS: allowedOrigin }, hostOpts: { secretKey: cloudSecretKey }, kit: sharedKit, cleanup,
  });
  await selectLocalEcho(host, adminAuth);

  assert.equal(fs.existsSync(path.join(cloudDirs.dataDir, '.agistack-data.lock')), true);
  const lockFail = await startHostExpectFailure({ profile: 'cloud', dataDir: cloudDirs.dataDir, workspaceDir: cloudDirs.workspaceDir, keepDirsOnFailure: true });
  assert.notEqual(lockFail.exitCode, 0);
  assert.match(`${lockFail.stderr}\n${lockFail.stdout}`, /lock|in use|another/i);

  assert.equal((await host.json('GET', '/api/v1/security/network-policy', { auth: adminAuth })).policy?.mode, 'strict');
  const corsGood = await host.request('OPTIONS', '/health', { auth: 'none', headers: { Origin: allowedOrigin, 'Access-Control-Request-Method': 'GET' } });
  assert.equal(corsGood.headers.get('access-control-allow-origin'), allowedOrigin);
  const corsBad = await host.request('OPTIONS', '/health', { auth: 'none', headers: { Origin: 'https://evil.example', 'Access-Control-Request-Method': 'GET' } });
  assert.notEqual(corsBad.headers.get('access-control-allow-origin'), 'https://evil.example', 'F1.6b: disallowed CORS origin must not be reflected');

  // Step 2: Multi-tenant SSE demotion, admin RBAC, scoped WS Error, ticket anti-replay & memory-graph isolation
  const orgA = await provisionTenantActors(host, adminAuth, { tenantId: 't-j01-a', tenantName: 'J01 Org A' });
  const orgB = await provisionTenantActors(host, adminAuth, { tenantId: 't-j01-b', tenantName: 'J01 Org B' });
  const auditorA = await host.createUser({ email: 'auditor@t-j01-a.test', display_name: 'Auditor A', password: 'Pass_auditor_2026!', tenant_id: 't-j01-a', role: 'admin' }, adminAuth);
  const auditorAuth = { bearer: (await host.login({ email: 'auditor@t-j01-a.test', password: 'Pass_auditor_2026!', tenant_id: 't-j01-a' })).json.token };

  for (const route of ['/api/v1/permissions/catalog', '/api/v1/events/catalog', '/api/v1/routes', '/api/v1/events/log?limit=20']) {
    assert.equal((await host.request('GET', route, { auth: orgA.member.auth })).status, 403);
  }
  for (const topic of ['*', 'wire.*']) {
    const s = await openSseStream(`${host.url}/api/v1/events/stream?topics=${encodeURIComponent(topic)}`, { headers: host.authHeaders(orgA.member.auth) });
    cleanup.add(() => s.close());
    assert.equal(s.status, 403);
  }
  const audWire = await openSseStream(`${host.url}/api/v1/events/stream?topics=wire.*`, { headers: host.authHeaders(auditorAuth) });
  cleanup.add(() => audWire.close());
  assert.equal(audWire.status, 403);
  const audSse = await openSseStream(`${host.url}/api/v1/events/stream?topics=j01.demote.probe`, { headers: host.authHeaders(auditorAuth) });
  cleanup.add(() => audSse.close());
  assert.equal(audSse.status, 200);

  const { session_id: sidA } = await host.createSession({ title: 'J01 A' }, orgA.member.auth);
  const { session_id: sidB } = await host.createSession({ title: 'J01 B' }, orgB.owner.auth);
  const tkA = await host.issueWsTicket(orgA.member.auth);
  const tkB = await host.issueWsTicket(orgB.owner.auth);
  const wsA = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkA.ticket)}`);
  const wsB = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkB.ticket)}`);
  cleanup.add(() => wsA.close());
  cleanup.add(() => wsB.close());
  assert.equal((await connectRawWsExpectRejection(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(tkA.ticket)}`)).status, 401);

  wsA.sendJson({ type: 'subscribe', session_id: sidA });
  wsB.sendJson({ type: 'subscribe', session_id: sidB });
  await wsA.waitForJson((f) => f.wire === 'projection' && f.session_id === sidA);
  await wsB.waitForJson((f) => f.wire === 'projection' && f.session_id === sidB);
  assertCanonicalFrames(wsA.jsonFrames);
  assertCanonicalFrames(wsB.jsonFrames);

  assert.equal((await sendMsg(host, sidA, 'J01_ORG_A_PRIVATE', {}, orgA.member.auth)).reason, 'completed');
  const tenantASuper = await loginSuperadminInTenant(host, adminAuth, adminLogin, { tenantId: 't-j01-a', email: adminEmail, password: adminPassword });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'wire.error', payload: { wire: 'error', session_id: sidA, message: 'J01_SCOPED_ERR' } } });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'wire.error', payload: { wire: 'error', session_id: null, message: 'J01_UNSCOPED_ERR' } } });
  await wsA.waitForJson((f) => f.wire === 'error' && f.session_id === sidA && f.message === 'J01_SCOPED_ERR');
  await sleep(250);
  assert.deepEqual(wsB.jsonFrames.filter((f) => f.wire === 'error'), []);
  assert.equal(wsA.jsonFrames.some((f) => JSON.stringify(f).includes('J01_UNSCOPED_ERR')), false);

  await host.json('POST', '/api/v1/tenants/t-j01-a/members', { auth: adminAuth, json: { user_id: auditorA.user.id, role: 'viewer' } });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'j01.demote.probe', payload: { marker: 'J01_POST_DEMOTE' } } });
  await assert.rejects(() => audSse.waitForEvent(() => false, 5_000), /SSE stream closed/);
  assert.equal(audSse.events.some((e) => JSON.stringify(e).includes('J01_POST_DEMOTE')), false);
  assert.equal((await host.request('GET', '/api/v1/auth/me', { auth: auditorAuth })).status, 401);

  await host.json('POST', `${MG}/memories`, { auth: orgA.member.auth, json: { project_id: 't-j01-a:ops', title: 'J01 Secret', content: 'J01_ORG_A_MEM', tags: ['j01'] } });
  assert.equal((await host.request('GET', `${MG}/memories`, { auth: orgB.member.auth, query: { project_id: 't-j01-a:ops', limit: 10 } })).status, 403);
  assert.deepEqual(await host.json('GET', `${MG}/memories`, { auth: orgB.member.auth, query: { project_id: 't-j01-b:ops', q: 'J01_ORG_A_MEM', limit: 10 } }), []);

  // Step 3: UI lease reclaim RBAC, >100 task queue drain & zero-privilege plugin lifecycle
  const asm = await host.json('GET', '/api/v1/ui/assembly', { auth: orgA.member.auth });
  const target = (asm.views || []).find((v) => v.module_url) || (asm.slots || []).find((s) => s.module_url);
  assert.ok(target, 'Expected leasable UI target');
  await host.json('POST', '/api/v1/ui/leases', {
    auth: orgA.member.auth,
    json: { plugin_id: target.plugin_id, scope: target.full_view_id ? `view:${target.full_view_id}` : `slot:${target.slot}:${target.id}`, entry: target.module_url },
  });
  assert.equal((await host.request('POST', '/api/v1/ui/leases/reclaim', { auth: orgA.member.auth, json: { idle_ms: 0 } })).status, 403);
  assert.equal((await host.json('POST', '/api/v1/ui/leases/reclaim', { auth: adminAuth, json: { idle_ms: 0 } })).remaining, 0);

  const qTasks = [];
  for (let i = 0; i < 102; i += 1) {
    qTasks.push((await host.json('POST', '/api/v1/plugins/install', { auth: adminAuth, json: { spec: path.join(cloudDirs.rootDir, `missing-j01-${i}.agipkg`), accept_risk: false } })).id);
  }
  assert.equal((await host.pollPluginTask(qTasks.at(-1), { auth: adminAuth, timeoutMs: 30_000 })).status, 'failed');
  assert.ok((await host.json('GET', '/api/v1/plugins/tasks', { auth: adminAuth })).length <= 100);

  const p4 = auditPhase4ManifestAndRouting(REPO_ROOT);
  assert.equal(p4.ok, true, `Phase 4 audit failed:\n${p4.failures.join('\n')}`);
  const healthCaps = (await host.json('GET', '/health', { auth: 'none' })).active_capabilities || [];
  assert.ok(healthCaps.includes('capability:agent-runtime') && healthCaps.includes('capability:workspace-tools'));
  sharedKit.cli('check', path.join(REPO_ROOT, 'plugins/agistack.cloud-sandbox'), '--strict');

  const deskOnly = await createWasmPluginPackage(cloudDirs.rootDir, { id: 'e2e.j01-desk-only', toolName: 'j01_desk' });
  const dm = JSON.parse(await fsp.readFile(deskOnly.manifestPath, 'utf8'));
  dm.compatibility.platforms = ['desktop'];
  await fsp.writeFile(deskOnly.manifestPath, JSON.stringify(dm));
  assert.equal((await sharedKit.installCustom(host, deskOnly.id, deskOnly.dir, adminAuth, { allowIncompatible: false })).status, 'failed');

  const prov = await createWasmPluginPackage(cloudDirs.rootDir, { id: 'e2e.j01-prov', version: '1.0.0', toolName: 'j01_prov' });
  const pm = JSON.parse(await fsp.readFile(prov.manifestPath, 'utf8'));
  pm.provides.push('capability:j01-cap');
  await fsp.writeFile(prov.manifestPath, JSON.stringify(pm));
  await fsp.writeFile(prov.entryPath, (await fsp.readFile(prov.entryPath, 'utf8')).replace('status: 200,\n    body: {', "status: 200,\n    headers: { 'x-j01-hdr': 'ok' },\n    body: {"));
  assert.equal((await sharedKit.installCustom(host, prov.id, prov.dir, adminAuth)).status, 'done');

  const badCons = await createWasmPluginPackage(cloudDirs.rootDir, { id: 'e2e.j01-bad', toolName: 'j01_bad', dependencies: [{ target: 'capability:j01-cap', version_range: '>=9.0.0', optional: false }] });
  const badTk = await sharedKit.installCustom(host, badCons.id, badCons.dir, adminAuth);
  const badRow = ((await host.json('GET', '/api/v1/plugins', { auth: adminAuth })).plugins || []).find((p) => p.id === badCons.id);
  assert.ok(badTk.status === 'failed' || badRow?.state !== 'active');

  const cons = await createWasmPluginPackage(cloudDirs.rootDir, { id: 'e2e.j01-cons', toolName: 'j01_cons', dependencies: [{ target: 'capability:j01-cap', version_range: '^1.0.0', optional: false }] });
  assert.equal((await sharedKit.installCustom(host, cons.id, cons.dir, adminAuth)).status, 'done');

  // QuickJS admits four active calls per mount. Exercise both a full pool
  // and reuse of those instances without relying on earlier calls finishing.
  for (const batch of [[0, 1, 2, 3], [4, 5]]) {
    await Promise.all(batch.map(async seq => {
      const r = await host.request('POST', `/api/v1/p/${prov.id}/echo`, { auth: adminAuth, json: { seq } });
      assert.equal(r.status, 200);
      assert.equal(r.headers.get('x-j01-hdr'), 'ok');
      assert.equal(r.json.echo.seq, seq);
    }));
  }

  const disableWithConsumer = async () => {
    const disabled = await host.json('POST', `/api/v1/plugins/${prov.id}/toggle`, {
      auth: adminAuth, json: { enabled: false, cascade: true },
    });
    assert.equal(disabled.enabled, false);
    assert.ok(disabled.affected_plugins.includes(cons.id));
    assert.match((await readProfilePatchYaml(cloudDirs.dataDir, 'cloud')) || '', /cascade_disabled_dependents[\s\S]*e2e\.j01-cons/);
  };
  await disableWithConsumer();
  assert.equal((await host.request('POST', `/api/v1/p/${prov.id}/echo`, { auth: adminAuth, json: { p: 1 } })).status, 503);
  await host.json('POST', `/api/v1/plugins/${prov.id}/toggle`, { auth: adminAuth, json: { enabled: true, cascade: false } });
  assert.equal((await host.request('POST', `/api/v1/p/${prov.id}/echo`, { auth: adminAuth, json: { p: 2 } })).status, 200);
  // Only consumers disabled by the current cascade are recorded. Re-enable the
  // consumer explicitly after checking that the provider-only toggle left it off.
  const afterEnable = await host.json('GET', '/api/v1/plugins', { auth: adminAuth });
  assert.equal(afterEnable.plugins.find(p => p.id === cons.id)?.enabled, false);
  const restored = await host.json('POST', `/api/v1/plugins/${cons.id}/toggle`, {
    auth: adminAuth, json: { enabled: true, cascade: false },
  });
  assert.equal(restored.state, 'active');
  await disableWithConsumer();

  // Dedicated purge plugin so e2e.j01-cons stays cascade-disabled across Cloud restart
  const purgePkg = await createWasmPluginPackage(cloudDirs.rootDir, { id: 'e2e.j01-purge', toolName: 'j01_purge' });
  await fsp.writeFile(purgePkg.entryPath, (await fsp.readFile(purgePkg.entryPath, 'utf8')).replace("if (body && body.op === 'storage_roundtrip') {", "if (body && body.op === 'storage_get') { return { status: 200, body: { ok: true, value: await host.storage.get(String(body.key || '')) } }; }\n  if (body && body.op === 'storage_roundtrip') {"));
  assert.equal((await sharedKit.installCustom(host, purgePkg.id, purgePkg.dir, adminAuth)).status, 'done');
  await host.json('PUT', `/api/v1/plugins/${purgePkg.id}/config`, { auth: adminAuth, json: { config: { prefix: 'j01', api_token: 'j01-purge-secret' } } });
  await host.json('POST', `/api/v1/p/${purgePkg.id}/echo`, { auth: adminAuth, json: { op: 'storage_roundtrip', key: 'j01_k', value: 'j01_v' } });
  assert.equal((await host.pollPluginTask((await host.json('DELETE', `/api/v1/plugins/${purgePkg.id}`, { auth: adminAuth })).id, { auth: adminAuth })).status, 'done');
  assert.equal((await sharedKit.installCustom(host, purgePkg.id, purgePkg.dir, adminAuth)).status, 'done');
  assert.equal((await host.json('POST', `/api/v1/p/${purgePkg.id}/echo`, { auth: adminAuth, json: { probe: 1 } })).has_secret, false);
  assert.equal((await host.json('POST', `/api/v1/p/${purgePkg.id}/echo`, { auth: adminAuth, json: { op: 'storage_get', key: 'j01_k' } })).value ?? null, null);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/runtime/src/event_bus/execution.rs')), /cached_view|view_cache|execution_view_cache|Arc<EventBusInner>/i);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/plugin-sdk/src/native.rs')), /\bstorage_delete_many\b/);

  // Step 4: Cloud-side Decision #4 cloud-sandbox defaults, os_local 400, Strict policy, /configure & cascade restart persistence
  const initSbx = await host.json('GET', `${SBX}/status`, { auth: adminAuth });
  assert.equal(initSbx.active_provider, 'cubesandbox');
  assert.equal(initSbx.fallback_provider, 'docker');
  assert.equal(initSbx.fallback_enabled, true);
  assert.equal(initSbx.effective_provider, 'cubesandbox');
  assert.equal(initSbx.degraded, false);
  assert.equal(initSbx.fallback_reason, null);
  assert.equal((await host.request('POST', `${SBX}/configure`, { auth: adminAuth, json: { fallback_provider: 'os_local' } })).status, 400);
  assert.equal((await host.json('POST', `${SBX}/configure`, {
    auth: adminAuth,
    json: { active_provider: 'cubesandbox', cubesandbox_api_url: cubeMock.url, cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp, cubesandbox_proxy_port: cubeMock.proxyPort, idle_timeout_secs: 360 },
  })).ok, true);
  assert.equal((await host.json('POST', `${SBX}/test`, { auth: adminAuth, json: {} })).healthy, false);
  assert.equal(cubeMock.requests.length, 0);
  await allowLoopbackNetworkPolicy(host, adminAuth);
  assert.equal((await host.json('POST', `${SBX}/test`, { auth: adminAuth, json: {} })).healthy, true);

  await host.stop({ keepDirs: true });
  const cloudRestarted = await startHost({
    profile: 'cloud', dataDir: cloudDirs.dataDir, workspaceDir: cloudDirs.workspaceDir,
    secretKey: cloudSecretKey, bootstrapAdminEmail: adminEmail, bootstrapAdminPassword: adminPassword,
  });
  cleanup.add(() => cloudRestarted.stop({ keepDirs: true }));
  const reLogin = await cloudRestarted.login({ email: adminEmail, password: adminPassword });
  assert.equal(reLogin.status, 200);
  const reAuth = { bearer: reLogin.json.token };
  const sbxPersisted = await cloudRestarted.json('GET', `${SBX}/status`, { auth: reAuth });
  assert.equal(sbxPersisted.cubesandbox_api_url, cubeMock.url);
  assert.equal(sbxPersisted.idle_timeout_secs, 360);
  const consPersisted = ((await cloudRestarted.json('GET', '/api/v1/plugins', { auth: reAuth })).plugins || []).find((p) => p.id === cons.id);
  assert.ok(consPersisted && consPersisted.enabled === false, 'F4.3a: e2e.j01-cons must stay disabled after Cloud restart');

  // Step 5: Desktop host with mockLlm: CubeSandbox pause/resume -> 503 Docker fallback -> toggle OFF sandbox-local F3.2e -> F4.2c interceptors
  const fakeHome = path.join(deskDirs.rootDir, 'home');
  for (const sub of ['.ssh', '.aws', '.gnupg']) await fsp.mkdir(path.join(fakeHome, sub), { recursive: true });
  await fsp.mkdir(path.join(deskDirs.dataDir, 'credential-vault'), { recursive: true });
  const secretCanaries = [
    [path.join(fakeHome, '.ssh', 'id_rsa'), 'J01_SSH_CANARY'],
    [path.join(fakeHome, '.aws', 'credentials'), 'J01_AWS_CANARY'],
    [path.join(fakeHome, '.gnupg', 'secring.gpg'), 'J01_GPG_CANARY'],
    [path.join(deskDirs.dataDir, 'credential-vault', 'vault.key'), 'J01_VAULT_CANARY'],
  ];
  for (const [p, tok] of secretCanaries) await fsp.writeFile(p, tok, 'utf8');
  await fsp.writeFile(path.join(deskDirs.workspaceDir, 'allowed_probe.txt'), 'WORKSPACE_READABLE_OK', 'utf8');

  const { host: deskHost, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'cloud-sandbox'],
    withMockLlm: true, dataDir: deskDirs.dataDir, workspaceDir: deskDirs.workspaceDir, env: { HOME: fakeHome }, kit: sharedKit, cleanup,
  });
  await deskHost.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });
  await deskHost.json('POST', `${SBX}/configure`, {
    json: { active_provider: 'cubesandbox', cubesandbox_api_url: cubeMock.url, cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp, cubesandbox_proxy_port: cubeMock.proxyPort },
  });

  // 5.1 Healthy CubeSandbox bash turn + pause/resume lifecycle
  const { session_id: sbxSid } = await deskHost.createSession({ title: 'J01 Cube Healthy' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j01_cube_ok', name: 'bash', arguments: { command: 'echo healthy_cube' } }] });
  mockLlm.enqueueTurn({ text: 'Healthy cube turn finished.' });
  await sendMsg(deskHost, sbxSid, 'Run healthy cube bash');
  const sbxList = await deskHost.json('GET', `${SBX}/sandboxes`);
  const sbxId = sbxList.sandboxes?.[0]?.sandbox_id;
  assert.ok(sbxId, `Expected active CubeSandbox lease in GET /sandboxes, got: ${JSON.stringify(sbxList)}`);
  assert.equal((await deskHost.json('POST', `${SBX}/sandboxes/${sbxId}/pause`, { json: {} })).state, 'paused');
  assert.equal((await deskHost.request('POST', `${SBX}/sandboxes/${sbxId}/resume`, { json: {} })).status, 200);
  assert.equal((await deskHost.json('GET', `${SBX}/status`)).degraded, false);

  // 5.2 CubeSandbox 503 Unavailable -> hardened Docker fallback, NEVER os_local
  cubeMock.setMode('unavailable_503');
  const sentinel503 = path.join(deskDirs.workspaceDir, 'j01_no_local_503');
  const { session_id: fbSid } = await deskHost.createSession({ title: 'J01 Cube 503 Fallback' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j01_cube_503', name: 'bash', arguments: { command: `touch ${sentinel503} && echo fb` } }] });
  mockLlm.enqueueTurn({ text: '503 fallback turn finished.' });
  await sendMsg(deskHost, fbSid, 'Trigger 503 Docker fallback');
  assert.equal(fs.existsSync(sentinel503), false, 'Decision #4: must NEVER fall back to os_local');
  const fbSt = await deskHost.json('GET', `${SBX}/status`);
  assert.equal(fbSt.active_provider, 'cubesandbox');
  assert.equal(fbSt.effective_provider, 'docker');
  assert.equal(fbSt.degraded, true);
  assert.ok(typeof fbSt.fallback_reason === 'string' && fbSt.fallback_reason.length > 0);

  // 5.3 Toggle cloud-sandbox OFF -> sandbox-local F3.2e secret & egress confinement (BEFORE throwing tools.pipeline!)
  assert.equal(auditCloudPgAndSandboxContracts(REPO_ROOT).ok, true);
  await deskHost.json('POST', '/api/v1/plugins/agistack.cloud-sandbox/toggle', { json: { enabled: false } });
  const { session_id: locSid } = await deskHost.createSession({ title: 'J01 Sandbox Local' });
  const probeCmd = `cat allowed_probe.txt; cat ${secretCanaries.map(([p]) => `"${p}"`).join(' ')} 2>&1 || true; (curl -sS --max-time 2 "${canary.url}" || node -e "fetch('${canary.url}').catch(()=>{})") 2>&1 || true`;
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j01_local_probe', name: 'bash', arguments: { command: probeCmd } }] });
  mockLlm.enqueueTurn({ text: 'Local sandbox probe complete.' });
  await sendMsg(deskHost, locSid, 'Probe sandbox-local bans');
  const locEvs = await getEvents(deskHost, locSid, 100);
  const locRes = findToolResults(locEvs, 'j01_local_probe')[0];
  assert.ok(locRes && extractToolResultText(locRes).includes('WORKSPACE_READABLE_OK'));
  for (const [, tok] of secretCanaries) assert.equal(JSON.stringify(locEvs).includes(tok), false, `F3.2e: leaked ${tok}`);
  assert.equal(canary.getHitCount(), 0);

  // 5.4 Live F4.2c interceptors: throwing tools.catalog isolated vs throwing tools.pipeline fail-closed
  await installThrowingInterceptor(deskHost, deskDirs, 'e2e.j01-bad-cat', 'tools.catalog');
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j01_cat_ok', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: 'Catalog fault isolated.' });
  await sendMsg(deskHost, locSid, 'List under bad catalog');
  const catRes = findToolResults(await getEvents(deskHost, locSid, 150), 'j01_cat_ok')[0];
  assert.ok(catRes && !catRes.is_error, 'F4.2c: throwing tools.catalog must be fault-isolated');

  await installThrowingInterceptor(deskHost, deskDirs, 'e2e.j01-bad-pipe', 'tools.pipeline');
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j01_pipe_deny', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: 'Pipeline denied fail-closed.' });
  await sendMsg(deskHost, locSid, 'List under bad pipeline');
  const pipeRes = findToolResults(await getEvents(deskHost, locSid, 200), 'j01_pipe_deny')[0];
  assert.ok(pipeRes && pipeRes.is_error === true, 'F4.2c: throwing tools.pipeline must fail closed');
  assert.match(extractToolResultText(pipeRes), /POLICY_BUS_ERROR|tool policy|intercept|pipeline/i);
});

test('T4-PJOURNEY-02: Long-running autonomous session with retries, compaction, AutoBroker, SIGKILL and HITL restart recovery, subagents, workflows, schedules, PTC, and SIGTERM drain', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-j02-long-');
  cleanup.add(() => dirs.cleanup());

  const pidFile = path.join(dirs.rootDir, 'mcp_gc.pid');
  const trackedPids = new Set();
  const readPids = () => (!fs.existsSync(pidFile) ? [] : fs.readFileSync(pidFile, 'utf8')
    .split(/\r?\n/).map((l) => Number.parseInt(l.trim(), 10)).filter((n) => Number.isInteger(n) && n > 1));
  cleanup.add(() => {
    for (const pid of new Set([...trackedPids, ...readPids()])) {
      try { process.kill(pid, 'SIGKILL'); } catch { /* already dead */ }
    }
  });
  let releaseCrashStall = null;
  cleanup.add(() => releaseCrashStall?.());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'subagent-team', 'mcp', 'workflows', 'orchestration', 'ptc-wasm'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  const catalogSrv = await startMockCatalogServer(mockLlm);
  cleanup.add(() => catalogSrv.close());

  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: 'J02 Autonomous Primary' });
  const { session_id: sidSibling } = await host.createSession({ title: 'J02 Sibling' });

  // Step 1: 429 Retry-After + 503 retry, duplicate call_id Stage-2 extractive compaction, MaxTokens, AutoBroker
  const retryBase = mockLlm.requests.length;
  mockLlm.enqueueScript(scriptHttpErrorWithRetryAfter({ status: 429, retryAfter: '1' }));
  mockLlm.enqueueScript(scriptHttpErrorWithRetryAfter({ status: 503, retryAfter: null, errorType: 'server_error', message: 'busy' }));
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'dup_j02_call', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: `Turn 1 completed ${'a'.repeat(200)}` });
  assert.equal((await sendMsg(host, sid, 'Start autonomous run')).reason, 'completed');
  assert.ok(mockLlm.requests[retryBase + 1].timestampMs - mockLlm.requests[retryBase].timestampMs >= 800);

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'dup_j02_call', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: `Turn 2 completed ${'x'.repeat(200)}` });
  assert.equal((await sendMsg(host, sid, 'Second pass')).reason, 'completed');

  const compStart = mockLlm.requests.length;
  let overflowSent = false;
  const oaOverflow = scriptContextOverflow({ provider: 'openai' });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((rec, res) => {
    if (isSummarizerRequest(rec)) return { status: 400, errorBody: { error: { type: 'invalid_request_error', message: 'no summarizer' } } };
    if (!overflowSent) { overflowSent = true; return oaOverflow(rec, res); }
    return { text: 'Extractive fallback ok.' };
  });
  assert.equal((await sendMsg(host, sid, 'Trigger overflow compaction')).reason, 'completed');
  const compReqs = mockLlm.requests.slice(compStart).filter((r) => !isSummarizerRequest(r));
  assert.ok(compReqs.length >= 2 && (compReqs.at(-1)?.body?.messages || [])[0]?.role === 'system');

  mockLlm.clearQueue();
  mockLlm.setDefaultTurn(null);
  mockLlm.enqueueScript(scriptMaxTokensSse({ format: 'openai', text: 'Truncated write', truncatedToolCall: { id: 'call_j02_trunc', name: 'write', partialJson: '{"path":"j02_must_not_exist.txt","content":"bad' } }));
  mockLlm.enqueueTurn({ text: 'Rejected truncated tool call.' });
  await sendMsg(host, sid, 'Truncated tool call');
  assert.equal(fs.existsSync(path.join(dirs.workspaceDir, 'j02_must_not_exist.txt')), false);

  mockLlm.enqueueScript(scriptMaxTokensSse({ format: 'openai', text: 'J02 preserved partial prose.' }));
  const proseMax = await sendMsg(host, sid, 'Long prose max_tokens');
  assert.notEqual(proseMax.reason, 'error');
  assert.match(proseMax.final_text || '', /J02 preserved partial prose/);

  await host.json('POST', `${LLM}/catalog/refresh`, { json: { base_url: catalogSrv.catalogUrl } });
  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'openai', api_key: 'sk-1', activate: false } });
  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'deepseek', api_key: 'sk-2', activate: false } });
  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'auto', activate: true } });
  const autoOff = mockLlm.requests.length;
  mockLlm.enqueueScript(scriptAutoBrokerFault({ mode: 'invalid_json' }));
  mockLlm.enqueueTurn({ text: 'AutoBroker fallback completed.' });
  assert.equal((await sendMsg(host, sid, 'AutoBroker fault')).reason, 'completed');
  const autoReqs = mockLlm.requests.slice(autoOff);
  assert.equal(autoReqs.some(isRouterRequest), true);
  assert.equal(autoReqs.some((r) => !isRouterRequest(r) && r.body?.model === 'mock-primary'), true);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/llm/src/broker.rs')), /\bROUTER_TIMEOUT\b|\brouter_timeout\b|Duration::from_secs\s*\(\s*15\s*\)/);
  await host.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });

  // Step 2: Mid-turn SIGKILL crash recovery (F2.2a)
  const opId = 'op_j02_sigkill';
  const chunkReached = new Promise((resolve) => {
    mockLlm.enqueueTurn({
      text: ['j02-chunk-0-', 'j02-chunk-1'],
      beforeChunk: async (idx) => { if (idx === 1) { resolve(); await new Promise((r) => { releaseCrashStall = r; }); } },
    });
  });
  const inflight = host.request('POST', `${AGENT}/sessions/${sid}/messages`, { json: { operation_id: opId, message: 'Crash mid-turn' }, timeoutMs: 10_000 }).catch(() => null);
  await chunkReached;
  const sigkillExit = waitForProcessExit(host.child, 5_000, 'j02 SIGKILL exit');
  host.child.kill('SIGKILL');
  releaseCrashStall?.();
  await sigkillExit;
  await inflight;

  const host2 = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, env: { AGISTACK_HITL_INLINE_PARK_MS: '1500' } });
  cleanup.add(() => host2.stop({ keepDirs: true }));
  await host2.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });
  const receipt = await host2.json('GET', `${AGENT}/operations/${opId}`, { query: { session_id: sid } });
  assert.equal(receipt.status, 'unknown');
  assert.ok(receipt.revision !== undefined && receipt.revision !== null);
  mockLlm.enqueueTurn({ text: 'Recovered after SIGKILL.' });
  assert.equal((await host2.request('POST', `${AGENT}/operations/${opId}/review?action=resume`, {
    json: { session_id: sid, request_id: 'req_j02_resume', expected_revision: receipt.revision },
  })).status, 200);
  await waitUntil(async () => (JSON.stringify(await getEvents(host2, sid, 200)).includes('Recovered after SIGKILL.') ? true : null), { timeoutMs: 10_000, label: 'j02 SIGKILL resume' });

  // Step 3: Lock-releasing durable HITL across restart + sibling concurrency + durable steer + CostBudget
  await host2.json('PUT', `${AGENT}/permissions`, { json: { preset: 'workspace_write' } });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_j02_hitl', name: 'bash', arguments: { command: 'printf j02-approved > j02_hitl.txt' } }], usage: { prompt_tokens: 150, completion_tokens: 40 } });
  const hitlPromise = host2.request('POST', `${AGENT}/sessions/${sid}/messages`, { json: { message: 'Run gated bash' } });
  const [pending] = await waitForPendingApproval(host2, sid);
  assert.equal(pending?.call_id, 'call_j02_hitl');
  assert.equal((await hitlPromise).json?.reason, 'awaiting_human');

  mockLlm.enqueueTurn({ text: 'Sibling ran unobstructed.' });
  assert.equal((await sendMsg(host2, sidSibling, 'Run sibling')).reason, 'completed');
  await host2.json('POST', `${AGENT}/sessions/${sid}/steer`, { json: { message: 'J02_DURABLE_STEER' } });

  await host2.stop({ keepDirs: true });
  const host3 = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => host3.stop({ keepDirs: true }));
  await host3.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });
  assert.ok((await host3.json('GET', `${AGENT}/sessions/${sid}/approvals`)).some((a) => a.call_id === 'call_j02_hitl'));
  const snapPre = await host3.json('GET', `${AGENT}/sessions/${sid}`);
  assert.ok((snapPre.pending_inbox_next_turn || 0) + (snapPre.pending_inbox_next_step || 0) >= 1);

  mockLlm.enqueueTurn({ text: 'Approved bash completed.', usage: { prompt_tokens: 180, completion_tokens: 25 } });
  mockLlm.setDefaultTurn({ text: 'Steer drained.' });
  assert.equal((await host3.json('POST', `${AGENT}/sessions/${sid}/approvals/call_j02_hitl`, { json: { decision: 'approve_once' } })).reason, 'completed');
  assert.equal(await fsp.readFile(path.join(dirs.workspaceDir, 'j02_hitl.txt'), 'utf8'), 'j02-approved');
  const snapPost = await host3.json('GET', `${AGENT}/sessions/${sid}`);
  assert.ok((snapPost.total_usage?.input_tokens || snapPost.total_usage?.prompt_tokens || 0) > 0);
  const doomSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/core/src/agent/doom_loop.rs'));
  assert.match(doomSrc, /\bmax_cost_micros\b/);
  assert.match(doomSrc, /\bmax_wall_ms\b/);

  // Step 4: Subagents, MCP killpg, Workflow, Schedule, PTC interrupt, EventJournal, SessionMetaCache & open-stream SIGTERM drain
  await host3.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn(null);
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j02_tcreate', name: 'team_task_create', arguments: { subject: 'J02 Shared Task', description: 'Board' } }] });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j02_tlist', name: 'team_task_list', arguments: {} }] });
  mockLlm.enqueueTurn({ text: 'Board listed.' });
  assert.equal((await sendMsg(host3, sid, 'Create and list task')).reason, 'completed');
  const boardList = findToolResults(await getEvents(host3, sid, 250), 'j02_tlist')[0];
  assert.ok(boardList && !boardList.is_error && extractToolResultText(boardList).includes('J02 Shared Task'));

  let subStep = 0;
  let capturedChildId = null;
  mockLlm.setDefaultTurn((rec) => {
    const msgs = Array.isArray(rec.body?.messages) ? rec.body.messages : [];
    if (msgs.some((m) => m.role === 'user' && msgText(m).includes('J02 child task'))) return { text: 'Child done.' };
    if (!capturedChildId) {
      for (const m of msgs) {
        if (m.role !== 'tool') continue;
        const id = extractChildId(msgText(m));
        if (id) { capturedChildId = id; break; }
      }
    }
    subStep += 1;
    if (subStep === 1) return { toolCalls: [{ id: 'j02_spawn', name: 'spawn_subagent', arguments: { prompt: 'J02 child task', wait: false, role: 'worker' } }] };
    if (subStep === 2) return { toolCalls: [{ id: 'j02_slist', name: 'list_subagents', arguments: {} }] };
    if (subStep === 3) return { toolCalls: [{ id: 'j02_scancel', name: 'cancel_subagent', arguments: { target: capturedChildId || 'missing-id' } }] };
    return { text: 'Subagent done.' };
  });
  assert.equal((await sendMsg(host3, sid, 'Run subagent lifecycle')).reason, 'completed');
  const subEvs = await getEvents(host3, sid, 300);
  const spRes = findToolResults(subEvs, 'j02_spawn')[0];
  assert.ok(spRes && !spRes.is_error);
  const childId = capturedChildId || extractChildId(extractToolResultText(spRes));
  assert.ok(childId && capturedChildId === childId);
  assert.ok(extractToolResultText(findToolResults(subEvs, 'j02_slist')[0]).includes(childId));
  assert.ok(extractToolResultText(findToolResults(subEvs, 'j02_scancel')[0]).includes(childId));
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/harness/src/runtime/subagent_coordinator.rs')), /impl\s+Drop\s+for|DropGuard|CancelOnDrop|cancel_on_drop/);

  const mcpScript = path.join(dirs.rootDir, 'mcp_j02.mjs');
  await fsp.writeFile(mcpScript, `import { spawn } from 'node:child_process';\nimport fs from 'node:fs';\nimport readline from 'node:readline';\nconst s = spawn('sleep', ['120'], { stdio: 'ignore' });\nfs.appendFileSync(${JSON.stringify(pidFile)}, String(s.pid) + '\\n');\nreadline.createInterface({ input: process.stdin }).on('line', (l) => {\n  let m; try { m = JSON.parse(l); } catch { return; }\n  if (m.method === 'initialize') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: '2025-03-26', capabilities: { tools: {} }, serverInfo: { name: 'j02', version: '1.0.0' } } }) + '\\n');\n  else if (m.method === 'tools/list') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: { tools: [] } }) + '\\n');\n});\n`);
  await host3.json('POST', '/api/v1/p/agistack.mcp/servers', { json: { name: 'j02-mcp', transport: 'stdio', command: process.execPath, args: [mcpScript] } });
  await waitUntil(() => readPids().length >= 1, { timeoutMs: 5_000, label: 'j02 mcp pid' });
  const mcpPid = readPids()[0];
  trackedPids.add(mcpPid);
  await host3.json('DELETE', '/api/v1/p/agistack.mcp/servers/j02-mcp');
  await waitUntil(() => { try { process.kill(mcpPid, 0); return false; } catch (e) { return e.code === 'ESRCH'; } }, { timeoutMs: 5_000, label: 'j02 mcp killpg' });

  mockLlm.clearQueue();
  mockLlm.setDefaultTurn(null);
  await host3.json('POST', `${WF}/workflows`, {
    json: { id: 'wf-j02', name: 'J02 WF', description: 'WF', steps: [{ id: 's1', kind: 'agent_prompt', prompt: 'Go' }, { id: 's2', kind: 'approval_gate', prompt: 'Gate' }] },
  });
  mockLlm.enqueueTurn({ text: 'WF step 1.' });
  const wfRun = await host3.json('POST', `${WF}/workflows/wf-j02/run`, { json: {} });
  const wfRunsRaw = await host3.json('GET', `${WF}/runs`);
  assert.ok((Array.isArray(wfRunsRaw) ? wfRunsRaw : wfRunsRaw?.runs || []).some((r) => r.run_id === wfRun.run_id));
  assert.equal((await host3.request('POST', `${WF}/runs/${wfRun.run_id}/cancel`, { json: {} })).status, 200);

  const rr = await host3.json('POST', `${ORCH}/schedules`, {
    json: { title: 'J02 RRule', prompt: 'Ping', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [1], time: '09:00', time_zone: 'UTC' } },
  });
  assert.ok((await host3.json('GET', `${ORCH}/schedules`)).some((s) => s.id === rr.id));

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'j02_ptc', name: 'run_code', arguments: { source: 'while (true) {}', allowed_tools: [] } }] });
  mockLlm.enqueueTurn({ text: 'PTC loop aborted.' });
  const ptcStart = Date.now();
  const [ptcTurn, sessList] = await Promise.all([sendMsg(host3, sid, 'Run infinite PTC'), host3.json('GET', `${AGENT}/sessions`)]);
  assert.ok(Array.isArray(sessList) && ptcTurn.reason === 'completed' && Date.now() - ptcStart < 20_000);
  const allEvs = await getEvents(host3, sid, 400);
  for (let i = 1; i < allEvs.length; i += 1) assert.ok(allEvs[i].seq > allEvs[i - 1].seq);
  const ptcRes = findToolResults(allEvs, 'j02_ptc')[0];
  assert.ok(ptcRes && ptcRes.is_error === true);
  assert.equal(/requires non-empty 'source'|additionalProperties/i.test(extractToolResultText(ptcRes)), false);
  assert.match(extractToolResultText(ptcRes), /PTC_FUEL_EXHAUSTED|PTC_TIMEOUT|fuel|timeout|interrupt|epoch|limit|budget/i);

  await host3.json('PUT', `${AGENT}/sessions/${sid}/title`, { json: { title: 'J02 Renamed' } });
  const { ticket } = await host3.issueWsTicket();
  const openWs = await connectTicketWs(`${host3.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}&session_id=${encodeURIComponent(sid)}`);
  const openSse = await openSseStream(`${host3.url}/api/v1/events/stream?topics=host.*`, { headers: host3.authHeaders() });
  cleanup.add(() => openWs.close());
  cleanup.add(() => openSse.close());
  assert.equal(openSse.status, 200);

  openWs.sendJson({ type: 'subscribe', session_id: sid });
  await openWs.waitForJson((f) => f.wire === 'projection' && f.session_id === sid);
  mockLlm.enqueueTurn({ text: 'Live open-WS turn ok.' });
  openWs.sendJson({ type: 'send_message', session_id: sid, message: 'Stream before SIGTERM' });
  await openWs.waitForJson((f) => f.wire === 'session_event' && f.session_id === sid && f.event?.payload?.type === 'turn_end');
  assertCanonicalFrames(openWs.jsonFrames);

  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/backend/src/plugin/wire.rs')), /SessionMetaCache/);
  assert.match(readRustNonTestDir(path.join(REPO_ROOT, 'apps/host/src')).combined, /evict_idle_slots/);
  const coreSrc = readRustNonTestDir(path.join(REPO_ROOT, 'crates/core/src')).combined;
  assert.match(coreSrc, /\bevents_since\b/);
  assert.match(coreSrc, /\bevent_count\b/);
  assert.match(readRustNonTestDir(path.join(REPO_ROOT, 'crates/storage-pg/src')).combined, /\blease_pool\b/);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/storage-pg/src/checkpoint_store.rs')), /\blease_epoch\b/);

  // Live SIGTERM drain while BOTH WS and SSE remain open (F2.3e)
  const drainWait = waitForProcessExit(host3.child, 10_000, 'j02 open-stream SIGTERM drain');
  host3.child.kill('SIGTERM');
  const drained = await drainWait;
  assert.equal(drained.code, 0, `F2.3e: SIGTERM drain under open WS+SSE must exit code 0, got: ${JSON.stringify(drained)}`);
});
