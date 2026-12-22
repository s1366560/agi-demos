import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const {
  STARTUP_CHECK_DELAY_MS,
  PERIODIC_CHECK_INTERVAL_MS,
  BACKGROUND_RETRY_DELAY_MS,
  DesktopUpdateManager,
  createElectronAutoUpdaterAdapter,
} = require('../dist/updateManager.js');
const { bindDesktopUpdateIpc } = require('../dist/updateIpc.js');
const {
  DEFAULT_UPDATE_RELEASE_REPO,
  BUILD_META_FILE,
  UPDATE_PREFERENCES_FILE,
} = require('../dist/updaterConfig.js');
const { UpdateVerificationError } = require('../dist/updateSignature.js');
const { BoundedLogBuffer } = require('../dist/hostRecovery.js');

function makeTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

class FakeAutoUpdater extends EventEmitter {
  constructor() {
    super();
    this.autoDownload = true;
    this.autoInstallOnAppQuit = true;
    this.allowDowngrade = false;
    this.allowPrerelease = false;
    this.forceDevUpdateConfig = false;
    this._channel = null;
    this.channelSets = [];
    this.feedCalls = [];
    this.checkCalls = 0;
    this.downloadCalls = 0;
    this.quitCalls = [];
    this.onCheck = async () => null;
    this.onDownload = async () => [];
    this.onQuitAndInstall = null;
  }

  get channel() {
    return this._channel;
  }

  set channel(value) {
    this.channelSets.push(value);
    this._channel = value;
    // Mimic electron-updater's real setter side effect (flips allowDowngrade = true).
    this.allowDowngrade = true;
  }

  setFeedURL(options) {
    this.feedCalls.push(options);
  }

  async checkForUpdates() {
    this.checkCalls += 1;
    return this.onCheck(this.checkCalls);
  }

  async downloadUpdate() {
    this.downloadCalls += 1;
    return this.onDownload(this.downloadCalls);
  }

  quitAndInstall(isSilent, isForceRunAfter) {
    this.quitCalls.push([isSilent, isForceRunAfter]);
    if (this.onQuitAndInstall) {
      this.onQuitAndInstall(isSilent, isForceRunAfter);
    }
  }
}

class FakeIpcMain {
  constructor() {
    this.handlers = new Map();
  }

  handle(channel, listener) {
    this.handlers.set(channel, listener);
  }

  async invoke(channel, event, ...args) {
    const handler = this.handlers.get(channel);
    assert.ok(handler, `missing IPC handler for ${channel}`);
    return handler(event, ...args);
  }
}

function makeUpdateInfo(version = '0.3.0') {
  return {
    version,
    path: `AGI-Stack-${version}-linux-x64.AppImage`,
    sha512: 'fake-sha512',
    files: [{ url: `AGI-Stack-${version}-linux-x64.AppImage`, sha512: 'fake-sha512', size: 1024 }],
  };
}

function createHarness(t, overrides = {}) {
  const rootDir = makeTempDir(t, 'agistack-upd-mgr-');
  const dataDir = path.join(rootDir, 'data');
  const resourcesPath = path.join(rootDir, 'resources');
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(resourcesPath, { recursive: true });

  const buildMeta = overrides.buildMeta ?? {
    osSigned: true,
    releaseRepo: DEFAULT_UPDATE_RELEASE_REPO,
    channel: 'latest',
  };
  fs.writeFileSync(path.join(resourcesPath, BUILD_META_FILE), JSON.stringify(buildMeta), 'utf8');

  const adapter = overrides.adapter ?? new FakeAutoUpdater();
  const logBuffer = overrides.logBuffer ?? new BoundedLogBuffer(200);
  const events = [];
  const states = [];
  const openedUrls = [];

  const deps = {
    currentVersion: '0.2.0',
    platform: 'linux',
    arch: 'x64',
    isPackaged: true,
    execPath: '/opt/AGI-Stack.AppImage',
    resourcesPath,
    dataDir,
    env: { APPIMAGE: '/opt/AGI-Stack.AppImage' },
    argv: [],
    logBuffer,
    stopHost: async () => {
      events.push('stopHost:start');
      await new Promise((r) => setTimeout(r, 5));
      events.push('stopHost:done');
    },
    restartHost: async () => {
      events.push('restartHost');
    },
    beginUpdateQuit: () => {
      events.push('beginUpdateQuit');
    },
    endUpdateQuit: () => {
      events.push('endUpdateQuit');
    },
    openExternal: async (url) => {
      openedUrls.push(url);
    },
    adapter,
    verifyManifest: async (opts) => ({
      keyId: '0123456789abcdef0123456789abcdef',
      createdAtUtc: '2026-12-22T00:00:00Z',
      manifest: {
        version: opts.updateInfo.version,
        files: [{ url: opts.updateInfo.path ?? 'update.bin', sha512: opts.updateInfo.sha512 ?? 'abc' }],
      },
    }),
    resolveNewestReleaseTag: async () => null,
    onStateChange: (state) => {
      states.push(state);
    },
    retryDelayMs: 5,
    ...overrides.deps,
  };

  const manager = new DesktopUpdateManager(deps);
  t.after(() => manager.dispose());
  return { manager, adapter, logBuffer, events, states, openedUrls, dataDir, resourcesPath };
}

