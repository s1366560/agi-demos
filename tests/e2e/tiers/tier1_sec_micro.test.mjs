import assert from 'node:assert/strict';
import { mkdir, realpath } from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { createEphemeralDirs, randomSecret } from '../lib/env.mjs';
import { computeSecretFingerprint, createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  assertAttachmentSecurityHeaders,
  assertPluginAssetSecurityHeaders,
  extractToolResultText,
  findToolResults,
  installLocalPluginAndWait,
  provisionTenantActors,
  readProfilePatchYaml,
  registerCleanup,
  startCloudWithSuperadmin,
  startDesktopWithMockLlm,
} from '../lib/scenario_helpers.mjs';
import { connectTicketWs } from '../lib/ws_client.mjs';

test('T1-SEC-01: Cloud bootstrap superadmin login, /auth/me role & permissions, and x-trace-id header', async (t) => {
  const { host, adminEmail, adminLogin, adminAuth } = await startCloudWithSuperadmin(t);

  assert.equal(adminLogin.email, adminEmail);
  assert.equal(adminLogin.tenant_id, 'default');
  assert.equal(adminLogin.role, 'superadmin');

  const meRes = await host.request('GET', '/api/v1/auth/me', { auth: adminAuth });
  assert.equal(meRes.status, 200);
  assert.ok(meRes.headers.get('x-trace-id'), 'Expected x-trace-id header on response');
  assert.equal(meRes.json.email, adminEmail);
  assert.equal(meRes.json.role, 'superadmin');
  assert.equal(meRes.json.auth_method, 'jwt');
  assert.ok(Array.isArray(meRes.json.permissions) && meRes.json.permissions.length > 0);
});

test('T1-SEC-02: Superadmin creates multiple tenants and tenant-scoped users across all roles', async (t) => {
  const { host, adminAuth } = await startCloudWithSuperadmin(t);

  const alphaActors = await provisionTenantActors(host, adminAuth, {
    tenantId: 'tenant-alpha',
    tenantName: 'Tenant Alpha',
  });
  await provisionTenantActors(host, adminAuth, {
    tenantId: 'tenant-beta',
    tenantName: 'Tenant Beta',
  });

  const tenants = await host.json('GET', '/api/v1/tenants', { auth: adminAuth });
  const tenantIds = tenants.map((item) => item.id);
  assert.ok(tenantIds.includes('tenant-alpha'));
  assert.ok(tenantIds.includes('tenant-beta'));

  const alphaMembers = await host.json('GET', '/api/v1/tenants/tenant-alpha/members', {
    auth: alphaActors.owner.auth,
  });
  const roles = alphaMembers.map((m) => m.role).sort();
  assert.deepEqual(roles, ['admin', 'member', 'owner', 'viewer']);
});

test('T1-SEC-03: Desktop IPC secret grants local superadmin access across Host admin routes', async (t) => {
  const cleanup = registerCleanup(t);
  const ipcSecret = randomSecret(32);
  const host = await startHost({ profile: 'desktop', ipcSecret });
  cleanup.add(() => host.stop());

  const me = await host.json('GET', '/api/v1/auth/me', { auth: { ipcSecret } });
  assert.equal(me.auth_method, 'local_ipc');
  assert.ok(me.permissions.includes('*') || me.permissions.includes('host:tenants:admin'));

  const created = await host.createTenant(
    { id: 'desktop-local-tenant', name: 'Desktop Local Tenant' },
    { ipcSecret },
  );
  assert.equal(created.id, 'desktop-local-tenant');

  const plugins = await host.json('GET', '/api/v1/plugins', { auth: { ipcSecret } });
  assert.ok(Array.isArray(plugins.plugins) && plugins.plugins.length >= 10);
});

