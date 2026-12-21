import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import {
  E2E_ROOT,
  REPO_ROOT,
  allocateFreePort,
  assertBinaryExists,
  createCleanupStack,
  createEphemeralDirs,
  randomSecret,
  sleep,
} from './lib/env.mjs';
import {
  computeSecretFingerprint,
  createBrokenJsWasmPluginPackage,
  createForeignSqliteDb,
  createWasmPluginPackage,
  openSqliteReadOnly,
  startLoopbackCanaryServer,
  startMockMarketServer,
} from './lib/fixtures.mjs';
import { startHost, startHostExpectFailure } from './lib/host_process.mjs';
import { TIER_FILES, scanTestInventory, validateInventoryCoverage } from './lib/inventory.mjs';
import {
  McpStdioClient,
  startMockBrowserBridgeServer,
  writeMockAnnotatedMcpServer,
} from './lib/mcp_stdio.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { createSteerBarrier, registerCleanup } from './lib/scenario_helpers.mjs';
import {
  extractRustTsExportsFromSource,
  findMatchingDelimiter,
  stripJsComments,
} from './lib/source_parsers.mjs';
import {
  auditClippyExemptions,
  auditDesktopElectron,
  findWebHostImportViolations,
  hasCargoDependency,
} from './lib/static_audit.mjs';
import {
  computeWsAcceptKey,
  connectRawWs,
  connectRawWsExpectRejection,
  connectTicketWs,
  encodeWsFrame,
  openSseStream,
} from './lib/ws_client.mjs';

test('SELF-01: env helpers (port allocation, mktemp lifecycle, LIFO cleanup, missing binary check)', async () => {
  const port = await allocateFreePort();
  assert.ok(Number.isInteger(port) && port > 0 && port < 65536);
  assert.equal(randomSecret(32).length, 64);

  const dirs = await createEphemeralDirs('agistack-self-');
  assert.equal(fs.existsSync(dirs.dataDir), true);
  assert.equal(fs.existsSync(dirs.workspaceDir), true);
  await dirs.cleanup();
  assert.equal(fs.existsSync(dirs.rootDir), false);

  const order = [];
  const stack = createCleanupStack();
  stack.add(() => order.push('first'));
  stack.add(() => order.push('second'));
  await stack.runAll();
  assert.deepEqual(order, ['second', 'first']);

  const prev = process.env.AGISTACK_HOST_BIN;
  process.env.AGISTACK_HOST_BIN = '/nonexistent/path/agistack-host-missing';
  try {
    assert.throws(() => assertBinaryExists('host'), /Missing compiled binary/);
  } finally {
    if (prev === undefined) delete process.env.AGISTACK_HOST_BIN;
    else process.env.AGISTACK_HOST_BIN = prev;
  }
});

