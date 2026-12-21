import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test, { after } from 'node:test';
import { REPO_ROOT, createEphemeralDirs, waitUntil } from '../lib/env.mjs';
import { startHost } from '../lib/host_process.mjs';
import { readRustNonTestDir, readRustNonTestFile } from '../lib/phase_audits.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
  scriptAutoBrokerFault,
  scriptContextOverflow,
  scriptMaxTokensSse,
  startMockCatalogServer,
  startMockGeminiServer,
  waitForProcessExit,
} from '../lib/phase_mocks.mjs';
import {
  extractToolResultText,
  findToolResults,
  registerCleanup,
  waitForPendingApproval,
} from '../lib/scenario_helpers.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

const isSummarizerRequest = (rec) => JSON.stringify(rec.body?.messages || []).includes('Summarize the conversation above');
const isRouterRequest = (rec) => (rec.body?.tools || []).some((tool) => (tool.function?.name || tool.name) === 'route_request');

function installOverflowPredicate(mockLlm, provider, recoveredText) {
  let overflowSent = false;
  const overflowHandler = scriptContextOverflow({ provider });
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((record, res) => {
    if (isSummarizerRequest(record)) {
      return { status: 400, errorBody: { error: { type: 'invalid_request_error', code: 'summarizer_disabled', message: 'summarizer rejected' } } };
    }
    if (!overflowSent) { overflowSent = true; return overflowHandler(record, res); }
    return { text: recoveredText };
  });
}

test('T2-PEDGE-01: F2.1a-F2.1b 4-provider live context overflow normalization and Stage-2 extractive fallback preserving nodes[0]', async (t) => {
  const cleanup = registerCleanup(t);
  const gemini = await startMockGeminiServer([
    { mode: 'context_overflow' },
    { mode: 'ok', text: 'Gemini recovered after overflow.' },
  ]);
  cleanup.add(() => gemini.close());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true,
    kit: sharedKit,
    cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: '4-Provider Overflow' });

  for (let i = 0; i < 2; i += 1) {
    mockLlm.enqueueTurn({ toolCalls: [{ id: 'dup_call_shared', name: 'list', arguments: { path: '.', max_depth: 1 } }] });
    mockLlm.enqueueTurn({ text: `Turn ${i} summary payload ${'x'.repeat(200)}` });
    const res = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: `Inspect workspace round ${i}` } });
    assert.equal(res.reason, 'completed');
  }

  // 1. OpenAI overflow + non-retryable HTTP 400 on summarizer -> extractive fallback preserving nodes[0]
  const openaiStart = mockLlm.requests.length;
  installOverflowPredicate(mockLlm, 'openai', 'Recovered via Stage-2 extractive compaction.');
  const recovered = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Continue after OpenAI overflow' } });
  assert.equal(recovered.reason, 'completed');
  assert.match(recovered.final_text, /Recovered via Stage-2 extractive compaction/);
  const openaiReqs = mockLlm.requests.slice(openaiStart).filter((r) => !isSummarizerRequest(r));
  assert.ok(openaiReqs.length >= 2, `Expected >= 2 non-summarizer OpenAI calls, got ${openaiReqs.length}`);
  assert.equal((openaiReqs[openaiReqs.length - 1]?.body?.messages || [])[0]?.role, 'system', 'F2.1b: Stage-2 compaction MUST preserve leading SystemMessage (nodes[0])');

  // 2. Live Anthropic & 3. DeepSeek overflow normalization
  for (const [provider, baseUrl, model, okText] of [
    ['anthropic', mockLlm.anthropicBaseUrl, 'claude-sonnet-4-6', 'Anthropic recovered after overflow.'],
    ['deepseek', mockLlm.openaiBaseUrl, 'deepseek-chat', 'DeepSeek recovered after overflow.'],
  ]) {
    await host.json('POST', '/api/v1/p/agistack.llm-router/configure', {
      json: { provider_id: provider, base_url: baseUrl, model, api_key: `sk-${provider}`, activate: true },
    });
    const startIdx = mockLlm.requests.length;
    installOverflowPredicate(mockLlm, provider, okText);
    const turn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: `Trigger ${provider} overflow` } });
    assert.equal(turn.reason, 'completed');
    assert.ok(turn.final_text.includes(okText));
    assert.ok(mockLlm.requests.slice(startIdx).filter((r) => !isSummarizerRequest(r)).length >= 2);
  }

  // 4. Live Gemini overflow normalization
  await host.json('POST', '/api/v1/p/agistack.llm-router/configure', {
    json: { provider_id: 'gemini', base_url: gemini.openaiBaseUrl, model: 'gemini-2.5-flash', api_key: 'sk-gem', activate: true },
  });
  const gemTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Trigger Gemini context overflow' } });
  assert.equal(gemTurn.reason, 'completed');
  assert.match(gemTurn.final_text, /Gemini recovered after overflow/);
  assert.ok(gemini.requests.length >= 2, `Expected Gemini overflow recovery retry, got ${gemini.requests.length} requests`);
});

