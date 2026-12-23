import test from 'node:test';
import assert from 'node:assert/strict';
import Module from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import * as captureWindow from '../dist/captureWindow.js';
import { startSurfaceBridge } from '../dist/surfaceBridge.js';
import { WebSocket } from 'ws';
import { createFakeCaptureHarness, makeDeferred } from './helpers/captureHarness.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const { CaptureWindowController, attachCaptureWindowToBridge } = captureWindow;
const LEASE_A = { plugin_id: 'agistack.opensky', generation: 1, lease_id: 'lease-a-1' };
const LEASE_A_G2 = { plugin_id: 'agistack.opensky', generation: 2, lease_id: 'lease-a-2' };
const LEASE_B = { plugin_id: 'agistack.other', generation: 1, lease_id: 'lease-b-1' };

function makePcm16Base64(samples) {
  const buf = Buffer.alloc(samples.length * 2);
  for (let i = 0; i < samples.length; i += 1) {
    buf.writeInt16LE(samples[i], i * 2);
  }
  return buf.toString('base64');
}

function rpcCall(ws, id, method, params, scope) {
  return new Promise((resolve, reject) => {
    const onMessage = (raw) => {
      const msg = JSON.parse(String(raw));
      if (msg.id !== id) return;
      ws.off('message', onMessage);
      resolve(msg);
    };
    ws.on('message', onMessage);
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params, scope }), (err) => {
      if (err) {
        ws.off('message', onMessage);
        reject(err);
      }
    });
  });
}

