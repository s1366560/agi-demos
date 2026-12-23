import test from 'node:test';
import assert from 'node:assert/strict';

import * as captureWindow from '../dist/captureWindow.js';
import { installDefaultSessionMediaDenial } from '../dist/captureWindowSession.js';
import { createFakeCaptureHarness, makeDeferred } from './helpers/captureHarness.mjs';

const { CaptureWindowController } = captureWindow;
const LEASE_A = { plugin_id: 'agistack.opensky', generation: 1, lease_id: 'lease-a-1' };
const LEASE_A_G2 = { plugin_id: 'agistack.opensky', generation: 2, lease_id: 'lease-a-2' };
const LEASE_B = { plugin_id: 'agistack.other', generation: 1, lease_id: 'lease-b-1' };

test('cancelled in-flight startAudioStream clears startingAttempt, destroys idle window, and ignores stale stop session_id', async () => {
  const load1 = makeDeferred();
  const harness = createFakeCaptureHarness(captureWindow, {
    loadUrlHook: () => load1.promise,
  });

  const controller = new CaptureWindowController(harness.deps);

  // 1. Start audio while loadURL is pending, then stop it -> startingAttempt MUST clear and idle window destroy!
  const pendingStart = controller.startAudioStream(
    { session_id: 'aud-cancel-1', sample_rate_hz: 16_000, frame_ms: 20 },
    LEASE_A,
  );
  // Attach rejection handler immediately so canceling before loadURL resolves never triggers unhandledRejection.
  const startOutcome = pendingStart.then(
    () => ({ ok: true }),
    (err) => ({ ok: false, message: String(err?.message ?? err) }),
  );
  await Promise.resolve();
  assert.equal(harness.windows.length, 1);

  const stopRes = await controller.stopAudioStream({ session_id: 'aud-cancel-1' }, LEASE_A);
  assert.equal(stopRes.stopped, true);
  assert.equal(stopRes.session_id, 'aud-cancel-1');
  assert.equal(
    harness.windows[0].isDestroyed(),
    true,
    'idle capture window must be destroyed immediately once cancelled startingAttempt is cleared',
  );

  load1.resolve();
  const outcome = await startOutcome;
  assert.equal(outcome.ok, false);
  assert.match(outcome.message, /cancelled|closed before initialization/i);
  assert.equal(controller.isAudioStreaming(), false);

  // 2. Stale stop({ session_id: oldId }) MUST NOT cancel a newer in-flight start!
  const load2 = makeDeferred();
  const harness2 = createFakeCaptureHarness(captureWindow, {
    loadUrlHook: () => load2.promise,
  });
  const controller2 = new CaptureWindowController(harness2.deps);
  const startNew = controller2.startAudioStream(
    { session_id: 'aud-new-2', sample_rate_hz: 24_000, frame_ms: 20 },
    LEASE_A,
  );
  await Promise.resolve();

  const staleStop = await controller2.stopAudioStream({ session_id: 'aud-old-1' }, LEASE_A);
  assert.equal(staleStop.stopped, false);

  load2.resolve();
  const started = await startNew;
  assert.equal(started.ok, true);
  assert.equal(started.session_id, 'aud-new-2');
  assert.equal(controller2.isAudioStreaming(), true);
  await controller2.destroy();
});

test('cross-plugin capture.audio_start is rejected and same-owner replacement emits capture.audio_stopped', async () => {
  const harness = createFakeCaptureHarness(captureWindow);
  const controller = new CaptureWindowController(harness.deps);
  const emitted = [];
  controller.setBridgeEmitter((method, params) => emitted.push({ method, params }));

  const s1 = await controller.startAudioStream(
    { session_id: 'aud-owner-1', sample_rate_hz: 16_000, frame_ms: 20 },
    LEASE_A,
  );
  assert.equal(s1.ok, true);

  // Cross-plugin and cross-generation hijacks MUST be rejected fail-closed.
  await assert.rejects(
    controller.startAudioStream({ session_id: 'aud-hijack', sample_rate_hz: 16_000 }, LEASE_B),
    /different plugin/i,
  );
  await assert.rejects(
    controller.startAudioStream({ session_id: 'aud-hijack-g2', sample_rate_hz: 16_000 }, LEASE_A_G2),
    /different plugin/i,
  );

  // Same-owner replacement succeeds and emits capture.audio_stopped for the replaced session.
  const s2 = await controller.startAudioStream(
    { session_id: 'aud-owner-2', sample_rate_hz: 24_000, frame_ms: 20 },
    LEASE_A,
  );
  assert.equal(s2.ok, true);
  assert.equal(s2.session_id, 'aud-owner-2');
  assert.equal(
    emitted.some(
      (e) =>
        e.method === 'capture.audio_stopped' &&
        e.params.session_id === 'aud-owner-1' &&
        e.params.reason === 'replaced_by_new_session',
    ),
    true,
    'same-owner replacement must emit capture.audio_stopped for replaced session',
  );

  await controller.destroy();
});

