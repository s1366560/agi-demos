import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const guards = require('../dist/securityGuards.js');

function makeTempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

test('shouldInjectIpcSecret allows strictly mainFrame + trusted origin and blocks subframes & Origin: null', () => {
  const mainFrame = {
    url: 'http://127.0.0.1:41234/',
    origin: 'http://127.0.0.1:41234',
  };
  mainFrame.top = mainFrame;

  const subFrame = {
    url: 'http://127.0.0.1:41234/api/v1/plugins/ext.demo/assets/ui/index.html',
    origin: 'null',
    top: mainFrame,
  };

  const mainWin = {
    destroyed: false,
    webContentsId: 7,
    mainFrame,
  };

  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:41234');

  // Allowed: mainFrame initial document load
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'mainFrame',
        url: 'http://127.0.0.1:41234/',
        frame: mainFrame,
        requestHeaders: {},
      },
      mainWin,
      trustedOrigins,
    ),
    true,
  );

  // Allowed: mainFrame XHR / fetch with trusted Origin
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: mainFrame,
        requestHeaders: { Origin: 'http://127.0.0.1:41234' },
      },
      mainWin,
      trustedOrigins,
    ),
    true,
  );

  // Allowed: mainFrame WebSocket upgrade with trusted Origin
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'webSocket',
        url: 'ws://127.0.0.1:41234/api/v1/ws',
        frame: mainFrame,
        requestHeaders: { origin: 'http://127.0.0.1:41234' },
      },
      mainWin,
      trustedOrigins,
    ),
    true,
  );

  // Denied: subFrame resourceType
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'subFrame',
        url: 'http://127.0.0.1:41234/api/v1/plugins/x/assets/index.html',
        frame: mainFrame,
        requestHeaders: {},
      },
      mainWin,
      trustedOrigins,
    ),
    false,
  );

  // Denied: frame !== mainFrame
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: subFrame,
        requestHeaders: {},
      },
      mainWin,
      trustedOrigins,
    ),
    false,
  );

  // Denied: missing frame for xhr or webSocket
  for (const rt of ['xhr', 'webSocket']) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: 7,
          resourceType: rt,
          url: 'http://127.0.0.1:41234/api/v1/plugins',
          frame: null,
          requestHeaders: {},
        },
        mainWin,
        trustedOrigins,
      ),
      false,
    );
  }

  // Denied: sandboxed iframe Origin: null (both Origin and lowercase origin)
  for (const hdr of [{ Origin: 'null' }, { origin: 'null' }, { Origin: 'https://evil.example' }]) {
    assert.equal(
      guards.shouldInjectIpcSecret(
        {
          webContentsId: 7,
          resourceType: 'xhr',
          url: 'http://127.0.0.1:41234/api/v1/plugins',
          frame: mainFrame,
          requestHeaders: hdr,
        },
        mainWin,
        trustedOrigins,
      ),
      false,
    );
  }

  // Denied: untrusted frame origin, wrong webContentsId, destroyed window
  const untrustedFrame = { url: 'https://evil.example/', origin: 'https://evil.example' };
  untrustedFrame.top = untrustedFrame;
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: untrustedFrame,
        requestHeaders: {},
      },
      { destroyed: false, webContentsId: 7, mainFrame: untrustedFrame },
      trustedOrigins,
    ),
    false,
  );
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 99,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: mainFrame,
        requestHeaders: {},
      },
      mainWin,
      trustedOrigins,
    ),
    false,
  );
  assert.equal(
    guards.shouldInjectIpcSecret(
      {
        webContentsId: 7,
        resourceType: 'xhr',
        url: 'http://127.0.0.1:41234/api/v1/plugins',
        frame: mainFrame,
        requestHeaders: {},
      },
      { ...mainWin, destroyed: true },
      trustedOrigins,
    ),
    false,
  );

  // Header stripping removes spoofed X-AgiStack-IPC-Secret case-insensitively
  const stripped = guards.stripHeaderCaseInsensitive(
    { 'x-agistack-ipc-secret': 'spoof', Accept: 'application/json' },
    'x-agistack-ipc-secret',
  );
  assert.deepEqual(stripped, { Accept: 'application/json' });
});

