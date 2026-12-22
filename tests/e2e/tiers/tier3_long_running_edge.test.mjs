import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, assertBinaryExists, createEphemeralDirs, randomSecret, sleep, waitUntil } from '../lib/env.mjs';
import { createWasmPluginPackage, startLoopbackCanaryServer } from '../lib/fixtures.mjs';
import { startHost, startHostExpectFailure } from '../lib/host_process.mjs';
import { auditCloudPgAndSandboxContracts, auditPhase4ManifestAndRouting, readRustNonTestDir, readRustNonTestFile } from '../lib/phase_audits.mjs';
import {
  allowLoopbackNetworkPolicy, createLazySignedKit, ensureHostWithPlugins, loginSuperadminInTenant,
  scriptAutoBrokerFault, scriptContextOverflow, scriptHttpErrorWithRetryAfter, scriptMaxTokensSse,
  sendWsTurnAndWait, startMockCatalogServer, startMockCubeSandboxServer, startMockGeminiServer, waitForProcessExit,
} from '../lib/phase_mocks.mjs';
import { pgFixture } from '../lib/plan_pg.mjs';
import { extractToolResultText, findToolResults, provisionTenantActors, registerCleanup, selectLocalEcho, waitForPendingApproval } from '../lib/scenario_helpers.mjs';
import { connectRawWs, connectRawWsExpectRejection, connectTicketWs, openSseStream } from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

const AGENT = '/api/v1/p/agistack.agent-runtime';
const EDGE = '/api/v1/p/agistack.cloud-edge';
const SBX = '/api/v1/p/agistack.cloud-sandbox';
const LLM = '/api/v1/p/agistack.llm-router';
const ORCH = '/api/v1/p/agistack.orchestration';
const WF = '/api/v1/p/agistack.workflows';

const isSummarizerRequest = (r) => JSON.stringify(r.body?.messages || []).includes('Summarize the conversation above');
const isRouterRequest = (r) => (r.body?.tools || []).some((t) => (t.function?.name || t.name) === 'route_request');
const msgText = (m) => (typeof m?.content === 'string' ? m.content
  : Array.isArray(m?.content) ? m.content.map((p) => (typeof p?.text === 'string' ? p.text : '')).join('\n') : '');
const extractChildId = (text) => {
  if (!text) return null;
  try { const p = JSON.parse(text); if (typeof p?.child_session_id === 'string' && p.child_session_id) return p.child_session_id; } catch { /* regex */ }
  return (/"child_session_id"\s*:\s*"([^"]+)"/.exec(text) || [])[1] || null;
};
const sendMsg = (h, sid, message, extra = {}, auth) => h.json('POST', `${AGENT}/sessions/${sid}/messages`, { auth, json: { message, ...extra } });
const getEvents = (h, sid, limit = 150, auth) => h.json('GET', `${AGENT}/sessions/${sid}/events`, { auth, query: { limit } });
async function openSseChecked(url, headers, cleanup, status) {
  const s = await openSseStream(url, { headers });
  cleanup.add(() => s.close());
  assert.equal(s.status, status);
  return s;
}
async function restartDesktop(dirs, mockLlm, cleanup) {
  const h = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, env: { AGISTACK_HITL_INLINE_PARK_MS: '1500' } });
  cleanup.add(() => h.stop({ keepDirs: true }));
  if (mockLlm) await h.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });
  return h;
}
function installOverflowScript(mockLlm, provider, recoveredText) {
  let sent = false;
  const overflow = scriptContextOverflow({ provider });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((rec, res) => {
    if (isSummarizerRequest(rec)) return { status: 400, errorBody: { error: { type: 'invalid_request_error', code: 'summarizer_disabled', message: 'no summary' } } };
    if (!sent) { sent = true; return overflow(rec, res); }
    return { text: recoveredText };
  });
}

