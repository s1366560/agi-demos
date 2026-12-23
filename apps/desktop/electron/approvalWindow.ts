import { randomBytes } from 'node:crypto';
import path from 'node:path';
import type { IpcSenderEventLike } from './securityGuards';
import type { SurfaceLeaseTag } from './surfaceBridge';

export const APPROVAL_WINDOW_CSP = "default-src 'none'; img-src 'self' data:";
export const APPROVAL_WINDOW_CSS = [
  'html,body{margin:0;padding:0;height:100%;overflow:hidden;font-family:system-ui,-apple-system,sans-serif;background:#18181b;color:#f4f4f5;}',
  'main{display:flex;flex-direction:column;height:100%;box-sizing:border-box;padding:16px;gap:10px;}',
  'header h1{margin:0;font-size:15px;font-weight:600;}',
  'header div{font-size:12px;color:#a1a1aa;margin-top:2px;}',
  '[data-role="consent-summary"]{flex:1 1 auto;min-height:48px;max-height:160px;overflow-y:auto;padding:8px;border:1px solid #3f3f46;border-radius:6px;background:#27272a;font-size:13px;line-height:1.4;white-space:pre-wrap;word-break:break-word;}',
  'img{max-width:100%;max-height:150px;object-fit:contain;border-radius:4px;border:1px solid #3f3f46;}',
  'p{margin:0;font-size:11px;color:#a1a1aa;}',
  'footer{flex:0 0 auto;display:flex;justify-content:flex-end;gap:8px;padding-top:4px;}',
  'button{padding:6px 14px;border-radius:6px;border:1px solid #52525b;background:#27272a;color:#f4f4f5;cursor:pointer;font-size:13px;}',
  'button:disabled{opacity:0.45;cursor:not-allowed;}',
].join('\n');
export const APPROVAL_PARTITION_NAME = 'agistack-approval-isolated';
export const APPROVAL_MIN_DISPLAY_MS = 400;
export const APPROVAL_DEFAULT_TIMEOUT_MS = 24_000;
export const APPROVAL_MAX_TIMEOUT_MS = 24_000;
export const APPROVAL_CONFIRM_SHORTCUT = 'CommandOrControl+Shift+Enter';
const MAX_PREVIEW_BYTES = 8 * 1024 * 1024;

export interface ConsentRequestInput {
  readonly title: string;
  readonly summary: string;
  readonly action_kind: string;
  readonly request_hash: string;
  readonly preview_image_base64?: string | null;
  readonly timeout_ms?: number | null;
  readonly requires_scroll?: boolean;
}

export interface ConsentVerdictResult {
  readonly approved: boolean;
  readonly token?: string;
  readonly reason?: string;
  readonly request_id?: string;
}

