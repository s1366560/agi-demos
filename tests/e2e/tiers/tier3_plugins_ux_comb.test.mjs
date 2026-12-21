import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { checkCssHygiene } from '../../../scripts/lib/css-hygiene.mjs';
import { REPO_ROOT, assertBinaryExists, createEphemeralDirs, randomSecret } from '../lib/env.mjs';
import { createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  auditElectronDecision3AndLifecycle, auditFrontendResilience, auditPhase4ManifestAndRouting,
  auditUnifiedSpecDecision1, auditWorkspaceEnvironment, readRustNonTestDir, readRustNonTestFile,
} from '../lib/phase_audits.mjs';
import {
  auditAllPluginI18n, auditPhase5ChatWorkbench, auditPhase5NavigationAndShell,
  auditPhase5UiAndPlugins, evaluateLayoutColumnsContract,
} from '../lib/phase_audits_ux.mjs';
import { createLazySignedKit, ensureHostWithPlugins } from '../lib/phase_mocks.mjs';
import { extractToolResultText, findToolResults, readProfilePatchYaml, registerCleanup, waitForPendingApproval } from '../lib/scenario_helpers.mjs';
import { findMatchingDelimiter } from '../lib/source_parsers.mjs';
import { auditGeneratedDtos, measureWebBundleGzip } from '../lib/static_audit.mjs';
import { openSseStream } from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

const AGENT = '/api/v1/p/agistack.agent-runtime';
const WF = '/api/v1/p/agistack.workflows';
const ORCH = '/api/v1/p/agistack.orchestration';

async function writeWasmInterceptor(rootDir, { id, topic, priority = 10, body }) {
  const dir = path.join(rootDir, id);
  await fsp.mkdir(path.join(dir, 'backend'), { recursive: true });
  await fsp.writeFile(path.join(dir, 'agistack-plugin.json'), JSON.stringify({
    schema_version: '2.1', id, name: `Interceptor ${id}`, version: '1.0.0',
    runtime: { kind: 'wasm_js', entry: 'backend/entry.mjs', limits: { max_fuel: 10_000_000, max_wall_ms: 2000 } },
    permissions: { required: [`event:intercept:${topic}`] },
    events: { intercepts: [{ topic, priority }] },
  }));
  await fsp.writeFile(path.join(dir, 'backend/entry.mjs'), `async function interceptEvent(env, cfg) {\n  ${body}\n}\n`);
  return { id, dir };
}

