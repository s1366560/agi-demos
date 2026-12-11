import http from 'node:http';

function readRequestBody(req) {
  return new Promise((resolve, reject) => {
    let settled = false;
    const chunks = [];
    const finishErr = (err) => {
      if (settled) return;
      settled = true;
      reject(err);
    };
    req.on('data', (c) => chunks.push(c));
    req.once('end', () => {
      if (settled) return;
      settled = true;
      resolve(Buffer.concat(chunks).toString('utf8'));
    });
    req.once('aborted', () => {
      finishErr(Object.assign(new Error('Request aborted'), { aborted: true, code: 'ECONNRESET' }));
    });
    req.once('error', finishErr);
  });
}

function safeMidpointIndex(str) {
  if (str.length <= 4) return str.length;
  let splitAt = Math.floor(str.length / 2);
  const prevCode = str.charCodeAt(splitAt - 1);
  const currCode = str.charCodeAt(splitAt);
  if (prevCode >= 0xd800 && prevCode <= 0xdbff && currCode >= 0xdc00 && currCode <= 0xdfff) {
    splitAt += 1;
  }
  return splitAt;
}

function createChunkStepper(res, turn, { waitDelay, raceWithClose }) {
  const delayMs = turn.chunkDelayMs || 0;
  let chunkIndex = 0;

  return {
    async beforeChunk() {
      if (typeof turn.beforeChunk === 'function' && !res.destroyed && !res.writableEnded) {
        await raceWithClose(res, turn.beforeChunk(chunkIndex));
      }
    },
    async afterChunk() {
      const sentIdx = chunkIndex;
      chunkIndex += 1;
      if (typeof turn.onChunkSent === 'function' && !res.destroyed && !res.writableEnded) {
        await raceWithClose(res, turn.onChunkSent(sentIdx));
      }
      if (delayMs > 0 && !res.destroyed && !res.writableEnded) {
        await waitDelay(res, delayMs);
      }
    },
  };
}

function writeSseEvent(res, { event, data }) {
  if (res.writableEnded || res.destroyed) return false;
  let chunk = '';
  if (event) chunk += `event: ${event}\n`;
  const payload = typeof data === 'string' ? data : JSON.stringify(data);
  for (const line of payload.split('\n')) {
    chunk += `data: ${line}\n`;
  }
  chunk += '\n';
  res.write(chunk);
  return true;
}

function normalizeChunks(val) {
  if (val === undefined || val === null) return [];
  if (Array.isArray(val)) return val.map(String);
  return [String(val)];
}

async function emitOpenAiChatSse(res, turn, timing) {
  res.writeHead(turn.status || 200, {
    'Content-Type': 'text/event-stream',
    'Cache-Control': 'no-cache',
    Connection: 'keep-alive',
  });
  const id = turn.id || `chatcmpl-${Date.now()}`;
  const stepper = createChunkStepper(res, turn, timing);

  for (const reasonChunk of normalizeChunks(turn.reasoning)) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    writeSseEvent(res, {
      data: {
        id,
        choices: [{ index: 0, delta: { reasoning_content: reasonChunk }, finish_reason: null }],
      },
    });
    await stepper.afterChunk();
  }

  const textChunks = normalizeChunks(turn.text);
  const toolCalls = Array.isArray(turn.toolCalls) ? turn.toolCalls : [];

  for (let i = 0; i < textChunks.length; i += 1) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    const isLast = i === textChunks.length - 1 && toolCalls.length === 0;
    const delta = i === 0
      ? { role: 'assistant', content: textChunks[i] }
      : { content: textChunks[i] };
    writeSseEvent(res, {
      data: {
        id,
        choices: [{ index: 0, delta, finish_reason: isLast ? 'stop' : null }],
      },
    });
    await stepper.afterChunk();
  }

  if (toolCalls.length > 0) {
    const firstDeltas = [];
    const secondDeltas = [];
    for (let idx = 0; idx < toolCalls.length; idx += 1) {
      const tc = toolCalls[idx];
      const argsStr = typeof tc.arguments === 'string'
        ? tc.arguments
        : JSON.stringify(tc.arguments ?? {});
      const splitAt = safeMidpointIndex(argsStr);
      const part1 = argsStr.slice(0, splitAt);
      const part2 = argsStr.slice(splitAt);
      firstDeltas.push({
        index: idx,
        id: tc.id || `call_${idx + 1}`,
        type: 'function',
        function: { name: tc.name, arguments: part1 },
      });
      if (part2.length > 0) {
        secondDeltas.push({
          index: idx,
          function: { arguments: part2 },
        });
      }
    }

    if (!res.destroyed) {
      await stepper.beforeChunk();
      if (!res.destroyed) {
        writeSseEvent(res, {
          data: {
            id,
            choices: [
              {
                index: 0,
                delta: { role: 'assistant', tool_calls: firstDeltas },
                finish_reason: secondDeltas.length === 0 ? 'tool_calls' : null,
              },
            ],
          },
        });
        await stepper.afterChunk();
      }
    }

    if (secondDeltas.length > 0 && !res.destroyed) {
      await stepper.beforeChunk();
      if (!res.destroyed) {
        writeSseEvent(res, {
          data: {
            id,
            choices: [
              {
                index: 0,
                delta: { tool_calls: secondDeltas },
                finish_reason: 'tool_calls',
              },
            ],
          },
        });
        await stepper.afterChunk();
      }
    }
  }

  if (!res.destroyed) {
    const usage = turn.usage || { prompt_tokens: 100, completion_tokens: 20, cached_tokens: 0 };
    writeSseEvent(res, {
      data: {
        id,
        choices: [],
        usage: {
          prompt_tokens: usage.prompt_tokens ?? 100,
          completion_tokens: usage.completion_tokens ?? 20,
          prompt_tokens_details: {
            cached_tokens: usage.cached_tokens ?? 0,
          },
        },
      },
    });
    writeSseEvent(res, { data: '[DONE]' });
    res.end();
  }
}