test('assertTrustedIpcSender requires live mainWindow, exact mainFrame, and trusted URL origin', () => {
  const mainFrame = { url: 'http://127.0.0.1:45555/chat', origin: 'http://127.0.0.1:45555' };
  const subFrame = { url: 'http://127.0.0.1:45555/sub', origin: 'http://127.0.0.1:45555' };
  const mainWin = { destroyed: false, webContentsId: 12, mainFrame };
  const trustedOrigins = guards.buildTrustedOrigins('http://127.0.0.1:45555');

  assert.doesNotThrow(() => {
    guards.assertTrustedIpcSender({ sender: { id: 12 }, senderFrame: mainFrame }, mainWin, trustedOrigins);
  });

  // Null senderFrame
  assert.throws(() => {
    guards.assertTrustedIpcSender({ sender: { id: 12 }, senderFrame: null }, mainWin, trustedOrigins);
  });
  // Subframe
  assert.throws(() => {
    guards.assertTrustedIpcSender({ sender: { id: 12 }, senderFrame: subFrame }, mainWin, trustedOrigins);
  });
  // Untrusted origin / null origin / malformed URL
  for (const badUrl of ['https://evil.example/', 'data:text/html,hi', 'about:blank', 'not-a-url', '']) {
    const badFrame = { url: badUrl };
    assert.throws(() => {
      guards.assertTrustedIpcSender(
        { sender: { id: 12 }, senderFrame: badFrame },
        { destroyed: false, webContentsId: 12, mainFrame: badFrame },
        trustedOrigins,
      );
    });
  }
  // Wrong sender ID or destroyed window
  assert.throws(() => {
    guards.assertTrustedIpcSender({ sender: { id: 99 }, senderFrame: mainFrame }, mainWin, trustedOrigins);
  });
  assert.throws(() => {
    guards.assertTrustedIpcSender(
      { sender: { id: 12 }, senderFrame: mainFrame },
      { ...mainWin, destroyed: true },
      trustedOrigins,
    );
  });
});

