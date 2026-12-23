import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import Module from 'node:module';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

import { createFakeCaptureHarness as buildHarness, makeDeferred } from './helpers/captureHarness.mjs';
import { WebSocket } from 'ws';

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const guards = require('../dist/securityGuards.js');
const surfaceBridge = require('../dist/surfaceBridge.js');
const captureWindow = require('../dist/captureWindow.js');

const leaseA = { plugin_id: 'agistack.opensky', generation: 1, lease_id: 'opensky:1:1' };
const leaseB = { plugin_id: 'ext.other', generation: 1, lease_id: 'other:1:1' };

function createFakeCaptureHarness(opts) {
  return buildHarness(captureWindow, opts);
}

test('captureWindow_isolated_partition_blocks_network_and_clamps_record_duration_1_to_15s', async (t) => {
  // 1. Preload source MUST contain zero contextBridge / exposeInMainWorld calls.
  const preloadSrc = fs.readFileSync(
    path.join(__dirname, '..', 'electron', 'capturePreload.ts'),
    'utf8',
  );
  assert.equal(preloadSrc.includes('contextBridge'), false, 'capturePreload must not use contextBridge');
  assert.equal(
    preloadSrc.includes('exposeInMainWorld'),
    false,
    'capturePreload must not expose any globals via exposeInMainWorld',
  );

  // 2. Start recording with out-of-range high duration (99s -> clamped to 15s) and verify isolation.
  const harness = createFakeCaptureHarness({ deferClearStorage: true });
  const controller = new captureWindow.CaptureWindowController(harness.deps);
  t.after(async () => {
    controller.dispose();
    for (const s of harness.sessions) {
      s.clearStorageDeferred?.resolve();
    }
    await controller.destroy();
  });

  const startedHigh = await controller.startRecording(
    { recording_id: 'rec-high', max_duration_ms: 99_000, display_id: '1', fps: 120 },
    leaseA,
  );
  assert.equal(startedHigh.recording_id, 'rec-high');
  assert.equal(startedHigh.max_duration_ms, 15_000);
  assert.equal(startedHigh.duration_seconds, 15);
  assert.equal(startedHigh.mime_type, 'video/webm');
  assert.equal(startedHigh.fps, 30);

  assert.equal(harness.sessions.length, 1);
  const sess = harness.sessions[0];
  assert.equal(sess.partition.startsWith('ephemeral-capture-'), true);
  assert.equal(sess.partition.startsWith('persist:'), false);
  assert.deepEqual(sess.options, { cache: false });
  assert.equal(sess.willDownloadListenerCount, 1);

  assert.equal(harness.windows.length, 1);
  const win = harness.windows[0];
  assert.equal(win.loadedUrl, 'https://capture.agistack.invalid/index.html');
  assert.equal(win.loadedUrl.startsWith('data:'), false);
  assert.equal(win.spec.show, false);
  assert.equal(win.spec.webPreferences.sandbox, true);
  assert.equal(win.spec.webPreferences.contextIsolation, true);
  assert.equal(win.spec.webPreferences.nodeIntegration, false);
  assert.equal(win.spec.webPreferences.nodeIntegrationInWorker, false);
  assert.equal(win.spec.webPreferences.nodeIntegrationInSubFrames, false);
  assert.equal(win.spec.webPreferences.webviewTag, false);
  assert.equal(win.spec.webPreferences.devTools, false);
  assert.equal(win.spec.webPreferences.backgroundThrottling, false);
  assert.equal(win.spec.webPreferences.preload.endsWith('capturePreload.js'), true);

  // 3. In-process HTTPS protocol handler serves ONLY the pinned SecureContext URL and rejects all others.
  const httpsHandler = sess.protocolHandlers.get('https');
  assert.equal(typeof httpsHandler, 'function', 'capture session must register protocol.handle("https")');
  const okResp = await httpsHandler({ url: 'https://capture.agistack.invalid/index.html' });
  assert.equal(okResp.status, 200);
  assert.match(okResp.headers.get('content-type') ?? '', /text\/html/i);
  assert.equal(okResp.headers.get('content-security-policy'), captureWindow.CAPTURE_WINDOW_CSP);
  for (const deniedUrl of [
    'https://capture.agistack.invalid/other.html',
    'https://example.com/index.html',
  ]) {
    const deniedResp = await httpsHandler({ url: deniedUrl });
    assert.equal(deniedResp.status, 403, `protocol handler must reject ${deniedUrl} with 403`);
  }

  // 4. External network requests and data: URLs are strictly cancelled on the capture session.
  for (const blockedUrl of [
    'data:text/html;charset=utf-8,capture',
    'https://example.com/exfil',
    'http://127.0.0.1:41234/api/v1/plugins',
    'ws://127.0.0.1:45678/api/v1/desktop-surface/ws',
    'file:///etc/passwd',
  ]) {
    let outcome = null;
    sess.onBeforeRequest({ url: blockedUrl, resourceType: 'xhr' }, (res) => {
      outcome = res;
    });
    assert.deepEqual(outcome, { cancel: true }, `capture session must cancel ${blockedUrl}`);
  }
  let docOutcome = null;
  sess.onBeforeRequest(
    { url: 'https://capture.agistack.invalid/index.html', resourceType: 'mainFrame' },
    (res) => {
      docOutcome = res;
    },
  );
  assert.deepEqual(docOutcome, { cancel: false });

  // 5. captureWindow is NEVER in trustedWindows -> X-AgiStack-IPC-Secret never injected.
  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');
  const mainFrame = { url: 'http://127.0.0.1:41234/', origin: 'http://127.0.0.1:41234' };
  mainFrame.top = mainFrame;
  const mainWin = { destroyed: false, webContentsId: 10, mainFrame };
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: win.webContents.id,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: win.webContents.mainFrame,
        requestHeaders: { Origin: 'http://127.0.0.1:41234' },
      },
      [mainWin],
      trustedOrigins,
    ),
    false,
  );

  // 6. Renderer received silent video-only start payload; untrusted IPC sender is ignored.
  const startMsg = win.sentMessages.find((m) => m.channel === 'capture:record-start');
  assert.ok(startMsg, 'capturePreload must receive capture:record-start');
  assert.equal(startMsg.payload.audio, false);
  assert.equal(startMsg.payload.maxDurationMs, 15_000);
  assert.equal(startMsg.payload.maxBytes, 32 * 1024 * 1024);

  harness.ipcMain.emit(
    'capture:record-chunk',
    { sender: { id: 9999 }, senderFrame: win.webContents.mainFrame },
    { recordingId: 'rec-high', chunk: Uint8Array.from([0xde, 0xad]) },
  );

  const webmPayload = Uint8Array.from([0x1a, 0x45, 0xdf, 0xa3, 0x01, 0x02, 0x03, 0x04]);
  const trustedEvent = { sender: { id: win.webContents.id }, senderFrame: win.webContents.mainFrame };
  harness.ipcMain.emit('capture:record-chunk', trustedEvent, {
    recordingId: 'rec-high',
    chunk: webmPayload,
  });

  await assert.rejects(
    () => controller.stopRecording({ recording_id: 'rec-high' }, leaseB),
    /different plugin/,
  );

  const stopPromise = controller.stopRecording({ recording_id: 'rec-high' }, leaseA);
  harness.ipcMain.emit('capture:record-ended', trustedEvent, {
    recordingId: 'rec-high',
    mimeType: 'video/webm',
    durationMs: 2500,
  });
  const stopped = await stopPromise;
  assert.equal(stopped.recording_id, 'rec-high');
  assert.equal(stopped.mime_type, 'video/webm');
  assert.equal(stopped.byte_length, webmPayload.byteLength);
  assert.deepEqual(Buffer.from(stopped.data_base64, 'base64'), Buffer.from(webmPayload));

  // 7. Low duration (200ms) clamps up to 1000ms (1s) and >32 MiB fails closed.
  const startedLow = await controller.startRecording(
    { recording_id: 'rec-low', max_duration_ms: 200 },
    leaseA,
  );
  assert.equal(startedLow.max_duration_ms, 1_000);
  assert.equal(startedLow.duration_seconds, 1);

  const oversizeChunk = new Uint8Array(32 * 1024 * 1024 + 1);
  harness.ipcMain.emit('capture:record-chunk', trustedEvent, {
    recordingId: 'rec-low',
    chunk: oversizeChunk,
  });
  await assert.rejects(
    () => controller.stopRecording({ recording_id: 'rec-low' }, leaseA),
    /32 MiB|byte limit/i,
  );

  // 8. Re-entrant cleanup on synchronous win.destroy() -> 'closed' only cleans partition ONCE.
  const destroyPromise = controller.destroy();
  sess.clearStorageDeferred.resolve();
  await destroyPromise;
  assert.equal(win.isDestroyed(), true);
  assert.equal(sess.calls.protocolUnhandle, 1);
  assert.equal(sess.calls.closeAllConnections, 1);
  assert.equal(sess.calls.clearCache, 1);
  assert.equal(sess.calls.clearStorageData, 1);
  assert.equal(sess.calls.clearData, 1);

  // 9. Bridge wiring attaches capture.record_start / capture.record_stop cleanly and tears down on close.
  const bridge = await surfaceBridge.startSurfaceBridge();
  t.after(() => bridge.close());
  const detach = captureWindow.attachCaptureWindowToBridge(bridge, controller);
  assert.equal(bridge.hasMethod('capture.record_start'), true);
  assert.equal(bridge.hasMethod('capture.record_stop'), true);
  detach();
  assert.equal(bridge.hasMethod('capture.record_start'), false);
  assert.equal(bridge.hasMethod('capture.record_stop'), false);

  controller.dispose();
  assert.equal(harness.ipcListeners.size, 0, 'dispose must remove all capture IPC listeners');
});