export interface ApprovalWindowSpec {
  readonly width: number;
  readonly height: number;
  readonly focusable: false;
  readonly alwaysOnTop: true;
  readonly resizable: false;
  readonly minimizable: false;
  readonly maximizable: false;
  readonly frame: false;
  readonly skipTaskbar: true;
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

export interface ApprovalWindowLike {
  readonly webContents: {
    readonly id: number;
    readonly mainFrame: IpcSenderEventLike['senderFrame'];
    send(channel: string, payload: unknown): void;
  };
  setContentProtection(enable: boolean): void;
  showInactive(): void;
  isDestroyed(): boolean;
  destroy(): void;
  on(event: 'closed', listener: () => void): void;
}

export interface ApprovalIpcMainLike {
  on(channel: string, listener: (event: IpcSenderEventLike, payload: unknown) => void): void;
  removeListener(channel: string, listener: (event: IpcSenderEventLike, payload: unknown) => void): void;
}

export interface ApprovalShortcutLike {
  register(accelerator: string, callback: () => void): boolean;
  unregister(accelerator: string): void;
}

export interface ApprovalControllerDeps {
  readonly ipcMain: ApprovalIpcMainLike;
  readonly globalShortcut: ApprovalShortcutLike;
  readonly createWindow: (spec: ApprovalWindowSpec) => ApprovalWindowLike;
  readonly preloadPath?: string;
  readonly now?: () => number;
  readonly setTimeoutFn?: (fn: () => void, ms: number) => unknown;
  readonly clearTimeoutFn?: (handle: unknown) => void;
  readonly generateId?: (bytes: number) => string;
}

export function buildApprovalBlankDocumentHtml(): string {
  return (
    '<!doctype html><html><head><meta charset="utf-8">' +
    `<meta http-equiv="Content-Security-Policy" content="${APPROVAL_WINDOW_CSP}">` +
    '</head><body></body></html>'
  );
}

export function parsePreviewImageDataUrl(raw: string): string | null {
  let clean = raw.trim();
  const prefixMatch = /^data:image\/(?:png|jpeg|webp);base64,/i.exec(clean);
  if (prefixMatch) {
    clean = clean.slice(prefixMatch[0].length);
  }
  clean = clean.replace(/\s+/g, '');
  if (clean.length === 0 || !/^[A-Za-z0-9+/]+=*$/.test(clean) || clean.length % 4 === 1) {
    return null;
  }
  const buf = Buffer.from(clean, 'base64');
  if (buf.length < 8 || buf.length > MAX_PREVIEW_BYTES) {
    return null;
  }
  let mime: string | null = null;
  if (
    buf[0] === 0x89 &&
    buf[1] === 0x50 &&
    buf[2] === 0x4e &&
    buf[3] === 0x47 &&
    buf[4] === 0x0d &&
    buf[5] === 0x0a &&
    buf[6] === 0x1a &&
    buf[7] === 0x0a
  ) {
    mime = 'image/png';
  } else if (buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) {
    mime = 'image/jpeg';
  } else if (
    buf.length >= 12 &&
    buf.subarray(0, 4).toString('ascii') === 'RIFF' &&
    buf.subarray(8, 12).toString('ascii') === 'WEBP'
  ) {
    mime = 'image/webp';
  }
  if (!mime) {
    return null;
  }
  return `data:${mime};base64,${buf.toString('base64')}`;
}

interface ActivePrompt {
  readonly requestId: string;
  readonly lease: SurfaceLeaseTag;
  readonly window: ApprovalWindowLike;
  readonly shownAtMs: number;
  paintedAtMs: number | null;
  scrollSatisfied: boolean;
  readonly timer: unknown;
  settled: boolean;
  readonly resolve: (verdict: ConsentVerdictResult) => void;
}

export class ApprovalWindowController {
  private readonly deps: ApprovalControllerDeps;
  private readonly now: () => number;
  private readonly setTimer: (fn: () => void, ms: number) => unknown;
  private readonly clearTimer: (handle: unknown) => void;
  private readonly generateId: (bytes: number) => string;
  private readonly preloadPath: string;
  private active: ActivePrompt | null = null;
  private readonly consumedIds = new Set<string>();

  private readonly onVerdictIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handleVerdict(event, payload);
  };

