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
import readline from 'node:readline';

interface HostHandshake {
  ready: boolean;
  profile: string;
  port: number;
  url: string;
}

interface DesktopInfo {
  platform: NodeJS.Platform;
  appVersion: string;
  hostUrl: string;
  profile: string;
}

let hostProcess: ChildProcess | null = null;
let mainWindow: BrowserWindow | null = null;
let activeHandshake: HostHandshake | null = null;
let hostStopping = false;
let appQuitting = false;

const BLOCKED_OPEN_EXTENSIONS = new Set([
  '.app',
  '.bat',
  '.cmd',
  '.com',
  '.command',
  '.exe',
  '.jar',
  '.msi',
  '.ps1',
  '.scr',
  '.sh',
  '.vbs',
]);

function isProcessAlive(child: ChildProcess): boolean {
  return child.exitCode === null && child.signalCode === null;
}

function buildTrustedOrigins(hostUrl: string): Set<string> {
  const origins = new Set<string>();
  try {
    origins.add(new URL(hostUrl).origin);
  } catch {
    // Ignore malformed URL
  }
  const devUrl = process.env.AGISTACK_WEB_DEV_URL;
  if (devUrl) {
    try {
      origins.add(new URL(devUrl).origin);
    } catch {
      // Ignore malformed dev URL
    }
  }
  return origins;
}

function assertTrustedSender(event: Electron.IpcMainInvokeEvent): void {
  const win = mainWindow;
  if (!win || win.isDestroyed() || event.sender.id !== win.webContents.id) {
    throw new Error('Untrusted IPC sender');
  }
  if (event.senderFrame && event.senderFrame !== win.webContents.mainFrame) {
    throw new Error('IPC forbidden from subframe');
  }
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

function spawnHost(ipcSecret: string): Promise<HostHandshake> {
  const hostBin = resolveHostBinary();
  const dataDir = process.env.AGISTACK_DATA_DIR || path.join(app.getPath('userData'), 'agistack');
  const workspace = process.env.AGISTACK_WORKSPACE || process.cwd();
  const webDist = resolveWebDist();

  const args = [
    '--profile',
    'desktop',
    '--bind',
    '127.0.0.1:0',
    '--data-dir',
    dataDir,
    '--workspace',
    workspace,
  ];
  if (webDist) {
    args.push('--web-dist', webDist);
  }

  hostStopping = false;
  const child = spawn(hostBin, args, {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      ...process.env,
      AGISTACK_IPC_SECRET: ipcSecret,
    },
  });
  hostProcess = child;

  return new Promise<HostHandshake>((resolve, reject) => {
    let settled = false;
    const timeout = setTimeout(() => {
      if (!settled) {
        settled = true;
        void stopHost();
        reject(new Error('Timed out waiting for agistack-host readiness handshake'));
      }
    }, 15_000);

    if (child.stderr) {
      child.stderr.on('data', (chunk: Buffer) => {
        process.stderr.write(`[agistack-host] ${chunk.toString()}`);
      });
    }

    child.once('exit', (code, signal) => {
      if (!settled) {
        settled = true;
        clearTimeout(timeout);
        reject(new Error(`agistack-host exited before ready (code=${code}, signal=${signal})`));
        return;
      }
      if (!hostStopping && !appQuitting) {
        hostProcess = null;
        dialog.showErrorBox(
          'AGI Stack Host Stopped',
          `The local AGI Stack runtime exited unexpectedly (code=${code}, signal=${signal}). Please restart the application.`,
        );
        app.quit();
      }
    });

    if (!child.stdout) {
      settled = true;
      clearTimeout(timeout);
      reject(new Error('agistack-host stdout pipe unavailable'));
      return;
    }

    const rl = readline.createInterface({ input: child.stdout });
    rl.on('line', (line: string) => {
      if (settled) return;
      try {
        const parsed = JSON.parse(line) as Partial<HostHandshake>;
        if (parsed.ready === true && typeof parsed.url === 'string' && typeof parsed.port === 'number') {
          settled = true;
          clearTimeout(timeout);
          rl.close();
          resolve({
            ready: true,
            profile: parsed.profile ?? 'desktop',
            port: parsed.port,
            url: parsed.url,
          });
        }
      } catch {
        // Ignore non-JSON log lines before handshake
      }
    });
  });
}

function stopHost(): Promise<void> {
  const child = hostProcess;
  hostProcess = null;
  hostStopping = true;
  if (!child || !isProcessAlive(child)) {
    return Promise.resolve();
  }
  return new Promise<void>((resolve) => {
    let finished = false;
    const done = (): void => {
      if (finished) return;
      finished = true;
      clearTimeout(forceKillTimer);
      resolve();
    };
    child.once('exit', done);
    const forceKillTimer = setTimeout(() => {
      if (isProcessAlive(child)) {
        try {
          child.kill('SIGKILL');
        } catch {
          // Process already terminated
        }
      }
      done();
    }, 3_000);
    forceKillTimer.unref();
    try {
      child.kill('SIGTERM');
    } catch {
      done();
    }
  });
}

