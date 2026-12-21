// Reusable opaque-box mock servers, LLM fault-injection scripts, and lazy
// signed-package helpers for Phase 1-5 E2E tests. Zero external dependencies.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { DEFAULT_TIMEOUT_MS, waitUntil } from './env.mjs';
import { startHost } from './host_process.mjs';
import { startMockLlm } from './mock_llm.mjs';
import { installLocalPluginAndWait, registerCleanup } from './scenario_helpers.mjs';
import { signedPackages } from './signed_packages.mjs';
import { connectTicketWs } from './ws_client.mjs';

function isBenignSocketError(req, res, err) {
  return Boolean(
    res.destroyed || res.writableEnded || req.aborted || err?.aborted ||
    err?.code === 'ECONNRESET' || (req.destroyed && !req.complete),
  );
}

function readHttpBody(req) {
  return new Promise((resolve, reject) => {
    let settled = false;
    const chunks = [];
    const fail = (err) => { if (!settled) { settled = true; reject(err); } };
    req.on('data', (c) => chunks.push(c));
    req.once('end', () => { if (!settled) { settled = true; resolve(Buffer.concat(chunks).toString('utf8')); } });
    req.once('aborted', () => fail(Object.assign(new Error('Request aborted'), { aborted: true, code: 'ECONNRESET' })));
    req.once('error', fail);
  });
}

function sendJson(res, status, obj, extraHeaders = {}) {
  if (res.destroyed || res.writableEnded) return;
  res.writeHead(status, { 'Content-Type': 'application/json', ...extraHeaders });
  res.end(JSON.stringify(obj));
}

function writeSse(res, eventName, data) {
  if (res.destroyed || res.writableEnded) return;
  if (eventName) res.write(`event: ${eventName}\n`);
  res.write(`data: ${typeof data === 'string' ? data : JSON.stringify(data)}\n\n`);
}

function parseJsonSafe(raw) {
  if (!raw) return null;
  try { return JSON.parse(raw); } catch { return null; }
}

function listenLocal(server) {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
}

export function waitDelay(res, delayMs, activeTimers = null, signal = null) {
  if (delayMs <= 0 || res.destroyed || res.writableEnded || signal?.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    let finished = false;
    const done = () => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      activeTimers?.delete(cancelEntry);
      res.off('close', done);
      res.off('error', done);
      signal?.removeEventListener('abort', done);
      resolve();
    };
    const cancelEntry = { cancel: done };
    const timer = setTimeout(done, delayMs);
    timer.unref?.();
    activeTimers?.add(cancelEntry);
    res.once('close', done);
    res.once('error', done);
    signal?.addEventListener('abort', done, { once: true });
  });
}

export function trackHttpServer(server) {
  const activeSockets = new Set();
  const activeTimers = new Set();
  const closeController = new AbortController();
  server.on('connection', (socket) => {
    activeSockets.add(socket);
    socket.once('close', () => activeSockets.delete(socket));
  });
  let closed = false;
  async function close() {
    if (closed) return;
    closed = true;
    closeController.abort();
    for (const entry of [...activeTimers]) entry.cancel();
    server.closeAllConnections?.();
    for (const sock of [...activeSockets]) {
      try { sock.destroy(); } catch { /* ignore */ }
    }
    await new Promise((resolve) => server.close(() => resolve()));
  }
  return { activeTimers, signal: closeController.signal, close };
}

export function waitForProcessExit(child, timeoutMs, label = 'process exit') {
  if (child.exitCode !== null || child.signalCode !== null) {
    return Promise.resolve({ code: child.exitCode, signal: child.signalCode });
  }
  return new Promise((resolve, reject) => {
    let settled = false;
    const detach = () => { clearTimeout(timer); child.off('exit', onExit); };
    const onExit = (code, signal) => { if (!settled) { settled = true; detach(); resolve({ code, signal }); } };
    const timer = setTimeout(() => {
      if (!settled) { settled = true; detach(); reject(new Error(`Timed out after ${timeoutMs}ms waiting for ${label}`)); }
    }, timeoutMs);
    timer.unref?.();
    child.once('exit', onExit);
  });
}