test('captureWindow_stop_timeout_recovers_without_wedging_and_uses_fresh_ephemeral_partitions', async (t) => {
  const harness = createFakeCaptureHarness({ stopFlushTimeoutMs: 40, safetyGraceMs: 25 });
  const controller = new captureWindow.CaptureWindowController(harness.deps);
  t.after(async () => {
    controller.dispose();
    await controller.destroy();
  });

  await controller.startRecording({ recording_id: 'rec-stall-1', max_duration_ms: 5000 }, leaseA);
  const firstWin = harness.windows[0];
  const firstSession = harness.sessions[0];

  // Stalled renderer ignores capture:record-stop -> stopRecording hits timeout, aborts, and destroys window.
  await assert.rejects(
    () => controller.stopRecording({ recording_id: 'rec-stall-1' }, leaseA),
    /Timed out waiting for capture window to flush WebM recording/,
  );
  assert.equal(controller.isRecording(), false, 'stop timeout must clear activeRecording');
  assert.equal(firstWin.isDestroyed(), true, 'stop timeout must destroy stalled capture window');

  // Next recording succeeds cleanly on a fresh per-window ephemeral partition with 1 will-download listener.
  const recovered = await controller.startRecording(
    { recording_id: 'rec-recovered', max_duration_ms: 1000 },
    leaseA,
  );
  assert.equal(recovered.recording_id, 'rec-recovered');
  assert.equal(harness.sessions.length, 2);
  const secondSession = harness.sessions[1];
  assert.notEqual(secondSession.partition, firstSession.partition);
  assert.equal(secondSession.willDownloadListenerCount, 1);
  assert.equal(firstSession.willDownloadListenerCount, 1);

  // Hard safety deadline (1000ms + 25ms + 40ms) also auto-aborts and resets stalled renderer without wedge.
  const secondWin = harness.windows[1];
  await new Promise((r) => setTimeout(r, 1180));
  assert.equal(controller.isRecording(), false, 'hard safety deadline must clear activeRecording');
  assert.equal(secondWin.isDestroyed(), true, 'hard safety deadline must destroy stalled window');

  // After hard deadline reset, a third recording starts cleanly.
  const third = await controller.startRecording(
    { recording_id: 'rec-after-hard-deadline', max_duration_ms: 2000 },
    leaseA,
  );
  assert.equal(third.recording_id, 'rec-after-hard-deadline');
  assert.equal(harness.sessions.length, 3);
  assert.equal(harness.sessions[2].willDownloadListenerCount, 1);
});

