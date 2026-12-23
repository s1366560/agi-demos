import path from 'node:path';
import {
  ApprovalWindowController,
  createElectronApprovalController,
  type ConsentRequestInput,
} from './approvalWindow';
import {
  createElectronOverlayController,
  OverlayWindowController,
} from './overlayWindow';
import {
  assertFloatingBarIpcSender,
  isSafeExternalUrl,
  type IpcSenderEventLike,
  type MainWindowLike,
} from './securityGuards';
import {
  startSurfaceBridge,
  type SurfaceBridgeServer,
  type SurfaceLeaseTag,
} from './surfaceBridge';
import {
  attachCaptureWindowToBridge,
  createElectronCaptureWindowController,
} from './captureWindow';
import {
  attachIsolatedBrowserToBridge,
  createElectronIsolatedBrowserController,
  type IsolatedBrowserController,
} from './isolatedBrowser';
import { buildElectronCaptureInspectionHandlers } from './surfaceCaptureHandlers';
import {
  createElectronTrayAndHotkeysController,
  type HotkeyBindingInput,
  type TrayAndHotkeysController,
} from './trayAndHotkeys';

const SAFE_SEGMENT_RE = /^[A-Za-z0-9._-]+$/;

export interface ValidatedSurfaceRoute {
  readonly pluginId: string;
  readonly viewId: string;
  readonly hash: string;
}