function attachIpcSecretInjector(
  port: number,
  ipcSecret: string,
  trustedOrigins: Set<string>,
): void {
  const urls = [`http://127.0.0.1:${port}/*`, `ws://127.0.0.1:${port}/*`];
  session.defaultSession.webRequest.onBeforeSendHeaders({ urls }, (details, callback) => {
    const win = mainWindow;
    const isMainWebContents =
      Boolean(win && !win.isDestroyed()) && details.webContentsId === win!.webContents.id;
    const isTopLevelFrame =
      details.resourceType !== 'subFrame' &&
      (details.frame
        ? details.frame.top === details.frame
        : details.resourceType === 'mainFrame');
    const frameOrigin = details.frame?.origin ?? '';
    const originOk =
      details.resourceType === 'mainFrame' ||
      (frameOrigin !== '' && frameOrigin !== 'null' && trustedOrigins.has(frameOrigin));

    if (isMainWebContents && isTopLevelFrame && originOk) {
      callback({
        requestHeaders: {
          ...details.requestHeaders,
          'X-AgiStack-IPC-Secret': ipcSecret,
        },
      });
      return;
    }

    callback({ requestHeaders: details.requestHeaders });
  });
}

function createWindow(handshake: HostHandshake, trustedOrigins: Set<string>): void {
  const win = new BrowserWindow({
    width: 1360,
    height: 860,
    minWidth: 960,
    minHeight: 620,
    title: 'AGI Stack',
    backgroundColor: '#212121',
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow = win;
  const targetUrl = process.env.AGISTACK_WEB_DEV_URL || handshake.url;
  void win.loadURL(targetUrl);

  win.webContents.on('will-navigate', (event, navigationUrl) => {
    try {
      const origin = new URL(navigationUrl).origin;
      if (!trustedOrigins.has(origin)) {
        event.preventDefault();
      }
    } catch {
      event.preventDefault();
    }
  });

  win.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://') || url.startsWith('http://')) {
      void shell.openExternal(url);
    }
    return { action: 'deny' };
  });

  win.on('closed', () => {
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

async function pickWorkspaceFolders(): Promise<string[]> {
  const opts = {
    title: 'Add Folder(s) to AGI Stack Workspace',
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
            void pickWorkspaceFolder().then((chosen) => {
              if (chosen && mainWindow && !mainWindow.isDestroyed()) {
                mainWindow.webContents.send('desktop:workspace-picked', chosen);
              }
            });
          },
        },
        {
          label: isZh ? '向工作区添加文件夹...' : 'Add Folder to Workspace...',
          accelerator: 'CmdOrCtrl+Shift+O',
          click: () => {
            void pickWorkspaceFolders().then((chosen) => {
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

ipcMain.handle('desktop:get-info', (event): DesktopInfo => {
  assertTrustedSender(event);
  return {
    platform: process.platform,
    appVersion: app.getVersion(),
    hostUrl: activeHandshake?.url ?? '',
    profile: activeHandshake?.profile ?? 'desktop',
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

ipcMain.handle('desktop:reveal-path', (event, rawPath: unknown): boolean => {
  assertTrustedSender(event);
  if (typeof rawPath !== 'string' || rawPath.trim().length === 0 || !fs.existsSync(rawPath)) {
    return false;
  }
  shell.showItemInFolder(rawPath);
  return true;
});

ipcMain.handle(
  'desktop:open-in-app',
  async (event, rawPath: unknown, _appName: unknown): Promise<boolean> => {
    assertTrustedSender(event);
    if (typeof rawPath !== 'string' || rawPath.trim().length === 0 || !fs.existsSync(rawPath)) {
      return false;
    }
    const trimmed = rawPath.trim();
    const ext = path.extname(trimmed).toLowerCase();
    if (BLOCKED_OPEN_EXTENSIONS.has(ext)) {
      return false;
    }
    const err = await shell.openPath(trimmed);
    return err === '';
  },
);

ipcMain.handle('desktop:open-external', async (event, rawUrl: unknown) => {
  assertTrustedSender(event);
  if (typeof rawUrl !== 'string') {
    return false;
  }
  if (!rawUrl.startsWith('https://') && !rawUrl.startsWith('http://')) {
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
    try {
      const ipcSecret = crypto.randomBytes(32).toString('hex');
      const handshake = await spawnHost(ipcSecret);
      activeHandshake = handshake;
      const trustedOrigins = buildTrustedOrigins(handshake.url);
      attachIpcSecretInjector(handshake.port, ipcSecret, trustedOrigins);
      installAppMenu();
      createWindow(handshake, trustedOrigins);

      app.on('activate', () => {
        if (mainWindow) {
          mainWindow.focus();
        } else if (BrowserWindow.getAllWindows().length === 0 && activeHandshake) {
          createWindow(activeHandshake, buildTrustedOrigins(activeHandshake.url));
        }
      });
    } catch (err) {
      process.stderr.write(`[agistack-desktop] startup failed: ${String(err)}\n`);
      dialog.showErrorBox('AGI Stack Startup Failed', String(err));
      await stopHost();
      app.exit(1);
    }
  });
}

app.on('before-quit', (event) => {
  if (appQuitting) return;
  if (hostProcess && isProcessAlive(hostProcess)) {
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