test('captureWindow_mid_start_revoke_and_dispose_abort_cleanly', async (t) => {
  // 1. revokePlugin while getDesktopSources is awaiting.
  const sourcesGate = makeDeferred();
  const harness1 = createFakeCaptureHarness({
    getSourcesHook: () => sourcesGate.promise,
  });
  const ctrl1 = new captureWindow.CaptureWindowController(harness1.deps);
  t.after(async () => {
    ctrl1.dispose();
    await ctrl1.destroy();
  });

  const startPromise1 = ctrl1.startRecording({ recording_id: 'rec-mid-src' }, leaseA);
  await ctrl1.revokePlugin('agistack.opensky');
  sourcesGate.resolve([{ id: 'screen:1:0', name: 'Primary', display_id: '1' }]);
  await assert.rejects(() => startPromise1, /cancelled by lifecycle teardown/i);
  assert.equal(harness1.windows.length, 0, 'revoked mid-start must not create a capture window');
  assert.equal(ctrl1.isRecording(), false);

  // 2. dispose + destroy while win.loadURL is awaiting.
  const loadGate = makeDeferred();
  const harness2 = createFakeCaptureHarness({
    loadUrlHook: () => loadGate.promise,
  });
  const ctrl2 = new captureWindow.CaptureWindowController(harness2.deps);
  t.after(async () => {
    ctrl2.dispose();
    await ctrl2.destroy();
  });

  const startPromise2 = ctrl2.startRecording({ recording_id: 'rec-mid-load' }, leaseA);
  // Wait a microtask so getDesktopSources resolves and ensureCaptureWindow enters loadURL.
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(harness2.windows.length, 1);
  ctrl2.dispose();
  const destroyTask = ctrl2.destroy();
  loadGate.resolve();
  await assert.rejects(() => startPromise2, /closed before initialization|cancelled|disposed/i);
  await destroyTask;
  assert.equal(harness2.windows[0].isDestroyed(), true);
  assert.equal(ctrl2.isRecording(), false);
});