test('SELF-02: Mock LLM protocols, error boundary, null turn 500, timer cleanup, surrogate pairs, and async steer barrier', async (t) => {
  const cleanup = registerCleanup(t);
  const mockLlm = await startMockLlm();
  cleanup.add(() => mockLlm.close());

  const modelsRes = await fetch(`${mockLlm.openaiBaseUrl}/models`);
  assert.equal(modelsRes.status, 200);
  assert.ok((await modelsRes.json()).data.some((m) => m.id === 'mock-gpt-4'));

  // OpenAI Chat with surrogate pair at argument midpoint.
  const surrogateArg = { k: '\uD834\uDD1Ebbbb' };
  mockLlm.enqueueTurn({
    reasoning: 'Thinking step',
    text: ['Hello ', 'world'],
    toolCalls: [
      { id: 'call_a', name: 'read', arguments: surrogateArg },
      { id: 'call_b', name: 'glob', arguments: { pattern: '*.txt' } },
    ],
    usage: { prompt_tokens: 150, completion_tokens: 35, cached_tokens: 40 },
    chunkDelayMs: 15,
  });

  const t0 = Date.now();
  const chatRes = await fetch(`${mockLlm.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ model: 'mock-gpt-4', messages: [{ role: 'user', content: 'hi' }] }),
  });
  assert.equal(chatRes.status, 200);
  const chatText = await chatRes.text();
  assert.ok(Date.now() - t0 >= 40, 'Expected slow chunk dripping delay');
  assert.match(chatText, /"reasoning_content":"Thinking step"/);
  assert.match(chatText, /data: \[DONE\]/);

  // Reassemble tool_call_0 arguments and verify zero lone UTF-16 surrogates in any chunk.
  const argParts = [];
  for (const line of chatText.split('\n')) {
    if (!line.startsWith('data: {')) continue;
    const obj = JSON.parse(line.slice(6));
    const tc0 = obj.choices?.[0]?.delta?.tool_calls?.find((c) => c.index === 0);
    if (tc0?.function?.arguments) {
      assert.equal(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(tc0.function.arguments), false);
      argParts.push(tc0.function.arguments);
    }
  }
  assert.deepEqual(JSON.parse(argParts.join('')), surrogateArg);

  // OpenAI Responses & Anthropic Messages.
  mockLlm.enqueueTurn({
    text: 'Responses output',
    toolCalls: [{ id: 'call_resp', name: 'list', arguments: { path: '.' } }],
  });
  const respText = await (await fetch(`${mockLlm.openaiBaseUrl}/responses`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ model: 'gpt-4.1', input: 'hi' }),
  })).text();
  assert.match(respText, /event: response\.completed/);

  mockLlm.enqueueTurn({
    thinking: 'Deep reasoning',
    signature: 'sig_test_999',
    text: 'Claude final',
    usage: { input_tokens: 50, cache_read_input_tokens: 1000, cache_creation_input_tokens: 200, output_tokens: 33 },
  });
  const anthText = await (await fetch(`${mockLlm.anthropicBaseUrl}/v1/messages`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'x-api-key': 'sk-ant-test' },
    body: JSON.stringify({ model: 'claude-sonnet-4-6', messages: [] }),
  })).text();
  assert.match(anthText, /"cache_read_input_tokens":1000/);
  assert.match(anthText, /"signature":"sig_test_999"/);

  // Regression: throwing script returns HTTP 500 JSON (zero unhandled rejection).
  mockLlm.enqueueScript(() => {
    throw new Error('script-boom');
  });
  const errRes = await fetch(`${mockLlm.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  assert.equal(errRes.status, 500);
  assert.match(await errRes.text(), /script-boom/);

  // Regression: setDefaultTurn(null) and script returning null return HTTP 500 cleanly (no hang).
  mockLlm.setDefaultTurn(null);
  const emptyRes = await fetch(`${mockLlm.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  assert.equal(emptyRes.status, 500);
  mockLlm.enqueueScript(() => null);
  const nullScriptRes = await fetch(`${mockLlm.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  assert.equal(nullScriptRes.status, 500);

  // Regression: raw TCP RST mid-body does not crash server.
  await new Promise((resolve) => {
    const sock = net.connect(mockLlm.port, '127.0.0.1', () => {
      sock.write('POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100\r\n\r\n{"partial":');
      setTimeout(() => {
        sock.resetAndDestroy?.();
        if (!sock.destroyed) sock.destroy();
        resolve();
      }, 20);
    });
    sock.on('error', () => resolve());
  });
  await sleep(30);

  // Regression: async onChunkSent Promise barrier holds chunk 1 until released.
  const barrier = createSteerBarrier(3000);
  let secondSentAt = 0;
  mockLlm.enqueueTurn({
    text: ['c0 ', 'c1 '],
    onChunkSent: (idx) => {
      if (idx === 1) secondSentAt = Date.now();
      return barrier.onChunkSent(idx);
    },
  });
  const gatedFetch = fetch(`${mockLlm.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  await barrier.firstChunkSent;
  await sleep(80);
  assert.equal(secondSentAt, 0, 'Chunk 1 must remain gated while barrier is unreleased');
  const releaseAt = Date.now();
  barrier.release();
  const gatedText = await (await gatedFetch).text();
  assert.ok(secondSentAt >= releaseAt, 'Chunk 1 should send only after barrier release');
  assert.match(gatedText, /c1 /);

  // Regression: aborting long chunkDelayMs + closing server exits promptly without leaked ref timers.
  const slowMock = await startMockLlm();
  slowMock.enqueueTurn({ text: ['a', 'b'], chunkDelayMs: 10_000 });
  const ac = new AbortController();
  const slowReq = fetch(`${slowMock.openaiBaseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
    signal: ac.signal,
  }).catch(() => {});
  await sleep(30);
  ac.abort();
  await slowReq;
  const closeStart = Date.now();
  await slowMock.close();
  assert.ok(Date.now() - closeStart < 1000, 'Slow mock close must cancel pending delay timers promptly');
});

test('SELF-03: RFC 6455 framing (16-bit, 64-bit, fragmented), half-open Close, malformed head/data, and error latch', async (t) => {
  const cleanup = registerCleanup(t);
  const bridge = await startMockBrowserBridgeServer({ expectedToken: 'tok-secret-42' });
  cleanup.add(() => bridge.close());

  const rejection = await connectRawWsExpectRejection(bridge.wsUrl, {
    headers: { Authorization: 'Bearer wrong-token' },
  });
  assert.equal(rejection.status, 401);

  const rawWs = await connectRawWs(bridge.wsUrl, {
    headers: { Authorization: 'Bearer tok-secret-42' },
  });
  cleanup.add(() => rawWs.close());

  rawWs.sendJson({ echo: 'hello-rfc6455' });
  assert.equal((await rawWs.waitForJson((m) => m.echoed === 'hello-rfc6455', 5000)).echoed, 'hello-rfc6455');
  rawWs.sendPing('alive-check');
  assert.equal((await rawWs.waitForPong((b) => b.toString('utf8') === 'alive-check', 5000)).toString('utf8'), 'alive-check');

  // Native ticket WS.
  const openBridge = await startMockBrowserBridgeServer();
  cleanup.add(() => openBridge.close());
  const nativeWs = await connectTicketWs(`${openBridge.wsUrl}?ticket=demo-ticket`);
  cleanup.add(() => nativeWs.close());
  nativeWs.sendJson({ echo: 'native-ws-ok' });
  assert.equal((await nativeWs.waitForJson((m) => m.echoed === 'native-ws-ok', 5000)).echoed, 'native-ws-ok');

  // Custom raw WS server testing 16-bit, 64-bit, fragmented+interleaved ping, half-open Close, and malformed length.
  const customSockets = new Set();
  const customSrv = http.createServer();
  customSrv.on('upgrade', (req, socket) => {
    customSockets.add(socket);
    socket.once('close', () => customSockets.delete(socket));
    const accept = computeWsAcceptKey(req.headers['sec-websocket-key']);
    const hdr = `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`;
    if (req.url === '/bad-head') {
      const badFrame = Buffer.from([0x81, 127, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
      socket.write(Buffer.concat([Buffer.from(hdr), badFrame]));
      return;
    }
    socket.write(hdr);
    if (req.url === '/frames') {
      socket.write(encodeWsFrame({ opcode: 0x1, payload: Buffer.from(JSON.stringify({ s16: 'a'.repeat(2000) })), masked: false }));
      socket.write(encodeWsFrame({ opcode: 0x1, payload: Buffer.from(JSON.stringify({ s64: 'b'.repeat(70_000) })), masked: false }));
      socket.write(encodeWsFrame({ opcode: 0x1, payload: Buffer.from('{"frag":"hel'), masked: false, fin: false }));
      socket.write(encodeWsFrame({ opcode: 0x9, payload: Buffer.from('mid-ping'), masked: false, fin: true }));
      socket.write(encodeWsFrame({ opcode: 0x0, payload: Buffer.from('lo"}'), masked: false, fin: true }));
    } else if (req.url === '/half-open-close') {
      socket.write(encodeWsFrame({ opcode: 0x1, payload: Buffer.from('{"beforeClose":true}'), masked: false }));
      setTimeout(() => {
        if (!socket.destroyed) socket.write(encodeWsFrame({ opcode: 0x8, payload: Buffer.alloc(0), masked: false }));
      }, 30);
    } else if (req.url === '/bad-data') {
      setTimeout(() => {
        if (!socket.destroyed) socket.write(Buffer.from([0x81, 127, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]));
      }, 20);
    }
  });
  await new Promise((r) => customSrv.listen(0, '127.0.0.1', r));
  cleanup.add(async () => {
    for (const s of customSockets) s.destroy();
    await new Promise((r) => customSrv.close(r));
  });
  const baseWs = `ws://127.0.0.1:${customSrv.address().port}`;

  // 16-bit, 64-bit, fragmented + interleaved Ping.
  const fws = await connectRawWs(`${baseWs}/frames`);
  cleanup.add(() => fws.close());
  assert.equal((await fws.waitForJson((m) => m.s16?.length === 2000, 5000)).s16.length, 2000);
  assert.equal((await fws.waitForJson((m) => m.s64?.length === 70_000, 5000)).s64.length, 70_000);
  assert.equal((await fws.waitForJson((m) => m.frag === 'hello', 5000)).frag, 'hello');

  // Half-open Close frame rejects pending waiter promptly AND latches error while preserving buffered items.
  const cws = await connectRawWs(`${baseWs}/half-open-close`);
  cleanup.add(() => cws.close());
  const closeT0 = Date.now();
  await assert.rejects(() => cws.waitForJson((m) => m.never === true, 3000), /closed/i);
  assert.ok(Date.now() - closeT0 < 1000, 'Half-open Close frame must reject waiters immediately');
  assert.equal((await cws.waitForJson((m) => m.beforeClose === true, 200)).beforeClose, true);
  const latchT0 = Date.now();
  await assert.rejects(() => cws.waitForJson((m) => m.stillMissing === true, 3000), /closed/i);
  assert.ok(Date.now() - latchT0 < 200, 'Terminal close error must latch for subsequent waitFor calls');

  // Malformed oversized frame in head rejects connectRawWs; in data rejects waiters without uncaught exception.
  await assert.rejects(() => connectRawWs(`${baseWs}/bad-head`), /exceeds max safe length/i);
  const bws = await connectRawWs(`${baseWs}/bad-data`);
  cleanup.add(() => bws.close());
  await assert.rejects(() => bws.waitForJson(() => true, 2000), /exceeds max safe length/i);
});

test('SELF-04: SSE stream parser handles multi-event streams, 401, trailing EOF data line, and close error latch', async (t) => {
  const cleanup = registerCleanup(t);
  const server = http.createServer((req, res) => {
    if (req.url === '/eof-no-newline') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      res.end('data: {"final":true}');
      return;
    }
    if (req.headers.authorization !== 'Bearer sse-ok') {
      res.writeHead(401, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'unauthorized' }));
      return;
    }
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
    res.write(': keepalive comment\n\n');
    res.write('id: 1\nevent: host_event\ndata: {"topic":"e2e.alpha","val":123}\n\n');
    setTimeout(() => {
      if (!res.destroyed) res.write('id: 2\nevent: host_event\ndata: {"topic":"e2e.alpha","val":456}\n\n');
    }, 30);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  cleanup.add(() => {
    server.closeAllConnections?.();
    return new Promise((resolve) => server.close(() => resolve()));
  });
  const base = `http://127.0.0.1:${server.address().port}`;

  const denied = await openSseStream(`${base}/stream`, { headers: {} });
  assert.equal(denied.ok, false);
  assert.equal(denied.status, 401);
  await denied.close();

  const stream = await openSseStream(`${base}/stream`, { headers: { Authorization: 'Bearer sse-ok' } });
  cleanup.add(() => stream.close());
  assert.equal((await stream.waitForEvent((ev) => ev.json?.val === 123, 5000)).id, '1');
  assert.equal((await stream.waitForEvent((ev) => ev.json?.val === 456, 5000)).json.topic, 'e2e.alpha');
  await stream.close();

  // Regression: trailing data: line lacking trailing \n is flushed on EOF and subsequent waitForEvent rejects immediately.
  const eofStream = await openSseStream(`${base}/eof-no-newline`);
  cleanup.add(() => eofStream.close());
  const finalEv = await eofStream.waitForEvent((ev) => ev.json?.final === true, 2000);
  assert.equal(finalEv.json.final, true);
  await assert.rejects(() => eofStream.waitForEvent((ev) => ev.json?.missing === true, 2000), /closed/i);
});

test('SELF-05: McpStdioClient round-trip, ENOENT spawn error, stdin EPIPE, and close() pending rejection', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-mcp-self-');
  cleanup.add(() => dirs.cleanup());

  const srv = await writeMockAnnotatedMcpServer(dirs.rootDir);
  const client = new McpStdioClient({ command: srv.command, args: srv.args });
  cleanup.add(() => client.close());

  const init = await client.initialize();
  assert.equal(init.result.protocolVersion, '2025-03-26');
  client.sendRawLine('');
  client.sendRawLine('{not-valid-json');

  const toolsResp = await client.listTools();
  const byName = Object.fromEntries(toolsResp.result.tools.map((tool) => [tool.name, tool]));
  assert.equal(byName.probe_read.annotations.readOnlyHint, true);
  assert.equal(byName.probe_mutate.annotations.destructiveHint, true);
  assert.equal((await client.callTool('probe_read', { key: 'k1' })).result.isError, false);
  assert.equal((await client.request('ping', {})).error.code, -32601);

  // Regression: ENOENT rejects cleanly without unhandled EventEmitter 'error' crash.
  const enoentClient = new McpStdioClient({ command: '/nonexistent/mcp-bin-xyz', args: [] });
  cleanup.add(() => enoentClient.close());
  await assert.rejects(() => enoentClient.request('initialize', {}, { timeoutMs: 2000 }), /ENOENT|error|closed/i);

  // Regression: EPIPE against immediately-exiting child does not crash Node.
  const fastExit = new McpStdioClient({ command: process.execPath, args: ['-e', 'process.exit(0)'] });
  cleanup.add(() => fastExit.close());
  await sleep(40);
  await assert.rejects(() => fastExit.request('initialize', {}, { timeoutMs: 1000 }), /closed|exited/i);

  // Regression: close() rejects still-pending requests promptly.
  const silentChild = new McpStdioClient({ command: process.execPath, args: ['-e', 'setInterval(() => {}, 1000)'] });
  cleanup.add(() => silentChild.close());
  const pendingAssertion = assert.rejects(
    silentChild.request('tools/list', {}, { timeoutMs: 5000 }),
    /closed|exited/i,
  );
  await silentChild.close();
  await pendingAssertion;
});

test('SELF-06: WASM fixtures (handleRoute fields), broken JS, SQLite foreign DB, Mock Market, and loopback canary', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-fix-self-');
  cleanup.add(() => dirs.cleanup());

  const pkg = await createWasmPluginPackage(dirs.rootDir);
  const manifest = JSON.parse(await fsp.readFile(pkg.manifestPath, 'utf8'));
  assert.equal(manifest.schema_version, '2.0');
  assert.equal(path.basename(pkg.manifestPath), 'agistack-plugin.json');

  const checkValid = spawnSync(process.execPath, ['--check', pkg.entryPath], { encoding: 'utf8' });
  assert.equal(checkValid.status, 0, checkValid.stderr);

  // Execute generated handleRoute in a VM context to verify all enriched fields.
  const entryCode = await fsp.readFile(pkg.entryPath, 'utf8');
  const ctx = vm.createContext({});
  vm.runInContext(entryCode, ctx);
  const routeOut = await ctx.handleRoute(
    { method: 'POST', path: '/echo', body: { nonce: 'n1' }, principal: { role: 'member' } },
    { prefix: 'p1', api_token: 's3cr3t' },
  );
  assert.equal(routeOut.body.ok, true);
  assert.equal(routeOut.body.has_headers, false);
  assert.equal(routeOut.body.has_secret, true);
  assert.equal(routeOut.body.secret_fp, computeSecretFingerprint('s3cr3t'));
  assert.match(routeOut.body.req_serialized, /"nonce":"n1"/);

  const brokenPkg = await createBrokenJsWasmPluginPackage(dirs.rootDir);
  assert.notEqual(spawnSync(process.execPath, ['--check', brokenPkg.entryPath]).status, 0);

  const dbPath = path.join(dirs.dataDir, 'foreign.db');
  createForeignSqliteDb(dbPath, 0x12345678);
  const roDb = openSqliteReadOnly(dbPath);
  cleanup.add(() => roDb.close());
  assert.equal(roDb.prepare('PRAGMA application_id').get().application_id, 0x12345678);

  const market = await startMockMarketServer();
  cleanup.add(() => market.close());
  assert.equal((await (await fetch(market.indexUrl)).json()).packages[0].id, 'demo-remote-wasm');

  const canary = await startLoopbackCanaryServer();
  cleanup.add(() => canary.close());
  assert.equal(canary.getHitCount(), 0);
  await fetch(canary.url);
  assert.equal(canary.getHitCount(), 1);
});

test('SELF-07: host_process readiness, 300 KiB stdout drain, body timeout, startHostExpectFailure guards, and zero dir leak', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-host-self-');
  cleanup.add(() => dirs.cleanup());

  const okBin = path.join(dirs.rootDir, 'fake-host-ok.mjs');
  const failBin = path.join(dirs.rootDir, 'fake-host-fail.mjs');
  const silentBin = path.join(dirs.rootDir, 'fake-host-silent.mjs');
  const abortBin = path.join(dirs.rootDir, 'fake-host-abort.mjs');

  await fsp.writeFile(
    okBin,
    `#!/usr/bin/env node
import http from 'node:http';
const server = http.createServer((req, res) => {
  if (req.url === '/health') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ status: 'ok', secret_seen: req.headers['x-agistack-ipc-secret'] || null }));
    return;
  }
  if (req.url === '/flood-stdout') {
    for (let i = 0; i < 300; i += 1) process.stdout.write('X'.repeat(1024) + '\\n');
    process.stdout.write('POST_READY_FLOOD_DONE\\n');
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ flooded: true }));
    return;
  }
  if (req.url === '/stall-body') {
    res.writeHead(200, { 'Content-Type': 'text/plain' });
    res.write('partial');
    return;
  }
  res.writeHead(404);
  res.end();
});
server.listen(0, '127.0.0.1', () => {
  const { port } = server.address();
  process.stdout.write(JSON.stringify({ ready: true, profile: 'desktop', port, url: 'http://127.0.0.1:' + port }) + '\\n');
});
process.on('SIGTERM', () => { server.closeAllConnections?.(); server.close(() => process.exit(0)); });
`,
    { mode: 0o755 },
  );
  await fsp.writeFile(failBin, '#!/usr/bin/env node\nprocess.stderr.write("invalid SECRET_KEY\\n");\nprocess.exit(2);\n', { mode: 0o755 });
  await fsp.writeFile(silentBin, '#!/usr/bin/env node\nsetInterval(() => {}, 1000);\n', { mode: 0o755 });
  await fsp.writeFile(abortBin, '#!/usr/bin/env node\nprocess.kill(process.pid, "SIGABRT");\n', { mode: 0o755 });

  const prevBin = process.env.AGISTACK_HOST_BIN;
  cleanup.add(() => {
    if (prevBin === undefined) delete process.env.AGISTACK_HOST_BIN;
    else process.env.AGISTACK_HOST_BIN = prevBin;
  });

  process.env.AGISTACK_HOST_BIN = okBin;
  const host = await startHost({ profile: 'desktop', ipcSecret: 'ipc-self-secret' });
  cleanup.add(() => host.stop());
  const health = await host.json('GET', '/health');
  assert.equal(health.secret_seen, 'ipc-self-secret');

  // Regression: 300 KiB post-ready stdout drains cleanly without pipe deadlock and populates getStdout().
  const floodRes = await host.json('GET', '/flood-stdout', { timeoutMs: 5000 });
  assert.equal(floodRes.flooded, true);
  await sleep(30);
  assert.match(host.getStdout(), /POST_READY_FLOOD_DONE/);

  // Regression: stalled response body obeys timeoutMs.
  await assert.rejects(() => host.request('GET', '/stall-body', { timeoutMs: 150 }), /abort/i);
  await host.stop();

  // Regression: startHostExpectFailure rejects alive ready child (fail-fast), silent alive child, and SIGABRT child.
  const readyT0 = Date.now();
  await assert.rejects(() => startHostExpectFailure({ profile: 'desktop', bootTimeoutMs: 4000 }), /ready JSON/i);
  assert.ok(Date.now() - readyT0 < 2000, 'startHostExpectFailure must fail fast when ready JSON is emitted');

  process.env.AGISTACK_HOST_BIN = silentBin;
  await assert.rejects(() => startHostExpectFailure({ profile: 'cloud', bootTimeoutMs: 250 }), /stayed alive/i);

  process.env.AGISTACK_HOST_BIN = abortBin;
  await assert.rejects(() => startHostExpectFailure({ profile: 'cloud', bootTimeoutMs: 2000 }), /signal=SIGABRT/i);

  process.env.AGISTACK_HOST_BIN = failBin;
  const failed = await startHostExpectFailure({ profile: 'cloud', secretKey: 'short' });
  assert.equal(failed.exitCode, 2);
  assert.equal(failed.signal, null);
  assert.match(failed.stderr, /invalid SECRET_KEY/);

  // Regression: missing binary leaks zero /tmp/agistack-* dirs.
  const listTmp = () => new Set(fs.readdirSync(os.tmpdir()).filter((n) => n.startsWith('agistack-')));
  const beforeTmp = listTmp();
  process.env.AGISTACK_HOST_BIN = '/nonexistent/agistack-host-leak-check';
  await assert.rejects(() => startHost({ profile: 'desktop' }), /Missing compiled binary/);
  await assert.rejects(() => startHostExpectFailure({ profile: 'cloud' }), /Missing compiled binary/);
  const leaked = [...listTmp()].filter((n) => !beforeTmp.has(n));
  assert.deepEqual(leaked, [], `Leaked temp directories on missing binary: ${leaked.join(', ')}`);
});

test('SELF-08: static_audit parsers handle real Electron 7 handlers, unguarded handlers, Rust ts-rs, relative web imports, Cargo TOML, and Clippy', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-audit-self-');
  cleanup.add(() => dirs.cleanup());

  // Real repo Electron check: must detect all >= 7 ipcMain.handle handlers and clean preload.
  const realDesk = auditDesktopElectron(REPO_ROOT);
  assert.ok(realDesk.ipcHandlerCount >= 7, `Expected >= 7 real IPC handlers, got ${realDesk.ipcHandlerCount}`);
  assert.equal(realDesk.preloadExposesRawIpcRenderer, false);

  // Synthetic Electron mutations: unguarded, template-literal N1, inline TS return types M1-R, and raw ipcRenderer.
  const synDesk = path.join(dirs.rootDir, 'syn-desk');
  await fsp.mkdir(path.join(synDesk, 'apps/desktop/electron'), { recursive: true });
  await fsp.writeFile(
    path.join(synDesk, 'apps/desktop/electron/main.ts'),
    `function resolveSafeTarget(rawPath: unknown): { ok: boolean; realPath?: string } {\n` +
      `  return { ok: Boolean(checkPath(String(rawPath)) && helper(String(rawPath))) };\n}\n` +
      `async function checkPath(p: string): Promise<{ ok: boolean }> {\n` +
      `  return { ok: fs.realpathSync(p).startsWith(allowedWorkspaceRoots[0]) };\n}\n` +
      `function helper(p) { return (fs.statSync(p).mode & 0o111) === 0; }\n` +
      `ipcMain.handle('vuln:unprotected', () => true);\n` +
      `ipcMain.handle('safe:guarded', (e) => { assertTrustedSender(e); return true; });\n` +
      `ipcMain.handle('vuln:commented', (e) => { // assertTrustedSender(e);\n return false; });\n` +
      `ipcMain.handle('vuln:tpl-open', () => { const s = \`outer \${\`inner (\`}\`; return s; });\n` +
      `ipcMain.handle('safe:tpl-close', (e) => { const s = \`outer \${\`inner )\`}\`; assertTrustedSender(e); return s; });\n` +
      `ipcMain.handle('desktop:open-in-app', (e, p) => { assertTrustedSender(e); return resolveSafeTarget(p); });\n`,
  );
  await fsp.writeFile(
    path.join(synDesk, 'apps/desktop/electron/preload.ts'),
    `import { contextBridge, ipcRenderer } from 'electron';\n` +
      `contextBridge.exposeInMainWorld('api', { get: () => ipcRenderer.invoke('x'), rawIpc: ipcRenderer });\n`,
  );
  const synReport = auditDesktopElectron(synDesk);
  assert.equal(synReport.ipcHandlerCount, 6);
  assert.deepEqual(
    synReport.handlersWithoutTrustedSender.sort(),
    ['vuln:commented', 'vuln:tpl-open', 'vuln:unprotected'],
  );
  assert.equal(synReport.preloadExposesRawIpcRenderer, true);
  assert.match(synReport.openInAppContext, /\brealpathSync\b/);
  assert.match(synReport.openInAppContext, /0o111/);
  assert.match(synReport.openInAppContext, /allowedWorkspaceRoots/);

  // Rust ts-rs parser: doc comments, split attrs, export_to, cfg(test) with [u8; 4] (N5), '\'' & cr#"..."# (N4).
  const rustSrc = `
    #[derive(TS)]
    #[ts(export)]
    /// Doc comment between attr and struct
    pub struct DocCommentedDto { pub id: String }

    #[ts(rename = "RenamedAboveDto")]
    #[ts(export)]
    pub struct InternalAbove {}

    #[ts(export)]
    #[ts(rename = "RenamedBelowDto")]
    pub struct InternalBelow {}

    #[ts(export, export_to = "CustomOut.ts")]
    pub type AliasDto = String;

    #[cfg(test)]
    fn mid_file_test_helper(buf: [u8; 4]) -> [u8; 4] {
      #[ts(export)]
      pub struct LeakedFromFnDto {}
      buf
    }

    #[ts(export)]
    pub enum AfterCfgTestEnum { A }

    #[cfg(test)]
    mod tests {
      fn edge_literals() { let _ = ('\\'','}'); let _ = cr#"foo\\"#; }
      #[ts(export)]
      pub struct TestOnlyIgnoredDto {}
    }

    #[ts(export)]
    pub struct ProdAfterRawCstr {}
  `;
  assert.deepEqual(
    [...extractRustTsExportsFromSource(rustSrc)].sort(),
    [
      'AfterCfgTestEnum',
      'CustomOut',
      'DocCommentedDto',
      'ProdAfterRawCstr',
      'RenamedAboveDto',
      'RenamedBelowDto',
    ],
  );

  // Relative web host imports, JSX closing tags (N2), and ++/--/.prop/if-regex edge cases (N3).
  const synWeb = path.join(dirs.rootDir, 'syn-web');
  await fsp.mkdir(path.join(synWeb, 'apps/web/src/host/sub'), { recursive: true });
  await fsp.writeFile(
    path.join(synWeb, 'apps/web/src/host/sub/Bad.tsx'),
    `// Migrated off @/services/apiClient\nimport { a } from '../../services/apiClient';\n` +
      `import { s } from '../../stores/app';\n` +
      `export const C = () => <div>hello</div>; // import x from "@/stores/auth"\n` +
      `export const P = () => <div>Panel</div> /*\n import bad from "@/stores/panel";\n*/;\n` +
      `export const F = () => <><span>ok</span></>; // import y from "@/stores/frag"\n` +
      `const incDiv = x++ / y; // import z from "@/stores/inc"\n` +
      `const decDiv = y-- / z; // import w from "@/stores/dec"\n` +
      `const propDiv = obj.return / 2; // import p from "@/stores/prop"\n` +
      `if (ok) /foo[/*]bar/.test(s);\nimport leaked from "@/stores/leaked";\n`,
  );
  const webViol = findWebHostImportViolations(synWeb);
  assert.deepEqual(
    webViol.violations.map((v) => v.specifier).sort(),
    ['../../services/apiClient', '../../stores/app', '@/stores/leaked'],
  );
  assert.equal(stripJsComments('<div>hi</div>; // secret').includes('secret'), false);
  const divSrc = 'call(() => { const x = a++ / b; const s = "a/)"; return 1; }) + end';
  assert.equal(divSrc.slice(findMatchingDelimiter(divSrc, 4, '(', ')') + 1), ' + end');

  // Cargo TOML dependency forms including dotted keys (keyring.version = "2").
  const tomlPath = path.join(dirs.rootDir, 'Cargo.toml');
  await fsp.writeFile(
    tomlPath,
    `[package]\nname = "agistack-core"\n[dependencies]\nkeyring.version = "2"\n` +
      `secret-service.workspace = true\n[target.'cfg(unix)'.dependencies.oo7]\nversion = "0.3"\n` +
      `[dev-dependencies]\nalias = { package = "agistack-core", path = "../core" }\n`,
  );
  assert.equal(hasCargoDependency(tomlPath, 'keyring'), true);
  assert.equal(hasCargoDependency(tomlPath, 'secret-service'), true);
  assert.equal(hasCargoDependency(tomlPath, 'oo7'), true);
  assert.equal(hasCargoDependency(tomlPath, 'agistack-core'), true);
  assert.equal(hasCargoDependency(tomlPath, 'nonexistent-dep'), false);

  // Multi-lint Clippy allow and Makefile -A clippy::*.
  const synClippy = path.join(dirs.rootDir, 'syn-clippy');
  await fsp.mkdir(path.join(synClippy, 'tests/unit'), { recursive: true });
  await fsp.writeFile(path.join(synClippy, 'Makefile'), 'lint:\n\tcargo clippy -- -A clippy::too_many_arguments\n');
  await fsp.writeFile(path.join(synClippy, 'tests/unit/sample.rs'), '#[allow(dead_code, clippy::await_holding_lock)]\nfn f() {}\n');
  assert.equal(auditClippyExemptions(synClippy).violations.length, 2);
});

test('SELF-09: runner CLI validation (--tier, --filter) and inventory hygiene + misplaced tier detection', async (t) => {
  const cleanup = registerCleanup(t);
  const inventory = scanTestInventory();
  const validation = validateInventoryCoverage(inventory);
  assert.equal(validation.ok, true, `Inventory validation failed: ${validation.failures.join('; ')}`);
  assert.equal(inventory.total, 156);
  assert.deepEqual(inventory.countsByTier, { 1: 62, 2: 60, 3: 24, 4: 10 });

  const runnerPath = path.join(E2E_ROOT, 'runner.mjs');
  const listProc = spawnSync(process.execPath, [runnerPath, '--list', '--json'], { encoding: 'utf8' });
  assert.equal(listProc.status, 0, listProc.stderr);
  assert.equal(JSON.parse(listProc.stdout).total, inventory.total);

  // Regression: invalid trailing chars on --tier and zero-match --filter exit 2.
  const badTier = spawnSync(process.execPath, [runnerPath, '--tier', '1abc', '--list'], { encoding: 'utf8' });
  assert.equal(badTier.status, 2);
  const noMatch = spawnSync(process.execPath, [runnerPath, '--tier', '1', '--filter', 'ZZZZ_NO_MATCH_9999'], { encoding: 'utf8' });
  assert.equal(noMatch.status, 2);
  assert.match(noMatch.stderr, /matched 0 tests/i);

  // Regression: inventory catches test.skip, multiline skip:true, assert.strictEqual(true), and misplaced tier IDs.
  const dirs = await createEphemeralDirs('agistack-inv-self-');
  cleanup.add(() => dirs.cleanup());
  await fsp.mkdir(path.join(dirs.rootDir, 'tiers'), { recursive: true });
  for (const rels of Object.values(TIER_FILES)) {
    for (const rel of rels) {
      await fsp.writeFile(path.join(dirs.rootDir, rel), '// empty\n');
    }
  }
  await fsp.writeFile(
    path.join(dirs.rootDir, TIER_FILES[1][0]),
    `test.skip('T1-SEC-01: bad', () => {});\n` +
      `test.only('T1-SEC-02: focused', () => {});\n` +
      `test('T1-SEC-03: reason skip', { skip: 'reason' }, () => {});\n` +
      `test('T4-SCEN-01: misplaced in tier 1', {\n  timeout: 1000,\n  skip: true,\n}, () => { assert.strictEqual(true); });\n`,
  );
  const synInv = scanTestInventory(dirs.rootDir);
  assert.ok(synInv.hygieneViolations.some((v) => v.pattern.includes('test.skip')));
  assert.ok(synInv.hygieneViolations.some((v) => v.pattern.includes('test.only')));
  assert.equal(synInv.hygieneViolations.filter((v) => v.pattern.includes('skip:')).length, 2);
  assert.ok(synInv.hygieneViolations.some((v) => v.pattern.includes('strictEqual')));
  assert.equal(synInv.misplacedTests.length, 1);
  assert.equal(synInv.misplacedTests[0].id, 'T4-SCEN-01');
  const synVal = validateInventoryCoverage(synInv);
  assert.equal(synVal.ok, false);
  assert.ok(synVal.failures.some((f) => f.includes('Misplaced test ID T4-SCEN-01')));
});
