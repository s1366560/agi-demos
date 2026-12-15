import assert from 'node:assert/strict';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { createEphemeralDirs, sleep } from '../lib/env.mjs';
import { openSqliteReadOnly } from '../lib/fixtures.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  createSteerBarrier,
  findEventsByType,
  findToolResults,
  getEventData,
  registerCleanup,
  startDesktopWithMockLlm,
} from '../lib/scenario_helpers.mjs';
import { connectRawWs, openSseStream } from '../lib/ws_client.mjs';

test('T1-CORE-01: Full agent turn lifecycle with Mock LLM tool calls (write + read) and usage snapshot', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Core Lifecycle' });

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        {
          id: 'call_write_1',
          name: 'write',
          arguments: { path: 'hello.txt', content: 'alpha-beta-gamma\n' },
        },
      ],
      usage: { prompt_tokens: 110, completion_tokens: 24, cached_tokens: 0 },
    },
    {
      toolCalls: [{ id: 'call_read_1', name: 'read', arguments: { path: 'hello.txt' } }],
      usage: { prompt_tokens: 140, completion_tokens: 18, cached_tokens: 50 },
    },
    {
      text: 'Verified file content: alpha-beta-gamma',
      usage: { prompt_tokens: 160, completion_tokens: 15, cached_tokens: 80 },
    },
  ]);

  const resp = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Write and read hello.txt' } },
  );
  assert.equal(resp.reason, 'completed');
  assert.match(resp.final_text || '', /alpha-beta-gamma/);

  const diskContent = await fsp.readFile(path.join(host.workspaceDir, 'hello.txt'), 'utf8');
  assert.equal(diskContent, 'alpha-beta-gamma\n');

  const snapshot = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}`);
  assert.equal(snapshot.last_turn_end_reason, 'completed');
  assert.ok(snapshot.total_usage.prompt_tokens >= 410);
  assert.ok(snapshot.total_usage.completion_tokens >= 57);
});

test('T1-CORE-02: Non-blocking live steering returns < 1000ms during active turn and injects into step 2', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Live Steer' });

  const barrier = createSteerBarrier(5000);

  mockLlm.enqueueTurns([
    {
      text: ['chunk-1 ', 'chunk-2 ', 'chunk-3 '],
      chunkDelayMs: 20,
      onChunkSent: barrier.onChunkSent,
    },
    {
      text: 'Steer acknowledged: switched to plan B',
    },
  ]);

  const turnPromise = host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Start slow streaming task' } },
  );

  await barrier.firstChunkSent;
  const steerStart = Date.now();
  let steerResp;
  try {
    steerResp = await host.json(
      'POST',
      `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/steer`,
      { json: { message: 'STEER_DIRECTIVE: switch to plan B' }, timeoutMs: 2500 },
    );
  } finally {
    barrier.release();
  }
  const steerElapsed = Date.now() - steerStart;

  assert.equal(steerResp.ok, true);
  assert.ok(steerElapsed < 1000, `Live steer blocked for ${steerElapsed}ms (expected < 1000ms)`);

  const turnResp = await turnPromise;
  assert.equal(turnResp.reason, 'completed');
  assert.match(turnResp.final_text || '', /plan B/);

  const chatReqs = mockLlm.requests.filter((r) => r.path.includes('chat/completions'));
  assert.ok(chatReqs.length >= 2, `Expected >= 2 LLM requests after live steer, got ${chatReqs.length}`);
  assert.match(
    JSON.stringify(chatReqs[1].body?.messages || []),
    /STEER_DIRECTIVE: switch to plan B/,
  );
});

test('T1-CORE-03: WS 3-frame wire protocol, Subscribe after_seq lossless replay, and Ping/Pong liveness', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'WS 3-Frame Replay' });

  const ws1 = await connectRawWs(`${host.wsUrl}/api/v1/ws`, {
    headers: host.authHeaders(),
  });
  cleanup.add(() => ws1.close());

  ws1.sendPing('liveness-ping');
  const pong = await ws1.waitForPong((buf) => buf.toString('utf8') === 'liveness-ping', 5000);
  assert.equal(pong.toString('utf8'), 'liveness-ping');

  ws1.sendJson({ type: 'subscribe', session_id: sessionId });
  await ws1.waitForJson((f) => f.wire === 'projection' && f.session_id === sessionId, 5000);

  mockLlm.enqueueTurn({ text: ['Hello ', 'WS!'] });
  ws1.sendJson({
    type: 'send_message',
    session_id: sessionId,
    message: 'Turn one via WS',
    preset_id: null,
    attachment_ids: [],
  });

  await ws1.waitForJson(
    (f) => f.wire === 'stream_frame' && f.frame?.frame === 'text_delta',
    10_000,
  );
  const turnEnd1 = await ws1.waitForJson(
    (f) => f.wire === 'session_event' && f.event?.event_type === 'turn_end',
    10_000,
  );
  const afterSeq = turnEnd1.event.seq;
  assert.ok(afterSeq > 0);

  const wireTypes = new Set(ws1.jsonFrames.map((f) => f.wire));
  for (const wt of wireTypes) {
    assert.ok(
      ['session_event', 'stream_frame', 'projection', 'error'].includes(wt),
      `Unexpected wire frame type: ${wt}`,
    );
  }
  assert.ok(wireTypes.has('stream_frame'));
  assert.ok(wireTypes.has('session_event'));
  assert.ok(wireTypes.has('projection'));

  await ws1.close();

  // Execute turn 2 while disconnected so we can verify lossless after_seq replay.
  mockLlm.enqueueTurn({ text: 'Turn two while disconnected' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Turn two via HTTP' },
  });

  const ws2 = await connectRawWs(`${host.wsUrl}/api/v1/ws`, {
    headers: host.authHeaders(),
  });
  cleanup.add(() => ws2.close());

  ws2.sendJson({ type: 'subscribe', session_id: sessionId, after_seq: afterSeq });
  const replayedEnd = await ws2.waitForJson(
    (f) =>
      f.wire === 'session_event' &&
      f.event?.seq > afterSeq &&
      f.event?.event_type === 'turn_end',
    10_000,
  );
  assert.ok(replayedEnd.event.seq > afterSeq);
  const replayedEvents = ws2.jsonFrames
    .filter((f) => f.wire === 'session_event')
    .map((f) => f.event.seq);
  assert.ok(replayedEvents.every((seq) => seq > afterSeq), 'Replay must only emit events > after_seq');
});

test('T1-CORE-04: Session event pagination traverses backward with X-Has-More and X-Oldest-Seq to seq 0', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Event Pagination' });

  for (let i = 1; i <= 3; i += 1) {
    mockLlm.enqueueTurn({ text: `Reply number ${i}` });
    await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
      json: { message: `Prompt number ${i}` },
    });
  }

  const allEvents = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  assert.ok(allEvents.length >= 9, `Expected >= 9 events across 3 turns, got ${allEvents.length}`);

  const collected = [];
  let beforeSeq = null;
  let pages = 0;

  while (pages < 20) {
    pages += 1;
    const query = beforeSeq === null ? { limit: 4 } : { before_seq: beforeSeq, limit: 4 };
    const res = await host.request(
      'GET',
      `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
      { query },
    );
    assert.equal(res.status, 200);
    assert.ok(Array.isArray(res.json) && res.json.length <= 4);

    const hasMore = res.headers.get('x-has-more');
    const oldestSeqHdr = res.headers.get('x-oldest-seq');
    assert.ok(hasMore === 'true' || hasMore === 'false', `Missing/invalid X-Has-More: ${hasMore}`);
    if (res.json.length > 0) {
      assert.equal(oldestSeqHdr, String(res.json[0].seq));
      collected.unshift(...res.json);
      beforeSeq = res.json[0].seq;
    }
    if (hasMore === 'false') break;
  }

  assert.equal(collected[0].seq, 0, 'Expected pagination to include the initial event');
  assert.deepEqual(collected.map(e => e.seq), Array.from({ length: allEvents.length }, (_, i) => i));
  const exhausted = await host.request(
    'GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`, { query: { before_seq: 0 } },
  );
  assert.equal(exhausted.status, 200);
  assert.deepEqual(exhausted.json, []);
  assert.equal(exhausted.headers.get('x-has-more'), 'false');
  assert.equal(exhausted.headers.has('x-oldest-seq'), false);
  assert.deepEqual(
    collected,
    allEvents,
  );
});

