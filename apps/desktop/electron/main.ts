import {
  app,
  BrowserWindow,
  dialog,
  ipcMain,
  Menu,
  type MenuItemConstructorOptions,
  nativeTheme,
  session,
  shell,
} from 'electron';
import { ChildProcess, spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import {
  BoundedLogBuffer,
  DEFAULT_LOG_BUFFER_LINES,
  HostRecoveryController,
  SAFE_MODE_HOST_FLAG,
} from './hostRecovery';
import { bindRestoreReports, PageRecovery } from './pageRecovery';
import { bindRecoveryStores } from './recoveryStore';
import { readLoginShellEnvironment, resolveLoginShellConfig } from './loginShellEnv';
import {
  activeWorkspaceRoots,
  assertTrustedIpcSender,
  buildTrustedOrigins,
  isSafeExternalUrl,
  isTrustedNavigationUrl,
  type MainWindowLike,
  parseAllowedWorkspaceRoots,
  shouldInjectIpcSecret,
  stripHeaderCaseInsensitive,
  validateOpenInAppPath,
  validateRevealPath,
} from './securityGuards';

interface HostHandshake {
  ready: boolean;
  profile: string;
  port: number;
  url: string;
  safe_mode?: boolean;
}

interface DesktopInfo {
  platform: NodeJS.Platform;
  appVersion: string;
  hostUrl: string;
  profile: string;
  safeMode: boolean;
}

let hostProcess: ChildProcess | null = null;
let activeBridge: { close(): Promise<void> } | null = null;
let mainWindow: BrowserWindow | null = null;
let activeHandshake: HostHandshake | null = null;
let activeIpcSecret = '';
let activeTrustedOrigins = new Set<string>();
let activeSafeMode = false;
let cachedHostEnv: NodeJS.ProcessEnv | null = null;
let hostStopping = false;
let appQuitting = false;
let pendingStop: Promise<void> | null = null;

const hostLogBuffer = new BoundedLogBuffer(DEFAULT_LOG_BUFFER_LINES);
const configuredRoots = process.env.AGISTACK_ALLOWED_WORKSPACE_ROOTS;
const envConfiguredWorkspaceRoots = configuredRoots
  ? new Set(parseAllowedWorkspaceRoots(configuredRoots))
  : null;

function isProcessAlive(child: ChildProcess): boolean {
  return child.exitCode === null && child.signalCode === null;
}

function resolveDataDir(): string {
  return process.env.AGISTACK_DATA_DIR || path.join(app.getPath('userData'), 'agistack');
}

function resolveInitialWorkspace(): string {
  return process.env.AGISTACK_WORKSPACE || process.cwd();
}

// Each request is authorized by a fresh snapshot. Folder choices and previously
// mounted workspaces do not grant shell access after a switch or plugin unload.
async function readActiveWorkspaceRoots(): Promise<ReadonlySet<string>> {
  const handshake = activeHandshake;
  const secret = activeIpcSecret;
  const child = hostProcess;
  if (!handshake || !secret || !child || !isProcessAlive(child) || hostStopping) {
    return new Set();
  }
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 1_000);
  timer.unref();
  try {
    const resp = await fetch(
      `http://127.0.0.1:${handshake.port}/api/v1/p/agistack.dev-workspace/workspace`,
      {
        method: 'GET',
        headers: { 'X-AgiStack-IPC-Secret': secret },
        redirect: 'error',
        cache: 'no-store',
        signal: controller.signal,
      },
    );
    if (!resp.ok) return new Set();
    const payload: unknown = await resp.json();
    if (
      handshake !== activeHandshake || child !== hostProcess || !isProcessAlive(child) || hostStopping
    ) {
      return new Set();
    }
    return activeWorkspaceRoots(payload, envConfiguredWorkspaceRoots);
  } catch {
    return new Set();
  } finally {
    clearTimeout(timer);
  }
}

function getMainWindowLike(): MainWindowLike | null {
  const win = mainWindow;
  if (!win) {
    return null;
  }
  const destroyed = win.isDestroyed();
  return {
    destroyed,
    webContentsId: destroyed ? -1 : win.webContents.id,
    mainFrame: destroyed ? null : win.webContents.mainFrame,
  };
}

function assertTrustedSender(event: Electron.IpcMainInvokeEvent): void {
  assertTrustedIpcSender(event, getMainWindowLike(), activeTrustedOrigins);
}

