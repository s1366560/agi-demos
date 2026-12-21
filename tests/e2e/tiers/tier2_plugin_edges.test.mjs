import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { checkCssHygiene } from '../../../scripts/lib/css-hygiene.mjs';
import {
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
} from '../lib/env.mjs';
import { createWasmPluginPackage } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  auditFrontendResilience,
  auditUnifiedSpecDecision1,
  readRustNonTestFile,
} from '../lib/phase_audits.mjs';
import {
  auditPhase5ChatWorkbench,
  auditPhase5UiAndPlugins,
  evaluateLayoutColumnsContract,
} from '../lib/phase_audits_ux.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
} from '../lib/phase_mocks.mjs';
import {
  extractToolResultText,
  findToolResults,
  readProfilePatchYaml,
  registerCleanup,
} from '../lib/scenario_helpers.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

test('T2-PEDGE-07: F2.4e async SQLite responsiveness, Wasmtime PTC early epoch interrupt on source loop, and allowed_tools fail-closed', async (t) => {
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'ptc-wasm'],
    withMockLlm: true,
    kit: sharedKit,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const ptcStatus = await host.json('GET', '/api/v1/p/agistack.ptc-wasm/status');
  assert.ok(ptcStatus, 'Expected ptc-wasm status');

  const { session_id: sid } = await host.createSession({ title: 'PTC Epoch Interrupt' });
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_ptc_inf', name: 'run_code', arguments: { source: 'while (true) {}', allowed_tools: [] } }],
  });
  mockLlm.enqueueTurn({
    toolCalls: [{
      id: 'call_ptc_disallowed',
      name: 'run_code',
      arguments: { source: "return await tools.bash({ command: 'echo escape' });", allowed_tools: [] },
    }],
  });
  mockLlm.enqueueTurn({ text: 'Recovered from PTC infinite loop and disallowed tool.' });

  const startedAt = Date.now();
  const [turn, sessionsList] = await Promise.all([
    host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
      json: { message: 'Run infinite loop and disallowed tool inside PTC' },
    }),
    host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions'),
  ]);
  const elapsedMs = Date.now() - startedAt;
  assert.ok(Array.isArray(sessionsList), 'Async SQLite read must stay responsive during execution');
  assert.equal(turn.reason, 'completed');
  assert.ok(elapsedMs < 20_000, `F2.4e: PTC fuel/epoch limit must abort infinite loop promptly, took ${elapsedMs}ms`);

  const events = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 150 } });
  const infRes = findToolResults(events, 'call_ptc_inf')[0];
  assert.ok(infRes, 'Expected tool_result for call_ptc_inf');
  assert.equal(infRes.is_error, true, 'Infinite loop run_code must return an error tool_result');
  const infText = extractToolResultText(infRes);
  assert.equal(
    /requires non-empty 'source'|additionalProperties/i.test(infText),
    false,
    `run_code failed argument validation instead of executing infinite loop: ${infText}`,
  );
  assert.match(
    infText,
    /PTC_FUEL_EXHAUSTED|PTC_TIMEOUT|fuel|timeout|interrupt|epoch|limit|budget/i,
    `Expected PTC fuel/timeout/epoch interrupt error, got: ${infText}`,
  );

  const disallowedRes = findToolResults(events, 'call_ptc_disallowed')[0];
  assert.ok(disallowedRes, 'Expected tool_result for call_ptc_disallowed');
  assert.equal(disallowedRes.is_error, true, 'F2.4e: invoking a tool outside allowed_tools MUST fail closed');
  assert.match(
    extractToolResultText(disallowedRes),
    /PTC_TOOL_NOT_ALLOWED|not allowed|denied/i,
    `F2.4e: expected fail-closed allowlist denial message, got: ${extractToolResultText(disallowedRes)}`,
  );

  // Scoped non-baseline structural checks for F2.4e bounded PTC pool/Drop/idle ticker and async SQLite stores
  const ptcDir = path.join(REPO_ROOT, 'crates/ptc-wasm/src/ptc');
  const ptcSiblings = (await fsp.readdir(ptcDir, { withFileTypes: true }).catch(() => []))
    .filter((ent) => ent.isFile() && ent.name.endsWith('.rs') && ent.name !== 'warm.rs' && ent.name !== 'tests.rs' && !ent.name.endsWith('_test.rs') && !ent.name.endsWith('_tests.rs'))
    .map((ent) => path.join(ptcDir, ent.name))
    .sort();
  const ptcSrc = [path.join(REPO_ROOT, 'crates/ptc-wasm/src/ptc.rs'), ...ptcSiblings]
    .map((filePath) => readRustNonTestFile(filePath))
    .join('\n');
  assert.match(ptcSrc, /\b(?:spawn_blocking|Semaphore|oneshot)\b/, 'F2.4e: ptc.rs must use a bounded blocking pool + async oneshot');
  assert.match(ptcSrc, /impl\s+Drop\s+for/, 'F2.4e: ptc.rs must implement a Drop guard for early epoch interrupt / active count');
  assert.match(
    ptcSrc,
    /\b(?:Condvar|AtomicUsize|AtomicU64|AtomicI64|AtomicBool|park_timeout|wait_timeout|Notify)\b/,
    'F2.4e: ptc.rs epoch ticker must park/stop when idle instead of looping unconditionally',
  );
  assert.equal(/\.join\s*\(\s*\)/.test(ptcSrc), false, 'F2.4e: ptc.rs must await oneshot instead of synchronously blocking on worker.join()');

  const stateStoreSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/storage-sqlite/src/state_store.rs'));
  assert.match(stateStoreSrc, /\b(?:read_async|write_async|spawn_blocking)\b/, 'F2.4e: SqliteStateStore must offload via spawn_blocking (read_async/write_async)');
  const schedStoreSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/storage-sqlite/src/schedule_store.rs'));
  assert.match(schedStoreSrc, /\b(?:read_async|write_async|spawn_blocking)\b/, 'F2.4e: SqliteScheduleStore must offload via spawn_blocking (read_async/write_async)');
});