async function writeCapWasmPlugin(rootDir, { id, version = '1.0.0', toolName, capability, dependencies = [], platforms, patchEntry }) {
  const pkg = await createWasmPluginPackage(rootDir, { id, version, toolName, dependencies });
  const manifest = JSON.parse(await fsp.readFile(pkg.manifestPath, 'utf8'));
  if (capability) manifest.provides.push(capability);
  if (platforms) manifest.compatibility.platforms = platforms;
  await fsp.writeFile(pkg.manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  if (patchEntry) await fsp.writeFile(pkg.entryPath, patchEntry(await fsp.readFile(pkg.entryPath, 'utf8')));
  return pkg;
}

function extractImplBlock(src, headerRe) {
  const m = headerRe.exec(src);
  if (!m) return '';
  const openBrace = src.indexOf('{', m.index + m[0].length);
  if (openBrace < 0) return '';
  const closeBrace = findMatchingDelimiter(src, openBrace, '{', '}');
  return closeBrace > openBrace ? src.slice(m.index, closeBrace + 1) : '';
}

test('T3-PCOMB-07: CapabilityRegistry routing + WasmModuleHost pooled concurrency + cached execution_view + fault-isolated vs fail-closed interceptors', async (t) => {
  const phase4 = auditPhase4ManifestAndRouting(REPO_ROOT);
  assert.equal(phase4.ok, true, `Phase 4 manifest/routing audit failed:\n${phase4.failures.join('\n')}`);

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb07-');
  cleanup.add(() => dirs.cleanup());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });

  const healthCaps = (await host.json('GET', '/health', { auth: 'none' })).active_capabilities || [];
  for (const cap of ['capability:agent-runtime', 'capability:dev-workspace', 'capability:workspace-tools']) {
    assert.ok(healthCaps.includes(cap), `Missing ${cap} in /health active_capabilities`);
  }

  const alpha = await writeCapWasmPlugin(dirs.rootDir, { id: 'e2e.comb-pool-alpha', toolName: 'comb_alpha_tool', capability: 'capability:e2e-comb-alpha' });
  const badCat = await writeWasmInterceptor(dirs.rootDir, { id: 'e2e.comb-bad-catalog', topic: 'tools.catalog', body: "throw new Error('simulated catalog failure');" });
  const badPrompt = await writeWasmInterceptor(dirs.rootDir, { id: 'e2e.comb-bad-prompt', topic: 'prompt.assemble', body: "throw new Error('simulated prompt failure');" });
  for (const fx of [alpha, badCat, badPrompt]) {
    const task = await sharedKit.installCustom(host, fx.id, fx.dir);
    assert.equal(task.status, 'done', `Install ${fx.id} failed: ${task.error}`);
  }

  const { session_id: sid } = await host.createSession({ title: 'Comb07 Pool and Interceptors' });
  mockLlm.enqueueTurn({
    toolCalls: [
      { id: 'call_cap_list', name: 'list', arguments: { path: '.', max_depth: 1 } },
      { id: 'call_wasm_alpha', name: 'comb_alpha_tool', arguments: { msg: 'concurrent-alpha' } },
    ],
  });
  mockLlm.enqueueTurn({ text: 'Pooled wasm and fault-isolated catalog/prompt succeeded.' });

  const [turnRes, ...echoes] = await Promise.all([
    host.json('POST', `${AGENT}/sessions/${sid}/messages`, { json: { message: 'Run built-in and wasm tools concurrently' } }),
    ...Array.from({ length: 8 }, (_, idx) => host.json('POST', `/api/v1/p/${alpha.id}/echo`, { json: { seq: idx, tag: `storm-${idx}` } })),
  ]);
  for (let idx = 0; idx < 8; idx += 1) {
    assert.equal(echoes[idx].ok, true);
    assert.equal(echoes[idx].echo?.seq, idx);
    assert.equal(echoes[idx].echo?.tag, `storm-${idx}`);
  }
  assert.equal(turnRes.reason, 'completed');
  const events1 = await host.json('GET', `${AGENT}/sessions/${sid}/events`, { query: { limit: 150 } });
  const listRes = findToolResults(events1, 'call_cap_list')[0];
  const alphaRes = findToolResults(events1, 'call_wasm_alpha')[0];
  assert.ok(listRes && listRes.is_error === false, `Expected fault-isolated list success: ${JSON.stringify(listRes)}`);
  assert.ok(alphaRes && alphaRes.is_error === false && extractToolResultText(alphaRes).includes('concurrent-alpha'));

  // Install throwing tools.pipeline interceptor -> must fail closed while alpha /echo stays healthy
  const badPipe = await writeWasmInterceptor(dirs.rootDir, { id: 'e2e.comb-bad-pipeline', topic: 'tools.pipeline', body: "throw new Error('simulated pipeline failure');" });
  assert.equal((await sharedKit.installCustom(host, badPipe.id, badPipe.dir)).status, 'done');

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_pipe_blocked', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: 'Pipeline denied fail-closed.' });
  const [pipeTurn, alphaEcho] = await Promise.all([
    host.json('POST', `${AGENT}/sessions/${sid}/messages`, { json: { message: 'Attempt list with throwing pipeline' } }),
    host.request('POST', `/api/v1/p/${alpha.id}/echo`, { json: { seq: 99 } }),
  ]);
  assert.equal(pipeTurn.reason, 'completed');
  assert.equal(alphaEcho.status, 200);
  assert.equal(alphaEcho.json?.ok, true);
  assert.equal(alphaEcho.json?.echo?.seq, 99);

  const pipeRes = findToolResults(await host.json('GET', `${AGENT}/sessions/${sid}/events`, { query: { limit: 200 } }), 'call_pipe_blocked')[0];
  assert.ok(pipeRes && pipeRes.is_error === true, 'F4.2c: throwing tools.pipeline must fail closed');
  assert.match(extractToolResultText(pipeRes), /POLICY_BUS_ERROR|tool policy evaluation failed|intercept|pipeline/i);

  // Scoped Phase 4.2a/b/c structural contracts (non-vacuous)
  const wasmModSrc = [
    readRustNonTestFile(path.join(REPO_ROOT, 'crates/ptc-wasm/src/wasm_module.rs')),
    readRustNonTestDir(path.join(REPO_ROOT, 'crates/ptc-wasm/src/wasm_module')).combined,
  ].join('\n');
  assert.ok(wasmModSrc.trim().length > 0, 'Expected crates/ptc-wasm/src/wasm_module source');
  assert.equal(/\bslot\s*:\s*Mutex\s*<\s*Option\s*<\s*Guest\s*>\s*>/.test(wasmModSrc), false, 'F4.2a: WasmModuleHost must replace single-slot Mutex<Option<Guest>>');
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/runtime/src/event_bus/execution.rs')), /cached_view|view_cache|execution_view_cache|Arc<EventBusInner>/i);
  const policyImpl = extractImplBlock(readRustNonTestFile(path.join(REPO_ROOT, 'crates/harness/src/event_bridge.rs')), /impl\s+PreExecutePolicy\s+for\s+EventBusToolPolicy\b/);
  assert.ok(policyImpl.length > 0, 'Expected impl PreExecutePolicy for EventBusToolPolicy');
  assert.match(policyImpl, /ScopePath|run_intercept_in_scope|ExecutionBinding|for_session/);
});

