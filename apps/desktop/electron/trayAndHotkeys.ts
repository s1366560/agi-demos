import { execFile } from 'node:child_process';
import os from 'node:os';
import path from 'node:path';
import { APPROVAL_CONFIRM_SHORTCUT } from './approvalWindow';
import type { EpochBumpReason, SurfaceLeaseTag } from './surfaceBridge';

export interface HotkeyBindingInput {
  readonly id: string;
  readonly accelerator: string;
  readonly description?: string;
}

export interface MacSymbolicHotkeyConflict {
  readonly conflict: boolean;
  readonly keyId?: string;
  readonly systemAction?: string;
}

export interface TrayMenuCallbacks {
  readonly onAsk: () => void;
  readonly onStop: () => void;
  readonly onSettings: () => void;
  readonly onQuit: () => void;
}

export interface TrayLike {
  setToolTip(tooltip: string): void;
  setContextMenu(menu: unknown): void;
  isDestroyed(): boolean;
  destroy(): void;
}

export interface GlobalShortcutLike {
  register(accelerator: string, callback: () => void): boolean;
  unregister(accelerator: string): void;
  unregisterAll(): void;
}

export interface TrayAndHotkeysDeps {
  readonly globalShortcut: GlobalShortcutLike;
  readonly createTray: (callbacks: TrayMenuCallbacks, tooltip: string) => TrayLike;
  readonly updateTrayMenu?: (tray: TrayLike, status: string, callbacks: TrayMenuCallbacks) => void;
  readonly setLoginItemSettings: (enabled: boolean) => void;
  readonly onEpochBump: (reason: EpochBumpReason, extra?: Record<string, unknown>) => void;
  readonly onHotkeyTriggered?: (lease: SurfaceLeaseTag, binding: HotkeyBindingInput) => void;
  readonly onAsk?: (lease: SurfaceLeaseTag) => void;
  readonly onStop?: () => void;
  readonly onSettings?: () => void;
  readonly onQuit?: () => void;
  readonly platform?: NodeJS.Platform;
  readonly readMacSymbolicHotkeysJson?: () => Promise<string | null>;
}

const KNOWN_MAC_SYMBOLIC_HOTKEYS: Readonly<
  Record<string, { readonly accelerator: string; readonly action: string }>
> = {
  '60': { accelerator: 'control+space', action: 'Select previous input source' },
  '64': { accelerator: 'command+space', action: 'Spotlight Search' },
  '65': { accelerator: 'command+alt+space', action: 'Finder Search Window' },
  '28': { accelerator: 'command+shift+3', action: 'Save picture of screen as file' },
  '30': { accelerator: 'command+shift+4', action: 'Save picture of selected area' },
  '184': { accelerator: 'command+shift+5', action: 'Screenshot and recording options' },
};

const SAFE_ACCELERATOR_RE = /^[A-Za-z0-9+._-]{1,64}$/;
const MODIFIER_TOKENS: ReadonlySet<string> = new Set([
  'alt',
  'altgr',
  'command',
  'control',
  'shift',
]);

export function normalizeAcceleratorKey(
  raw: string,
  platform: NodeJS.Platform = process.platform,
): string {
  const tokens = raw
    .trim()
    .toLowerCase()
    .split('+')
    .map((part) => part.trim())
    .filter((part) => part.length > 0)
    .map((token) => {
      if (token === 'commandorcontrol' || token === 'cmdorctrl') {
        return platform === 'darwin' ? 'command' : 'control';
      }
      if (token === 'cmd' || token === 'super' || token === 'meta') {
        return 'command';
      }
      if (token === 'ctrl') {
        return 'control';
      }
      if (token === 'option') {
        return 'alt';
      }
      if (token === 'esc') {
        return 'escape';
      }
      if (token === 'return') {
        return 'enter';
      }
      return token;
    });

  const modifiers: string[] = [];
  const keys: string[] = [];
  for (const token of tokens) {
    if (MODIFIER_TOKENS.has(token)) {
      if (!modifiers.includes(token)) modifiers.push(token);
    } else {
      keys.push(token);
    }
  }
  modifiers.sort();
  return [...modifiers, ...keys].join('+');
}

