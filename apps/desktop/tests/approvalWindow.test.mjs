import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const approval = require('../dist/approvalWindow.js');

// Valid 1x1 PNG base64
const VALID_PNG_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

function createApprovalHarness() {
  let nowMs = 1_000;
  let nextTimerId = 1;
  const timers = new Map();
  const shortcuts = new Map();
  const createdWindows = [];
  const ipcListeners = new Map();

  const fakeIpcMain = {
    on(channel, listener) {
      ipcListeners.set(channel, listener);
    },
    removeListener(channel, listener) {
      if (ipcListeners.get(channel) === listener) {
        ipcListeners.delete(channel);
      }
    },
  };

  const fakeGlobalShortcut = {
    register(accelerator, cb) {
      shortcuts.set(accelerator, cb);
      return true;
    },
    unregister(accelerator) {
      shortcuts.delete(accelerator);
    },
    isRegistered(accelerator) {
      return shortcuts.has(accelerator);
    },
  };

  const createWindow = (spec) => {
    let destroyed = false;
    const closedListeners = [];
    const sentMessages = [];
    const mainFrame = { url: 'data:text/html;charset=utf-8,approval', origin: 'null' };
    mainFrame.top = mainFrame;

    const win = {
      spec,
      contentProtection: false,
      shownInactive: false,
      shownActive: false,
      sentMessages,
      webContents: {
        id: 500 + createdWindows.length,
        mainFrame,
        send(channel, payload) {
          sentMessages.push({ channel, payload });
        },
      },
      setContentProtection(enable) {
        this.contentProtection = enable;
      },
      showInactive() {
        this.shownInactive = true;
      },
      show() {
        this.shownActive = true;
      },
      isDestroyed() {
        return destroyed;
      },
      destroy() {
        if (!destroyed) {
          destroyed = true;
          for (const cb of [...closedListeners]) cb();
        }
      },
      close() {
        this.destroy();
      },
      on(event, cb) {
        if (event === 'closed') closedListeners.push(cb);
      },
    };
    createdWindows.push(win);
    return win;
  };

  const controller = new approval.ApprovalWindowController({
    ipcMain: fakeIpcMain,
    globalShortcut: fakeGlobalShortcut,
    createWindow,
    now: () => nowMs,
    setTimeoutFn: (fn, ms) => {
      const id = nextTimerId++;
      timers.set(id, { fn, runAt: nowMs + ms, ms });
      return id;
    },
    clearTimeoutFn: (id) => {
      timers.delete(id);
    },
  });

  const advanceMs = (delta) => {
    nowMs += delta;
    for (const [id, entry] of [...timers.entries()]) {
      if (entry.runAt <= nowMs) {
        timers.delete(id);
        entry.fn();
      }
    }
  };

  const trustedEvent = (win) => ({
    sender: { id: win.webContents.id },
    senderFrame: win.webContents.mainFrame,
  });

  return {
    controller,
    createdWindows,
    shortcuts,
    ipcListeners,
    timers,
    advanceMs,
    trustedEvent,
    setNow: (v) => {
      nowMs = v;
    },
  };
}

const LEASE = { plugin_id: 'demo.surface', generation: 1, lease_id: 'lease-1' };