test('T3-PCOMB-08: SemVer version_range + multi-provider toggle + persisted cascade across restart + platforms + plugin check --strict + GuestHostApi + Cloud purge', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb08-');
  cleanup.add(() => dirs.cleanup());
  const secretKey = randomSecret(32);

  const { host, adminAuth, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, hostOpts: { secretKey }, cleanup,
  });

  // 1. Profile-aware compatibility.platforms + CLI plugin check --strict cross-layer version skew
  const deskOnly = await writeCapWasmPlugin(dirs.rootDir, { id: 'e2e.c8-desk-only', toolName: 'c8_desk_only', platforms: ['desktop'] });
  assert.equal((await sharedKit.installCustom(host, deskOnly.id, deskOnly.dir, adminAuth, { allowIncompatible: false })).status, 'failed');

  const skewDir = path.join(dirs.rootDir, 'c8-skew');
  await fsp.mkdir(path.join(skewDir, 'ui'), { recursive: true });
  await fsp.mkdir(path.join(skewDir, 'locale'), { recursive: true });
  await fsp.writeFile(path.join(skewDir, 'agistack-plugin.toml'), 'schema_version = "2.1"\nid = "e2e.c8-skew"\nname = "C8 Skew"\nversion = "0.6.0"\ndescription = "Skew check"\n[compatibility]\nhost_api = "^0.2.0"\nplatforms = ["*"]\n[runtime]\nkind = "declarative"\n');
  const loc = JSON.stringify({ meta: { title: 'C8 Skew', description: 'Skew check' }, ui: {} });
  await fsp.writeFile(path.join(skewDir, 'locale/en.json'), loc);
  await fsp.writeFile(path.join(skewDir, 'locale/zh-CN.json'), loc);
  await fsp.writeFile(path.join(skewDir, 'ui/package.json'), JSON.stringify({ name: '@e2e/c8-skew', version: '0.6.0' }));
  const hostBin = assertBinaryExists('host');
  assert.equal(spawnSync(hostBin, ['plugin', 'check', skewDir, '--strict'], { encoding: 'utf8', timeout: 30_000 }).status, 0);
  await fsp.writeFile(path.join(skewDir, 'ui/package.json'), JSON.stringify({ name: '@e2e/c8-skew', version: '0.2.0' }));
  const skewRes = spawnSync(hostBin, ['plugin', 'check', skewDir, '--strict'], { encoding: 'utf8', timeout: 30_000 });
  assert.notEqual(skewRes.status, 0);
  assert.match(`${skewRes.stderr}\n${skewRes.stdout}`, /version|skew|mismatch/i);
  sharedKit.cli('check', path.join(REPO_ROOT, 'plugins/agistack.cloud-edge'), '--strict');
  sharedKit.cli('check', path.join(REPO_ROOT, 'plugins/agistack.cloud-sandbox'), '--strict');

  // 2. SemVer version_range + 2-provider capability graph + wasm_js headers + Cloud KV/secret
  const prov1 = await writeCapWasmPlugin(dirs.rootDir, { id: 'e2e.c8-prov-1', version: '1.0.0', toolName: 'c8_p1', capability: 'capability:e2e-c8-cap' });
  const prov2 = await writeCapWasmPlugin(dirs.rootDir, { id: 'e2e.c8-prov-2', version: '1.2.0', toolName: 'c8_p2', capability: 'capability:e2e-c8-cap' });
  assert.equal((await sharedKit.installCustom(host, prov1.id, prov1.dir, adminAuth)).status, 'done');
  assert.equal((await sharedKit.installCustom(host, prov2.id, prov2.dir, adminAuth)).status, 'done');

  const badCons = await writeCapWasmPlugin(dirs.rootDir, { id: 'e2e.c8-bad-cons', toolName: 'c8_bad', dependencies: [{ target: 'capability:e2e-c8-cap', version_range: '>=8.0.0', optional: false }] });
  const badTask = await sharedKit.installCustom(host, badCons.id, badCons.dir, adminAuth);
  const badEntry = ((await host.json('GET', '/api/v1/plugins', { auth: adminAuth })).plugins || []).find((p) => p.id === badCons.id);
  assert.ok(badTask.status === 'failed' || badEntry?.state !== 'active');

  const cons = await writeCapWasmPlugin(dirs.rootDir, {
    id: 'e2e.c8-cons', toolName: 'c8_cons',
    dependencies: [{ target: 'capability:e2e-c8-cap', version_range: '^1.0.0', optional: false }],
    patchEntry: (src) => src
      .replace("if (body && body.op === 'storage_roundtrip') {", "if (body && body.op === 'storage_get') { return { status: 200, body: { ok: true, value: await host.storage.get(String(body.key || '')) } }; }\n  if (body && body.op === 'storage_roundtrip') {")
      .replace('status: 200,\n    body: {', "status: 200,\n    headers: { 'x-e2e-comb8': 'wasm-hdr-ok' },\n    body: {"),
  });
  assert.equal((await sharedKit.installCustom(host, cons.id, cons.dir, adminAuth)).status, 'done');

  await host.json('PUT', `/api/v1/plugins/${cons.id}/config`, { auth: adminAuth, json: { config: { prefix: 'c8', api_token: 'comb8-cloud-secret' } } });
  await host.json('POST', `/api/v1/p/${cons.id}/echo`, { auth: adminAuth, json: { op: 'storage_roundtrip', key: 'k_c8', value: 'v_c8' } });
  const hdrProbe = await host.request('POST', `/api/v1/p/${cons.id}/echo`, { auth: adminAuth, json: { probe: 1 } });
  assert.equal(hdrProbe.status, 200);
  assert.equal(hdrProbe.headers.get('x-e2e-comb8'), 'wasm-hdr-ok');
  assert.equal(hdrProbe.json?.has_secret, true);

  // 3. Multi-provider toggle + persisted cascade_disabled_dependents across Cloud restart
  assert.equal((await host.json('POST', `/api/v1/plugins/${prov1.id}/toggle`, { auth: adminAuth, json: { enabled: false, cascade: false } })).enabled, false);
  assert.equal((await host.request('POST', `/api/v1/p/${cons.id}/echo`, { auth: adminAuth, json: { probe: 2 } })).status, 200);
  assert.equal((await host.json('POST', `/api/v1/plugins/${prov2.id}/toggle`, { auth: adminAuth, json: { enabled: false, cascade: true } })).enabled, false);
  assert.match((await readProfilePatchYaml(dirs.dataDir, 'cloud')) || '', /cascade_disabled_dependents[\s\S]*e2e\.c8-cons/);

  await host.stop({ keepDirs: true });
  const restarted = await startHost({ profile: 'cloud', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, secretKey, bootstrapAdminEmail: adminEmail, bootstrapAdminPassword: adminPassword });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  const loginRes = await restarted.login({ email: adminEmail, password: adminPassword });
  assert.equal(loginRes.status, 200);
  const postAuth = { bearer: loginRes.json.token };
  const consAfter = ((await restarted.json('GET', '/api/v1/plugins', { auth: postAuth })).plugins || []).find((p) => p.id === cons.id);
  assert.ok(consAfter && consAfter.enabled === false);

  // 4. Cloud uninstall KV + secret purge + re-enable prov2 before reinstall + GuestHostApi parity
  const delTk = await restarted.json('DELETE', `/api/v1/plugins/${cons.id}`, { auth: postAuth });
  assert.equal((await restarted.pollPluginTask(delTk.id, { auth: postAuth })).status, 'done');
  assert.equal((await restarted.json('POST', `/api/v1/plugins/${prov2.id}/toggle`, { auth: postAuth, json: { enabled: true, cascade: false } })).enabled, true);
  assert.equal((await sharedKit.installCustom(restarted, cons.id, cons.dir, postAuth)).status, 'done');
  assert.equal((await restarted.json('POST', `/api/v1/p/${cons.id}/echo`, { auth: postAuth, json: { probe: 'post' } })).has_secret, false);
  assert.equal((await restarted.json('POST', `/api/v1/p/${cons.id}/echo`, { auth: postAuth, json: { op: 'storage_get', key: 'k_c8' } })).value ?? null, null);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/plugin-sdk/src/native.rs')), /\bstorage_delete_many\b/);
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/runtime/src/host_ports.rs')), /\bpurge_plugin\b/);
  assert.deepEqual(auditPhase4ManifestAndRouting(REPO_ROOT).failures.filter((f) => f.includes('F4.3d')), []);
});