test('exports canonical delay constants and lazy electron adapter factory', () => {
  assert.equal(STARTUP_CHECK_DELAY_MS, 15_000);
  assert.equal(PERIODIC_CHECK_INTERVAL_MS, 6 * 60 * 60 * 1_000);
  assert.equal(BACKGROUND_RETRY_DELAY_MS, 2_000);
  assert.equal(typeof createElectronAutoUpdaterAdapter, 'function');
});

test('Review Focus #2: enforces autoDownload=false, autoInstallOnAppQuit=false, win32/arm64 channel and allowDowngrade=false', (t) => {
  const winDir = makeTempDir(t, 'agistack-win-arm64-');
  const winExe = path.join(winDir, 'AGI Stack.exe');
  fs.writeFileSync(winExe, '', 'utf8');
  fs.writeFileSync(path.join(winDir, 'Uninstall AGI Stack.exe'), '', 'utf8');

  const { adapter: winArmAdapter } = createHarness(t, {
    deps: {
      platform: 'win32',
      arch: 'arm64',
      execPath: winExe,
      env: {},
    },
  });

  assert.equal(winArmAdapter.autoDownload, false);
  assert.equal(winArmAdapter.autoInstallOnAppQuit, false);
  assert.equal(winArmAdapter.channel, 'latest-arm64');
  assert.equal(winArmAdapter.allowDowngrade, false);
  assert.deepEqual(winArmAdapter.channelSets, ['latest-arm64']);

  const { adapter: linuxAdapter } = createHarness(t, {
    deps: { platform: 'linux', arch: 'x64' },
  });
  assert.equal(linuxAdapter.autoDownload, false);
  assert.equal(linuxAdapter.autoInstallOnAppQuit, false);
  assert.equal(linuxAdapter.channel, null);
  assert.equal(linuxAdapter.allowDowngrade, false);
});

test('generic non-packaged test feed override sets useMultipleRangeRequest=false; packaged ignores override', (t) => {
  const { adapter, manager } = createHarness(t, {
    deps: {
      isPackaged: false,
      env: {},
      feedBaseUrlOverride: 'http://127.0.0.1:4321/feed',
      allowLoopbackHttp: true,
    },
  });
  assert.equal(manager.getState().capability, 'auto');
  assert.equal(adapter.forceDevUpdateConfig, true);
  assert.equal(adapter.feedCalls.length, 1);
  assert.deepEqual(adapter.feedCalls[0], {
    provider: 'generic',
    url: 'http://127.0.0.1:4321/feed',
    useMultipleRangeRequest: false,
  });

  const { adapter: packagedAdapter } = createHarness(t, {
    deps: {
      isPackaged: true,
      feedBaseUrlOverride: 'http://127.0.0.1:4321/feed',
      allowLoopbackHttp: true,
    },
  });
  assert.equal(packagedAdapter.feedCalls.length, 0);
});

