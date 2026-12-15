import crypto from 'node:crypto';
import http from 'node:http';
import { DEFAULT_TIMEOUT_MS } from './env.mjs';

const WS_MAGIC_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';

export function computeWsAcceptKey(secWebSocketKey) {
  return crypto
    .createHash('sha1')
    .update(`${secWebSocketKey}${WS_MAGIC_GUID}`)
    .digest('base64');
}

export function encodeWsFrame({ opcode, payload = Buffer.alloc(0), masked = true, fin = true }) {
  const data = Buffer.isBuffer(payload) ? payload : Buffer.from(payload);
  const len = data.length;
  let headerLen = 2;
  if (len >= 126 && len <= 0xffff) headerLen += 2;
  else if (len > 0xffff) headerLen += 8;
  if (masked) headerLen += 4;

  const out = Buffer.allocUnsafe(headerLen + len);
  out[0] = (fin ? 0x80 : 0x00) | (opcode & 0x0f);
  const maskBit = masked ? 0x80 : 0x00;

  let offset = 2;
  if (len < 126) {
    out[1] = maskBit | len;
  } else if (len <= 0xffff) {
    out[1] = maskBit | 126;
    out.writeUInt16BE(len, 2);
    offset = 4;
  } else {
    out[1] = maskBit | 127;
    out.writeBigUInt64BE(BigInt(len), 2);
    offset = 10;
  }

  if (masked) {
    const mask = crypto.randomBytes(4);
    mask.copy(out, offset);
    offset += 4;
    for (let i = 0; i < len; i += 1) {
      out[offset + i] = data[i] ^ mask[i & 3];
    }
  } else {
    data.copy(out, offset);
  }
  return out;
}

export function createWsFrameDecoder() {
  let buf = Buffer.alloc(0);
  let fragOpcode = null;
  let fragChunks = [];

  return {
    push(chunk) {
      buf = buf.length === 0 ? Buffer.from(chunk) : Buffer.concat([buf, chunk]);
      const frames = [];

      while (buf.length >= 2) {
        const b0 = buf[0];
        const b1 = buf[1];
        const fin = (b0 & 0x80) !== 0;
        const opcode = b0 & 0x0f;
        const masked = (b1 & 0x80) !== 0;
        let payloadLen = b1 & 0x7f;
        let offset = 2;

        if (payloadLen === 126) {
          if (buf.length < offset + 2) break;
          payloadLen = buf.readUInt16BE(offset);
          offset += 2;
        } else if (payloadLen === 127) {
          if (buf.length < offset + 8) break;
          const bigLen = buf.readBigUInt64BE(offset);
          if (bigLen > BigInt(Number.MAX_SAFE_INTEGER)) {
            throw new Error(`WS frame exceeds max safe length: ${bigLen}`);
          }
          payloadLen = Number(bigLen);
          offset += 8;
        }

        const maskBytes = masked ? 4 : 0;
        if (buf.length < offset + maskBytes + payloadLen) break;

        let payload;
        if (masked) {
          const mask = buf.subarray(offset, offset + 4);
          offset += 4;
          payload = Buffer.allocUnsafe(payloadLen);
          for (let i = 0; i < payloadLen; i += 1) {
            payload[i] = buf[offset + i] ^ mask[i & 3];
          }
        } else {
          payload = Buffer.from(buf.subarray(offset, offset + payloadLen));
        }
        buf = buf.subarray(offset + payloadLen);

        // Control frames (0x8..0xF) are never fragmented and may interleave.
        if (opcode >= 0x8) {
          frames.push({ opcode, payload, fin });
          continue;
        }

        if (opcode !== 0) {
          if (fin) {
            frames.push({ opcode, payload, fin: true });
          } else {
            fragOpcode = opcode;
            fragChunks = [payload];
          }
        } else if (fragOpcode !== null) {
          fragChunks.push(payload);
          if (fin) {
            frames.push({
              opcode: fragOpcode,
              payload: Buffer.concat(fragChunks),
              fin: true,
            });
            fragOpcode = null;
            fragChunks = [];
          }
        }
      }

      return frames;
    },
  };
}

