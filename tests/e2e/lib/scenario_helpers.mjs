import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { assertBinaryExists, createEphemeralDirs, DEFAULT_TIMEOUT_MS, createCleanupStack, waitUntil } from './env.mjs';
import { startHost } from './host_process.mjs';
import { startMockLlm } from './mock_llm.mjs';

export function registerCleanup(t) {
  const stack = createCleanupStack();
  t.after(async () => {
    await stack.runAll();
  });
  return stack;
}

export async function startDesktopWithMockLlm(t, opts = {}) {
  const cleanup = registerCleanup(t);
  const mockLlm = await startMockLlm(opts.mockLlmOpts || {});
  cleanup.add(() => mockLlm.close());

  const host = await startHost({
    profile: 'desktop',
    ...opts.hostOpts,
  });
  cleanup.add(() => host.stop());

  const cfg = await host.configureMockLlm(mockLlm, {
    provider_id: opts.providerId || 'openai_compatible',
    model: opts.model || (opts.providerId === 'anthropic' ? 'claude-sonnet-4-6' : 'mock-gpt-4'),
    api_key: opts.apiKey || 'sk-mock-e2e',
    activate: true,
  });
  assert.equal(cfg.ok, true, `Expected mock LLM configure ok, got: ${JSON.stringify(cfg)}`);
  return { host, mockLlm, cleanup };
}

export async function startCloudWithSuperadmin(t, opts = {}) {
  const cleanup = registerCleanup(t);
  const adminEmail = opts.adminEmail || 'superadmin@agistack.test';
  const adminPassword = opts.adminPassword || 'SuperAdminPass#2026';

  const host = await startHost({
    profile: 'cloud',
    bootstrapAdminEmail: adminEmail,
    bootstrapAdminPassword: adminPassword,
    ...opts.hostOpts,
  });
  cleanup.add(() => host.stop());

  const loginRes = await host.login({ email: adminEmail, password: adminPassword });
  assert.equal(
    loginRes.status,
    200,
    `Superadmin login failed (${loginRes.status}): ${loginRes.text}`,
  );
  assert.ok(loginRes.json?.token, 'Expected token from superadmin login');

  return {
    host,
    cleanup,
    adminEmail,
    adminPassword,
    adminLogin: loginRes.json,
    adminAuth: { bearer: loginRes.json.token },
  };
}

export async function provisionTenantActors(host, superadminAuth, { tenantId, tenantName }) {
  await host.createTenant({ id: tenantId, name: tenantName }, superadminAuth);
  const roles = ['owner', 'admin', 'member', 'viewer'];
  const actors = {};

  for (const role of roles) {
    const email = `${role}@${tenantId}.test`;
    const password = `Pass_${tenantId}_${role}_2026!`;
    const created = await host.createUser(
      {
        email,
        display_name: `${tenantName} ${role}`,
        password,
        tenant_id: tenantId,
        role,
      },
      superadminAuth,
    );
    const loginRes = await host.login({ email, password, tenant_id: tenantId });
    assert.equal(
      loginRes.status,
      200,
      `Login failed for ${email} (${loginRes.status}): ${loginRes.text}`,
    );
    actors[role] = {
      email,
      password,
      user: created.user,
      membership: created.membership,
      token: loginRes.json.token,
      auth: { bearer: loginRes.json.token },
    };
  }

  return actors;
}

// Test fixtures use private ephemeral profiles. Raw development fixtures require
// explicit consent on Desktop. Never switch Cloud into a development profile.
export async function installLocalPluginAndWait(host, specPath, {
  auth, allowIncompatible = false, acceptRisk = host.profile === 'desktop', timeoutMs, notificationApproval,
} = {}) {
  const task = await host.json('POST', '/api/v1/plugins/install', {
    auth,
    json: {
      spec: specPath,
      ...(notificationApproval && {allow_notifications:true, expected_sha256:notificationApproval}),
      allow_incompatible: allowIncompatible,
      accept_risk: acceptRisk,
      risk_reason: acceptRisk ? 'Local E2E fixture in a disposable profile' : null,
    },
  });
  assert.ok(task?.id, `Expected task id from install, got: ${JSON.stringify(task)}`);
  return host.pollPluginTask(task.id, { auth, timeoutMs });
}

