import test from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { WebSocket } from 'ws';

const require = createRequire(import.meta.url);
const guards = require('../dist/securityGuards.js');
const recovery = require('../dist/hostRecovery.js');
const hostProcess = require('../dist/hostProcess.js');
const surfaceBridge = require('../dist/surfaceBridge.js');
const surfaceWindows = require('../dist/surfaceWindows.js');

function makeTempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function writeExecutableScript(dir, name, jsSource) {
  const scriptPath = path.join(dir, name);
  fs.writeFileSync(scriptPath, `#!/usr/bin/env node\n${jsSource}`, { mode: 0o755 });
  return scriptPath;
}

test('shouldInjectIpcSecret_allows_main_and_bar_only_and_rejects_auxiliary_windows_and_subframes', () => {
  const trustedOrigin = 'http://127.0.0.1:41234';
  const trustedOrigins = guards.buildTrustedOrigins(trustedOrigin);

  const mainFrame = { url: `${trustedOrigin}/`, origin: trustedOrigin };
  mainFrame.top = mainFrame;

  const barFrame = { url: `${trustedOrigin}/#/surface/demo.surface/bar`, origin: trustedOrigin };
  barFrame.top = barFrame;

  const approvalFrame = { url: 'data:text/html;charset=utf-8,approval', origin: 'null' };
  approvalFrame.top = approvalFrame;

  const overlayFrame = { url: `${trustedOrigin}/overlay`, origin: trustedOrigin };
  overlayFrame.top = overlayFrame;

  const mainSubFrame = { url: `${trustedOrigin}/api/v1/plugins/ext.demo/assets/index.html`, origin: 'null', top: mainFrame };
  const barSubFrame = { url: `${trustedOrigin}/api/v1/plugins/demo.surface/assets/frame.html`, origin: 'null', top: barFrame };

  const mainWin = { destroyed: false, webContentsId: 10, mainFrame };
  const barWin = { destroyed: false, webContentsId: 20, mainFrame: barFrame };
  const trustedWindows = [mainWin, barWin];

  // Allowed: mainWindow mainFrame, xhr, webSocket
  for (const [resourceType, url] of [
    ['mainFrame', `${trustedOrigin}/`],
    ['xhr', `${trustedOrigin}/api/v1/ui/assembly`],
    ['webSocket', 'ws://127.0.0.1:41234/api/v1/ws'],
  ]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: 10,
          resourceType,
          url,
          frame: mainFrame,
          requestHeaders: { Origin: trustedOrigin },
        },
        trustedWindows,
        trustedOrigins,
      ),
      true,
      `mainWin ${resourceType} must be allowed`,
    );
  }

  // Allowed: floatingBarWindow mainFrame, xhr, webSocket
  for (const [resourceType, url] of [
    ['mainFrame', `${trustedOrigin}/#/surface/demo.surface/bar`],
    ['xhr', `${trustedOrigin}/api/v1/ui/assembly`],
    ['webSocket', 'ws://127.0.0.1:41234/api/v1/events/stream'],
  ]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: 20,
          resourceType,
          url,
          frame: barFrame,
          requestHeaders: { origin: trustedOrigin },
        },
        trustedWindows,
        trustedOrigins,
      ),
      true,
      `barWin ${resourceType} must be allowed`,
    );
  }

  // Backward-compatible single-window call still works
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 10,
        resourceType: 'xhr',
        url: `${trustedOrigin}/api/v1/plugins`,
        frame: mainFrame,
        requestHeaders: { Origin: trustedOrigin },
      },
      mainWin,
      trustedOrigins,
    ),
    true,
  );

  // Denied: approvalWindow (id 30) and overlayWindow (id 40) even on trusted URLs/origins
  for (const [id, frame] of [
    [30, approvalFrame],
    [40, overlayFrame],
  ]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: id,
          resourceType: 'xhr',
          url: `${trustedOrigin}/api/v1/plugins`,
          frame,
          requestHeaders: { Origin: trustedOrigin },
        },
        trustedWindows,
        trustedOrigins,
      ),
      false,
      `auxiliary window ${id} must be rejected`,
    );
  }

  // Denied: subframes on both mainWindow and floatingBarWindow
  for (const [id, frame] of [
    [10, mainSubFrame],
    [20, barSubFrame],
  ]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: id,
          resourceType: 'xhr',
          url: `${trustedOrigin}/api/v1/plugins`,
          frame,
          requestHeaders: {},
        },
        trustedWindows,
        trustedOrigins,
      ),
      false,
    );
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: id,
          resourceType: 'subFrame',
          url: `${trustedOrigin}/api/v1/plugins/x/assets/a.html`,
          frame: id === 10 ? mainFrame : barFrame,
          requestHeaders: {},
        },
        trustedWindows,
        trustedOrigins,
      ),
      false,
    );
  }

  // Denied: Origin: null and untrusted Origin header on floatingBarWindow
  for (const badHeaders of [{ Origin: 'null' }, { origin: 'null' }, { Origin: 'https://evil.example' }]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: 20,
          resourceType: 'xhr',
          url: `${trustedOrigin}/api/v1/plugins`,
          frame: barFrame,
          requestHeaders: badHeaders,
        },
        trustedWindows,
        trustedOrigins,
      ),
      false,
    );
  }

  // Denied: destroyed floatingBarWindow while live mainWindow still succeeds
  const partialTrusted = [mainWin, { ...barWin, destroyed: true }];
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 20,
        resourceType: 'xhr',
        url: `${trustedOrigin}/api/v1/plugins`,
        frame: barFrame,
        requestHeaders: { Origin: trustedOrigin },
      },
      partialTrusted,
      trustedOrigins,
    ),
    false,
  );
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 10,
        resourceType: 'xhr',
        url: `${trustedOrigin}/api/v1/plugins`,
        frame: mainFrame,
        requestHeaders: { Origin: trustedOrigin },
      },
      partialTrusted,
      trustedOrigins,
    ),
    true,
  );

  // Case-insensitive header stripping removes spoofed secret headers
  const cleaned = guards.stripHeaderCaseInsensitive(
    { 'X-AGISTACK-IPC-SECRET': 'forged', 'x-agistack-ipc-secret': 'forged2', Accept: '*/*' },
    'x-agistack-ipc-secret',
  );
  assert.deepEqual(cleaned, { Accept: '*/*' });
});

