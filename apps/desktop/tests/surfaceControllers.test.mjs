import test from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createRequire } from 'node:module';
import { WebSocket } from 'ws';

const require = createRequire(import.meta.url);
const guards = require('../dist/securityGuards.js');
const overlayMod = require('../dist/overlayWindow.js');
const surfaceBridge = require('../dist/surfaceBridge.js');
const surfaceWindows = require('../dist/surfaceWindows.js');
const trayMod = require('../dist/trayAndHotkeys.js');

const leaseA = { plugin_id: 'demo.alpha', generation: 1, lease_id: 'lease-a' };
const leaseAGen2 = { plugin_id: 'demo.alpha', generation: 2, lease_id: 'lease-a2' };
const leaseB = { plugin_id: 'demo.beta', generation: 1, lease_id: 'lease-b' };

test('floatingBar enforces route pinning, open/close races, generation checks, and strict dimensions', async () => {
  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');
  assert.equal(surfaceWindows.validateSurfaceRoute('#/surface/demo.alpha/bar', 'demo.alpha')?.hash, '#/surface/demo.alpha/bar');
  assert.equal(surfaceWindows.validateSurfaceRoute('#/surface/other.plugin/bar', 'demo.alpha'), null);
  assert.equal(surfaceWindows.validateSurfaceRoute('#/surface/demo.alpha/..', 'demo.alpha'), null);
  assert.equal(surfaceWindows.validateSurfaceRoute('https://evil.example', 'demo.alpha'), null);

  assert.equal(
    surfaceWindows.isAllowedFloatingBarNavigationUrl(
      'http://127.0.0.1:41234/#/surface/demo.alpha/bar',
      trustedOrigins,
      'demo.alpha',
    ),
    true,
  );
  for (const badNav of [
    'http://127.0.0.1:41234/',
    'http://127.0.0.1:41234/#/chat',
    'http://127.0.0.1:41234/#/surface/demo.beta/bar',
    'http://127.0.0.1:41234/?q=1#/surface/demo.alpha/bar',
    'https://evil.example/#/surface/demo.alpha/bar',
  ]) {
    assert.equal(
      surfaceWindows.isAllowedFloatingBarNavigationUrl(badNav, trustedOrigins, 'demo.alpha'),
      false,
      `floating bar navigation must block ${badNav}`,
    );
  }

  let resolveLoad;
  const loadedUrls = [];
  let showCalls = 0;
  let barClosedCb = null;
  const barCtrl = new surfaceWindows.FloatingBarController({
    getBaseUrl: () => 'http://127.0.0.1:41234',
    getTrustedOrigins: () => trustedOrigins,
    getWorkArea: () => ({ x: 0, y: 0, width: 1280, height: 720 }),
    onBarFocus: () => {},
    createWindow: (opts) => {
      barClosedCb = opts.onClosed;
      let destroyed = false;
      return {
        webContentsId: 77,
        mainFrame: { url: 'http://127.0.0.1:41234/#/surface/demo.alpha/bar' },
        loadURL: (url) => {
          loadedUrls.push(url);
          return new Promise((resolve) => {
            resolveLoad = resolve;
          });
        },
        setBounds: () => {},
        show: () => {
          showCalls += 1;
        },
        showInactive: () => {
          showCalls += 1;
        },
        hide: () => {},
        isVisible: () => !destroyed,
        isDestroyed: () => destroyed,
        destroy: () => {
          destroyed = true;
        },
      };
    },
  });

  // Destroy during pending loadURL must not crash, show, or poison currentRoute
  const openPromise = barCtrl.open({ route: '#/surface/demo.alpha/bar' }, leaseA);
  barCtrl.destroy();
  resolveLoad();
  const raceResult = await openPromise;
  assert.equal(raceResult.ok, false);
  assert.equal(showCalls, 0);
  assert.equal(barCtrl.activeRouteUrl, null);

  // Re-open cleanly and verify generation + dimension checks
  const open2 = barCtrl.open({ route: '#/surface/demo.alpha/bar' }, leaseA);
  resolveLoad();
  assert.equal((await open2).ok, true);
  assert.equal(loadedUrls.length, 2);
  assert.throws(() => barCtrl.resize(500, 80, leaseB), /different plugin/);
  assert.throws(() => barCtrl.resize(500, 80, leaseAGen2), /different plugin generation/);
  assert.throws(() => barCtrl.park(leaseAGen2), /different plugin generation/);
  assert.throws(() => barCtrl.resize(null, 80, leaseA), /Invalid floating bar dimensions/);

  // Subframe did-navigate-in-page (isMainFrame === false) MUST be ignored (no reload or destroy)
  const loadsBeforeSubframe = loadedUrls.length;
  assert.equal(
    barCtrl.handleDidNavigateInPage('http://127.0.0.1:41234/#/chat', false, trustedOrigins),
    false,
  );
  assert.equal(loadedUrls.length, loadsBeforeSubframe);
  assert.equal(barCtrl.queryState().open, true);

  // Cross-plugin open() clears stale Plugin A currentRoute before loadURL so mid-flight did-navigate-in-page never loops
  const takeoverPromise = barCtrl.open({ route: '#/surface/demo.beta/bar' }, leaseB);
  assert.equal(barCtrl.activePluginId, 'demo.beta');
  assert.equal(barCtrl.activeRouteUrl, null);
  const loadsAfterTakeoverStart = loadedUrls.length;
  assert.equal(loadedUrls[loadedUrls.length - 1], 'http://127.0.0.1:41234/#/surface/demo.beta/bar');

  // Plugin A's stale document firing did-navigate-in-page mid-takeover must destroy cleanly, NEVER reload Plugin A's URL
  barCtrl.handleDidNavigateInPage('http://127.0.0.1:41234/#/surface/demo.alpha/bar', true, trustedOrigins);
  assert.equal(loadedUrls.length, loadsAfterTakeoverStart, 'must not reload stale Plugin A URL in a loop');
  assert.equal(barCtrl.queryState().open, false);
  resolveLoad();
  assert.equal((await takeoverPromise).ok, false);

  // Re-open and verify onClosed clears owner + parked state
  const open3 = barCtrl.open({ route: '#/surface/demo.alpha/bar' }, leaseA);
  resolveLoad();
  assert.equal((await open3).ok, true);
  barCtrl.park(leaseA);
  assert.equal(barCtrl.queryState().parked, true);
  barClosedCb();
  assert.equal(barCtrl.activePluginId, null);
  assert.equal(barCtrl.queryState().parked, false);
});