function createWaiterQueue() {
  const items = [];
  const waiters = [];
  let closedError = null;

  function push(item) {
    items.push(item);
    for (let i = waiters.length - 1; i >= 0; i -= 1) {
      const waiter = waiters[i];
      if (waiter.predicate(item)) {
        waiters.splice(i, 1);
        clearTimeout(waiter.timer);
        waiter.resolve(item);
      }
    }
  }

  function rejectAll(err) {
    if (closedError === null) {
      closedError = err;
    }
    while (waiters.length > 0) {
      const waiter = waiters.shift();
      clearTimeout(waiter.timer);
      waiter.reject(err);
    }
  }

  function waitFor(predicate, timeoutMs = DEFAULT_TIMEOUT_MS, startIndex = 0) {
    for (let i = startIndex; i < items.length; i += 1) {
      if (predicate(items[i])) {
        return Promise.resolve(items[i]);
      }
    }
    if (closedError !== null) {
      return Promise.reject(closedError);
    }
    return new Promise((resolve, reject) => {
      const entry = {
        predicate,
        resolve,
        reject,
        timer: setTimeout(() => {
          const idx = waiters.indexOf(entry);
          if (idx >= 0) waiters.splice(idx, 1);
          reject(
            new Error(
              `Timed out after ${timeoutMs}ms waiting for matching frame (received ${items.length} frames)`,
            ),
          );
        }, timeoutMs),
      };
      entry.timer.unref?.();
      waiters.push(entry);
    });
  }

  return { items, push, waitFor, rejectAll };
}

export function connectRawWs(wsUrl, { headers = {}, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const parsed = new URL(wsUrl);
  if (parsed.protocol !== 'ws:' && parsed.protocol !== 'http:') {
    return Promise.reject(
      new Error(`connectRawWs supports ws:// or http:// URLs only, got: ${wsUrl}`),
    );
  }
  const secKey = crypto.randomBytes(16).toString('base64');
  const expectedAccept = computeWsAcceptKey(secKey);

  return new Promise((resolve, reject) => {
    let settled = false;
    const req = http.request({
      hostname: parsed.hostname,
      port: parsed.port || 80,
      path: `${parsed.pathname}${parsed.search}`,
      method: 'GET',
      headers: {
        Connection: 'Upgrade',
        Upgrade: 'websocket',
        'Sec-WebSocket-Version': '13',
        'Sec-WebSocket-Key': secKey,
        ...headers,
      },
    });

    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      req.destroy();
      reject(new Error(`WS connect timed out after ${timeoutMs}ms: ${wsUrl}`));
    }, timeoutMs);
    timer.unref?.();

    req.once('error', (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(err);
    });

    req.once('response', (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        const body = Buffer.concat(chunks).toString('utf8');
        const err = new Error(
          `WS upgrade rejected with HTTP ${res.statusCode}: ${body.slice(0, 300)}`,
        );
        err.status = res.statusCode;
        err.headers = res.headers;
        err.body = body;
        reject(err);
      });
    });

    req.once('upgrade', (res, socket, head) => {
      if (settled) {
        socket.destroy();
        return;
      }
      settled = true;
      clearTimeout(timer);

      const accept = res.headers['sec-websocket-accept'];
      if (accept !== expectedAccept) {
        socket.destroy();
        reject(
          new Error(
            `Invalid Sec-WebSocket-Accept header: got '${accept}', expected '${expectedAccept}'`,
          ),
        );
        return;
      }

      const decoder = createWsFrameDecoder();
      const textQueue = createWaiterQueue();
      const jsonQueue = createWaiterQueue();
      const pongQueue = createWaiterQueue();
      const pingQueue = createWaiterQueue();
      let closed = false;

      const rejectAllQueues = (err) => {
        textQueue.rejectAll(err);
        jsonQueue.rejectAll(err);
        pongQueue.rejectAll(err);
        pingQueue.rejectAll(err);
      };

      const handleFrames = (frames) => {
        for (const frame of frames) {
          if (frame.opcode === 0x1) {
            const text = frame.payload.toString('utf8');
            textQueue.push(text);
            try {
              jsonQueue.push(JSON.parse(text));
            } catch {
              // Non-JSON text frame stays in textQueue only.
            }
          } else if (frame.opcode === 0x9) {
            pingQueue.push(frame.payload);
            if (!closed && !socket.destroyed) {
              socket.write(
                encodeWsFrame({ opcode: 0x0a, payload: frame.payload, masked: true }),
              );
            }
          } else if (frame.opcode === 0x0a) {
            pongQueue.push(frame.payload);
          } else if (frame.opcode === 0x8) {
            closed = true;
            rejectAllQueues(new Error('WebSocket connection closed by peer'));
            if (!socket.destroyed) {
              try {
                socket.end(encodeWsFrame({ opcode: 0x8, payload: Buffer.alloc(0), masked: true }));
              } catch {
                // Ignore write errors while closing socket.
              }
            }
          }
        }
      };

      socket.on('data', (chunk) => {
        try {
          handleFrames(decoder.push(chunk));
        } catch (err) {
          closed = true;
          rejectAllQueues(err);
          if (!socket.destroyed) {
            socket.destroy();
          }
        }
      });
      socket.once('close', () => {
        closed = true;
        rejectAllQueues(new Error('WebSocket connection closed'));
      });
      socket.once('error', (err) => {
        closed = true;
        rejectAllQueues(err);
      });

      if (head && head.length > 0) {
        try {
          handleFrames(decoder.push(head));
        } catch (err) {
          closed = true;
          rejectAllQueues(err);
          if (!socket.destroyed) {
            socket.destroy();
          }
          reject(err);
          return;
        }
      }

      resolve({
        responseHeaders: res.headers,
        textFrames: textQueue.items,
        jsonFrames: jsonQueue.items,
        pongs: pongQueue.items,
        pings: pingQueue.items,
        isClosed: () => closed || socket.destroyed,
        sendText(text) {
          if (closed || socket.destroyed) {
            throw new Error('Cannot send on closed WebSocket');
          }
          socket.write(
            encodeWsFrame({ opcode: 0x1, payload: Buffer.from(String(text), 'utf8'), masked: true }),
          );
        },
        sendJson(obj) {
          this.sendText(JSON.stringify(obj));
        },
        sendPing(payload = 'ping') {
          if (closed || socket.destroyed) {
            throw new Error('Cannot ping closed WebSocket');
          }
          const data = Buffer.isBuffer(payload) ? payload : Buffer.from(String(payload), 'utf8');
          socket.write(encodeWsFrame({ opcode: 0x9, payload: data, masked: true }));
        },
        waitForText(predicate, waitMs = timeoutMs, fromIndex = 0) {
          return textQueue.waitFor(predicate, waitMs, fromIndex);
        },
        waitForJson(predicate, waitMs = timeoutMs, fromIndex = 0) {
          return jsonQueue.waitFor(predicate, waitMs, fromIndex);
        },
        waitForPong(predicate = () => true, waitMs = timeoutMs, fromIndex = 0) {
          return pongQueue.waitFor(predicate, waitMs, fromIndex);
        },
        async close() {
          if (closed && socket.destroyed) return;
          closed = true;
          rejectAllQueues(new Error('WebSocket connection closed by client'));
          try {
            if (!socket.destroyed) {
              socket.write(encodeWsFrame({ opcode: 0x8, payload: Buffer.alloc(0), masked: true }));
              socket.end();
              socket.destroy();
            }
          } catch {
            // Socket already torn down.
          }
        },
      });
    });

    req.end();
  });
}