test('capturePreload_handles_chunk_rejection_and_single_flight_cancel_without_unhandled_rejection', async (t) => {
  const sent = [];
  const ipcHandlers = new Map();
  const fakeElectron = {
    ipcRenderer: {
      on(channel, fn) {
        const list = ipcHandlers.get(channel) ?? [];
        list.push(fn);
        ipcHandlers.set(channel, list);
      },
      send(channel, payload) {
        sent.push({ channel, payload });
      },
    },
  };

  const unhandled = [];
  const onUnhandled = (reason) => unhandled.push(reason);
  process.on('unhandledRejection', onUnhandled);

  let nextStreamGate = null;
  let lastRecorder = null;
  let tracksStopped = 0;

  const origLoad = Module._load;
  const origNavigatorDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  const origMediaRecorderDesc = Object.getOwnPropertyDescriptor(globalThis, 'MediaRecorder');
  const preloadDistPath = require.resolve('../dist/capturePreload.js');
  delete require.cache[preloadDistPath];

  t.after(() => {
    process.removeListener('unhandledRejection', onUnhandled);
    Module._load = origLoad;
    delete require.cache[preloadDistPath];
    if (origNavigatorDesc) {
      Object.defineProperty(globalThis, 'navigator', origNavigatorDesc);
    } else {
      delete globalThis.navigator;
    }
    if (origMediaRecorderDesc) {
      Object.defineProperty(globalThis, 'MediaRecorder', origMediaRecorderDesc);
    } else {
      delete globalThis.MediaRecorder;
    }
  });

  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      mediaDevices: {
        async getUserMedia() {
          if (nextStreamGate) {
            const gate = nextStreamGate;
            nextStreamGate = null;
            await gate.promise;
          }
          return {
            getTracks: () => [
              {
                stop() {
                  tracksStopped += 1;
                },
              },
            ],
          };
        },
      },
    },
  });

  class FakeMediaRecorder {
    static isTypeSupported() {
      return true;
    }
    constructor(stream, opts) {
      this.stream = stream;
      this.opts = opts;
      this.state = 'inactive';
      this.ondataavailable = null;
      this.onerror = null;
      this.onstop = null;
      lastRecorder = this;
    }
    start() {
      this.state = 'recording';
    }
    stop() {
      if (this.state === 'inactive') return;
      this.state = 'inactive';
      queueMicrotask(() => this.onstop?.());
    }
  }
  Object.defineProperty(globalThis, 'MediaRecorder', {
    configurable: true,
    value: FakeMediaRecorder,
  });

  Module._load = function patchedLoad(request, parent, isMain) {
    if (request === 'electron') return fakeElectron;
    return origLoad.call(this, request, parent, isMain);
  };

  require(preloadDistPath);

  const emitIpc = (channel, payload) => {
    for (const fn of ipcHandlers.get(channel) ?? []) {
      fn({}, payload);
    }
  };

  // 1. Single-flight early stop while getUserMedia is pending cancels cleanly and stops stream tracks.
  nextStreamGate = makeDeferred();
  const gateRef = nextStreamGate;
  emitIpc('capture:record-start', {
    recordingId: 'rec-early-cancel',
    sourceId: 'screen:1:0',
    fps: 15,
    maxDurationMs: 3000,
    maxBytes: 1024 * 1024,
    mimeType: 'video/webm',
    audio: false,
  });
  emitIpc('capture:record-stop', { recordingId: 'rec-early-cancel' });
  gateRef.resolve();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(tracksStopped, 1, 'cancelled getUserMedia stream tracks must be stopped');
  assert.equal(lastRecorder, null, 'MediaRecorder must not start after early cancel');
  assert.equal(
    sent.some((m) => m.channel === 'capture:record-error' && m.payload.recordingId === 'rec-early-cancel'),
    true,
  );

  // 2. Rejecting blob.arrayBuffer() in ondataavailable emits capture:record-error cleanly (0 unhandled rejections, 0 record-ended).
  sent.length = 0;
  emitIpc('capture:record-start', {
    recordingId: 'rec-chunk-fail',
    sourceId: 'screen:1:0',
    fps: 15,
    maxDurationMs: 5000,
    maxBytes: 1024 * 1024,
    mimeType: 'video/webm',
    audio: false,
  });
  await new Promise((r) => setTimeout(r, 20));
  assert.ok(lastRecorder, 'MediaRecorder must start for rec-chunk-fail');

  lastRecorder.ondataavailable?.({
    data: {
      size: 64,
      arrayBuffer: () => Promise.reject(new Error('simulated blob read failure')),
    },
  });
  await new Promise((r) => setTimeout(r, 30));

  assert.equal(unhandled.length, 0, `unexpected unhandled rejections: ${unhandled.map(String).join(', ')}`);
  const errorMsgs = sent.filter(
    (m) => m.channel === 'capture:record-error' && m.payload.recordingId === 'rec-chunk-fail',
  );
  const endedMsgs = sent.filter(
    (m) => m.channel === 'capture:record-ended' && m.payload.recordingId === 'rec-chunk-fail',
  );
  assert.equal(errorMsgs.length, 1, 'must emit exactly one capture:record-error on chunk failure');
  assert.match(errorMsgs[0].payload.message, /simulated blob read failure/);
  assert.equal(endedMsgs.length, 0, 'must never emit capture:record-ended after chunk failure');
});