function resolveRepoRoot(): string {
  // dist/main.js -> apps/desktop -> repo root
  return path.resolve(__dirname, '..', '..', '..');
}

function resolveHostBinary(): string {
  const fromEnv = process.env.AGISTACK_HOST_BIN;
  if (fromEnv && fs.existsSync(fromEnv)) {
    return fromEnv;
  }

  const exe = process.platform === 'win32' ? 'agistack-host.exe' : 'agistack-host';
  const repoRoot = resolveRepoRoot();
  const candidates = [
    path.join(process.resourcesPath ?? '', exe),
    path.join(repoRoot, 'target', 'release', exe),
    path.join(repoRoot, 'target', 'debug', exe),
  ];

  for (const candidate of candidates) {
    if (candidate && fs.existsSync(candidate)) {
      return candidate;
    }
  }

  throw new Error(
    `agistack-host binary not found. Build it with "cargo build -p agistack-host" or set AGISTACK_HOST_BIN.`,
  );
}

function resolveWebDist(): string | null {
  const fromEnv = process.env.AGISTACK_WEB_DIST;
  if (fromEnv && fs.existsSync(fromEnv)) {
    return fromEnv;
  }

  const repoRoot = resolveRepoRoot();
  const candidates = [
    path.join(process.resourcesPath ?? '', 'web-dist'),
    path.join(repoRoot, 'apps', 'web', 'dist'),
  ];

  for (const candidate of candidates) {
    if (candidate && fs.existsSync(path.join(candidate, 'index.html'))) {
      return candidate;
    }
  }
  return null;
}

async function ensureHostEnv(): Promise<NodeJS.ProcessEnv> {
  if (cachedHostEnv) {
    return cachedHostEnv;
  }
  // Hydrate login-shell PATH BEFORE generating AGISTACK_IPC_SECRET so shell rc files never see it.
  const baseEnv: NodeJS.ProcessEnv = { ...process.env };
  delete baseEnv.AGISTACK_IPC_SECRET;
  const result = await readLoginShellEnvironment(baseEnv, resolveLoginShellConfig(baseEnv));
  cachedHostEnv = result.environment;
  return cachedHostEnv;
}