test('T3-PCOMB-09: Cloud SSE Last-Event-ID + UI leases renew-batch + 4-group nav_group assembly + URL router + SlotHost + 3-pill header + layout + CommandPalette', async (t) => {
  const { host, cleanup, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud', plugins: ['llm-router', 'agent-runtime', 'orchestration', 'mcp', 'memory-graph', 'rightbar'], kit: sharedKit,
  });

  // 1. Live 4-group nav_group in /api/v1/ui/assembly
  const assembly = await host.json('GET', '/api/v1/ui/assembly', { auth: adminAuth });
  const navGroups = new Set((assembly.views || []).map((v) => v.view?.nav_group ?? v.nav_group).filter(Boolean));
  for (const grp of ['work', 'automations', 'environment', 'insights']) {
    assert.ok(navGroups.has(grp), `F5.1a: live /api/v1/ui/assembly missing nav_group '${grp}'`);
  }

  // 2. Live Cloud UI leases + renew-batch + DELETE BEFORE toggling agistack.rightbar
  const targets = [
    ...(assembly.views || []).filter((v) => v.module_url).map((v) => ({ plugin_id: v.plugin_id, scope: `view:${v.full_view_id}`, entry: v.module_url })),
    ...(assembly.slots || []).filter((s) => s.module_url).map((s) => ({ plugin_id: s.plugin_id, scope: `slot:${s.slot}:${s.id}`, entry: s.module_url })),
  ];
  assert.ok(targets.length >= 2);
  const acquired = [];
  for (const target of targets.slice(0, 2)) {
    const r = await host.request('POST', '/api/v1/ui/leases', { auth: adminAuth, json: target });
    assert.equal(r.status, 200);
    acquired.push(r.json);
  }
  const batch = await host.request('POST', '/api/v1/ui/leases/renew-batch', {
    auth: adminAuth,
    json: { leases: acquired.map((l) => ({ lease_id: l.lease_id, plugin_id: l.plugin_id, scope: l.scope, entry: l.entry })) },
  });
  assert.equal(batch.status, 200, `renew-batch failed (${batch.status}): ${batch.text}`);
  assert.match(batch.headers.get('cache-control') || '', /no-store/i);
  const items = batch.json?.results ?? batch.json?.leases ?? (Array.isArray(batch.json) ? batch.json : null);
  assert.ok(Array.isArray(items) && items.length === 2);
  const cookies = typeof batch.headers.getSetCookie === 'function' ? batch.headers.getSetCookie() : [batch.headers.get('set-cookie') || ''];
  for (let i = 0; i < 2; i += 1) {
    assert.equal(items[i].lease_id, acquired[i].lease_id);
    assert.ok(items[i].lease?.expires_at_ms >= acquired[i].expires_at_ms);
    assert.ok(cookies.some((c) => c.includes(`agistack_modules_${acquired[i].lease_id}=`)));
  }
  for (const l of acquired) assert.equal((await host.request('DELETE', `/api/v1/ui/leases/${l.lease_id}`, { auth: adminAuth })).status, 204);

  // 3. Live Cloud SSE Last-Event-ID + live plugin toggle delivery
  const { ticket } = await host.issueWsTicket(adminAuth);
  const uiStream = await openSseStream(`${host.url}/api/v1/ui/stream?topics=host.ui.changed&ticket=${encodeURIComponent(ticket)}`, { headers: { 'Last-Event-ID': '0' } });
  const evStream = await openSseStream(`${host.url}/api/v1/events/stream?topics=host.*`, { headers: { ...host.authHeaders(adminAuth), 'Last-Event-ID': '0' } });
  cleanup.add(() => uiStream.close());
  cleanup.add(() => evStream.close());
  assert.equal(uiStream.status, 200);
  assert.match(uiStream.headers.get('content-type') || '', /text\/event-stream/i);
  assert.equal(evStream.status, 200);
  assert.match(evStream.headers.get('content-type') || '', /text\/event-stream/i);

  await host.json('POST', '/api/v1/plugins/agistack.rightbar/toggle', { auth: adminAuth, json: { enabled: false } });
  await Promise.all([
    uiStream.waitForEvent((ev) => ev.json?.topic === 'host.ui.changed', 5_000),
    evStream.waitForEvent((ev) => ev.json?.topic === 'host.plugin.deactivated', 5_000),
  ]);
  await host.json('POST', '/api/v1/plugins/agistack.rightbar/toggle', { auth: adminAuth, json: { enabled: true } });
  await uiStream.close();
  await evStream.close();

  // 4. Frontend resilience + Phase 5.1 shell + live SIDEBAR_AUTO_COLLAPSE=1024 layout math
  const resilience = auditFrontendResilience(REPO_ROOT);
  assert.equal(resilience.ok, true, `F1.7 audit failed:\n${resilience.failures.join('\n')}`);
  const nav = auditPhase5NavigationAndShell(REPO_ROOT);
  assert.equal(nav.ok, true, `F5.1 audit failed:\n${nav.failures.join('\n')}`);
  const layout = await evaluateLayoutColumnsContract(REPO_ROOT);
  assert.equal(layout.SIDEBAR_AUTO_COLLAPSE, 1024);
  assert.equal(layout.wide.leftTrack, 260);
  assert.equal(layout.wide.rightAutoFullscreen, false);
  assert.equal(layout.autoCollapse.leftTrack, 0);
  assert.equal(layout.autoCollapse.rightAutoFullscreen, false);
  assert.ok(layout.autoCollapse.rightTrack >= 300);
  assert.equal(layout.narrow.leftDrawer, true);
  assert.equal(layout.narrow.leftTrack, 0);
});