async function emitOpenAiResponsesSse(res, turn, timing) {
  res.writeHead(turn.status || 200, {
    'Content-Type': 'text/event-stream',
    'Cache-Control': 'no-cache',
    Connection: 'keep-alive',
  });
  const respId = turn.id || `resp_${Date.now()}`;
  const stepper = createChunkStepper(res, turn, timing);

  for (const reasonChunk of normalizeChunks(turn.reasoning)) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    writeSseEvent(res, {
      event: 'response.reasoning_summary_text.delta',
      data: { type: 'response.reasoning_summary_text.delta', delta: reasonChunk },
    });
    await stepper.afterChunk();
  }

  for (const textChunk of normalizeChunks(turn.text)) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    writeSseEvent(res, {
      event: 'response.output_text.delta',
      data: { type: 'response.output_text.delta', delta: textChunk },
    });
    await stepper.afterChunk();
  }

  const toolCalls = Array.isArray(turn.toolCalls) ? turn.toolCalls : [];
  for (let idx = 0; idx < toolCalls.length; idx += 1) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    const tc = toolCalls[idx];
    const callId = tc.id || `call_${idx + 1}`;
    const argsStr = typeof tc.arguments === 'string'
      ? tc.arguments
      : JSON.stringify(tc.arguments ?? {});
    writeSseEvent(res, {
      event: 'response.output_item.added',
      data: {
        type: 'response.output_item.added',
        output_index: idx,
        item: {
          type: 'function_call',
          id: `fc_${callId}`,
          call_id: callId,
          name: tc.name,
          arguments: '',
        },
      },
    });
    writeSseEvent(res, {
      event: 'response.function_call_arguments.delta',
      data: {
        type: 'response.function_call_arguments.delta',
        output_index: idx,
        call_id: callId,
        delta: argsStr,
      },
    });
    await stepper.afterChunk();
  }

  if (!res.destroyed) {
    const usage = turn.usage || { prompt_tokens: 100, completion_tokens: 20, cached_tokens: 0 };
    writeSseEvent(res, {
      event: 'response.completed',
      data: {
        type: 'response.completed',
        response: {
          id: respId,
          status: 'completed',
          usage: {
            input_tokens: usage.prompt_tokens ?? 100,
            output_tokens: usage.completion_tokens ?? 20,
            input_tokens_details: {
              cached_tokens: usage.cached_tokens ?? 0,
            },
          },
        },
      },
    });
    res.end();
  }
}