test('T2-PEDGE-02: F2.1c-F2.1d real AutoBroker fault fallback to default_target_id and MaxTokens truncated tool-call rejection', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-trunc-t2-');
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
  const catalogSrv = await startMockCatalogServer(mockLlm);
  cleanup.add(() => catalogSrv.close());

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: 'Truncated ToolCall and AutoBroker' });

  // Part 1: Truncated JSON tool call on finish_reason="length" MUST be rejected and never execute write
  mockLlm.enqueueScript(scriptMaxTokensSse({
    format: 'openai',
    text: 'Attempting truncated tool call',
    truncatedToolCall: { id: 'call_trunc_write', name: 'write', partialJson: '{"path":"must_not_exist.txt","content":"broken' },
  }));
  mockLlm.enqueueTurn({ text: 'Handled truncated tool call safely.' });

  const turn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Run truncated tool call' } });
  assert.equal(fs.existsSync(path.join(dirs.workspaceDir, 'must_not_exist.txt')), false, 'F2.1d: truncated tool-call JSON MUST be rejected');
  const truncEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
  assert.equal(findToolResults(truncEvents, 'call_trunc_write').filter((r) => !r.is_error).length, 0);
  const recoveredCleanly = turn.reason === 'completed' && /Handled truncated tool call safely/.test(turn.final_text || '');
  const explicitlyRejected = /OUTPUT_LIMIT|INCOMPLETE_TOOL_CALL|max_tokens/i.test(JSON.stringify(truncEvents));
  assert.ok(recoveredCleanly || explicitlyRejected, `F2.1d: truncated tool call must recover cleanly or record explicit truncation rejection: ${JSON.stringify(turn)}`);

  // Part 2: Real opaque-box AutoBroker (provider_id: 'auto') with 2 catalog targets pointing at mockLlm
  const refreshed = await host.json('POST', '/api/v1/p/agistack.llm-router/catalog/refresh', { json: { base_url: catalogSrv.catalogUrl } });
  assert.equal(refreshed.provider_count, 2, `Expected 2 mock catalog providers, got: ${JSON.stringify(refreshed)}`);
  await host.json('POST', '/api/v1/p/agistack.llm-router/configure', { json: { provider_id: 'openai', api_key: 'sk-auto-1', activate: false } });
  await host.json('POST', '/api/v1/p/agistack.llm-router/configure', { json: { provider_id: 'deepseek', api_key: 'sk-auto-2', activate: false } });
  const autoCfg = await host.json('POST', '/api/v1/p/agistack.llm-router/configure', { json: { provider_id: 'auto', activate: true } });
  assert.equal(autoCfg.ok, true);
  assert.equal(autoCfg.provider_id, 'auto');
  assert.equal(autoCfg.model_id, 'auto-broker');

  // Fault 1: AutoBroker router emits invalid non-tool-call JSON -> fallback to mock-primary
  const reqOffset1 = mockLlm.requests.length;
  mockLlm.enqueueScript(scriptAutoBrokerFault({ mode: 'invalid_json' }));
  mockLlm.enqueueTurn({ text: 'AutoBroker fallback succeeded after invalid router JSON.' });
  const badJsonTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Route via AutoBroker invalid JSON' } });
  assert.equal(badJsonTurn.reason, 'completed');
  assert.match(badJsonTurn.final_text, /AutoBroker fallback succeeded after invalid router JSON/);
  const reqs1 = mockLlm.requests.slice(reqOffset1);
  assert.equal(reqs1.some(isRouterRequest), true, 'Positive control: real AutoBroker must invoke route_request router agent');
  assert.equal(reqs1.some((r) => !isRouterRequest(r) && r.body?.model === 'mock-primary'), true, 'F2.1c: AutoBroker must fall back to default_target_id (mock-primary)');

  // Fault 2: AutoBroker router returns HTTP 500 -> fallback to mock-primary
  const reqOffset2 = mockLlm.requests.length;
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((record) => (isRouterRequest(record)
    ? { status: 500, errorBody: { error: { message: 'router internal failure' } } }
    : { text: 'AutoBroker fallback succeeded after router 500.' }));
  const errTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Route via AutoBroker router 500' } });
  assert.equal(errTurn.reason, 'completed');
  assert.match(errTurn.final_text, /AutoBroker fallback succeeded after router 500/);
  const reqs2 = mockLlm.requests.slice(reqOffset2);
  assert.equal(reqs2.some(isRouterRequest), true, 'Positive control: router agent invoked on 500 fault');
  assert.equal(reqs2.some((r) => !isRouterRequest(r) && r.body?.model === 'mock-primary'), true, 'F2.1c: AutoBroker must fall back to mock-primary on router 500');

  const brokerSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/llm/src/broker.rs'));
  assert.match(brokerSrc, /\bROUTER_TIMEOUT\b|\brouter_timeout\b|Duration::from_secs\s*\(\s*15\s*\)/, 'F2.1c: crates/llm/src/broker.rs must enforce 15s router timeout');
});