export function parseMacSymbolicHotkeysConflict(
  accelerator: string,
  plistJsonText: string,
): MacSymbolicHotkeyConflict {
  const normalized = normalizeAcceleratorKey(accelerator, 'darwin');
  let parsed: unknown;
  try {
    parsed = JSON.parse(plistJsonText);
  } catch {
    return { conflict: false };
  }
  if (!parsed || typeof parsed !== 'object') {
    return { conflict: false };
  }
  const table = (parsed as { AppleSymbolicHotKeys?: Record<string, { enabled?: boolean }> })
    .AppleSymbolicHotKeys;
  if (!table || typeof table !== 'object') {
    return { conflict: false };
  }
  for (const [keyId, meta] of Object.entries(KNOWN_MAC_SYMBOLIC_HOTKEYS)) {
    if (
      normalizeAcceleratorKey(meta.accelerator, 'darwin') === normalized &&
      table[keyId]?.enabled === true
    ) {
      return { conflict: true, keyId, systemAction: meta.action };
    }
  }
  return { conflict: false };
}

function readMacSymbolicHotkeysDefault(): Promise<string | null> {
  if (process.platform !== 'darwin') {
    return Promise.resolve(null);
  }
  const plistPath = path.join(os.homedir(), 'Library', 'Preferences', 'com.apple.symbolichotkeys.plist');
  return new Promise((resolve) => {
    execFile('plutil', ['-convert', 'json', '-o', '-', plistPath], { timeout: 1_500 }, (err, stdout) => {
      if (err || !stdout) {
        resolve(null);
        return;
      }
      resolve(stdout);
    });
  });
}

export async function checkMacSymbolicHotkeyConflict(
  accelerator: string,
  opts?: { platform?: NodeJS.Platform; readJson?: () => Promise<string | null> },
): Promise<MacSymbolicHotkeyConflict> {
  const platform = opts?.platform ?? process.platform;
  if (platform !== 'darwin') {
    return { conflict: false };
  }
  const json = await (opts?.readJson ?? readMacSymbolicHotkeysDefault)();
  if (!json) {
    return { conflict: false };
  }
  return parseMacSymbolicHotkeysConflict(accelerator, json);
}

interface RegisteredHotkey {
  readonly id: string;
  readonly accelerator: string;
  readonly normalizedKey: string;
  readonly description?: string;
  readonly lease: SurfaceLeaseTag;
}

export class TrayAndHotkeysController {
  private readonly deps: TrayAndHotkeysDeps;
  private readonly platform: NodeJS.Platform;
  private readonly bindings = new Map<string, RegisteredHotkey>();
  private readonly pluginEpochs = new Map<string, number>();
  private lifecycleEpoch = 0;
  private tray: TrayLike | null = null;
  private trayOwner: SurfaceLeaseTag | null = null;
  private trayStatus = 'idle';
  private loginItemEnabled = false;

  constructor(deps: TrayAndHotkeysDeps) {
    this.deps = deps;
    this.platform = deps.platform ?? process.platform;
  }

  private bumpPluginEpoch(pluginId: string): void {
    this.pluginEpochs.set(pluginId, (this.pluginEpochs.get(pluginId) ?? 0) + 1);
  }

  hasActiveTray(): boolean {
    return this.tray !== null && !this.tray.isDestroyed();
  }