// Package even the legacy JS fixtures through the actual developer CLI. Only
// the public key goes into the temporary host profile. Never replace a keyring.
export async function installSignedPluginAndWait(host, fixture, { auth } = {}) {
  const dirs = await createEphemeralDirs('agistack-signer-');
  try {
    const cwd = dirs.rootDir;
    const stage = path.join(cwd, 'payload');
    await fsp.cp(fixture, stage, { recursive: true });
    const file = path.join(stage, 'agistack-plugin.json');
    const manifest = JSON.parse(await fsp.readFile(file, 'utf8'));
    if (manifest.runtime.entry === 'index.js') {
      manifest.schema_version = '2.1';
      manifest.runtime.entry = 'backend/entry.mjs';
      await fsp.mkdir(path.join(stage, 'backend'));
      await fsp.rename(path.join(stage, 'index.js'), path.join(stage, manifest.runtime.entry));
      await fsp.writeFile(file, JSON.stringify(manifest));
    }
    const binary = assertBinaryExists('host');
    const cli = (...args) => execFileSync(binary, ['plugin', ...args], { cwd, stdio: 'pipe' });
    const pkg = path.join(cwd, 'dist', `${manifest.id}-${manifest.version}.agipkg`);
    cli('pack', stage, '--prebuilt');
    cli('keygen', '--out', 'publisher.key');
    cli('sign', pkg, '--key', 'publisher.key');
    const key = (await fsp.readFile(path.join(cwd, 'publisher.pub'), 'utf8')).trim();
    const trust = path.join(host.dataDir, 'profiles', host.profile, 'trusted_publishers.json');
    await fsp.writeFile(trust, JSON.stringify([key]), { flag: 'wx' });
    cli('verify', pkg, '--trusted-keys', trust);
    return await installLocalPluginAndWait(host, pkg, { auth, acceptRisk: false });
  } finally {
    await dirs.cleanup();
  }
}

// Tenant owners cannot publish arbitrary platform events. Exercise real guest
// grants and request-bound tenant propagation through a signed test plugin.
export async function installTenantPublisher(host, adminAuth, topics) {
  const id = 'e2e.tenant-events';
  const dirs = await createEphemeralDirs('agistack-tenant-events-');
  try {
    const root = dirs.workspaceDir;
    await fsp.mkdir(path.join(root, 'backend'));
    await fsp.writeFile(path.join(root, 'agistack-plugin.json'), JSON.stringify({
      schema_version: '2.1', id, name: 'Tenant event fixture', version: '1.0.0',
      runtime: { kind: 'wasm_js', entry: 'backend/entry.mjs' },
      permissions: {
        required: ['route:register:/emit', ...topics.map(topic => `event:publish:${topic}`)],
        declares: [{ id: `${id}:emit`, description: 'Emit a fixture event', default_roles: ['owner'] }],
      },
      events: { publishes: topics.map(topic => ({ topic, description: 'Fixture event' })) },
      routes: [{ method: 'POST', path: '/emit', auth: 'required', permission: `${id}:emit` }],
    }));
    await fsp.writeFile(path.join(root, 'backend/entry.mjs'), `
      async function handleRoute(request) {
        const result = await host.events.publish(request.body.topic, request.body.payload);
        return { status: 200, body: result };
      }
    `);
    const task = await installSignedPluginAndWait(host, root, { auth: adminAuth });
    assert.equal(task.status, 'done', task.error);
  } finally {
    await dirs.cleanup();
  }
  return (auth, topic, payload) =>
    host.json('POST', `/api/v1/p/${id}/emit`, { auth, json: { topic, payload } });
}

export async function selectLocalEcho(host, auth) {
  // Never send fixture prompts to a configured external model.
  const result = await host.json('POST', '/api/v1/p/agistack.llm-router/configure', {
    auth, json: { provider_id: 'local', model: 'echo', activate: true },
  });
  assert.equal(result.provider_id, 'local');
}

export async function readProfilePatchYaml(dataDir, profile = 'desktop') {
  const patchPath = path.join(dataDir, 'profiles', profile, 'profile.patch.yaml');
  if (!fs.existsSync(patchPath)) {
    return null;
  }
  return fsp.readFile(patchPath, 'utf8');
}

export function assertPluginAssetSecurityHeaders(res) {
  const csp = res.headers.get('content-security-policy') || '';
  const nosniff = res.headers.get('x-content-type-options') || '';
  const cacheControl = res.headers.get('cache-control') || '';
  assert.match(csp, /sandbox/i, `Expected sandbox CSP on plugin asset, got: '${csp}'`);
  assert.equal(
    nosniff.toLowerCase(),
    'nosniff',
    `Expected X-Content-Type-Options: nosniff, got: '${nosniff}'`,
  );
  assert.match(
    cacheControl,
    /no-store/i,
    `Expected Cache-Control: no-store, got: '${cacheControl}'`,
  );
}

