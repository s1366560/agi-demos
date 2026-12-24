import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const guards = require('../dist/securityGuards.js');
const surfaceBridge = require('../dist/surfaceBridge.js');

const leaseA = { plugin_id: 'agistack.opensky', generation: 1, lease_id: 'opensky:1:1' };
const leaseB = { plugin_id: 'ext.other', generation: 1, lease_id: 'other:1:1' };

function createFakeBrowserHarness({ hostPort = 41234, bridgePort = 45678 } = {}) {
  const sessions = [];
  const windows = [];

  const createSession = (partition, options) => {
    let onBeforeRequest = null;
    let onHeadersReceived = null;
    let permissionCheckHandler = null;
    let permissionRequestHandler = null;
    let devicePermissionHandler = null;
    let displayMediaRequestHandler = null;
    const listeners = new Map();
    const calls = {
      closeAllConnections: 0,
      clearCache: 0,
      clearStorageData: 0,
      clearData: 0,
    };

    const sess = {
      partition,
      options,
      calls,
      get onBeforeRequest() {
        return onBeforeRequest;
      },
      get onHeadersReceived() {
        return onHeadersReceived;
      },
      get permissionCheckHandler() {
        return permissionCheckHandler;
      },
      get permissionRequestHandler() {
        return permissionRequestHandler;
      },
      get devicePermissionHandler() {
        return devicePermissionHandler;
      },
      get displayMediaRequestHandler() {
        return displayMediaRequestHandler;
      },
      setPermissionCheckHandler(fn) {
        permissionCheckHandler = fn;
      },
      setPermissionRequestHandler(fn) {
        permissionRequestHandler = fn;
      },
      setDevicePermissionHandler(fn) {
        devicePermissionHandler = fn;
      },
      setDisplayMediaRequestHandler(fn) {
        displayMediaRequestHandler = fn;
      },
      on(event, listener) {
        const list = listeners.get(event) ?? [];
        list.push(listener);
        listeners.set(event, list);
      },
      emit(event, ...args) {
        for (const fn of listeners.get(event) ?? []) {
          fn(...args);
        }
      },
      webRequest: {
        onBeforeRequest(fn) {
          onBeforeRequest = fn;
        },
        onHeadersReceived(fn) {
          onHeadersReceived = fn;
        },
      },
      async closeAllConnections() {
        calls.closeAllConnections += 1;
      },
      async clearCache() {
        calls.clearCache += 1;
      },
      async clearStorageData() {
        calls.clearStorageData += 1;
      },
      async clearData() {
        calls.clearData += 1;
      },
    };
    sessions.push(sess);
    return sess;
  };

  let nextWebContentsId = 500;
  const createWindow = (spec) => {
    const webContentsId = nextWebContentsId++;
    let currentUrl = '';
    let destroyed = false;
    let visible = false;
    let windowOpenHandler = null;
    let webrtcPolicy = null;
    let menuRemoved = false;
    let attached = false;
    const cdpCommands = [];
    const winListeners = new Map();
    const wcListeners = new Map();
    const mainFrame = { url: '', origin: 'null' };
    mainFrame.top = mainFrame;

    const addListener = (map, event, fn, once = false) => {
      const list = map.get(event) ?? [];
      list.push({ fn, once });
      map.set(event, list);
    };
    const removeListener = (map, event, fn) => {
      const list = map.get(event) ?? [];
      map.set(
        event,
        list.filter((item) => item.fn !== fn),
      );
    };
    const emit = (map, event, ...args) => {
      const list = [...(map.get(event) ?? [])];
      const remaining = [];
      for (const item of list) {
        item.fn(...args);
        if (!item.once) remaining.push(item);
      }
      map.set(event, remaining);
    };

    let hasCommitted = false;
    const debuggerClient = {
      attachCalls: 0,
      detachCalls: 0,
      isAttached() {
        return attached;
      },
      attach(version) {
        if (attached) throw new Error('already attached');
        debuggerClient.attachCalls += 1;
        debuggerClient.protocolVersion = version;
        attached = true;
      },
      detach() {
        if (!attached) return;
        debuggerClient.detachCalls += 1;
        attached = false;
      },
      async sendCommand(method, params = {}) {
        cdpCommands.push({ method, params });
        if (method === 'Page.getFrameTree') {
          return { frameTree: { frame: { id: 'frame-main-1', url: currentUrl } } };
        }
        if (method === 'Page.createIsolatedWorld') {
          return { executionContextId: 42 };
        }
        if (method === 'Runtime.callFunctionOn') {
          if (!params.objectId) {
            return { result: { objectId: 'obj-ctrl-1' } };
          }
          const fnSrc = String(params.functionDeclaration ?? '');
          if (fnSrc.includes('this.ready')) {
            return {
              result: {
                value: {
                  role: 'button',
                  x: 100,
                  y: 120,
                  width: 140,
                  height: 44,
                  viewportWidth: 1280,
                  viewportHeight: 720,
                  domStateHash: 'dom-before-1',
                },
              },
            };
          }
          if (fnSrc.includes('this.current')) {
            return { result: { value: true } };
          }
          if (fnSrc.includes('this.commit')) {
            hasCommitted = true;
            return {
              result: {
                value: {
                  committed: true,
                  confirmed: true,
                  domChanged: true,
                  afterDomHash: 'dom-after-2',
                },
              },
            };
          }
          return { result: { value: true } };
        }
        if (method === 'Page.captureScreenshot') {
          const payload = hasCommitted ? 'post-commit-bytes' : 'same-preview-bytes';
          return { data: Buffer.from(payload).toString('base64') };
        }
        throw new Error(`unexpected CDP method reached mock debugger: ${method}`);
      },
    };

    const win = {
      spec,
      webContentsId,
      cdpCommands,
      debuggerClient,
      get windowOpenHandler() {
        return windowOpenHandler;
      },
      get webrtcPolicy() {
        return webrtcPolicy;
      },
      get menuRemoved() {
        return menuRemoved;
      },
      removeMenu() {
        menuRemoved = true;
      },
      async loadURL(url) {
        currentUrl = url;
        mainFrame.url = url;
        mainFrame.origin = new URL(url).origin;
      },
      show() {
        visible = true;
      },
      isVisible() {
        return visible && !destroyed;
      },
      isMinimized() {
        return false;
      },
      isDestroyed() {
        return destroyed;
      },
      destroy() {
        if (destroyed) return;
        destroyed = true;
        visible = false;
        emit(winListeners, 'closed');
      },
      on(event, fn) {
        addListener(winListeners, event, fn, false);
      },
      once(event, fn) {
        addListener(winListeners, event, fn, true);
      },
      emit(event, ...args) {
        emit(winListeners, event, ...args);
      },
      webContents: {
        id: webContentsId,
        mainFrame,
        debugger: debuggerClient,
        getURL: () => currentUrl,
        isDestroyed: () => destroyed,
        isLoadingMainFrame: () => false,
        setWindowOpenHandler(fn) {
          windowOpenHandler = fn;
        },
        setWebRTCIPHandlingPolicy(policy) {
          webrtcPolicy = policy;
        },
        on(event, fn) {
          addListener(wcListeners, event, fn, false);
        },
        removeListener(event, fn) {
          removeListener(wcListeners, event, fn);
        },
        emit(event, ...args) {
          emit(wcListeners, event, ...args);
        },
      },
    };
    windows.push(win);
    return win;
  };

  return {
    sessions,
    windows,
    blockedPorts: new Set([hostPort, bridgePort]),
    deps: {
      createSession,
      createWindow,
      getBlockedPorts: () => new Set([hostPort, bridgePort]),
    },
  };
}