test('T2-PEDGE-08: F4.2a-F4.2c cached execution_view, fault-isolated tools.catalog & prompt.assemble, and fail-closed tools.pipeline', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-iso-t2-');
  cleanup.add(() => dirs.cleanup());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true,
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    kit: sharedKit,
    cleanup,
  });
  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });

  const writeThrowingInterceptor = async (id, topic) => {
    const dir = path.join(dirs.rootDir, id);
    await fsp.mkdir(path.join(dir, 'backend'), { recursive: true });
    await fsp.writeFile(
      path.join(dir, 'agistack-plugin.json'),
      JSON.stringify({
        schema_version: '2.1',
        id,
        name: `Throwing ${topic}`,
        version: '1.0.0',
        runtime: { kind: 'wasm_js', entry: 'backend/entry.mjs', limits: { max_fuel: 10_000_000, max_wall_ms: 2000 } },
        permissions: { required: [`event:intercept:${topic}`] },
        events: { intercepts: [{ topic, priority: 10 }] },
      }),
    );
    await fsp.writeFile(
      path.join(dir, 'backend/entry.mjs'),
      `async function handleIntercept() { throw new Error('simulated ${topic} failure'); }\n`,
    );
    const task = await sharedKit.installCustom(host, id, dir);
    assert.equal(task.status, 'done', `Install ${id} failed: ${task.error}`);
  };

  // 1. Fault-isolated interceptors: throwing tools.catalog AND prompt.assemble MUST NOT break tool execution
  await writeThrowingInterceptor('e2e.bad-catalog', 'tools.catalog');
  await writeThrowingInterceptor('e2e.bad-prompt', 'prompt.assemble');

  const { session_id: sid } = await host.createSession({ title: 'Fault Isolation vs Fail-Closed' });
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_list_isolated', name: 'list', arguments: { path: '.', max_depth: 1 } }],
  });
  mockLlm.enqueueTurn({ text: 'Catalog and prompt faults isolated cleanly.' });
  const isoTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Run list despite throwing catalog and prompt interceptors' },
  });
  assert.equal(isoTurn.reason, 'completed');
  assert.match(isoTurn.final_text, /Catalog and prompt faults isolated cleanly/);
  const isoEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
  const isoListRes = findToolResults(isoEvents, 'call_list_isolated')[0];
  assert.ok(isoListRes && !isoListRes.is_error, `tools.catalog/prompt.assemble errors must be fault-isolated: ${JSON.stringify(isoListRes)}`);

  // 2. Fail-closed policy interceptor: throwing tools.pipeline MUST deny tool execution
  await writeThrowingInterceptor('e2e.bad-pipeline', 'tools.pipeline');
  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_pipe_denied', name: 'list', arguments: { path: '.', max_depth: 1 } }],
  });
  mockLlm.enqueueTurn({ text: 'Pipeline failure denied fail-closed.' });
  const pipeTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Run list while tools.pipeline interceptor throws' },
  });
  assert.equal(pipeTurn.reason, 'completed');
  const pipeEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 150 } });
  const deniedRes = findToolResults(pipeEvents, 'call_pipe_denied')[0];
  assert.ok(deniedRes, 'Expected tool_result for call_pipe_denied');
  assert.equal(deniedRes.is_error, true, 'F4.2c: throwing tools.pipeline interceptor MUST fail closed');
  assert.match(
    extractToolResultText(deniedRes),
    /POLICY_BUS_ERROR|tool policy evaluation failed|intercept|pipeline/i,
    `Expected fail-closed policy error, got: ${extractToolResultText(deniedRes)}`,
  );

  // 3. F4.2b: EventBus caches execution_view (not unconditionally deep-cloning on every call)
  const execSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/runtime/src/event_bus/execution.rs'));
  assert.match(
    execSrc,
    /cached_view|view_cache|execution_view_cache|Arc<EventBusInner>/i,
    'F4.2b: crates/runtime/src/event_bus/execution.rs must cache execution_view instead of deep-cloning per call',
  );
});