test('T3-PCOMB-01: F2.1a-F2.1d 429 Retry-After + multi-provider overflow Stage-2 extractive compaction + AutoBroker fallback + MaxTokens', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb01-');
  cleanup.add(() => dirs.cleanup());
  const gemini = await startMockGeminiServer([{ mode: 'context_overflow' }, { mode: 'ok', text: 'Gemini recovered on compacted session.' }]);
  cleanup.add(() => gemini.close());
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  const catalogSrv = await startMockCatalogServer(mockLlm);
  cleanup.add(() => catalogSrv.close());
  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: 'Comb01 Retry Compaction Broker' });

  // 1. 429 Retry-After + duplicate call_id buildup across two rounds
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'dup_comb01_call', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: `Round 1 payload ${'x'.repeat(200)}` });
  assert.equal((await sendMsg(host, sid, 'Round 1 inspect')).reason, 'completed');
  const retryBase = mockLlm.requests.length;
  mockLlm.enqueueScript(scriptHttpErrorWithRetryAfter({ status: 429, retryAfter: '1' }));
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'dup_comb01_call', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
  mockLlm.enqueueTurn({ text: `Round 2 payload ${'y'.repeat(200)}` });
  assert.equal((await sendMsg(host, sid, 'Round 2 inspect with 429')).reason, 'completed');
  assert.ok(mockLlm.requests[retryBase + 1].timestampMs - mockLlm.requests[retryBase].timestampMs >= 800, 'F2.1a: Retry-After >= 800ms');

  // 2. Multi-provider overflow + Stage-2 extractive compaction preserving nodes[0]
  const oaStart = mockLlm.requests.length;
  installOverflowScript(mockLlm, 'openai', 'OpenAI compacted after 429.');
  const oaTurn = await sendMsg(host, sid, 'OpenAI overflow turn');
  assert.equal(oaTurn.reason, 'completed');
  assert.match(oaTurn.final_text, /OpenAI compacted after 429/);
  const oaReqs = mockLlm.requests.slice(oaStart).filter((r) => !isSummarizerRequest(r));
  assert.ok(oaReqs.length >= 2 && (oaReqs.at(-1)?.body?.messages || [])[0]?.role === 'system', 'F2.1b: nodes[0] preserved');

  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'anthropic', base_url: mockLlm.anthropicBaseUrl, model: 'claude-sonnet-4-6', api_key: 'sk-ant', activate: true } });
  const antStart = mockLlm.requests.length;
  installOverflowScript(mockLlm, 'anthropic', 'Anthropic compacted cleanly.');
  assert.equal((await sendMsg(host, sid, 'Anthropic overflow turn')).reason, 'completed');
  assert.ok(mockLlm.requests.slice(antStart).filter((r) => !isSummarizerRequest(r)).length >= 2);

  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'gemini', base_url: gemini.openaiBaseUrl, model: 'gemini-2.5-flash', api_key: 'sk-gem', activate: true } });
  const gemTurn = await sendMsg(host, sid, 'Gemini overflow turn');
  assert.equal(gemTurn.reason, 'completed');
  assert.match(gemTurn.final_text, /Gemini recovered on compacted session/);
  assert.ok(gemini.requests.length >= 2);

  // 3. AutoBroker fault fallback composed with MaxTokens prose preservation & truncated tool-call rejection
  assert.equal((await host.json('POST', `${LLM}/catalog/refresh`, { json: { base_url: catalogSrv.catalogUrl } })).provider_count, 2);
  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'openai', api_key: 'sk-auto-1', activate: false } });
  await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'deepseek', api_key: 'sk-auto-2', activate: false } });
  assert.equal((await host.json('POST', `${LLM}/configure`, { json: { provider_id: 'auto', activate: true } })).model_id, 'auto-broker');

  const off1 = mockLlm.requests.length;
  let w1 = false;
  const badJson = scriptAutoBrokerFault({ mode: 'invalid_json' });
  const maxProse = scriptMaxTokensSse({ format: 'openai', text: 'AutoBroker fallback partial text preserved.' });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((rec, res) => (isRouterRequest(rec) ? badJson(rec, res) : !w1 ? ((w1 = true), maxProse(rec, res)) : { text: 'Continuation ok.' }));
  const fault1 = await sendMsg(host, sid, 'AutoBroker invalid JSON + MaxTokens');
  assert.notEqual(fault1.reason, 'error');
  assert.match(fault1.final_text || '', /AutoBroker fallback partial text preserved/);
  const reqs1 = mockLlm.requests.slice(off1);
  assert.ok(reqs1.some(isRouterRequest) && reqs1.some((r) => !isRouterRequest(r) && r.body?.model === 'mock-primary'));

  const off2 = mockLlm.requests.length;
  let truncSent = false;
  const bad500 = scriptAutoBrokerFault({ mode: 'http_500' });
  const truncSse = scriptMaxTokensSse({ format: 'openai', text: 'Truncating write', truncatedToolCall: { id: 'call_comb01_trunc', name: 'write', partialJson: '{"path":"comb01_no_write.txt","content":"cut' } });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((rec, res) => (isRouterRequest(rec) ? bad500(rec, res) : !truncSent ? ((truncSent = true), truncSse(rec, res)) : { text: 'Handled truncated tool call safely.' }));
  const fault2 = await sendMsg(host, sid, 'AutoBroker 500 + truncated write');
  assert.equal(fs.existsSync(path.join(dirs.workspaceDir, 'comb01_no_write.txt')), false);
  const events2 = await getEvents(host, sid, 200);
  assert.equal(findToolResults(events2, 'call_comb01_trunc').filter((r) => !r.is_error).length, 0);
  const reqs2 = mockLlm.requests.slice(off2);
  assert.ok(reqs2.some(isRouterRequest) && reqs2.some((r) => !isRouterRequest(r) && r.body?.model === 'mock-primary'));
  assert.ok((fault2.reason === 'completed' && /Handled truncated tool call safely/.test(fault2.final_text || '')) || /OUTPUT_LIMIT|INCOMPLETE_TOOL_CALL|max_tokens/i.test(JSON.stringify(events2)));
  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'crates/llm/src/broker.rs')), /\bROUTER_TIMEOUT\b|\brouter_timeout\b|Duration::from_secs\s*\(\s*15\s*\)/);
});

test('T3-PCOMB-02: F2.2a-F2.2d mid-turn SIGKILL recovery + lock-releasing durable HITL + sibling concurrency + durable steer + CostBudget', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb02-');
  cleanup.add(() => dirs.cleanup());
  let releaseStall = null;
  cleanup.add(() => releaseStall?.());
  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'workspace_write' } });
  const { session_id: sidA } = await host.createSession({ title: 'Comb02 Primary' });
  const { session_id: sidB } = await host.createSession({ title: 'Comb02 Sibling' });

  // 1. Mid-turn SIGKILL
  const opId = 'op_pcomb02_kill';
  const chunkReached = new Promise((resolve) => {
    mockLlm.enqueueTurn({ text: ['chunk-0-', 'chunk-1-stalled'], beforeChunk: async (idx) => { if (idx === 1) { resolve(); await new Promise((r) => { releaseStall = r; }); } } });
  });
  const inflight = host.request('POST', `${AGENT}/sessions/${sidA}/messages`, { json: { operation_id: opId, message: 'Long turn before SIGKILL' }, timeoutMs: 10_000 }).catch(() => null);
  await chunkReached;
  const exitWait = waitForProcessExit(host.child, 5_000, 'SIGKILL pcomb02 exit');
  host.child.kill('SIGKILL');
  releaseStall?.();
  await exitWait;
  await inflight;

  // 2. Restart #1 + Resume into durable HITL awaiting_human + sibling concurrency + durable steer
  const host2 = await restartDesktop(dirs, mockLlm, cleanup);
  const receipt = await host2.json('GET', `${AGENT}/operations/${opId}`, { query: { session_id: sidA } });
  assert.equal(receipt.status, 'unknown');
  assert.ok(receipt.revision !== undefined && receipt.revision !== null);
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_pcomb02_hitl', name: 'bash', arguments: { command: 'printf comb02-hitl-ok > comb02_hitl.txt' } }], usage: { prompt_tokens: 140, completion_tokens: 35 } });
  assert.equal((await host2.request('POST', `${AGENT}/operations/${opId}/review?action=resume`, { json: { session_id: sidA, request_id: 'req_pcomb02_resume', expected_revision: receipt.revision } })).status, 200);
  const [pending] = await waitForPendingApproval(host2, sidA);
  assert.equal(pending?.call_id, 'call_pcomb02_hitl');
  await waitUntil(async () => ((await host2.json('GET', `${AGENT}/sessions/${sidA}`)).last_turn_end_reason === 'awaiting_human' ? true : null), { timeoutMs: 10_000, intervalMs: 50, label: 'sidA awaiting_human' });

  mockLlm.enqueueTurn({ text: 'Sibling B unobstructed.' });
  assert.equal((await sendMsg(host2, sidB, 'Run sibling B')).reason, 'completed');
  await host2.json('POST', `${AGENT}/sessions/${sidA}/steer`, { json: { message: 'PCOMB02_DURABLE_STEER' } });

  // 3. Restart #2 + Approve + Drain steer + Usage & CostBudget contracts
  await host2.stop({ keepDirs: true });
  const host3 = await restartDesktop(dirs, mockLlm, cleanup);
  assert.ok((await host3.json('GET', `${AGENT}/sessions/${sidA}/approvals`)).some((a) => a.call_id === 'call_pcomb02_hitl'));
  const preSnap = await host3.json('GET', `${AGENT}/sessions/${sidA}`);
  assert.ok((preSnap.pending_inbox_next_turn || 0) + (preSnap.pending_inbox_next_step || 0) >= 1);

  const reqIdx = mockLlm.requests.length;
  mockLlm.enqueueTurn({ text: 'Approved and steer drained.', usage: { prompt_tokens: 180, completion_tokens: 30 } });
  mockLlm.setDefaultTurn({ text: 'Steer follow-up complete.' });
  assert.equal((await host3.json('POST', `${AGENT}/sessions/${sidA}/approvals/call_pcomb02_hitl`, { json: { decision: 'approve_once' } })).reason, 'completed');
  assert.equal(await fsp.readFile(path.join(dirs.workspaceDir, 'comb02_hitl.txt'), 'utf8'), 'comb02-hitl-ok');
  assert.equal(JSON.stringify(await getEvents(host3, sidA, 150)).includes('PCOMB02_DURABLE_STEER') || JSON.stringify(mockLlm.requests.slice(reqIdx)).includes('PCOMB02_DURABLE_STEER'), true);
  const finalSnap = await host3.json('GET', `${AGENT}/sessions/${sidA}`);
  assert.ok((finalSnap.total_usage?.input_tokens || finalSnap.total_usage?.prompt_tokens || 0) > 0);
  const doomSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/core/src/agent/doom_loop.rs'));
  assert.match(doomSrc, /\bmax_cost_micros\b/);
  assert.match(doomSrc, /\bmax_wall_ms\b/);
  assert.match(readRustNonTestDir(path.join(REPO_ROOT, 'crates/storage-pg/src')).combined, /PgDurableInboxAdapter|durable_inbox/);
});