test('isolatedBrowser_blocks_http_cross_origin_subframe_popup_download_and_loopback_host_port', async () => {
  const isolatedBrowser = require('../dist/isolatedBrowser.js');
  const harness = createFakeBrowserHarness({ hostPort: 41234, bridgePort: 45678 });
  const ctrl = new isolatedBrowser.IsolatedBrowserController(harness.deps);

  // 1. Reject HTTP, non-HTTPS schemes, loopback, private IPs, userinfo, and hostPort / bridgePort.
  const blockedUrls = [
    'http://example.com/login',
    'file:///etc/passwd',
    'javascript:alert(1)',
    'data:text/html,<h1>x</h1>',
    'https://127.0.0.1/admin',
    'https://127.0.0.1:41234/api/v1/plugins',
    'https://localhost/secret',
    'https://sub.localhost/secret',
    'https://localhost./secret',
    'https://[::1]/secret',
    'https://0.0.0.0/secret',
    'https://10.0.0.1/internal',
    'https://192.168.1.5/router',
    'https://172.16.0.9/internal',
    'https://169.254.169.254/latest/meta-data',
    'https://example.com:41234/probe-host-port',
    'https://example.com:45678/probe-bridge-port',
    'https://user:pass@example.com/auth',
  ];
  for (const badUrl of blockedUrls) {
    await assert.rejects(
      () => ctrl.open({ url: badUrl }, leaseA),
      /https|origin|blocked|rejected|invalid/i,
      `open() must reject blocked URL: ${badUrl}`,
    );
  }
  assert.equal(harness.windows.length, 0);

  // 2. Open valid public HTTPS URL and verify window + session hardening.
  const opened = await ctrl.open({ url: 'https://shop.example.com/checkout' }, leaseA);
  assert.equal(opened.origin, 'https://shop.example.com');
  assert.ok(opened.session_id.length > 0);
  assert.equal(harness.sessions.length, 1);
  assert.equal(harness.windows.length, 1);

  const sess = harness.sessions[0];
  const win = harness.windows[0];

  assert.match(sess.partition, /^ephemeral-browser-/);
  assert.deepEqual(sess.options, { cache: false });

  const prefs = win.spec.webPreferences;
  assert.equal(prefs.preload, undefined);
  assert.equal(prefs.sandbox, true);
  assert.equal(prefs.contextIsolation, true);
  assert.equal(prefs.nodeIntegration, false);
  assert.equal(prefs.nodeIntegrationInWorker, false);
  assert.equal(prefs.nodeIntegrationInSubFrames, false);
  assert.equal(prefs.webviewTag, false);
  assert.equal(prefs.devTools, false);
  assert.equal(prefs.disableDialogs, true);
  assert.equal(prefs.webSecurity, true);
  assert.equal(prefs.allowRunningInsecureContent, false);
  assert.equal(win.webrtcPolicy, 'disable_non_proxied_udp');

  // 3. Isolated browser window MUST NEVER be trusted for X-AgiStack-IPC-Secret injection.
  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');
  const mainFrame = { url: 'http://127.0.0.1:41234/', origin: 'http://127.0.0.1:41234' };
  mainFrame.top = mainFrame;
  const trustedWindows = [{ destroyed: false, webContentsId: 10, mainFrame }];
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: win.webContentsId,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: win.webContents.mainFrame,
        requestHeaders: { Origin: 'http://127.0.0.1:41234' },
      },
      trustedWindows,
      trustedOrigins,
    ),
    false,
  );

  // 4. Verify webRequest blocks cross-origin, subFrame, HTTP, and loopback/hostPort, allows same-origin main/xhr.
  const checkBeforeRequest = (url, resourceType) => {
    let decision = null;
    sess.onBeforeRequest({ url, resourceType }, (res) => {
      decision = res;
    });
    return decision;
  };
  assert.equal(checkBeforeRequest('https://shop.example.com/api/cart', 'xhr').cancel, false);
  assert.equal(checkBeforeRequest('https://shop.example.com/embed', 'subFrame').cancel, true);
  assert.equal(checkBeforeRequest('https://evil.example.net/steal.js', 'script').cancel, true);
  assert.equal(checkBeforeRequest('http://shop.example.com/downgrade', 'xhr').cancel, true);
  assert.equal(checkBeforeRequest('https://127.0.0.1:41234/api/v1/plugins', 'xhr').cancel, true);
  assert.equal(checkBeforeRequest('https://shop.example.com:45678/ws', 'webSocket').cancel, true);

  // 5. Verify restrictive CSP injected on mainFrame responses.
  let cspResp = null;
  sess.onHeadersReceived(
    { resourceType: 'mainFrame', responseHeaders: { 'X-Test': ['1'] } },
    (res) => {
      cspResp = res;
    },
  );
  const cspHeader =
    cspResp.responseHeaders['Content-Security-Policy'] ??
    cspResp.responseHeaders['content-security-policy'];
  assert.ok(Array.isArray(cspHeader));
  assert.ok(
    cspHeader.some(
      (v) =>
        v.includes("frame-src 'none'") &&
        v.includes("worker-src 'none'") &&
        v.includes("object-src 'none'") &&
        v.includes("base-uri 'self'") &&
        v.includes("form-action 'self'") &&
        v.includes("connect-src 'self'"),
    ),
  );

  // 6. Popups, downloads, and all permissions are unconditionally denied.
  assert.deepEqual(win.windowOpenHandler({ url: 'https://shop.example.com/popup' }), {
    action: 'deny',
  });
  let downloadPrevented = false;
  sess.emit('will-download', {
    preventDefault() {
      downloadPrevented = true;
    },
  });
  assert.equal(downloadPrevented, true);
  assert.equal(sess.permissionCheckHandler(), false);
  let permGranted = true;
  sess.permissionRequestHandler(win.webContents, 'media', (granted) => {
    permGranted = granted;
  });
  assert.equal(permGranted, false);

  // 7. Cross-origin navigation is prevented on will-frame-navigate / will-redirect.
  let navPrevented = false;
  win.webContents.emit('will-frame-navigate', {
    isMainFrame: true,
    url: 'https://evil.example.net/phish',
    preventDefault() {
      navPrevented = true;
    },
  });
  assert.equal(navPrevented, true);

  await ctrl.destroy();
});