test('switching track toggles ONLY allowPrerelease and keeps channel and allowDowngrade unchanged', async (t) => {
  const winDir = makeTempDir(t, 'agistack-track-win-');
  const winExe = path.join(winDir, 'AGI Stack.exe');
  fs.writeFileSync(winExe, '', 'utf8');
  fs.writeFileSync(path.join(winDir, 'Uninstall AGI Stack.exe'), '', 'utf8');

  const { manager: winMgr, adapter: winAdapter, dataDir } = createHarness(t, {
    deps: { platform: 'win32', arch: 'arm64', execPath: winExe, env: {} },
  });
  assert.equal(winAdapter.allowPrerelease, false);
  assert.equal(winAdapter.channel, 'latest-arm64');
  const initialChannelSets = winAdapter.channelSets.length;

  const betaPrefs = await winMgr.setPreferences({ track: 'beta' });
  assert.equal(betaPrefs.track, 'beta');
  assert.equal(winAdapter.allowPrerelease, true);
  assert.equal(winAdapter.channel, 'latest-arm64');
  assert.equal(winAdapter.allowDowngrade, false);
  assert.equal(winAdapter.channelSets.length, initialChannelSets);

  const saved = JSON.parse(fs.readFileSync(path.join(dataDir, UPDATE_PREFERENCES_FILE), 'utf8'));
  assert.equal(saved.track, 'beta');

  const { manager: linuxMgr, adapter: linuxAdapter } = createHarness(t, {
    deps: { platform: 'linux', arch: 'x64' },
  });
  await linuxMgr.setPreferences({ track: 'beta' });
  assert.equal(linuxAdapter.allowPrerelease, true);
  assert.equal(linuxAdapter.channel, null);
  assert.equal(linuxAdapter.allowDowngrade, false);
  await linuxMgr.setPreferences({ track: 'stable' });
  assert.equal(linuxAdapter.allowPrerelease, false);
  assert.equal(linuxAdapter.channel, null);
});

test('coalesces concurrent checkForUpdates calls into a single adapter invocation', async (t) => {
  const { manager, adapter } = createHarness(t);
  adapter.onCheck = async () => {
    await new Promise((r) => setTimeout(r, 15));
    adapter.emit('update-not-available', { version: '0.2.0' });
    return { isUpdateAvailable: false, updateInfo: { version: '0.2.0' } };
  };

  const [first, second] = await Promise.all([
    manager.checkForUpdates('manual'),
    manager.checkForUpdates('manual'),
  ]);
  assert.equal(adapter.checkCalls, 1);
  assert.equal(first.phase, 'not-available');
  assert.equal(second.phase, 'not-available');
});

test('background check retries once on transient network error, stays non-disruptive on double failure, manual surfaces error', async (t) => {
  const { manager, adapter, logBuffer } = createHarness(t);
  await manager.setPreferences({ autoDownload: false });

  // Attempt 1 fails transiently, attempt 2 succeeds.
  adapter.onCheck = async (attempt) => {
    if (attempt === 1) {
      const err = new Error('ECONNRESET while connecting');
      adapter.emit('error', err);
      throw err;
    }
    const info = makeUpdateInfo('0.3.0');
    adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };

  const retryResult = await manager.checkForUpdates('auto');
  assert.equal(adapter.checkCalls, 2);
  assert.equal(retryResult.phase, 'available');
  assert.equal(retryResult.availableVersion, '0.3.0');

  // Double failure on auto check stays non-disruptive and redacts secrets in logs.
  const { manager: failAutoMgr, adapter: failAutoAdapter, logBuffer: failAutoLog } = createHarness(t);
  failAutoAdapter.onCheck = async () => {
    const err = new Error('fetch failed Authorization: Bearer secret_live_token_12345');
    failAutoAdapter.emit('error', err);
    throw err;
  };
  const quietState = await failAutoMgr.checkForUpdates('auto');
  assert.equal(failAutoAdapter.checkCalls, 2);
  assert.ok(quietState.phase === 'idle' || quietState.phase === 'not-available');
  assert.equal(quietState.errorCode, null);
  const logs = failAutoLog.snapshot().join('\n');
  assert.match(logs, /\[REDACTED\]/);
  assert.equal(logs.includes('secret_live_token_12345'), false);

  // Manual check surfaces exact network_error + redacted errorMessage.
  const manualState = await failAutoMgr.checkForUpdates('manual');
  assert.equal(manualState.phase, 'error');
  assert.equal(manualState.errorCode, 'network_error');
  assert.ok(manualState.errorMessage && !manualState.errorMessage.includes('secret_live_token_12345'));
  assert.ok(logBuffer.snapshot().length > 0);
});