  async bindHotkeys(
    lease: SurfaceLeaseTag,
    bindings: readonly HotkeyBindingInput[],
  ): Promise<{
    ok: boolean;
    bound: Array<{ id: string; accelerator: string; registered: boolean; conflict?: MacSymbolicHotkeyConflict }>;
  }> {
    if (!Array.isArray(bindings) || bindings.length > 32) {
      throw new Error('Invalid hotkey bindings array');
    }

    const startLifecycleEpoch = this.lifecycleEpoch;
    const startPluginEpoch = this.pluginEpochs.get(lease.plugin_id) ?? 0;
    const reservedApprovalKey = normalizeAcceleratorKey(APPROVAL_CONFIRM_SHORTCUT, this.platform);

    // Pre-validate all bindings before touching globalShortcut state.
    const prepared = bindings.map((binding) => {
      if (
        !binding ||
        typeof binding.id !== 'string' ||
        binding.id.trim().length === 0 ||
        typeof binding.accelerator !== 'string' ||
        !SAFE_ACCELERATOR_RE.test(binding.accelerator.trim())
      ) {
        throw new Error('Invalid hotkey binding descriptor');
      }
      const id = binding.id.trim();
      const accelerator = binding.accelerator.trim();
      const normalizedKey = normalizeAcceleratorKey(accelerator, this.platform);
      if (normalizedKey === reservedApprovalKey) {
        throw new Error('Cannot bind reserved host consent confirmation shortcut');
      }
      return { id, accelerator, normalizedKey, description: binding.description };
    });

    const results: Array<{
      id: string;
      accelerator: string;
      registered: boolean;
      conflict?: MacSymbolicHotkeyConflict;
    }> = [];

    for (const item of prepared) {
      const conflict = await checkMacSymbolicHotkeyConflict(item.accelerator, {
        platform: this.platform,
        readJson: this.deps.readMacSymbolicHotkeysJson,
      });

      if (
        this.lifecycleEpoch !== startLifecycleEpoch ||
        (this.pluginEpochs.get(lease.plugin_id) ?? 0) !== startPluginEpoch
      ) {
        return { ok: false, bound: results };
      }

      const key = `${lease.plugin_id}:${item.id}`;
      for (const [existingKey, existing] of this.bindings.entries()) {
        if (existingKey !== key && existing.normalizedKey === item.normalizedKey) {
          throw new Error(`Accelerator '${item.accelerator}' is already bound by another owner`);
        }
      }

      const existing = this.bindings.get(key);
      if (existing) {
        this.deps.globalShortcut.unregister(existing.accelerator);
        this.bindings.delete(key);
      }

      const isEscape = item.normalizedKey === 'escape';
      const registered = this.deps.globalShortcut.register(item.accelerator, () => {
        if (isEscape) {
          this.deps.onEpochBump('escape_hotkey', {
            plugin_id: lease.plugin_id,
            binding_id: item.id,
          });
        }
        this.deps.onHotkeyTriggered?.(lease, {
          id: item.id,
          accelerator: item.accelerator,
          description: item.description,
        });
      });

      if (registered) {
        this.bindings.set(key, {
          id: item.id,
          accelerator: item.accelerator,
          normalizedKey: item.normalizedKey,
          description: item.description,
          lease,
        });
      }
      results.push({
        id: item.id,
        accelerator: item.accelerator,
        registered,
        ...(conflict.conflict ? { conflict } : {}),
      });
    }

    return { ok: results.every((r) => r.registered), bound: results };
  }

  unbindHotkeys(lease: SurfaceLeaseTag, ids?: readonly string[]): { ok: true; unbound: number } {
    this.bumpPluginEpoch(lease.plugin_id);
    const idSet = ids && ids.length > 0 ? new Set(ids) : null;
    let unbound = 0;
    for (const [key, entry] of [...this.bindings.entries()]) {
      if (entry.lease.plugin_id !== lease.plugin_id) continue;
      if (idSet && !idSet.has(entry.id)) continue;
      this.deps.globalShortcut.unregister(entry.accelerator);
      this.bindings.delete(key);
      unbound += 1;
    }
    return { ok: true, unbound };
  }

  setTrayStatus(
    lease: SurfaceLeaseTag,
    params: { status: string; tooltip?: string },
  ): { ok: true; status: string } {
    const status = typeof params.status === 'string' && params.status.trim() ? params.status.trim().slice(0, 64) : 'idle';
    const tooltip =
      typeof params.tooltip === 'string' && params.tooltip.trim()
        ? params.tooltip.trim().slice(0, 128)
        : `AGI Stack (${status})`;

    this.trayStatus = status;
    this.trayOwner = lease;

    const callbacks: TrayMenuCallbacks = {
      onAsk: () => this.deps.onAsk?.(lease),
      onStop: () => {
        this.deps.onEpochBump('tray_stop', { plugin_id: lease.plugin_id });
        this.deps.onStop?.();
      },
      onSettings: () => this.deps.onSettings?.(),
      onQuit: () => this.deps.onQuit?.(),
    };

    if (!this.tray || this.tray.isDestroyed()) {
      this.tray = this.deps.createTray(callbacks, tooltip);
    } else {
      this.tray.setToolTip(tooltip);
      this.deps.updateTrayMenu?.(this.tray, status, callbacks);
    }

    return { ok: true, status };
  }

  setLoginItem(enabled: boolean): { ok: true; enabled: boolean } {
    this.loginItemEnabled = Boolean(enabled);
    this.deps.setLoginItemSettings(this.loginItemEnabled);
    return { ok: true, enabled: this.loginItemEnabled };
  }

  queryState(): {
    tray_active: boolean;
    tray_status: string;
    login_item_enabled: boolean;
    hotkeys: Array<{ id: string; accelerator: string; plugin_id: string }>;
  } {
    return {
      tray_active: this.hasActiveTray(),
      tray_status: this.trayStatus,
      login_item_enabled: this.loginItemEnabled,
      hotkeys: [...this.bindings.values()].map((b) => ({
        id: b.id,
        accelerator: b.accelerator,
        plugin_id: b.lease.plugin_id,
      })),
    };
  }

