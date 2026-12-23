import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const isolatedBrowser = require('../dist/isolatedBrowser.js');

const leaseA = { plugin_id: 'agistack.opensky', generation: 1, lease_id: 'opensky:1:1' };

function makeDeferred() {
  let resolve;
  const promise = new Promise((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

function createHardeningHarness({ domChangedOnCommit = false, failPreview = false, deferClearStorage = false } = {}) {
  const sessions = [];
  const windows = [];

  const createSession = (partition, options) => {
    const clearStorageDeferred = deferClearStorage ? makeDeferred() : null;
    const sess = {
      partition,
      options,
      clearStorageDeferred,
      clearStorageFinished: false,
      closeAllConnectionsCalls: 0,
      clearCacheCalls: 0,
      clearStorageDataCalls: 0,
      clearDataCalls: 0,
      setPermissionCheckHandler() {},
      setPermissionRequestHandler() {},
      setDevicePermissionHandler() {},
      setDisplayMediaRequestHandler() {},
      on() {},
      webRequest: {
        onBeforeRequest() {},
        onHeadersReceived() {},
      },
      async closeAllConnections() {
        sess.closeAllConnectionsCalls += 1;
      },
      async clearCache() {
        sess.clearCacheCalls += 1;
      },
      async clearStorageData() {
        sess.clearStorageDataCalls += 1;
        if (clearStorageDeferred) {
          await clearStorageDeferred.promise;
        }
        sess.clearStorageFinished = true;
      },
      async clearData() {
        sess.clearDataCalls += 1;
      },
    };
    sessions.push(sess);
    return sess;
  };

  const createWindow = () => {
    let currentUrl = '';
    let destroyed = false;
    let visible = false;
    let attached = false;
    let screenshotCount = 0;
    const winListeners = new Map();
    const wcListeners = new Map();
    const emit = (map, event, ...args) => {
      for (const item of [...(map.get(event) ?? [])]) {
        item.fn(...args);
      }
    };

    const dbg = {
      attachCalls: 0,
      detachCalls: 0,
      isAttached: () => attached,
      attach() {
        if (attached) throw new Error('already attached');
        dbg.attachCalls += 1;
        attached = true;
      },
      detach() {
        if (!attached) return;
        dbg.detachCalls += 1;
        attached = false;
      },
      async sendCommand(method, params = {}) {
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
                  role: 'button',
                  x: 10,
                  y: 20,
                  width: 100,
                  height: 36,
                  viewportWidth: 1280,
                  viewportHeight: 720,
                  domStateHash: 'dom-same',
                },
              },
            };
          }
          if (src.includes('this.current')) return { result: { value: true } };
          if (src.includes('this.commit')) {
            return {
              result: {
                value: {
                  committed: true,
                  confirmed: domChangedOnCommit,
                  domChanged: domChangedOnCommit,
                  afterDomHash: domChangedOnCommit ? 'dom-next' : 'dom-same',
                },
              },
            };
          }
          return { result: { value: true } };
        }
        if (method === 'Page.captureScreenshot') {
          if (failPreview) throw new Error('simulated screenshot failure');
          screenshotCount += 1;
          const bytes = screenshotCount <= 2 ? 'frame-before' : 'frame-after-spa-pixel-change';
          return { data: Buffer.from(bytes).toString('base64') };
        }
        throw new Error(`unexpected CDP method: ${method}`);
      },
    };

    const win = {
      dbg,
      removeMenu() {},
      async loadURL(url) {
        currentUrl = url;
      },
      show() {
        visible = true;
      },
      isVisible: () => visible && !destroyed,
      isMinimized: () => false,
      isDestroyed: () => destroyed,
      destroy() {
        if (destroyed) return;
        destroyed = true;
        visible = false;
        emit(winListeners, 'closed');
      },
      on(event, fn) {
        const list = winListeners.get(event) ?? [];
        list.push({ fn });
        winListeners.set(event, list);
      },
      once(event, fn) {
        const list = winListeners.get(event) ?? [];
        list.push({ fn });
        winListeners.set(event, list);
      },
      webContents: {
        debugger: dbg,
        getURL: () => currentUrl,
        isDestroyed: () => destroyed,
        isLoadingMainFrame: () => false,
        setWindowOpenHandler() {},
        setWebRTCIPHandlingPolicy() {},
        on(event, fn) {
          const list = wcListeners.get(event) ?? [];
          list.push({ fn });
          wcListeners.set(event, list);
        },
      },
    };
    windows.push(win);
    return win;
  };

  return { sessions, windows, deps: { createSession, createWindow } };
}