test('captureWindow_pcm_stream_stops_cleanly_on_bridge_disconnect_or_bar_stop', async (t) => {
  const harness = createFakeCaptureHarness();
  const controller = new captureWindow.CaptureWindowController(harness.deps);
  const bridge = await surfaceBridge.startSurfaceBridge();
  const detach = captureWindow.attachCaptureWindowToBridge(bridge, controller);
  t.after(async () => {
    detach();
    controller.dispose();
    await controller.destroy();
    await bridge.close();
  });

  assert.equal(bridge.hasMethod('capture.audio_start'), true, 'bridge must expose capture.audio_start');
  assert.equal(bridge.hasMethod('capture.audio_stop'), true, 'bridge must expose capture.audio_stop');

  const connectClient = async () => {
    const ws = new WebSocket(
      `ws://127.0.0.1:${bridge.port}${surfaceBridge.SURFACE_BRIDGE_PATH}`,
      { headers: { Authorization: `Bearer ${bridge.token}` } },
    );
    await new Promise((resolve, reject) => {
      ws.once('open', resolve);
      ws.once('error', reject);
    });
    const notifications = [];
    const responses = new Map();
    ws.on('message', (raw) => {
      const msg = JSON.parse(raw.toString('utf8'));
      if (msg.id !== undefined) {
        const waiter = responses.get(msg.id);
        if (waiter) {
          responses.delete(msg.id);
          waiter(msg);
        }
      } else if (msg.method) {
        notifications.push(msg);
      }
    });
    let nextId = 1;
    const rpc = (method, params) =>
      new Promise((resolve) => {
        const id = nextId++;
        responses.set(id, resolve);
        ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, scope: leaseA, params }));
      });
    return { ws, notifications, rpc };
  };

  // 1. Start 16kHz PCM16 audio capture via surface bridge.
  const client1 = await connectClient();
  t.after(() => {
    if (client1.ws.readyState === WebSocket.OPEN) client1.ws.close();
  });

  const start1 = await client1.rpc('capture.audio_start', {
    session_id: 'aud-bar-1',
    sample_rate_hz: 16_000,
    frame_ms: 20,
  });
  assert.equal(start1.error, undefined);
  assert.equal(start1.result.ok, true);
  assert.equal(start1.result.session_id, 'aud-bar-1');
  assert.equal(start1.result.sample_rate_hz, 16_000);
  assert.equal(harness.windows.length, 1);

  const win1 = harness.windows[0];
  const sess1 = harness.sessions[0];

  // Worklet JS is served strictly from pinned synthetic origin; external origins remain blocked.
  const httpsHandler = sess1.protocolHandlers.get('https');
  const workletResp = await httpsHandler({
    url: 'https://capture.agistack.invalid/pcm-worklet.js',
  });
  assert.equal(workletResp.status, 200);
  assert.match(workletResp.headers.get('content-type') ?? '', /javascript/i);
  const workletCode = await workletResp.text();
  assert.match(workletCode, /AudioWorkletProcessor/);

  // Media permission is granted ONLY to https://capture.agistack.invalid and NEVER to FloatingBarView.
  assert.equal(
    sess1.permissionCheckHandler(win1.webContents, 'media', 'https://capture.agistack.invalid', {
      mediaType: 'audio',
    }),
    true,
  );
  assert.equal(
    sess1.permissionCheckHandler(win1.webContents, 'media', 'http://127.0.0.1:41234', {
      mediaType: 'audio',
    }),
    false,
    'FloatingBarView origin must NEVER receive media permission',
  );

  // Trusted IPC audio frame pushes capture.audio_frame notification over WS bridge.
  const pcm16 = Uint8Array.from([0x00, 0x10, 0x00, 0xf0, 0x00, 0x20, 0x00, 0xe0]);
  const trustedEvent = { sender: { id: win1.webContents.id }, senderFrame: win1.webContents.mainFrame };
  harness.ipcMain.emit('capture:audio-frame', trustedEvent, {
    sessionId: 'aud-bar-1',
    streamId: 'aud-bar-1',
    pcm16,
    sampleRate: 16_000,
    rms: 0.42,
    timestampMs: 12_345,
  });

  await new Promise((r) => setTimeout(r, 30));
  const audioFrames = client1.notifications.filter((n) => n.method === 'capture.audio_frame');
  assert.equal(audioFrames.length, 1, 'bridge must forward capture.audio_frame notification');
  assert.equal(audioFrames[0].params.session_id, 'aud-bar-1');
  assert.equal(audioFrames[0].params.sample_rate_hz, 16_000);
  assert.deepEqual(Buffer.from(audioFrames[0].params.pcm_base64, 'base64'), Buffer.from(pcm16));

  // 2. Bar stop (`capture.audio_stop`) stops AudioWorklet + cleans up hidden capture window cleanly.
  const stop1 = await client1.rpc('capture.audio_stop', { session_id: 'aud-bar-1' });
  assert.equal(stop1.error, undefined);
  assert.equal(stop1.result.stopped, true);
  assert.equal(
    win1.sentMessages.some((m) => m.channel === 'capture:audio-stop'),
    true,
    'capturePreload must receive capture:audio-stop on bar stop',
  );
  assert.equal(win1.isDestroyed(), true, 'idle capture window must be destroyed after bar stop');

  // Late audio frame after stop is ignored.
  harness.ipcMain.emit('capture:audio-frame', trustedEvent, {
    sessionId: 'aud-bar-1',
    streamId: 'aud-bar-1',
    pcm16,
    sampleRate: 16_000,
  });
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(
    client1.notifications.filter((n) => n.method === 'capture.audio_frame').length,
    1,
    'no frames may be forwarded after capture.audio_stop',
  );

  // 3. Bridge disconnect stops an active 24kHz PCM16 audio capture cleanly without leaking mic handles.
  const start2 = await client1.rpc('capture.audio_start', {
    session_id: 'aud-disconnect-2',
    sample_rate_hz: 24_000,
    frame_ms: 20,
  });
  assert.equal(start2.result.ok, true);
  assert.equal(start2.result.sample_rate_hz, 24_000);
  const win2 = harness.windows[1];
  assert.equal(win2.isDestroyed(), false);

  client1.ws.terminate();
  for (let i = 0; i < 40 && !win2.isDestroyed(); i += 1) {
    await new Promise((r) => setTimeout(r, 15));
  }
  assert.equal(
    win2.sentMessages.some((m) => m.channel === 'capture:audio-stop'),
    true,
    'bridge disconnect teardown must send capture:audio-stop before destroying capture window',
  );
  assert.equal(
    win2.isDestroyed(),
    true,
    'bridge disconnect teardown must destroy hidden capture window',
  );
});

