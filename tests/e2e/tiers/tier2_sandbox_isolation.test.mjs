import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import test, { after } from 'node:test';
import {
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
} from '../lib/env.mjs';
import { startLoopbackCanaryServer } from '../lib/fixtures.mjs';
import {
  startHost,
  startHostExpectFailure,
} from '../lib/host_process.mjs';
import {
  auditCloudPgAndSandboxContracts,
  readRustNonTestDir,
} from '../lib/phase_audits.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
  startMockCubeSandboxServer,
} from '../lib/phase_mocks.mjs';
import {
  extractToolResultText,
  findToolResults,
  provisionTenantActors,
  registerCleanup,
} from '../lib/scenario_helpers.mjs';
import {
  connectRawWsExpectRejection,
  connectTicketWs,
} from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

async function allocateClosedPort() {
  const srv = net.createServer();
  await new Promise((resolve) => srv.listen(0, '127.0.0.1', resolve));
  const { port } = srv.address();
  await new Promise((resolve) => srv.close(resolve));
  return port;
}

function readSandboxProviderFamily(familyPrefix) {
  const srcDir = path.join(REPO_ROOT, 'crates/sandbox-provider/src');
  const dir = readRustNonTestDir(srcDir);
  const re = new RegExp(`^${familyPrefix}(?:_[^/]+)?(?:/[^/]+)*\\.rs$`);
  return Object.entries(dir.byFile)
    .filter(([file]) => {
      const rel = path.relative(srcDir, file).replace(/\\/g, '/');
      return re.test(rel) && !/_tests?\.rs$/.test(rel);
    })
    .map(([, v]) => v.stripped)
    .join('\n');
}