test('validateOpenInAppPath and validateRevealPath enforce canonical workspace allowlist, extension denylist, and POSIX +x check', (t) => {
  const base = makeTempDir('agistack-secguards-');
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));

  const wsRoot = path.join(base, 'ws');
  const siblingEvil = path.join(base, 'ws-evil');
  const dataDir = path.join(base, 'data');
  const crashDir = path.join(dataDir, 'crash-reports');
  fs.mkdirSync(wsRoot, { recursive: true });
  fs.mkdirSync(siblingEvil, { recursive: true });
  fs.mkdirSync(crashDir, { recursive: true });

  const safeTxt = path.join(wsRoot, 'notes.md');
  fs.writeFileSync(safeTxt, '# hello\n', { mode: 0o644 });
  const outsideTxt = path.join(siblingEvil, 'leak.txt');
  fs.writeFileSync(outsideTxt, 'secret', { mode: 0o644 });
  const crashFile = path.join(crashDir, 'crash-1.log');
  fs.writeFileSync(crashFile, 'log', { mode: 0o600 });

  const allowedRoots = new Set();
  const realWs = guards.addAllowedWorkspaceRoot(allowedRoots, wsRoot);
  assert.ok(realWs);

  // Safe non-executable markdown file inside workspace succeeds
  assert.equal(guards.validateOpenInAppPath(safeTxt, allowedRoots), fs.realpathSync(safeTxt));

  // Outside root, sibling prefix (/ws-evil vs /ws), and ../ traversal rejected
  assert.equal(guards.validateOpenInAppPath(outsideTxt, allowedRoots), null);
  assert.equal(guards.validateOpenInAppPath(path.join(wsRoot, '..', 'ws-evil', 'leak.txt'), allowedRoots), null);
  assert.equal(guards.validateOpenInAppPath(wsRoot, allowedRoots), null); // directory rejected
  assert.equal(guards.validateOpenInAppPath(path.join(wsRoot, 'missing.txt'), allowedRoots), null);

  // Symlink escaping outside workspace rejected
  const escapeLink = path.join(wsRoot, 'escape.txt');
  fs.symlinkSync(outsideTxt, escapeLink);
  assert.equal(guards.validateOpenInAppPath(escapeLink, allowedRoots), null);
  assert.equal(guards.validateRevealPath(escapeLink, allowedRoots, [dataDir]), null);

  // All 22 blocked extensions rejected (including mixed/uppercase and symlink target spoofing)
  assert.equal(guards.BLOCKED_OPEN_EXTENSIONS.size, 22);
  for (const ext of guards.BLOCKED_OPEN_EXTENSIONS) {
    const f = path.join(wsRoot, `payload${ext.toUpperCase()}`);
    fs.writeFileSync(f, 'echo hi', { mode: 0o644 });
    assert.equal(
      guards.validateOpenInAppPath(f, allowedRoots),
      null,
      `extension ${ext} must be blocked`,
    );
  }

  // Symlink from benign .txt -> blocked .sh rejected
  const realSh = path.join(wsRoot, 'real.sh');
  fs.writeFileSync(realSh, '#!/bin/sh\n', { mode: 0o644 });
  const benignLinkToSh = path.join(wsRoot, 'readme-link.txt');
  fs.symlinkSync(realSh, benignLinkToSh);
  assert.equal(guards.validateOpenInAppPath(benignLinkToSh, allowedRoots), null);

  // Nested file inside .app bundle rejected
  const appNestedDir = path.join(wsRoot, 'Evil.app', 'Contents', 'MacOS');
  fs.mkdirSync(appNestedDir, { recursive: true });
  const appNestedFile = path.join(appNestedDir, 'payload.txt');
  fs.writeFileSync(appNestedFile, 'data', { mode: 0o644 });
  assert.equal(guards.validateOpenInAppPath(appNestedFile, allowedRoots), null);

  // POSIX execute bit (+x) rejected even on harmless .txt file
  if (process.platform !== 'win32') {
    const execTxt = path.join(wsRoot, 'exec-note.txt');
    fs.writeFileSync(execTxt, '#!/bin/sh\necho pwn\n', { mode: 0o755 });
    fs.chmodSync(execTxt, 0o755);
    assert.equal(guards.validateOpenInAppPath(execTxt, allowedRoots), null);
  }

  // validateRevealPath permits workspace files AND dataDir crash reports, rejects outside paths
  assert.equal(guards.validateRevealPath(safeTxt, allowedRoots, [dataDir]), fs.realpathSync(safeTxt));
  assert.equal(guards.validateRevealPath(crashFile, allowedRoots, [dataDir]), fs.realpathSync(crashFile));
  assert.equal(guards.validateRevealPath(outsideTxt, allowedRoots, [dataDir]), null);

  // parseAllowedWorkspaceRoots & acceptSyncedWorkspaceRoot
  const parsed = guards.parseAllowedWorkspaceRoots(
    `${wsRoot}${path.delimiter}   ${path.delimiter}${path.join(base, 'does-not-exist')}`,
  );
  assert.deepEqual(parsed, [fs.realpathSync(wsRoot)]);

  const envConstrained = new Set([fs.realpathSync(wsRoot)]);
  const subWs = path.join(wsRoot, 'subproject');
  fs.mkdirSync(subWs, { recursive: true });
  const dynamicRoots = new Set();
  // Blocked when outside env-configured allowlist
  assert.equal(guards.acceptSyncedWorkspaceRoot(siblingEvil, dynamicRoots, envConstrained), null);
  assert.equal(dynamicRoots.size, 0);
  // Allowed when inside env-configured allowlist
  assert.equal(
    guards.acceptSyncedWorkspaceRoot(subWs, dynamicRoots, envConstrained),
    fs.realpathSync(subWs),
  );
  assert.equal(dynamicRoots.has(fs.realpathSync(subWs)), true);
  // Fail closed when env constraint is active (non-null) but empty (e.g. unresolvable AGISTACK_ALLOWED_WORKSPACE_ROOTS)
  assert.equal(guards.acceptSyncedWorkspaceRoot(siblingEvil, dynamicRoots, new Set()), null);
  assert.equal(dynamicRoots.has(fs.realpathSync(siblingEvil)), false);

  // Reject filesystem roots and protected POSIX system directories even when unconstrained (null)
  assert.equal(guards.acceptSyncedWorkspaceRoot('/', dynamicRoots, null), null);
  assert.equal(guards.acceptSyncedWorkspaceRoot('/etc', dynamicRoots, null), null);
  assert.equal(guards.acceptSyncedWorkspaceRoot('/proc', dynamicRoots, null), null);
  assert.equal(dynamicRoots.has('/'), false);

  // Reject sensitive home credential directories (<home>/.ssh and descendants) even when unconstrained (null)
  const fakeHome = path.join(base, 'fake-home');
  const fakeSsh = path.join(fakeHome, '.ssh');
  const fakeSshSub = path.join(fakeSsh, 'keys');
  fs.mkdirSync(fakeSshSub, { recursive: true });
  const prevHome = process.env.HOME;
  try {
    process.env.HOME = fakeHome;
    assert.equal(guards.acceptSyncedWorkspaceRoot(fakeSsh, dynamicRoots, null), null);
    assert.equal(guards.acceptSyncedWorkspaceRoot(fakeSshSub, dynamicRoots, null), null);
    assert.equal(guards.isProtectedWorkspaceRoot(path.join(fakeHome, '.gnupg'), 'linux', fakeHome), true);
    assert.equal(guards.isProtectedWorkspaceRoot(path.join(fakeHome, '.aws'), 'linux', fakeHome), true);
    assert.equal(guards.isProtectedWorkspaceRoot(path.join(fakeHome, '.kube'), 'linux', fakeHome), true);
  } finally {
    if (prevHome === undefined) {
      delete process.env.HOME;
    } else {
      process.env.HOME = prevHome;
    }
  }

  // Reject Windows drive root and protected Windows system directories via platform='win32'
  for (const winBad of [
    'C:\\',
    'C:\\Windows',
    'C:\\Windows\\System32',
    'C:\\Program Files',
    'C:\\Program Files (x86)\\Tool',
    'C:\\ProgramData\\Secrets',
    'C:\\Users\\alice\\.ssh',
  ]) {
    assert.equal(
      guards.isProtectedWorkspaceRoot(winBad, 'win32', 'C:\\Users\\alice'),
      true,
      `Windows protected directory ${winBad} must be rejected`,
    );
  }
  assert.equal(
    guards.isProtectedWorkspaceRoot('C:\\Users\\alice\\Projects\\app', 'win32', 'C:\\Users\\alice'),
    false,
  );

  // Allowed when unconstrained (null) for a legitimate non-protected workspace directory
  assert.equal(
    guards.acceptSyncedWorkspaceRoot(siblingEvil, dynamicRoots, null),
    fs.realpathSync(siblingEvil),
  );
  assert.equal(dynamicRoots.has(fs.realpathSync(siblingEvil)), true);
});