test('verification failure blocks downloadUpdate and transitions to verification_failed error', async (t) => {
  const { manager, adapter } = createHarness(t, {
    deps: {
      verifyManifest: async () => {
        throw new UpdateVerificationError('verification_failed', 'Ed25519 signature mismatch');
      },
    },
  });
  adapter.onCheck = async () => {
    const info = makeUpdateInfo('0.3.0');
    adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };

  const state = await manager.checkForUpdates('manual');
  assert.equal(adapter.downloadCalls, 0);
  assert.equal(state.phase, 'error');
  assert.equal(state.errorCode, 'verification_failed');
  assert.match(state.errorMessage ?? '', /Ed25519 signature mismatch/);

  // Explicit downloadUpdate or installAndRestart must remain blocked.
  await manager.downloadUpdate();
  assert.equal(adapter.downloadCalls, 0);
  assert.equal(await manager.installAndRestart(), false);
});

test('notify-only mode verifies update, sets phase=available and releaseUrl, and never calls downloadUpdate', async (t) => {
  // Case 1: unsigned macOS build-meta
  const { manager: macMgr, adapter: macAdapter } = createHarness(t, {
    buildMeta: { osSigned: false, releaseRepo: DEFAULT_UPDATE_RELEASE_REPO, channel: 'latest' },
    deps: { platform: 'darwin', arch: 'arm64', env: {} },
  });
  assert.equal(macMgr.getState().capability, 'notify-only');
  macAdapter.onCheck = async () => {
    const info = makeUpdateInfo('0.4.0');
    macAdapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };

  const macState = await macMgr.checkForUpdates('manual');
  assert.equal(macState.phase, 'available');
  assert.equal(macState.availableVersion, '0.4.0');
  assert.equal(
    macState.releaseUrl,
    `https://github.com/${DEFAULT_UPDATE_RELEASE_REPO}/releases/tag/v0.4.0`,
  );
  assert.equal(macAdapter.downloadCalls, 0);
  await macMgr.downloadUpdate();
  assert.equal(macAdapter.downloadCalls, 0);

  // Case 2: non-AppImage Linux
  const { manager: linuxMgr, adapter: linuxAdapter } = createHarness(t, {
    deps: { platform: 'linux', arch: 'x64', env: {} },
  });
  assert.equal(linuxMgr.getState().capability, 'notify-only');
  linuxAdapter.onCheck = async () => {
    const info = makeUpdateInfo('0.4.1');
    linuxAdapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };
  const linuxState = await linuxMgr.checkForUpdates('manual');
  assert.equal(linuxState.phase, 'available');
  assert.equal(linuxAdapter.downloadCalls, 0);
});

test('auto capability with autoDownload=true downloads verified update, streams progress, and transitions to downloaded', async (t) => {
  const { manager, adapter, states } = createHarness(t);
  const info = makeUpdateInfo('0.5.0');
  adapter.onCheck = async () => {
    adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };
  adapter.onDownload = async () => {
    adapter.emit('download-progress', {
      percent: 42.5,
      bytesPerSecond: 102400,
      transferred: 4250,
      total: 10000,
    });
    adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/update.AppImage' });
    return ['/tmp/update.AppImage'];
  };

  const state = await manager.checkForUpdates('manual');
  assert.equal(adapter.downloadCalls, 1);
  assert.equal(state.phase, 'downloaded');
  assert.equal(state.downloadedVersion, '0.5.0');
  const progressState = states.find((s) => s.phase === 'downloading' && s.progress?.percent === 42.5);
  assert.ok(progressState, 'expected streaming download-progress state');
});