test('isolatedBrowser_clears_ephemeral_partition_on_close_and_rejects_non_allowlisted_cdp', async () => {
  const isolatedBrowser = require('../dist/isolatedBrowser.js');
  const harness = createFakeBrowserHarness();
  const ctrl = new isolatedBrowser.IsolatedBrowserController(harness.deps);

  const opened = await ctrl.open({ url: 'https://app.example.org/orders' }, leaseA);
  const sess = harness.sessions[0];
  const win = harness.windows[0];

  // 1. Direct CDP guard rejects non-allowlisted methods and grantUniveralAccess: true.
  for (const forbidden of [
    'Runtime.evaluate',
    'Network.enable',
    'DOM.getDocument',
    'Page.navigate',
    'Input.dispatchMouseEvent',
    'Fetch.enable',
  ]) {
    await assert.rejects(
      () => isolatedBrowser.sendAllowlistedCdpCommand(win.debuggerClient, forbidden, {}),
      /not allowlisted/i,
      `CDP method ${forbidden} must be rejected`,
    );
  }
  await assert.rejects(
    () =>
      isolatedBrowser.sendAllowlistedCdpCommand(win.debuggerClient, 'Page.createIsolatedWorld', {
        frameId: 'frame-main-1',
        grantUniveralAccess: true,
      }),
    /grantUniveralAccess/i,
  );
  assert.equal(win.cdpCommands.length, 0, 'rejected CDP calls must never reach wc.debugger');

  // 2. Locate -> Preview -> Commit only emits allowlisted CDP methods with grantUniveralAccess: false.
  const located = await ctrl.locate(
    {
      session_id: opened.session_id,
      query: 'Confirm Order',
      selector: JSON.stringify({ action: 'click' }),
    },
    leaseA,
  );
  assert.ok(located.control_id.length > 0);
  assert.equal(located.stable_frames, 2);

  // Another plugin cannot touch leaseA's browser session.
  await assert.rejects(
    () => ctrl.preview({ session_id: opened.session_id, control_id: located.control_id }, leaseB),
    /owned by a different plugin|unauthorized|forbidden/i,
  );

  const previewed = await ctrl.preview(
    { session_id: opened.session_id, control_id: located.control_id, action: 'click' },
    leaseA,
  );
  assert.ok(previewed.preview_image_base64.length > 0);
  assert.ok(previewed.pixel_hash.startsWith('sha256:'));

  // Commit fails closed if consent_verified !== true and detaches debugger immediately.
  await assert.rejects(
    () =>
      ctrl.commit(
        {
          session_id: opened.session_id,
          control_id: located.control_id,
          action: 'click',
          consent_verified: false,
        },
        leaseA,
      ),
    /consent/i,
  );
  assert.equal(win.debuggerClient.isAttached(), false);

  const relocated = await ctrl.locate(
    {
      session_id: opened.session_id,
      query: 'Confirm Order',
      selector: JSON.stringify({ action: 'click' }),
    },
    leaseA,
  );
  await ctrl.preview(
    { session_id: opened.session_id, control_id: relocated.control_id, action: 'click' },
    leaseA,
  );

  const committed = await ctrl.commit(
    {
      session_id: opened.session_id,
      control_id: relocated.control_id,
      action: 'click',
      consent_verified: true,
    },
    leaseA,
  );
  assert.equal(committed.committed, true);
  assert.equal(committed.dom_changed, true);

  for (const call of win.cdpCommands) {
    assert.ok(
      isolatedBrowser.ALLOWED_CDP_METHODS.has(call.method),
      `unexpected CDP method emitted: ${call.method}`,
    );
    if (call.method === 'Page.createIsolatedWorld') {
      assert.equal(call.params.grantUniveralAccess, false);
    }
  }

  // 3. Closing session detaches debugger, destroys window, and clears ephemeral partition data/cache.
  await ctrl.close({ session_id: opened.session_id }, leaseA);
  assert.equal(win.isDestroyed(), true);
  assert.equal(win.debuggerClient.isAttached(), false);
  assert.ok(sess.calls.clearData > 0 || sess.calls.clearStorageData > 0);
  assert.ok(sess.calls.clearCache > 0 || sess.calls.clearData > 0);
  assert.ok(sess.calls.closeAllConnections > 0);

  // 4. Bridge revokePlugin / teardown also closes active isolated browser sessions and clears partitions.
  const bridge = await surfaceBridge.startSurfaceBridge({});
  try {
    isolatedBrowser.attachIsolatedBrowserToBridge(bridge, ctrl);
    const openViaBridge = await bridge.dispatchRequest(
      {
        id: 1,
        method: 'browser.open',
        params: { url: 'https://docs.example.org/start' },
        scope: leaseA,
      },
      () => {},
    );
    assert.equal(openViaBridge.error, undefined);
    assert.equal(harness.windows.length, 2);
    const secondWin = harness.windows[1];
    const secondSess = harness.sessions[1];

    await bridge.dispatchRequest(
      { id: 2, method: 'lease.revoke_plugin', params: { plugin_id: leaseA.plugin_id } },
      () => {},
    );
    assert.equal(secondWin.isDestroyed(), true);
    assert.ok(secondSess.calls.clearData > 0 || secondSess.calls.clearStorageData > 0);
  } finally {
    await bridge.close();
  }
});