export async function connectRawWsExpectRejection(
  wsUrl,
  { headers = {}, timeoutMs = DEFAULT_TIMEOUT_MS } = {},
) {
  let ws;
  try {
    ws = await connectRawWs(wsUrl, { headers, timeoutMs });
  } catch (err) {
    if (typeof err.status === 'number') {
      return { status: err.status, headers: err.headers || {}, body: err.body || '' };
    }
    throw err;
  }
  await ws.close();
  throw new Error(`Expected WS upgrade rejection for ${wsUrl}, but handshake succeeded (101)`);
}

export function connectTicketWs(wsUrl, { timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    const jsonQueue = createWaiterQueue();
    const textQueue = createWaiterQueue();
    let settled = false;

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          ws.close();
        } catch {
          // ignore
        }
        reject(new Error(`Native WebSocket connect timed out after ${timeoutMs}ms: ${wsUrl}`));
      }
    }, timeoutMs);
    timer.unref?.();

    ws.addEventListener('open', () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({
        ws,
        textFrames: textQueue.items,
        jsonFrames: jsonQueue.items,
        sendText(text) {
          ws.send(String(text));
        },
        sendJson(obj) {
          ws.send(JSON.stringify(obj));
        },
        waitForJson(predicate, waitMs = timeoutMs, fromIndex = 0) {
          return jsonQueue.waitFor(predicate, waitMs, fromIndex);
        },
        async close() {
          if (ws.readyState === WebSocket.CLOSED) return;
          await new Promise((done) => {
            const closeTimer = setTimeout(done, 1000);
            closeTimer.unref?.();
            ws.addEventListener('close', () => {
              clearTimeout(closeTimer);
              done();
            }, { once: true });
            try {
              ws.close();
            } catch {
              clearTimeout(closeTimer);
              done();
            }
          });
        },
      });
    });

    ws.addEventListener('message', (event) => {
      const text = typeof event.data === 'string' ? event.data : String(event.data);
      textQueue.push(text);
      try {
        jsonQueue.push(JSON.parse(text));
      } catch {
        // Non-JSON text frame.
      }
    });

    ws.addEventListener('error', () => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Native WebSocket failed to connect: ${wsUrl}`));
      }
    });

    ws.addEventListener('close', () => {
      const closeErr = new Error('Native WebSocket closed');
      jsonQueue.rejectAll(closeErr);
      textQueue.rejectAll(closeErr);
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Native WebSocket closed before open: ${wsUrl}`));
      }
    });
  });
}