test('overlayWindow injects zero-margin CSS, rejects raw HTML, and ref-counts concurrent Win32 capture hides', async () => {
  let createdOverlaySpec = null;
  const opacities = [];
  const commands = [];
  const overlayCtrl = new overlayMod.OverlayWindowController({
    platform: 'win32',
    getScreenBounds: () => ({ x: 0, y: 0, width: 1920, height: 1080 }),
    createWindow: (spec) => {
      createdOverlaySpec = spec;
      let destroyed = false;
      return {
        sendCommand: (cmd) => commands.push(cmd),
        setIgnoreMouseEvents: () => {},
        setContentProtection: () => {},
        setOpacity: (v) => opacities.push(v),
        showInactive: () => {},
        hide: () => {},
        isDestroyed: () => destroyed,
        destroy: () => {
          destroyed = true;
        },
      };
    },
  });

  assert.throws(() => overlayCtrl.mark({ kind: 'label', x: 1, y: 2, text: 'hi', html: '<script>' }, leaseA));
  assert.throws(() => overlayCtrl.mark({ kind: 'raw_html', x: 1, y: 2 }, leaseA));

  overlayCtrl.mark({ kind: 'box', id: 'b1', x: 10, y: 20, width: 100, height: 50, label: 'Target' }, leaseA);
  assert.equal(createdOverlaySpec.partitionCache, false);
  assert.equal(createdOverlaySpec.csp, "default-src 'none'");
  assert.match(createdOverlaySpec.css, /margin:0/);
  assert.match(createdOverlaySpec.css, /canvas\{display:block;\}/);
  assert.equal(commands.length, 1);

  let endCap1;
  let endCap2;
  const cap1 = overlayCtrl.withCaptureHidden(() => new Promise((r) => { endCap1 = r; }));
  const cap2 = overlayCtrl.withCaptureHidden(() => new Promise((r) => { endCap2 = r; }));
  assert.deepEqual(opacities, [0]);
  endCap1();
  await cap1;
  assert.deepEqual(opacities, [0], 'opacity must remain 0 while second concurrent capture is active');
  endCap2();
  await cap2;
  assert.deepEqual(opacities, [0, 1]);
  overlayCtrl.destroy();
});