test('T3-PCOMB-10: Multi-session HITL + at_seq fork + Automations runs/schedules + ChatWorkbench and Automations UI contracts', async (t) => {
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'workflows', 'orchestration'],
    withMockLlm: true, env: { AGISTACK_HITL_INLINE_PARK_MS: '1500' }, kit: sharedKit,
  });
  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'workspace_write' } });

  // 1. Multi-session + lock-releasing HITL + sibling concurrency + at_seq fork
  const { session_id: sidA } = await host.createSession({ title: 'Workbench Primary' });
  const { session_id: sidB } = await host.createSession({ title: 'Background Sibling' });

  mockLlm.enqueueTurn({ text: 'Alpha baseline response' });
  assert.equal((await host.json('POST', `${AGENT}/sessions/${sidA}/messages`, { json: { message: 'Turn 1' } })).reason, 'completed');
  const turn1EndSeq = (await host.json('GET', `${AGENT}/sessions/${sidA}/events`, { query: { limit: 100 } })).at(-1).seq;
  assert.ok(Number.isInteger(turn1EndSeq) && turn1EndSeq > 0);

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_c10_bash', name: 'bash', arguments: { command: 'echo comb10_approved' } }] });
  const turnAPromise = host.request('POST', `${AGENT}/sessions/${sidA}/messages`, { json: { message: 'Run gated bash' } });
  const [pending] = await waitForPendingApproval(host, sidA);
  assert.equal(pending?.call_id, 'call_c10_bash');
  const turnARes = await turnAPromise;
  assert.equal(turnARes.status, 200);
  assert.equal(turnARes.json?.reason, 'awaiting_human');

  mockLlm.enqueueTurn({ text: 'Sibling ran concurrently' });
  assert.equal((await host.json('POST', `${AGENT}/sessions/${sidB}/messages`, { json: { message: 'Run sibling' } })).reason, 'completed');

  mockLlm.enqueueTurn({ text: 'Approved bash finished.' });
  assert.equal((await host.json('POST', `${AGENT}/sessions/${sidA}/approvals/call_c10_bash`, { json: { decision: 'approve_once' } })).reason, 'completed');
  const bashRes = findToolResults(await host.json('GET', `${AGENT}/sessions/${sidA}/events`, { query: { limit: 150 } }), 'call_c10_bash')[0];
  assert.ok(bashRes && extractToolResultText(bashRes).includes('comb10_approved'));

  const forked = await host.json('POST', `${AGENT}/sessions/${sidA}/fork`, { json: { at_seq: turn1EndSeq } });
  const childStr = JSON.stringify(await host.json('GET', `${AGENT}/sessions/${forked.session_id}/events`, { query: { limit: 200 } }));
  assert.ok(childStr.includes('Alpha baseline response') && !childStr.includes('comb10_approved'));

  // 2. Live Automations & Runs endpoints on the same host
  await host.json('POST', `${WF}/workflows`, { json: { id: 'wf-comb10', name: 'Comb10 Workflow', description: 'Two-step', steps: [{ id: 's1', kind: 'agent_prompt', prompt: 'Draft' }, { id: 's2', kind: 'approval_gate', prompt: 'Approve' }] } });
  mockLlm.enqueueTurn({ text: 'Workflow step done.' });
  const run = await host.json('POST', `${WF}/workflows/wf-comb10/run`, { json: {} });
  const runsRaw = await host.json('GET', `${WF}/runs`);
  assert.ok((Array.isArray(runsRaw) ? runsRaw : runsRaw?.runs || []).some((r) => r.run_id === run.run_id));
  assert.equal((await host.request('POST', `${WF}/runs/${run.run_id}/cancel`, { json: {} })).status, 200);

  await host.json('POST', `${ORCH}/schedules`, { json: { title: 'c10-cron', prompt: 'Cron', spec: { kind: 'cron', expression: '0 9 * * 1-5', time_zone: 'UTC' } } });
  await host.json('POST', `${ORCH}/schedules`, { json: { title: 'c10-rrule', prompt: 'RRule', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [2], time: '14:00', time_zone: 'UTC' } } });
  assert.ok((await host.json('GET', `${ORCH}/schedules`)).length >= 2);
  assert.ok(Array.isArray(await host.json('GET', `${ORCH}/jobs`, { query: { session_id: sidA } })));
  assert.equal((await host.request('GET', `${ORCH}/goals/${sidA}`)).status, 200);

  // 3. Paired Phase 5.2 + 5.3a UI contracts
  const chatAudit = auditPhase5ChatWorkbench(REPO_ROOT);
  assert.equal(chatAudit.ok, true, `F5.2 audit failed:\n${chatAudit.failures.join('\n')}`);
  assert.deepEqual(auditPhase5UiAndPlugins(REPO_ROOT).failures.filter((f) => f.includes('F5.3a')), []);
});