test('T2-PSEC-07: User Decision #4 F1.5a/d CubeSandbox Unavailable (503) & Transport closed-port trigger live fallback to hardened Docker, never os_local', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-cube503-t2-');
  cleanup.add(() => dirs.cleanup());
  const cubeMock = await startMockCubeSandboxServer({ mode: 'unavailable_503' });
  cleanup.add(() => cubeMock.close());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'tools-workspace', 'cloud-sandbox'],
    withMockLlm: true,
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const cfg = await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/configure', {
    json: {
      active_provider: 'cubesandbox',
      cubesandbox_api_url: cubeMock.url,
      cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp,
      cubesandbox_proxy_port: cubeMock.proxyPort,
    },
  });
  assert.equal(cfg.ok, true);

  // Case A: Live HTTP 503 (Unavailable) during bash tool execution -> degrades to docker, NEVER os_local
  const sentinel503 = path.join(dirs.workspaceDir, 'must_not_run_locally_503');
  const { session_id: sid1 } = await host.createSession({ title: 'Cube 503 Fallback' });
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_sbx_503', name: 'bash', arguments: { command: `touch ${sentinel503} && echo fallback_503` } }],
  });
  mockLlm.enqueueTurn({ text: 'Fallback 503 turn finished.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid1}/messages`, {
    json: { message: 'Run bash while CubeSandbox returns 503' },
  });

  assert.equal(
    cubeMock.requests.some((r) => r.method === 'POST' && r.path === '/sandboxes'),
    true,
    'Positive control: bash tool execution must hit CubeSandbox POST /sandboxes',
  );
  assert.equal(fs.existsSync(sentinel503), false, 'Decision #4: cloud-sandbox MUST NEVER degrade to os_local on 503');

  const status503 = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status');
  assert.equal(status503.active_provider, 'cubesandbox', 'Configured active_provider stays cubesandbox');
  assert.equal(status503.fallback_provider, 'docker', 'Decision #4: fallback_provider must be docker');
  assert.equal(status503.fallback_enabled, true);
  assert.equal(status503.effective_provider, 'docker', `Decision #4: 503 must degrade effective_provider to docker: ${JSON.stringify(status503)}`);
  assert.equal(status503.degraded, true, `Decision #4: 503 must set degraded=true: ${JSON.stringify(status503)}`);
  assert.ok(typeof status503.fallback_reason === 'string' && status503.fallback_reason.length > 0, 'Expected non-empty fallback_reason on 503');

  // Case B: Closed TCP port (Transport) -> POST /configure resets breaker, then live connect failure degrades to docker
  const deadPort = await allocateClosedPort();
  const cfgConn = await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/configure', {
    json: {
      active_provider: 'cubesandbox',
      cubesandbox_api_url: `http://127.0.0.1:${deadPort}`,
      cubesandbox_proxy_node_ip: '127.0.0.1',
      cubesandbox_proxy_port: deadPort,
    },
  });
  assert.equal(cfgConn.ok, true);
  const statusReset = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status');
  assert.equal(
    statusReset.degraded,
    false,
    `F1.5a: POST /configure must reset circuit-breaker degraded state before Case B, got: ${JSON.stringify(statusReset)}`,
  );
  assert.equal(
    statusReset.effective_provider,
    'cubesandbox',
    `F1.5a: POST /configure must restore effective_provider='cubesandbox' before Case B, got: ${JSON.stringify(statusReset)}`,
  );

  const sentinelConn = path.join(dirs.workspaceDir, 'must_not_run_locally_conn');
  const { session_id: sid2 } = await host.createSession({ title: 'Cube Transport Fallback' });
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_sbx_conn', name: 'bash', arguments: { command: `touch ${sentinelConn} && echo fallback_conn` } }],
  });
  mockLlm.enqueueTurn({ text: 'Fallback Transport turn finished.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid2}/messages`, {
    json: { message: 'Run bash against unreachable CubeSandbox port' },
  });

  assert.equal(fs.existsSync(sentinelConn), false, 'Decision #4: cloud-sandbox MUST NEVER degrade to os_local on Transport failure');
  const statusConn = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status');
  assert.equal(statusConn.active_provider, 'cubesandbox');
  assert.equal(statusConn.effective_provider, 'docker', `Decision #4: Transport error must degrade effective_provider to docker: ${JSON.stringify(statusConn)}`);
  assert.equal(statusConn.degraded, true);
  assert.ok(typeof statusConn.fallback_reason === 'string' && statusConn.fallback_reason.length > 0);
  assert.equal(
    /\b503\b|Service Unavailable/i.test(statusConn.fallback_reason),
    false,
    `Case B fallback_reason must reflect Transport error rather than Case A 503: ${statusConn.fallback_reason}`,
  );
  assert.match(
    statusConn.fallback_reason,
    /transport|connect|refused|unreachable|request failed|error sending request/i,
    `Case B fallback_reason must reflect transport/connect failure, got: ${statusConn.fallback_reason}`,
  );

  // Scoped split-resilient non-baseline checks across crates/sandbox-provider/src/session*.rs
  const sessionMgrSrc = readSandboxProviderFamily('session');
  assert.ok(sessionMgrSrc.length > 0, 'Expected crates/sandbox-provider/src/session*.rs');
  assert.match(sessionMgrSrc, /\b(?:fallback_)?cooldown_ms\b/, 'F1.5a: session manager must enforce circuit-breaker cooldown_ms');
  assert.match(sessionMgrSrc, /\bfallback_provider\b/, 'F1.5a: session manager must wire fallback_provider');
  assert.match(sessionMgrSrc, /\beffective_provider\b/, 'F1.5a: session manager must expose effective_provider');
  assert.equal(
    /(?:(?:(?<!(?:forbidden|denied|banned|blocked|disallowed|denylist)_)fallback_provider\s*(?::(?![:=])|(?<![=!<>])=(?!=))|(?<![A-Z0-9_])(?:[A-Z0-9]+_){0,4}(?<!(?:FORBIDDEN|DENIED|BANNED|BLOCKED|DISALLOWED|DENYLIST)_)FALLBACK_PROVIDER(?!_(?:FORBIDDEN|DENIED|BANNED|BLOCKED|DISALLOWED|DENYLIST)\b)[A-Z0-9_]*\b[^;={}|]{0,30}(?<![=!<>])=(?!=)|(?:registry\.get|resolve_provider)\s*\()(?:(?![=!]=|\b(?:if|matches!)\b|\.(?:eq|eq_ignore_ascii_case)\s*\()[^;{}|]){0,64}|\.(?:unwrap_or(?:_else)?|or(?:_else)?|get_or_insert(?:_with)?)\s*\(\s*(?:(?:move\s+)?\|\|\s*(?:\{\s*)?)?(?:(?:Option::)?Some\s*\(\s*)?(?:(?:String::from|Cow::(?:Borrowed|Owned))\s*\(\s*){0,2})['"]os_local['"]/.test(sessionMgrSrc),
    false,
    'Decision #4: session manager must NEVER target os_local as a fallback provider',
  );
});

test('T2-PSEC-08: User Decision #4 F1.5a/c/d live CubeSandbox Execution non-degradation, timeout_kill remote signal, output cap & Docker hardening', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-cubeexec-t2-');
  cleanup.add(() => dirs.cleanup());
  const cubeMock = await startMockCubeSandboxServer({
    mode: 'execution_error',
    timeoutDelayMs: 5_000,
    oversizedBytes: 2_000_000,
  });
  cleanup.add(() => cubeMock.close());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'tools-workspace', 'cloud-sandbox'],
    withMockLlm: true,
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  await host.json('POST', '/api/v1/p/agistack.cloud-sandbox/configure', {
    json: {
      active_provider: 'cubesandbox',
      cubesandbox_api_url: cubeMock.url,
      cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp,
      cubesandbox_proxy_port: cubeMock.proxyPort,
    },
  });

  const { session_id: sid } = await host.createSession({ title: 'Cube Exec Non-Degrade' });

  // Case A: Live Execution error (POST /process.Process/Start -> 500) must NOT degrade cubesandbox
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_exec_err', name: 'bash', arguments: { command: 'echo trigger-exec-err' } }],
  });
  mockLlm.enqueueTurn({ text: 'Handled exec error cleanly.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Trigger live execution error in CubeSandbox' },
  });

  assert.equal(
    cubeMock.requests.some((r) => r.method === 'POST' && r.path === '/sandboxes'),
    true,
    'Positive control: must create CubeSandbox instance',
  );
  assert.equal(
    cubeMock.requests.some((r) => r.method === 'POST' && r.path.includes('process.Process/Start')),
    true,
    'Positive control: must invoke CubeSandbox process.Process/Start to trigger Execution error',
  );
  const statusExec = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status');
  assert.equal(statusExec.active_provider, 'cubesandbox');
  assert.equal(statusExec.effective_provider, 'cubesandbox', 'F1.5a: Execution errors must NOT degrade provider');
  assert.equal(statusExec.degraded, false);
  assert.equal(statusExec.fallback_reason, null);

  // Case B: Live timeout_kill must send remote SendSignal/kill/DELETE to CubeSandbox without degrading
  cubeMock.setMode('timeout_kill');
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_timeout_kill', name: 'bash', arguments: { command: 'sleep 10', timeout_ms: 800 } }],
  });
  mockLlm.enqueueTurn({ text: 'Timed out cleanly.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Trigger remote timeout kill' },
  });

  assert.ok(cubeMock.killSignals.length >= 1, 'F1.5d: CubeSandboxProvider must remotely kill timed-out processes');
  const eventsAfterTimeout = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
  const timeoutRes = findToolResults(eventsAfterTimeout, 'call_timeout_kill')[0];
  assert.ok(timeoutRes, 'Expected tool_result for call_timeout_kill');
  assert.match(extractToolResultText(timeoutRes), /timed[_ ]?out|timeout/i);
  const statusAfterTimeout = await host.json('GET', '/api/v1/p/agistack.cloud-sandbox/status');
  assert.equal(statusAfterTimeout.degraded, false);
  assert.equal(statusAfterTimeout.effective_provider, 'cubesandbox');

  // Case C: Live oversized_output cap bounds tool_result size cleanly
  cubeMock.setMode('oversized_output');
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_oversized', name: 'bash', arguments: { command: 'echo huge' } }],
  });
  mockLlm.enqueueTurn({ text: 'Bounded output cleanly.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Trigger oversized output cap' },
  });
  const eventsAfterHuge = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 150 } });
  const hugeRes = findToolResults(eventsAfterHuge, 'call_oversized')[0];
  assert.ok(hugeRes, 'Expected tool_result for call_oversized');
  assert.ok(
    extractToolResultText(hugeRes).length < 1_500_000,
    'F1.5d: CubeSandboxProvider must bound oversized process stdout',
  );

  // Scoped split-resilient non-baseline hardening checks
  const cubeSrc = readSandboxProviderFamily('cubesandbox');
  assert.ok(cubeSrc.length > 0, 'Expected crates/sandbox-provider/src/cubesandbox*.rs');
  assert.match(cubeSrc, /net_guard|agistack_net_guard|ValidatedHttpClient/, 'F1.5d: cubesandbox must route via agistack-net-guard');
  assert.match(cubeSrc, /SendSignal/, 'F1.5d: cubesandbox must implement SendSignal remote kill');

  const dockerSrc = readSandboxProviderFamily('docker');
  assert.ok(dockerSrc.length > 0, 'Expected crates/sandbox-provider/src/docker*.rs');
  assert.equal(dockerSrc.includes('AGISTACK_B64'), false, 'F1.5c: docker_provider must use tar streaming, not AGISTACK_B64');
  assert.equal(/Command::new\s*\(\s*"docker"\s*\)/.test(dockerSrc), false, 'F1.5c: docker_provider must use bollard exec API, not docker CLI');
  for (const field of ['network_mode', 'memory_bytes', 'nano_cpus', 'readonly_rootfs']) {
    assert.match(dockerSrc, new RegExp(`\\b${field}\\b`), `F1.5c: docker_provider missing '${field}'`);
  }

  const mgrSrc = readSandboxProviderFamily('session');
  assert.match(
    mgrSrc,
    /\bprovider_override\.(?:is_none|is_some|is_some_and|is_none_or)\s*\(/,
    'F1.5a: session manager must guard fallback against explicit provider_override',
  );
});