test('trayAndHotkeys rejects reserved approval shortcut, cross-plugin hijacks, and post-teardown async leaks', async () => {
  const conflict = await trayMod.checkMacSymbolicHotkeyConflict('CommandOrControl+Space', {
    platform: 'darwin',
    readJson: async () => JSON.stringify({ AppleSymbolicHotKeys: { '64': { enabled: true } } }),
  });
  assert.equal(conflict.conflict, true);
  assert.equal(conflict.keyId, '64');

  // Reordered macOS modifiers still match macOS symbolic hotkey table (key 65: Alt+Command+Space)
  const finderConflict = await trayMod.checkMacSymbolicHotkeyConflict('Option+Cmd+Space', {
    platform: 'darwin',
    readJson: async () => JSON.stringify({ AppleSymbolicHotKeys: { '65': { enabled: true } } }),
  });
  assert.equal(finderConflict.conflict, true);
  assert.equal(finderConflict.keyId, '65');

  const epochEvents = [];
  const registered = new Map();
  let trayCallbacks = null;
  let unregisteredAll = 0;
  let releasePlistRead = null;
  const trayCtrl = new trayMod.TrayAndHotkeysController({
    platform: 'darwin',
    readMacSymbolicHotkeysJson: () =>
      releasePlistRead
        ? new Promise((r) => {
            const fn = releasePlistRead;
            releasePlistRead = null;
            fn(r);
          })
        : Promise.resolve('{}'),
    globalShortcut: {
      register: (acc, cb) => {
        registered.set(acc, cb);
        return true;
      },
      unregister: (acc) => registered.delete(acc),
      unregisterAll: () => {
        unregisteredAll += 1;
        registered.clear();
      },
    },
    createTray: (cbs) => {
      trayCallbacks = cbs;
      let destroyed = false;
      return {
        setToolTip: () => {},
        setContextMenu: () => {},
        isDestroyed: () => destroyed,
        destroy: () => {
          destroyed = true;
        },
      };
    },
    setLoginItemSettings: () => {},
    onEpochBump: (reason) => epochEvents.push(reason),
  });

  // Reserved consent shortcut blocked on darwin regardless of modifier order or alias
  for (const acc of [
    'CommandOrControl+Shift+Enter',
    'CmdOrCtrl+Shift+Return',
    'Shift+CommandOrControl+Enter',
    'Shift+Cmd+Return',
  ]) {
    await assert.rejects(
      () => trayCtrl.bindHotkeys(leaseA, [{ id: 'steal', accelerator: acc }]),
      /reserved host consent/,
      `darwin must reject reserved shortcut ${acc}`,
    );
  }

  // Reordered modifier collision (Shift+Alt+K vs Alt+Shift+K) and Cmd+K vs CommandOrControl+K on darwin
  await trayCtrl.bindHotkeys(leaseA, [
    { id: 'stop', accelerator: 'Escape' },
    { id: 'altk', accelerator: 'Alt+Shift+K' },
    { id: 'cmdk', accelerator: 'CommandOrControl+K' },
  ]);
  for (const collision of ['Esc', 'Shift+Alt+K', 'Shift+Option+K', 'Command+K', 'Cmd+K']) {
    await assert.rejects(
      () => trayCtrl.bindHotkeys(leaseB, [{ id: 'hijack', accelerator: collision }]),
      /already bound/,
      `darwin must reject colliding accelerator ${collision}`,
    );
  }
  assert.equal(registered.has('Escape'), true);

  registered.get('Escape')();
  trayCtrl.setTrayStatus(leaseA, { status: 'running' });
  assert.equal(trayCtrl.hasActiveTray(), true);
  trayCallbacks.onStop();
  assert.deepEqual(epochEvents, ['escape_hotkey', 'tray_stop']);

  let finishSlowPlist;
  releasePlistRead = (resolve) => {
    finishSlowPlist = () => resolve('{}');
  };
  const pendingBind = trayCtrl.bindHotkeys(leaseA, [{ id: 'late', accelerator: 'Alt+Shift+L' }]);
  trayCtrl.destroy();
  finishSlowPlist();
  const lateRes = await pendingBind;
  assert.equal(lateRes.ok, false);
  assert.equal(registered.has('Alt+Shift+L'), false, 'shortcut must not leak after teardown');
  assert.equal(unregisteredAll, 1);
  assert.equal(trayCtrl.hasActiveTray(), false);

  // Linux and Windows resolve CommandOrControl -> control for both reserved shortcut and collisions
  for (const nonMac of ['linux', 'win32']) {
    const nonMacRegistered = new Map();
    const nonMacCtrl = new trayMod.TrayAndHotkeysController({
      platform: nonMac,
      globalShortcut: {
        register: (acc, cb) => {
          nonMacRegistered.set(acc, cb);
          return true;
        },
        unregister: (acc) => nonMacRegistered.delete(acc),
        unregisterAll: () => nonMacRegistered.clear(),
      },
      createTray: () => ({
        setToolTip: () => {},
        setContextMenu: () => {},
        isDestroyed: () => false,
        destroy: () => {},
      }),
      setLoginItemSettings: () => {},
      onEpochBump: () => {},
    });

    for (const acc of [
      'Control+Shift+Enter',
      'Ctrl+Shift+Return',
      'Shift+Control+Enter',
      'Shift+CommandOrControl+Enter',
      'CommandOrControl+Shift+Return',
    ]) {
      await assert.rejects(
        () => nonMacCtrl.bindHotkeys(leaseA, [{ id: 'steal', accelerator: acc }]),
        /reserved host consent/,
        `${nonMac} must reject reserved shortcut ${acc}`,
      );
    }

    await nonMacCtrl.bindHotkeys(leaseA, [
      { id: 'k1', accelerator: 'CommandOrControl+K' },
      { id: 'k2', accelerator: 'Alt+Shift+K' },
    ]);
    for (const collision of ['Control+K', 'Ctrl+K', 'Shift+Alt+K']) {
      await assert.rejects(
        () => nonMacCtrl.bindHotkeys(leaseB, [{ id: 'hijack', accelerator: collision }]),
        /already bound/,
        `${nonMac} must reject colliding accelerator ${collision}`,
      );
    }
    nonMacCtrl.destroy();
  }
});

