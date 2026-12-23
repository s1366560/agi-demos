import { randomBytes } from 'node:crypto';
import path from 'node:path';
import type { SurfaceLeaseTag } from './surfaceBridge';

export const OVERLAY_WINDOW_CSP = "default-src 'none'";
export const OVERLAY_WINDOW_CSS =
  'html,body{margin:0;padding:0;overflow:hidden;background:transparent;}canvas{display:block;}';
export const OVERLAY_PARTITION_NAME = 'agistack-overlay-isolated';

const SAFE_COLOR_RE =
  /^(?:#[0-9a-fA-F]{3,8}|rgba?\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}(?:\s*,\s*(?:0|1|0?\.\d+))?\s*\))$/;

export interface OverlayBadgeItem {
  readonly x: number;
  readonly y: number;
  readonly text: string;
  readonly color?: string;
}

export type OverlayPrimitive =
  | {
      readonly kind: 'pointer';
      readonly id: string;
      readonly x: number;
      readonly y: number;
      readonly color?: string;
      readonly duration_ms?: number;
    }
  | {
      readonly kind: 'tap';
      readonly id: string;
      readonly x: number;
      readonly y: number;
      readonly radius?: number;
      readonly color?: string;
      readonly duration_ms?: number;
    }
  | {
      readonly kind: 'badges';
      readonly id: string;
      readonly items: readonly OverlayBadgeItem[];
      readonly duration_ms?: number;
    }
  | {
      readonly kind: 'label';
      readonly id: string;
      readonly x: number;
      readonly y: number;
      readonly text: string;
      readonly color?: string;
      readonly duration_ms?: number;
    }
  | {
      readonly kind: 'box';
      readonly id: string;
      readonly x: number;
      readonly y: number;
      readonly width: number;
      readonly height: number;
      readonly label?: string;
      readonly color?: string;
      readonly duration_ms?: number;
    }
  | {
      readonly kind: 'line';
      readonly id: string;
      readonly x1: number;
      readonly y1: number;
      readonly x2: number;
      readonly y2: number;
      readonly color?: string;
      readonly stroke_width?: number;
      readonly duration_ms?: number;
    }
  | { readonly kind: 'clear'; readonly id?: string };

export interface OverlayWindowSpec {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly transparent: true;
  readonly frame: false;
  readonly focusable: false;
  readonly alwaysOnTop: true;
  readonly skipTaskbar: true;
  readonly hasShadow: false;
  readonly resizable: false;
  readonly movable: false;
  readonly show: false;
  readonly partition: string;
  readonly partitionCache: false;
  readonly csp: string;
  readonly css: string;
  readonly webPreferences: {
    readonly preload: string;
    readonly contextIsolation: true;
    readonly nodeIntegration: false;
    readonly sandbox: true;
  };
}

export interface OverlayWindowLike {
  sendCommand(command: OverlayPrimitive): void;
  setIgnoreMouseEvents(ignore: boolean, options?: { forward: boolean }): void;
  setContentProtection(enable: boolean): void;
  setOpacity(opacity: number): void;
  setBounds?(bounds: { x: number; y: number; width: number; height: number }): void;
  showInactive(): void;
  hide(): void;
  isDestroyed(): boolean;
  destroy(): void;
}

export interface OverlayControllerDeps {
  readonly createWindow: (spec: OverlayWindowSpec) => OverlayWindowLike;
  readonly getScreenBounds: () => { x: number; y: number; width: number; height: number };
  readonly platform?: NodeJS.Platform;
  readonly preloadPath?: string;
  readonly setTimeoutFn?: (fn: () => void, ms: number) => unknown;
  readonly clearTimeoutFn?: (handle: unknown) => void;
}

function finiteNumber(value: unknown, field: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new Error(`Invalid numeric overlay field '${field}'`);
  }
  return value;
}

function optionalColor(raw: unknown): string | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== 'string' || !SAFE_COLOR_RE.test(raw.trim())) {
    throw new Error('Invalid overlay color value');
  }
  return raw.trim();
}