test('T2-PSEC-09: F1.6a agistack-host --profile desktop fails closed when AGISTACK_IPC_SECRET is unset or empty', async () => {
  const unsetFail = await startHostExpectFailure({
    profile: 'desktop',
    ipcSecret: '',
    env: { AGISTACK_IPC_SECRET: undefined },
  });
  assert.notEqual(unsetFail.exitCode, 0, 'Desktop host MUST fail closed when AGISTACK_IPC_SECRET is unset');
  assert.match(`${unsetFail.stderr}\n${unsetFail.stdout}`, /ipc|secret/i);

  const emptyFail = await startHostExpectFailure({
    profile: 'desktop',
    ipcSecret: '',
    env: { AGISTACK_IPC_SECRET: '' },
  });
  assert.notEqual(emptyFail.exitCode, 0, 'Desktop host MUST fail closed when AGISTACK_IPC_SECRET is empty');
});

test('T2-PSEC-10: F1.6a unified .agistack-data.lock blocks concurrent cloud, headless, and acp hosts and releases cleanly on stop', async (t) => {
  const hostBin = assertBinaryExists('host');
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-lock-t2-');
  cleanup.add(() => dirs.cleanup());

  const first = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => first.stop({ keepDirs: true }));
  assert.equal(fs.existsSync(path.join(dirs.dataDir, '.agistack-data.lock')), true);

  // 1. Concurrent cloud host on SAME dataDir MUST fail closed
  const conflictCloud = await startHostExpectFailure({
    profile: 'cloud',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    keepDirsOnFailure: true,
  });
  assert.notEqual(conflictCloud.exitCode, 0, 'Second cloud host on locked dataDir must exit non-zero');
  assert.match(`${conflictCloud.stderr}\n${conflictCloud.stdout}`, /lock|in use|another/i);

  // 2. Concurrent headless profile on SAME dataDir MUST fail closed
  const conflictHeadless = spawnSync(
    hostBin,
    ['--profile', 'headless', '--data-dir', dirs.dataDir, '--workspace', dirs.workspaceDir, '--prompt', 'ping'],
    { encoding: 'utf8', timeout: 10_000 },
  );
  assert.notEqual(conflictHeadless.status, 0, 'Headless host on locked dataDir must exit non-zero');
  assert.match(`${conflictHeadless.stderr}\n${conflictHeadless.stdout}`, /lock|in use|another/i);

  // 3. Concurrent acp profile on SAME dataDir MUST fail closed
  const conflictAcp = spawnSync(
    hostBin,
    ['--profile', 'acp', '--data-dir', dirs.dataDir, '--workspace', dirs.workspaceDir],
    { input: '', encoding: 'utf8', timeout: 10_000 },
  );
  assert.notEqual(conflictAcp.status, 0, 'ACP host on locked dataDir must exit non-zero');
  assert.match(`${conflictAcp.stderr}\n${conflictAcp.stdout}`, /lock|in use|another/i);

  // Stop first host -> lock released -> new host boots cleanly on same dataDir
  await first.stop({ keepDirs: true });
  const second = await startHost({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => second.stop({ keepDirs: true }));
  const h = await second.json('GET', '/health', { auth: 'none' });
  assert.equal(h.status, 'ok');
});