test('T2-PEDGE-09: F4.3a SemVer dependency.version_range rejection, multi-provider toggle, and persisted cascade_disabled_dependents across restart', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-semver-t2-');
  cleanup.add(() => dirs.cleanup());

  const { host } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    cleanup,
  });

  // 1. Provider A (v1.0.0) providing capability:e2e-dep-cap
  const provA = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.prov-a', version: '1.0.0', toolName: 'prov_a_tool' });
  const mA = JSON.parse(await fsp.readFile(provA.manifestPath, 'utf8'));
  mA.provides.push('capability:e2e-dep-cap');
  await fsp.writeFile(provA.manifestPath, JSON.stringify(mA));
  assert.equal((await sharedKit.installCustom(host, provA.id, provA.dir)).status, 'done');

  // 2. Consumer requiring incompatible SemVer range >= 9.0.0 MUST fail activation/install
  const badCons = await createWasmPluginPackage(dirs.rootDir, {
    id: 'e2e.bad-semver',
    toolName: 'bad_sem',
    dependencies: [{ target: 'capability:e2e-dep-cap', version_range: '>=9.0.0', optional: false }],
  });
  const badTask = await sharedKit.installCustom(host, badCons.id, badCons.dir);
  const overviewAfterBad = await host.json('GET', '/api/v1/plugins');
  const badEntry = (overviewAfterBad.plugins || []).find((p) => p.id === badCons.id);
  assert.ok(
    badTask.status === 'failed' || badEntry?.state !== 'active',
    `F4.3a: unsatisfied version_range >=9.0.0 must not activate (task=${badTask.status}, state=${badEntry?.state})`,
  );

  // 3. Valid consumer (^1.0.0) + second provider provB -> disabling provA alone succeeds while provB satisfies dep
  const provB = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.prov-b', version: '1.1.0', toolName: 'prov_b_tool' });
  const mB = JSON.parse(await fsp.readFile(provB.manifestPath, 'utf8'));
  mB.provides.push('capability:e2e-dep-cap');
  await fsp.writeFile(provB.manifestPath, JSON.stringify(mB));
  assert.equal((await sharedKit.installCustom(host, provB.id, provB.dir)).status, 'done');

  const goodCons = await createWasmPluginPackage(dirs.rootDir, {
    id: 'e2e.good-semver',
    toolName: 'good_sem',
    dependencies: [{ target: 'capability:e2e-dep-cap', version_range: '^1.0.0', optional: false }],
  });
  assert.equal((await sharedKit.installCustom(host, goodCons.id, goodCons.dir)).status, 'done');

  const toggleA = await host.json('POST', `/api/v1/plugins/${provA.id}/toggle`, {
    json: { enabled: false, cascade: false },
  });
  assert.equal(toggleA.enabled, false, 'F4.3a: disabling one of two capability providers must succeed without cascade');

  // Disabling the LAST remaining provider provB with cascade:true persists cascade_disabled_dependents
  const toggleB = await host.json('POST', `/api/v1/plugins/${provB.id}/toggle`, {
    json: { enabled: false, cascade: true },
  });
  assert.equal(toggleB.enabled, false);
  const patchYaml = await readProfilePatchYaml(dirs.dataDir, 'desktop');
  assert.match(patchYaml || '', /cascade_disabled_dependents/, 'F4.3a: cascade_disabled_dependents must persist in profile.patch.yaml');
  assert.match(patchYaml || '', /cascade_disabled_dependents[\s\S]*e2e\.good-semver/, 'F4.3a: e2e.good-semver must be listed under cascade_disabled_dependents');

  // Restart host on dirs.dataDir and verify e2e.good-semver remains disabled
  await host.stop({ keepDirs: true });
  const restarted = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  const afterRestart = await restarted.json('GET', '/api/v1/plugins');
  const goodAfter = (afterRestart.plugins || []).find((p) => p.id === goodCons.id);
  assert.ok(goodAfter && goodAfter.enabled === false, `F4.3a: e2e.good-semver must remain disabled after restart: ${JSON.stringify(goodAfter)}`);
});