test('approvalWindow_rejects_early_click_under_400ms_and_untrusted_sender_and_replayed_requestId', async () => {
  const h = createApprovalHarness();

  const pending = h.controller.request(
    {
      title: 'Confirm Desktop Action',
      summary: 'Click Submit button in target window',
      action_kind: 'click',
      request_hash: 'sha256:abc123',
      preview_image_base64: VALID_PNG_BASE64,
      requires_scroll: true,
    },
    LEASE,
  );

  assert.equal(h.createdWindows.length, 1);
  const win = h.createdWindows[0];
  assert.equal(win.spec.focusable, false, 'approval window must be non-focusable');
  assert.equal(win.spec.alwaysOnTop, true);
  assert.equal(win.spec.webPreferences.contextIsolation, true);
  assert.equal(win.spec.webPreferences.nodeIntegration, false);
  assert.equal(win.spec.webPreferences.sandbox, true);
  assert.equal(win.spec.partitionCache, false, 'partition must be non-persistent cache: false');
  assert.equal(win.spec.csp, "default-src 'none'; img-src 'self' data:");
  assert.match(win.spec.css, /overflow-y\s*:\s*auto/);
  assert.match(win.spec.css, /max-height\s*:/);
  assert.equal(win.contentProtection, true);
  assert.equal(win.shownInactive, true);
  assert.equal(win.shownActive, false);

  const renderMsg = win.sentMessages.find((m) => m.channel === 'surface:consent-render');
  assert.ok(renderMsg, 'must send render payload to approval preload');
  const { requestId } = renderMsg.payload;
  assert.ok(typeof requestId === 'string' && requestId.length >= 16);

  assert.ok(h.ipcListeners.get('surface:consent-verdict'), 'must listen on surface:consent-verdict');
  assert.ok(h.ipcListeners.get('surface:consent-painted'), 'must listen on surface:consent-painted');
  assert.ok(h.ipcListeners.get('surface:consent-scrolled'), 'must listen on surface:consent-scrolled');

  // 0. Pre-paint rejection: even after 600ms elapsed since showInactive, un-painted prompt MUST reject both click and shortcut
  h.advanceMs(600);
  const prePaintClick = h.controller.handleVerdict(h.trustedEvent(win), {
    requestId,
    decision: 'allow',
  });
  assert.equal(prePaintClick.accepted, false);
  assert.equal(prePaintClick.reason, 'not_painted');
  assert.ok(
    win.sentMessages.some(
      (m) => m.channel === 'surface:consent-verdict-rejected' && m.payload.reason === 'not_painted',
    ),
    'must send rejection ack so preload recovers buttons',
  );
  h.shortcuts.get(approval.APPROVAL_CONFIRM_SHORTCUT)();
  assert.equal(h.controller.hasActivePrompt(), true, 'shortcut must not approve before paint');

  // Untrusted sender cannot forge surface:consent-painted
  assert.equal(
    h.controller.handlePainted({ sender: { id: 10 }, senderFrame: win.webContents.mainFrame }, { requestId }),
    false,
  );

  // Verified paint arrives now (t = 1600); second paint is ignored (write-once)
  assert.equal(h.controller.handlePainted(h.trustedEvent(win), { requestId }), true);
  assert.equal(h.controller.handlePainted(h.trustedEvent(win), { requestId }), false);

  // 1. Early click at 399ms post-paint (< 400ms) MUST be rejected and send rejection ack
  h.advanceMs(399);
  const earlyRes = h.controller.handleVerdict(h.trustedEvent(win), { requestId, decision: 'allow' });
  assert.equal(earlyRes.accepted, false);
  assert.equal(earlyRes.reason, 'too_early');
  assert.equal(h.controller.hasActivePrompt(), true);
  assert.ok(
    win.sentMessages.some(
      (m) => m.channel === 'surface:consent-verdict-rejected' && m.payload.reason === 'too_early',
    ),
  );

  // 2. Advance past 400ms post-paint; scroll gate is STILL unsatisfied -> reject both click and shortcut
  h.advanceMs(100);
  const unScrolledClick = h.controller.handleVerdict(h.trustedEvent(win), {
    requestId,
    decision: 'allow',
  });
  assert.equal(unScrolledClick.accepted, false);
  assert.equal(unScrolledClick.reason, 'scroll_required');
  h.shortcuts.get(approval.APPROVAL_CONFIRM_SHORTCUT)();
  assert.equal(h.controller.hasActivePrompt(), true, 'shortcut must enforce scroll-to-end gate');

  // Untrusted sender cannot forge scroll completion
  assert.equal(
    h.controller.handleScrolled({ sender: { id: 10 }, senderFrame: win.webContents.mainFrame }, { requestId }),
    false,
  );
  assert.equal(h.controller.handleScrolled(h.trustedEvent(win), { requestId }), true);

  // 3. Spoofed sender (wrong webContents.id) MUST be rejected
  const wrongWindowRes = h.controller.handleVerdict(
    { sender: { id: 10 }, senderFrame: win.webContents.mainFrame },
    { requestId, decision: 'allow' },
  );
  assert.equal(wrongWindowRes.accepted, false);
  assert.equal(h.controller.hasActivePrompt(), true);

  // 4. Subframe sender (senderFrame !== approvalWin.mainFrame) MUST be rejected
  const subFrame = { url: 'about:blank', top: win.webContents.mainFrame };
  const subFrameRes = h.controller.handleVerdict(
    { sender: { id: win.webContents.id }, senderFrame: subFrame },
    { requestId, decision: 'allow' },
  );
  assert.equal(subFrameRes.accepted, false);
  assert.equal(h.controller.hasActivePrompt(), true);

  // 5. Legitimate verified click after paint + >= 400ms + scroll succeeds
  const okRes = h.controller.handleVerdict(h.trustedEvent(win), { requestId, decision: 'allow' });
  assert.equal(okRes.accepted, true);

  const verdict = await pending;
  assert.equal(verdict.approved, true);
  assert.ok(typeof verdict.token === 'string' && verdict.token.length >= 16);
  assert.equal(win.isDestroyed(), true);
  assert.equal(h.shortcuts.size, 0);

  // 6. Replayed requestId MUST be rejected
  const replayRes = h.controller.handleVerdict(h.trustedEvent(win), { requestId, decision: 'allow' });
  assert.equal(replayRes.accepted, false);
});

