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
        stopHost();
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

function stopHost(): void {
  const child = hostProcess;
  hostProcess = null;
  if (!child || child.killed) {
    return;
  }
  child.kill('SIGTERM');
  setTimeout(() => {
    if (!child.killed) {
      child.kill('SIGKILL');
    }
  }, 3_000).unref();
}

function attachIpcSecretInjector(port: number, ipcSecret: string): void {
  const urls = [`http://127.0.0.1:${port}/*`, `ws://127.0.0.1:${port}/*`];
  session.defaultSession.webRequest.onBeforeSendHeaders({ urls }, (details, callback) => {
    const requestHeaders = {
      ...details.requestHeaders,
      'X-AgiStack-IPC-Secret': ipcSecret,
    };
    callback({ requestHeaders });
  });
}

function createWindow(handshake: HostHandshake): void {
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

  const targetUrl = process.env.AGISTACK_WEB_DEV_URL || handshake.url;
  void win.loadURL(targetUrl);

  win.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://') || url.startsWith('http://')) {
      void shell.openExternal(url);
    }
    return { action: 'deny' };
  });

  win.on('closed', () => {
    mainWindow = null;
  });

  mainWindow = win;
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

ipcMain.handle('desktop:get-info', (): DesktopInfo => ({
  platform: process.platform,
  appVersion: app.getVersion(),
  hostUrl: activeHandshake?.url ?? '',
  profile: activeHandshake?.profile ?? 'desktop',
}));

ipcMain.handle('desktop:pick-workspace', async (): Promise<string | null> => pickWorkspaceFolder());

ipcMain.handle('desktop:set-theme-source', (_event, rawSource: unknown): boolean => {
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

ipcMain.handle('desktop:set-locale', (_event, rawLocale: unknown): boolean => {
  if (typeof rawLocale !== 'string' || rawLocale.trim().length === 0) {
    return false;
  }
  installAppMenu(rawLocale.trim());
  return true;
});

ipcMain.handle('desktop:reveal-path', (_event, rawPath: unknown): boolean => {
  if (typeof rawPath !== 'string' || rawPath.trim().length === 0 || !fs.existsSync(rawPath)) {
    return false;
  }
  shell.showItemInFolder(rawPath);
  return true;
});

ipcMain.handle(
  'desktop:open-in-app',
  async (_event, rawPath: unknown, _appName: unknown): Promise<boolean> => {
    if (typeof rawPath !== 'string' || rawPath.trim().length === 0 || !fs.existsSync(rawPath)) {
      return false;
    }
    const err = await shell.openPath(rawPath);
    return err === '';
  },
);

ipcMain.handle('desktop:open-external', async (_event, rawUrl: unknown) => {
  if (typeof rawUrl !== 'string') {
    return false;
  }
  if (!rawUrl.startsWith('https://') && !rawUrl.startsWith('http://')) {
    return false;
  }
  await shell.openExternal(rawUrl);
  return true;
});

app.whenReady().then(async () => {
  try {
    const ipcSecret = crypto.randomBytes(32).toString('hex');
    const handshake = await spawnHost(ipcSecret);
    activeHandshake = handshake;
    attachIpcSecretInjector(handshake.port, ipcSecret);
    installAppMenu();
    createWindow(handshake);

    app.on('activate', () => {
      if (mainWindow) {
        mainWindow.focus();
      } else if (BrowserWindow.getAllWindows().length === 0 && activeHandshake) {
        createWindow(activeHandshake);
      }
    });
  } catch (err) {
    process.stderr.write(`[agistack-desktop] startup failed: ${String(err)}\n`);
    stopHost();
    app.exit(1);
  }
});

app.on('before-quit', () => {
  stopHost();
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit();
  }
});