export async function allowLoopbackNetworkPolicy(host, auth) {
  const cur = await host.json('GET', '/api/v1/security/network-policy', { auth });
  const existing = Array.isArray(cur.policy?.allowed_hosts) ? cur.policy.allowed_hosts : [];
  return host.json('PUT', '/api/v1/security/network-policy', {
    auth,
    json: {
      revision: cur.revision,
      policy: {
        mode: 'custom', allow_loopback: true, allow_private_ips: false, allow_synthetic_dns: true,
        allow_special_ips: false, allow_redirects: false, allow_system_proxy: false,
        allowed_hosts: [...new Set([...existing, '127.0.0.1'])], blocked_hosts: [],
      },
    },
  });
}

export async function loginSuperadminInTenant(host, adminAuth, adminLogin, { tenantId, email, password }) {
  const userId = adminLogin?.user_id || adminLogin?.user?.id;
  assert.ok(userId, `Missing superadmin user_id in adminLogin: ${JSON.stringify(adminLogin)}`);
  await host.json('POST', `/api/v1/tenants/${tenantId}/members`, {
    auth: adminAuth,
    json: { user_id: userId, role: 'superadmin' },
  });
  const loginRes = await host.login({ email, password, tenant_id: tenantId });
  assert.equal(loginRes.status, 200, `Tenant superadmin login failed (${loginRes.status}): ${loginRes.text}`);
  return { bearer: loginRes.json.token };
}

export async function startRejectingHttpServer({ status = 401, body = { error: 'unauthorized' }, routes = null } = {}) {
  const requests = [];
  const server = http.createServer(async (req, res) => {
    try {
      const pathname = new URL(req.url || '/', 'http://127.0.0.1').pathname;
      await readHttpBody(req);
      requests.push({ method: req.method, path: pathname, headers: { ...req.headers }, timestampMs: Date.now() });
      const override = routes && (routes[`${req.method} ${pathname}`] ?? routes[pathname]);
      if (override) {
        sendJson(res, override.status ?? 200, override.body ?? {});
        return;
      }
      sendJson(res, status, body);
    } catch (err) {
      if (!isBenignSocketError(req, res, err)) sendJson(res, 500, { error: err?.message || 'error' });
    }
  });
  const tracker = trackHttpServer(server);
  await listenLocal(server);
  const { port } = server.address();
  return { port, url: `http://127.0.0.1:${port}`, requests, close: tracker.close };
}

