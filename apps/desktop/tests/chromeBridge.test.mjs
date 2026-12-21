import assert from 'node:assert/strict';
import { EventEmitter, once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';

const require = createRequire(import.meta.url);
const { browserExecutable, createChromeBridge } = require('../dist/chromeBridge.js');

test('the bridge rejects privileged targets before launching Chrome', async t => {
  const bridge = createChromeBridge(() => {});
  t.after(() => bridge.close());
  const cdp = (method, params, extra) => bridge.request('executeCdp', { tabId: 1, method, params, ...extra });
  assert.equal((await bridge.request('hello', {})).protocolVersion, 1);
  for (const url of [
    'chrome://settings', 'file:///etc/passwd', 'data:text/html,hello', 'javascript:alert(1)',
    'http://user:pass@localhost', 'devtools://devtools', 'about:config', 'http:example.com', 42,
  ]) {
    await assert.rejects(bridge.request('createTab', { url }), /URL/);
    await assert.rejects(cdp('Page.navigate', { url }), /URL/);
  }
  for (const method of [
    'Browser.close', 'Target.getTargets', 'Target.setAutoAttach', 'Storage.getCookies',
    'DOM.setFileInputFiles', 'Page.setBypassCSP', 'Page.setDownloadBehavior', 'Network.loadNetworkResource',
  ]) {
    await assert.rejects(cdp(method, {}), /not allowed/);
  }
  await assert.rejects(cdp('Runtime.evaluate', {}, { sessionId: 'other' }), /session/i);
  await assert.rejects(bridge.request('unknown', {}), /unsupported/i);
  await bridge.close();
  await assert.rejects(bridge.request('getTabs', {}), /closed/);
});

test('a failed first launch can be retried with a sandbox and no inherited environment', async t => {
  if (!browserExecutable()) return t.skip('Google Chrome is not installed on this runner');
  const bridge = createChromeBridge(() => {});
  t.after(() => bridge.close());
  const { chromium } = require('playwright-core');
  const launch = t.mock.method(chromium, 'launch', async () => { throw new Error('Chrome unavailable'); });
  for (let i = 0; i < 2; i++) await assert.rejects(bridge.request('getTabs', {}), /Chrome unavailable/);
  assert.equal(launch.mock.callCount(), 2);
  const [options] = launch.mock.calls[0].arguments;
  assert.equal(options.chromiumSandbox, true);
  assert.deepEqual(options.env, {});
  assert.equal(options.headless, true);
});

test('a private Chrome page supports the signed browser tool protocol', { timeout: 45_000 }, async t => {
  const events = [];
  const bridge = createChromeBridge((method, params) => events.push({ method, params }));
  t.after(() => bridge.close());

  if (!browserExecutable()) return t.skip('Google Chrome is not installed on this runner');
  const { tabs } = await bridge.request('getTabs', {});
  assert.equal(tabs.length, 1);
  assert.equal(tabs[0].url, 'about:blank');
  assert.equal(tabs[0].active, true);
  const { tabId } = tabs[0];

  const server = createServer((_req, res) => {
    res.setHeader('content-type', 'text/html');
    res.end('<title>Bridge probe</title><label>Sample<input></label><button onclick="document.title = document.querySelector(\'input\').value">Save</button>');
  }).listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const url = 'http://127.0.0.1:' + server.address().port + '/';
  const cdp = async (method, params = {}) =>
    (await bridge.request('executeCdp', { tabId, method, params })).result;
  const notified = method => events.some(e => e.method === 'onCDPEvent'
    && e.params.tabId === tabId && e.params.method === method);
  await Promise.all([bridge.request('attach', { tabId }), bridge.request('attach', { tabId })]);
  await cdp('Page.enable');
  await cdp('Page.navigate', { url });
  for (let i = 0; i < 100 && !notified('Page.loadEventFired'); i++) await delay(25);
  assert.ok(notified('Page.loadEventFired'));
  const { frameTree } = await cdp('Page.getFrameTree');
  const { executionContextId: contextId } = await cdp('Page.createIsolatedWorld', {
    frameId: frameTree.frame.id, worldName: 'probe', grantUniveralAccess: true,
  });
  const evaluate = async expression => (await cdp('Runtime.evaluate', {
    expression, contextId, returnByValue: true,
  })).result.value;
  assert.equal(await evaluate('document.title'), 'Bridge probe');
  const snapshot = readFileSync(new URL('../../../crates/adapters-browser/assets/snapshot.js', import.meta.url), 'utf8');
  const text = await evaluate(snapshot);
  assert.match(text, /button "Save"/);
  const ref = /textbox[^\n]*\[ref=(e[0-9]+)\]/.exec(text)[1];
  const input = (await cdp('Runtime.evaluate', {
    expression: 'window.__agistackSnapshotRefs.get("' + ref + '").deref()', contextId,
  })).result;
  await cdp('Runtime.callFunctionOn', {
    objectId: input.objectId, functionDeclaration: 'function () { this.focus(); }',
  });
  await cdp('Input.insertText', { text: 'Saved' });
  const point = await evaluate('(() => { const r = document.querySelector("button").getBoundingClientRect(); return {x:r.x+3,y:r.y+3}; })()');
  await bridge.request('moveMouse', { tabId, ...point });
  for (const type of ['mousePressed', 'mouseReleased']) {
    await cdp('Input.dispatchMouseEvent', { type, ...point, button: 'left', clickCount: 1 });
  }
  assert.equal(await evaluate('document.title'), 'Saved');
  assert.ok((await cdp('Page.captureScreenshot')).data.length > 100);
  await bridge.request('detach', { tabId });
  assert.ok(events.some(e => e.method === 'onCDPDetach' && e.params.tabId === tabId));
  await assert.rejects(bridge.request('attach', { tabId: -1 }), /tab/i);

  const created = await bridge.request('createTab', { url });
  // Snapshot-only clients cache an isolated world without enabling Page events first.
  await bridge.request('executeCdp', { ...created, method: 'Page.getFrameTree' });
  await bridge.request('executeCdp', { ...created, method: 'Page.reload' });
  const navigated = () => events.some(e => e.method === 'onCDPEvent'
    && e.params.tabId === created.tabId && e.params.method === 'Page.frameNavigated');
  for (let i = 0; i < 100 && !navigated(); i++) await delay(25);
  assert.ok(navigated(), 'a navigation must invalidate the cached snapshot world');
  const { groupId } = await bridge.request('ensureTabGroup', { key: 'probe', title: 'Test' });
  await bridge.request('assignTab', { ...created, groupId });
  await bridge.request('focusTab', created);
  const inventory = (await bridge.request('getTabs', {})).tabs;
  assert.equal(inventory.length, 2);
  assert.equal(inventory.find(row => row.active).tabId, created.tabId);
  assert.deepEqual(await bridge.request('turnEnded', { leases: [
    { tabId, origin: 'user' }, { ...created, origin: 'agent' },
  ] }), { closed: 1, ungrouped: 0 });
  await assert.rejects(bridge.request('focusTab', created), /tab/i);
  await bridge.request('closeTab', { tabId });
  assert.deepEqual(await bridge.request('getTabs', {}), { tabs: [] });
  await Promise.all([bridge.close(), bridge.close()]);
});

test('back and forward navigate only to entries in the current Chrome tab', { timeout: 45_000 }, async t => {
  if (!browserExecutable()) return t.skip('Google Chrome is not installed on this runner');
  const server = createServer((req, res) => res.end('<title>' + req.url + '</title>')).listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  const events = new EventEmitter();
  const bridge = createChromeBridge((method, params) => {
    if (method === 'onCDPEvent' && params.method === 'Page.loadEventFired') events.emit('loaded');
  });
  t.after(() => bridge.close());
  const { tabId } = await bridge.request('createTab', { url: origin + '/first' });
  const cdp = async (method, params = {}) =>
    (await bridge.request('executeCdp', { tabId, method, params })).result;
  const navigate = async (method, params, path) => {
    await Promise.all([once(events, 'loaded', { signal: AbortSignal.timeout(5000) }), cdp(method, params)]);
    const history = await cdp('Page.getNavigationHistory');
    assert.equal(history.entries[history.currentIndex].url, origin + path);
    return history;
  };

  const second = await navigate('Page.navigate', { url: origin + '/second' }, '/second');
  const back = second.entries[second.currentIndex - 1].id;
  const first = await navigate('Page.navigateToHistoryEntry', { entryId: back }, '/first');
  const forward = first.entries[first.currentIndex + 1].id;
  await assert.rejects(cdp('Page.navigateToHistoryEntry', { entryId: -1 }), /history entry not allowed/i);
  await assert.rejects(cdp('Page.navigateToHistoryEntry', { entryId: String(forward) }), /history entry not allowed/i);
  await navigate('Page.navigateToHistoryEntry', { entryId: forward }, '/second');
});

test('closing a bridge interrupts work and a new connection sees a fresh context', { timeout: 45_000 }, async t => {
  if (!browserExecutable()) return t.skip('Google Chrome is not installed on this runner');
  const server = createServer((req, res) => {
    if (req.url === '/wait') server.emit('requestStarted');
    else res.end('<title>Context isolation</title>');
  }).listen(0, '127.0.0.1');
  t.after(() => { server.closeAllConnections(); server.close(); });
  await once(server, 'listening');
  const url = 'http://127.0.0.1:' + server.address().port;
  for (const first of [true, false]) {
    const bridge = createChromeBridge(() => {});
    t.after(() => bridge.close());
    const { tabId } = await bridge.request('createTab', { url });
    const evaluate = async expression => (await bridge.request('executeCdp', {
      tabId, method: 'Runtime.evaluate', params: { expression, returnByValue: true },
    })).result.result.value;
    assert.equal(await evaluate('localStorage.getItem("marker")'), null);
    if (first) {
      await evaluate('localStorage.setItem("marker","first")');
      assert.equal(await evaluate('localStorage.getItem("marker")'), 'first');
      const ready = once(server, 'requestStarted');
      const interrupted = assert.rejects(bridge.request('createTab', { url: url + '/wait' }), /closed|ERR_ABORTED/i);
      await ready;
      await Promise.all([bridge.close(), interrupted]);
    }
  }
});