test('Review Focus #3: installAndRestart ordering, shutdown guard, unverified rejection, and sync throw recovery', async (t) => {
  // 1) Exact ordering on happy path
  const h1 = createHarness(t);
  const info = makeUpdateInfo('0.6.0');
  h1.adapter.onCheck = async () => {
    h1.adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };
  h1.adapter.onDownload = async () => {
    h1.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/u.AppImage' });
    return ['/tmp/u.AppImage'];
  };
  h1.adapter.onQuitAndInstall = (isSilent, isForceRunAfter) => {
    h1.events.push(`quitAndInstall:${String(isSilent)}:${String(isForceRunAfter)}`);
  };

  await h1.manager.checkForUpdates('manual');
  assert.equal(h1.manager.getState().phase, 'downloaded');
  const installed = await h1.manager.installAndRestart();
  assert.equal(installed, true);
  assert.deepEqual(h1.events, [
    'beginUpdateQuit',
    'stopHost:start',
    'stopHost:done',
    'quitAndInstall:true:true',
  ]);

  // 2) After notifyOsShutdown(), installAndRestart returns false and never stops host or installs
  const h2 = createHarness(t);
  h2.adapter.onCheck = async () => {
    h2.adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };
  h2.adapter.onDownload = async () => {
    h2.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/u.AppImage' });
    return ['/tmp/u.AppImage'];
  };
  await h2.manager.checkForUpdates('manual');
  h2.manager.notifyOsShutdown();
  assert.equal(h2.adapter.autoInstallOnAppQuit, false);
  const blocked = await h2.manager.installAndRestart();
  assert.equal(blocked, false);
  assert.deepEqual(h2.events, []);
  assert.equal(h2.adapter.quitCalls.length, 0);

  // 3) Spurious update-downloaded without manifest verification is refused
  const h3 = createHarness(t);
  h3.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/spoofed.AppImage' });
  const refused = await h3.manager.installAndRestart();
  assert.equal(refused, false);
  assert.deepEqual(h3.events, []);
  assert.equal(h3.adapter.quitCalls.length, 0);

  // 4) Synchronous quitAndInstall throw triggers endUpdateQuit + restartHost + install_failed
  const h4 = createHarness(t);
  h4.adapter.onCheck = async () => {
    h4.adapter.emit('update-available', info);
    return { isUpdateAvailable: true, updateInfo: info };
  };
  h4.adapter.onDownload = async () => {
    h4.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/u.AppImage' });
    return ['/tmp/u.AppImage'];
  };
  h4.adapter.onQuitAndInstall = () => {
    throw new Error('installer binary failed to launch');
  };
  await h4.manager.checkForUpdates('manual');
  const failedInstall = await h4.manager.installAndRestart();
  assert.equal(failedInstall, false);
  assert.equal(h4.manager.isInstalling, false);
  assert.deepEqual(h4.events, [
    'beginUpdateQuit',
    'stopHost:start',
    'stopHost:done',
    'endUpdateQuit',
    'restartHost',
  ]);
  const errState = h4.manager.getState();
  assert.equal(errState.phase, 'error');
  assert.equal(errState.errorCode, 'install_failed');
  assert.match(errState.errorMessage ?? '', /installer binary failed to launch/);
});

test('start() schedules startup/periodic checks and dispose() clears timers', async (t) => {
  const { manager, adapter } = createHarness(t, {
    deps: { startupDelayMs: 15, periodicIntervalMs: 40 },
  });
  adapter.onCheck = async () => {
    adapter.emit('update-not-available', { version: '0.2.0' });
    return { isUpdateAvailable: false, updateInfo: { version: '0.2.0' } };
  };
  manager.start();
  await new Promise((r) => setTimeout(r, 30));
  assert.ok(adapter.checkCalls >= 1, 'startup check should fire');
  manager.dispose();
  const countAfterDispose = adapter.checkCalls;
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(adapter.checkCalls, countAfterDispose, 'no checks should fire after dispose');
});