export async function startMockCatalogServer(mockLlm) {
  const requests = [];
  const catalog = {
    providers: {
      openai: {
        id: 'openai', name: 'Mock OpenAI', npm: '@ai-sdk/openai', api: mockLlm.openaiBaseUrl, env: ['OPENAI_API_KEY'],
        models: { 'mock-primary': { id: 'mock-primary', name: 'Mock Primary', tool_call: true, limit: { context: 128000, output: 8192 } } },
      },
      deepseek: {
        id: 'deepseek', name: 'Mock DeepSeek', npm: '@ai-sdk/deepseek', api: mockLlm.openaiBaseUrl, env: ['DEEPSEEK_API_KEY'],
        models: { 'mock-secondary': { id: 'mock-secondary', name: 'Mock Secondary', tool_call: true, limit: { context: 128000, output: 8192 } } },
      },
    },
    models: {},
  };
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url || '/', 'http://127.0.0.1').pathname;
    requests.push({ method: req.method, path: pathname, timestampMs: Date.now() });
    if (req.method === 'GET' && (pathname === '/mock-catalog.json' || pathname === '/api.json')) {
      sendJson(res, 200, catalog);
      return;
    }
    sendJson(res, 404, { error: `Unknown catalog route: ${pathname}` });
  });
  const tracker = trackHttpServer(server);
  await listenLocal(server);
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}`;
  return { port, url, catalogUrl: `${url}/mock-catalog.json`, requests, close: tracker.close };
}

export function scriptHttpErrorWithRetryAfter({
  status = 429, retryAfter = '1', errorType = 'rate_limit_error', message = 'Rate limit exceeded, retry after backoff',
} = {}) {
  return (_record, res) => {
    const headers = retryAfter !== undefined && retryAfter !== null ? { 'Retry-After': String(retryAfter) } : {};
    sendJson(res, status, {
      type: 'error',
      error: { type: errorType, code: status === 429 ? 'rate_limit_exceeded' : 'server_error', message },
    }, headers);
  };
}

export function scriptContextOverflow({ provider = 'openai' } = {}) {
  const bodies = {
    openai: { error: { message: "This model's maximum context length is 128000 tokens. However, your messages resulted in 135000 tokens.", type: 'invalid_request_error', code: 'context_length_exceeded' } },
    anthropic: { type: 'error', error: { type: 'invalid_request_error', message: 'prompt is too long: 210000 tokens > 200000 maximum' } },
    deepseek: { error: { message: "This model's maximum context length is 65536 tokens. However, you requested 70120 tokens.", type: 'invalid_request_error', code: 'invalid_request_error' } },
    gemini: { error: { code: 400, message: 'The input token count (1050000) exceeds the maximum number of tokens allowed (1048576).', status: 'INVALID_ARGUMENT' } },
  };
  return (_record, res) => sendJson(res, 400, bodies[provider] || bodies.openai);
}

export function scriptMaxTokensSse({
  format = 'openai', text = 'Partial output truncated at output token ceiling', truncatedToolCall = null,
} = {}) {
  return (_record, res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8', 'Cache-Control': 'no-cache' });
    if (format === 'anthropic') {
      writeSse(res, 'message_start', { type: 'message_start', message: { id: 'msg_max_tokens_1', type: 'message', role: 'assistant', content: [], model: 'claude-sonnet-4-6', stop_reason: null, usage: { input_tokens: 40, output_tokens: 1 } } });
      if (text) {
        writeSse(res, 'content_block_start', { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } });
        writeSse(res, 'content_block_delta', { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text } });
        writeSse(res, 'content_block_stop', { type: 'content_block_stop', index: 0 });
      }
      if (truncatedToolCall) {
        const idx = text ? 1 : 0;
        writeSse(res, 'content_block_start', { type: 'content_block_start', index: idx, content_block: { type: 'tool_use', id: truncatedToolCall.id || 'toolu_trunc_1', name: truncatedToolCall.name || 'read', input: {} } });
        writeSse(res, 'content_block_delta', { type: 'content_block_delta', index: idx, delta: { type: 'input_json_delta', partial_json: truncatedToolCall.partialJson || '{"path":"unterminated' } });
        writeSse(res, 'content_block_stop', { type: 'content_block_stop', index: idx });
      }
      writeSse(res, 'message_delta', { type: 'message_delta', delta: { stop_reason: 'max_tokens', stop_sequence: null }, usage: { output_tokens: 64 } });
      writeSse(res, 'message_stop', { type: 'message_stop' });
      res.end();
      return;
    }

    const id = 'chatcmpl_max_tokens_1';
    if (text) writeSse(res, null, { id, choices: [{ index: 0, delta: { role: 'assistant', content: text }, finish_reason: null }] });
    if (truncatedToolCall) {
      writeSse(res, null, {
        id,
        choices: [{
          index: 0,
          delta: { role: 'assistant', tool_calls: [{ index: 0, id: truncatedToolCall.id || 'call_trunc_1', type: 'function', function: { name: truncatedToolCall.name || 'read', arguments: truncatedToolCall.partialJson || '{"path":"unterminated' } }] },
          finish_reason: 'length',
        }],
      });
    } else {
      writeSse(res, null, { id, choices: [{ index: 0, delta: {}, finish_reason: 'length' }] });
    }
    writeSse(res, null, { id, choices: [], usage: { prompt_tokens: 40, completion_tokens: 64, total_tokens: 104 } });
    res.write('data: [DONE]\n\n');
    res.end();
  };
}

export function scriptAutoBrokerFault({ mode = 'invalid_json', delayMs = 17_000 } = {}) {
  return async (_record, res) => {
    if (mode === 'delay') {
      await waitDelay(res, delayMs);
      if (res.destroyed || res.writableEnded) return;
      sendJson(res, 504, { error: { message: 'router upstream timeout' } });
      return;
    }
    if (mode === 'http_500') {
      sendJson(res, 500, { error: { message: 'router internal failure' } });
      return;
    }
    if (res.destroyed || res.writableEnded) return;
    res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
    writeSse(res, null, {
      id: 'chatcmpl_router_bad',
      choices: [{ index: 0, delta: { role: 'assistant', content: 'not-a-tool-call { broken json' }, finish_reason: 'stop' }],
    });
    res.write('data: [DONE]\n\n');
    res.end();
  };
}

export async function startMockGeminiServer(initialQueue = []) {
  const queue = [...initialQueue];
  const requests = [];
  const server = http.createServer(async (req, res) => {
    try {
      const parsedUrl = new URL(req.url || '/', 'http://127.0.0.1');
      const rawBody = await readHttpBody(req);
      const record = { method: req.method, path: parsedUrl.pathname, query: parsedUrl.search, headers: { ...req.headers }, body: parseJsonSafe(rawBody), timestampMs: Date.now() };
      requests.push(record);

      if (req.method === 'GET' && (parsedUrl.pathname.endsWith('/models') || parsedUrl.pathname === '/v1beta/models')) {
        sendJson(res, 200, { data: [{ id: 'gemini-2.5-flash' }], models: [{ name: 'models/gemini-2.5-flash' }] });
        return;
      }
      if (rawBody.includes('Summarize the conversation above') && typeof queue[0] !== 'function') {
        res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
        writeSse(res, null, { id: 'chatcmpl_gemini_summary', choices: [{ index: 0, delta: { role: 'assistant', content: 'Compacted summary.' }, finish_reason: 'stop' }] });
        res.write('data: [DONE]\n\n');
        res.end();
        return;
      }

      const next = queue.length > 0 ? queue.shift() : { mode: 'ok', text: 'Gemini fallback ok' };
      if (typeof next === 'function') { await next(record, res); return; }
      if (next.mode === 'context_overflow') {
        sendJson(res, 400, { error: { code: 400, message: 'The input token count (1050000) exceeds the maximum number of tokens allowed (1048576).', status: 'INVALID_ARGUMENT' } });
        return;
      }
      if (parsedUrl.pathname.includes('/v1beta/models/')) {
        const payload = {
          candidates: [{ content: { role: 'model', parts: [{ text: next.text || 'Gemini response' }] }, finishReason: next.mode === 'max_tokens' ? 'MAX_TOKENS' : 'STOP' }],
          usageMetadata: { promptTokenCount: 32, candidatesTokenCount: 24, totalTokenCount: 56 },
        };
        if (parsedUrl.search.includes('alt=sse')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
          writeSse(res, null, payload);
          res.end();
        } else {
          sendJson(res, 200, payload);
        }
        return;
      }
      res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
      writeSse(res, null, { id: 'chatcmpl_gemini_1', choices: [{ index: 0, delta: { role: 'assistant', content: next.text || 'Gemini ok' }, finish_reason: next.mode === 'max_tokens' ? 'length' : 'stop' }] });
      res.write('data: [DONE]\n\n');
      res.end();
    } catch (err) {
      if (!isBenignSocketError(req, res, err)) sendJson(res, 500, { error: { message: err?.message || 'gemini mock error' } });
    }
  });
  const tracker = trackHttpServer(server);
  await listenLocal(server);
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  return { port, url: baseUrl, openaiBaseUrl: `${baseUrl}/v1`, geminiBaseUrl: `${baseUrl}/v1beta`, requests, enqueue: (entry) => queue.push(entry), close: tracker.close };
}

export async function startMockCubeSandboxServer(options = {}) {
  let mode = options.mode || 'healthy';
  let seq = 0;
  const requests = [];
  const killSignals = [];
  const sandboxes = new Map();
  let tracker = null;

  const server = http.createServer(async (req, res) => {
    try {
      const pathname = new URL(req.url || '/', 'http://127.0.0.1').pathname;
      const body = parseJsonSafe(await readHttpBody(req));
      requests.push({ method: req.method, path: pathname, headers: { ...req.headers }, body, timestampMs: Date.now() });

      if (req.method === 'GET' && pathname === '/health') { res.writeHead(204); res.end(); return; }
      if (req.method === 'POST' && (pathname.includes('SendSignal') || pathname.endsWith('/kill'))) {
        killSignals.push({ path: pathname, body, timestampMs: Date.now() });
        sendJson(res, 200, { ok: true });
        return;
      }
      if (mode === 'unavailable_503' && pathname.startsWith('/sandboxes')) {
        sendJson(res, 503, { error: 'CubeSandbox control plane unavailable' });
        return;
      }
      if (req.method === 'GET' && pathname === '/sandboxes') { sendJson(res, 200, [...sandboxes.values()]); return; }
      if (req.method === 'POST' && pathname === '/sandboxes') {
        seq += 1;
        const sandboxID = `cube-sbx-${seq}`;
        const record = { sandboxID, templateID: body?.templateID || 'base', state: 'running', metadata: body?.metadata || {}, envdAccessToken: `cube-tok-${seq}`, domain: 'cube.local' };
        sandboxes.set(sandboxID, record);
        sendJson(res, 201, record);
        return;
      }
      const pauseMatch = /^\/sandboxes\/([^/]+)\/pause$/.exec(pathname);
      if (req.method === 'POST' && pauseMatch) {
        const sb = sandboxes.get(pauseMatch[1]);
        if (sb) sb.state = 'paused';
        res.writeHead(204);
        res.end();
        return;
      }
      const resumeMatch = /^\/sandboxes\/([^/]+)\/resume$/.exec(pathname);
      if (req.method === 'POST' && resumeMatch) {
        const sb = sandboxes.get(resumeMatch[1]);
        if (sb) sb.state = 'running';
        sendJson(res, 200, sb || { sandboxID: resumeMatch[1], state: 'running' });
        return;
      }
      const singleMatch = /^\/sandboxes\/([^/]+)$/.exec(pathname);
      if (singleMatch) {
        const id = singleMatch[1];
        if (req.method === 'DELETE') {
          sandboxes.delete(id);
          killSignals.push({ path: pathname, sandboxId: id, timestampMs: Date.now() });
          res.writeHead(204);
          res.end();
          return;
        }
        if (req.method === 'GET') {
          const sb = sandboxes.get(id);
          sendJson(res, sb ? 200 : 404, sb || { error: 'not found' });
          return;
        }
      }
      if (req.method === 'POST' && pathname.includes('process.Process/Start')) {
        if (mode === 'execution_error') { sendJson(res, 500, { error: 'script execution error in sandbox' }); return; }
        if (mode === 'timeout_kill') {
          await waitDelay(res, options.timeoutDelayMs || 12_000, tracker?.activeTimers, tracker?.signal);
          if (res.destroyed || res.writableEnded) return;
          sendJson(res, 200, { exitCode: 124, stdout: '', stderr: 'timed out' });
          return;
        }
        if (mode === 'oversized_output') {
          sendJson(res, 200, { exitCode: 0, stdout: 'A'.repeat(options.oversizedBytes || 2_000_000), stderr: '' });
          return;
        }
        sendJson(res, 200, { exitCode: 0, stdout: 'cube-ok\n', stderr: '' });
        return;
      }
      sendJson(res, 404, { error: `Unknown mock CubeSandbox route: ${req.method} ${pathname}` });
    } catch (err) {
      if (!isBenignSocketError(req, res, err)) sendJson(res, 500, { error: err?.message || 'cube mock error' });
    }
  });
  tracker = trackHttpServer(server);
  await listenLocal(server);
  const { port } = server.address();
  return {
    port, url: `http://127.0.0.1:${port}`, proxyNodeIp: '127.0.0.1', proxyPort: port,
    requests, killSignals, sandboxes, setMode: (nextMode) => { mode = nextMode; }, close: tracker.close,
  };
}