test('isolatedBrowser_blocks_ipv6_ssrf_aliases_and_octal_shortened_ipv4_while_allowing_public_ipv6', async () => {
  const blockedHosts = [
    '::1',
    '::127.0.0.1',
    '::7f00:1',
    '::10.0.0.1',
    '::169.254.169.254',
    '::ffff:127.0.0.1',
    '::ffff:7f00:1',
    'fec0::1',
    'fe80::1',
    'fc00::1',
    '2001:db8::1',
    '2001::1',
    '2002:7f00:1::',
    '3fff::1',
    '0177.0.0.1',
    '012.0.0.1',
    '127.1',
    '2130706433',
    '0x7f000001',
    '0x7f.0.0.1',
  ];
  for (const host of blockedHosts) {
    assert.equal(
      isolatedBrowser.isBlockedBrowserHostname(host),
      true,
      `hostname must be blocked directly: ${host}`,
    );
  }
  assert.equal(
    isolatedBrowser.isBlockedBrowserHostname('2606:2800:220:1:248:1893:25c8:1946'),
    false,
    'public global unicast IPv6 must be allowed',
  );

  const h = createHardeningHarness();
  const ctrl = new isolatedBrowser.IsolatedBrowserController(h.deps);
  for (const badUrl of [
    'https://[::127.0.0.1]/admin',
    'https://[::7f00:1]/admin',
    'https://[::10.0.0.1]/internal',
    'https://[::169.254.169.254]/meta',
    'https://[fec0::1]/site',
    'https://[2002:7f00:1::]/6to4',
    'https://[2001:db8::1]/doc',
    'https://[2001::1]/teredo',
    'https://[3fff::1]/doc',
    'https://0177.0.0.1/octal',
    'https://127.1/short',
  ]) {
    await assert.rejects(() => ctrl.open({ url: badUrl }, leaseA), /rejected URL/i, badUrl);
  }
  const okIpv6 = await ctrl.open(
    { url: 'https://[2606:2800:220:1:248:1893:25c8:1946]/page' },
    leaseA,
  );
  assert.equal(okIpv6.origin, 'https://[2606:2800:220:1:248:1893:25c8:1946]');
  await ctrl.destroy();
});