export async function openSseStream(
  url,
  { headers = {}, timeoutMs = DEFAULT_TIMEOUT_MS } = {},
) {
  const controller = new AbortController();
  const connectTimer = setTimeout(() => controller.abort(), timeoutMs);
  connectTimer.unref?.();

  let res;
  try {
    res = await fetch(url, {
      method: 'GET',
      headers: {
        Accept: 'text/event-stream',
        ...headers,
      },
      signal: controller.signal,
    });
  } finally {
    clearTimeout(connectTimer);
  }

  const eventQueue = createWaiterQueue();
  if (!res.ok || !res.body) {
    const bodyText = await res.text().catch(() => '');
    controller.abort();
    return {
      status: res.status,
      ok: false,
      headers: res.headers,
      bodyText,
      events: eventQueue.items,
      waitForEvent() {
        return Promise.reject(new Error(`SSE stream not open (HTTP ${res.status}): ${bodyText}`));
      },
      async close() {
        controller.abort();
      },
    };
  }

  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let currentEvent = null;
  let currentId = null;
  let dataLines = [];

  const flushEvent = () => {
    if (dataLines.length === 0 && currentEvent === null && currentId === null) {
      return;
    }
    const rawData = dataLines.join('\n');
    let parsedJson = null;
    if (rawData.length > 0) {
      try {
        parsedJson = JSON.parse(rawData);
      } catch {
        parsedJson = null;
      }
    }
    eventQueue.push({
      event: currentEvent || 'message',
      id: currentId,
      data: rawData,
      json: parsedJson,
    });
    currentEvent = null;
    currentId = null;
    dataLines = [];
  };

  const processLine = (rawLine) => {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line === '') {
      flushEvent();
    } else if (line.startsWith(':')) {
      return;
    } else if (line.startsWith('event:')) {
      currentEvent = line.slice(6).trim();
    } else if (line.startsWith('id:')) {
      currentId = line.slice(3).trim();
    } else if (line.startsWith('data:')) {
      let val = line.slice(5);
      if (val.startsWith(' ')) val = val.slice(1);
      dataLines.push(val);
    }
  };

  const pumpPromise = (async () => {
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let nlIdx;
        while ((nlIdx = buffer.indexOf('\n')) !== -1) {
          const line = buffer.slice(0, nlIdx);
          buffer = buffer.slice(nlIdx + 1);
          processLine(line);
        }
      }
      buffer += decoder.decode();
      let nlIdx;
      while ((nlIdx = buffer.indexOf('\n')) !== -1) {
        const line = buffer.slice(0, nlIdx);
        buffer = buffer.slice(nlIdx + 1);
        processLine(line);
      }
      if (buffer.length > 0) {
        processLine(buffer);
        buffer = '';
      }
      flushEvent();
    } catch {
      // Stream aborted on close.
    } finally {
      eventQueue.rejectAll(new Error('SSE stream closed'));
    }
  })();

  return {
    status: res.status,
    ok: true,
    headers: res.headers,
    events: eventQueue.items,
    waitForEvent(predicate, waitMs = timeoutMs, fromIndex = 0) {
      return eventQueue.waitFor(predicate, waitMs, fromIndex);
    },
    async close() {
      controller.abort();
      reader.cancel().catch(() => {});
      await Promise.race([
        pumpPromise.catch(() => {}),
        new Promise((resolve) => {
          const timer = setTimeout(resolve, 500);
          timer.unref?.();
        }),
      ]);
    },
  };
}
