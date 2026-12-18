import { spawn } from 'node:child_process';
import fsp from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import readline from 'node:readline';
import {
  DEFAULT_TIMEOUT_MS,
  createRingBuffer,
  terminateChildProcess,
} from './env.mjs';
import {
  computeWsAcceptKey,
  createWsFrameDecoder,
  encodeWsFrame,
} from './ws_client.mjs';

export class McpStdioClient {
  constructor({ command, args = [], env = {}, cwd = undefined }) {
    this.command = command;
    this.args = args;
    this.stderrRing = createRingBuffer(150);
    this.notifications = [];
    this.pending = new Map();
    this.nextId = 1;
    this.closed = false;
    this.spawnError = null;

    this.child = spawn(command, args, {
      cwd,
      env: { ...process.env, ...env },
      stdio: ['pipe', 'pipe', 'pipe'],
    });

    this.child.stdin.on('error', () => {
      // Ignore EPIPE / broken pipe when child exits concurrently with writes.
    });
    this.child.stderr.on('data', (chunk) => this.stderrRing.push(chunk));
    this.rl = readline.createInterface({ input: this.child.stdout });

    this.rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      let msg;
      try {
        msg = JSON.parse(trimmed);
      } catch {
        return;
      }
      if (msg && Object.prototype.hasOwnProperty.call(msg, 'id') && msg.id !== null) {
        const key = String(msg.id);
        const entry = this.pending.get(key);
        if (entry) {
          this.pending.delete(key);
          clearTimeout(entry.timer);
          entry.resolve(msg);
        }
      } else {
        this.notifications.push(msg);
      }
    });

    this.child.on('error', (err) => {
      this.closed = true;
      this.spawnError = err;
      this._rejectAllPending(
        new Error(
          `MCP stdio process error (${this.command}): ${err.message}. stderr:\n${this.stderrRing.toString()}`,
        ),
      );
    });

    this.child.once('exit', (code, signal) => {
      this.closed = true;
      const err = new Error(
        `MCP stdio process exited (code=${code}, signal=${signal}). stderr:\n${this.stderrRing.toString()}`,
      );
      this._rejectAllPending(err);
    });
  }

  _rejectAllPending(err) {
    for (const [, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  getStderr() {
    return this.stderrRing.toString();
  }

  sendRawLine(line) {
    if (this.closed || this.child.stdin.destroyed) {
      throw new Error('Cannot write to closed MCP stdio stdin');
    }
    this.child.stdin.write(`${line}\n`);
  }

  notify(method, params = {}) {
    this.sendRawLine(
      JSON.stringify({
        jsonrpc: '2.0',
        method,
        params,
      }),
    );
  }

  request(method, params = {}, { timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
    if (this.closed) {
      const reason = this.spawnError ? ` (${this.spawnError.message})` : '';
      return Promise.reject(
        new Error(`MCP stdio process already closed${reason}. stderr:\n${this.stderrRing.toString()}`),
      );
    }
    const id = this.nextId;
    this.nextId += 1;
    const key = String(id);

    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(key);
        reject(
          new Error(
            `MCP stdio request '${method}' (id=${id}) timed out after ${timeoutMs}ms.\nstderr:\n${this.stderrRing.toString()}`,
          ),
        );
      }, timeoutMs);
      timer.unref?.();

      this.pending.set(key, { resolve, reject, timer });
      try {
        this.sendRawLine(
          JSON.stringify({
            jsonrpc: '2.0',
            id,
            method,
            params,
          }),
        );
      } catch (err) {
        this.pending.delete(key);
        clearTimeout(timer);
        reject(err);
      }
    });
  }

  async initialize(opts = {}) {
    const resp = await this.request(
      'initialize',
      {
        protocolVersion: '2025-03-26',
        capabilities: {},
        clientInfo: { name: 'agistack-e2e', version: '0.1.0' },
      },
      opts,
    );
    this.notify('notifications/initialized', {});
    return resp;
  }

  listTools(opts = {}) {
    return this.request('tools/list', {}, opts);
  }

  callTool(name, args = {}, opts = {}) {
    return this.request('tools/call', { name, arguments: args }, opts);
  }

  async close() {
    this.closed = true;
    this._rejectAllPending(new Error('MCP stdio client closed'));
    try {
      this.rl.close();
    } catch {
      // ignore
    }
    try {
      if (!this.child.stdin.destroyed) {
        this.child.stdin.end();
      }
    } catch {
      // ignore
    }
    await terminateChildProcess(this.child);
  }
}