test('T1-CORE-05: Per-session WorkspaceRootChanged isolates distinct workspace roots without interference', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const wsA = await createEphemeralDirs('agistack-wsa-');
  const wsB = await createEphemeralDirs('agistack-wsb-');
  cleanup.add(() => wsA.cleanup());
  cleanup.add(() => wsB.cleanup());

  await fsp.writeFile(path.join(wsA.workspaceDir, 'marker.txt'), 'MARKER_FROM_WORKSPACE_A', 'utf8');
  await fsp.writeFile(path.join(wsB.workspaceDir, 'marker.txt'), 'MARKER_FROM_WORKSPACE_B', 'utf8');

  const { session_id: sessA } = await host.createSession({ title: 'Session A' });
  const { session_id: sessB } = await host.createSession({ title: 'Session B' });

  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/meta`, {
    json: { workspace_root: wsA.workspaceDir },
  });
  await host.json('PUT', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/meta`, {
    json: { workspace_root: wsB.workspaceDir },
  });

  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 'call_a', name: 'read', arguments: { path: 'marker.txt' } }] },
    { text: 'Read A complete' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/messages`, {
    json: { message: 'Read marker.txt in A' },
  });

  mockLlm.enqueueTurns([
    { toolCalls: [{ id: 'call_b', name: 'read', arguments: { path: 'marker.txt' } }] },
    { text: 'Read B complete' },
  ]);
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/messages`, {
    json: { message: 'Read marker.txt in B' },
  });

  const eventsA = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessA}/events`);
  const eventsB = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessB}/events`);

  assert.ok(
    findEventsByType(eventsA, 'workspace_root_changed').length >= 1,
    'Expected workspace_root_changed event in session A',
  );
  assert.ok(
    findEventsByType(eventsB, 'workspace_root_changed').length >= 1,
    'Expected workspace_root_changed event in session B',
  );

  const resA = findToolResults(eventsA, 'call_a')[0];
  const resB = findToolResults(eventsB, 'call_b')[0];
  assert.match(JSON.stringify(resA.content), /MARKER_FROM_WORKSPACE_A/);
  assert.match(JSON.stringify(resB.content), /MARKER_FROM_WORKSPACE_B/);
});