export function assertAttachmentSecurityHeaders(res, { expectDisposition }) {
  const csp = res.headers.get('content-security-policy') || '';
  const nosniff = res.headers.get('x-content-type-options') || '';
  const disposition = res.headers.get('content-disposition') || '';
  assert.match(csp, /sandbox/i, `Expected sandbox CSP on attachment, got: '${csp}'`);
  assert.equal(
    nosniff.toLowerCase(),
    'nosniff',
    `Expected X-Content-Type-Options: nosniff, got: '${nosniff}'`,
  );
  if (expectDisposition === 'attachment') {
    assert.match(
      disposition,
      /^attachment;/i,
      `Expected Content-Disposition: attachment, got: '${disposition}'`,
    );
  } else if (expectDisposition === 'inline') {
    assert.match(
      disposition,
      /^inline;/i,
      `Expected Content-Disposition: inline, got: '${disposition}'`,
    );
  }
}

export function findEventsByType(events, eventType) {
  return (events || []).filter(
    (ev) => ev?.event_type === eventType || ev?.payload?.type === eventType,
  );
}

export function getEventData(ev) {
  return ev?.payload?.data ?? ev?.payload ?? {};
}

export function findToolResults(events, callId = null) {
  return findEventsByType(events, 'tool_result')
    .map((ev) => ({ seq: ev.seq, ...getEventData(ev) }))
    .filter((r) => (callId ? r.call_id === callId : true));
}

export function extractToolResultText(toolResult) {
  const blocks = Array.isArray(toolResult?.content) ? toolResult.content : [];
  const textParts = blocks
    .filter((b) => typeof b?.text === 'string')
    .map((b) => b.text);
  const errParts = [];
  if (toolResult?.error) {
    if (typeof toolResult.error === 'string') errParts.push(toolResult.error);
    else {
      if (toolResult.error.code) errParts.push(String(toolResult.error.code));
      if (toolResult.error.reason) errParts.push(String(toolResult.error.reason));
      if (toolResult.error.message) errParts.push(String(toolResult.error.message));
    }
  }
  return [...textParts, ...errParts].join('\n');
}