test('T3-PCOMB-03: F2.3a-F2.4e EventJournal + SessionMetaCache + subagent/TeamTaskBoard + MCP killpg + Workflow/Schedule RRule + PTC + SIGTERM drain', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb03-');
  cleanup.add(() => dirs.cleanup());
  const pidFile = path.join(dirs.rootDir, 'comb03_gc.pid');
  const trackedPids = new Set();
  const readPids = () => (!fs.existsSync(pidFile) ? [] : fs.readFileSync(pidFile, 'utf8').split(/\r?\n/).map((l) => Number.parseInt(l.trim(), 10)).filter((n) => Number.isInteger(n) && n > 1));
  cleanup.add(() => { for (const pid of new Set([...trackedPids, ...readPids()])) { try { process.kill(pid, 'SIGKILL'); } catch { /* dead */ } } });

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'subagent-team', 'mcp', 'workflows', 'orchestration', 'ptc-wasm'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  await host.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });

  // 1. MCP setpgid/killpg cleanup across reload and DELETE
  const mcpScript = path.join(dirs.rootDir, 'mcp_comb03.mjs');
  await fsp.writeFile(mcpScript, `import { spawn } from 'node:child_process';\nimport fs from 'node:fs';\nimport readline from 'node:readline';\nconst s = spawn('sleep', ['120'], { stdio: 'ignore' });\nfs.appendFileSync(${JSON.stringify(pidFile)}, String(s.pid) + '\\n');\nreadline.createInterface({ input: process.stdin }).on('line', (l) => {\n  let m; try { m = JSON.parse(l); } catch { return; }\n  if (m.method === 'initialize') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: '2025-03-26', capabilities: { tools: {} }, serverInfo: { name: 'c03', version: '1.0.0' } } }) + '\\n');\n  else if (m.method === 'tools/list') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: { tools: [{ name: 'c03_ping', description: 'ping', inputSchema: { type: 'object', properties: {} } }] } }) + '\\n');\n});\n`);
  const waitDead = (pid, label) => waitUntil(() => { try { process.kill(pid, 0); return false; } catch (e) { return e.code === 'ESRCH'; } }, { timeoutMs: 5_000, label });
  await host.json('POST', '/api/v1/p/agistack.mcp/servers', { json: { name: 'comb03-mcp', transport: 'stdio', command: process.execPath, args: [mcpScript] } });
  await waitUntil(() => readPids().length >= 1, { timeoutMs: 5_000, label: 'comb03 pid1' });
  const pid1 = readPids()[0];
  trackedPids.add(pid1);
  await host.json('POST', '/api/v1/p/agistack.mcp/servers/comb03-mcp/reload', { json: {} });
  await waitDead(pid1, 'comb03 pid1 killpg');
  await waitUntil(() => readPids().length >= 2, { timeoutMs: 5_000, label: 'comb03 pid2' });
  const pid2 = readPids()[1];
  trackedPids.add(pid2);
  assert.notEqual(pid2, pid1);
  await host.json('DELETE', '/api/v1/p/agistack.mcp/servers/comb03-mcp');
  await waitDead(pid2, 'comb03 pid2 killpg');

  // 2. TeamTaskBoard + Subagent + PTC early epoch interrupt + EventJournal + SessionMetaCache
  const { session_id: sid } = await host.createSession({ title: 'Comb03 Runtime' });
  let step = 0;
  let capturedChildId = null;
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((rec) => {
    const msgs = Array.isArray(rec.body?.messages) ? rec.body.messages : [];
    if (msgs.some((m) => m.role === 'user' && msgText(m).includes('Comb03 child task'))) return { text: 'Comb03 child finished.' };
    if (!capturedChildId) for (const m of msgs) { if (m.role === 'tool') { const id = extractChildId(msgText(m)); if (id) { capturedChildId = id; break; } } }
    step += 1;
    if (step === 1) return { toolCalls: [{ id: 'c03_task', name: 'team_task_create', arguments: { subject: 'Comb03 Board Task', description: 'Shared board' } }] };
    if (step === 2) return { toolCalls: [{ id: 'c03_spawn', name: 'spawn_subagent', arguments: { prompt: 'Comb03 child task', wait: false, role: 'worker' } }] };
    if (step === 3) return { toolCalls: [{ id: 'c03_ptc', name: 'run_code', arguments: { source: 'while (true) {}', allowed_tools: [] } }] };
    if (step === 4) return { toolCalls: [{ id: 'c03_list', name: 'list_subagents', arguments: {} }] };
    return { text: 'Combined runtime turn done.' };
  });

  const t0 = Date.now();
  const [turn, sessionsList] = await Promise.all([sendMsg(host, sid, 'Run team, subagent, and PTC'), host.json('GET', `${AGENT}/sessions`)]);
  assert.ok(Array.isArray(sessionsList) && turn.reason === 'completed' && Date.now() - t0 < 20_000);
  const events = await getEvents(host, sid, 200);
  for (let i = 1; i < events.length; i += 1) assert.ok(events[i].seq > events[i - 1].seq);
  const spawnRes = findToolResults(events, 'c03_spawn')[0];
  assert.ok(spawnRes && !spawnRes.is_error && capturedChildId);
  const listSubRes = findToolResults(events, 'c03_list')[0];
  assert.ok(listSubRes && !listSubRes.is_error && extractToolResultText(listSubRes).includes(capturedChildId));
  const infRes = findToolResults(events, 'c03_ptc')[0];
  assert.ok(infRes && infRes.is_error === true);
  assert.equal(/requires non-empty 'source'|additionalProperties/i.test(extractToolResultText(infRes)), false);
  assert.match(extractToolResultText(infRes), /PTC_FUEL_EXHAUSTED|PTC_TIMEOUT|fuel|timeout|interrupt|epoch|limit|budget/i);

  await host.json('PUT', `${AGENT}/sessions/${sid}/title`, { json: { title: 'Comb03 Renamed' } });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn({ text: 'Post-rename WS frame ok.' });
  assert.ok((await sendWsTurnAndWait(host, { sessionId: sid, message: 'Post-rename stream' })).some((f) => JSON.stringify(f).includes('Post-rename WS frame ok')));

  // 3. Detached Workflow + Schedule RRule + Restart persistence + SIGTERM drain
  await host.json('POST', `${WF}/workflows`, { json: { id: 'wf-comb03', name: 'Comb03 WF', description: 'Detached wf', steps: [{ id: 's1', kind: 'agent_prompt', prompt: 'Step 1' }, { id: 's2', kind: 'approval_gate', prompt: 'Gate' }] } });
  mockLlm.enqueueTurn({ text: 'Step 1 done.' });
  const run = await host.json('POST', `${WF}/workflows/wf-comb03/run`, { json: {} });
  const runsRaw = await host.json('GET', `${WF}/runs`);
  assert.ok((Array.isArray(runsRaw) ? runsRaw : runsRaw?.runs || []).some((r) => r.run_id === run.run_id));
  assert.equal((await host.request('POST', `${WF}/runs/${run.run_id}/cancel`, { json: {} })).status, 200);
  const rr = await host.json('POST', `${ORCH}/schedules`, { json: { title: 'Comb03 RRule', prompt: 'Ping', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [1], time: '09:00', time_zone: 'UTC' } } });
  assert.ok(rr.id);

  await host.stop({ keepDirs: true });
  const restarted = await restartDesktop(dirs, mockLlm, cleanup);
  assert.ok((await restarted.json('GET', `${ORCH}/schedules`)).some((s) => s.id === rr.id));
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn({ text: 'Post-restart subagents verified.' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'c03_post_list', name: 'list_subagents', arguments: {} }] });
  mockLlm.enqueueTurn({ text: 'Post-restart subagents verified.' });
  await sendMsg(restarted, sid, 'Check subagents after restart');
  const postList = findToolResults(await getEvents(restarted, sid, 250), 'c03_post_list')[0];
  assert.ok(postList && !postList.is_error && extractToolResultText(postList).includes(capturedChildId));

  assert.match(readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.agent-runtime/backend/src/plugin/wire.rs')), /SessionMetaCache/);
  assert.match(readRustNonTestDir(path.join(REPO_ROOT, 'apps/host/src')).combined, /evict_idle_slots/);
  const coreSrc = readRustNonTestDir(path.join(REPO_ROOT, 'crates/core/src')).combined;
  assert.ok(/\bevents_since\b/.test(coreSrc) && /\bevent_count\b/.test(coreSrc));
  const openWs = await connectTicketWs(`${restarted.wsUrl}/api/v1/ws?ticket=${encodeURIComponent((await restarted.issueWsTicket()).ticket)}`);
  cleanup.add(() => openWs.close());
  const exitWait = waitForProcessExit(restarted.child, 10_000, 'comb03 SIGTERM drain');
  restarted.child.kill('SIGTERM');
  assert.equal((await exitWait).code, 0);
});