test('T1-CORE-06: Anthropic Messages records combined cached prompt_tokens and preserves Thinking block with signature', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t, {
    providerId: 'anthropic',
    model: 'claude-sonnet-4-6',
    apiKey: 'sk-ant-mock-e2e',
  });

  const { session_id: sessionId } = await host.createSession({ title: 'Anthropic Thinking & Cache' });

  mockLlm.enqueueTurn({
    thinking: 'Step-by-step hidden chain of thought',
    signature: 'sig_anthropic_e2e_001',
    text: 'Final Claude response',
    usage: {
      input_tokens: 50,
      cache_read_input_tokens: 1000,
      cache_creation_input_tokens: 200,
      output_tokens: 33,
    },
  });

  const resp = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Analyze with thinking' } },
  );
  assert.equal(resp.reason, 'completed');

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const assistantEv = findEventsByType(events, 'assistant_message')[0];
  assert.ok(assistantEv, 'Expected assistant_message event');
  const data = getEventData(assistantEv);

  assert.equal(
    data.usage.prompt_tokens,
    1250,
    `Expected combined prompt_tokens (50+1000+200=1250), got ${data.usage.prompt_tokens}`,
  );
  assert.equal(data.usage.cached_tokens, 1000);
  assert.equal(data.usage.cache_write_tokens, 200);
  assert.equal(data.usage.completion_tokens, 33);

  const thinkingBlock = (data.content || []).find((b) => b.kind === 'thinking');
  assert.ok(thinkingBlock, `Expected ContentBlock::Thinking in assistant_message content: ${JSON.stringify(data.content)}`);
  assert.match(thinkingBlock.text, /Step-by-step hidden chain of thought/);
  assert.equal(thinkingBlock.signature, 'sig_anthropic_e2e_001');
});

test('T1-STORE-01: SQLite agistack.db integrity PRAGMAs (WAL, application_id, user_version >= 4, tenant_id schema)', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  await host.createSession({ title: 'PRAGMA Verification' });
  const dbPath = path.join(host.dataDir, 'agistack.db');
  assert.equal(fs.existsSync(dbPath), true, `Expected SQLite DB at ${dbPath}`);

  const db = openSqliteReadOnly(dbPath);
  cleanup.add(() => db.close());

  const journal = db.prepare('PRAGMA journal_mode').get();
  assert.equal(String(journal.journal_mode).toLowerCase(), 'wal');

  const appId = db.prepare('PRAGMA application_id').get();
  assert.equal(appId.application_id, 0x41474953, 'Expected application_id 0x41474953 (AGIS)');

  const userVer = db.prepare('PRAGMA user_version').get();
  assert.ok(
    userVer.user_version >= 4,
    `Expected migrated user_version >= 4, got ${userVer.user_version}`,
  );

  const integrity = db.prepare('PRAGMA integrity_check').get();
  assert.equal(integrity.integrity_check, 'ok');

  const tables = db
    .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
    .all()
    .map((r) => r.name);
  assert.ok(tables.includes('session_headers'));
  assert.ok(tables.includes('projection_checkpoints'));

  const headerCols = db.prepare('PRAGMA table_info(session_headers)').all().map((c) => c.name);
  assert.ok(
    headerCols.includes('tenant_id'),
    `Expected tenant_id column in session_headers, got: ${headerCols.join(', ')}`,
  );
});