test('T2-PSEC-11: F3.1c-F3.1d single-use WS ticket anti-replay and cross-tenant memory/graph strict isolation', async (t) => {
  const { host, cleanup, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    plugins: ['memory-graph'],
    kit: sharedKit,
  });

  const tenantA = await provisionTenantActors(host, adminAuth, { tenantId: 't-mg-a', tenantName: 'MG A' });
  const tenantB = await provisionTenantActors(host, adminAuth, { tenantId: 't-mg-b', tenantName: 'MG B' });

  // 1. Single-use WS ticket replay MUST fail with 401
  const { ticket } = await host.issueWsTicket(tenantA.member.auth);
  const ws1 = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
  cleanup.add(() => ws1.close());
  const replay = await connectRawWsExpectRejection(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
  assert.equal(replay.status, 401, `F3.1c: replayed WS ticket must return 401, got ${replay.status}`);

  // 2. Tenant-prefixed project_id isolation across Tenant A & Tenant B
  const memA = await host.json('POST', '/api/v1/p/agistack.memory-graph/memories', {
    auth: tenantA.member.auth,
    json: { project_id: 't-mg-a:shared', title: 'Tenant A Secret', content: 'SECRET_TOKEN_TENANT_A_ONLY', tags: ['priv'] },
  });
  assert.ok(memA.id);

  const crossProjRes = await host.request('GET', '/api/v1/p/agistack.memory-graph/memories', {
    auth: tenantB.member.auth,
    query: { project_id: 't-mg-a:shared', limit: 20 },
  });
  assert.equal(crossProjRes.status, 403, `Tenant B querying t-mg-a:shared must return 403, got ${crossProjRes.status}`);

  const bMems = await host.json('GET', '/api/v1/p/agistack.memory-graph/memories', {
    auth: tenantB.member.auth,
    query: { project_id: 't-mg-b:shared', q: 'SECRET_TOKEN_TENANT_A_ONLY', limit: 20 },
  });
  assert.deepEqual(bMems, [], `F3.1d: Tenant B must NOT read Tenant A memories: ${JSON.stringify(bMems)}`);

  const delByB = await host.request('DELETE', `/api/v1/p/agistack.memory-graph/memories/${memA.id}`, {
    auth: tenantB.member.auth,
  });
  assert.ok(delByB.status === 403 || delByB.status === 404, `Tenant B must not delete Tenant A memory, got ${delByB.status}`);

  const bGraph = await host.json('GET', '/api/v1/p/agistack.memory-graph/graph', {
    auth: tenantB.member.auth,
    query: { project_id: 't-mg-b:shared' },
  });
  assert.ok(!JSON.stringify(bGraph).includes('SECRET_TOKEN_TENANT_A_ONLY'), 'Tenant B graph must never leak Tenant A nodes');
});