test('assertFloatingBarIpcSender_rejects_main_and_other_windows_and_main_ipc_rejects_bar', async () => {
  const origin = 'http://127.0.0.1:45555';
  const trustedOrigins = guards.buildTrustedOrigins(origin);
  const mainFrame = { url: `${origin}/chat`, origin };
  const barFrame = { url: `${origin}/#/surface/demo.surface/bar`, origin };
  const barSubFrame = { url: `${origin}/sub`, origin, top: barFrame };
  const otherFrame = { url: `${origin}/other`, origin };

  const mainWin = { destroyed: false, webContentsId: 12, mainFrame };
  const barWin = { destroyed: false, webContentsId: 22, mainFrame: barFrame };

  // Floating bar guard accepts ONLY live barWin mainFrame on trusted origin
  assert.doesNotThrow(() => {
    guards.assertFloatingBarIpcSender({ sender: { id: 22 }, senderFrame: barFrame }, barWin, trustedOrigins);
  });

  // Floating bar guard rejects mainWindow, auxiliary windows, subframes, destroyed barWin, untrusted origins
  assert.throws(() => {
    guards.assertFloatingBarIpcSender({ sender: { id: 12 }, senderFrame: mainFrame }, barWin, trustedOrigins);
  });
  assert.throws(() => {
    guards.assertFloatingBarIpcSender({ sender: { id: 33 }, senderFrame: otherFrame }, barWin, trustedOrigins);
  });
  assert.throws(() => {
    guards.assertFloatingBarIpcSender({ sender: { id: 22 }, senderFrame: barSubFrame }, barWin, trustedOrigins);
  });
  assert.throws(() => {
    guards.assertFloatingBarIpcSender(
      { sender: { id: 22 }, senderFrame: barFrame },
      { ...barWin, destroyed: true },
      trustedOrigins,
    );
  });
  assert.throws(() => {
    const evilFrame = { url: 'https://evil.example/#/surface/demo.surface/bar', origin: 'https://evil.example' };
    guards.assertFloatingBarIpcSender(
      { sender: { id: 22 }, senderFrame: evilFrame },
      { destroyed: false, webContentsId: 22, mainFrame: evilFrame },
      trustedOrigins,
    );
  });

  // Main privileged IPC guard strictly rejects floatingBarWindow
  assert.throws(() => {
    guards.assertTrustedIpcSender({ sender: { id: 22 }, senderFrame: barFrame }, mainWin, trustedOrigins);
  });

  // bindFloatingBarIpc registers strictly the 3 non-privileged channels and enforces bar sender
  const handlers = new Map();
  const fakeIpc = {
    handle(channel, fn) {
      handlers.set(channel, fn);
    },
  };
  const actions = [];
  surfaceWindows.bindFloatingBarIpc(
    fakeIpc,
    () => barWin,
    () => trustedOrigins,
    {
      resize: (w, h) => {
        actions.push(['resize', w, h]);
        return { ok: true };
      },
      hide: () => {
        actions.push(['hide']);
        return { ok: true };
      },
    },
    () => {
      actions.push(['focus-main']);
    },
  );

  assert.deepEqual(
    [...handlers.keys()].sort(),
    ['surface:bar-hide', 'surface:bar-resize', 'surface:focus-main'],
  );

  // Main window cannot invoke floating bar channels
  await assert.rejects(async () => {
    await handlers.get('surface:bar-hide')({ sender: { id: 12 }, senderFrame: mainFrame });
  });

  // Floating bar succeeds on the 3 non-privileged channels
  await handlers.get('surface:bar-resize')({ sender: { id: 22 }, senderFrame: barFrame }, { width: 520, height: 84 });
  await handlers.get('surface:bar-hide')({ sender: { id: 22 }, senderFrame: barFrame });
  await handlers.get('surface:focus-main')({ sender: { id: 22 }, senderFrame: barFrame });
  assert.deepEqual(actions, [
    ['resize', 520, 84],
    ['hide'],
    ['focus-main'],
  ]);
});