test('pcmWorklet resamples 48kHz audio to 20ms mono PCM16 at 16kHz and 24kHz and stops on message', async () => {
  const { readFileSync } = await import('node:fs');
  const vm = await import('node:vm');
  const { fileURLToPath } = await import('node:url');
  const workletPath = fileURLToPath(new URL('../electron/pcmWorklet.js', import.meta.url));
  const code = readFileSync(workletPath, 'utf8');

  const registered = new Map();
  class MockAudioWorkletProcessor {
    constructor() {
      this.emitted = [];
      this.port = {
        onmessage: null,
        postMessage: (msg) => {
          this.emitted.push(msg);
        },
      };
    }
  }
  const sandbox = {
    AudioWorkletProcessor: MockAudioWorkletProcessor,
    registerProcessor: (name, ctor) => registered.set(name, ctor),
    sampleRate: 48_000,
    Float32Array,
    Int16Array,
    Uint8Array,
    DataView,
    Math,
    Number,
  };
  vm.runInNewContext(code, sandbox);
  const ProcessorCtor = registered.get('agistack-pcm16-capture');
  assert.equal(typeof ProcessorCtor, 'function', 'worklet must register agistack-pcm16-capture');

  // 48kHz stereo -> 16kHz mono 20ms => 320 samples => 640 bytes LE PCM16.
  const proc16 = new ProcessorCtor({ processorOptions: { targetSampleRate: 16_000, frameMs: 20 } });
  const chunk48k = new Float32Array(1024);
  for (let i = 0; i < chunk48k.length; i += 1) {
    chunk48k[i] = 0.5 * Math.sin((2 * Math.PI * 440 * i) / 48_000);
  }
  assert.equal(proc16.process([[chunk48k, chunk48k]]), true);
  assert.equal(proc16.emitted.length >= 1, true, 'must emit 20ms 16kHz PCM16 frame');
  assert.equal(proc16.emitted[0].sampleRate, 16_000);
  assert.equal(proc16.emitted[0].pcm16.byteLength, 640);
  assert.equal(proc16.emitted[0].rms > 0.2 && proc16.emitted[0].rms <= 1, true);

  // 48kHz mono -> 24kHz mono 20ms => 480 samples => 960 bytes LE PCM16.
  const proc24 = new ProcessorCtor({ processorOptions: { targetSampleRate: 24_000, frameMs: 20 } });
  assert.equal(proc24.process([[chunk48k]]), true);
  assert.equal(proc24.emitted.length >= 1, true, 'must emit 20ms 24kHz PCM16 frame');
  assert.equal(proc24.emitted[0].sampleRate, 24_000);
  assert.equal(proc24.emitted[0].pcm16.byteLength, 960);

  // Stop message halts processor cleanly (process returns false).
  proc16.port.onmessage({ data: { type: 'stop' } });
  assert.equal(proc16.process([[chunk48k]]), false);
});