  private readonly onPreviewErrorIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handlePreviewError(event, payload);
  };

  private readonly onPaintedIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handlePainted(event, payload);
  };

  private readonly onScrolledIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handleScrolled(event, payload);
  };

  constructor(deps: ApprovalControllerDeps) {
    this.deps = deps;
    this.now = deps.now ?? (() => Date.now());
    this.setTimer = deps.setTimeoutFn ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = deps.clearTimeoutFn ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
    this.generateId = deps.generateId ?? ((bytes) => randomBytes(bytes).toString('hex'));
    this.preloadPath = deps.preloadPath ?? path.join(__dirname, 'approvalPreload.js');

    this.deps.ipcMain.on('surface:consent-verdict', this.onVerdictIpc);
    this.deps.ipcMain.on('surface:consent-preview-error', this.onPreviewErrorIpc);
    this.deps.ipcMain.on('surface:consent-painted', this.onPaintedIpc);
    this.deps.ipcMain.on('surface:consent-scrolled', this.onScrolledIpc);
  }

  hasActivePrompt(): boolean {
    return this.active !== null && !this.active.settled;
  }

  request(proposal: ConsentRequestInput, lease: SurfaceLeaseTag): Promise<ConsentVerdictResult> {
    if (this.active && !this.active.settled) {
      return Promise.resolve({ approved: false, reason: 'consent_busy' });
    }

    let previewImageDataUrl: string | null = null;
    if (proposal.preview_image_base64 !== undefined && proposal.preview_image_base64 !== null) {
      if (typeof proposal.preview_image_base64 !== 'string') {
        return Promise.resolve({ approved: false, reason: 'broken_preview_image' });
      }
      previewImageDataUrl = parsePreviewImageDataUrl(proposal.preview_image_base64);
      if (!previewImageDataUrl) {
        return Promise.resolve({ approved: false, reason: 'broken_preview_image' });
      }
    }

    const requestId = this.generateId(16);
    const timeoutMs =
      typeof proposal.timeout_ms === 'number' &&
      Number.isFinite(proposal.timeout_ms) &&
      proposal.timeout_ms > 0
        ? Math.min(Math.max(1_000, Math.round(proposal.timeout_ms)), APPROVAL_MAX_TIMEOUT_MS)
        : APPROVAL_DEFAULT_TIMEOUT_MS;

    const spec: ApprovalWindowSpec = {
      width: 460,
      height: previewImageDataUrl ? 460 : 280,
      focusable: false,
      alwaysOnTop: true,
      resizable: false,
      minimizable: false,
      maximizable: false,
      frame: false,
      skipTaskbar: true,
      show: false,
      partition: APPROVAL_PARTITION_NAME,
      partitionCache: false,
      csp: APPROVAL_WINDOW_CSP,
      css: APPROVAL_WINDOW_CSS,
      webPreferences: {
        preload: this.preloadPath,
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
      },
    };

    const win = this.deps.createWindow(spec);
    win.setContentProtection(true);
    win.showInactive();
    const shownAtMs = this.now();

    return new Promise<ConsentVerdictResult>((resolve) => {
      const timer = this.setTimer(() => {
        if (this.active?.requestId === requestId) {
          this.settleActive({ approved: false, reason: 'timeout', request_id: requestId });
        }
      }, timeoutMs);

      const prompt: ActivePrompt = {
        requestId,
        lease,
        window: win,
        shownAtMs,
        paintedAtMs: null,
        scrollSatisfied: !proposal.requires_scroll,
        timer,
        settled: false,
        resolve,
      };
      this.active = prompt;

      win.on('closed', () => {
        if (this.active === prompt && !prompt.settled) {
          this.settleActive({ approved: false, reason: 'window_closed', request_id: requestId });
        }
      });

      this.deps.globalShortcut.register(APPROVAL_CONFIRM_SHORTCUT, () => {
        if (this.active !== prompt || prompt.settled) return;
        if (!this.checkApprovalGates(prompt).ok) return;
        this.settleActive({
          approved: true,
          token: this.generateId(24),
          reason: 'shortcut',
          request_id: requestId,
        });
      });

      win.webContents.send('surface:consent-render', {
        requestId,
        pluginId: lease.plugin_id,
        title: String(proposal.title ?? 'Confirm Action').slice(0, 200),
        summary: String(proposal.summary ?? '').slice(0, 4000),
        actionKind: String(proposal.action_kind ?? 'action').slice(0, 120),
        previewImageDataUrl,
        requiresScroll: Boolean(proposal.requires_scroll),
        minDisplayMs: APPROVAL_MIN_DISPLAY_MS,
        shortcutHint: 'Press Cmd/Ctrl+Shift+Enter to approve',
      });
    });
  }

  private checkApprovalGates(
    prompt: ActivePrompt,
  ): { ok: true } | { ok: false; reason: 'not_painted' | 'too_early' | 'scroll_required' } {
    if (prompt.paintedAtMs === null) {
      return { ok: false, reason: 'not_painted' };
    }
    if (this.now() - prompt.paintedAtMs < APPROVAL_MIN_DISPLAY_MS) {
      return { ok: false, reason: 'too_early' };
    }
    if (!prompt.scrollSatisfied) {
      return { ok: false, reason: 'scroll_required' };
    }
    return { ok: true };
  }

  private isVerifiedApprovalSender(event: IpcSenderEventLike, prompt: ActivePrompt): boolean {
    if (prompt.window.isDestroyed()) {
      return false;
    }
    const wc = prompt.window.webContents;
    if (!event?.sender || event.sender.id !== wc.id) {
      return false;
    }
    if (!event.senderFrame || !wc.mainFrame || event.senderFrame !== wc.mainFrame) {
      return false;
    }
    return true;
  }

  handlePainted(event: IpcSenderEventLike, payload: unknown): boolean {
    const prompt = this.active;
    if (!prompt || prompt.settled || !this.isVerifiedApprovalSender(event, prompt)) {
      return false;
    }
    if (!payload || typeof payload !== 'object') return false;
    const reqId = (payload as { requestId?: unknown }).requestId;
    if (reqId !== prompt.requestId) return false;
    if (prompt.paintedAtMs !== null) return false;
    prompt.paintedAtMs = Math.max(prompt.shownAtMs, this.now());
    return true;
  }

  handleScrolled(event: IpcSenderEventLike, payload: unknown): boolean {
    const prompt = this.active;
    if (!prompt || prompt.settled || !this.isVerifiedApprovalSender(event, prompt)) {
      return false;
    }
    if (!payload || typeof payload !== 'object') return false;
    const reqId = (payload as { requestId?: unknown }).requestId;
    if (reqId !== prompt.requestId) return false;
    prompt.scrollSatisfied = true;
    return true;
  }

  handlePreviewError(event: IpcSenderEventLike, payload: unknown): boolean {
    const prompt = this.active;
    if (!prompt || prompt.settled || !this.isVerifiedApprovalSender(event, prompt)) {
      return false;
    }
    if (!payload || typeof payload !== 'object') return false;
    const reqId = (payload as { requestId?: unknown }).requestId;
    if (reqId !== prompt.requestId) return false;
    this.settleActive({
      approved: false,
      reason: 'broken_preview_image',
      request_id: prompt.requestId,
    });
    return true;
  }

  handleVerdict(
    event: IpcSenderEventLike,
    payload: unknown,
  ): { accepted: boolean; reason?: string } {
    if (!payload || typeof payload !== 'object') {
      return { accepted: false, reason: 'invalid_payload' };
    }
    const { requestId, decision } = payload as { requestId?: unknown; decision?: unknown };
    if (typeof requestId !== 'string' || this.consumedIds.has(requestId)) {
      return { accepted: false, reason: 'unknown_or_replayed_request_id' };
    }
    const prompt = this.active;
    if (!prompt || prompt.settled || prompt.requestId !== requestId) {
      return { accepted: false, reason: 'unknown_or_replayed_request_id' };
    }
    if (!this.isVerifiedApprovalSender(event, prompt)) {
      return { accepted: false, reason: 'untrusted_sender' };
    }
    if (decision !== 'allow' && decision !== 'deny') {
      return { accepted: false, reason: 'invalid_decision' };
    }
    if (decision === 'allow') {
      const gate = this.checkApprovalGates(prompt);
      if (!gate.ok) {
        if (!prompt.window.isDestroyed()) {
          prompt.window.webContents.send('surface:consent-verdict-rejected', {
            requestId: prompt.requestId,
            reason: gate.reason,
          });
        }
        return { accepted: false, reason: gate.reason };
      }
      this.settleActive({
        approved: true,
        token: this.generateId(24),
        reason: 'approved',
        request_id: requestId,
      });
    } else {
      this.settleActive({
        approved: false,
        reason: 'denied',
        request_id: requestId,
      });
    }
    return { accepted: true };
  }

  cancel(requestId?: string, owner?: { plugin_id: string; generation?: number }): boolean {
    const prompt = this.active;
    if (!prompt || prompt.settled) return false;
    if (requestId && prompt.requestId !== requestId) return false;
    if (owner) {
      if (prompt.lease.plugin_id !== owner.plugin_id) return false;
      if (owner.generation !== undefined && prompt.lease.generation !== owner.generation) {
        return false;
      }
    }
    this.settleActive({
      approved: false,
      reason: 'cancelled',
      request_id: prompt.requestId,
    });
    return true;
  }

  releaseGeneration(pluginId: string, generation: number): void {
    this.cancel(undefined, { plugin_id: pluginId, generation });
  }

  revokePlugin(pluginId: string): void {
    this.cancel(undefined, { plugin_id: pluginId });
  }

  destroy(): void {
    this.cancel();
  }

  dispose(): void {
    this.destroy();
    this.deps.ipcMain.removeListener('surface:consent-verdict', this.onVerdictIpc);
    this.deps.ipcMain.removeListener('surface:consent-preview-error', this.onPreviewErrorIpc);
    this.deps.ipcMain.removeListener('surface:consent-painted', this.onPaintedIpc);
    this.deps.ipcMain.removeListener('surface:consent-scrolled', this.onScrolledIpc);
  }

  private settleActive(verdict: ConsentVerdictResult): void {
    const prompt = this.active;
    if (!prompt || prompt.settled) return;
    prompt.settled = true;
    this.active = null;
    this.consumedIds.add(prompt.requestId);
    if (this.consumedIds.size > 512) {
      const oldest = this.consumedIds.values().next().value;
      if (oldest) this.consumedIds.delete(oldest);
    }
    this.clearTimer(prompt.timer);
    try {
      this.deps.globalShortcut.unregister(APPROVAL_CONFIRM_SHORTCUT);
    } catch {
      // Ignore shortcut unregister errors during teardown
    }
    if (!prompt.window.isDestroyed()) {
      try {
        prompt.window.destroy();
      } catch {
        // Ignore already-destroyed window errors
      }
    }
    prompt.resolve(verdict);
  }
}