test('surfaceBridge_rejects_origin_header_bad_path_or_wrong_bearer_token_and_tears_down_on_close', async (t) => {
  let teardownCount = 0;
  const receivedCalls = [];

  const server = await surfaceBridge.startSurfaceBridge({
    handlers: {
      'surface.open_floating_bar': async (params, ctx) => {
        receivedCalls.push({ method: ctx.method, lease: ctx.lease, params });
        return { opened: true, route: params.route };
      },
      'capture.displays': async (_params, ctx) => {
        receivedCalls.push({ method: ctx.method, lease: ctx.lease });
        return { displays: [{ id: 'display-1', primary: true }] };
      },
    },
    onTeardown: () => {
      teardownCount += 1;
    },
  });
  t.after(() => server.close());

  assert.match(server.token, /^[0-9a-f]{64}$/);
  assert.ok(server.port > 0);

  // Registering consent.approve must always be forbidden
  assert.throws(() => {
    server.registerMethod('consent.approve', async () => ({ approved: true }));
  });

  // Extensible method registration works cleanly (for Tasks 9/10/13)
  server.registerMethod('browser.ping', async (params, ctx) => ({
    pong: true,
    plugin_id: ctx.lease.plugin_id,
    echo: params.value ?? null,
  }));

  const validUrl = `ws://127.0.0.1:${server.port}/api/v1/desktop-surface/ws`;
  const validHeaders = { authorization: `Bearer ${server.token}` };

  // Upgrade gate rejects missing auth, wrong token, ANY Origin header, or wrong path
  for (const [target, options] of [
    [validUrl, {}],
    [validUrl, { headers: { authorization: `Bearer ${'0'.repeat(server.token.length)}` } }],
    [validUrl, { headers: { authorization: 'Bearer short' } }],
    [validUrl, { origin: 'http://127.0.0.1:8000', headers: validHeaders }],
    [validUrl, { origin: 'null', headers: validHeaders }],
    [`${validUrl}?extra=1`, { headers: validHeaders }],
    [`ws://127.0.0.1:${server.port}/api/v1/browser-bridge/ws`, { headers: validHeaders }],
  ]) {
    const badWs = new WebSocket(target, options);
    await once(badWs, 'error');
  }
  assert.equal(receivedCalls.length, 0);

  // Valid upgrade succeeds
  const ws = new WebSocket(validUrl, { headers: validHeaders });
  await once(ws, 'open');

  const ask = async (id, method, params) => {
    const reply = once(ws, 'message');
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    return JSON.parse((await reply)[0].toString());
  };

  // Missing lease tag is rejected
  const untagged = await ask(1, 'capture.displays', {});
  assert.ok(untagged.error);
  assert.equal(untagged.error.code, -32602);

  // consent.approve is NEVER available
  const approveAttempt = await ask(2, 'consent.approve', {
    scope: { plugin_id: 'demo.surface', generation: 1, lease_id: 'lease-1' },
    request_id: 'req-1',
  });
  assert.ok(approveAttempt.error);
  assert.equal(approveAttempt.error.code, -32601);

  // Valid tagged calls succeed
  const scope = { plugin_id: 'demo.surface', generation: 3, lease_id: 'lease-abc' };
  const barResp = await ask(3, 'surface.open_floating_bar', {
    scope,
    route: '#/surface/demo.surface/bar',
  });
  assert.deepEqual(barResp.result, { opened: true, route: '#/surface/demo.surface/bar' });
  assert.deepEqual(receivedCalls[0].lease, scope);

  const extResp = await ask(4, 'browser.ping', { scope, value: 42 });
  assert.deepEqual(extResp.result, { pong: true, plugin_id: 'demo.surface', echo: 42 });

  // Outbound epoch.bump notification reaches Host client
  const epochPromise = once(ws, 'message');
  const nextEpoch = server.emitEpochBump('escape_hotkey', { source: 'global_shortcut' });
  const epochFrame = JSON.parse((await epochPromise)[0].toString());
  assert.equal(epochFrame.jsonrpc, '2.0');
  assert.equal(epochFrame.method, 'epoch.bump');
  assert.equal(epochFrame.params.epoch, nextEpoch);
  assert.equal(epochFrame.params.reason, 'escape_hotkey');

  // Closing WS triggers deterministic teardown immediately
  const closedPromise = once(ws, 'close');
  ws.close();
  await closedPromise;
  await new Promise((r) => setTimeout(r, 25));
  assert.ok(teardownCount >= 1, 'WS close must trigger deterministic teardown');

  const countBeforeClose = teardownCount;
  await Promise.all([server.close(), server.close()]);
  assert.ok(teardownCount >= countBeforeClose);
});