async function spawnHost(
  ipcSecret: string,
  options: {
    disableExternalPlugins: boolean;
    baseEnv: NodeJS.ProcessEnv;
    dataDir: string;
    workspace: string;
  },
): Promise<HostHandshake> {
  const hostBin = resolveHostBinary();
  const webDist = resolveWebDist();

  const args = [
    '--profile', 'desktop',
    '--bind', '127.0.0.1:0',
    '--data-dir', options.dataDir,
    '--workspace', options.workspace,
  ];
  if (webDist) {
    args.push('--web-dist', webDist);
  }
  if (options.disableExternalPlugins) {
    args.push(SAFE_MODE_HOST_FLAG);
  }

  hostStopping = false;
  const env: NodeJS.ProcessEnv = { ...options.baseEnv, AGISTACK_IPC_SECRET: ipcSecret };
  delete env.AGISTACK_DESKTOP_BRIDGE_TOKEN;
  delete env.AGISTACK_DESKTOP_BRIDGE_PORT;
  const bridge = app.isPackaged || options.disableExternalPlugins ? null :
    await import('./desktopBridge').then(m => m.startDevelopmentBridge(env)).catch(() => {
      hostLogBuffer.pushLine('DESKTOP_BROWSER_BRIDGE_UNAVAILABLE');
      return null;
    });
  if (bridge) {
    env.AGISTACK_DESKTOP_BRIDGE_TOKEN = bridge.token;
    env.AGISTACK_DESKTOP_BRIDGE_PORT = String(bridge.port);
  }
  activeBridge = bridge;
  const child = spawn(hostBin, args, { stdio: ['ignore', 'pipe', 'pipe'], env });
  if (bridge) child.once('close', () => void bridge.close());
  hostProcess = child;

  const started = Date.now();
  hostLogBuffer.pushLine('HOST_START');
  return new Promise<HostHandshake>((resolve, reject) => {
    let settled = false;
    let stdoutRemainder = '';
    const secrets = bridge ? [ipcSecret, bridge.token] : [ipcSecret];

    // The debug host compiles installed Wasm plugins before reporting readiness.
    const readyTimeoutMs = app.isPackaged ? 15_000 : 60_000;
    const timeout = setTimeout(() => {
      if (!settled) {
        settled = true;
        if (hostProcess === child) {
          hostLogBuffer.pushLine(`HOST_READY_TIMEOUT ${readyTimeoutMs}ms`);
          hostLogBuffer.flushPending(secrets);
          void stopHost();
        }
        reject(new Error('Timed out waiting for agistack-host readiness handshake'));
      }
    }, readyTimeoutMs);

    // Never persist provider output, user content or arbitrary host stderr.
    child.stderr?.resume();

    child.once('error', (err: Error) => {
      if (!settled) {
        settled = true;
        clearTimeout(timeout);
        if (hostProcess === child) {
          hostLogBuffer.pushLine('HOST_SPAWN_FAILED');
          hostProcess = null;
        }
        reject(err);
      }
    });

    child.once('exit', (code, signal) => {
      if (hostProcess === child) {
        hostLogBuffer.flushPending(secrets);
      }
      if (!settled) {
        settled = true;
        clearTimeout(timeout);
        if (hostProcess === child) {
          hostProcess = null;
        }
        reject(new Error(`agistack-host exited before ready (code=${code}, signal=${signal})`));
        return;
      }
      if (hostProcess === child && !hostStopping && !appQuitting) {
        hostProcess = null;
        void getRecoveryController().handleFailure({
          phase: 'runtime',
          safeMode: options.disableExternalPlugins,
          errorMessage: `agistack-host exited unexpectedly (code=${code}, signal=${signal})`,
          exitCode: code,
          signal,
          recentLogs: hostLogBuffer.snapshot(),
          secretsToRedact: secrets,
          appVersion: app.getVersion(),
        });
      }
    });

    if (!child.stdout) {
      settled = true;
      clearTimeout(timeout);
      reject(new Error('agistack-host stdout pipe unavailable'));
      return;
    }

    child.stdout.on('data', (chunk: Buffer) => {
      if (settled) {
        return;
      }
      stdoutRemainder += chunk.toString('utf8');
      const lines = stdoutRemainder.split(/\r?\n/);
      stdoutRemainder = lines.pop() ?? '';
      for (const line of lines) {
        if (settled) break;
        try {
          const parsed = JSON.parse(line) as Partial<HostHandshake>;
          if (
            parsed.ready === true &&
            typeof parsed.url === 'string' &&
            typeof parsed.port === 'number'
          ) {
            settled = true;
            clearTimeout(timeout);
            hostLogBuffer.pushLine(`HOST_READY ${Date.now() - started}ms`);
            resolve({
              ready: true,
              profile: parsed.profile ?? 'desktop',
              port: parsed.port,
              url: parsed.url,
              safe_mode: Boolean(parsed.safe_mode ?? options.disableExternalPlugins),
            });
          }
        } catch {
          // Ignore non-JSON log lines before handshake
        }
      }
    });
  });
}

function stopHost(): Promise<void> {
  const child = hostProcess;
  hostProcess = null;
  hostStopping = true;
  const closingBridge = activeBridge?.close();
  activeBridge = null;
  if (!child || !isProcessAlive(child)) {
    return Promise.all([pendingStop, closingBridge]).then(() => {});
  }
  const previousStop = pendingStop;
  const stopPromise = (async () => {
    await new Promise<void>((resolve) => {
      let finished = false;
      let sigkillFallbackTimer: ReturnType<typeof setTimeout> | null = null;
      const done = (): void => {
        if (finished) return;
        finished = true;
        clearTimeout(forceKillTimer);
        if (sigkillFallbackTimer) {
          clearTimeout(sigkillFallbackTimer);
        }
        resolve();
      };
      child.once('exit', done);
      const forceKillTimer = setTimeout(() => {
        if (isProcessAlive(child)) {
          try {
            child.kill('SIGKILL');
          } catch {
            done();
            return;
          }
          sigkillFallbackTimer = setTimeout(done, 250);
          sigkillFallbackTimer.unref();
        } else {
          done();
        }
      }, 3_000);
      forceKillTimer.unref();
      try {
        child.kill('SIGTERM');
      } catch {
        done();
      }
    });
    await Promise.all([previousStop, closingBridge]);
  })().finally(() => {
    if (pendingStop === stopPromise) {
      pendingStop = null;
    }
  });
  pendingStop = stopPromise;
  return stopPromise;
}