test('approvalWindow_auto_denies_after_24s_and_on_broken_preview_image', async () => {
  // Case A: 24s auto-deny timer (even when plugin asks for larger timeout_ms)
  const h1 = createApprovalHarness();
  const p1 = h1.controller.request(
    {
      title: 'Confirm Action',
      summary: 'Timeout test',
      action_kind: 'type_text',
      request_hash: 'sha256:timeout1',
      timeout_ms: 120_000,
    },
    LEASE,
  );
  assert.equal(h1.shortcuts.size, 1);

  h1.advanceMs(23_999);
  assert.equal(h1.controller.hasActivePrompt(), true);

  h1.advanceMs(1);
  const v1 = await p1;
  assert.equal(v1.approved, false);
  assert.equal(v1.reason, 'timeout');
  assert.equal(h1.createdWindows[0].isDestroyed(), true);
  assert.equal(h1.shortcuts.size, 0);

  // Case B: Invalid/corrupt preview_image_base64 fails closed immediately
  const h2 = createApprovalHarness();
  const v2 = await h2.controller.request(
    {
      title: 'Confirm Action',
      summary: 'Corrupt preview',
      action_kind: 'click',
      request_hash: 'sha256:badimg1',
      preview_image_base64: 'not-a-valid-png-payload!!!',
    },
    LEASE,
  );
  assert.equal(v2.approved, false);
  assert.equal(v2.reason, 'broken_preview_image');
  assert.equal(h2.createdWindows.length, 0);

  // Case C: Renderer-reported broken preview image fails closed immediately
  const h3 = createApprovalHarness();
  const p3 = h3.controller.request(
    {
      title: 'Confirm Action',
      summary: 'Renderer broken image',
      action_kind: 'click',
      request_hash: 'sha256:badimg2',
      preview_image_base64: VALID_PNG_BASE64,
    },
    LEASE,
  );
  const win3 = h3.createdWindows[0];
  const { requestId } = win3.sentMessages[0].payload;
  const errListener = h3.ipcListeners.get('surface:consent-preview-error');
  assert.ok(errListener);

  // Untrusted sender cannot trigger preview error
  errListener({ sender: { id: 999 }, senderFrame: win3.webContents.mainFrame }, { requestId });
  assert.equal(h3.controller.hasActivePrompt(), true);

  // Verified approval window triggers immediate fail-closed deny
  errListener(h3.trustedEvent(win3), { requestId });
  const v3 = await p3;
  assert.equal(v3.approved, false);
  assert.equal(v3.reason, 'broken_preview_image');
  assert.equal(win3.isDestroyed(), true);
  assert.equal(h3.shortcuts.size, 0);
});

