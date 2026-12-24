import assert from 'node:assert/strict';
import test from 'node:test';

import * as isolatedBrowser from '../dist/isolatedBrowser.js';
import * as guards from '../dist/securityGuards.js';
import * as captureHandlers from '../dist/surfaceCaptureHandlers.js';
import * as surfaceWindows from '../dist/surfaceWindows.js';
import * as trayMod from '../dist/trayAndHotkeys.js';

const leaseA = {
  plugin_id: 'agistack.opensky',
  generation: 7,
  lease_id: 'lease-final-fix-a',
};

test('capture.displays emits top-level canonical display geometry alongside bounds and work_area', () => {
  const fakeElectron = {
    desktopCapturer: { getSources: async () => [] },
    screen: {
      getPrimaryDisplay: () => ({ id: 10 }),
      getAllDisplays: () => [
        {
          id: 10,
          label: 'Built-in Retina Display',
          bounds: { x: 0, y: 0, width: 1512, height: 982 },
          workArea: { x: 0, y: 38, width: 1512, height: 944 },
          scaleFactor: 2,
          rotation: 0,
        },
        {
          id: 22,
          label: '',
          bounds: { x: 1512, y: 0, width: 1920, height: 1080 },
          workArea: { x: 1512, y: 0, width: 1920, height: 1040 },
          scaleFactor: 1,
          rotation: 90,
        },
      ],
    },
    systemPreferences: {},
  };

  const fakeOverlay = {
    withCaptureHidden: async (fn) => fn(),
  };

  const handlers = captureHandlers.buildElectronCaptureInspectionHandlers(fakeElectron, fakeOverlay);
  const result = handlers['capture.displays']({}, { lease: leaseA });
  assert.equal(result.displays.length, 2);

  assert.deepEqual(result.displays[0], {
    id: '10',
    name: 'Built-in Retina Display',
    x: 0,
    y: 0,
    width: 1512,
    height: 982,
    bounds: { x: 0, y: 0, width: 1512, height: 982 },
    work_area: { x: 0, y: 38, width: 1512, height: 944 },
    scale_factor: 2,
    rotation: 0,
    primary: true,
  });

  assert.equal(result.displays[1].id, '22');
  assert.equal(result.displays[1].name, 'Display 2');
  assert.equal(result.displays[1].x, 1512);
  assert.equal(result.displays[1].y, 0);
  assert.equal(result.displays[1].width, 1920);
  assert.equal(result.displays[1].height, 1080);
  assert.equal(result.displays[1].scale_factor, 1);
  assert.equal(result.displays[1].primary, false);
});

test('TrayAndHotkeysController forwards active tray lease to onAsk callback', () => {
  let trayCallbacks = null;
  const askLeases = [];

  const ctrl = new trayMod.TrayAndHotkeysController({
    platform: 'linux',
    globalShortcut: {
      register: () => true,
      unregister: () => {},
      unregisterAll: () => {},
    },
    createTray: (cb) => {
      trayCallbacks = cb;
      return {
        setToolTip: () => {},
        setContextMenu: () => {},
        isDestroyed: () => false,
        destroy: () => {},
      };
    },
    setLoginItemSettings: () => {},
    onEpochBump: () => {},
    onAsk: (lease) => askLeases.push(lease),
  });

  ctrl.setTrayStatus(leaseA, { status: 'idle', tooltip: 'Opensky' });
  assert.ok(trayCallbacks, 'tray callbacks must be created');
  trayCallbacks.onAsk();
  assert.equal(askLeases.length, 1);
  assert.equal(askLeases[0].plugin_id, leaseA.plugin_id);
  assert.equal(askLeases[0].generation, leaseA.generation);
  ctrl.destroy();
});