test('T3-PCOMB-04: Decision #3 F1.4a-F1.4d + F3.1a-F3.2d multi-replica PG+S3, stateless WS ticket, cloud-edge tunnel reconnect, TaskWireFrame/WaitingApproval and SSRF', async (t) => {
  const staticCheck = auditCloudPgAndSandboxContracts(REPO_ROOT);
  assert.equal(staticCheck.ok, true, `Cloud PG/Sandbox audit failed:\n${staticCheck.failures.join('\n')}`);
  const hasPgMinio = Boolean(process.env.TEST_DATABASE_URL && process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT && process.env.AGISTACK_MINIO_FIXTURE_ACCESS && process.env.AGISTACK_MINIO_FIXTURE_SECRET);
  const pgEnv = hasPgMinio ? pgFixture() : undefined;
  const sharedSecretKey = randomSecret(32);

  const cleanup = registerCleanup(t);
  const deskDirs = await createEphemeralDirs('agistack-pcomb04-desk-');
  cleanup.add(() => deskDirs.cleanup());
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());
  const { host: cloudHost, adminAuth: cloudAdminAuth, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud', plugins: ['llm-router', 'agent-runtime', 'cloud-edge'],
    withMockLlm: false, env: pgEnv, hostOpts: { secretKey: sharedSecretKey }, kit: sharedKit, cleanup,
  });
  await selectLocalEcho(cloudHost, cloudAdminAuth);
  const { host: deskHost } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'agent-runtime', 'cloud-edge'],
    dataDir: deskDirs.dataDir, workspaceDir: deskDirs.workspaceDir, kit: sharedKit, cleanup,
  });

  // 1. Stateless WS ticket anti-replay (cross-replica when PG+MinIO configured)
  const { ticket } = await cloudHost.issueWsTicket(cloudAdminAuth);
  if (hasPgMinio) {
    const replicaB = await startHost({ profile: 'cloud', env: pgEnv, secretKey: sharedSecretKey, bootstrapAdminEmail: adminEmail, bootstrapAdminPassword: adminPassword });
    cleanup.add(() => replicaB.stop());
    const wsB = await connectTicketWs(`${replicaB.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
    cleanup.add(() => wsB.close());
  } else {
    const wsA = await connectTicketWs(`${cloudHost.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`);
    cleanup.add(() => wsA.close());
  }
  assert.equal((await connectRawWsExpectRejection(`${cloudHost.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}`)).status, 401);

  // 2. Cloud outbound connect block + Desktop SSRF net-guard + no local_desktop escalation
  assert.equal((await cloudHost.request('POST', `${EDGE}/cloud/connect`, { auth: cloudAdminAuth, json: { cloud_url: canary.url, token: 'tok' } })).status, 403);
  assert.equal(canary.getHitCount(), 0);
  const deskSsrf = await deskHost.request('POST', `${EDGE}/cloud/connect`, { json: { cloud_url: 'http://169.254.169.254/latest/meta-data/', token: 'tok' } });
  assert.ok(deskSsrf.status === 400 || deskSsrf.status === 403);
  assert.equal(/PrincipalContext::local_desktop\s*\(/.test(readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/backend/src')).combined), false);

  // 3. Decoupled Desktop <-> Cloud tunnel + canonical WS turn proxy + restart auto-reconnect
  await deskHost.json('POST', `${EDGE}/cloud/connect`, { json: { cloud_url: cloudHost.url, token: cloudAdminAuth.bearer, device_name: 'Comb04 Laptop' } });
  await waitUntil(async () => { const st = await deskHost.json('GET', `${EDGE}/cloud/status`); return st.connected && st.tunnel_state === 'connected' ? st : null; }, { timeoutMs: 10_000, intervalMs: 50, label: 'comb04 connected' });
  const { session_id: sid } = await deskHost.createSession({ title: 'Comb04 Cloud Proxy' });
  await deskHost.json('PUT', `${EDGE}/sessions/${sid}/target`, { json: { mode: 'cloud' } });
  const frames = await sendWsTurnAndWait(deskHost, { sessionId: sid, message: 'PCOMB04_EDGE_PROXY' });
  assert.ok(frames.filter((f) => f.wire === 'stream_frame' && f.frame?.frame === 'text_delta').map((f) => f.frame.text || '').join('').includes('PCOMB04_EDGE_PROXY'));
  const remoteSess = ((await cloudHost.json('GET', `${AGENT}/sessions`, { auth: cloudAdminAuth })) || []).find((s) => typeof s?.session_id === 'string' && s.session_id.startsWith('cloud-'));
  assert.ok(remoteSess && JSON.stringify(await getEvents(cloudHost, remoteSess.session_id, 50, cloudAdminAuth)).includes('PCOMB04_EDGE_PROXY'));

  await deskHost.stop({ keepDirs: true });
  const desk2 = await restartDesktop(deskDirs, null, cleanup);
  assert.deepEqual((await desk2.json('GET', `${EDGE}/sessions/${sid}/target`)).target, { mode: 'cloud' });
  await waitUntil(async () => { const st = await desk2.json('GET', `${EDGE}/cloud/status`); return st.connected && st.cloud_url === cloudHost.url ? st : null; }, { timeoutMs: 10_000, intervalMs: 50, label: 'comb04 auto-reconnect' });

  // 4. Zombie tunnel replacement + TaskWireFrame/WaitingApproval + /sync/status + hybrid tool bridge
  const tunnelUrl = `${cloudHost.wsUrl}${EDGE}/ws/device-tunnel`;
  const hello = { type: 'device_hello', device_id: 'dev-comb04-tunnel', device_name: 'Comb04 Sim', kind: 'desktop', platform: process.platform, arch: process.arch, app_version: '0.3.0', capabilities: ['local_agent', 'cua', 'browser', 'lsp'], workspaces: ['/tmp/comb04'] };
  const ws1 = await connectRawWs(tunnelUrl, { headers: cloudHost.authHeaders(cloudAdminAuth) });
  cleanup.add(() => ws1.close());
  ws1.sendJson(hello);
  await ws1.waitForJson((f) => f.type === 'hello_ack');
  const ws2 = await connectRawWs(tunnelUrl, { headers: cloudHost.authHeaders(cloudAdminAuth) });
  cleanup.add(() => ws2.close());
  ws2.sendJson(hello);
  await ws2.waitForJson((f) => f.type === 'hello_ack');
  await waitUntil(() => ws1.isClosed(), { timeoutMs: 5_000, label: 'comb04 zombie ws1 close' });

  const task = await cloudHost.json('POST', `${EDGE}/tasks`, { auth: cloudAdminAuth, json: { device_id: 'dev-comb04-tunnel', prompt: 'Comb04 task', workspace_hint: '/tmp/comb04', timeout_ms: 15_000 } });
  const disp = await ws2.waitForJson((f) => f.type === 'task_dispatch' && f.task_id === task.task_id);
  assert.ok(disp.workspace_hint === '/tmp/comb04' && disp.timeout_ms === 15_000);
  ws2.sendJson({ type: 'task_ack', task_id: task.task_id, remote_session_id: 'remote-c04' });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.stream_frame', payload: { wire: 'stream_frame', session_id: 'remote-c04', frame: { frame: 'text_delta', turn: 1, step: 1, text: 'streaming' } } });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.projection', payload: { wire: 'projection', session_id: 'remote-c04', snapshot: { plugin_projections: {}, session_id: 'remote-c04', event_count: 2, active_surface_count: 2, current_turn: 1, total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 }, tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0, pending_hitl_calls: ['call_comb04_hitl'], last_turn_end_reason: 'awaiting_human' } } });
  ws2.sendJson({ type: 'task_wire_frame', task_id: task.task_id, topic: 'wire.session_event', payload: { wire: 'session_event', session_id: 'remote-c04', event: { seq: 1, timestamp_ms: Date.now(), event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } } } });
  await waitUntil(async () => ((await cloudHost.json('GET', `${EDGE}/tasks/${task.task_id}`, { auth: cloudAdminAuth })).status === 'waiting_approval' ? true : null), { timeoutMs: 5_000, intervalMs: 50, label: 'comb04 waiting_approval' });
  assert.equal((await cloudHost.request('POST', `${EDGE}/tasks/${task.task_id}/approve`, { auth: cloudAdminAuth, json: { call_id: 'call_comb04_hitl', decision: 'approve_once' } })).status, 200);
  await ws2.waitForJson((f) => f.type === 'task_approval_resolve' && f.task_id === task.task_id && f.call_id === 'call_comb04_hitl');
  ws2.sendJson({ type: 'task_completed', task_id: task.task_id, final_text: 'comb04-done' });
  await waitUntil(async () => ((await cloudHost.json('GET', `${EDGE}/tasks/${task.task_id}`, { auth: cloudAdminAuth })).status === 'completed' ? true : null));
  assert.equal((await cloudHost.request('GET', `${EDGE}/sync/status`, { auth: cloudAdminAuth })).status, 200);
  const ceContracts = readRustNonTestFile(path.join(REPO_ROOT, 'plugins/agistack.cloud-edge/contracts/src/lib.rs'));
  assert.ok(/\bToolInvokeRequest\b/.test(ceContracts) && /\bToolInvokeResult\b/.test(ceContracts));
});

test('T3-PCOMB-05: Decision #4 F1.5a-F1.5d + F1.6b + F3.2e CubeSandbox->Docker fallback, Execution non-degradation, Cloud Strict policy and sandbox-local isolation', async (t) => {
  const cleanup = registerCleanup(t);
  const cloudDirs = await createEphemeralDirs('agistack-pcomb05-cloud-');
  const deskDirs = await createEphemeralDirs('agistack-pcomb05-desk-');
  cleanup.add(() => cloudDirs.cleanup());
  cleanup.add(() => deskDirs.cleanup());
  const cubeMock = await startMockCubeSandboxServer({ mode: 'healthy' });
  cleanup.add(() => cubeMock.close());
  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());
  const cloudSecretKey = randomSecret(32);

  // 1. Cloud Strict NetworkPolicy + CORS + cloud-sandbox defaults, SSRF gate & /configure restart persistence
  const { host: cloudHost, adminAuth: cloudAdminAuth, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud', plugins: ['cloud-sandbox'], env: { AGISTACK_CORS_ORIGINS: 'https://sandbox.agistack.example' },
    hostOpts: { secretKey: cloudSecretKey }, dataDir: cloudDirs.dataDir, workspaceDir: cloudDirs.workspaceDir, kit: sharedKit, cleanup,
  });
  assert.equal((await cloudHost.json('GET', '/api/v1/security/network-policy', { auth: cloudAdminAuth })).policy?.mode, 'strict');
  assert.equal((await cloudHost.request('OPTIONS', '/health', { auth: 'none', headers: { Origin: 'https://sandbox.agistack.example', 'Access-Control-Request-Method': 'GET' } })).headers.get('access-control-allow-origin'), 'https://sandbox.agistack.example');
  const initSt = await cloudHost.json('GET', `${SBX}/status`, { auth: cloudAdminAuth });
  assert.ok(initSt.active_provider === 'cubesandbox' && initSt.effective_provider === 'cubesandbox' && initSt.fallback_provider === 'docker' && initSt.fallback_enabled === true && initSt.degraded === false);
  assert.equal((await cloudHost.request('POST', `${SBX}/configure`, { auth: cloudAdminAuth, json: { fallback_provider: 'os_local' } })).status, 400);
  assert.equal((await cloudHost.request('POST', `${SBX}/configure`, { auth: cloudAdminAuth, json: { cubesandbox_api_url: 'http://169.254.169.254/latest/' } })).status, 400);
  assert.equal((await cloudHost.json('POST', `${SBX}/configure`, { auth: cloudAdminAuth, json: { active_provider: 'cubesandbox', cubesandbox_api_url: cubeMock.url, cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp, cubesandbox_proxy_port: cubeMock.proxyPort, idle_timeout_secs: 450 } })).ok, true);
  assert.equal((await cloudHost.json('POST', `${SBX}/test`, { auth: cloudAdminAuth, json: {} })).healthy, false);
  assert.equal(cubeMock.requests.length, 0);
  await allowLoopbackNetworkPolicy(cloudHost, cloudAdminAuth);
  assert.equal((await cloudHost.json('POST', `${SBX}/test`, { auth: cloudAdminAuth, json: {} })).healthy, true);
  assert.equal(cubeMock.requests.some((r) => r.method === 'GET' && r.path === '/sandboxes'), true);

  await cloudHost.stop({ keepDirs: true });
  const cloud2 = await startHost({ profile: 'cloud', dataDir: cloudDirs.dataDir, workspaceDir: cloudDirs.workspaceDir, secretKey: cloudSecretKey, bootstrapAdminEmail: adminEmail, bootstrapAdminPassword: adminPassword });
  cleanup.add(() => cloud2.stop({ keepDirs: true }));
  const afterSt = await cloud2.json('GET', `${SBX}/status`, { auth: { bearer: (await cloud2.login({ email: adminEmail, password: adminPassword })).json.token } });
  assert.ok(afterSt.cubesandbox_api_url === cubeMock.url && afterSt.idle_timeout_secs === 450);

  // 2. Desktop live Execution non-degradation -> 503 Docker fallback (+ SSE) -> toggle off -> sandbox-local isolation
  const fakeHome = path.join(deskDirs.rootDir, 'home');
  for (const sub of ['.ssh', '.aws', '.gnupg']) await fsp.mkdir(path.join(fakeHome, sub), { recursive: true });
  await fsp.mkdir(path.join(deskDirs.dataDir, 'credential-vault'), { recursive: true });
  const canaries = [
    [path.join(fakeHome, '.ssh', 'id_rsa'), 'COMB05_SSH_SECRET'],
    [path.join(fakeHome, '.aws', 'credentials'), 'COMB05_AWS_SECRET'],
    [path.join(fakeHome, '.gnupg', 'secring.gpg'), 'COMB05_GPG_SECRET'],
    [path.join(deskDirs.dataDir, 'credential-vault', 'vault.key'), 'COMB05_VAULT_SECRET'],
  ];
  for (const [p, tok] of canaries) await fsp.writeFile(p, tok, 'utf8');
  await fsp.writeFile(path.join(deskDirs.workspaceDir, 'allowed_comb05.txt'), 'WORKSPACE_COMB05_OK', 'utf8');

  const { host: deskHost, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime', 'cloud-sandbox'],
    withMockLlm: true, dataDir: deskDirs.dataDir, workspaceDir: deskDirs.workspaceDir, env: { HOME: fakeHome }, kit: sharedKit, cleanup,
  });
  await deskHost.json('PUT', `${AGENT}/permissions`, { json: { preset: 'full_access' } });
  await deskHost.json('POST', `${SBX}/configure`, { json: { active_provider: 'cubesandbox', cubesandbox_api_url: cubeMock.url, cubesandbox_proxy_node_ip: cubeMock.proxyNodeIp, cubesandbox_proxy_port: cubeMock.proxyPort } });

  cubeMock.setMode('execution_error');
  const { session_id: sid1 } = await deskHost.createSession({ title: 'Comb05 Exec Err' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'c05_exec', name: 'bash', arguments: { command: 'echo exec_err' } }] });
  mockLlm.enqueueTurn({ text: 'Exec error done.' });
  await sendMsg(deskHost, sid1, 'Run exec error');
  assert.equal(cubeMock.requests.some((r) => r.method === 'POST' && r.path.includes('process.Process/Start')), true);
  const stExec = await deskHost.json('GET', `${SBX}/status`);
  assert.ok(stExec.degraded === false && stExec.effective_provider === 'cubesandbox');

  cubeMock.setMode('unavailable_503');
  const degSse = await openSseChecked(`${deskHost.url}/api/v1/events/stream?topics=sandbox.provider.degraded`, deskHost.authHeaders(), cleanup, 200);
  const sentinel503 = path.join(deskDirs.workspaceDir, 'comb05_no_local_503');
  const { session_id: sid2 } = await deskHost.createSession({ title: 'Comb05 503 Fallback' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'c05_503', name: 'bash', arguments: { command: `touch ${sentinel503} && echo fb` } }] });
  mockLlm.enqueueTurn({ text: '503 fallback done.' });
  await sendMsg(deskHost, sid2, 'Run 503 fallback');
  assert.equal(fs.existsSync(sentinel503), false, 'Decision #4: must NEVER fall back to os_local');
  const st503 = await deskHost.json('GET', `${SBX}/status`);
  assert.ok(st503.active_provider === 'cubesandbox' && st503.effective_provider === 'docker' && st503.degraded === true && typeof st503.fallback_reason === 'string' && st503.fallback_reason.length > 0);
  await degSse.waitForEvent((ev) => ev.json?.topic === 'sandbox.provider.degraded', 5_000);

  await deskHost.json('POST', '/api/v1/plugins/agistack.cloud-sandbox/toggle', { json: { enabled: false } });
  const { session_id: sid3 } = await deskHost.createSession({ title: 'Comb05 Local Isolation' });
  const probeCmd = `cat allowed_comb05.txt; cat ${canaries.map(([p]) => `"${p}"`).join(' ')} 2>&1 || true; (curl -sS --max-time 2 "${canary.url}" || node -e "fetch('${canary.url}').catch(()=>{})") 2>&1 || true`;
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'c05_local', name: 'bash', arguments: { command: probeCmd } }] });
  mockLlm.enqueueTurn({ text: 'Local probe done.' });
  await sendMsg(deskHost, sid3, 'Run sandbox-local probe');
  const localEvs = await getEvents(deskHost, sid3, 100);
  assert.ok(extractToolResultText(findToolResults(localEvs, 'c05_local')[0]).includes('WORKSPACE_COMB05_OK'));
  for (const [, tok] of canaries) assert.equal(JSON.stringify(localEvs).includes(tok), false, `F3.2e: leaked ${tok}`);
  assert.equal(canary.getHitCount(), 0);
  assert.deepEqual(auditCloudPgAndSandboxContracts(REPO_ROOT).failures.filter((f) => f.includes('F1.5c') || f.includes('F3.2e')), []);
  const dockerSrc = Object.entries(readRustNonTestDir(path.join(REPO_ROOT, 'crates/sandbox-provider/src')).byFile).filter(([f]) => /(?:^|\/)docker/.test(f)).map(([, v]) => v.stripped).join('\n');
  assert.ok(!dockerSrc.includes('AGISTACK_B64') && !/Command::new\s*\(\s*"docker"\s*\)/.test(dockerSrc));
});

test('T3-PCOMB-06: F1.1a-F1.3b + F1.6a multi-tenant SSE demotion, admin RBAC, WS Error scoping, 256-lease quota/reclaim, >100 task queue and unified lock', async (t) => {
  assert.deepEqual(auditPhase4ManifestAndRouting(REPO_ROOT).failures.filter((f) => f.includes('F1.6a')), []);
  assert.notEqual((await startHostExpectFailure({ profile: 'desktop', ipcSecret: '', env: { AGISTACK_IPC_SECRET: '' } })).exitCode, 0);

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-pcomb06-');
  cleanup.add(() => dirs.cleanup());
  const { host, adminAuth, adminLogin, adminEmail, adminPassword } = await ensureHostWithPlugins(t, {
    profile: 'cloud', plugins: ['llm-router', 'agent-runtime', 'mcp', 'rightbar'],
    withMockLlm: false, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });
  await selectLocalEcho(host, adminAuth);

  // 1. Unified .agistack-data.lock across desktop and headless profiles
  assert.equal(fs.existsSync(path.join(dirs.dataDir, '.agistack-data.lock')), true);
  const deskLock = await startHostExpectFailure({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, keepDirsOnFailure: true });
  assert.ok(deskLock.exitCode !== 0 && /lock|in use|another/i.test(`${deskLock.stderr}\n${deskLock.stdout}`));
  const headLock = spawnSync(assertBinaryExists('host'), ['--profile', 'headless', '--data-dir', dirs.dataDir, '--workspace', dirs.workspaceDir, '--prompt', 'ping'], { encoding: 'utf8', timeout: 10_000 });
  assert.ok(headLock.status !== 0 && /lock|in use|another/i.test(`${headLock.stderr}\n${headLock.stdout}`));

  // 2. Multi-tenant SSE demotion + admin catalog RBAC + WS Error scoping
  const tenantA = await provisionTenantActors(host, adminAuth, { tenantId: 't-comb06-a', tenantName: 'Comb06 A' });
  const tenantB = await provisionTenantActors(host, adminAuth, { tenantId: 't-comb06-b', tenantName: 'Comb06 B' });
  const admin2 = await host.createUser({ email: 'admin2@t-comb06-a.test', display_name: 'Admin2', password: 'Pass_admin2_2026!', tenant_id: 't-comb06-a', role: 'admin' }, adminAuth);
  const admin2Auth = { bearer: (await host.login({ email: 'admin2@t-comb06-a.test', password: 'Pass_admin2_2026!', tenant_id: 't-comb06-a' })).json.token };
  await host.createUser({ email: 'quota5@t-comb06-a.test', display_name: 'Quota5', password: 'Pass_quota5_2026!', tenant_id: 't-comb06-a', role: 'member' }, adminAuth);
  const quota5Auth = { bearer: (await host.login({ email: 'quota5@t-comb06-a.test', password: 'Pass_quota5_2026!', tenant_id: 't-comb06-a' })).json.token };

  for (const role of ['member', 'viewer']) {
    for (const route of ['/api/v1/permissions/catalog', '/api/v1/events/catalog', '/api/v1/routes', '/api/v1/permissions/audit?limit=20', '/api/v1/events/log?limit=20']) {
      assert.equal((await host.request('GET', route, { auth: tenantA[role].auth })).status, 403);
    }
    for (const topic of ['*', 'wire.*']) await openSseChecked(`${host.url}/api/v1/events/stream?topics=${encodeURIComponent(topic)}`, host.authHeaders(tenantA[role].auth), cleanup, 403);
  }
  await openSseChecked(`${host.url}/api/v1/events/stream?topics=wire.*`, host.authHeaders(admin2Auth), cleanup, 403);
  const demoteSse = await openSseChecked(`${host.url}/api/v1/events/stream?topics=comb06.demote`, host.authHeaders(admin2Auth), cleanup, 200);

  const { session_id: sidA } = await host.createSession({ title: 'Comb06 A' }, tenantA.member.auth);
  const { session_id: sidB } = await host.createSession({ title: 'Comb06 B' }, tenantB.owner.auth);
  const wsA = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent((await host.issueWsTicket(tenantA.member.auth)).ticket)}`);
  const wsB = await connectTicketWs(`${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent((await host.issueWsTicket(tenantB.owner.auth)).ticket)}`);
  cleanup.add(() => wsA.close());
  cleanup.add(() => wsB.close());
  wsA.sendJson({ type: 'subscribe', session_id: sidA });
  wsB.sendJson({ type: 'subscribe', session_id: sidB });
  await wsA.waitForJson((f) => f.wire === 'projection' && f.session_id === sidA);
  await wsB.waitForJson((f) => f.wire === 'projection' && f.session_id === sidB);

  assert.equal((await sendMsg(host, sidA, 'COMB06_ECHO', {}, tenantA.member.auth)).reason, 'completed');
  const tenantASuper = await loginSuperadminInTenant(host, adminAuth, adminLogin, { tenantId: 't-comb06-a', email: adminEmail, password: adminPassword });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'wire.error', payload: { wire: 'error', session_id: sidA, message: 'COMB06_SCOPED_ERR' } } });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'wire.error', payload: { wire: 'error', session_id: null, message: 'COMB06_UNSCOPED_ERR' } } });
  await wsA.waitForJson((f) => f.wire === 'error' && f.session_id === sidA && f.message === 'COMB06_SCOPED_ERR');
  await sleep(250);
  assert.deepEqual(wsB.jsonFrames.filter((f) => f.wire === 'error'), []);
  assert.equal(wsA.jsonFrames.some((f) => JSON.stringify(f).includes('COMB06_UNSCOPED_ERR')), false);

  await host.json('POST', '/api/v1/tenants/t-comb06-a/members', { auth: adminAuth, json: { user_id: admin2.user.id, role: 'viewer' } });
  await host.json('POST', '/api/v1/events/publish', { auth: tenantASuper, json: { topic: 'comb06.demote', payload: { marker: 'AFTER_DEMOTE' } } });
  await assert.rejects(() => demoteSse.waitForEvent(() => false, 5_000), /SSE stream closed/);
  assert.equal(demoteSse.events.some((e) => JSON.stringify(e).includes('AFTER_DEMOTE')), false);
  assert.equal((await host.request('GET', '/api/v1/auth/me', { auth: admin2Auth })).status, 401);

  // 3. 256-lease per-tenant quota & /reclaim RBAC
  const view = ((await host.json('GET', '/api/v1/ui/assembly', { auth: tenantA.member.auth })).views || []).find((v) => v.module_url);
  assert.ok(view, 'Expected active UI view with module_url');
  for (const [tag, auth, count] of [['owner', tenantA.owner.auth, 60], ['admin', tenantA.admin.auth, 60], ['member', tenantA.member.auth, 60], ['viewer', tenantA.viewer.auth, 60], ['q5', quota5Auth, 16]]) {
    for (let i = 0; i < count; i += 1) assert.equal((await host.request('POST', '/api/v1/ui/leases', { auth, json: { plugin_id: view.plugin_id, scope: `c06-${tag}-${i}`, entry: view.module_url } })).status, 200);
  }
  assert.equal((await host.request('POST', '/api/v1/ui/leases', { auth: quota5Auth, json: { plugin_id: view.plugin_id, scope: 'c06-overflow', entry: view.module_url } })).status, 429);
  assert.equal((await host.request('POST', '/api/v1/ui/leases', { auth: tenantB.member.auth, json: { plugin_id: view.plugin_id, scope: 'c06-tenantb', entry: view.module_url } })).status, 200);
  assert.equal((await host.request('POST', '/api/v1/ui/leases/reclaim', { auth: tenantA.member.auth, json: { plugin_id: view.plugin_id, idle_ms: 0 } })).status, 403);
  const reclaim = await host.json('POST', '/api/v1/ui/leases/reclaim', { auth: adminAuth, json: { plugin_id: view.plugin_id, idle_ms: 0 } });
  assert.ok(reclaim.reclaimed_idle >= 256 && reclaim.remaining === 0);

  // 4. >100 PluginTaskQueue drain + transactional route edit
  const taskIds = [];
  for (let i = 0; i < 105; i += 1) taskIds.push((await host.json('POST', '/api/v1/plugins/install', { auth: adminAuth, json: { spec: path.join(dirs.rootDir, `missing-comb06-${i}.agipkg`), accept_risk: false } })).id);
  assert.equal((await host.pollPluginTask(taskIds.at(-1), { auth: adminAuth, timeoutMs: 30_000 })).status, 'failed');
  assert.ok((await host.json('GET', '/api/v1/plugins/tasks', { auth: adminAuth })).length <= 100);

  const pkg = await createWasmPluginPackage(dirs.rootDir, { id: 'e2e.comb06-wasm', toolName: 'comb06_echo' });
  assert.equal((await sharedKit.installCustom(host, pkg.id, pkg.dir, adminAuth)).status, 'done');
  assert.equal((await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { auth: adminAuth, json: { ping: 1 } })).status, 200);
  await host.json('POST', `/api/v1/plugins/${pkg.id}/toggle`, { auth: adminAuth, json: { enabled: false } });
  assert.equal((await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { auth: adminAuth, json: { ping: 2 } })).status, 503);
  await host.json('POST', `/api/v1/plugins/${pkg.id}/toggle`, { auth: adminAuth, json: { enabled: true } });
  assert.equal((await host.request('POST', `/api/v1/p/${pkg.id}/echo`, { auth: adminAuth, json: { ping: 3 } })).status, 200);
});