test('surfaceBridge handles multi-connection close safely, catches serialization errors, and rolls back IPC on startup error', async (t) => {
  let multiTeardown = 0;
  const multiBridge = await surfaceBridge.startSurfaceBridge({
    handlers: {
      'surface.bigint_boom': async () => ({ bad: 1n }),
    },
    onTeardown: () => {
      multiTeardown += 1;
    },
  });
  t.after(() => multiBridge.close());
  const bridgeUrl = `ws://127.0.0.1:${multiBridge.port}/api/v1/desktop-surface/ws`;
  const auth = { authorization: `Bearer ${multiBridge.token}` };
  const ws1 = new WebSocket(bridgeUrl, { headers: auth });
  const ws2 = new WebSocket(bridgeUrl, { headers: auth });
  await Promise.all([once(ws1, 'open'), once(ws2, 'open')]);

  const errReplyP = once(ws2, 'message');
  ws2.send(JSON.stringify({ jsonrpc: '2.0', id: 9, method: 'surface.bigint_boom', params: { scope: leaseA } }));
  const errReply = JSON.parse((await errReplyP)[0].toString());
  assert.equal(errReply.error?.code, -32603);

  const ws1Closed = once(ws1, 'close');
  ws1.close();
  await ws1Closed;
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(multiTeardown, 0);

  const ws2Closed = once(ws2, 'close');
  ws2.close();
  await ws2Closed;
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(multiTeardown, 1);

  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');
  const ipcHandlers = new Map();
  const ipcListeners = new Map();
  const fakeElectron = {
    BrowserWindow: class {},
    desktopCapturer: { getSources: async () => [] },
    globalShortcut: { register: () => true, unregister: () => {}, unregisterAll: () => {} },
    ipcMain: {
      handle: (ch, fn) => {
        if (ipcHandlers.has(ch)) throw new Error(`Duplicate handler ${ch}`);
        ipcHandlers.set(ch, fn);
      },
      removeHandler: (ch) => ipcHandlers.delete(ch),
      on: (ch, fn) => ipcListeners.set(ch, fn),
      removeListener: (ch, fn) => {
        if (ipcListeners.get(ch) === fn) ipcListeners.delete(ch);
      },
    },
    Menu: { buildFromTemplate: () => ({}) },
    nativeImage: { createFromDataURL: () => ({}) },
    screen: {
      getPrimaryDisplay: () => ({
        id: 1,
        bounds: { x: 0, y: 0, width: 100, height: 100 },
        workArea: { x: 0, y: 0, width: 100, height: 100 },
      }),
      getAllDisplays: () => [],
    },
    session: { fromPartition: () => ({ webRequest: { onHeadersReceived: () => {} } }) },
    shell: { openExternal: async () => {} },
    systemPreferences: {},
    Tray: class {},
  };

  await assert.rejects(
    () =>
      surfaceWindows.startDesktopSurfaceRuntime({
        electronMod: fakeElectron,
        startBridgeFn: async () => {
          throw new Error('simulated bridge bind failure');
        },
        getBaseUrl: () => 'http://127.0.0.1:41234',
        getTrustedOrigins: () => trustedOrigins,
        focusMainWindow: () => {},
        openSettingsInMain: () => {},
        quitApp: () => {},
      }),
    /simulated bridge bind failure/,
  );
  assert.equal(ipcHandlers.size, 0, 'failed startup must leak zero floating bar IPC handlers');
  assert.equal(ipcListeners.size, 0, 'failed startup must leak zero approval IPC listeners');
});