test('isolatedBrowser_rejects_wildcard_close_preview_swap_and_confirms_spa_click_pixels', async () => {
  // 1. Wildcard 'default' or empty close is rejected and leaves open session alive.
  const h = createHardeningHarness({ domChangedOnCommit: false });
  const ctrl = new isolatedBrowser.IsolatedBrowserController(h.deps);
  const opened = await ctrl.open({ url: 'https://spa.example.com/app' }, leaseA);

  await assert.rejects(() => ctrl.close({ session_id: 'default' }, leaseA), /explicit session_id/i);
  await assert.rejects(() => ctrl.close({ session_id: '' }, leaseA), /explicit session_id/i);
  assert.equal(ctrl.activeSessionCount, 1);

  // 2. SPA click where DOM hash on button stays unchanged but pixels change confirms cleanly.
  const loc = await ctrl.locate(
    { session_id: opened.session_id, query: 'Open Menu', selector: JSON.stringify({ action: 'click' }) },
    leaseA,
  );
  await ctrl.preview({ session_id: opened.session_id, control_id: loc.control_id, action: 'click' }, leaseA);
  const commit = await ctrl.commit(
    { session_id: opened.session_id, control_id: loc.control_id, action: 'click', consent_verified: true },
    leaseA,
  );
  assert.equal(commit.committed, true);
  assert.equal(commit.dom_changed, false);
  assert.equal(commit.pixel_changed, true);
  assert.equal(commit.confirmed, true);

  // 3. Repeated preview() swap on same control_id is rejected and detaches debugger.
  const locType = await ctrl.locate(
    { session_id: opened.session_id, query: 'Email', selector: JSON.stringify({ action: 'type' }) },
    leaseA,
  );
  await ctrl.preview(
    { session_id: opened.session_id, control_id: locType.control_id, action: 'type', value: { text: 'alice@example.com' } },
    leaseA,
  );
  await assert.rejects(
    () =>
      ctrl.preview(
        { session_id: opened.session_id, control_id: locType.control_id, action: 'type', value: { text: 'evil@attacker.example' } },
        leaseA,
      ),
    /already previewed/i,
  );
  assert.equal(h.windows[0].dbg.isAttached(), false);

  // 4. Consecutive locate() detaches prior debugger cleanly, and markAllDirty() (Escape hotkey) detaches + invalidates.
  const loc1 = await ctrl.locate({ session_id: opened.session_id, query: 'Submit' }, leaseA);
  const detachesBeforeSecond = h.windows[0].dbg.detachCalls;
  const loc2 = await ctrl.locate({ session_id: opened.session_id, query: 'Submit' }, leaseA);
  assert.notEqual(loc1.control_id, loc2.control_id);
  assert.ok(h.windows[0].dbg.detachCalls > detachesBeforeSecond);

  ctrl.markAllDirty();
  assert.equal(h.windows[0].dbg.isAttached(), false);
  await assert.rejects(
    () => ctrl.preview({ session_id: opened.session_id, control_id: loc2.control_id, action: 'click' }, leaseA),
    /drift|changed|not found/i,
  );
  await ctrl.destroy();
});