test('captureAudioPlayback validates PCM16, enforces lease exclusivity, keeps mic permission closed, and tears down on drain/stop/cancel', async () => {
  const harness = createFakeCaptureHarness(captureWindow);
  const controller = new CaptureWindowController(harness.deps);
  const bridge = await startSurfaceBridge();
  const detach = attachCaptureWindowToBridge(bridge, controller);
  const ws = new WebSocket(`ws://127.0.0.1:${bridge.port}/api/v1/desktop-surface/ws`, {
    headers: { Authorization: `Bearer ${bridge.token}` },
  });
  await new Promise((resolve, reject) => {
    ws.once('open', resolve);
    ws.once('error', reject);
  });

  try {
    // 1. Invalid format / odd bytes / oversized chunk fail closed.
    const badRate = await rpcCall(
      ws,
      1,
      'capture.audio_play',
      { sample_rate_hz: 4000, channels: 1, pcm_base64: makePcm16Base64([100, -100]) },
      LEASE_A,
    );
    assert.ok(badRate.error, 'out-of-range sample rate must be rejected');

    const oddBytes = await rpcCall(
      ws,
      2,
      'capture.audio_play',
      { sample_rate_hz: 24000, channels: 1, pcm_base64: Buffer.from([1, 2, 3]).toString('base64') },
      LEASE_A,
    );
    assert.ok(oddBytes.error, 'odd-byte PCM16 chunk must be rejected');

    const badChannels = await rpcCall(
      ws,
      3,
      'capture.audio_play',
      { sample_rate_hz: 24000, channels: 2, pcm_base64: makePcm16Base64([100, -100]) },
      LEASE_A,
    );
    assert.ok(badChannels.error, 'non-mono playback must be rejected');

    // 2. Valid 24kHz mono PCM16 succeeds, dispatches IPC to hidden capture window, and does NOT grant mic permission.
    const pcm20ms = makePcm16Base64(new Array(480).fill(1024));
    const playRes = await rpcCall(
      ws,
      4,
      'capture.audio_play',
      { sample_rate_hz: 24000, channels: 1, pcm_base64: pcm20ms },
      LEASE_A,
    );
    assert.equal(playRes.error, undefined);
    assert.equal(playRes.result.ok, true);
    assert.equal(playRes.result.accepted, true);
    assert.equal(playRes.result.sample_rate_hz, 24000);
    assert.equal(playRes.result.byte_length, 960);
    assert.equal(controller.isAudioPlaying(), true);
    assert.equal(controller.isAudioStreaming(), false);

    assert.equal(harness.windows.length, 1);
    const win = harness.windows[0];
    const playMsg = win.sentMessages.find((m) => m.channel === 'capture:audio-play');
    assert.ok(playMsg, 'hidden capture window must receive capture:audio-play IPC');
    assert.equal(playMsg.payload.sampleRateHz, 24000);
    assert.equal(playMsg.payload.pcm16.byteLength, 960);
    const gen = playMsg.payload.generation;

    // Speaker playback MUST NOT arm microphone `media` permission in capture session.
    const sess = harness.sessions[0];
    assert.equal(
      sess.permissionCheckHandler(win.webContents, 'media', captureWindow.CAPTURE_WINDOW_ORIGIN, {
        mediaType: 'audio',
      }),
      false,
      'speaker playback alone must never grant microphone media permission',
    );

    // 3. Cross-plugin & cross-generation hijack rejected fail-closed on both play and stop_playback.
    const hijackPlay = await rpcCall(
      ws,
      5,
      'capture.audio_play',
      { sample_rate_hz: 24000, channels: 1, pcm_base64: pcm20ms },
      LEASE_B,
    );
    assert.ok(hijackPlay.error, 'cross-plugin capture.audio_play must fail closed');

    const hijackStop = await rpcCall(ws, 6, 'capture.audio_stop_playback', {}, LEASE_B);
    assert.ok(hijackStop.error, 'cross-plugin capture.audio_stop_playback must fail closed');

    const genHijack = await rpcCall(
      ws,
      7,
      'capture.audio_play',
      { sample_rate_hz: 24000, channels: 1, pcm_base64: pcm20ms },
      LEASE_A_G2,
    );
    assert.ok(genHijack.error, 'cross-generation capture.audio_play must fail closed');

    // 4. Stale drained IPC generation is ignored; matching drained IPC clears playback and destroys idle window.
    harness.ipcMain.emit(
      'capture:audio-playback-drained',
      { sender: { id: win.webContents.id }, senderFrame: win.webContents.mainFrame },
      { generation: gen + 99 },
    );
    assert.equal(controller.isAudioPlaying(), true, 'mismatched drain generation must be ignored');

    harness.ipcMain.emit(
      'capture:audio-playback-drained',
      { sender: { id: win.webContents.id }, senderFrame: win.webContents.mainFrame },
      { generation: gen },
    );
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(controller.isAudioPlaying(), false);
    assert.equal(win.isDestroyed(), true, 'idle capture window must clean up after playback drains');

    // 5. Explicit stop_playback stops audio immediately and cleans up idle window.
    const playRes2 = await rpcCall(
      ws,
      8,
      'capture.audio_play',
      { sample_rate_hz: 16000, channels: 1, pcm_base64: makePcm16Base64(new Array(320).fill(500)) },
      LEASE_A,
    );
    assert.equal(playRes2.result.accepted, true);
    const win2 = harness.windows[1];

    const stopRes = await rpcCall(ws, 9, 'capture.audio_stop_playback', {}, LEASE_A);
    assert.equal(stopRes.error, undefined);
    assert.equal(stopRes.result.stopped, true);
    assert.ok(
      win2.sentMessages.some((m) => m.channel === 'capture:audio-stop-playback'),
      'stop_playback must dispatch capture:audio-stop-playback IPC',
    );
    assert.equal(controller.isAudioPlaying(), false);
    assert.equal(win2.isDestroyed(), true, 'idle capture window must clean up after stop_playback');
  } finally {
    ws.close();
    detach();
    await controller.destroy();
    await bridge.close();
  }
});