function attachIpcSecretInjector(
  port: number,
  ipcSecret: string,
  trustedOrigins: ReadonlySet<string>,
): void {
  const urls = [`http://127.0.0.1:${port}/*`, `ws://127.0.0.1:${port}/*`];
  session.defaultSession.webRequest.onBeforeSendHeaders({ urls }, (details, callback) => {
    const cleanedHeaders = stripHeaderCaseInsensitive(
      details.requestHeaders,
      'x-agistack-ipc-secret',
    );
    if (shouldInjectIpcSecret(details, getMainWindowLike(), trustedOrigins)) {
      callback({
        requestHeaders: {
          ...cleanedHeaders,
          'X-AgiStack-IPC-Secret': ipcSecret,
        },
      });
      return;
    }

    callback({ requestHeaders: cleanedHeaders });
  });
}

function windowTitleForSafeMode(safeMode: boolean): string {
  return safeMode ? 'AGI Stack (Safe Mode)' : 'AGI Stack';
}

const pageRecovery = new PageRecovery(Date.now, stage => hostLogBuffer.pushLine(stage));
bindRestoreReports(ipcMain, assertTrustedSender, hostLogBuffer);
function loadPage(win: BrowserWindow, handshake: HostHandshake): void {
  if (win.isDestroyed() || activeHandshake !== handshake || hostStopping || appQuitting) return;
  const url = process.env.AGISTACK_WEB_DEV_URL || handshake.url;
  hostLogBuffer.pushLine('PAGE_LOADING');
  pageRecovery.watch(() => win.loadURL(url), stage => recoverPage(win, handshake, stage));
}

function recoverPage(win: BrowserWindow, handshake: HostHandshake, stage: string): void {
  if (win.isDestroyed() || activeHandshake !== handshake || hostStopping || appQuitting) return;
  pageRecovery.reset();
  hostLogBuffer.pushLine(stage);
  if (pageRecovery.canReload()) {
    loadPage(win, handshake);
    return;
  }
  void getRecoveryController().handleFailure({phase:'runtime',safeMode:activeSafeMode,
    errorMessage:stage, recentLogs:hostLogBuffer.snapshot(),appVersion:app.getVersion()});
}