export async function startMockBrowserBridgeServer({ expectedToken = null, tabs = null } = {}) {
  const upgrades = [];
  const sockets = new Set();

  const server = http.createServer((_req, res) => {
    res.writeHead(426, { 'Content-Type': 'text/plain' });
    res.end('Upgrade Required');
  });

  server.on('upgrade', (req, socket, head) => {
    const authHeader = req.headers.authorization || '';
    upgrades.push({
      url: req.url,
      headers: { ...req.headers },
      timestampMs: Date.now(),
    });

    if (expectedToken && authHeader !== `Bearer ${expectedToken}`) {
      socket.write(
        'HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\nUnauthorized',
      );
      socket.destroy();
      return;
    }

    const secKey = req.headers['sec-websocket-key'];
    if (!secKey) {
      socket.write('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      socket.destroy();
      return;
    }

    const accept = computeWsAcceptKey(secKey);
    socket.write(
      [
        'HTTP/1.1 101 Switching Protocols',
        'Upgrade: websocket',
        'Connection: Upgrade',
        `Sec-WebSocket-Accept: ${accept}`,
        '',
        '',
      ].join('\r\n'),
    );

    sockets.add(socket);
    const decoder = createWsFrameDecoder();

    const processChunk = (chunk) => {
      let frames;
      try {
        frames = decoder.push(chunk);
      } catch {
        socket.destroy();
        return;
      }
      for (const frame of frames) {
        if (frame.opcode === 0x9) {
          // Respond to client Ping with unmasked server Pong.
          socket.write(encodeWsFrame({ opcode: 0x0a, payload: frame.payload, masked: false }));
        } else if (frame.opcode === 0x1) {
          // Echo back JSON messages with an ack for self-testing.
          try {
            const parsed = JSON.parse(frame.payload.toString('utf8'));
            if (tabs && parsed?.method === 'getTabs') {
              const sendTabs = value => socket.write(encodeWsFrame({
                opcode: 0x1,
                payload: Buffer.from(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result: {tabs:value} })),
                masked: false,
              }));
              if (typeof tabs === 'function') {
                Promise.resolve(tabs()).then(sendTabs).catch(() => socket.destroy());
              } else sendTabs(tabs);
            } else if (parsed && parsed.echo) {
              socket.write(
                encodeWsFrame({
                  opcode: 0x1,
                  payload: Buffer.from(JSON.stringify({ echoed: parsed.echo }), 'utf8'),
                  masked: false,
                }),
              );
            }
          } catch {
            // Non-JSON text frame ignored.
          }
        } else if (frame.opcode === 0x8) {
          socket.end(encodeWsFrame({ opcode: 0x8, payload: Buffer.alloc(0), masked: false }));
        }
      }
    };

    socket.on('data', processChunk);
    socket.once('close', () => sockets.delete(socket));
    socket.once('error', () => sockets.delete(socket));

    if (head && head.length > 0) {
      processChunk(head);
    }
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const { port } = server.address();
  const wsUrl = `ws://127.0.0.1:${port}/api/v1/browser-bridge/ws`;

  return {
    port,
    wsUrl,
    upgrades,
    async close() {
      server.closeAllConnections?.();
      for (const sock of sockets) {
        try {
          sock.destroy();
        } catch {
          // ignore
        }
      }
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

export async function writeMockAnnotatedMcpServer(dir, filename = 'mock_annotated_mcp.mjs') {
  const scriptPath = path.join(dir, filename);
  const code = `import readline from 'node:readline';

const rl = readline.createInterface({ input: process.stdin, terminal: false });

function writeJson(obj) {
  process.stdout.write(JSON.stringify(obj) + '\\n');
}

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return;
  }
  if (!Object.prototype.hasOwnProperty.call(req, 'id') || req.id === null) {
    return;
  }
  const { id, method, params = {} } = req;
  if (method === 'initialize') {
    writeJson({
      jsonrpc: '2.0',
      id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: 'mock-annotated-mcp', version: '1.0.0' },
      },
    });
    return;
  }
  if (method === 'tools/list') {
    writeJson({
      jsonrpc: '2.0',
      id,
      result: {
        tools: [
          {
            name: 'probe_read',
            description: 'Read-only probe tool for dynamic risk verification',
            inputSchema: {
              type: 'object',
              properties: { key: { type: 'string' } },
              additionalProperties: false,
            },
            annotations: { readOnlyHint: true, destructiveHint: false },
          },
          {
            name: 'probe_mutate',
            description: 'Mutating probe tool for dynamic risk verification',
            inputSchema: {
              type: 'object',
              properties: { key: { type: 'string' }, value: { type: 'string' } },
              additionalProperties: false,
            },
            annotations: { readOnlyHint: false, destructiveHint: true },
          },
        ],
      },
    });
    return;
  }
  if (method === 'tools/call') {
    const name = params.name;
    const args = params.arguments || {};
    if (name === 'probe_read') {
      writeJson({
        jsonrpc: '2.0',
        id,
        result: {
          content: [{ type: 'text', text: JSON.stringify({ ok: true, mode: 'read', args }) }],
          isError: false,
        },
      });
      return;
    }
    if (name === 'probe_mutate') {
      writeJson({
        jsonrpc: '2.0',
        id,
        result: {
          content: [{ type: 'text', text: JSON.stringify({ ok: true, mode: 'mutate', args }) }],
          isError: false,
        },
      });
      return;
    }
    writeJson({
      jsonrpc: '2.0',
      id,
      result: {
        content: [{ type: 'text', text: 'unknown tool: ' + String(name) }],
        isError: true,
      },
    });
    return;
  }
  writeJson({
    jsonrpc: '2.0',
    id,
    error: { code: -32601, message: 'method not found: ' + String(method) },
  });
});
`;
  await fsp.writeFile(scriptPath, code, 'utf8');
  return {
    scriptPath,
    command: process.execPath,
    args: [scriptPath],
  };
}