test('T1-STORE-02: SQLite WAL concurrency sustains parallel HTTP writes and concurrent read-only readers', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  mockLlm.setDefaultTurn({ text: 'Concurrent reply OK' });

  const dbPath = path.join(host.dataDir, 'agistack.db');
  const sessions = await Promise.all(
    Array.from({ length: 6 }, (_, i) => host.createSession({ title: `Concurrent ${i}` })),
  );

  const readerStop = { done: false };
  const readerPromise = (async () => {
    const roDb = openSqliteReadOnly(dbPath);
    try {
      let reads = 0;
      while (!readerStop.done) {
        const row = roDb.prepare('SELECT COUNT(*) AS cnt FROM session_headers').get();
        assert.ok(row.cnt >= 6);
        reads += 1;
        await sleep(10);
      }
      return reads;
    } finally {
      roDb.close();
    }
  })();

  try {
    const turnResults = await Promise.all(
      sessions.map((s, idx) =>
        host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${s.session_id}/messages`, {
          json: { message: `Parallel message ${idx}` },
        }),
      ),
    );
    for (const r of turnResults) {
      assert.equal(r.reason, 'completed');
    }
  } finally {
    readerStop.done = true;
  }

  const totalReads = await readerPromise;
  assert.ok(totalReads >= 1);
  cleanup.add(() => {});
});

test('T1-STORE-03: FTS5 session search finds indexed text with highlighted [match] snippets', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'FTS5 Search' });

  mockLlm.enqueueTurn({ text: 'The quantumfluxcapacitor calibration succeeded.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Run calibration for quantumfluxcapacitor now' },
  });

  const hits = await host.json('GET', '/api/v1/p/agistack.agent-runtime/sessions/search', {
    query: { q: 'quantumfluxcapacitor', limit: 10 },
  });
  assert.ok(Array.isArray(hits) && hits.length >= 1, 'Expected at least 1 FTS5 hit');
  assert.equal(hits[0].session_id, sessionId);
  assert.match(hits[0].snippet, /\[quantumfluxcapacitor\]/i);
});

test('T1-STORE-04: DELETE session garbage-collects unreferenced segments, attachments, and on-disk blobs/<sha256>', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'GC Deletion' });

  mockLlm.enqueueTurn({ text: 'Session turn before deletion' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Create segment events' },
  });

  const payload = Buffer.from('unique-gc-blob-content-777');
  const att = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    {
      json: {
        filename: 'gc.txt',
        mime_type: 'text/plain',
        data_base64: payload.toString('base64'),
      },
    },
  );
  const blobPath = path.join(host.dataDir, 'blobs', att.sha256);
  assert.equal(fs.existsSync(blobPath), true, `Expected blob file at ${blobPath}`);

  const delResp = await host.json(
    'DELETE',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}`,
  );
  assert.equal(delResp.deleted, true);

  assert.equal(fs.existsSync(blobPath), false, `Orphaned blob file was not GC'd: ${blobPath}`);

  const db = openSqliteReadOnly(path.join(host.dataDir, 'agistack.db'));
  cleanup.add(() => db.close());
  const attCount = db
    .prepare('SELECT COUNT(*) AS c FROM attachments WHERE session_id = ?')
    .get(sessionId).c;
  const segCount = db.prepare('SELECT COUNT(*) AS c FROM session_segments').get().c;
  const evCount = db.prepare('SELECT COUNT(*) AS c FROM segment_events').get().c;
  assert.equal(attCount, 0);
  assert.equal(segCount, 0);
  assert.equal(evCount, 0);
});

test('T1-STORE-05: Multiplexed Host SSE stream delivers matching published events in real time', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const sse = await openSseStream(`${host.url}/api/v1/events/stream?topics=e2e.stream.ping`, {
    headers: host.authHeaders(),
  });
  cleanup.add(() => sse.close());
  assert.equal(sse.ok, true, `SSE stream failed with HTTP ${sse.status}`);
  assert.match(sse.headers.get('content-type') || '', /text\/event-stream/i);

  const pubResp = await host.json('POST', '/api/v1/events/publish', {
    json: { topic: 'e2e.stream.ping', payload: { marker: 'sse-live-ok', seq: 42 } },
  });
  assert.equal(pubResp.topic, 'e2e.stream.ping');

  const received = await sse.waitForEvent(
    (ev) => ev.json?.topic === 'e2e.stream.ping' || ev.data.includes('sse-live-ok'),
    10_000,
  );
  assert.match(received.data, /sse-live-ok/);
});