test('Review Focus #5: IPC sender verification, preference validation, release URL guard, and <=4Hz throttling', async (t) => {
  const { manager, openedUrls } = createHarness(t);
  const ipcMain = new FakeIpcMain();
  let trusted = false;
  const sent = [];
  const webContents = {
    isDestroyed: () => false,
    send: (channel, payload) => {
      sent.push({ channel, payload, at: Date.now() });
    },
  };

  let managerCallCount = 0;
  const wrappedManager = {
    getState: () => { managerCallCount += 1; return manager.getState(); },
    checkForUpdates: (src) => { managerCallCount += 1; return manager.checkForUpdates(src); },
    downloadUpdate: () => { managerCallCount += 1; return manager.downloadUpdate(); },
    installAndRestart: () => { managerCallCount += 1; return manager.installAndRestart(); },
    setPreferences: (patch) => { managerCallCount += 1; return manager.setPreferences(patch); },
    openReleasePage: (url) => { managerCallCount += 1; return manager.openReleasePage(url); },
  };

  const ipcBridge = bindDesktopUpdateIpc({
    ipcMain,
    assertTrustedSender: () => { if (!trusted) throw new Error('Untrusted IPC sender'); },
    manager: wrappedManager,
    getWebContents: () => webContents,
    throttleMs: 60,
  });
  t.after(() => ipcBridge.dispose());

  const channels = [
    'desktop:update-get-state', 'desktop:update-check', 'desktop:update-download',
    'desktop:update-install', 'desktop:update-set-preferences', 'desktop:update-open-release',
  ];

  // Untrusted sender rejected on all 6 channels without invoking manager.
  for (const ch of channels) {
    await assert.rejects(() => ipcMain.invoke(ch, {}), /Untrusted IPC sender/);
  }
  assert.equal(managerCallCount, 0);

  // Trusted sender: reject invalid preferences.
  trusted = true;
  for (const badPatch of [
    { track: 'nightly' }, { autoCheck: 'yes' }, { autoDownload: 1 }, null, ['beta'], { unexpected: true },
  ]) {
    await assert.rejects(() => ipcMain.invoke('desktop:update-set-preferences', {}, badPatch), /invalid/i);
  }
  assert.equal(manager.getState().preferences.track, 'stable');
  assert.equal(manager.getState().preferences.autoCheck, true);
  assert.equal(manager.getState().preferences.autoDownload, true);

  // Valid preferences update succeeds.
  const updatedPrefs = await ipcMain.invoke('desktop:update-set-preferences', {}, { track: 'beta', autoCheck: false });
  assert.deepEqual(updatedPrefs, { track: 'beta', autoCheck: false, autoDownload: true });

  // open-release rejects non-HTTPS, off-repo, off-host, and path-traversal URLs.
  for (const badUrl of [
    `http://github.com/${DEFAULT_UPDATE_RELEASE_REPO}/releases/tag/v1.0.0`,
    'https://evil.example/s1366560/agi-demos-releases/releases/tag/v1.0.0',
    'https://github.com/other/repo/releases/tag/v1.0.0',
    `https://github.com/${DEFAULT_UPDATE_RELEASE_REPO}/releases/%2e%2e/issues`,
    'file:///etc/passwd',
    'javascript:alert(1)',
  ]) {
    const ok = await ipcMain.invoke('desktop:update-open-release', {}, badUrl);
    assert.equal(ok, false, `must refuse bad URL: ${badUrl}`);
  }
  assert.equal(openedUrls.length, 0);

  // Valid release URL opens cleanly, and no-arg falls back to repo releases URL.
  const validUrl = `https://github.com/${DEFAULT_UPDATE_RELEASE_REPO}/releases/tag/v0.9.0`;
  assert.equal(await ipcMain.invoke('desktop:update-open-release', {}, validUrl), true);
  assert.equal(await ipcMain.invoke('desktop:update-open-release', {}), true);
  assert.deepEqual(openedUrls, [validUrl, `https://github.com/${DEFAULT_UPDATE_RELEASE_REPO}/releases`]);

  // Rapid downloading broadcasts emit leading immediately + trailing after throttleMs (<=4Hz).
  const baseState = manager.getState();
  for (let pct = 5; pct <= 50; pct += 5) {
    ipcBridge.broadcastState({ ...baseState, phase: 'downloading', progress: { percent: pct, bytesPerSecond: 1000, transferred: pct * 10, total: 1000 } });
  }
  assert.equal(sent.length, 1, 'only leading downloading frame sent immediately');
  assert.equal(sent[0].channel, 'desktop:update-state');
  assert.equal(sent[0].payload.progress.percent, 5);

  await new Promise((r) => setTimeout(r, 85));
  assert.equal(sent.length, 2, 'trailing downloading frame delivered after throttle window');
  assert.equal(sent[1].payload.progress.percent, 50);

  // Subsequent burst cancelled cleanly when downloaded transition flushes immediately.
  for (let pct = 60; pct <= 90; pct += 10) {
    ipcBridge.broadcastState({ ...baseState, phase: 'downloading', progress: { percent: pct, bytesPerSecond: 1000, transferred: pct * 10, total: 1000 } });
  }
  const beforeDownloaded = sent.length;
  ipcBridge.broadcastState({ ...baseState, phase: 'downloaded', downloadedVersion: '0.9.0', progress: null });
  assert.equal(sent.length, beforeDownloaded + 1);
  assert.equal(sent[sent.length - 1].payload.phase, 'downloaded');

  await new Promise((r) => setTimeout(r, 85));
  assert.equal(sent.length, beforeDownloaded + 1, 'stale downloading frame must not emit after downloaded');
});