test('hostProcess_and_hostRecovery_redact_AGISTACK_DESKTOP_SURFACE_TOKEN', async (t) => {
  const surfaceToken = 'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789';
  const redactedInline = recovery.redactSecrets(
    `boot env AGISTACK_DESKTOP_SURFACE_TOKEN=${surfaceToken} and AGISTACK_IPC_SECRET=ipc_val_999`,
  );
  assert.ok(!redactedInline.includes(surfaceToken), 'redactSecrets must redact AGISTACK_DESKTOP_SURFACE_TOKEN=');
  assert.ok(redactedInline.includes('AGISTACK_DESKTOP_SURFACE_TOKEN=[REDACTED]'));

  const dir = makeTempDir('agistack-surface-secret-');
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const mockHost = writeExecutableScript(
    dir,
    'mock-surface-host.js',
    `
process.stdout.write(JSON.stringify({ ready: true, profile: 'desktop', port: 44123, url: 'http://127.0.0.1:44123' }) + '\\n');
setTimeout(() => {
  process.stderr.write('leaked raw token ' + process.env.AGISTACK_DESKTOP_SURFACE_TOKEN + ' port=' + process.env.AGISTACK_DESKTOP_SURFACE_PORT + '\\n');
  process.exit(17);
}, 30);
`,
  );

  const logBuffer = new recovery.BoundedLogBuffer(50);
  const exitPromise = new Promise((resolve) => {
    const mgr = new hostProcess.DesktopHostProcessManager({
      logBuffer,
      isAppQuitting: () => false,
      onUnexpectedExit: (info) => resolve({ info, activeSecrets: mgr.activeSecrets }),
    });
    void mgr.spawn('ipc_secret_for_surface_test_1234', {
      disableExternalPlugins: false,
      baseEnv: {
        ...process.env,
        AGISTACK_DESKTOP_SURFACE_TOKEN: surfaceToken,
        AGISTACK_DESKTOP_SURFACE_PORT: '55111',
      },
      dataDir: dir,
      workspace: dir,
      readyTimeoutMs: 5_000,
      hostBin: mockHost,
      webDist: null,
    });
  });

  const { info, activeSecrets } = await exitPromise;
  assert.equal(info.exitCode, 17);
  assert.ok(activeSecrets.includes(surfaceToken), 'hostProcess.lastSecrets must include AGISTACK_DESKTOP_SURFACE_TOKEN');
  assert.ok(info.secretsToRedact.includes(surfaceToken), 'onUnexpectedExit.secretsToRedact must include AGISTACK_DESKTOP_SURFACE_TOKEN');
  const joinedLogs = info.recentLogs.join('\n');
  assert.ok(!joinedLogs.includes(surfaceToken), 'BoundedLogBuffer must redact AGISTACK_DESKTOP_SURFACE_TOKEN');
  assert.ok(joinedLogs.includes('port=55111'));

  const report = recovery.renderHostCrashReport(
    {
      phase: 'runtime',
      safeMode: false,
      errorMessage: `crash leaking ${surfaceToken}`,
      recentLogs: info.recentLogs,
      secretsToRedact: info.secretsToRedact,
    },
    new Date(),
  );
  assert.ok(!report.includes(surfaceToken), 'crash report must never contain raw AGISTACK_DESKTOP_SURFACE_TOKEN');
});