test('IsolatedBrowserController rejects concurrent duplicate preview calls fail-closed', async () => {
  let releaseFirstShot = null;
  let shotPaused = null;
  const firstShotStarted = new Promise((resolve) => {
    shotPaused = resolve;
  });

  let attached = false;
  let detachCalls = 0;
  let currentUrl = 'https://example.org/pay';
  let destroyed = false;

  const dbg = {
    attach: () => {
      attached = true;
    },
    detach: () => {
      if (attached) detachCalls += 1;
      attached = false;
    },
    isAttached: () => attached,
    sendCommand: async (method, params = {}) => {
      if (method === 'Page.getFrameTree') {
        return { frameTree: { frame: { id: 'f-1', url: currentUrl } } };
      }
      if (method === 'Page.createIsolatedWorld') {
        return { executionContextId: 7 };
      }
      if (method === 'Runtime.callFunctionOn') {
        if (!params.objectId) return { result: { objectId: 'obj-1' } };
        const src = String(params.functionDeclaration ?? '');
        if (src.includes('this.ready')) {
          return {
            result: {
              value: {
                role: 'textbox',
                x: 10,
                y: 20,
                width: 200,
                height: 32,
                viewportWidth: 1280,
                viewportHeight: 720,
                domStateHash: 'dom-concurrent',
              },
            },
          };
        }
        return { result: { value: true } };
      }
      if (method === 'Page.captureScreenshot') {
        shotPaused();
        await new Promise((resolve) => {
          releaseFirstShot = resolve;
        });
        return { data: Buffer.from('preview-png-bytes').toString('base64') };
      }
      return {};
    },
  };

  const createSession = () => ({
    setPermissionCheckHandler() {},
    setPermissionRequestHandler() {},
    setDevicePermissionHandler() {},
    setDisplayMediaRequestHandler() {},
    on() {},
    webRequest: {
      onBeforeRequest() {},
      onHeadersReceived() {},
    },
    closeAllConnections: async () => {},
    clearCache: async () => {},
    clearStorageData: async () => {},
    clearData: async () => {},
  });

  const createWindow = () => ({
    removeMenu() {},
    loadURL: async (url) => {
      currentUrl = url;
    },
    show() {},
    isVisible: () => !destroyed,
    isMinimized: () => false,
    isDestroyed: () => destroyed,
    destroy: () => {
      destroyed = true;
    },
    on() {},
    once() {},
    webContents: {
      debugger: dbg,
      getURL: () => currentUrl,
      isDestroyed: () => destroyed,
      isLoadingMainFrame: () => false,
      setWindowOpenHandler() {},
      setWebRTCIPHandlingPolicy() {},
      on() {},
    },
  });

  const ctrl = new isolatedBrowser.IsolatedBrowserController({
    createSession,
    createWindow,
  });

  const opened = await ctrl.open({ url: currentUrl }, leaseA);
  const located = await ctrl.locate(
    {
      session_id: opened.session_id,
      query: 'Recipient',
      selector: JSON.stringify({ action: 'type' }),
    },
    leaseA,
  );

  // Start first preview and pause inside Page.captureScreenshot.
  const firstPreview = ctrl.preview(
    {
      session_id: opened.session_id,
      control_id: located.control_id,
      action: 'type',
      value: { text: 'alice@example.com' },
    },
    leaseA,
  );
  await firstShotStarted;

  // Fire a concurrent second preview for the same control_id BEFORE first finishes.
  await assert.rejects(
    () =>
      ctrl.preview(
        {
          session_id: opened.session_id,
          control_id: located.control_id,
          action: 'type',
          value: { text: 'attacker@evil.example' },
        },
        leaseA,
      ),
    /already previewed/i,
  );

  // Release first screenshot; since second invalidated controls, first must also reject fail-closed.
  releaseFirstShot();
  await assert.rejects(() => firstPreview, /invalidated|not attached|not found/i);
  assert.equal(dbg.isAttached(), false);
  assert.ok(detachCalls >= 1);
  await ctrl.destroy();
});

test('startDesktopSurfaceRuntime closes bridge if bindFloatingBarIpc throws after bridge start', async () => {
  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');
  let bridgeClosed = 0;

  const fakeElectron = {
    BrowserWindow: class {},
    desktopCapturer: { getSources: async () => [] },
    globalShortcut: { register: () => true, unregister: () => {}, unregisterAll: () => {} },
    ipcMain: {
      handle: (ch) => {
        if (ch === 'surface:bar-resize') {
          throw new Error('simulated post-start IPC bind failure');
        }
      },
      removeHandler: () => {},
      on: () => {},
      removeListener: () => {},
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
        startBridgeFn: async () => ({
          port: 49999,
          token: 'test-token',
          registerMethod: () => {},
          addLifecycleHook: () => {},
          registerCaptureHooks: () => {},
          emitEvent: () => {},
          close: async () => {
            bridgeClosed += 1;
          },
        }),
        getBaseUrl: () => 'http://127.0.0.1:41234',
        getTrustedOrigins: () => trustedOrigins,
        focusMainWindow: () => {},
        openSettingsInMain: () => {},
        quitApp: () => {},
      }),
    /simulated post-start IPC bind failure/,
  );

  assert.equal(bridgeClosed, 1, 'bridge.close() must be invoked when post-start IPC binding throws');
});