test('active workspace roots include authorized siblings and drop revoked folders immediately', (t) => {
  const base = fs.realpathSync(makeTempDir('agistack-active-folders-'));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const [main, second, inactive] = ['main', 'sibling', 'recent'].map(name => path.join(base, name));
  for (const root of [main, second, inactive]) {
    fs.mkdirSync(root);
    fs.writeFileSync(path.join(root, 'notes.md'), 'test', { mode: 0o644 });
  }
  const snapshot = {
    current_root: main,
    folders: [{ path: main, is_primary: true }, { path: second, is_primary: false }],
    recent_workspaces: [inactive],
    workspaces: [{ primary_root: inactive, folders: [{ path: inactive, is_primary: true }] }],
  };
  const notes = path.join(second, 'notes.md');
  const active = guards.activeWorkspaceRoots(snapshot, new Set([base]));
  assert.deepEqual([...active], [main, second]);
  assert.equal(guards.validateOpenInAppPath(notes, active), notes);
  assert.equal(guards.validateRevealPath(notes, active), notes);
  assert.equal(guards.validateOpenInAppPath(path.join(inactive, 'notes.md'), active), null);

  const revoked = guards.activeWorkspaceRoots({ ...snapshot, folders: [snapshot.folders[0]] }, null);
  assert.deepEqual([...revoked], [main]);
  assert.equal(guards.validateOpenInAppPath(notes, revoked), null);
  assert.equal(guards.validateRevealPath(notes, revoked), null);
  const constrained = guards.activeWorkspaceRoots(snapshot, new Set([main]));
  assert.equal(guards.validateOpenInAppPath(notes, constrained), null);
  assert.equal(guards.activeWorkspaceRoots(snapshot, new Set()).size, 0);
  assert.deepEqual([...guards.activeWorkspaceRoots({ current_root: main }, null)], [main]);
  assert.deepEqual([...guards.activeWorkspaceRoots({ workspace_root: main }, null)], [main]);
  for (const bad of [null, {}, { ...snapshot, folders: [] }, { ...snapshot, folders: 'bad' },
    { ...snapshot, current_root: inactive }, { ...snapshot, folders: [null] }]) {
    assert.equal(guards.activeWorkspaceRoots(bad, null).size, 0);
  }

  fs.renameSync(second, path.join(base, 'removed'));
  fs.symlinkSync(inactive, second, process.platform === 'win32' ? 'junction' : 'dir');
  assert.equal(guards.validateOpenInAppPath(notes, active), null);
  assert.equal(guards.validateOpenInAppPath(notes, guards.activeWorkspaceRoots(snapshot, null)), null);
});

