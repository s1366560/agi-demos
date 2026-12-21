import test from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { WebSocket, WebSocketServer } from 'ws';
import { startDesktopBridge, startDevelopmentBridge } from '../dist/desktopBridge.js';

test('dedicated desktop bridge authenticates before creating a browser and releases its peer', async t => {
  let opened = 0, closed = 0;
  const server = await startDesktopBridge(() => {
    opened++;
    return {
      async request(method) {
        if (method === 'getTabs') return { tabs: [] };
        throw new Error('page data must stay private');
      },
      async close() { closed++; },
    };
  }, 0);
  t.after(() => server.close());
  const url = 'ws://127.0.0.1:' + server.port + '/api/v1/browser-bridge/ws';
  const headers = { authorization: 'Bearer ' + server.token };
  for (const [target, options] of [
    [url, {}],
    [url, { headers: { authorization: 'Bearer ' + 'x'.repeat(server.token.length) } }],
    [url, { origin: 'http://localhost', headers }],
    [url + '?other', { headers }],
  ]) {
    const ws = new WebSocket(target, options);
    await once(ws, 'error');
  }
  assert.equal(opened, 0);
  const ws = new WebSocket(url, { headers });
  await once(ws, 'open');
  assert.equal(opened, 1);
  const ask = async (method, id) => {
    const reply = once(ws, 'message');
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params: {} }));
    return JSON.parse((await reply)[0].toString());
  };
  assert.deepEqual((await ask('getTabs', 1)).result, { tabs: [] });
  const failure = await ask('invalid', 2);
  assert.ok(failure.error);
  assert.doesNotMatch(JSON.stringify(failure), /page data/);
  const ended = once(ws, 'close');
  await Promise.all([server.close(), server.close()]);
  await ended;
  assert.equal(closed, 1);
});

test('an unrelated HTTP listener cannot suppress the isolated bridge', async t => {
  const external = createServer((_req, res) => res.writeHead(404).end());
  external.listen(0, '127.0.0.1');
  await once(external, 'listening');
  t.after(() => external.close());
  const server = await startDesktopBridge(() => assert.fail(), external.address().port);
  assert.ok(server);
  await server.close();
});

test('an existing browser bridge takes precedence without receiving a credential', async t => {
  const external = new WebSocketServer({ port: 0, host: '127.0.0.1', path: '/api/v1/browser-bridge/ws' });
  await once(external, 'listening');
  t.after(() => external.close());
  let hello = false;
  external.on('connection', (ws, req) => {
    assert.equal(req.headers.authorization, undefined);
    ws.once('message', raw => {
      const { id, method } = JSON.parse(raw.toString());
      assert.equal(method, 'hello');
      hello = true;
      ws.send(JSON.stringify({ jsonrpc: '2.0', id, result: {
        protocolVersion: 1, extensionId: 'fixture', capabilities: ['tabs'],
      } }));
    });
  });
  const server = await startDesktopBridge(() => assert.fail(), external.address().port);
  t.after(() => server?.close());
  assert.ok(hello);
  assert.equal(server, null);
});

test('a WebSocket speaking another protocol is ignored', async t => {
  const external = new WebSocketServer({ port: 0, host: '127.0.0.1' });
  await once(external, 'listening');
  t.after(() => external.close());
  external.on('connection', ws => ws.on('message', () => ws.send('{}')));
  const server = await startDesktopBridge(() => assert.fail(), external.address().port);
  assert.ok(server);
  await server.close();
});

test('the dev bridge respects explicit operator settings and opt-out', async () => {
  for (const env of [
    { AGISTACK_BROWSER_BRIDGE_URL: 'ws://localhost:45000/custom' },
    { AGISTACK_BROWSER_BRIDGE_TOKEN: 'provided' },
    { AGISTACK_DESKTOP_BROWSER_BRIDGE: '0' },
  ]) {
    assert.equal(await startDevelopmentBridge(env), null);
  }
});