test('captureAudioPlayback enforces bounded queue cap and cancels in-flight start cleanly', async () => {
  const loadDeferred = makeDeferred();
  let fakeNow = 10_000;
  const harness = createFakeCaptureHarness(captureWindow, {
    loadUrlHook: () => loadDeferred.promise,
  });
  const controller = new CaptureWindowController({
    ...harness.deps,
    now: () => fakeNow,
  });

  const pendingPlay = controller.playAudioPcm(
    { sample_rate_hz: 16000, channels: 1, pcm_base64: makePcm16Base64(new Array(320).fill(100)) },
    LEASE_A,
  );
  const playOutcome = pendingPlay.then(
    (res) => ({ ok: true, res }),
    (err) => ({ ok: false, message: String(err?.message ?? err) }),
  );
  await Promise.resolve();
  assert.equal(harness.windows.length, 1);

  const stopRes = await controller.stopAudioPlayback(LEASE_A);
  assert.equal(stopRes.stopped, true);
  assert.equal(harness.windows[0].isDestroyed(), true);

  loadDeferred.resolve();
  const outcome = await playOutcome;
  assert.equal(outcome.ok, false);
  assert.equal(controller.isAudioPlaying(), false);

  // Bounded queue cap test (10s ceiling): 8000 Hz * 16-bit = 16000 bytes/sec; 64000 bytes = 4.0s per chunk.
  const harness2 = createFakeCaptureHarness(captureWindow);
  const controller2 = new CaptureWindowController({
    ...harness2.deps,
    now: () => fakeNow,
  });
  const chunk4s = Buffer.alloc(64_000, 0).toString('base64');
  const r1 = await controller2.playAudioPcm(
    { sample_rate_hz: 8000, channels: 1, pcm_base64: chunk4s },
    LEASE_A,
  );
  const r2 = await controller2.playAudioPcm(
    { sample_rate_hz: 8000, channels: 1, pcm_base64: chunk4s },
    LEASE_A,
  );
  const r3 = await controller2.playAudioPcm(
    { sample_rate_hz: 8000, channels: 1, pcm_base64: chunk4s },
    LEASE_A,
  );
  const r4 = await controller2.playAudioPcm(
    { sample_rate_hz: 8000, channels: 1, pcm_base64: chunk4s },
    LEASE_A,
  );
  assert.equal(r1.accepted, true);
  assert.equal(r2.accepted, true);
  assert.equal(r3.accepted, true);
  assert.equal(r4.accepted, false, 'queue exceeding 10s cap must drop cleanly instead of unbounded buffering');
  assert.equal(r4.dropped, 'queue_full');
  await controller2.destroy();
  await controller.destroy();
});

