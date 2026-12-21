// The dev shell can supply an isolated Chrome endpoint when no external broker is running.
// Never export a Chrome debugging port or attach to the user's browser profile.
import { randomBytes, timingSafeEqual } from 'node:crypto';
import { createServer } from 'node:http';
import { WebSocket, WebSocketServer } from 'ws';

type Notification = (method: string, params: unknown) => void;
type BridgeFactory = (notify: Notification) => {
  request(method: string, params: Record<string, unknown>): Promise<unknown>;
  close(): Promise<void>;
};

const BRIDGE_PATH = '/api/v1/browser-bridge/ws';

// 9229 is also the default Node inspector port. Check the actual protocol,
// never sending a token or any page data to the candidate service.
function externalBridgePresent(port: number): Promise<boolean> {
  return new Promise(resolve => {
    const socket = new WebSocket(`ws://127.0.0.1:${port}${BRIDGE_PATH}`, { maxPayload: 64 * 1024 });
    const timer = setTimeout(() => finish(false), 750);
    function finish(present: boolean) {
      clearTimeout(timer);
      resolve(present);
      if (socket.readyState !== WebSocket.CLOSED) socket.terminate();
    }
    socket.on('error', () => finish(false));
    socket.once('close', () => finish(false));
    socket.once('open', () => {
      socket.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'hello', params: {} }));
    });
    socket.once('message', raw => {
      try {
        const reply = JSON.parse(raw.toString());
        finish(reply?.id === 1 && reply.jsonrpc === '2.0' && reply.result?.protocolVersion === 1
          && typeof reply.result.extensionId === 'string' && Array.isArray(reply.result.capabilities));
      } catch {
        finish(false);
      }
    });
  });
}

export async function startDesktopBridge(create: BridgeFactory, externalPort = 9229) {
  if (externalPort && await externalBridgePresent(externalPort)) return null;
  const token = randomBytes(32).toString('hex');
  const auth = Buffer.from('Bearer ' + token);
  const server = createServer((_req, res) => res.writeHead(404).end());
  const sockets = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
  const closing = new Set<Promise<void>>();
  server.on('upgrade', (req, socket, head) => {
    const header = Buffer.from(req.headers.authorization ?? '');
    if (req.headers.origin !== undefined || req.url !== BRIDGE_PATH
        || header.length !== auth.length || !timingSafeEqual(header, auth)) {
      socket.destroy();
      return;
    }
    sockets.handleUpgrade(req, socket, head, ws => {
      const send = (frame: object) => {
        if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ jsonrpc: '2.0', ...frame }));
      };
      const browser = create((method, params) => send({ method, params }));
      ws.on('error', () => ws.terminate());
      ws.once('close', () => {
        const task = browser.close().catch(() => {}).finally(() => closing.delete(task));
        closing.add(task);
      });
      ws.on('message', async (raw, binary) => {
        if (binary) return ws.close(1003);
        let rpc;
        try { rpc = JSON.parse(raw.toString()); } catch { return ws.close(1007); }
        if (!Number.isSafeInteger(rpc?.id) || rpc.jsonrpc !== '2.0' || typeof rpc.method !== 'string'
          || (rpc.params != null && (typeof rpc.params !== 'object' || Array.isArray(rpc.params)))) {
          return ws.close(1008);
        }
        try {
          const result = await browser.request(rpc.method, rpc.params ?? {});
          send({ id: rpc.id, result: result ?? {} });
        } catch {
          send({ id: rpc.id, error: { code: 1, message: 'Isolated Chrome request failed' } });
        }
      });
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => { server.off('error', reject); resolve(); });
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Invalid browser bridge address');
  let shutdown: Promise<void> | undefined;
  async function close() {
    server.close();
    server.closeAllConnections();
    for (const ws of sockets.clients) ws.terminate();
    await new Promise<void>(resolve => sockets.close(() => resolve()));
    // Bound desktop shutdown even if Chrome gets stuck during launch.
    await new Promise<void>(resolve => {
      const timer = setTimeout(resolve, 3_000);
      void Promise.all(closing).then(() => { clearTimeout(timer); resolve(); });
    });
  }
  return { port: address.port, token, close: () => shutdown ??= close() };
}

export async function startDevelopmentBridge(env: NodeJS.ProcessEnv) {
  if (env.AGISTACK_BROWSER_BRIDGE_URL !== undefined || env.AGISTACK_BROWSER_BRIDGE_TOKEN !== undefined
      || env.AGISTACK_DESKTOP_BROWSER_BRIDGE === '0') return null;
  const { browserExecutable, createChromeBridge } = await import('./chromeBridge');
  return browserExecutable() ? startDesktopBridge(createChromeBridge) : null;
}