test('disabled mode stays unsupported and quiet auto check failure preserves verified available state only when adapter was not mutated', async (t) => {
  const { manager: disabledMgr, adapter: disabledAdapter } = createHarness(t, { deps: { isPackaged: false, env: {} } });
  assert.equal(disabledMgr.getState().capability, 'disabled');
  assert.equal(disabledMgr.getState().phase, 'unsupported');
  await disabledMgr.checkForUpdates('manual');
  assert.equal(disabledAdapter.checkCalls, 0);

  const { manager, adapter } = createHarness(t);
  await manager.setPreferences({ autoDownload: false });
  const info = makeUpdateInfo('0.7.0');
  adapter.onCheck = async () => { adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
  await manager.checkForUpdates('manual');
  assert.equal(manager.getState().phase, 'available');

  // Background check fails BEFORE adapter returns update info -> prior verified state stays downloadable.
  adapter.onCheck = async () => { throw new Error('ETIMEDOUT'); };
  assert.equal((await manager.checkForUpdates('auto')).phase, 'available');
  adapter.onDownload = async () => { adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/u.AppImage' }); return ['/tmp/u.AppImage']; };
  assert.equal((await manager.downloadUpdate()).phase, 'downloaded');
  assert.equal(adapter.downloadCalls, 1);
});

test('Finding #1: background re-check that mutates adapter then hits verifyManifest network_error clears verification and reverts to idle', async (t) => {
  let failVerifyWithNetwork = false;
  const { manager, adapter } = createHarness(t, {
    deps: {
      verifyManifest: async (opts) => {
        if (failVerifyWithNetwork) throw new UpdateVerificationError('network_error', 'HTTP 503 fetching .sig');
        return {
          keyId: '0123456789abcdef0123456789abcdef',
          createdAtUtc: '2026-12-22T00:00:00Z',
          manifest: { version: opts.updateInfo.version, files: [{ url: opts.updateInfo.path ?? 'u.bin', sha512: opts.updateInfo.sha512 ?? 'abc' }] },
        };
      },
    },
  });
  await manager.setPreferences({ autoDownload: false });
  const v1 = makeUpdateInfo('0.7.0');
  adapter.onCheck = async () => { adapter.emit('update-available', v1); return { isUpdateAvailable: true, updateInfo: v1 }; };
  assert.equal((await manager.checkForUpdates('manual')).phase, 'available');

  // Subsequent auto check mutates adapter with a new/tampered payload whose .sig fetch hits 503 on both attempts.
  failVerifyWithNetwork = true;
  const tamperedSameVer = { ...v1, sha512: 'tampered-sha512' };
  adapter.onCheck = async () => { adapter.emit('update-available', tamperedSameVer); return { isUpdateAvailable: true, updateInfo: tamperedSameVer }; };
  const after = await manager.checkForUpdates('auto');
  assert.equal(after.phase, 'idle');
  assert.equal(after.availableVersion, null);
  assert.equal(after.downloadedVersion, null);
  assert.equal(after.releaseUrl, null);
  assert.equal(after.errorCode, null);

  // Must refuse downloading the unverified adapter payload.
  await manager.downloadUpdate();
  assert.equal(adapter.downloadCalls, 0);
});

test('Finding #2: recovers host when quitAndInstall emits error synchronously, both emits+throws, or emits asynchronously', async (t) => {
  const info = makeUpdateInfo('0.8.0');
  const setupDownloaded = async (onQuit) => {
    const h = createHarness(t);
    h.adapter.onCheck = async () => { h.adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
    h.adapter.onDownload = async () => { h.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/u.AppImage' }); return ['/tmp/u.AppImage']; };
    h.adapter.onQuitAndInstall = onQuit(h.adapter);
    await h.manager.checkForUpdates('manual');
    assert.equal(h.manager.getState().phase, 'downloaded');
    return h;
  };

  // 1) Synchronous error event without throwing (real BaseUpdater.install behavior)
  const hSync = await setupDownloaded((ad) => () => { ad.emit('error', new Error('No update filepath provided')); });
  assert.equal(await hSync.manager.installAndRestart(), false);
  assert.equal(hSync.manager.isInstalling, false);
  assert.equal(hSync.manager.getState().phase, 'error');
  assert.equal(hSync.manager.getState().errorCode, 'install_failed');
  assert.deepEqual(hSync.events, ['beginUpdateQuit', 'stopHost:start', 'stopHost:done', 'endUpdateQuit', 'restartHost']);

  // 2) Both emits error synchronously AND throws synchronously -> recovers exactly once
  const hBoth = await setupDownloaded((ad) => () => { ad.emit('error', new Error('spawn failed')); throw new Error('spawn failed'); });
  assert.equal(await hBoth.manager.installAndRestart(), false);
  assert.equal(hBoth.manager.isInstalling, false);
  assert.deepEqual(hBoth.events, ['beginUpdateQuit', 'stopHost:start', 'stopHost:done', 'endUpdateQuit', 'restartHost']);

  // 3) Asynchronous error event emitted after quitAndInstall returns (spawn/Squirrel failure)
  const hAsync = await setupDownloaded((ad) => () => { setTimeout(() => ad.emit('error', new Error('Squirrel install failed')), 5); });
  assert.equal(await hAsync.manager.installAndRestart(), true);
  assert.equal(hAsync.manager.isInstalling, true);
  await new Promise((r) => setTimeout(r, 25));
  assert.equal(hAsync.manager.isInstalling, false);
  assert.equal(hAsync.manager.getState().phase, 'error');
  assert.equal(hAsync.manager.getState().errorCode, 'install_failed');
  assert.deepEqual(hAsync.events, ['beginUpdateQuit', 'stopHost:start', 'stopHost:done', 'endUpdateQuit', 'restartHost']);
});

test('Finding #3: packaged non-AppImage Linux sets forceDevUpdateConfig=true for notify-only checks while blocking download', async (t) => {
  const { manager, adapter } = createHarness(t, {
    deps: { platform: 'linux', arch: 'x64', isPackaged: true, env: {} },
  });
  assert.equal(manager.getState().capability, 'notify-only');
  assert.equal(adapter.forceDevUpdateConfig, true);
  assert.equal(adapter.feedCalls.length, 0);

  const info = makeUpdateInfo('0.8.1');
  adapter.onCheck = async () => { adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
  const state = await manager.checkForUpdates('manual');
  assert.equal(state.phase, 'available');
  assert.equal(state.availableVersion, '0.8.1');
  assert.equal(adapter.downloadCalls, 0);
  await manager.downloadUpdate();
  assert.equal(adapter.downloadCalls, 0);
  assert.equal(await manager.installAndRestart(), false);
});

test('Finding #4: rejects out-of-phase/malformed update-downloaded events and never hangs in downloading phase', async (t) => {
  const info = makeUpdateInfo('0.8.2');

  // 1) Out-of-phase update-downloaded while phase=available (autoDownload=false) is ignored.
  const h1 = createHarness(t);
  await h1.manager.setPreferences({ autoDownload: false });
  h1.adapter.onCheck = async () => { h1.adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
  await h1.manager.checkForUpdates('manual');
  h1.adapter.emit('update-downloaded', { ...info, downloadedFile: '/tmp/out-of-phase.AppImage' });
  assert.equal(h1.manager.getState().phase, 'available');
  assert.equal(await h1.manager.installAndRestart(), false);

  // 2) Malformed/missing-version or mismatched update-downloaded during download transitions to error, not stuck downloading.
  for (const badPayload of [undefined, {}, { version: '' }, { version: '9.9.9' }]) {
    const hBad = createHarness(t);
    await hBad.manager.setPreferences({ autoDownload: false });
    hBad.adapter.onCheck = async () => { hBad.adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
    hBad.adapter.onDownload = async () => { hBad.adapter.emit('update-downloaded', badPayload); return ['/tmp/bad.AppImage']; };
    await hBad.manager.checkForUpdates('manual');
    const st = await hBad.manager.downloadUpdate();
    assert.equal(st.phase, 'error');
    assert.equal(st.errorCode, 'verification_failed');
    assert.equal(st.progress, null);
    assert.equal(await hBad.manager.installAndRestart(), false);
  }

  // 3) downloadUpdate resolves without emitting update-downloaded -> transitions to download_failed error.
  const hSilent = createHarness(t);
  await hSilent.manager.setPreferences({ autoDownload: false });
  hSilent.adapter.onCheck = async () => { hSilent.adapter.emit('update-available', info); return { isUpdateAvailable: true, updateInfo: info }; };
  hSilent.adapter.onDownload = async () => [];
  await hSilent.manager.checkForUpdates('manual');
  const stSilent = await hSilent.manager.downloadUpdate();
  assert.equal(stSilent.phase, 'error');
  assert.equal(stSilent.errorCode, 'download_failed');
  assert.equal(stSilent.progress, null);
});