  releaseGeneration(pluginId: string, generation: number): void {
    this.bumpPluginEpoch(pluginId);
    for (const [key, entry] of [...this.bindings.entries()]) {
      if (entry.lease.plugin_id === pluginId && entry.lease.generation === generation) {
        this.deps.globalShortcut.unregister(entry.accelerator);
        this.bindings.delete(key);
      }
    }
    if (this.trayOwner?.plugin_id === pluginId && this.trayOwner.generation === generation) {
      this.destroyTray();
    }
  }

  revokePlugin(pluginId: string): void {
    this.bumpPluginEpoch(pluginId);
    for (const [key, entry] of [...this.bindings.entries()]) {
      if (entry.lease.plugin_id === pluginId) {
        this.deps.globalShortcut.unregister(entry.accelerator);
        this.bindings.delete(key);
      }
    }
    if (this.trayOwner?.plugin_id === pluginId) {
      this.destroyTray();
    }
  }

  unregisterAll(): void {
    this.lifecycleEpoch += 1;
    this.bindings.clear();
    try {
      this.deps.globalShortcut.unregisterAll();
    } catch {
      // Ignore shortcut teardown errors
    }
  }

  destroy(): void {
    this.unregisterAll();
    this.destroyTray();
  }

  private destroyTray(): void {
    this.trayOwner = null;
    this.trayStatus = 'idle';
    if (this.tray && !this.tray.isDestroyed()) {
      try {
        this.tray.destroy();
      } catch {
        // Ignore already-destroyed tray errors
      }
    }
    this.tray = null;
  }
}

// 1x1 transparent-safe minimal PNG icon for headless/asset-free tray bootstrapping.
const FALLBACK_TRAY_PNG_DATA_URL =
  'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAQAAAC1+jfqAAAAFElEQVR42mNk+M9Qz0AEYBxVSF+FAP0gAwG8T5uLAAAAAElFTkSuQmCC';

export function createElectronTrayAndHotkeysController(
  electronMod: typeof import('electron'),
  callbacks: {
    readonly onEpochBump: (reason: EpochBumpReason, extra?: Record<string, unknown>) => void;
    readonly onHotkeyTriggered?: (lease: SurfaceLeaseTag, binding: HotkeyBindingInput) => void;
    readonly onAsk: (lease: SurfaceLeaseTag) => void;
    readonly onStop: () => void;
    readonly onSettings: () => void;
    readonly onQuit: () => void;
  },
): TrayAndHotkeysController {
  const { app, globalShortcut, Menu, nativeImage, Tray } = electronMod;

  const buildMenu = (status: string, menuCb: TrayMenuCallbacks) =>
    Menu.buildFromTemplate([
      { label: `Status: ${status}`, enabled: false },
      { type: 'separator' },
      { label: 'Ask', click: () => menuCb.onAsk() },
      { label: 'Stop', click: () => menuCb.onStop() },
      { label: 'Settings...', click: () => menuCb.onSettings() },
      { type: 'separator' },
      { label: 'Quit', click: () => menuCb.onQuit() },
    ]);

  return new TrayAndHotkeysController({
    globalShortcut,
    createTray: (menuCb, tooltip) => {
      const icon = nativeImage.createFromDataURL(FALLBACK_TRAY_PNG_DATA_URL);
      const tray = new Tray(icon);
      tray.setToolTip(tooltip);
      tray.setContextMenu(buildMenu('active', menuCb));
      return {
        setToolTip: (t) => tray.setToolTip(t),
        setContextMenu: (m) => tray.setContextMenu(m as Electron.Menu),
        isDestroyed: () => tray.isDestroyed(),
        destroy: () => tray.destroy(),
      };
    },
    updateTrayMenu: (tray, status, menuCb) => {
      tray.setContextMenu(buildMenu(status, menuCb));
    },
    setLoginItemSettings: (enabled) => {
      if (process.platform === 'darwin' || process.platform === 'win32') {
        app.setLoginItemSettings({ openAtLogin: enabled });
      }
    },
    onEpochBump: callbacks.onEpochBump,
    onHotkeyTriggered: callbacks.onHotkeyTriggered,
    onAsk: callbacks.onAsk,
    onStop: callbacks.onStop,
    onSettings: callbacks.onSettings,
    onQuit: callbacks.onQuit,
  });
}