function optionalDuration(raw: unknown): number | undefined {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw <= 0) {
    throw new Error('Invalid overlay duration_ms');
  }
  return Math.min(Math.round(raw), 60_000);
}

function safeId(raw: unknown): string {
  if (typeof raw === 'string' && raw.trim().length > 0 && raw.trim().length <= 128) {
    return raw.trim();
  }
  return `mark-${randomBytes(8).toString('hex')}`;
}

function boundedText(raw: unknown, field: string): string {
  if (typeof raw !== 'string') {
    throw new Error(`Invalid string overlay field '${field}'`);
  }
  return raw.slice(0, 200);
}

export function validateOverlayPrimitive(raw: unknown): OverlayPrimitive {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new Error('Overlay primitive must be an object');
  }
  const obj = raw as Record<string, unknown>;
  if ('html' in obj || 'script' in obj || 'innerHTML' in obj) {
    throw new Error('Raw HTML or script payloads are strictly forbidden in overlay primitives');
  }

  const rawKind = obj.kind;
  const id = safeId(obj.id ?? obj.mark_id);
  const duration_ms = optionalDuration(obj.duration_ms);
  const color = optionalColor(obj.color);

  // Support DesktopSurfaceRequest::OverlayMark payloads without an explicit visual kind.
  if (rawKind === undefined || rawKind === 'overlay_mark') {
    const x = finiteNumber(obj.x, 'x');
    const y = finiteNumber(obj.y, 'y');
    if (typeof obj.width === 'number' && typeof obj.height === 'number') {
      return {
        kind: 'box',
        id,
        x,
        y,
        width: finiteNumber(obj.width, 'width'),
        height: finiteNumber(obj.height, 'height'),
        label: typeof obj.label === 'string' ? obj.label.slice(0, 200) : undefined,
        color,
        duration_ms,
      };
    }
    if (typeof obj.label === 'string' && obj.label.length > 0) {
      return { kind: 'label', id, x, y, text: obj.label.slice(0, 200), color, duration_ms };
    }
    return { kind: 'pointer', id, x, y, color, duration_ms };
  }

  switch (rawKind) {
    case 'clear':
      return {
        kind: 'clear',
        id: typeof (obj.id ?? obj.mark_id) === 'string' ? String(obj.id ?? obj.mark_id) : undefined,
      };
    case 'pointer':
      return {
        kind: 'pointer',
        id,
        x: finiteNumber(obj.x, 'x'),
        y: finiteNumber(obj.y, 'y'),
        color,
        duration_ms,
      };
    case 'tap':
      return {
        kind: 'tap',
        id,
        x: finiteNumber(obj.x, 'x'),
        y: finiteNumber(obj.y, 'y'),
        radius: obj.radius !== undefined ? finiteNumber(obj.radius, 'radius') : undefined,
        color,
        duration_ms,
      };
    case 'label':
      return {
        kind: 'label',
        id,
        x: finiteNumber(obj.x, 'x'),
        y: finiteNumber(obj.y, 'y'),
        text: boundedText(obj.text ?? obj.label, 'text'),
        color,
        duration_ms,
      };
    case 'box':
      return {
        kind: 'box',
        id,
        x: finiteNumber(obj.x, 'x'),
        y: finiteNumber(obj.y, 'y'),
        width: finiteNumber(obj.width, 'width'),
        height: finiteNumber(obj.height, 'height'),
        label: typeof obj.label === 'string' ? obj.label.slice(0, 200) : undefined,
        color,
        duration_ms,
      };
    case 'line':
      return {
        kind: 'line',
        id,
        x1: finiteNumber(obj.x1, 'x1'),
        y1: finiteNumber(obj.y1, 'y1'),
        x2: finiteNumber(obj.x2, 'x2'),
        y2: finiteNumber(obj.y2, 'y2'),
        color,
        stroke_width:
          obj.stroke_width !== undefined ? finiteNumber(obj.stroke_width, 'stroke_width') : undefined,
        duration_ms,
      };
    case 'badges': {
      if (!Array.isArray(obj.items) || obj.items.length > 64) {
        throw new Error('Overlay badges requires an items array (max 64)');
      }
      const items: OverlayBadgeItem[] = obj.items.map((item, idx) => {
        if (!item || typeof item !== 'object') {
          throw new Error(`Invalid badge item at index ${idx}`);
        }
        const entry = item as Record<string, unknown>;
        return {
          x: finiteNumber(entry.x, 'items[].x'),
          y: finiteNumber(entry.y, 'items[].y'),
          text: boundedText(entry.text, 'items[].text'),
          color: optionalColor(entry.color),
        };
      });
      return { kind: 'badges', id, items, duration_ms };
    }
    default:
      throw new Error(`Unsupported overlay primitive kind '${String(rawKind)}'`);
  }
}