test('capturePreload PCM16 speaker playback decodes little-endian samples, schedules gaplessly, stops on barge-in, and emits drained', async () => {
  const preloadPath = path.resolve(__dirname, '../dist/capturePreload.js');
  const ipcHandlers = new Map();
  const ipcSent = [];
  const fakeElectron = {
    ipcRenderer: {
      on(channel, listener) {
        const list = ipcHandlers.get(channel) ?? [];
        list.push(listener);
        ipcHandlers.set(channel, list);
      },
      send(channel, payload) {
        ipcSent.push({ channel, payload });
      },
    },
  };

  const createdContexts = [];
  class FakeAudioBuffer {
    constructor(channels, length, sampleRate) {
      this.numberOfChannels = channels;
      this.length = length;
      this.sampleRate = sampleRate;
      this.duration = length / sampleRate;
      this.data = new Float32Array(length);
    }
    getChannelData(ch) {
      assert.equal(ch, 0);
      return this.data;
    }
  }

  class FakeAudioBufferSourceNode {
    constructor(ctx) {
      this.ctx = ctx;
      this.buffer = null;
      this.connectedTo = null;
      this.startedAt = null;
      this.stopped = false;
      this.disconnected = false;
      this.onended = null;
    }
    connect(dest) {
      this.connectedTo = dest;
    }
    disconnect() {
      this.disconnected = true;
    }
    start(when = 0) {
      this.startedAt = when;
    }
    stop() {
      this.stopped = true;
    }
    triggerEnded() {
      if (typeof this.onended === 'function') {
        this.onended();
      }
    }
  }

  class FakeAudioContext {
    constructor() {
      this.state = 'suspended';
      this.currentTime = 1.0;
      this.destination = { kind: 'speakers' };
      this.sources = [];
      this.resumed = 0;
      this.closed = 0;
      createdContexts.push(this);
    }
    createBuffer(channels, length, sampleRate) {
      return new FakeAudioBuffer(channels, length, sampleRate);
    }
    createBufferSource() {
      const node = new FakeAudioBufferSourceNode(this);
      this.sources.push(node);
      return node;
    }
    async resume() {
      this.resumed += 1;
      this.state = 'running';
    }
    async close() {
      this.closed += 1;
      this.state = 'closed';
    }
  }

  const origLoad = Module._load;
  const prevAudioContext = globalThis.AudioContext;
  Module._load = function patchedLoad(request, parent, isMain) {
    if (request === 'electron') return fakeElectron;
    return origLoad.call(this, request, parent, isMain);
  };
  globalThis.AudioContext = FakeAudioContext;

  try {
    const req = Module.createRequire(import.meta.url);
    delete req.cache[preloadPath];
    req(preloadPath);

    const emitIpc = (channel, payload) => {
      for (const fn of ipcHandlers.get(channel) ?? []) {
        fn({}, payload);
      }
    };

    // 1. Enqueue two consecutive 24kHz chunks; verify little-endian decoding and gapless scheduling.
    const chunk1 = Buffer.alloc(8);
    chunk1.writeInt16LE(-32768, 0);
    chunk1.writeInt16LE(0, 2);
    chunk1.writeInt16LE(16384, 4);
    chunk1.writeInt16LE(32767, 6);

    emitIpc('capture:audio-play', {
      generation: 1,
      sampleRateHz: 24000,
      channels: 1,
      pcm16: new Uint8Array(chunk1),
    });

    assert.equal(createdContexts.length, 1);
    const ctx1 = createdContexts[0];
    assert.equal(ctx1.resumed, 1);
    assert.equal(ctx1.sources.length, 1);
    const s1 = ctx1.sources[0];
    assert.equal(s1.connectedTo, ctx1.destination);
    assert.equal(s1.buffer.sampleRate, 24000);
    const ch0 = s1.buffer.getChannelData(0);
    assert.equal(ch0[0], -1);
    assert.equal(ch0[1], 0);
    assert.ok(Math.abs(ch0[2] - 0.5) < 1e-4);
    assert.ok(Math.abs(ch0[3] - 32767 / 32768) < 1e-4);
    const expectedStart1 = s1.startedAt;
    assert.ok(expectedStart1 >= 1.01, 'first chunk includes jitter cushion');

    const chunk2 = new Uint8Array(480 * 2);
    emitIpc('capture:audio-play', {
      generation: 1,
      sampleRateHz: 24000,
      channels: 1,
      pcm16: chunk2,
    });
    assert.equal(ctx1.sources.length, 2);
    const s2 = ctx1.sources[1];
    assert.ok(
      Math.abs(s2.startedAt - (expectedStart1 + s1.buffer.duration)) < 1e-6,
      'second chunk must schedule gaplessly immediately after first chunk',
    );

    // 2. When all active sources finish, context closes and drained event is emitted.
    s1.triggerEnded();
    assert.equal(ctx1.closed, 0, 'context stays open while second source is still playing');
    s2.triggerEnded();
    assert.equal(ctx1.closed, 1, 'context closes cleanly once playback queue drains');
    assert.ok(
      ipcSent.some(
        (m) => m.channel === 'capture:audio-playback-drained' && m.payload.generation === 1,
      ),
      'drained IPC must report generation 1',
    );

    // 3. Barge-in / stop_playback stops active sources immediately, closes context, and ignores stale generation.
    emitIpc('capture:audio-play', {
      generation: 2,
      sampleRateHz: 16000,
      channels: 1,
      pcm16: new Uint8Array(320 * 2),
    });
    assert.equal(createdContexts.length, 2);
    const ctx2 = createdContexts[1];
    const s3 = ctx2.sources[0];

    emitIpc('capture:audio-stop-playback', { generation: 3 });
    assert.equal(s3.stopped, true, 'active source must be stopped immediately on barge-in');
    assert.equal(s3.disconnected, true);
    assert.equal(ctx2.closed, 1);

    // Stale frame from generation 2 must be ignored after generation 3 stop.
    emitIpc('capture:audio-play', {
      generation: 2,
      sampleRateHz: 16000,
      channels: 1,
      pcm16: new Uint8Array(320 * 2),
    });
    assert.equal(createdContexts.length, 2, 'stale generation frame must not create new AudioContext');
  } finally {
    Module._load = origLoad;
    if (prevAudioContext === undefined) {
      delete globalThis.AudioContext;
    } else {
      globalThis.AudioContext = prevAudioContext;
    }
  }
});