export function validateSurfaceRoute(
  rawRoute: unknown,
  expectedPluginId: string,
): ValidatedSurfaceRoute | null {
  if (typeof rawRoute !== 'string') return null;
  const trimmed = rawRoute.trim();
  const normalized = trimmed.startsWith('#') ? trimmed.slice(1) : trimmed;
  const match = /^\/surface\/([^/?#]+)\/([^/?#]+)$/.exec(normalized);
  if (!match) return null;
  let pluginId: string;
  let viewId: string;
  try {
    pluginId = decodeURIComponent(match[1]);
    viewId = decodeURIComponent(match[2]);
  } catch {
    return null;
  }
  if (
    pluginId !== expectedPluginId ||
    !SAFE_SEGMENT_RE.test(pluginId) ||
    !SAFE_SEGMENT_RE.test(viewId) ||
    pluginId === '.' ||
    pluginId === '..' ||
    viewId === '.' ||
    viewId === '..'
  ) {
    return null;
  }
  return {
    pluginId,
    viewId,
    hash: `#/surface/${encodeURIComponent(pluginId)}/${encodeURIComponent(viewId)}`,
  };
}

export function isAllowedFloatingBarNavigationUrl(
  rawUrl: string,
  trustedOrigins: ReadonlySet<string>,
  activePluginId: string | null,
): boolean {
  if (!activePluginId) return false;
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }
  if (parsed.origin === 'null' || !trustedOrigins.has(parsed.origin)) {
    return false;
  }
  if (parsed.pathname !== '/' && parsed.pathname !== '') {
    return false;
  }
  if (parsed.search !== '') {
    return false;
  }
  return validateSurfaceRoute(parsed.hash, activePluginId) !== null;
}

export interface FloatingBarIpcTarget {
  resize(width: number, height: number): unknown;
  hide(): unknown;
}

export interface FloatingBarIpcMainLike {
  handle(
    channel: string,
    listener: (event: IpcSenderEventLike, ...args: unknown[]) => unknown,
  ): void;
  removeHandler?(channel: string): void;
}

// Exposes strictly the 3 non-privileged floating bar channels pinned to floatingBarWindow.
export function bindFloatingBarIpc(
  ipcMain: FloatingBarIpcMainLike,
  getBarWindowLike: () => MainWindowLike | null,
  getTrustedOrigins: () => ReadonlySet<string>,
  controller: FloatingBarIpcTarget,
  onFocusMain: () => void,
): () => void {
  const verify = (event: IpcSenderEventLike): void => {
    assertFloatingBarIpcSender(event, getBarWindowLike(), getTrustedOrigins());
  };

  ipcMain.handle('surface:bar-resize', (event, rawDims) => {
    verify(event);
    if (!rawDims || typeof rawDims !== 'object') return false;
    const { width, height } = rawDims as { width?: unknown; height?: unknown };
    if (
      typeof width !== 'number' ||
      !Number.isFinite(width) ||
      typeof height !== 'number' ||
      !Number.isFinite(height)
    ) {
      return false;
    }
    controller.resize(width, height);
    return true;
  });

  ipcMain.handle('surface:bar-hide', (event) => {
    verify(event);
    controller.hide();
    return true;
  });

  ipcMain.handle('surface:focus-main', (event) => {
    verify(event);
    onFocusMain();
    return true;
  });

  return () => {
    ipcMain.removeHandler?.('surface:bar-resize');
    ipcMain.removeHandler?.('surface:bar-hide');
    ipcMain.removeHandler?.('surface:focus-main');
  };
}

export interface FloatingBarWindowLike {
  readonly webContentsId: number;
  readonly mainFrame: IpcSenderEventLike['senderFrame'];
  loadURL(url: string): Promise<void>;
  setBounds(bounds: { x?: number; y?: number; width: number; height: number }): void;
  show(): void;
  showInactive(): void;
  hide(): void;
  isVisible(): boolean;
  isDestroyed(): boolean;
  destroy(): void;
}

export interface FloatingBarControllerDeps {
  readonly getBaseUrl: () => string | null;
  readonly getTrustedOrigins?: () => ReadonlySet<string>;
  readonly getWorkArea: () => { x: number; y: number; width: number; height: number };
  readonly createWindow: (opts: {
    width: number;
    height: number;
    x: number;
    y: number;
    preloadPath: string;
    onFocus: () => void;
    onClosed: () => void;
  }) => FloatingBarWindowLike;
  readonly onBarFocus: () => void;
  readonly preloadPath?: string;
}

export class FloatingBarController implements FloatingBarIpcTarget {
  private readonly deps: FloatingBarControllerDeps;
  private readonly preloadPath: string;
  private win: FloatingBarWindowLike | null = null;
  private owner: SurfaceLeaseTag | null = null;
  private currentRoute: string | null = null;
  private openSeq = 0;
  private width = 640;
  private height = 76;
  private parked = false;

  constructor(deps: FloatingBarControllerDeps) {
    this.deps = deps;
    this.preloadPath = deps.preloadPath ?? path.join(__dirname, 'barPreload.js');
  }

  get activePluginId(): string | null {
    return this.owner?.plugin_id ?? null;
  }

  get activeRouteUrl(): string | null {
    return this.currentRoute;
  }

  getMainWindowLike(): MainWindowLike | null {
    if (!this.win) return null;
    const destroyed = this.win.isDestroyed();
    return {
      destroyed,
      webContentsId: destroyed ? -1 : this.win.webContentsId,
      mainFrame: destroyed ? null : this.win.mainFrame,
    };
  }

  private assertOwner(owner?: { plugin_id: string; generation?: number }): void {
    if (!owner || !this.owner) return;
    if (this.owner.plugin_id !== owner.plugin_id) {
      throw new Error('Floating bar owned by a different plugin');
    }
    if (owner.generation !== undefined && this.owner.generation !== owner.generation) {
      throw new Error('Floating bar owned by a different plugin generation');
    }
  }

  async open(
    params: { route?: unknown; width?: unknown; height?: unknown; focus?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<{ ok: boolean; route: string; width: number; height: number }> {
    const baseUrl = this.deps.getBaseUrl();
    if (!baseUrl) {
      throw new Error('Desktop host URL unavailable');
    }
    const fallbackRoute = `#/surface/${encodeURIComponent(lease.plugin_id)}/bar`;
    const validated = validateSurfaceRoute(params.route ?? fallbackRoute, lease.plugin_id);
    if (!validated) {
      throw new Error('Invalid or unauthorized surface route for plugin');
    }

    const width = clampInt(params.width, 240, 1200, this.width);
    const height = clampInt(params.height, 48, 720, this.height);
    this.width = width;
    this.height = height;
    this.parked = false;
    this.owner = lease;

    const area = this.deps.getWorkArea();
    const x = Math.round(area.x + (area.width - width) / 2);
    const y = Math.round(area.y + area.height - height - 48);

    if (!this.win || this.win.isDestroyed()) {
      this.win = this.deps.createWindow({
        width,
        height,
        x,
        y,
        preloadPath: this.preloadPath,
        onFocus: () => this.deps.onBarFocus(),
        onClosed: () => {
          this.openSeq += 1;
          this.win = null;
          this.owner = null;
          this.currentRoute = null;
          this.parked = false;
        },
      });
    } else {
      this.win.setBounds({ x, y, width, height });
    }

    const targetWin = this.win;
    const seq = ++this.openSeq;
    const targetUrl = `${baseUrl.replace(/\/$/, '')}/${validated.hash}`;
    if (this.currentRoute !== targetUrl) {
      // Clear previous plugin's route before loading so mid-flight navigation errors cannot reload a stale route.
      this.currentRoute = null;
      await targetWin.loadURL(targetUrl);
      if (
        this.openSeq !== seq ||
        this.win !== targetWin ||
        targetWin.isDestroyed() ||
        this.owner !== lease
      ) {
        return { ok: false, route: validated.hash, width, height };
      }
      this.currentRoute = targetUrl;
    }

    if (this.win !== targetWin || targetWin.isDestroyed()) {
      return { ok: false, route: validated.hash, width, height };
    }
    if (params.focus === false) {
      targetWin.showInactive();
    } else {
      targetWin.show();
    }
    return { ok: true, route: validated.hash, width, height };
  }

  resize(
    width: number,
    height: number,
    owner?: { plugin_id: string; generation?: number },
  ): { ok: true; width: number; height: number } {
    this.assertOwner(owner);
    if (
      typeof width !== 'number' ||
      !Number.isFinite(width) ||
      typeof height !== 'number' ||
      !Number.isFinite(height)
    ) {
      throw new Error('Invalid floating bar dimensions');
    }
    this.width = clampInt(width, 240, 1200, this.width);
    this.height = clampInt(height, 48, 720, this.height);
    if (this.win && !this.win.isDestroyed()) {
      const area = this.deps.getWorkArea();
      const x = Math.round(area.x + (area.width - this.width) / 2);
      const y = Math.round(area.y + area.height - this.height - 48);
      this.win.setBounds({ x, y, width: this.width, height: this.height });
    }
    return { ok: true, width: this.width, height: this.height };
  }

  park(owner?: { plugin_id: string; generation?: number }): { ok: true; parked: boolean } {
    this.assertOwner(owner);
    this.parked = true;
    if (this.win && !this.win.isDestroyed()) {
      const area = this.deps.getWorkArea();
      const parkedW = 280;
      const parkedH = 52;
      this.win.setBounds({
        x: Math.round(area.x + area.width - parkedW - 24),
        y: Math.round(area.y + area.height - parkedH - 24),
        width: parkedW,
        height: parkedH,
      });
      this.win.showInactive();
    }
    return { ok: true, parked: true };
  }

  hide(): { ok: true } {
    if (this.win && !this.win.isDestroyed()) {
      this.win.hide();
    }
    return { ok: true };
  }

  close(owner?: { plugin_id: string; generation?: number }): { ok: true } {
    if (owner && this.owner) {
      if (this.owner.plugin_id !== owner.plugin_id) return { ok: true };
      if (owner.generation !== undefined && this.owner.generation !== owner.generation) {
        return { ok: true };
      }
    }
    this.destroy();
    return { ok: true };
  }

  handleUnauthorizedNavigation(trustedOrigins?: ReadonlySet<string>): void {
    const win = this.win;
    const expectedUrl = this.currentRoute;
    if (!win || win.isDestroyed()) return;
    const origins = trustedOrigins ?? this.deps.getTrustedOrigins?.();
    const canReloadExpected =
      expectedUrl !== null &&
      this.activePluginId !== null &&
      (origins
        ? isAllowedFloatingBarNavigationUrl(expectedUrl, origins, this.activePluginId)
        : (() => {
            try {
              const parsed = new URL(expectedUrl);
              return (
                (parsed.pathname === '/' || parsed.pathname === '') &&
                parsed.search === '' &&
                validateSurfaceRoute(parsed.hash, this.activePluginId) !== null
              );
            } catch {
              return false;
            }
          })());
    if (canReloadExpected && expectedUrl) {
      void win.loadURL(expectedUrl).catch(() => this.destroy());
    } else {
      this.destroy();
    }
  }

  handleDidNavigateInPage(
    navigationUrl: string,
    isMainFrame: boolean,
    trustedOrigins?: ReadonlySet<string>,
  ): boolean {
    if (!isMainFrame) {
      return false;
    }
    const origins = trustedOrigins ?? this.deps.getTrustedOrigins?.();
    if (
      !origins ||
      !isAllowedFloatingBarNavigationUrl(navigationUrl, origins, this.activePluginId)
    ) {
      this.handleUnauthorizedNavigation(origins);
      return false;
    }
    return true;
  }

  queryState(): {
    open: boolean;
    visible: boolean;
    parked: boolean;
    route: string | null;
    width: number;
    height: number;
  } {
    const alive = this.win !== null && !this.win.isDestroyed();
    return {
      open: alive,
      visible: alive && Boolean(this.win?.isVisible()),
      parked: this.parked,
      route: this.currentRoute,
      width: this.width,
      height: this.height,
    };
  }

  releaseGeneration(pluginId: string, generation: number): void {
    this.close({ plugin_id: pluginId, generation });
  }

  revokePlugin(pluginId: string): void {
    this.close({ plugin_id: pluginId });
  }

  destroy(): void {
    this.openSeq += 1;
    this.owner = null;
    this.currentRoute = null;
    this.parked = false;
    if (this.win && !this.win.isDestroyed()) {
      try {
        this.win.destroy();
      } catch {
        // Ignore already-destroyed window errors
      }
    }
    this.win = null;
  }
}

function clampInt(raw: unknown, min: number, max: number, fallback: number): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return fallback;
  return Math.max(min, Math.min(max, Math.round(raw)));
}

export interface DesktopSurfaceRuntime {
  readonly port: number;
  readonly token: string;
  readonly bridge: SurfaceBridgeServer;
  getFloatingBarWindowLike(): MainWindowLike | null;
  hasActiveTray(): boolean;
  close(): Promise<void>;
}

export interface StartDesktopSurfaceRuntimeDeps {
  readonly getBaseUrl: () => string | null;
  readonly getTrustedOrigins: () => ReadonlySet<string>;
  readonly focusMainWindow: () => void;
  readonly openSettingsInMain: () => void;
  readonly quitApp: () => void;
  readonly startBridgeFn?: typeof startSurfaceBridge;
  readonly electronMod?: typeof import('electron');
}

export async function startDesktopSurfaceRuntime(
  deps: StartDesktopSurfaceRuntimeDeps,
): Promise<DesktopSurfaceRuntime> {
  // Lazy-load electron so pure-Node DI tests never execute require('electron').
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const electronMod = deps.electronMod ?? (require('electron') as typeof import('electron'));
  const { BrowserWindow, ipcMain, screen, shell } = electronMod;

  let bridgeRef: SurfaceBridgeServer | null = null;
  let isolatedBrowserRef: IsolatedBrowserController | null = null;
  let unbindBarIpc: (() => void) | null = null;
  const emitEpochBump = (reason: string, extra?: Record<string, unknown>): void => {
    isolatedBrowserRef?.markAllDirty();
    bridgeRef?.emitEpochBump(reason, extra);
  };

  const overlay: OverlayWindowController = createElectronOverlayController(electronMod);
  const approval: ApprovalWindowController = createElectronApprovalController(electronMod);
  const captureWindow = createElectronCaptureWindowController(electronMod, {
    onRecordingCompleted: (info) => {
      bridgeRef?.emitEvent('capture.record_completed', info);
    },
  });
  const floatingBar = new FloatingBarController({
    getBaseUrl: deps.getBaseUrl,
    getTrustedOrigins: deps.getTrustedOrigins,
    getWorkArea: () => screen.getPrimaryDisplay().workArea,
    onBarFocus: () => emitEpochBump('bar_focus'),
    createWindow: (opts) => {
      const win = new BrowserWindow({
        width: opts.width,
        height: opts.height,
        x: opts.x,
        y: opts.y,
        frame: false,
        transparent: true,
        alwaysOnTop: true,
        resizable: false,
        skipTaskbar: true,
        hasShadow: true,
        show: false,
        webPreferences: {
          preload: opts.preloadPath,
          contextIsolation: true,
          nodeIntegration: false,
          sandbox: true,
        },
      });
      win.on('focus', opts.onFocus);
      win.on('closed', opts.onClosed);
      win.webContents.on('will-navigate', (event, navigationUrl) => {
        if (
          !isAllowedFloatingBarNavigationUrl(
            navigationUrl,
            deps.getTrustedOrigins(),
            floatingBar.activePluginId,
          )
        ) {
          event.preventDefault();
        }
      });
      win.webContents.on('did-navigate-in-page', (_event, navigationUrl, isMainFrame) => {
        floatingBar.handleDidNavigateInPage(navigationUrl, isMainFrame, deps.getTrustedOrigins());
      });
      win.webContents.setWindowOpenHandler(({ url }) => {
        if (isSafeExternalUrl(url)) {
          void shell.openExternal(url);
        }
        return { action: 'deny' };
      });
      return {
        get webContentsId() {
          return win.isDestroyed() ? -1 : win.webContents.id;
        },
        get mainFrame() {
          return win.isDestroyed() ? null : win.webContents.mainFrame;
        },
        loadURL: (url) => win.loadURL(url),
        setBounds: (bounds) => win.setBounds(bounds),
        show: () => win.show(),
        showInactive: () => win.showInactive(),
        hide: () => win.hide(),
        isVisible: () => win.isVisible(),
        isDestroyed: () => win.isDestroyed(),
        destroy: () => win.destroy(),
      };
    },
  });

  const isolatedBrowser = createElectronIsolatedBrowserController(electronMod, {
    getBaseUrl: deps.getBaseUrl,
    getTrustedOrigins: deps.getTrustedOrigins,
    getBridgePort: () => bridgeRef?.port ?? null,
  });
  isolatedBrowserRef = isolatedBrowser;

  const trayAndHotkeys: TrayAndHotkeysController = createElectronTrayAndHotkeysController(
    electronMod,
    {
      onEpochBump: emitEpochBump,
      onHotkeyTriggered: (lease, binding) => {
        bridgeRef?.emitEvent('surface.hotkey_triggered', {
          plugin_id: lease.plugin_id,
          generation: lease.generation,
          lease_id: lease.lease_id,
          id: binding.id,
          accelerator: binding.accelerator,
        });
      },
      onAsk: (lease) => {
        bridgeRef?.emitEvent('surface.tray_ask', {
          plugin_id: lease.plugin_id,
          generation: lease.generation,
          lease_id: lease.lease_id,
          timestamp_ms: Date.now(),
        });
      },
      onStop: () => {
        approval.destroy();
        overlay.destroy();
        void isolatedBrowser.destroy();
        void captureWindow.destroy();
      },
      onSettings: () => deps.openSettingsInMain(),
      onQuit: () => deps.quitApp(),
    },
  );

  const destroyAuxiliaryResources = (): void => {
    floatingBar.destroy();
    overlay.destroy();
    approval.destroy();
    trayAndHotkeys.destroy();
  };

  let bridge: SurfaceBridgeServer;
  try {
    const startFn = deps.startBridgeFn ?? startSurfaceBridge;
    bridge = await startFn({
      handlers: {
        'surface.open_floating_bar': (params, ctx) => floatingBar.open(params, ctx.lease),
        'surface.close_floating_bar': (_params, ctx) => floatingBar.close(ctx.lease),
        'surface.resize_floating_bar': (params, ctx) => {
          if (
            typeof params.width !== 'number' ||
            !Number.isFinite(params.width) ||
            typeof params.height !== 'number' ||
            !Number.isFinite(params.height)
          ) {
            throw new Error('Invalid floating bar dimensions');
          }
          return floatingBar.resize(params.width, params.height, ctx.lease);
        },
        'surface.park_floating_bar': (_params, ctx) => floatingBar.park(ctx.lease),
        'surface.overlay_mark': (params, ctx) => overlay.mark(params, ctx.lease),
        'surface.overlay_clear': (params, ctx) => {
          overlay.clear(typeof params.mark_id === 'string' ? params.mark_id : undefined, ctx.lease);
          return { ok: true };
        },
        'surface.bind_hotkeys': (params, ctx) =>
          trayAndHotkeys.bindHotkeys(ctx.lease, (params.bindings as HotkeyBindingInput[]) ?? []),
        'surface.unbind_hotkeys': (params, ctx) =>
          trayAndHotkeys.unbindHotkeys(
            ctx.lease,
            Array.isArray(params.ids) ? (params.ids as string[]) : undefined,
          ),
        'surface.set_tray_status': (params, ctx) =>
          trayAndHotkeys.setTrayStatus(ctx.lease, {
            status: String(params.status ?? 'idle'),
            tooltip: typeof params.tooltip === 'string' ? params.tooltip : undefined,
          }),
        'surface.set_login_item': (params) => trayAndHotkeys.setLoginItem(Boolean(params.enabled)),
        'surface.query_state': () => ({
          floating_bar: floatingBar.queryState(),
          overlay_marks: overlay.activeMarkCount,
          consent_active: approval.hasActivePrompt(),
          recording_active: captureWindow.isRecording(),
          audio_streaming: captureWindow.isAudioStreaming(),
          audio_playing: captureWindow.isAudioPlaying(),
          ...trayAndHotkeys.queryState(),
        }),
        'consent.request': (params, ctx) =>
          approval.request(params as unknown as ConsentRequestInput, ctx.lease),
        'consent.cancel': (params, ctx) => ({
          cancelled: approval.cancel(
            typeof params.request_id === 'string' ? params.request_id : undefined,
            ctx.lease,
          ),
        }),
        ...buildElectronCaptureInspectionHandlers(electronMod, overlay),
      },
      lifecycleHandlers: {
        releaseGeneration: (pluginId, generation) => {
          floatingBar.releaseGeneration(pluginId, generation);
          overlay.releaseGeneration(pluginId, generation);
          approval.releaseGeneration(pluginId, generation);
          trayAndHotkeys.releaseGeneration(pluginId, generation);
          return { ok: true };
        },
        revokePlugin: (pluginId) => {
          floatingBar.revokePlugin(pluginId);
          overlay.revokePlugin(pluginId);
          approval.revokePlugin(pluginId);
          trayAndHotkeys.revokePlugin(pluginId);
          return { ok: true };
        },
      },
      onTeardown: destroyAuxiliaryResources,
    });

    bridgeRef = bridge;
    attachIsolatedBrowserToBridge(bridge, isolatedBrowser);
    attachCaptureWindowToBridge(bridge, captureWindow);
    unbindBarIpc = bindFloatingBarIpc(
      ipcMain,
      () => floatingBar.getMainWindowLike(),
      deps.getTrustedOrigins,
      floatingBar,
      () => {
        emitEpochBump('bar_focus', { action: 'focus_main' });
        deps.focusMainWindow();
      },
    );
  } catch (err) {
    unbindBarIpc?.();
    approval.dispose();
    captureWindow.dispose();
    destroyAuxiliaryResources();
    await Promise.allSettled([
      isolatedBrowser.destroy(),
      captureWindow.destroy(),
      ...(bridgeRef ? [bridgeRef.close()] : []),
    ]);
    throw err;
  }

  let closed = false;
  return {
    port: bridge.port,
    token: bridge.token,
    bridge,
    getFloatingBarWindowLike: () => floatingBar.getMainWindowLike(),
    hasActiveTray: () => trayAndHotkeys.hasActiveTray(),
    close: async () => {
      if (closed) return;
      closed = true;
      unbindBarIpc?.();
      approval.dispose();
      captureWindow.dispose();
      destroyAuxiliaryResources();
      await Promise.allSettled([isolatedBrowser.destroy(), captureWindow.destroy()]);
      await bridge.close();
    },
  };
}

export class SurfaceRuntimeSlot {
  private active: DesktopSurfaceRuntime | null = null;
  private pendingClose: Promise<void> | null = null;
  private token = '';

  get current(): DesktopSurfaceRuntime | null { return this.active; }
  get currentToken(): string { return this.token; }
  get hasPendingWork(): boolean { return this.active !== null || this.pendingClose !== null; }
  hasActiveTray(): boolean { return Boolean(this.active?.hasActiveTray()); }
  getFloatingBarWindowLike(): MainWindowLike | null { return this.active?.getFloatingBarWindowLike() ?? null; }
  resetToken(): void { this.token = ''; }

  set(runtime: DesktopSurfaceRuntime | null): void {
    this.active = runtime;
    this.token = runtime?.token ?? '';
  }

  close(): Promise<void> {
    const runtime = this.active;
    this.active = null;
    if (!runtime) return this.pendingClose ?? Promise.resolve();
    const prev = this.pendingClose;
    const task = Promise.all([runtime.close().catch(() => undefined), prev])
      .then(() => {})
      .finally(() => { if (this.pendingClose === task) this.pendingClose = null; });
    this.pendingClose = task;
    return task;
  }

  closeRuntime(runtime: DesktopSurfaceRuntime): Promise<void> {
    return this.active === runtime ? this.close() : runtime.close().catch(() => undefined);
  }
}