test('T3-PCOMB-11: Cloud-Edge and Cloud-Sandbox DTO parity + workspace Settings assembly + Browser/CUA kill switch + Update All + MemoryGraph + Electron Decision #3', async (t) => {
  const cleanup = registerCleanup(t);

  // 1. Live Cloud host (cloud-edge, cloud-sandbox, memory-graph)
  const { host: cloudHost, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud', plugins: ['cloud-edge', 'cloud-sandbox', 'memory-graph'], kit: sharedKit, cleanup,
  });
  const sbxStatus = await cloudHost.json('GET', '/api/v1/p/agistack.cloud-sandbox/status', { auth: adminAuth });
  assert.equal(sbxStatus.active_provider, 'cubesandbox');
  assert.equal(sbxStatus.effective_provider, 'cubesandbox');
  assert.equal(sbxStatus.fallback_provider, 'docker');
  assert.equal(sbxStatus.fallback_enabled, true);
  assert.equal(sbxStatus.degraded, false);
  assert.equal(sbxStatus.fallback_reason, null);

  const edgeStatus = await cloudHost.json('GET', '/api/v1/p/agistack.cloud-edge/status', { auth: adminAuth });
  assert.equal(edgeStatus.runtime_profile, 'cloud');
  assert.equal(typeof edgeStatus.allow_remote_dispatch, 'boolean');

  assert.ok((await cloudHost.json('POST', '/api/v1/p/agistack.memory-graph/memories', { auth: adminAuth, json: { title: 'Comb11 Node', content: 'DTO parity', tags: ['comb11'] } })).id);
  const graph = await cloudHost.json('GET', '/api/v1/p/agistack.memory-graph/graph', { auth: adminAuth });
  assert.ok(Array.isArray(graph.nodes) && Array.isArray(graph.edges));

  // 2. Live Desktop host in strict dependency order for UI assembly verification
  const { host: deskHost } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['dev-workspace', 'tools-workspace', 'mcp', 'lsp', 'cua', 'browser'], kit: sharedKit, cleanup,
  });
  const assembly = await deskHost.json('GET', '/api/v1/ui/assembly');
  const sections = assembly.settings_sections || [];
  for (const pid of ['agistack.tools-workspace', 'agistack.lsp']) {
    const sec = sections.find((s) => s.plugin_id === pid);
    assert.ok(sec && sec.placement === 'settings' && sec.category === 'workspace', `${pid} missing workspace Settings`);
  }
  assert.ok(sections.some((s) => s.plugin_id === 'agistack.cua' && s.placement === 'settings'), 'F5.3c: cua settings missing');
  const slots = assembly.slots || [];
  for (const pid of ['agistack.browser', 'agistack.cua']) {
    assert.ok(slots.some((s) => s.plugin_id === pid && s.slot === 'rightbar.tab.body'), `F5.3c: ${pid} missing rightbar.tab.body`);
  }

  // 3. Generated DTO parity + F5.3b-F5.3d UX + Electron Decision #3 / F1.6c / F5.4b
  const dtos = auditGeneratedDtos(REPO_ROOT);
  assert.deepEqual(dtos.orphanTsFiles, []);
  assert.deepEqual(dtos.missingTsFiles, []);
  assert.equal(dtos.hasWorkflowStepOutcomeZombie, false);
  assert.deepEqual(auditPhase5UiAndPlugins(REPO_ROOT).failures.filter((f) => /F5\.3[bcd]/.test(f)), []);
  const electron = auditElectronDecision3AndLifecycle(REPO_ROOT);
  assert.equal(electron.ok, true, `Electron Decision #3 audit failed:\n${electron.failures.join('\n')}`);
});