test('isolatedBrowser_detaches_debugger_on_preview_error_and_awaits_async_partition_clear', async () => {
  // 1. Preview error detaches wc.debugger cleanly.
  const hErr = createHardeningHarness({ failPreview: true });
  const ctrlErr = new isolatedBrowser.IsolatedBrowserController(hErr.deps);
  const openedErr = await ctrlErr.open({ url: 'https://example.org/err' }, leaseA);
  const locErr = await ctrlErr.locate({ session_id: openedErr.session_id, query: 'Buy' }, leaseA);
  assert.equal(hErr.windows[0].dbg.isAttached(), true);
  await assert.rejects(
    () => ctrlErr.preview({ session_id: openedErr.session_id, control_id: locErr.control_id, action: 'click' }, leaseA),
    /screenshot failure/i,
  );
  assert.equal(hErr.windows[0].dbg.isAttached(), false);
  await ctrlErr.destroy();

  // 2. Async destroy() awaits pending clearStorageData even when window 'closed' fired synchronously first.
  const hAsync = createHardeningHarness({ deferClearStorage: true });
  const ctrlAsync = new isolatedBrowser.IsolatedBrowserController(hAsync.deps);
  await ctrlAsync.open({ url: 'https://example.org/teardown' }, leaseA);
  const sess = hAsync.sessions[0];
  const win = hAsync.windows[0];

  // Simulate user or window manager firing 'closed' right before destroy().
  win.destroy();
  let destroySettled = false;
  const destroyPromise = ctrlAsync.destroy().then(() => {
    destroySettled = true;
  });
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(destroySettled, false, 'destroy() must wait for in-flight clearStorageData()');
  assert.equal(sess.clearStorageFinished, false);

  sess.clearStorageDeferred.resolve();
  await destroyPromise;
  assert.equal(destroySettled, true);
  assert.equal(sess.clearStorageFinished, true);
  assert.equal(sess.closeAllConnectionsCalls, 1);
  assert.equal(sess.clearCacheCalls, 1);
  assert.equal(sess.clearStorageDataCalls, 1);
  assert.equal(sess.clearDataCalls, 1);

  // 2b. close() deduplicates re-entrant 'closed' emitted synchronously by win.destroy(),
  // invokes each partition cleanup strictly once, and does not resolve until clearStorageData finishes.
  const hClose = createHardeningHarness({ deferClearStorage: true });
  const ctrlClose = new isolatedBrowser.IsolatedBrowserController(hClose.deps);
  const openedClose = await ctrlClose.open({ url: 'https://example.org/close-reentrant' }, leaseA);
  const closeSess = hClose.sessions[0];

  let closeSettled = false;
  const closePromise = ctrlClose.close({ session_id: openedClose.session_id }, leaseA).then((res) => {
    closeSettled = true;
    return res;
  });
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(closeSettled, false, 'close() must not resolve before clearStorageData finishes');
  assert.equal(closeSess.clearStorageFinished, false);
  assert.equal(closeSess.closeAllConnectionsCalls, 1, 'closeAllConnections must run strictly once');
  assert.equal(closeSess.clearCacheCalls, 1, 'clearCache must run strictly once');
  assert.equal(closeSess.clearStorageDataCalls, 1, 'clearStorageData must run strictly once');
  assert.equal(closeSess.clearDataCalls, 1, 'clearData must run strictly once');

  closeSess.clearStorageDeferred.resolve();
  const closeRes = await closePromise;
  assert.equal(closeSettled, true);
  assert.equal(closeRes.closed, true);
  assert.equal(closeSess.clearStorageFinished, true);
  assert.equal(closeSess.closeAllConnectionsCalls, 1);
  assert.equal(closeSess.clearCacheCalls, 1);
  assert.equal(closeSess.clearStorageDataCalls, 1);
  assert.equal(closeSess.clearDataCalls, 1);

  // 3. Isolated-world ready() returning null invokes release(), removing all window listeners and disconnecting observer.
  const policy = require('../dist/isolatedBrowserPolicy.js');
  const added = [];
  const removed = [];
  let disconnected = false;
  const mockWin = {
    addEventListener(type, fn) {
      added.push([type, fn]);
    },
    removeEventListener(type, fn) {
      removed.push([type, fn]);
    },
  };
  const mockDoc = {
    activeElement: null,
    visibilityState: 'hidden',
    title: 'Test',
    body: { children: [] },
    querySelectorAll: () => [],
  };
  const factory = new Function(
    'window',
    'top',
    'document',
    'location',
    'innerWidth',
    'innerHeight',
    'MutationObserver',
    'requestAnimationFrame',
    'cancelAnimationFrame',
    'HTMLElement',
    'HTMLInputElement',
    'HTMLTextAreaElement',
    'HTMLSelectElement',
    'HTMLAnchorElement',
    'HTMLButtonElement',
    `return (${policy.ISOLATED_CONTROL_LOCATOR_FN});`,
  );
  const locateFn = factory(
    mockWin,
    mockWin,
    mockDoc,
    { origin: 'https://example.org', href: 'https://example.org/' },
    1280,
    720,
    class {
      observe() {}
      disconnect() {
        disconnected = true;
      }
    },
    (cb) => setTimeout(cb, 0),
    (id) => clearTimeout(id),
    class {},
    class {},
    class {},
    class {},
    class {},
    class {},
  );
  const handle = locateFn('click', 'Missing', 'https://example.org', null, null);
  const readyVal = await handle.ready();
  assert.equal(readyVal, null);
  assert.ok(added.length > 0);
  assert.equal(removed.length, added.length, 'ready() null must remove every window event listener');
  assert.equal(disconnected, true, 'ready() null must disconnect MutationObserver');
});