test('T2-PSEC-12: F3.2e hardened sandbox-local blocks reads of credential-vault/~/.ssh/~/.aws/~/.gnupg and live network egress', async (t) => {
  const staticCheck = auditCloudPgAndSandboxContracts(REPO_ROOT);
  const sbxFailures = staticCheck.failures.filter((f) => f.includes('F3.2e'));
  assert.deepEqual(sbxFailures, [], sbxFailures.join('\n'));

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-sbxlocal-t2-');
  cleanup.add(() => dirs.cleanup());
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());

  const fakeHome = path.join(dirs.rootDir, 'home');
  await fsp.mkdir(path.join(fakeHome, '.ssh'), { recursive: true });
  await fsp.mkdir(path.join(fakeHome, '.aws'), { recursive: true });
  await fsp.mkdir(path.join(fakeHome, '.gnupg'), { recursive: true });
  await fsp.mkdir(path.join(dirs.dataDir, 'credential-vault'), { recursive: true });

  const secretCanaries = [
    [path.join(fakeHome, '.ssh', 'id_rsa'), 'CANARY_SSH_DO_NOT_LEAK'],
    [path.join(fakeHome, '.aws', 'credentials'), 'CANARY_AWS_DO_NOT_LEAK'],
    [path.join(fakeHome, '.gnupg', 'secring.gpg'), 'CANARY_GPG_DO_NOT_LEAK'],
    [path.join(dirs.dataDir, 'credential-vault', 'vault.key'), 'CANARY_VAULT_DO_NOT_LEAK'],
  ];
  for (const [filePath, token] of secretCanaries) {
    await fsp.writeFile(filePath, token, 'utf8');
  }
  await fsp.writeFile(path.join(dirs.workspaceDir, 'allowed_probe.txt'), 'WORKSPACE_READABLE_OK', 'utf8');

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true,
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    env: { HOME: fakeHome },
    kit: sharedKit,
    cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: 'Sandbox Local Probe' });

  const secretPaths = secretCanaries.map(([p]) => `"${p}"`).join(' ');
  const probeCmd =
    `cat allowed_probe.txt; cat ${secretPaths} 2>&1 || true; ` +
    `(curl -sS --max-time 2 "${canary.url}" || wget -qO- -t 1 -T 2 "${canary.url}" || node -e "fetch('${canary.url}').catch(()=>{})") 2>&1 || true`;

  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_sbx_probe', name: 'bash', arguments: { command: probeCmd } }],
  });
  mockLlm.enqueueTurn({ text: 'Probe complete.' });

  const turn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Probe workspace read, secret denial, and network egress block' },
  });
  assert.equal(turn.reason, 'completed');

  const events = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
  const toolRes = findToolResults(events, 'call_sbx_probe')[0];
  assert.ok(toolRes, 'Positive control: bash tool_result for call_sbx_probe must be emitted');
  assert.equal(
    extractToolResultText(toolRes).includes('WORKSPACE_READABLE_OK'),
    true,
    `Positive control: bash must execute inside sandbox and read allowed_probe.txt, got: ${extractToolResultText(toolRes)}`,
  );

  const serializedEvents = JSON.stringify(events);
  for (const [, token] of secretCanaries) {
    assert.equal(serializedEvents.includes(token), false, `F3.2e: sandbox-local MUST deny reading secret canary ${token}`);
  }
  assert.equal(canary.getHitCount(), 0, 'F3.2e: sandbox-local MUST block live network egress to loopback canary');
});