test('captureWindow_and_capture_frame_translate_native_decimal_and_hex_window_ids', async (t) => {
  const surfaceCapture = require('../dist/surfaceCaptureHandlers.js');
  const sources = [
    {
      id: 'window:67108871:0',
      name: 'Editor',
      display_id: '',
      thumbnail: {
        getSize: () => ({ width: 32, height: 18 }),
        toPNG: () => Buffer.from('png-bytes'),
        toJPEG: () => Buffer.from('jpg-bytes'),
      },
    },
  ];

  // 1. CaptureWindowController.startRecording must resolve both hex and decimal X11/macOS window IDs.
  const harness = createFakeCaptureHarness({ sources });
  const controller = new captureWindow.CaptureWindowController(harness.deps);
  t.after(async () => {
    controller.dispose();
    await controller.destroy();
  });

  const startedHex = await controller.startRecording(
    { recording_id: 'rec-hex-win', window_id: '0x04000007', max_duration_ms: 2000 },
    leaseA,
  );
  assert.equal(startedHex.source_id, 'window:67108871:0');
  controller.dispose();

  const harness2 = createFakeCaptureHarness({ sources });
  const controller2 = new captureWindow.CaptureWindowController(harness2.deps);
  t.after(async () => {
    controller2.dispose();
    await controller2.destroy();
  });
  const startedDec = await controller2.startRecording(
    { recording_id: 'rec-dec-win', window_id: '67108871', max_duration_ms: 2000 },
    leaseA,
  );
  assert.equal(startedDec.source_id, 'window:67108871:0');

  // 2. capture.frame must also resolve native hex/decimal window IDs and still reject unknown/zero IDs.
  const handlers = surfaceCapture.buildElectronCaptureInspectionHandlers(
    {
      desktopCapturer: { getSources: async () => sources },
      screen: { getPrimaryDisplay: () => ({ id: 1, bounds: { x: 0, y: 0, width: 100, height: 100 } }), getAllDisplays: () => [] },
      systemPreferences: {},
    },
    { withCaptureHidden: async (fn) => fn() },
  );
  const frameHex = await handlers['capture.frame']({ window_id: '0x04000007', format: 'png' });
  assert.equal(frameHex.source_id, 'window:67108871:0');
  await assert.rejects(
    () => handlers['capture.frame']({ window_id: '0x0', format: 'png' }),
    /Requested capture source not found/,
  );
});