async function emitAnthropicMessagesSse(res, turn, timing) {
  res.writeHead(turn.status || 200, {
    'Content-Type': 'text/event-stream',
    'Cache-Control': 'no-cache',
    Connection: 'keep-alive',
  });
  const msgId = turn.id || `msg_${Date.now()}`;
  const stepper = createChunkStepper(res, turn, timing);

  const usage = turn.usage || {};
  writeSseEvent(res, {
    event: 'message_start',
    data: {
      type: 'message_start',
      message: {
        id: msgId,
        type: 'message',
        role: 'assistant',
        usage: {
          input_tokens: usage.input_tokens ?? usage.prompt_tokens ?? 50,
          cache_read_input_tokens: usage.cache_read_input_tokens ?? usage.cached_tokens ?? 0,
          cache_creation_input_tokens:
            usage.cache_creation_input_tokens ?? usage.cache_write_tokens ?? 0,
        },
      },
    },
  });

  let blockIndex = 0;

  const thinkingChunks = normalizeChunks(turn.thinking ?? turn.reasoning);
  if (thinkingChunks.length > 0 || turn.signature) {
    writeSseEvent(res, {
      event: 'content_block_start',
      data: {
        type: 'content_block_start',
        index: blockIndex,
        content_block: { type: 'thinking', thinking: '' },
      },
    });
    for (const tk of thinkingChunks) {
      if (res.destroyed) return;
      await stepper.beforeChunk();
      if (res.destroyed) return;
      writeSseEvent(res, {
        event: 'content_block_delta',
        data: {
          type: 'content_block_delta',
          index: blockIndex,
          delta: { type: 'thinking_delta', thinking: tk },
        },
      });
      await stepper.afterChunk();
    }
    if (turn.signature && !res.destroyed) {
      writeSseEvent(res, {
        event: 'content_block_delta',
        data: {
          type: 'content_block_delta',
          index: blockIndex,
          delta: { type: 'signature_delta', signature: turn.signature },
        },
      });
    }
    writeSseEvent(res, {
      event: 'content_block_stop',
      data: { type: 'content_block_stop', index: blockIndex },
    });
    blockIndex += 1;
  }

  const textChunks = normalizeChunks(turn.text);
  if (textChunks.length > 0) {
    writeSseEvent(res, {
      event: 'content_block_start',
      data: {
        type: 'content_block_start',
        index: blockIndex,
        content_block: { type: 'text', text: '' },
      },
    });
    for (const chunk of textChunks) {
      if (res.destroyed) return;
      await stepper.beforeChunk();
      if (res.destroyed) return;
      writeSseEvent(res, {
        event: 'content_block_delta',
        data: {
          type: 'content_block_delta',
          index: blockIndex,
          delta: { type: 'text_delta', text: chunk },
        },
      });
      await stepper.afterChunk();
    }
    writeSseEvent(res, {
      event: 'content_block_stop',
      data: { type: 'content_block_stop', index: blockIndex },
    });
    blockIndex += 1;
  }

  const toolCalls = Array.isArray(turn.toolCalls) ? turn.toolCalls : [];
  for (let idx = 0; idx < toolCalls.length; idx += 1) {
    if (res.destroyed) return;
    await stepper.beforeChunk();
    if (res.destroyed) return;
    const tc = toolCalls[idx];
    const argsStr = typeof tc.arguments === 'string'
      ? tc.arguments
      : JSON.stringify(tc.arguments ?? {});
    const splitAt = safeMidpointIndex(argsStr);
    writeSseEvent(res, {
      event: 'content_block_start',
      data: {
        type: 'content_block_start',
        index: blockIndex,
        content_block: {
          type: 'tool_use',
          id: tc.id || `toolu_${idx + 1}`,
          name: tc.name,
          input: {},
        },
      },
    });
    writeSseEvent(res, {
      event: 'content_block_delta',
      data: {
        type: 'content_block_delta',
        index: blockIndex,
        delta: { type: 'input_json_delta', partial_json: argsStr.slice(0, splitAt) },
      },
    });
    if (splitAt < argsStr.length) {
      writeSseEvent(res, {
        event: 'content_block_delta',
        data: {
          type: 'content_block_delta',
          index: blockIndex,
          delta: { type: 'input_json_delta', partial_json: argsStr.slice(splitAt) },
        },
      });
    }
    writeSseEvent(res, {
      event: 'content_block_stop',
      data: { type: 'content_block_stop', index: blockIndex },
    });
    blockIndex += 1;
    await stepper.afterChunk();
  }

  if (!res.destroyed) {
    writeSseEvent(res, {
      event: 'message_delta',
      data: {
        type: 'message_delta',
        delta: { stop_reason: toolCalls.length > 0 ? 'tool_use' : 'end_turn' },
        usage: { output_tokens: usage.output_tokens ?? usage.completion_tokens ?? 25 },
      },
    });
    writeSseEvent(res, {
      event: 'message_stop',
      data: { type: 'message_stop' },
    });
    res.end();
  }
}