test('captureWindowSession separates video vs audio permissions and defaultSession denies media and display-capture', async () => {
  // 1. Default session helper denies media and display-capture fail-closed.
  let checkHandler = null;
  let reqHandler = null;
  let displayHandler = null;
  installDefaultSessionMediaDenial({
    setPermissionCheckHandler: (fn) => {
      checkHandler = fn;
    },
    setPermissionRequestHandler: (fn) => {
      reqHandler = fn;
    },
    setDisplayMediaRequestHandler: (fn) => {
      displayHandler = fn;
    },
  });
  assert.equal(checkHandler(null, 'media', 'http://127.0.0.1:41234'), false);
  assert.equal(checkHandler(null, 'display-capture', 'http://127.0.0.1:41234'), false);

  let mediaGranted = true;
  let displayGranted = true;
  reqHandler(null, 'media', (ok) => {
    mediaGranted = ok;
  });
  reqHandler(null, 'display-capture', (ok) => {
    displayGranted = ok;
  });
  assert.equal(mediaGranted, false);
  assert.equal(displayGranted, false);

  let displayStreams = { video: 'leak' };
  displayHandler({}, (streams) => {
    displayStreams = streams;
  });
  assert.deepEqual(displayStreams, {});

  // 2. Capture session separates video vs audio modes strictly.
  const harness = createFakeCaptureHarness(captureWindow);
  const controller = new CaptureWindowController(harness.deps);
  await controller.startAudioStream(
    { session_id: 'aud-perm-1', sample_rate_hz: 16_000, frame_ms: 20 },
    LEASE_A,
  );
  const win = harness.windows[0];
  const sess = harness.sessions[0];
  const origin = 'https://capture.agistack.invalid';

  // Only audio is active -> audio media allowed, video/display-capture/unspecified/mixed denied!
  assert.equal(
    sess.permissionCheckHandler(win.webContents, 'media', origin, { mediaType: 'audio' }),
    true,
  );
  assert.equal(
    sess.permissionCheckHandler(win.webContents, 'media', origin, { mediaType: 'video' }),
    false,
  );
  assert.equal(sess.permissionCheckHandler(win.webContents, 'media', origin, {}), false);
  assert.equal(
    sess.permissionCheckHandler(win.webContents, 'media', origin, {
      mediaTypes: ['audio', 'video'],
    }),
    false,
  );
  assert.equal(sess.permissionCheckHandler(win.webContents, 'display-capture', origin, {}), false);

  let reqAudio = false;
  let reqVideo = true;
  sess.permissionRequestHandler(
    win.webContents,
    'media',
    (ok) => {
      reqAudio = ok;
    },
    { mediaTypes: ['audio'], securityOrigin: origin },
  );
  sess.permissionRequestHandler(
    win.webContents,
    'media',
    (ok) => {
      reqVideo = ok;
    },
    { mediaTypes: ['video'], securityOrigin: origin },
  );
  assert.equal(reqAudio, true);
  assert.equal(reqVideo, false);

  await controller.destroy();
});

test('concurrent ensureCaptureWindow awaits readyPromise before returning window', async () => {
  const loadDeferred = makeDeferred();
  let loaded = false;
  const harness = createFakeCaptureHarness(captureWindow, {
    sources: [{ id: 'screen:1:0', name: 'Entire Screen', display_id: 'display-1' }],
    loadUrlHook: async () => {
      await loadDeferred.promise;
      loaded = true;
    },
  });
  const controller = new CaptureWindowController(harness.deps);

  // Start recording (creates window, awaits loadURL) AND concurrently start audio stream.
  const recPromise = controller.startRecording(
    { display_id: 'display-1', duration_ms: 3000 },
    LEASE_A,
  );
  const audPromise = controller.startAudioStream(
    { session_id: 'aud-concurrent-1', sample_rate_hz: 16_000, frame_ms: 20 },
    LEASE_A,
  );

  // Before loadURL resolves, audio start MUST NOT have sent capture:audio-start to an unloaded window!
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(loaded, false);
  assert.equal(harness.windows.length, 1);
  assert.equal(
    harness.windows[0].sentMessages.some((m) => m.channel === 'capture:audio-start'),
    false,
    'concurrent audio start must wait for readyPromise before sending capture:audio-start',
  );

  loadDeferred.resolve();
  const [recRes, audRes] = await Promise.all([recPromise, audPromise]);
  assert.equal(recRes.ok, true);
  assert.equal(audRes.ok, true);
  assert.equal(harness.windows.length, 1);
  assert.equal(
    harness.windows[0].sentMessages.some((m) => m.channel === 'capture:audio-start'),
    true,
  );
  await controller.destroy();
});