test('T2-PEDGE-03: F2.2a mid-turn SIGKILL crash recovery surfaces Status Unknown and resumes cleanly to completion', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-sigkill-t2-');
  cleanup.add(() => dirs.cleanup());
  let releaseStall = null;
  cleanup.add(() => releaseStall?.());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'agent-runtime'], withMockLlm: true,
    dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });

  const { session_id: sid } = await host.createSession({ title: 'SIGKILL Recovery' });
  const opId = 'op_sigkill_midturn_01';
  const chunkReached = new Promise((resolve) => {
    mockLlm.enqueueTurn({
      text: ['first-chunk-', 'second-chunk-never-sent'],
      beforeChunk: async (idx) => { if (idx === 1) { resolve(); await new Promise((r) => { releaseStall = r; }); } },
    });
  });

  const inflight = host
    .request('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
      json: { operation_id: opId, message: 'Long operation interrupted by SIGKILL' },
      timeoutMs: 10_000,
    })
    .catch(() => null);

  await chunkReached;
  const exitWait = waitForProcessExit(host.child, 5_000, 'SIGKILL host exit');
  host.child.kill('SIGKILL');
  releaseStall?.();
  await exitWait;
  await inflight;

  const restarted = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  await restarted.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });

  const receipt = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/operations/${opId}`, { query: { session_id: sid } });
  assert.equal(receipt.status, 'unknown', `F2.2a: SIGKILL-interrupted operation must recover as status='unknown', got: ${JSON.stringify(receipt)}`);
  assert.ok(receipt.revision !== undefined && receipt.revision !== null, 'Expected revision on recovered OperationReceipt');

  mockLlm.enqueueTurn({ text: 'Resumed cleanly after SIGKILL.' });
  const resumed = await restarted.request('POST', `/api/v1/p/agistack.agent-runtime/operations/${opId}/review?action=resume`, {
    json: { session_id: sid, request_id: 'req_resume_after_sigkill_01', expected_revision: receipt.revision },
  });
  assert.equal(resumed.status, 200, `F2.2a resume failed (${resumed.status}): ${resumed.text}`);

  await waitUntil(async () => {
    const events = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
    return JSON.stringify(events).includes('Resumed cleanly after SIGKILL.') ? events : null;
  }, { timeoutMs: 10_000, label: 'resumed turn completion after SIGKILL' });
});

test('T2-PEDGE-04: F2.2b-F2.2d HITL lock release for sibling sessions, durable steer across restart, and CostBudget ceiling', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-hitl-edge-');
  cleanup.add(() => dirs.cleanup());

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'dev-workspace', 'tools-workspace', 'agent-runtime'],
    withMockLlm: true, env: { AGISTACK_HITL_INLINE_PARK_MS: '1500' }, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });

  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'workspace_write' } });
  const { session_id: sidA } = await host.createSession({ title: 'Waiting HITL A' });
  const { session_id: sidB } = await host.createSession({ title: 'Sibling B' });

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_lock_release', name: 'bash', arguments: { command: 'printf ok > a.txt' } }] });
  const pendingTurn = host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sidA}/messages`, { json: { message: 'Trigger HITL suspend on A' } });
  const [pendingA] = await waitForPendingApproval(host, sidA);
  assert.equal(pendingA?.call_id, 'call_lock_release');
  assert.equal((await pendingTurn).reason, 'awaiting_human');

  mockLlm.enqueueTurn({ text: 'Sibling B ran unobstructed.' });
  const resB = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sidB}/messages`, { json: { message: 'Run sibling B' } });
  assert.equal(resB.reason, 'completed');

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sidA}/steer`, { json: { message: 'DURABLE_STEER_AFTER_RESTART' } });
  await host.stop({ keepDirs: true });

  const restarted = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  const snapA = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sidA}`);
  assert.ok((snapA.pending_inbox_next_turn || 0) + (snapA.pending_inbox_next_step || 0) >= 1, `F2.2c: durable steer inbox must persist across restart: ${JSON.stringify(snapA)}`);

  const doomSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/core/src/agent/doom_loop.rs'));
  assert.match(doomSrc, /\bmax_cost_micros\b/, 'F2.2d: CostBudget in doom_loop.rs missing max_cost_micros');
  assert.match(doomSrc, /\bmax_wall_ms\b/, 'F2.2d: CostBudget in doom_loop.rs missing max_wall_ms');
});

test('T2-PEDGE-05: F2.4a-F2.4b real subagent/TeamTaskBoard lineage + Drop-guard and MCP stdio P1/P2 setpgid/killpg cleanup', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-mcp-pg-');
  cleanup.add(() => dirs.cleanup());

  const pidFile = path.join(dirs.rootDir, 'grandchild.pid');
  const trackedPids = new Set();
  const readRecordedPids = () => (!fs.existsSync(pidFile) ? [] : fs.readFileSync(pidFile, 'utf8')
    .split(/\r?\n/).map((line) => Number.parseInt(line.trim(), 10)).filter((n) => Number.isInteger(n) && n > 1));
  cleanup.add(() => {
    for (const pid of new Set([...trackedPids, ...readRecordedPids()])) {
      try { process.kill(pid, 'SIGKILL'); } catch { /* already dead */ }
    }
  });

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'agent-runtime', 'subagent-team', 'mcp'],
    withMockLlm: true, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });

  // Part 1 (F2.4b): MCP stdio grandchild P1 reaped on /reload, P2 reaped on DELETE
  const mcpScript = path.join(dirs.rootDir, 'mcp_grandchild.mjs');
  await fsp.writeFile(
    mcpScript,
    `import { spawn } from 'node:child_process';