export function waitForPendingApproval(host, sessionId, { auth, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  return waitUntil(
    async () => {
      const list = await host.json(
        'GET',
        `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/approvals`,
        { auth },
      );
      if (Array.isArray(list) && list.length > 0) {
        return list;
      }
      return null;
    },
    { timeoutMs, intervalMs: 50, label: `pending approval for session ${sessionId}` },
  );
}

export function createSteerBarrier(safetyTimeoutMs = 5000) {
  let resolveFirstChunk;
  let resolveGate;
  let gateTimer = null;
  let gateSettled = false;

  const firstChunkSent = new Promise((resolve) => {
    resolveFirstChunk = resolve;
  });

  const release = () => {
    if (gateSettled) return;
    gateSettled = true;
    if (gateTimer) {
      clearTimeout(gateTimer);
      gateTimer = null;
    }
    resolveGate();
  };

  const gatePromise = new Promise((resolve) => {
    resolveGate = resolve;
  });

  const onChunkSent = (idx) => {
    if (idx === 0) {
      resolveFirstChunk();
      gateTimer = setTimeout(release, safetyTimeoutMs);
      gateTimer.unref?.();
      return gatePromise;
    }
    return undefined;
  };

  return { firstChunkSent, onChunkSent, release };
}

export function assertPermRevokeResponse(permRes) {
  const okOrFailClosed =
    permRes.status === 200 ||
    (permRes.status === 400 && /re-activate|permission|denied/i.test(permRes.text));
  assert.equal(
    okOrFailClosed,
    true,
    `Expected 200 or fail-closed 400 from PUT /permissions, got ${permRes.status}: ${permRes.text}`,
  );
}

export function assertCloudStdioBlocked(res) {
  const blocked =
    res.status === 403 ||
    (res.status === 400 &&
      /stdio.*(disabled|forbidden|not allowed|blocked)|cloud/i.test(res.text));
  assert.equal(
    blocked,
    true,
    `Cloud must explicitly reject stdio MCP (403 or 400 policy error), got ${res.status}: ${res.text}`,
  );
}

export function assertCredentialScrubbingEcho(
  resp,
  { expectedNonce, forbiddenSecrets = [], expectedRole = null, expectedTenantId = null },
) {
  assert.equal(resp.ok, true, `Expected ok: true from plugin /echo, got: ${JSON.stringify(resp)}`);
  assert.equal(resp.method, 'POST');
  assert.equal(resp.echo?.nonce, expectedNonce, 'Positive control body nonce did not reach handleRoute');
  assert.ok(resp.principal && typeof resp.principal === 'object', 'Expected principal context in handleRoute');
  if (expectedRole) {
    assert.equal(resp.principal.role, expectedRole);
  }
  if (expectedTenantId) {
    assert.equal(resp.principal.tenant_id, expectedTenantId);
  }
  assert.equal(typeof resp.req_serialized, 'string');
  assert.equal(
    resp.req_serialized.includes(expectedNonce),
    true,
    'req_serialized did not reflect incoming request body',
  );

  for (const secret of forbiddenSecrets) {
    if (!secret) continue;
    assert.equal(
      resp.req_serialized.includes(secret),
      false,
      'Credential secret value leaked into external plugin handleRoute request payload',
    );
  }

  const keys = Array.isArray(resp.header_keys) ? resp.header_keys : [];
  for (const forbidden of ['authorization', 'x-agistack-ipc-secret', 'x-api-key', 'cookie']) {
    assert.equal(
      keys.includes(forbidden),
      false,
      `Forbidden header '${forbidden}' leaked into header_keys: ${JSON.stringify(keys)}`,
    );
  }
  assert.equal(
    /"(authorization|x-agistack-ipc-secret|x-api-key|cookie)"\s*:/i.test(resp.req_serialized),
    false,
    `Forbidden credential header key leaked in req_serialized: ${resp.req_serialized}`,
  );

  if (resp.has_headers === true) {
    assert.equal(
      keys.includes('x-safe-header'),
      true,
      `Expected non-secret X-Safe-Header positive control when req.headers is exposed; got: ${JSON.stringify(keys)}`,
    );
  }
}

export async function collectAllPagedEvents(
  host,
  sessionId,
  { limit = 4, auth, maxPages = 30 } = {},
) {
  const walked = [];
  let beforeSeq = null;
  for (let p = 0; p < maxPages; p += 1) {
    const page = await host.request(
      'GET',
      `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
      { auth, query: beforeSeq ? { before_seq: beforeSeq, limit } : { limit } },
    );
    assert.equal(page.status, 200);
    if (page.json.length > 0) {
      walked.unshift(...page.json);
      beforeSeq = page.json[0].seq;
    }
    if (page.headers.get('x-has-more') === 'false') break;
  }
  return walked;
}

export async function verifyHitlOutcome(
  host,
  sessionId,
  callId,
  { auth, expectError, expectOutputMatch = null } = {},
) {
  const remaining = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/approvals`,
    { auth },
  );
  assert.deepEqual(remaining, [], `Expected empty pending approvals after resolution for ${callId}`);
  const evs = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
    { auth },
  );
  const tr = findToolResults(evs, callId)[0];
  assert.ok(tr, `Expected tool_result for ${callId}`);
  assert.equal(tr.is_error, expectError, `Unexpected is_error for ${callId}: ${JSON.stringify(tr)}`);
  if (expectOutputMatch) {
    assert.match(extractToolResultText(tr), expectOutputMatch);
  }
  assert.equal(getEventData(findEventsByType(evs, 'turn_end').at(-1)).reason, 'completed');
}

export function assertElectronReleaseInvariants(desktop) {
  assert.deepEqual(desktop.missingDist, []);
  assert.ok(desktop.ipcHandlerCount >= 6);
  assert.deepEqual(desktop.handlersWithoutTrustedSender, []);
  assert.equal(desktop.preloadStripped.includes('AGISTACK_IPC_SECRET'), false);
  assert.equal(desktop.preloadExposesRawIpcRenderer, false);
  assert.match(desktop.combinedStripped, /contextIsolation\s*:\s*true/);
  assert.match(desktop.combinedStripped, /nodeIntegration\s*:\s*false/);
  assert.match(desktop.combinedStripped, /sandbox\s*:\s*true/);
  assert.match(desktop.openInAppContext, /\brealpathSync\b/);
  assert.match(desktop.openInAppContext, /0o111/);
  assert.match(desktop.openInAppContext, /allowedWorkspace|workspaceRoot/i);
  assert.match(desktop.revealPathContext, /\brealpathSync\b/);
  assert.match(desktop.revealPathContext, /allowedWorkspace|workspaceRoot/i);
}