test('isSupportedOpenInAppTarget allows default-app requests only and fails closed on explicit editor selection', () => {
  assert.equal(typeof guards.isSupportedOpenInAppTarget, 'function');

  // Default OS application requests (no specific external editor requested)
  for (const allowed of [undefined, null, '', '   ', '\t\n']) {
    assert.equal(
      guards.isSupportedOpenInAppTarget(allowed),
      true,
      `default-app target ${JSON.stringify(allowed)} must be allowed`,
    );
  }

  // Explicit editor/app selection is unsupported and must fail closed instead of silently falling back
  for (const unsupported of [
    'Visual Studio Code',
    'code',
    'Cursor',
    'Zed',
    '  vim  ',
    'open -a TextEdit',
    123,
    true,
    {},
    ['code'],
  ]) {
    assert.equal(
      guards.isSupportedOpenInAppTarget(unsupported),
      false,
      `unsupported explicit app target ${JSON.stringify(unsupported)} must be rejected`,
    );
  }
});

test('desktop:open-in-app handler enforces isSupportedOpenInAppTarget and preserves default-app-only shell.openPath semantics', () => {
  const mainPath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../electron/main.ts');
  const mainSource = fs.readFileSync(mainPath, 'utf8');
  const startIdx = mainSource.indexOf("'desktop:open-in-app'");
  assert.ok(startIdx > 0, 'main.ts must register desktop:open-in-app handler');
  const nextHandlerIdx = mainSource.indexOf('ipcMain.handle(', startIdx);
  const handlerSlice =
    nextHandlerIdx > startIdx ? mainSource.slice(startIdx, nextHandlerIdx) : mainSource.slice(startIdx);

  assert.match(handlerSlice, /\bassertTrustedSender\s*\(/);
  assert.match(handlerSlice, /\bisSupportedOpenInAppTarget\s*\(/);
  assert.match(handlerSlice, /\bvalidateOpenInAppPath\s*\(/);
  assert.match(handlerSlice, /\bshell\.openPath\s*\(/);
  assert.doesNotMatch(handlerSlice, /_appName/, 'desktop:open-in-app must not silently ignore _appName');
  assert.doesNotMatch(handlerSlice, /\b(spawn|execFile|exec|spawnSync)\s*\(/, 'desktop:open-in-app must not spawn external editors');
});