test('T2-PEDGE-10: F4.3b-F4.3c profile-aware compatibility.platforms, plugin check --strict version skew, and Cloud uninstall KV+secret purge', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-compat-t2-');
  cleanup.add(() => dirs.cleanup());

  const { host, adminAuth } = await ensureHostWithPlugins(t, {
    profile: 'cloud',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
    cleanup,
  });

  // 1. Desktop-only plugin MUST be rejected on Cloud profile (F4.3b)
  const deskOnly = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.desktop-only', toolName: 'desk_only' });
  const m = JSON.parse(await fsp.readFile(deskOnly.manifestPath, 'utf8'));
  m.compatibility.platforms = ['desktop'];
  await fsp.writeFile(deskOnly.manifestPath, JSON.stringify(m));
  const deskTask = await sharedKit.installCustom(host, deskOnly.id, deskOnly.dir, adminAuth, { allowIncompatible: false });
  assert.equal(deskTask.status, 'failed', `F4.3b: desktop-only plugin must be rejected on cloud profile, got ${deskTask.status}`);

  // 2. agistack-host plugin check --strict: valid aligned positive control -> exit 0; skewed -> exit != 0 with version mismatch stderr
  const skewDir = path.join(dirs.rootDir, 'skew-plugin');
  await fsp.mkdir(path.join(skewDir, 'ui'), { recursive: true });
  await fsp.mkdir(path.join(skewDir, 'locale'), { recursive: true });
  await fsp.writeFile(
    path.join(skewDir, 'agistack-plugin.toml'),
    `schema_version = "2.1"\nid = "e2e.version-skew"\nname = "Skew"\nversion = "0.5.0"\ndescription = "Skew check"\n[compatibility]\nhost_api = "^0.2.0"\nplatforms = ["*"]\n[runtime]\nkind = "declarative"\n`,
  );
  const validLocale = JSON.stringify({ meta: { title: 'Skew', description: 'Skew check' }, ui: {} });
  await fsp.writeFile(path.join(skewDir, 'locale/en.json'), validLocale);
  await fsp.writeFile(path.join(skewDir, 'locale/zh-CN.json'), validLocale);
  await fsp.writeFile(path.join(skewDir, 'ui/package.json'), JSON.stringify({ name: '@e2e/skew-ui', version: '0.5.0' }));

  const hostBin = assertBinaryExists('host');
  const alignedCheck = spawnSync(hostBin, ['plugin', 'check', skewDir, '--strict'], { encoding: 'utf8', timeout: 30_000 });
  assert.equal(
    alignedCheck.status,
    0,
    `Positive control: aligned manifest/ui version 0.5.0 must pass plugin check --strict:\n${alignedCheck.stdout}\n${alignedCheck.stderr}`,
  );

  await fsp.writeFile(path.join(skewDir, 'ui/package.json'), JSON.stringify({ name: '@e2e/skew-ui', version: '0.1.0' }));
  const skewCheck = spawnSync(hostBin, ['plugin', 'check', skewDir, '--strict'], { encoding: 'utf8', timeout: 30_000 });
  assert.notEqual(skewCheck.status, 0, 'F4.3b: plugin check --strict MUST reject cross-layer version skew');
  assert.match(
    `${skewCheck.stderr}\n${skewCheck.stdout}`,
    /version|skew|mismatch/i,
    `F4.3b: expected version-skew diagnostic, got:\n${skewCheck.stdout}\n${skewCheck.stderr}`,
  );

  // 3. Uninstall purges BOTH KV storage and Vault secrets on Cloud (F4.3c)
  const purgeFix = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.cloud-purge', toolName: 'cloud_purge' });
  const origEntry = await fsp.readFile(purgeFix.entryPath, 'utf8');
  await fsp.writeFile(
    purgeFix.entryPath,
    origEntry.replace(
      "if (body && body.op === 'storage_roundtrip') {",
      "if (body && body.op === 'storage_get') { return { status: 200, body: { ok: true, value: await host.storage.get(String(body.key || '')) } }; }\n  if (body && body.op === 'storage_roundtrip') {",
    ),
  );
  assert.equal((await sharedKit.installCustom(host, purgeFix.id, purgeFix.dir, adminAuth)).status, 'done');
  await host.json('PUT', `/api/v1/plugins/${purgeFix.id}/config`, {
    auth: adminAuth,
    json: { config: { prefix: 'p', api_token: 'cloud-secret-to-purge' } },
  });
  await host.json('POST', `/api/v1/p/${purgeFix.id}/echo`, {
    auth: adminAuth,
    json: { op: 'storage_roundtrip', key: 'persist_k', value: 'should_vanish' },
  });
  const delTask = await host.json('DELETE', `/api/v1/plugins/${purgeFix.id}`, { auth: adminAuth });
  assert.equal((await host.pollPluginTask(delTask.id, { auth: adminAuth })).status, 'done');

  assert.equal((await sharedKit.installCustom(host, purgeFix.id, purgeFix.dir, adminAuth)).status, 'done');
  const afterEcho = await host.json('POST', `/api/v1/p/${purgeFix.id}/echo`, { auth: adminAuth, json: { probe: 1 } });
  assert.equal(afterEcho.has_secret, false, 'F4.3c: Vault secret must be purged on uninstall');
  const afterKv = await host.json('POST', `/api/v1/p/${purgeFix.id}/echo`, {
    auth: adminAuth,
    json: { op: 'storage_get', key: 'persist_k' },
  });
  assert.equal(afterKv.value ?? null, null, 'F4.3c: Scoped KV storage must be purged on uninstall');
});