test('approvalWindow_accepts_single_verified_click_after_400ms_or_cmd_shift_enter', async () => {
  // Case A: Single verified click after paint + 400ms
  const h1 = createApprovalHarness();
  const p1 = h1.controller.request(
    {
      title: 'Click Action',
      summary: 'Single click after 400ms',
      action_kind: 'click',
      request_hash: 'sha256:click400',
    },
    LEASE,
  );
  const win1 = h1.createdWindows[0];
  const req1 = win1.sentMessages[0].payload.requestId;
  h1.ipcListeners.get('surface:consent-painted')(h1.trustedEvent(win1), { requestId: req1 });
  h1.advanceMs(400);
  h1.ipcListeners.get('surface:consent-verdict')(h1.trustedEvent(win1), {
    requestId: req1,
    decision: 'allow',
  });
  const v1 = await p1;
  assert.equal(v1.approved, true);
  assert.ok(v1.token);

  // Case B: Cmd/Ctrl+Shift+Enter shortcut respects paint, 400ms, AND requires_scroll
  const h2 = createApprovalHarness();
  const p2 = h2.controller.request(
    {
      title: 'Shortcut Action',
      summary: 'Approve via Cmd/Ctrl+Shift+Enter after scroll',
      action_kind: 'key_press',
      request_hash: 'sha256:shortcut400',
      requires_scroll: true,
    },
    LEASE,
  );
  const win2 = h2.createdWindows[0];
  const req2 = win2.sentMessages[0].payload.requestId;
  const shortcutCb = h2.shortcuts.get(approval.APPROVAL_CONFIRM_SHORTCUT);
  assert.equal(typeof shortcutCb, 'function');

  // Before paint: rejected
  h2.advanceMs(500);
  shortcutCb();
  assert.equal(h2.controller.hasActivePrompt(), true, 'shortcut before paint must not approve');

  // Painted, but < 400ms after paint: rejected
  h2.ipcListeners.get('surface:consent-painted')(h2.trustedEvent(win2), { requestId: req2 });
  h2.advanceMs(250);
  shortcutCb();
  assert.equal(h2.controller.hasActivePrompt(), true, 'shortcut before 400ms post-paint must not approve');

  // >= 400ms post-paint, but requires_scroll still false: rejected
  h2.advanceMs(200);
  shortcutCb();
  assert.equal(h2.controller.hasActivePrompt(), true, 'shortcut before scroll-to-end must not approve');

  // Scroll satisfied: now shortcut approves cleanly
  h2.ipcListeners.get('surface:consent-scrolled')(h2.trustedEvent(win2), { requestId: req2 });
  shortcutCb();
  const v2 = await p2;
  assert.equal(v2.approved, true);
  assert.ok(v2.token);
  assert.equal(h2.createdWindows[0].isDestroyed(), true);
  assert.equal(h2.shortcuts.size, 0);

  // Case C: Immediate Deny works even before paint/400ms/scroll (fail-closed usability)
  const h3 = createApprovalHarness();
  const p3 = h3.controller.request(
    {
      title: 'Immediate Deny',
      summary: 'Deny immediately',
      action_kind: 'click',
      request_hash: 'sha256:deny0',
      requires_scroll: true,
    },
    LEASE,
  );
  const win3 = h3.createdWindows[0];
  const req3 = win3.sentMessages[0].payload.requestId;
  h3.ipcListeners.get('surface:consent-verdict')(h3.trustedEvent(win3), {
    requestId: req3,
    decision: 'deny',
  });
  const v3 = await p3;
  assert.equal(v3.approved, false);
  assert.equal(v3.reason, 'denied');

  // Audit approvalPreload.ts static invariants: zero innerHTML, zero contextBridge, checks event.isTrusted, recovers on rejection
  const preloadSrc = fs.readFileSync(
    path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', 'electron', 'approvalPreload.ts'),
    'utf8',
  );
  assert.ok(!preloadSrc.includes('innerHTML'), 'approvalPreload must never use innerHTML');
  assert.ok(!preloadSrc.includes('contextBridge'), 'approvalPreload must never use contextBridge');
  assert.ok(preloadSrc.includes('textContent'), 'approvalPreload must build DOM via textContent');
  assert.ok(preloadSrc.includes('isTrusted'), 'approvalPreload must enforce event.isTrusted');
  assert.ok(preloadSrc.includes('surface:consent-scrolled'), 'approvalPreload must notify scroll completion');
  assert.ok(preloadSrc.includes('surface:consent-verdict-rejected'), 'approvalPreload must recover on verdict rejection');
});