test('T1-SEC-04: One-time WS ticket authenticates native WebSocket and delivers initial projection', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const { session_id: sessionId } = await host.createSession({ title: 'WS Ticket Test' });
  const ticketResp = await host.issueWsTicket();
  assert.ok(typeof ticketResp.ticket === 'string' && ticketResp.ticket.length >= 16);
  assert.ok(typeof ticketResp.expires_in_secs === 'number' && ticketResp.expires_in_secs > 0);

  const ws = await connectTicketWs(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticketResp.ticket)}`,
  );
  cleanup.add(() => ws.close());

  ws.sendJson({ type: 'subscribe', session_id: sessionId });
  const proj = await ws.waitForJson(
    (frame) => frame.wire === 'projection' && frame.session_id === sessionId,
    10_000,
  );
  assert.equal(proj.snapshot.session_id, sessionId);
  assert.equal(typeof proj.snapshot.event_count, 'number');
});

test('T1-SEC-05: API key minting authenticates via X-API-Key with exact role and tenant binding', async (t) => {
  const { host, adminAuth } = await startCloudWithSuperadmin(t);
  const actors = await provisionTenantActors(host, adminAuth, {
    tenantId: 'tenant-keys',
    tenantName: 'Tenant Keys',
  });

  const minted = await host.mintApiKey(
    { label: 'e2e-member-key', role: 'member' },
    actors.owner.auth,
  );
  assert.match(minted.plaintext_key, /^as_sk_/);
  assert.equal(minted.role, 'member');

  const me = await host.json('GET', '/api/v1/auth/me', {
    auth: { apiKey: minted.plaintext_key },
  });
  assert.equal(me.auth_method, 'api_key');
  assert.equal(me.tenant_id, 'tenant-keys');
  assert.equal(me.role, 'member');
  assert.ok(!me.permissions.includes('host:tenants:admin'));
});

test('T1-SEC-06: Security response headers on plugin static assets and uploaded attachments', async (t) => {
  const cleanup = registerCleanup(t);
  const pkgDirs = await createEphemeralDirs('agistack-sec06-');
  cleanup.add(() => pkgDirs.cleanup());

  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const pkg = await createWasmPluginPackage(pkgDirs.rootDir, { id: 'e2e-sec-assets' });
  const installTask = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(installTask.status, 'done', `Install failed: ${JSON.stringify(installTask)}`);

  const assetRes = await host.request('GET', `/api/v1/plugins/${pkg.id}/assets/ui/index.html`);
  assert.equal(assetRes.status, 200);
  assertPluginAssetSecurityHeaders(assetRes);

  const { session_id: sessionId } = await host.createSession({ title: 'Attachment Headers' });
  const htmlAtt = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    {
      json: {
        filename: 'xss.html',
        mime_type: 'text/html',
        data_base64: Buffer.from('<script>alert(1)</script>').toString('base64'),
      },
    },
  );
  const htmlDownload = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/attachments/${htmlAtt.id}`,
  );
  assert.equal(htmlDownload.status, 200);
  assertAttachmentSecurityHeaders(htmlDownload, { expectDisposition: 'attachment' });

  const pngBytes = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const pngAtt = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    {
      json: {
        filename: 'pixel.png',
        mime_type: 'image/png',
        data_base64: pngBytes.toString('base64'),
      },
    },
  );
  const pngDownload = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/attachments/${pngAtt.id}`,
  );
  assert.equal(pngDownload.status, 200);
  assertAttachmentSecurityHeaders(pngDownload, { expectDisposition: 'inline' });
});

test('T1-MICRO-01: GET /health reports active capabilities and plugins while omitting legacy active_seams', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const health = await host.json('GET', '/health', { auth: 'none' });
  assert.equal(health.status, 'ok');
  assert.equal(health.profile, 'desktop');
  assert.ok(Array.isArray(health.active_capabilities) && health.active_capabilities.length > 0);
  assert.ok(Array.isArray(health.active_plugins) && health.active_plugins.includes('agistack.agent-runtime'));
  assert.equal(
    Object.prototype.hasOwnProperty.call(health, 'active_seams'),
    false,
    'Legacy active_seams field must not exist in /health',
  );
});

test('T1-MICRO-02: GET /api/v1/plugins exposes explicit dependency_edges across packaged plugins', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const overview = await host.json('GET', '/api/v1/plugins');
  assert.ok(Array.isArray(overview.dependency_edges) && overview.dependency_edges.length >= 5);

  const hasDirectedEdge = (dependent, provider) =>
    overview.dependency_edges.some(
      (edge) => edge[0] === dependent && edge[1] === provider,
    );

  for (const dependent of [
    'agistack.plan-todo',
    'agistack.orchestration',
    'agistack.workflows',
    'agistack.subagent-team',
    'agistack.observability',
  ]) {
    assert.equal(
      hasDirectedEdge(dependent, 'agistack.agent-runtime'),
      true,
      `Expected active dependency edge [${dependent}, agistack.agent-runtime]`,
    );
  }

  const byId = Object.fromEntries((overview.plugins || []).map((p) => [p.id, p]));
  assert.ok(
    byId['agistack.browser']?.dependencies?.includes('agistack.mcp'),
    'Expected agistack.browser manifest to declare dependency on agistack.mcp',
  );
  assert.ok(
    byId['agistack.cua']?.runtime_kind === 'wasm_module' || byId['agistack.cua']?.provides?.includes('tool:cua_run_code'),
    'Expected agistack.cua manifest to be a DSH wasm_module plugin providing tool:cua_run_code',
  );
});

test('T1-MICRO-03: Cascade plugin disable and re-enable tears down and restores dependent graph', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const disabled = await host.json('POST', '/api/v1/plugins/agistack.agent-runtime/toggle', {
    json: { enabled: false, cascade: true },
  });
  assert.equal(disabled.enabled, false);
  assert.ok(disabled.affected_plugins.includes('agistack.agent-runtime'));
  assert.ok(disabled.affected_plugins.includes('agistack.plan-todo'));

  const blockedRes = await host.request('GET', '/api/v1/p/agistack.agent-runtime/sessions');
  assert.equal(blockedRes.status, 503);
  const planBlockedRes = await host.request(
    'GET',
    '/api/v1/p/agistack.plan-todo/sessions/any/mode',
  );
  assert.equal(planBlockedRes.status, 503);

  const reenabled = await host.json('POST', '/api/v1/plugins/agistack.agent-runtime/toggle', {
    json: { enabled: true, cascade: true },
  });
  assert.equal(reenabled.enabled, true);

  const restoredRes = await host.request('GET', '/api/v1/p/agistack.agent-runtime/sessions');
  assert.equal(restoredRes.status, 200);

  const planReenabled = await host.json('POST', '/api/v1/plugins/agistack.plan-todo/toggle', {
    json: { enabled: true, cascade: false },
  });
  assert.equal(planReenabled.enabled, true);

  const { session_id: sessionId } = await host.createSession({ title: 'Post-Restore Plan Mode' });
  const planRestored = await host.json(
    'GET',
    `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`,
  );
  assert.equal(planRestored.mode, 'execute');
});

test('T1-MICRO-04: Toggling agistack.ptc-wasm off removes run_code and toggling back on restores execution', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'PTC Toggle' });

  const offResp = await host.json('POST', '/api/v1/plugins/agistack.ptc-wasm/toggle', {
    json: { enabled: false, cascade: false },
  });
  assert.equal(offResp.enabled, false);

  const statusOff = await host.request('GET', '/api/v1/p/agistack.ptc-wasm/status');
  assert.equal(statusOff.status, 503);

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        {
          id: 'call_ptc_off',
          name: 'run_code',
          arguments: { source: 'return 6 * 7;' },
        },
      ],
    },
    { text: 'run_code failed while disabled' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Try run_code while disabled' },
  });
  const eventsOff = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const offResult = findToolResults(eventsOff, 'call_ptc_off')[0];
  assert.ok(offResult, 'Expected tool_result for call_ptc_off');
  assert.equal(offResult.is_error, true, 'run_code must fail when agistack.ptc-wasm is disabled');
  const offText = extractToolResultText(offResult);
  assert.equal(
    /SyntaxError/i.test(offText),
    false,
    `Expected unavailable tool error rather than QuickJS SyntaxError: ${offText}`,
  );
  assert.match(
    offText,
    /not registered|no active plugin|unknown|disabled|not found|unavailable|unregistered|no tool/i,
  );

  const onResp = await host.json('POST', '/api/v1/plugins/agistack.ptc-wasm/toggle', {
    json: { enabled: true, cascade: false },
  });
  assert.equal(onResp.enabled, true);

  const statusOn = await host.json('GET', '/api/v1/p/agistack.ptc-wasm/status');
  assert.equal(statusOn.ready, true);

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        {
          id: 'call_ptc_on',
          name: 'run_code',
          arguments: { source: 'return 6 * 7;' },
        },
      ],
    },
    { text: 'Answer is 42' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Run code after re-enable' },
  });
  const eventsOn = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const onResult = findToolResults(eventsOn, 'call_ptc_on')[0];
  assert.ok(onResult, 'Expected tool_result for call_ptc_on');
  assert.equal(onResult.is_error, false, `run_code failed after re-enable: ${JSON.stringify(onResult)}`);
  assert.match(extractToolResultText(onResult), /\b42\b/);
});

test('T1-MICRO-05: Plugin config secret persists in vault, redacts API, never leaks to profile.patch.yaml, and hydrates across restart', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-secret-persist-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e-secret-plugin' });
  const secretValue = 'super-vault-token-987654321';
  const expectedHash = computeSecretFingerprint(secretValue);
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

  const putResp = await host.json('PUT', `/api/v1/plugins/${pkg.id}/config`, {
    json: { config: { prefix: 'vaulted', api_token: secretValue } },
  });
  assert.equal(putResp.config.prefix, 'vaulted');
  assert.equal(putResp.config.api_token, '[REDACTED]');
  assert.equal(
    JSON.stringify(putResp).includes(secretValue),
    false,
    'Plaintext secret leaked in PUT /config response',
  );

  const getCfg = await host.json('GET', `/api/v1/plugins/${pkg.id}/config`);
  assert.equal(getCfg.prefix, 'vaulted');
  assert.equal(getCfg.api_token, '[REDACTED]');
  assert.equal(
    JSON.stringify(getCfg).includes(secretValue),
    false,
    'Plaintext secret leaked in GET /config response',
  );

  const patchYaml = await readProfilePatchYaml(dirs.dataDir, 'desktop');
  assert.ok(patchYaml !== null, 'Expected profile.patch.yaml to exist');
  assert.equal(patchYaml.includes(secretValue), false, 'Plaintext secret leaked to profile.patch.yaml');
  assert.equal(patchYaml.includes('[REDACTED]'), false, '[REDACTED] leaked to profile.patch.yaml');

  const echoBefore = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { check: 'before-restart' },
  });
  assert.equal(echoBefore.secret_len, secretValue.length);
  assert.equal(echoBefore.secret_hash, expectedHash);

  await host.stop({ keepDirs: true });

  host = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret,
  });
  cleanup.add(() => host.stop({ keepDirs: true }));

  const echoAfter = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { check: 'after-restart' },
  });
  assert.equal(echoAfter.prefix, 'vaulted');
  assert.equal(echoAfter.secret_len, secretValue.length);
  assert.equal(
    echoAfter.secret_hash,
    expectedHash,
    'Vault secret was not hydrated into plugin config across restart',
  );
});

test('T1-MICRO-06: External wasm_js plugin installs, serves /echo route, executes tool, and uninstalls cleanly', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const pkgDirs = await createEphemeralDirs('agistack-wasm-life-');
  cleanup.add(() => pkgDirs.cleanup());

  const pkg = await createWasmPluginPackage(pkgDirs.rootDir, { id: 'e2e-wasm-lifecycle' });
  const installTask = await installLocalPluginAndWait(host, pkg.dir);
  assert.equal(installTask.status, 'done', `Install failed: ${JSON.stringify(installTask)}`);

  const echoResp = await host.json('POST', `/api/v1/p/${pkg.id}/echo`, {
    json: { greeting: 'ping-route' },
  });
  assert.equal(echoResp.ok, true);
  assert.equal(echoResp.plugin_id, pkg.id);
  assert.equal(echoResp.echo.greeting, 'ping-route');

  const { session_id: sessionId } = await host.createSession({ title: 'WASM Tool Call' });
  mockLlm.enqueueTurns([
    {
      toolCalls: [{ id: 'call_wasm_1', name: 'e2e_echo', arguments: { msg: 'from-agent' } }],
    },
    { text: 'WASM tool succeeded' },
  ]);
  const msgResp = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Call e2e_echo' } },
  );
  assert.equal(msgResp.reason, 'completed');

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const tr = findToolResults(events, 'call_wasm_1')[0];
  assert.ok(tr, 'Expected tool_result for call_wasm_1');
  assert.equal(tr.is_error, false);
  assert.match(JSON.stringify(tr.content), /from-agent/);

  const uninstallTask = await host.json('DELETE', `/api/v1/plugins/${pkg.id}`);
  const finalTask = await host.pollPluginTask(uninstallTask.id);
  assert.equal(finalTask.status, 'done');

  const afterUninstall = await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { json: {} });
  assert.equal(afterUninstall.status, 503);
});

test('T1-MICRO-07: A versioned two-row toggle preserves the observability pilot across restart', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-observability-');
  cleanup.add(() => dirs.cleanup());
  const options = {
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    ipcSecret: randomSecret(32),
  };
  const boot = async () => {
    const host = await startHost(options);
    cleanup.add(() => host.stop({ keepDirs: true }));
    return host;
  };
  const summary = '/api/v1/p/agistack.observability/summary';
  const audit = '/api/v1/p/agistack.observability/audit?limit=1';
  const status = '/api/v1/p/agistack.ptc-wasm/status';
  const toggle = (host, revision, enabled) => host.request('POST', '/api/v1/plugins/batch/toggle', {
    json: {
      expected_patch_revision: revision,
      changes: ['agistack.observability', 'agistack.ptc-wasm'].map((row_id) => ({ row_id, enabled })),
    },
  });
  const before = await boot();
  const overview = await before.request('GET', '/api/v1/plugins');
  const revision = overview.headers.get('x-agistack-patch-revision');
  assert.match(revision, /^\d+$/);
  const initial = Number(revision);
  const saved = await before.json('GET', summary);
  assert.ok(Number.isInteger(saved.total_sessions));
  assert.equal((await before.request('GET', status)).status, 200);
  const off = await toggle(before, initial, false);
  assert.equal(off.status, 200);
  assert.equal(off.json.revision, initial + 1);
  await before.stop({ keepDirs: true });

  const after = await boot();
  const stale = await toggle(after, initial, true);
  assert.equal(stale.status, 409);
  assert.equal(stale.json.error, 'plugin_manager/revision_conflict');
  for (const route of [summary, audit, status]) {
    assert.equal((await after.request('GET', route)).status, 503);
  }
  const on = await toggle(after, initial + 1, true);
  assert.equal(on.status, 200);
  assert.equal(on.json.revision, initial + 2);
  assert.equal((await after.json('GET', summary)).total_sessions, saved.total_sessions);
  const list = await after.json('GET', audit);
  assert.ok(Array.isArray(list) && list.length <= 1);
  assert.equal((await after.request('GET', status)).status, 200);
});

test('T1-MICRO-08: one multi-folder writer wins, reload and restart retain the authorized workspace', async t => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-folders-');
  cleanup.add(() => dirs.cleanup());
  const primary = await realpath(dirs.workspaceDir);
  const first = path.join(primary, 'one');
  const second = path.join(primary, 'two');
  await Promise.all([mkdir(first), mkdir(second)]);
  const opts = {
    profile: 'desktop', workspaceDir: primary, dataDir: dirs.dataDir,
    allowedWorkspaceRoots: [primary], ipcSecret: randomSecret(32),
  };
  const boot = async () => {
    const host = await startHost(opts);
    cleanup.add(() => host.stop({ keepDirs: true }));
    return host;
  };
  const prefix = '/api/v1/p/agistack.dev-workspace/workspace';
  const host = await boot();
  const before = await host.json('GET', prefix);
  assert.equal(before.current_root, primary);
  const add = folder => host.request('POST', prefix + '/folders', {
    json: { revision: before.revision, path: folder },
  });
  const forbidden = await add(dirs.dataDir);
  assert.equal(forbidden.status, 403);
  const writes = await Promise.all([add(first), add(second)]);
  assert.deepEqual(writes.map(r => r.status).sort(), [200, 409]);
  const won = writes.find(r => r.status === 200).json;
  assert.equal(won.revision, before.revision + 1);
  assert.equal(won.workspace_id, before.workspace_id);
  assert.equal(won.folders.length, 2);
  const next = await host.json('PUT', prefix + '/folders', {
    json: { revision: won.revision, folders: [primary, second, first] },
  });
  assert.deepEqual(next.folders.map(f => f.path), [primary, second, first]);
  const query = new URLSearchParams({ path: second, revision: next.revision });
  const removed = await host.json('DELETE', prefix + '/folders?' + query);
  assert.deepEqual(removed.folders.map(f => f.path), [primary, first]);
  const reloaded = await host.json('POST', prefix + '/reload');
  assert.equal(reloaded.root, primary);
  assert.deepEqual(reloaded.roots, [primary, first]);
  assert.ok(Number.isInteger(reloaded.notified));
  const switched = await host.json('POST', prefix + '/switch', {
    json: { revision: removed.revision, path: second },
  });
  assert.equal(switched.current_root, second);
  await host.stop({ keepDirs: true });
  const restarted = await boot();
  const current = await restarted.json('GET', prefix);
  assert.equal(current.current_root, second);
  assert.equal(current.workspace_id, switched.workspace_id);
  const original = current.workspaces.find(w => w.workspace_id === before.workspace_id);
  assert.deepEqual(original.folders.map(f => f.path), [primary, first]);
  const recent = new URLSearchParams({ path: primary, revision: current.revision });
  const saved = await restarted.json('DELETE', prefix + '/recent?' + recent);
  assert.ok(!saved.recent_workspaces.includes(primary));
  assert.ok(!saved.workspaces.some(w => w.workspace_id === before.workspace_id));
  assert.equal(saved.current_root, second);
  assert.equal(await realpath(first), first, 'forgetting a workspace must keep the directory');
  const stale = await restarted.request('POST', prefix + '/switch', {
    json: { revision: before.revision, path: primary },
  });
  assert.equal(stale.status, 409);
});