test('overlayWindow covers secondary displays and translates coordinates relative to combined bounds origin', () => {
  const createdSpecs = [];
  const sentCommands = [];
  let loadedCb = null;
  const fakeElectron = {
    BrowserWindow: class FakeOverlayBrowserWindow {
      constructor(opts) {
        createdSpecs.push(opts);
        this.webContents = {
          on: () => {},
          setWindowOpenHandler: () => {},
          once: (ev, cb) => {
            if (ev === 'did-finish-load') loadedCb = cb;
          },
          insertCSS: async () => {},
          send: (_ch, cmd) => {
            sentCommands.push(cmd);
          },
        };
      }
      setIgnoreMouseEvents() {}
      setContentProtection() {}
      setOpacity() {}
      setBounds() {}
      showInactive() {}
      hide() {}
      isDestroyed() {
        return false;
      }
      destroy() {}
      loadURL() {
        return Promise.resolve();
      }
    },
    screen: {
      getPrimaryDisplay: () => ({ id: 1, bounds: { x: 0, y: 0, width: 1920, height: 1080 } }),
      getAllDisplays: () => [
        { id: 1, bounds: { x: 0, y: 0, width: 1920, height: 1080 } },
        { id: 2, bounds: { x: -1920, y: -120, width: 1920, height: 1200 } },
      ],
    },
    session: {
      fromPartition: () => ({
        webRequest: { onHeadersReceived: () => {} },
      }),
    },
  };

  const ctrl = overlayMod.createElectronOverlayController(fakeElectron);
  ctrl.mark(
    {
      kind: 'badges',
      id: 'nums',
      items: [
        { x: -400, y: 200, text: '1' },
        { x: 100, y: 300, text: '2' },
      ],
    },
    leaseA,
  );
  ctrl.mark({ kind: 'line', id: 'drag', x1: -100, y1: 50, x2: 50, y2: 150 }, leaseA);

  assert.equal(createdSpecs.length, 1);
  assert.deepEqual(
    {
      x: createdSpecs[0].x,
      y: createdSpecs[0].y,
      width: createdSpecs[0].width,
      height: createdSpecs[0].height,
    },
    { x: -1920, y: -120, width: 3840, height: 1200 },
  );

  // Flush queued commands via did-finish-load.
  assert.equal(typeof loadedCb, 'function');
  loadedCb();
  return new Promise((resolve) => setTimeout(resolve, 10)).then(() => {
    assert.equal(sentCommands.length, 2);
    assert.deepEqual(sentCommands[0].items, [
      { x: 1520, y: 320, text: '1', color: undefined },
      { x: 2020, y: 420, text: '2', color: undefined },
    ]);
    assert.equal(sentCommands[1].x1, 1820);
    assert.equal(sentCommands[1].y1, 170);
    assert.equal(sentCommands[1].x2, 1970);
    assert.equal(sentCommands[1].y2, 270);
    ctrl.destroy();
  });
});