interface ActiveOverlayMark {
  readonly id: string;
  readonly lease: SurfaceLeaseTag;
  readonly timer?: unknown;
}

export function computeCombinedDisplayBounds(
  displays: ReadonlyArray<{
    readonly bounds?: { readonly x: number; readonly y: number; readonly width: number; readonly height: number };
  }>,
  fallback: { readonly x: number; readonly y: number; readonly width: number; readonly height: number },
): { x: number; y: number; width: number; height: number } {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const d of displays) {
    const b = d?.bounds;
    if (
      !b ||
      !Number.isFinite(b.x) ||
      !Number.isFinite(b.y) ||
      !Number.isFinite(b.width) ||
      !Number.isFinite(b.height) ||
      b.width <= 0 ||
      b.height <= 0
    ) {
      continue;
    }
    minX = Math.min(minX, b.x);
    minY = Math.min(minY, b.y);
    maxX = Math.max(maxX, b.x + b.width);
    maxY = Math.max(maxY, b.y + b.height);
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY) || maxX <= minX || maxY <= minY) {
    return { x: fallback.x, y: fallback.y, width: fallback.width, height: fallback.height };
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

function translatePrimitiveToOrigin(
  primitive: OverlayPrimitive,
  origin: { readonly x: number; readonly y: number },
): OverlayPrimitive {
  if (origin.x === 0 && origin.y === 0) return primitive;
  const dx = origin.x;
  const dy = origin.y;
  switch (primitive.kind) {
    case 'pointer':
    case 'tap':
    case 'label':
    case 'box':
      return { ...primitive, x: primitive.x - dx, y: primitive.y - dy };
    case 'line':
      return {
        ...primitive,
        x1: primitive.x1 - dx,
        y1: primitive.y1 - dy,
        x2: primitive.x2 - dx,
        y2: primitive.y2 - dy,
      };
    case 'badges':
      return {
        ...primitive,
        items: primitive.items.map((item) => ({
          ...item,
          x: item.x - dx,
          y: item.y - dy,
        })),
      };
    case 'clear':
      return primitive;
  }
}

export class OverlayWindowController {
  private readonly deps: OverlayControllerDeps;
  private readonly platform: NodeJS.Platform;
  private readonly preloadPath: string;
  private readonly setTimer: (fn: () => void, ms: number) => unknown;
  private readonly clearTimer: (handle: unknown) => void;
  private win: OverlayWindowLike | null = null;
  private windowBounds: { x: number; y: number; width: number; height: number } | null = null;
  private readonly marks = new Map<string, ActiveOverlayMark>();
  private captureHideDepth = 0;

  constructor(deps: OverlayControllerDeps) {
    this.deps = deps;
    this.platform = deps.platform ?? process.platform;
    this.preloadPath = deps.preloadPath ?? path.join(__dirname, 'overlayPreload.js');
    this.setTimer = deps.setTimeoutFn ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = deps.clearTimeoutFn ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
  }

  get activeMarkCount(): number {
    return this.marks.size;
  }

  mark(rawPrimitive: unknown, lease: SurfaceLeaseTag): { ok: true; mark_id?: string } {
    const primitive = validateOverlayPrimitive(rawPrimitive);
    if (primitive.kind === 'clear') {
      this.clear(primitive.id, lease);
      return { ok: true };
    }

    const scopedId = `${lease.plugin_id}:${primitive.id}`;
    const win = this.ensureWindow();
    const prev = this.marks.get(scopedId);
    if (prev?.timer !== undefined) {
      this.clearTimer(prev.timer);
    }

    let timer: unknown;
    if (primitive.duration_ms !== undefined) {
      timer = this.setTimer(() => {
        this.clear(primitive.id, lease);
      }, primitive.duration_ms);
    }

    this.marks.set(scopedId, { id: scopedId, lease, timer });
    const origin = this.windowBounds ?? { x: 0, y: 0 };
    const translated = translatePrimitiveToOrigin({ ...primitive, id: scopedId }, origin);
    win.showInactive();
    win.sendCommand(translated);
    return { ok: true, mark_id: primitive.id };
  }

  clear(markId?: string, owner?: { plugin_id: string; generation?: number }): void {
    if (markId) {
      const scopedId = owner ? `${owner.plugin_id}:${markId}` : markId;
      const existing = this.marks.get(scopedId);
      if (!existing) return;
      if (owner && existing.lease.plugin_id !== owner.plugin_id) return;
      if (owner?.generation !== undefined && existing.lease.generation !== owner.generation) return;
      if (existing.timer !== undefined) this.clearTimer(existing.timer);
      this.marks.delete(scopedId);
      if (this.win && !this.win.isDestroyed()) {
        this.win.sendCommand({ kind: 'clear', id: scopedId });
        if (this.marks.size === 0) {
          this.win.hide();
        }
      }
      return;
    }

    for (const [id, entry] of [...this.marks.entries()]) {
      if (owner && entry.lease.plugin_id !== owner.plugin_id) continue;
      if (owner?.generation !== undefined && entry.lease.generation !== owner.generation) continue;
      if (entry.timer !== undefined) this.clearTimer(entry.timer);
      this.marks.delete(id);
      if (this.win && !this.win.isDestroyed()) {
        this.win.sendCommand({ kind: 'clear', id });
      }
    }
    if (this.marks.size === 0 && this.win && !this.win.isDestroyed()) {
      this.win.hide();
    }
  }

  async withCaptureHidden<T>(fn: () => Promise<T>): Promise<T> {
    if (this.platform !== 'win32') {
      return fn();
    }
    this.captureHideDepth += 1;
    if (this.captureHideDepth === 1 && this.win && !this.win.isDestroyed()) {
      this.win.setOpacity(0);
    }
    try {
      return await fn();
    } finally {
      this.captureHideDepth = Math.max(0, this.captureHideDepth - 1);
      if (this.captureHideDepth === 0 && this.win && !this.win.isDestroyed()) {
        this.win.setOpacity(1);
      }
    }
  }

  releaseGeneration(pluginId: string, generation: number): void {
    this.clear(undefined, { plugin_id: pluginId, generation });
  }

  revokePlugin(pluginId: string): void {
    this.clear(undefined, { plugin_id: pluginId });
  }

  destroy(): void {
    for (const entry of this.marks.values()) {
      if (entry.timer !== undefined) this.clearTimer(entry.timer);
    }
    this.marks.clear();
    if (this.win && !this.win.isDestroyed()) {
      try {
        this.win.destroy();
      } catch {
        // Ignore already-destroyed window errors
      }
    }
    this.win = null;
    this.windowBounds = null;
  }

  private ensureWindow(): OverlayWindowLike {
    const rawBounds = this.deps.getScreenBounds();
    const bounds = {
      x: rawBounds.x,
      y: rawBounds.y,
      width: Math.max(1, rawBounds.width),
      height: Math.max(1, rawBounds.height),
    };
    if (this.win && !this.win.isDestroyed()) {
      const prev = this.windowBounds;
      if (
        this.win.setBounds &&
        prev &&
        (prev.x !== bounds.x ||
          prev.y !== bounds.y ||
          prev.width !== bounds.width ||
          prev.height !== bounds.height)
      ) {
        this.win.setBounds(bounds);
        this.windowBounds = bounds;
      }
      return this.win;
    }
    const spec: OverlayWindowSpec = {
      x: bounds.x,
      y: bounds.y,
      width: bounds.width,
      height: bounds.height,
      transparent: true,
      frame: false,
      focusable: false,
      alwaysOnTop: true,
      skipTaskbar: true,
      hasShadow: false,
      resizable: false,
      movable: false,
      show: false,
      partition: OVERLAY_PARTITION_NAME,
      partitionCache: false,
      csp: OVERLAY_WINDOW_CSP,
      css: OVERLAY_WINDOW_CSS,
      webPreferences: {
        preload: this.preloadPath,
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
      },
    };
    const win = this.deps.createWindow(spec);
    win.setIgnoreMouseEvents(true, { forward: true });
    win.setContentProtection(true);
    if (this.platform === 'win32' && this.captureHideDepth > 0) {
      win.setOpacity(0);
    }
    this.win = win;
    this.windowBounds = bounds;
    return win;
  }
}

export function createElectronOverlayController(
  electronMod: typeof import('electron'),
): OverlayWindowController {
  const { BrowserWindow, screen, session } = electronMod;
  let cspInstalled = false;

  return new OverlayWindowController({
    getScreenBounds: () =>
      computeCombinedDisplayBounds(
        typeof screen.getAllDisplays === 'function' ? screen.getAllDisplays() : [],
        screen.getPrimaryDisplay().bounds,
      ),
    createWindow: (spec) => {
      const isolatedSession = session.fromPartition(spec.partition, { cache: spec.partitionCache });
      if (!cspInstalled) {
        cspInstalled = true;
        isolatedSession.webRequest.onHeadersReceived((details, callback) => {
          callback({
            responseHeaders: {
              ...(details.responseHeaders ?? {}),
              'Content-Security-Policy': [spec.csp],
            },
          });
        });
      }

      const win = new BrowserWindow({
        x: spec.x,
        y: spec.y,
        width: spec.width,
        height: spec.height,
        transparent: spec.transparent,
        frame: spec.frame,
        focusable: spec.focusable,
        alwaysOnTop: spec.alwaysOnTop,
        skipTaskbar: spec.skipTaskbar,
        hasShadow: spec.hasShadow,
        resizable: spec.resizable,
        movable: spec.movable,
        fullscreenable: false,
        show: spec.show,
        webPreferences: {
          ...spec.webPreferences,
          session: isolatedSession,
        },
      });
      win.webContents.on('will-navigate', (event) => event.preventDefault());
      win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));

      let loaded = false;
      const queued: OverlayPrimitive[] = [];
      win.webContents.once('did-finish-load', () => {
        if (win.isDestroyed()) return;
        void win.webContents
          .insertCSS(spec.css)
          .catch(() => undefined)
          .finally(() => {
            loaded = true;
            while (queued.length > 0 && !win.isDestroyed()) {
              win.webContents.send('surface:overlay-command', queued.shift());
            }
          });
      });

      const html =
        '<!doctype html><html><head><meta charset="utf-8">' +
        `<meta http-equiv="Content-Security-Policy" content="${spec.csp}">` +
        '</head><body></body></html>';
      void win.loadURL(`data:text/html;charset=utf-8,${encodeURIComponent(html)}`);

      return {
        sendCommand(command) {
          if (win.isDestroyed()) return;
          if (loaded) {
            win.webContents.send('surface:overlay-command', command);
          } else {
            queued.push(command);
          }
        },
        setIgnoreMouseEvents: (ignore, opts) => win.setIgnoreMouseEvents(ignore, opts),
        setContentProtection: (enable) => win.setContentProtection(enable),
        setOpacity: (opacity) => win.setOpacity(opacity),
        setBounds: (bounds) => win.setBounds(bounds),
        showInactive: () => win.showInactive(),
        hide: () => win.hide(),
        isDestroyed: () => win.isDestroyed(),
        destroy: () => win.destroy(),
      };
    },
  });
}