const AGIPKG_STAGE_ALLOWED_ROOT_FILES = new Set([
  'agistack-plugin.json',
  'README.md',
  'LICENSE',
  'icon.svg',
]);

export function stageCustomPrebuiltDir(stageRoot, dir) {
  const manifestPath = path.join(dir, 'agistack-plugin.json');
  if (!fs.existsSync(manifestPath)) return { packDir: dir, stagedDir: null };

  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  } catch {
    return { packDir: dir, stagedDir: null };
  }

  const rawEntry = typeof manifest?.runtime?.entry === 'string'
    ? manifest.runtime.entry.replace(/^\.\//, '')
    : '';
  const hasRootJsEntry = rawEntry.length > 0 && !rawEntry.includes('/') && /\.(?:m?js|cjs)$/i.test(rawEntry);
  const disallowedRootJs = fs.readdirSync(dir, { withFileTypes: true })
    .filter((ent) => ent.isFile() && !AGIPKG_STAGE_ALLOWED_ROOT_FILES.has(ent.name) && /\.(?:m?js|cjs)$/i.test(ent.name))
    .map((ent) => ent.name);

  if (!hasRootJsEntry && disallowedRootJs.length === 0) {
    return { packDir: dir, stagedDir: null };
  }

  const stagedDir = fs.mkdtempSync(path.join(stageRoot, 'custom-'));
  fs.cpSync(dir, stagedDir, { recursive: true });
  const backendDir = path.join(stagedDir, 'backend');
  fs.mkdirSync(backendDir, { recursive: true });

  if (hasRootJsEntry) {
    const srcEntry = path.join(stagedDir, rawEntry);
    const dstEntry = path.join(backendDir, 'entry.mjs');
    if (fs.existsSync(srcEntry)) fs.renameSync(srcEntry, dstEntry);
    manifest.schema_version = '2.1';
    manifest.runtime.entry = 'backend/entry.mjs';
  }

  for (const fileName of disallowedRootJs) {
    if (hasRootJsEntry && fileName === rawEntry) continue;
    const src = path.join(stagedDir, fileName);
    if (!fs.existsSync(src)) continue;
    const dstName = fileName === 'entry.mjs' && fs.existsSync(path.join(backendDir, 'entry.mjs'))
      ? 'legacy-entry.mjs'
      : fileName;
    fs.renameSync(src, path.join(backendDir, dstName));
  }

  fs.writeFileSync(path.join(stagedDir, 'agistack-plugin.json'), `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
  return { packDir: stagedDir, stagedDir };
}

export function createLazySignedKit(kitFactory = signedPackages) {
  let kit = null;
  const customPacks = new Map();
  const getKit = () => { if (!kit) kit = kitFactory(); return kit; };
  return {
    getKit,
    trust: (dataDir, profile) => getKit().trust(dataDir, profile),
    cli: (...args) => getKit().cli(...args),
    packCustom(id, dir, opts = {}) {
      const prebuilt = opts.prebuilt ?? true;
      const cacheKey = opts.cacheKey || `${id}:${dir}`;
      if (customPacks.has(cacheKey)) return customPacks.get(cacheKey);
      const activeKit = getKit();
      const { packDir, stagedDir } = prebuilt
        ? stageCustomPrebuiltDir(activeKit.stage, dir)
        : { packDir: dir, stagedDir: null };
      try {
        const pkg = activeKit.pack(id, packDir, { prebuilt, cacheKey });
        customPacks.set(cacheKey, pkg);
        return pkg;
      } finally {
        if (stagedDir) fs.rmSync(stagedDir, { recursive: true, force: true });
      }
    },
    async install(host, ids, auth) { if (ids && ids.length > 0) await getKit().install(host, ids, auth); },
    async installCustom(host, id, dir, auth, opts = {}) {
      getKit().trust(host.dataDir, host.profile);
      return installLocalPluginAndWait(host, this.packCustom(id, dir, opts), {
        auth, acceptRisk: false, allowIncompatible: Boolean(opts.allowIncompatible),
      });
    },
    cleanup() {
      customPacks.clear();
      if (!kit) return;
      const active = kit;
      kit = null;
      active.cleanup();
    },
  };
}

export async function ensureHostWithPlugins(
  t,
  {
    profile = 'desktop', plugins = [], withMockLlm = false, providerId = 'openai_compatible', model,
    env, extraArgs, dataDir, workspaceDir, kit: externalKit, hostOpts = {}, cleanup: externalCleanup,
    adminEmail: optAdminEmail, adminPassword: optAdminPassword,
  } = {},
) {
  const cleanup = externalCleanup || registerCleanup(t);
  const ownKit = !externalKit && plugins.length > 0;
  const kit = externalKit || (plugins.length > 0 ? createLazySignedKit() : null);
  if (ownKit && kit) cleanup.add(() => kit.cleanup());

  let mockLlm = null;
  if (withMockLlm) {
    mockLlm = await startMockLlm();
    cleanup.add(() => mockLlm.close());
  }

  let host;
  let adminAuth;
  let adminLogin;
  const adminEmail = optAdminEmail || 'superadmin@agistack.test';
  const adminPassword = optAdminPassword || 'SuperAdminPass#2026';

  if (profile === 'cloud') {
    host = await startHost({
      profile: 'cloud', bootstrapAdminEmail: adminEmail, bootstrapAdminPassword: adminPassword,
      env, extraArgs, dataDir, workspaceDir, ...hostOpts,
    });
    cleanup.add(() => host.stop());
    const loginRes = await host.login({ email: adminEmail, password: adminPassword });
    assert.equal(loginRes.status, 200, `Superadmin login failed (${loginRes.status}): ${loginRes.text}`);
    assert.ok(loginRes.json?.token, 'Expected token from superadmin login');
    adminLogin = loginRes.json;
    adminAuth = { bearer: loginRes.json.token };
  } else {
    host = await startHost({ profile, env, extraArgs, dataDir, workspaceDir, ...hostOpts });
    cleanup.add(() => host.stop());
  }

  if (kit && plugins.length > 0) await kit.install(host, plugins, adminAuth);
  if (mockLlm) {
    const cfg = await host.configureMockLlm(mockLlm, {
      provider_id: providerId, model: model || (providerId === 'anthropic' ? 'claude-sonnet-4-6' : 'mock-gpt-4'),
      api_key: 'sk-mock-e2e', activate: true, auth: adminAuth,
    });
    assert.equal(cfg.ok, true, `Expected mock LLM configure ok, got: ${JSON.stringify(cfg)}`);
  }
  return { host, mockLlm, cleanup, kit, adminAuth, adminEmail, adminPassword, adminLogin };
}

export async function sendWsTurnAndWait(
  host, { sessionId, message, auth, operationId, timeoutMs = DEFAULT_TIMEOUT_MS } = {},
) {
  const { ticket } = await host.issueWsTicket(auth);
  const ws = await connectTicketWs(
    `${host.wsUrl}/api/v1/ws?ticket=${encodeURIComponent(ticket)}&session_id=${encodeURIComponent(sessionId)}`,
    { timeoutMs },
  );
  try {
    ws.sendJson({ type: 'subscribe', session_id: sessionId });
    await ws.waitForJson((f) => f.wire === 'projection' && f.session_id === sessionId, timeoutMs);
    const cmd = { type: 'send_message', session_id: sessionId, message };
    if (operationId) cmd.operation_id = operationId;
    ws.sendJson(cmd);
    await waitUntil(
      () => ws.jsonFrames.some(
        (f) => (f.wire === 'session_event' && f.session_id === sessionId && f.event?.payload?.type === 'turn_end') ||
          (f.wire === 'error' && (!f.session_id || f.session_id === sessionId)),
      ),
      { timeoutMs, intervalMs: 30, label: `ws turn completion for ${sessionId}` },
    );
    return [...ws.jsonFrames];
  } finally {
    await ws.close();
  }
}