test('T2-PEDGE-11: F5.4c adversarial temp-repo checkCssHygiene catches TSX raw color and undef var while allowing HTML entities', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-csshyg-t2-');
  cleanup.add(() => dirs.cleanup());

  const tmpRepo = path.join(dirs.rootDir, 'repo');
  await fsp.mkdir(path.join(tmpRepo, 'apps/web/src/styles'), { recursive: true });
  await fsp.writeFile(path.join(tmpRepo, 'apps/web/src/styles/tokens.css'), ':root {\n  --accent: #111111;\n}\n');
  await fsp.writeFile(
    path.join(tmpRepo, 'apps/web/src/BadInline.tsx'),
    `export function BadInline() {
  return (
    <div style={{ color: '#ef4444', border: '1px solid var(--does-not-exist)' }}>
      <span>&#123;ok&#125;</span>
    </div>
  );
}
`,
  );

  const result = checkCssHygiene(tmpRepo);
  assert.equal(result.ok, false, 'F5.4c: checkCssHygiene must fail on TSX raw hex color & undefined CSS var');
  const joined = result.failures.join('\n');
  assert.match(joined, /#ef4444/i, `Expected #ef4444 violation, got:\n${joined}`);
  assert.match(joined, /--does-not-exist/, `Expected --does-not-exist violation, got:\n${joined}`);
  assert.equal(joined.includes('&#123;') || joined.includes('&#125;'), false, `Must NOT falsely flag HTML entities:\n${joined}`);
});

test('T2-PEDGE-12: SPEC-01 + F1.7a + F5.1d + F5.2a + F5.4a negative UX/Spec non-regression invariants', async () => {
  const spec = auditUnifiedSpecDecision1(REPO_ROOT);
  assert.equal(spec.ok, true, `SPEC-01 negative check failed:\n${spec.failures.join('\n')}`);

  const resilience = auditFrontendResilience(REPO_ROOT);
  const preOpenBugs = resilience.failures.filter((f) => f.includes('MAX_PRE_OPEN_FAILURES') || f.includes('pre-open'));
  assert.deepEqual(preOpenBugs, [], preOpenBugs.join('\n'));

  const chat = auditPhase5ChatWorkbench(REPO_ROOT);
  const bgErrorBugs = chat.failures.filter((f) => f.includes('background session error'));
  assert.deepEqual(bgErrorBugs, [], bgErrorBugs.join('\n'));

  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  assert.deepEqual(ux.windowConfirmHits, [], `F5.4a: window.confirm() regressions: ${ux.windowConfirmHits.join(', ')}`);

  const layout = await evaluateLayoutColumnsContract(REPO_ROOT);
  assert.equal(layout.narrow.leftDrawer, true);
  assert.equal(layout.narrow.leftTrack, 0);
  assert.equal(layout.autoCollapse.leftTrack, 0);
  assert.equal(layout.autoCollapse.rightAutoFullscreen, false);
});