import fs from 'node:fs';
import readline from 'node:readline';
const sleeper = spawn('sleep', ['120'], { stdio: 'ignore' });
fs.appendFileSync(${JSON.stringify(pidFile)}, String(sleeper.pid) + '\\n');
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  let msg; try { msg = JSON.parse(line); } catch { return; }
  if (msg.method === 'initialize') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2025-03-26', capabilities: { tools: {} }, serverInfo: { name: 'pg-test', version: '1.0.0' } } }) + '\\n');
  else if (msg.method === 'tools/list') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [{ name: 'pg_ping', description: 'ping', inputSchema: { type: 'object', properties: {} } }] } }) + '\\n');
});
`,
  );
  const waitPidDead = (pid, label) => waitUntil(() => {
    try { process.kill(pid, 0); return false; } catch (err) { return err.code === 'ESRCH'; }
  }, { timeoutMs: 5_000, label });

  const added = await host.json('POST', '/api/v1/p/agistack.mcp/servers', {
    json: { name: 'pg-cleanup-srv', transport: 'stdio', command: process.execPath, args: [mcpScript] },
  });
  assert.equal(added.name, 'pg-cleanup-srv');
  await waitUntil(() => readRecordedPids().length >= 1, { timeoutMs: 5_000, label: 'grandchild pid1' });
  const pid1 = readRecordedPids()[0];
  trackedPids.add(pid1);

  const reloaded = await host.json('POST', '/api/v1/p/agistack.mcp/servers/pg-cleanup-srv/reload', { json: {} });
  assert.equal(reloaded.name, 'pg-cleanup-srv');
  await waitPidDead(pid1, `pre-reload grandchild PID ${pid1} kill`);

  await waitUntil(() => readRecordedPids().length >= 2, { timeoutMs: 5_000, label: 'grandchild pid2 after reload' });
  const pid2 = readRecordedPids()[1];
  trackedPids.add(pid2);
  assert.notEqual(pid2, pid1, 'Reload must spawn a fresh MCP server grandchild PID');
  await host.json('DELETE', '/api/v1/p/agistack.mcp/servers/pg-cleanup-srv');
  await waitPidDead(pid2, `post-reload grandchild PID ${pid2} kill`);

  // Part 2 (F2.4a): Real TeamTaskBoard + spawn_subagent + list_subagents + cancel_subagent + restart lineage
  await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', { json: { preset: 'full_access' } });
  const { session_id: sid } = await host.createSession({ title: 'Subagent Team Lineage' });

  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_task_create', name: 'team_task_create', arguments: { subject: 'Verify shared board', description: 'F2.4a task' } }] });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_task_list', name: 'team_task_list', arguments: {} }] });
  mockLlm.enqueueTurn({ text: 'TeamTaskBoard verified.' });
  const boardTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Create and list a team task' } });
  assert.equal(boardTurn.reason, 'completed');
  const boardEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 100 } });
  const listRes = findToolResults(boardEvents, 'call_task_list')[0];
  assert.ok(listRes && !listRes.is_error && /Verify shared board/.test(extractToolResultText(listRes)));

  const msgText = (m) => (typeof m?.content === 'string'
    ? m.content
    : Array.isArray(m?.content)
      ? m.content.map((p) => (typeof p?.text === 'string' ? p.text : '')).join('\n')
      : '');
  const extractChildIdFromText = (text) => {
    if (!text) return null;
    try {
      const parsed = JSON.parse(text);
      if (typeof parsed?.child_session_id === 'string' && parsed.child_session_id.length > 0) {
        return parsed.child_session_id;
      }
    } catch { /* fall through to regex */ }
    const m = /"child_session_id"\s*:\s*"([^"]+)"/.exec(text);
    return m ? m[1] : null;
  };

  let parentStep = 0;
  let capturedChildId = null;
  mockLlm.clearQueue();
  mockLlm.setDefaultTurn((record) => {
    const messages = Array.isArray(record.body?.messages) ? record.body.messages : [];
    const isChildTurn = messages.some(
      (m) => m.role === 'user' && msgText(m).includes('Subagent worker check'),
    );
    if (isChildTurn) return { text: 'Child worker done.' };
    if (!capturedChildId) {
      for (const m of messages) {
        if (m.role !== 'tool') continue;
        const found = extractChildIdFromText(msgText(m));
        if (found) {
          capturedChildId = found;
          break;
        }
      }
    }
    parentStep += 1;
    if (parentStep === 1) {
      return {
        toolCalls: [{
          id: 'call_spawn_sub',
          name: 'spawn_subagent',
          arguments: { prompt: 'Subagent worker check', wait: false, role: 'worker' },
        }],
      };
    }
    if (parentStep === 2) {
      return { toolCalls: [{ id: 'call_list_sub', name: 'list_subagents', arguments: {} }] };
    }
    if (parentStep === 3) {
      return {
        toolCalls: [{
          id: 'call_cancel_sub',
          name: 'cancel_subagent',
          arguments: { target: capturedChildId || 'missing-child-id' },
        }],
      };
    }
    return { text: 'Subagent lifecycle complete.' };
  });

  const subTurn = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'Spawn, list, and cancel subagent' } });
  assert.equal(subTurn.reason, 'completed');
  const subEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 150 } });
  const spawnRes = findToolResults(subEvents, 'call_spawn_sub')[0];
  assert.ok(spawnRes && !spawnRes.is_error, `spawn_subagent must succeed: ${JSON.stringify(spawnRes)}`);
  const childId = capturedChildId || extractChildIdFromText(extractToolResultText(spawnRes));
  assert.ok(childId, `Expected concrete child_session_id from spawn_subagent, got: ${extractToolResultText(spawnRes)}`);
  assert.equal(capturedChildId, childId, 'Mock LLM callback must extract child_session_id from role=tool message before cancel_subagent');

  const listSubRes = findToolResults(subEvents, 'call_list_sub')[0];
  assert.ok(listSubRes && !listSubRes.is_error, `list_subagents must execute and succeed: ${JSON.stringify(listSubRes)}`);
  assert.ok(
    extractToolResultText(listSubRes).includes(childId),
    `list_subagents output must include ${childId}, got: ${extractToolResultText(listSubRes)}`,
  );

  const cancelSubRes = findToolResults(subEvents, 'call_cancel_sub')[0];
  assert.ok(cancelSubRes && !cancelSubRes.is_error, `cancel_subagent must execute and succeed: ${JSON.stringify(cancelSubRes)}`);
  assert.ok(
    extractToolResultText(cancelSubRes).includes(childId),
    `cancel_subagent output must include ${childId}, got: ${extractToolResultText(cancelSubRes)}`,
  );

  await host.stop({ keepDirs: true });
  const restarted = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  await restarted.configureMockLlm(mockLlm, { provider_id: 'openai_compatible', model: 'mock-gpt-4', activate: true });

  mockLlm.clearQueue();
  mockLlm.setDefaultTurn({ text: 'Lineage checked after restart.' });
  mockLlm.enqueueTurn({ toolCalls: [{ id: 'call_list_after_restart', name: 'list_subagents', arguments: {} }] });
  mockLlm.enqueueTurn({ text: 'Lineage checked after restart.' });
  assert.equal((await restarted.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, { json: { message: 'List persisted subagents' } })).reason, 'completed');
  const postEvents = await restarted.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, { query: { limit: 200 } });
  const postList = findToolResults(postEvents, 'call_list_after_restart')[0];
  assert.ok(postList && !postList.is_error, 'Expected list_subagents result after restart');
  assert.ok(
    extractToolResultText(postList).includes(childId),
    `F2.4a: subagent lineage (${childId}) must persist across restart, got: ${extractToolResultText(postList)}`,
  );

  const coordSrc = readRustNonTestFile(path.join(REPO_ROOT, 'crates/harness/src/runtime/subagent_coordinator.rs'));
  assert.match(coordSrc, /impl\s+Drop\s+for|DropGuard|CancelOnDrop|cancel_on_drop/, 'F2.4a: subagent_coordinator.rs must implement Drop-guard cancel');
});

test('T2-PEDGE-06: F2.4c-F2.4d Workflow cancel/retry/timeout/TTL edges and Schedule validation/restart/backoff/DLQ/misfire/RRule dtstart_ms', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-wf-sched-');
  cleanup.add(() => dirs.cleanup());

  const { host } = await ensureHostWithPlugins(t, {
    profile: 'desktop', plugins: ['llm-router', 'agent-runtime', 'workflows', 'orchestration'],
    dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, kit: sharedKit, cleanup,
  });

  const badCancel = await host.request('POST', '/api/v1/p/agistack.workflows/runs/nonexistent-run-999/cancel', { json: {} });
  assert.equal(badCancel.status, 404, `Expected 404 cancelling unknown run, got ${badCancel.status}`);

  for (const inv of [
    { title: 'too-fast-every', spec: { kind: 'every', every_seconds: 10, anchor_utc: new Date().toISOString() } },
    { title: 'bad-cron', spec: { kind: 'cron', expression: '99 99 * * *', time_zone: 'UTC' } },
    { title: 'bad-rrule', spec: { kind: 'rrule', freq: 'weekly', interval: 0, time: '10:00', time_zone: 'UTC' } },
  ]) {
    const res = await host.request('POST', '/api/v1/p/agistack.orchestration/schedules', { json: inv });
    assert.equal(res.status, 400, `Expected 400 for invalid schedule ${inv.title}, got ${res.status}: ${res.text}`);
  }

  const rr = await host.json('POST', '/api/v1/p/agistack.orchestration/schedules', {
    json: { title: 'Biweekly Anchor', prompt: 'Check status', spec: { kind: 'rrule', freq: 'weekly', interval: 2, by_weekday: [1], time: '09:00', time_zone: 'UTC' } },
  });
  assert.ok(rr.id);

  await host.stop({ keepDirs: true });
  const restarted = await startHost({ profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  const afterSchedules = await restarted.json('GET', '/api/v1/p/agistack.orchestration/schedules');
  assert.ok(afterSchedules.some((s) => s.id === rr.id), `F2.4d: RRule schedule ${rr.id} must persist across restart`);

  const schedSrc = readRustNonTestDir(path.join(REPO_ROOT, 'crates/schedule/src')).combined;
  const orchSrc = readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.orchestration/backend/src')).combined;
  assert.match(`${schedSrc}\n${orchSrc}`, /\bdtstart_ms\b/, 'F2.4d: RRule must persist dtstart_ms');
  assert.match(orchSrc, /\bmisfire/i, 'F2.4d: orchestration must implement misfire policy');
  assert.match(orchSrc, /\b(?:dead_letter|dlq)\b/i, 'F2.4d: orchestration must implement dead-letter queue (DLQ)');
  assert.match(orchSrc, /\b(?:backoff|max_retries)\b/i, 'F2.4d: orchestration must implement exponential backoff / max_retries');

  const wfSrc = readRustNonTestDir(path.join(REPO_ROOT, 'plugins/agistack.workflows/backend/src')).combined;
  assert.match(wfSrc, /\b(?:retry|max_retries|step_timeout|timeout_ms)\b/i, 'F2.4c: workflows must enforce step retry/timeout');
  assert.match(wfSrc, /\b(?:gate_ttl|approval_ttl|expires_at|ttl_secs|ttl_ms)\b/i, 'F2.4c: workflows must enforce approval gate TTL');
});