export async function startMockLlm({
  models = ['mock-gpt-4', 'claude-sonnet-4-6', 'gpt-4.1'],
} = {}) {
  const requests = [];
  const queue = [];
  let defaultTurn = { text: 'mock-default-response' };
  const activeSockets = new Set();
  const activeTimers = new Set();

  function waitDelay(res, delayMs) {
    if (delayMs <= 0 || res.destroyed || res.writableEnded) {
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      let finished = false;
      const done = () => {
        if (finished) return;
        finished = true;
        clearTimeout(timer);
        activeTimers.delete(cancelEntry);
        res.off('close', done);
        resolve();
      };
      const cancelEntry = { cancel: done };
      const timer = setTimeout(done, delayMs);
      timer.unref?.();
      activeTimers.add(cancelEntry);
      res.once('close', done);
    });
  }

  function raceWithClose(res, value) {
    if (!value || typeof value.then !== 'function') {
      return Promise.resolve(value);
    }
    if (res.destroyed || res.writableEnded) {
      return Promise.resolve();
    }
    return new Promise((resolve, reject) => {
      let settled = false;
      const cleanup = () => {
        activeTimers.delete(cancelEntry);
        res.off('close', onClose);
      };
      const onClose = () => {
        if (settled) return;
        settled = true;
        cleanup();
        resolve();
      };
      const cancelEntry = { cancel: onClose };
      activeTimers.add(cancelEntry);
      res.once('close', onClose);
      value.then(
        (resolved) => {
          if (settled) return;
          settled = true;
          cleanup();
          resolve(resolved);
        },
        (err) => {
          if (settled) return;
          settled = true;
          cleanup();
          reject(err);
        },
      );
    });
  }

  const timing = { waitDelay, raceWithClose };

  const server = http.createServer(async (req, res) => {
    try {
      const parsedUrl = new URL(req.url || '/', 'http://127.0.0.1');
      const pathname = parsedUrl.pathname;
      const rawBody = await readRequestBody(req);
      let body = null;
      if (rawBody.length > 0) {
        try {
          body = JSON.parse(rawBody);
        } catch {
          body = null;
        }
      }

      const record = {
        method: req.method,
        path: pathname,
        headers: { ...req.headers },
        rawBody,
        body,
        timestampMs: Date.now(),
      };
      requests.push(record);

      if (req.method === 'GET' && (pathname === '/v1/models' || pathname === '/models')) {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ data: models.map((id) => ({ id })) }));
        return;
      }

      const isChat = req.method === 'POST' && (pathname === '/v1/chat/completions' || pathname === '/chat/completions');
      const isResponses = req.method === 'POST' && (pathname === '/v1/responses' || pathname === '/responses');
      const isMessages = req.method === 'POST' && (pathname === '/v1/messages' || pathname === '/messages');

      if (!isChat && !isResponses && !isMessages) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: `Mock LLM route not found: ${req.method} ${pathname}` }));
        return;
      }

      const nextEntry = queue.length > 0 ? queue.shift() : defaultTurn;
      const turn = typeof nextEntry === 'function' ? await nextEntry(record, res) : nextEntry;
      if (res.writableEnded || res.destroyed) {
        return;
      }
      if (!turn) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { message: 'Mock LLM queue exhausted' } }));
        return;
      }

      if (turn.status && turn.status >= 400) {
        res.writeHead(turn.status, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(turn.errorBody || { error: { message: `Mock error ${turn.status}` } }));
        return;
      }

      if (isChat) {
        await emitOpenAiChatSse(res, turn, timing);
      } else if (isResponses) {
        await emitOpenAiResponsesSse(res, turn, timing);
      } else {
        await emitAnthropicMessagesSse(res, turn, timing);
      }
    } catch (err) {
      if (
        res.destroyed ||
        res.writableEnded ||
        req.aborted ||
        err?.aborted ||
        err?.code === 'ECONNRESET' ||
        (req.destroyed && !req.complete)
      ) {
        return;
      }
      if (!res.headersSent) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            error: { message: err?.message || 'Mock LLM internal error' },
          }),
        );
      } else {
        try {
          res.end();
        } catch {
          // ignore
        }
      }
    }
  });

  server.on('connection', (socket) => {
    activeSockets.add(socket);
    socket.once('close', () => activeSockets.delete(socket));
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const addr = server.address();
  const port = addr.port;
  const url = `http://127.0.0.1:${port}`;

  return {
    port,
    url,
    openaiBaseUrl: `${url}/v1`,
    anthropicBaseUrl: url,
    requests,
    enqueueTurn(turn) {
      queue.push(turn);
    },
    enqueueTurns(turns) {
      for (const turn of turns) queue.push(turn);
    },
    enqueueScript(fn) {
      queue.push(fn);
    },
    setDefaultTurn(turn) {
      defaultTurn = turn;
    },
    clearQueue() {
      queue.length = 0;
    },
    clearRequests() {
      requests.length = 0;
    },
    async close() {
      for (const entry of [...activeTimers]) {
        entry.cancel();
      }
      server.closeAllConnections?.();
      for (const sock of activeSockets) {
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