export function createElectronApprovalController(
  electronMod: typeof import('electron'),
): ApprovalWindowController {
  const { BrowserWindow, globalShortcut, ipcMain, session } = electronMod;
  let cspInstalled = false;

  return new ApprovalWindowController({
    ipcMain,
    globalShortcut,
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
        width: spec.width,
        height: spec.height,
        focusable: spec.focusable,
        alwaysOnTop: spec.alwaysOnTop,
        resizable: spec.resizable,
        minimizable: spec.minimizable,
        maximizable: spec.maximizable,
        frame: spec.frame,
        skipTaskbar: spec.skipTaskbar,
        show: spec.show,
        webPreferences: {
          ...spec.webPreferences,
          session: isolatedSession,
        },
      });

      win.webContents.on('will-navigate', (event) => event.preventDefault());
      win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));

      let pendingRender: { channel: string; payload: unknown } | null = null;
      let loaded = false;
      win.webContents.once('did-finish-load', () => {
        if (win.isDestroyed()) return;
        void win.webContents
          .insertCSS(spec.css)
          .catch(() => undefined)
          .finally(() => {
            loaded = true;
            if (pendingRender && !win.isDestroyed()) {
              win.webContents.send(pendingRender.channel, pendingRender.payload);
              pendingRender = null;
            }
          });
      });

      const dataUrl = `data:text/html;charset=utf-8,${encodeURIComponent(buildApprovalBlankDocumentHtml())}`;
      void win.loadURL(dataUrl);

      return {
        webContents: {
          get id() {
            return win.isDestroyed() ? -1 : win.webContents.id;
          },
          get mainFrame() {
            return win.isDestroyed() ? null : win.webContents.mainFrame;
          },
          send(channel: string, payload: unknown) {
            if (win.isDestroyed()) return;
            if (loaded) {
              win.webContents.send(channel, payload);
            } else {
              pendingRender = { channel, payload };
            }
          },
        },
        setContentProtection: (enable) => win.setContentProtection(enable),
        showInactive: () => win.showInactive(),
        isDestroyed: () => win.isDestroyed(),
        destroy: () => win.destroy(),
        on: (event, listener) => {
          win.on(event, listener);
        },
      };
    },
  });
}