test('T3-PCOMB-12: ENV-01 + SPEC-01 Decision #1 + 10 ui-primitives + zero window.confirm + SettingsModal + adversarial TSX CSS hygiene + 17-plugin i18n + lazy composition + under-500KB bundle', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-comb12-css-');
  cleanup.add(() => dirs.cleanup());

  const envRes = auditWorkspaceEnvironment(REPO_ROOT);
  assert.equal(envRes.ok, true, `ENV-01 failed:\n${envRes.failures.join('\n')}`);
  const specRes = auditUnifiedSpecDecision1(REPO_ROOT);
  assert.equal(specRes.ok, true, `SPEC-01 failed:\n${specRes.failures.join('\n')}`);

  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  assert.deepEqual(ux.failures.filter((f) => /F5\.4[abe]/.test(f)), []);
  assert.deepEqual(ux.windowConfirmHits, []);

  // Live workspace + adversarial plugin-tree TSX CSS hygiene
  assert.equal(checkCssHygiene(REPO_ROOT).ok, true);
  const tmpRepo = path.join(dirs.rootDir, 'repo');
  await fsp.mkdir(path.join(tmpRepo, 'apps/web/src/styles'), { recursive: true });
  await fsp.mkdir(path.join(tmpRepo, 'plugins/agistack.demo/ui/src'), { recursive: true });
  await fsp.writeFile(path.join(tmpRepo, 'apps/web/src/styles/tokens.css'), ':root {\n  --surface: #171717;\n}\n');
  await fsp.writeFile(
    path.join(tmpRepo, 'plugins/agistack.demo/ui/src/Sample.tsx'),
    `export function Sample() {\n  return <div style={{ color: '#38D6FF', background: 'rgb(255, 0, 0)', borderColor: 'var(--ghost-token)' }}><span>&#123;safe&#125;</span></div>;\n}\n`,
  );
  const advCss = checkCssHygiene(tmpRepo);
  assert.equal(advCss.ok, false, 'F5.4c: checkCssHygiene must reject plugin TSX raw colors and undef CSS vars');
  const joined = advCss.failures.join('\n');
  assert.match(joined, /#38D6FF/i);
  assert.match(joined, /rgb\(255,\s*0,\s*0\)/i);
  assert.match(joined, /--ghost-token/);
  assert.equal(joined.includes('&#123;') || joined.includes('&#125;'), false);

  // 100% EN/zh-CN i18n across all >= 17 UI plugins
  const i18n = auditAllPluginI18n(REPO_ROOT);
  assert.equal(i18n.ok, true, `F5.4d i18n audit failed:\n${i18n.failures.join('\n')}`);
  assert.ok(i18n.checkedUiPlugins.length >= 17 && i18n.checkedUiPlugins.includes('agistack.browser'));

  // Bundle < 500 KB + DTO parity + arch constraints
  const bundle = measureWebBundleGzip(REPO_ROOT);
  assert.equal(bundle.exists, true);
  assert.ok(bundle.totalGzipBytes > 0 && bundle.totalGzipBytes < 512_000, `Gzipped JS ${bundle.totalGzipBytes} exceeds 512,000`);
  assert.equal(fs.existsSync(path.join(REPO_ROOT, 'apps/web/dist/index.html')), true);
  const dtos = auditGeneratedDtos(REPO_ROOT);
  assert.deepEqual(dtos.orphanTsFiles, []);
  assert.deepEqual(dtos.missingTsFiles, []);
  assert.deepEqual(dtos.serverWireVariants, ['error', 'projection', 'session_event', 'stream_frame']);
  const arch = spawnSync(process.execPath, [path.join(REPO_ROOT, 'scripts/check-arch-constraints.mjs')], { cwd: REPO_ROOT, encoding: 'utf8', timeout: 60_000 });
  assert.equal(arch.status, 0, `check-arch-constraints.mjs failed:\n${arch.stdout}\n${arch.stderr}`);
});