function createWindow(handshake: HostHandshake): void {
  const win = new BrowserWindow({
    width: 1360,
    height: 860,
    minWidth: 960,
    minHeight: 620,
    title: windowTitleForSafeMode(Boolean(handshake.safe_mode)),
    backgroundColor: '#212121',
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow = win;
  win.webContents.on('render-process-gone', () => {
    if (activeHandshake) recoverPage(win, activeHandshake, 'RENDERER_EXIT');
  });
  loadPage(win, handshake);

  // Read live activeTrustedOrigins so Retry / Safe Mode restarts on new ephemeral ports work cleanly.
  win.webContents.on('will-navigate', (event, navigationUrl) => {
    if (!isTrustedNavigationUrl(navigationUrl, activeTrustedOrigins)) {
      event.preventDefault();
    }
  });

  win.webContents.setWindowOpenHandler(({ url }) => {
    if (isSafeExternalUrl(url)) {
      void shell.openExternal(url);
    }
    return { action: 'deny' };
  });

  win.on('closed', () => {
    pageRecovery.reset();
    mainWindow = null;
  });
}

async function pickWorkspaceFolder(): Promise<string | null> {
  const opts = {
    title: 'Open AGI Stack Workspace',
    properties: ['openDirectory' as const],
  };
  const result = mainWindow
    ? await dialog.showOpenDialog(mainWindow, opts)
    : await dialog.showOpenDialog(opts);
  if (result.canceled || result.filePaths.length === 0) {
    return null;
  }
  return result.filePaths[0] ?? null;
}

async function pickWorkspaceFolders(title = 'Add Folder(s) to AGI Stack Workspace'): Promise<string[]> {
  const opts = {
    title,
    properties: ['openDirectory' as const, 'multiSelections' as const],
  };
  const result = mainWindow
    ? await dialog.showOpenDialog(mainWindow, opts)
    : await dialog.showOpenDialog(opts);
  if (result.canceled || result.filePaths.length === 0) {
    return [];
  }
  return result.filePaths;
}

function installAppMenu(locale = 'en'): void {
  const isMac = process.platform === 'darwin';
  const isZh = locale.toLowerCase().startsWith('zh');
  const template: MenuItemConstructorOptions[] = [
    ...(isMac ? [{ role: 'appMenu' as const }] : []),
    {
      label: isZh ? '文件' : 'File',
      submenu: [
        {
          label: isZh ? '打开工作区...' : 'Open Workspace...',
          accelerator: 'CmdOrCtrl+O',
          click: () => {
            void pickWorkspaceFolders(isZh ? '打开工作区' : 'Open AGI Stack Workspace').then((chosen) => {
              if (chosen.length > 0 && mainWindow && !mainWindow.isDestroyed()) {
                mainWindow.webContents.send('desktop:workspace-picked', chosen);
              }
            });
          },
        },
        {
          label: isZh ? '向工作区添加文件夹...' : 'Add Folder to Workspace...',
          accelerator: 'CmdOrCtrl+Shift+O',
          click: () => {
            void pickWorkspaceFolders(isZh ? '向工作区添加文件夹' : 'Add Folders to Workspace').then((chosen) => {
              if (chosen.length > 0 && mainWindow && !mainWindow.isDestroyed()) {
                mainWindow.webContents.send('desktop:folders-added', chosen);
              }
            });
          },
        },
        {
          label: isZh ? '新建会话' : 'New Session',
          accelerator: 'CmdOrCtrl+N',
          click: () => {
            if (mainWindow && !mainWindow.isDestroyed()) {
              mainWindow.webContents.send('desktop:menu-command', 'new-session');
            }
          },
        },
        {
          label: isZh ? '命令面板' : 'Command Palette',
          accelerator: 'CmdOrCtrl+K',
          click: () => {
            if (mainWindow && !mainWindow.isDestroyed()) {
              mainWindow.webContents.send('desktop:menu-command', 'command-palette');
            }
          },
        },
        {
          label: isZh ? '设置...' : 'Settings...',
          accelerator: 'CmdOrCtrl+,',
          click: () => {
            if (mainWindow && !mainWindow.isDestroyed()) {
              mainWindow.webContents.send('desktop:menu-command', 'open-settings');
            }
          },
        },
        { type: 'separator' },
        isMac ? { role: 'close' } : { role: 'quit' },
      ],
    },
    { role: 'editMenu' },
    { role: 'viewMenu' },
    { role: 'windowMenu' },
  ];
  Menu.setApplicationMenu(Menu.buildFromTemplate(template));
}

async function startAndConnectHost(opts: { disableExternalPlugins: boolean }): Promise<void> {
  pageRecovery.reset();
  await stopHost();
  session.defaultSession.webRequest.onBeforeSendHeaders(null);
  hostLogBuffer.clear();

  const baseEnv = await ensureHostEnv();
  const dataDir = resolveDataDir();
  const workspace = resolveInitialWorkspace();
  const ipcSecret = crypto.randomBytes(32).toString('hex');

  const handshake = await spawnHost(ipcSecret, {
    disableExternalPlugins: opts.disableExternalPlugins,
    baseEnv,
    dataDir,
    workspace,
  });

  activeHandshake = handshake;
  activeIpcSecret = ipcSecret;
  activeSafeMode = Boolean(handshake.safe_mode ?? opts.disableExternalPlugins);
  activeTrustedOrigins = buildTrustedOrigins(handshake.url, process.env.AGISTACK_WEB_DEV_URL);
  attachIpcSecretInjector(handshake.port, ipcSecret, activeTrustedOrigins);

  if (mainWindow && !mainWindow.isDestroyed()) {
    mainWindow.setTitle(windowTitleForSafeMode(activeSafeMode));
    loadPage(mainWindow, handshake);
  } else {
    installAppMenu();
    createWindow(handshake);
  }
}

let recoveryController: HostRecoveryController | null = null;

function getRecoveryController(): HostRecoveryController {
  if (!recoveryController) {
    recoveryController = new HostRecoveryController({
      dataDir: resolveDataDir(),
      showMessageBox: (options) =>
        mainWindow && !mainWindow.isDestroyed()
          ? dialog.showMessageBox(mainWindow, options)
          : dialog.showMessageBox(options),
      revealPath: (targetPath) => {
        shell.showItemInFolder(targetPath);
      },
      stopHost,
      restartHost: startAndConnectHost,
      quitApp: (exitCode) => {
        appQuitting = true;
        app.exit(exitCode);
      },
      getRecentLogs: () => hostLogBuffer.snapshot(),
    });
  }
  return recoveryController;
}

bindRecoveryStores(ipcMain, assertTrustedSender, () =>
  activeHandshake && activeIpcSecret && !hostStopping
    ? { handshake: activeHandshake, secret: activeIpcSecret }
    : undefined, resolveDataDir);

ipcMain.handle('desktop:startup-recovery', async event => {
  assertTrustedSender(event);
  await getRecoveryController().handleFailure({phase:'startup',safeMode:activeSafeMode,
    errorMessage:'CLIENT_RESTORE_FAILED',recentLogs:hostLogBuffer.snapshot(),appVersion:app.getVersion()});
});

ipcMain.handle('desktop:get-info', (event): DesktopInfo => {
  assertTrustedSender(event);
  return {
    platform: process.platform,
    appVersion: app.getVersion(),
    hostUrl: activeHandshake?.url ?? '',
    profile: activeHandshake?.profile ?? 'desktop',
    safeMode: activeSafeMode,
  };
});

ipcMain.handle('desktop:pick-workspace', async (event): Promise<string | null> => {
  assertTrustedSender(event);
  return pickWorkspaceFolder();
});

ipcMain.handle('desktop:pick-workspace-folders', async (event): Promise<string[]> => {
  assertTrustedSender(event);
  return pickWorkspaceFolders();
});

ipcMain.handle('desktop:set-theme-source', (event, rawSource: unknown): boolean => {
  assertTrustedSender(event);
  if (rawSource !== 'light' && rawSource !== 'dark' && rawSource !== 'system') {
    return false;
  }
  nativeTheme.themeSource = rawSource;
  if (mainWindow && !mainWindow.isDestroyed()) {
    const isDark =
      rawSource === 'dark' || (rawSource === 'system' && nativeTheme.shouldUseDarkColors);
    mainWindow.setBackgroundColor(isDark ? '#212121' : '#ffffff');
  }
  return true;
});

ipcMain.handle('desktop:set-locale', (event, rawLocale: unknown): boolean => {
  assertTrustedSender(event);
  if (typeof rawLocale !== 'string' || rawLocale.trim().length === 0) {
    return false;
  }
  installAppMenu(rawLocale.trim());
  return true;
});

ipcMain.handle('desktop:reveal-path', async (event, rawPath: unknown): Promise<boolean> => {
  assertTrustedSender(event);
  const allowedWorkspaceRoots = await readActiveWorkspaceRoots();
  assertTrustedSender(event);
  const safePath = validateRevealPath(rawPath, allowedWorkspaceRoots, [resolveDataDir()]);
  if (!safePath) {
    return false;
  }
  shell.showItemInFolder(safePath);
  return true;
});

ipcMain.handle(
  'desktop:open-in-app',
  async (event, rawPath: unknown, _appName: unknown): Promise<boolean> => {
    assertTrustedSender(event);
    const allowedWorkspaceRoots = await readActiveWorkspaceRoots();
    assertTrustedSender(event);
    const safePath = validateOpenInAppPath(rawPath, allowedWorkspaceRoots);
    if (!safePath) {
      return false;
    }
    const err = await shell.openPath(safePath);
    return err === '';
  },
);

ipcMain.handle('desktop:open-external', async (event, rawUrl: unknown) => {
  assertTrustedSender(event);
  if (!isSafeExternalUrl(rawUrl)) {
    return false;
  }
  await shell.openExternal(rawUrl);
  return true;
});

const gotSingleInstanceLock = app.requestSingleInstanceLock();
if (!gotSingleInstanceLock) {
  app.quit();
} else {
  app.on('second-instance', () => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      if (mainWindow.isMinimized()) {
        mainWindow.restore();
      }
      mainWindow.focus();
    }
  });

  app.whenReady().then(async () => {
    const initialSafeMode = process.argv.includes(SAFE_MODE_HOST_FLAG);

    app.on('activate', () => {
      if (mainWindow) {
        mainWindow.focus();
      } else if (BrowserWindow.getAllWindows().length === 0 && activeHandshake) {
        createWindow(activeHandshake);
      }
    });

    try {
      await startAndConnectHost({ disableExternalPlugins: initialSafeMode });
    } catch {
      await getRecoveryController().handleFailure({
        phase: 'startup',
        safeMode: initialSafeMode,
        errorMessage: 'HOST_START_FAILED',
        recentLogs: hostLogBuffer.snapshot(),
        secretsToRedact: activeIpcSecret ? [activeIpcSecret] : [],
        appVersion: app.getVersion(),
      });
    }
  });
}

app.on('before-quit', (event) => {
  if (appQuitting) return;
  if ((hostProcess && isProcessAlive(hostProcess)) || pendingStop || activeBridge) {
    event.preventDefault();
    appQuitting = true;
    void stopHost().finally(() => {
      app.exit(0);
    });
  }
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit();
  }
});
