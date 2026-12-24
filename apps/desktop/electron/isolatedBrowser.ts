import { randomUUID } from 'node:crypto';
import type { SurfaceBridgeServer, SurfaceLeaseTag } from './surfaceBridge';
import { createHardenedIsolatedSessionAndWindow } from './isolatedBrowserSession';
import {
  ALLOWED_CDP_METHODS,
  cleanControlLabel,
  collectBlockedBrowserPorts,
  computePreviewClip,
  ISOLATED_BROWSER_CSP,
  ISOLATED_BROWSER_PARTITION_PREFIX,
  ISOLATED_BROWSER_RPC_METHODS,
  ISOLATED_CONTROL_LOCATOR_FN,
  isBlockedBrowserHostname,
  isSameIsolatedOrigin,
  parseIpv6Segments,
  parseLocatorSpec,
  sendAllowlistedCdpCommand,
  sha256Prefixed,
  validateIsolatedBrowserUrl,
  type BrowserActionKind,
  type ControlBox,
  type DebuggerLike,
  type IsolatedBrowserControllerDeps,
  type IsolatedBrowserSessionLike,
  type IsolatedBrowserWebContentsLike,
  type IsolatedBrowserWebPreferences,
  type IsolatedBrowserWindowLike,
  type IsolatedBrowserWindowSpec,
} from './isolatedBrowserPolicy';

export {
  ALLOWED_CDP_METHODS,
  collectBlockedBrowserPorts,
  ISOLATED_BROWSER_CSP,
  ISOLATED_BROWSER_PARTITION_PREFIX,
  ISOLATED_BROWSER_RPC_METHODS,
  isBlockedBrowserHostname,
  isSameIsolatedOrigin,
  parseIpv6Segments,
  sendAllowlistedCdpCommand,
  validateIsolatedBrowserUrl,
  type BrowserActionKind,
  type ControlBox,
  type DebuggerLike,
  type IsolatedBrowserControllerDeps,
  type IsolatedBrowserSessionLike,
  type IsolatedBrowserWebContentsLike,
  type IsolatedBrowserWebPreferences,
  type IsolatedBrowserWindowLike,
  type IsolatedBrowserWindowSpec,
};

const MAX_TEXT_LENGTH = 5000;
const MAX_SESSIONS_PER_PLUGIN = 4;
const CONTROL_DETACH_TTL_MS = 35_000;

interface LocatedControlEntry {
  readonly controlId: string;
  readonly objectId: string;
  readonly action: BrowserActionKind;
  readonly name: string;
  readonly scope: string | null;
  readonly role: string;
  readonly box: ControlBox;
  readonly origin: string;
  readonly url: string;
  readonly beforeDomHash: string;
  previewPixelHash: string | null;
  previewLocked: boolean;
  pendingValue: string | null;
}

interface BrowserSessionEntry {
  readonly sessionId: string;
  readonly lease: SurfaceLeaseTag;
  readonly origin: string;
  readonly partition: string;
  readonly session: IsolatedBrowserSessionLike;
  readonly win: IsolatedBrowserWindowLike;
  readonly controls: Map<string, LocatedControlEntry>;
  dirty: boolean;
  cleanedUp: boolean;
  cleanupPromise: Promise<void> | null;
  detachTimer: ReturnType<typeof setTimeout> | null;
}

export class IsolatedBrowserController {
  private readonly deps: IsolatedBrowserControllerDeps;
  private readonly sessions = new Map<string, BrowserSessionEntry>();
  private readonly pendingCleanups = new Set<Promise<void>>();

  constructor(deps: IsolatedBrowserControllerDeps) {
    this.deps = deps;
  }

  get activeSessionCount(): number {
    return this.sessions.size;
  }

  private getBlockedPorts(): ReadonlySet<number> {
    return this.deps.getBlockedPorts?.() ?? new Set<number>();
  }

  private nextUuid(): string {
    return this.deps.randomUUID?.() ?? randomUUID();
  }

  private assertSessionLease(sessionId: string, lease: SurfaceLeaseTag): BrowserSessionEntry {
    const entry = this.sessions.get(sessionId);
    if (!entry || entry.cleanedUp || entry.win.isDestroyed()) {
      throw new Error(`Isolated browser session '${sessionId}' is not active`);
    }
    if (entry.lease.plugin_id !== lease.plugin_id) {
      throw new Error('Isolated browser session is owned by a different plugin');
    }
    if (entry.lease.generation !== lease.generation) {
      throw new Error('Isolated browser session is owned by a different plugin generation');
    }
    return entry;
  }

  private validateLiveSession(entry: BrowserSessionEntry): void {
    const wc = entry.win.webContents;
    if (
      entry.cleanedUp ||
      entry.win.isDestroyed() ||
      !entry.win.isVisible() ||
      entry.win.isMinimized() ||
      wc.isDestroyed() ||
      wc.isLoadingMainFrame() ||
      !isSameIsolatedOrigin(wc.getURL(), entry.origin, this.getBlockedPorts())
    ) {
      throw new Error('Isolated browser session changed or navigated away');
    }
  }

  private clearDetachTimer(entry: BrowserSessionEntry): void {
    if (entry.detachTimer) {
      clearTimeout(entry.detachTimer);
      entry.detachTimer = null;
    }
  }

  private armDetachTimer(entry: BrowserSessionEntry): void {
    this.clearDetachTimer(entry);
    const timer = setTimeout(() => {
      entry.detachTimer = null;
      this.invalidateEntryControls(entry, false);
    }, CONTROL_DETACH_TTL_MS);
    if (typeof timer.unref === 'function') {
      timer.unref();
    }
    entry.detachTimer = timer;
  }

  private invalidateEntryControls(entry: BrowserSessionEntry, markDirty: boolean): void {
    if (markDirty) entry.dirty = true;
    entry.controls.clear();
    this.clearDetachTimer(entry);
    this.detachDebuggerSafe(entry);
  }

  markAllDirty(): void {
    for (const entry of this.sessions.values()) {
      this.invalidateEntryControls(entry, true);
    }
  }

  invalidatePluginGeneration(pluginId: string, generation: number): void {
    for (const entry of this.sessions.values()) {
      if (entry.lease.plugin_id === pluginId && entry.lease.generation === generation) {
        this.invalidateEntryControls(entry, true);
      }
    }
  }

  async open(
    params: { url?: unknown; session_id?: unknown; title?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<{ session_id: string; origin: string; url: string; partition: string }> {
    const blockedPorts = this.getBlockedPorts();
    const validUrl = validateIsolatedBrowserUrl(params.url, blockedPorts);
    if (!validUrl) {
      throw new Error('Isolated browser rejected URL: must be public https:// and not host/bridge port');
    }
    const origin = new URL(validUrl).origin;

    const pluginSessions = [...this.sessions.values()].filter(
      (s) => s.lease.plugin_id === lease.plugin_id && !s.cleanedUp,
    );
    if (pluginSessions.length >= MAX_SESSIONS_PER_PLUGIN) {
      throw new Error(`Isolated browser session limit (${MAX_SESSIONS_PER_PLUGIN}) reached`);
    }

    const requestedId =
      typeof params.session_id === 'string' && /^[A-Za-z0-9._-]{1,64}$/.test(params.session_id.trim())
        ? params.session_id.trim()
        : `br-${this.nextUuid()}`;
    if (this.sessions.has(requestedId)) {
      throw new Error(`Isolated browser session '${requestedId}' already exists`);
    }

    const partition = `${ISOLATED_BROWSER_PARTITION_PREFIX}${this.nextUuid()}`;
    let entryRef: BrowserSessionEntry | null = null;
    const { session: isolatedSession, win } = createHardenedIsolatedSessionAndWindow(this.deps, {
      origin,
      partition,
      getBlockedPorts: () => this.getBlockedPorts(),
      onDirty: () => {
        if (entryRef) this.invalidateEntryControls(entryRef, true);
      },
      onOriginViolation: () => {
        if (entryRef) void this.cleanupSession(entryRef);
      },
      onClosed: () => {
        if (entryRef) void this.cleanupSession(entryRef);
      },
    });

    const entry: BrowserSessionEntry = {
      sessionId: requestedId,
      lease,
      origin,
      partition,
      session: isolatedSession,
      win,
      controls: new Map(),
      dirty: false,
      cleanedUp: false,
      cleanupPromise: null,
      detachTimer: null,
    };
    entryRef = entry;
    this.sessions.set(requestedId, entry);

    const wc = win.webContents;
    try {
      await win.loadURL(validUrl);
      if (
        entry.cleanedUp ||
        win.isDestroyed() ||
        !isSameIsolatedOrigin(wc.getURL(), origin, this.getBlockedPorts())
      ) {
        throw new Error('Isolated browser load violated single-origin invariant');
      }
      win.show();
      return { session_id: requestedId, origin, url: wc.getURL(), partition };
    } catch (err) {
      await this.cleanupSession(entry);
      throw err;
    }
  }

  async locate(
    params: { session_id?: unknown; query?: unknown; selector?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<Record<string, unknown>> {
    const sessionId = typeof params.session_id === 'string' ? params.session_id.trim() : '';
    const entry = this.assertSessionLease(sessionId, lease);
    this.validateLiveSession(entry);

    const name = cleanControlLabel(params.query);
    if (!name) {
      throw new Error('browser.locate requires a valid control label query');
    }
    const { action, scope, option } = parseLocatorSpec(params.selector);
    if (action === 'select' && !option) {
      throw new Error('browser.locate for select requires an option label');
    }

    // Always detach any previous debugger/controls cleanly before starting a fresh locate.
    this.invalidateEntryControls(entry, false);
    entry.dirty = false;
    const dbg = entry.win.webContents.debugger;
    dbg.attach('1.3');

    try {
      const frameResp = await sendAllowlistedCdpCommand<{
        frameTree?: { frame?: { id?: string } };
      }>(dbg, 'Page.getFrameTree');
      const frameId = frameResp.frameTree?.frame?.id;
      if (!frameId) {
        throw new Error('Unable to resolve isolated browser main frame');
      }
      const worldResp = await sendAllowlistedCdpCommand<{ executionContextId?: number }>(
        dbg,
        'Page.createIsolatedWorld',
        { frameId, worldName: 'Opensky controls', grantUniveralAccess: false },
      );
      if (typeof worldResp.executionContextId !== 'number') {
        throw new Error('Unable to create isolated browser execution world');
      }
      const locateResp = await sendAllowlistedCdpCommand<{
        result?: { subtype?: string; objectId?: string };
      }>(dbg, 'Runtime.callFunctionOn', {
        executionContextId: worldResp.executionContextId,
        functionDeclaration: ISOLATED_CONTROL_LOCATOR_FN,
        arguments: [action, name, entry.origin, scope, action === 'select' ? option : null].map(
          (value) => ({ value }),
        ),
      });
      const objectId = locateResp.result?.objectId;
      if (locateResp.result?.subtype === 'error' || !objectId) {
        throw new Error('browser_control_ambiguous_or_not_found');
      }

      const readyResp = await sendAllowlistedCdpCommand<{
        exceptionDetails?: unknown;
        result?: { value?: (ControlBox & { role: string; domStateHash?: string }) | null };
      }>(dbg, 'Runtime.callFunctionOn', {
        objectId,
        functionDeclaration: 'function() { return this.ready(); }',
        returnByValue: true,
        awaitPromise: true,
      });
      const info = readyResp.result?.value;
      if (readyResp.exceptionDetails || !info || entry.dirty) {
        throw new Error('browser_control_ambiguous_or_not_found');
      }

      const beforeDomHash = sha256Prefixed(String(info.domStateHash ?? JSON.stringify(info)));
      const controlId = `ctrl-${this.nextUuid().replace(/-/g, '').slice(0, 12)}`;
      const located: LocatedControlEntry = {
        controlId,
        objectId,
        action,
        name,
        scope,
        role: info.role,
        box: {
          x: info.x,
          y: info.y,
          width: info.width,
          height: info.height,
          viewportWidth: info.viewportWidth,
          viewportHeight: info.viewportHeight,
        },
        origin: entry.origin,
        url: entry.win.webContents.getURL(),
        beforeDomHash,
        previewPixelHash: null,
        previewLocked: false,
        pendingValue: action === 'select' ? option : null,
      };
      entry.controls.set(controlId, located);
      this.armDetachTimer(entry);

      return {
        session_id: entry.sessionId,
        control_id: controlId,
        role: located.role,
        name: located.name,
        scope: located.scope,
        origin: located.origin,
        url: located.url,
        box: located.box,
        dom_state_hash: beforeDomHash,
        stable_frames: 2,
      };
    } catch (err) {
      this.invalidateEntryControls(entry, false);
      throw err;
    }
  }

  async preview(
    params: { session_id?: unknown; control_id?: unknown; action?: unknown; value?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<Record<string, unknown>> {
    const sessionId = typeof params.session_id === 'string' ? params.session_id.trim() : '';
    const controlId = typeof params.control_id === 'string' ? params.control_id.trim() : '';
    const entry = this.assertSessionLease(sessionId, lease);

    let claimedPreviewLock = false;
    let lockedControl: LocatedControlEntry | null = null;
    try {
      this.validateLiveSession(entry);
      if (entry.dirty) {
        throw new Error('browser_drift_page_changed');
      }
      const control = entry.controls.get(controlId);
      if (!control) {
        throw new Error(`Located browser control '${controlId}' not found or expired`);
      }
      if (control.previewLocked) {
        throw new Error(
          'browser.preview rejected: control already previewed; re-locate a fresh control_id',
        );
      }
      if (typeof params.action === 'string' && params.action !== control.action) {
        throw new Error('browser.preview action mismatch');
      }

      if (params.value !== undefined && params.value !== null) {
        const rawVal =
          typeof params.value === 'string'
            ? params.value
            : typeof (params.value as { text?: unknown }).text === 'string'
              ? (params.value as { text: string }).text
              : typeof (params.value as { option?: unknown }).option === 'string'
                ? (params.value as { option: string }).option
                : null;
        if (
          rawVal === null ||
          rawVal.trim().length === 0 ||
          rawVal.length > MAX_TEXT_LENGTH ||
          /[\0\r]/.test(rawVal)
        ) {
          throw new Error('Invalid browser.preview replacement value');
        }
        if (control.action === 'select' && control.pendingValue !== null && rawVal !== control.pendingValue) {
          throw new Error('browser.preview select option does not match located option');
        }
        control.pendingValue = rawVal;
      }

      const dbg = entry.win.webContents.debugger;
      if (!dbg.isAttached()) {
        throw new Error('Isolated browser debugger not attached for located control');
      }
      // Claim preview lock synchronously BEFORE any await so concurrent duplicate
      // preview calls for the same control_id are rejected fail-closed.
      control.previewLocked = true;
      lockedControl = control;
      claimedPreviewLock = true;
      await this.assertControlCurrent(dbg, control);

      const clip = computePreviewClip(control.box);
      const shot = await sendAllowlistedCdpCommand<{ data?: string }>(
        dbg,
        'Page.captureScreenshot',
        {
          format: 'png',
          clip: { x: clip.x, y: clip.y, width: clip.width, height: clip.height, scale: 1 },
        },
      );
      if (!shot.data) {
        throw new Error('Failed to capture isolated browser preview crop');
      }
      await this.assertControlCurrent(dbg, control);
      if (entry.controls.get(controlId) !== control) {
        throw new Error('browser.preview rejected: control invalidated during preview');
      }

      const pixelHash = sha256Prefixed(Buffer.from(shot.data, 'base64'));
      control.previewPixelHash = pixelHash;
      this.armDetachTimer(entry);

      return {
        session_id: entry.sessionId,
        control_id: control.controlId,
        action: control.action,
        role: control.role,
        name: control.name,
        scope: control.scope,
        origin: control.origin,
        url: control.url,
        preview_image_base64: shot.data,
        pixel_hash: pixelHash,
        dom_state_hash: control.beforeDomHash,
        box: control.box,
      };
    } catch (err) {
      if (claimedPreviewLock && lockedControl) {
        lockedControl.previewLocked = false;
      }
      this.invalidateEntryControls(entry, false);
      throw err;
    }
  }

  async commit(
    params: {
      session_id?: unknown;
      control_id?: unknown;
      action?: unknown;
      consent_verified?: unknown;
    },
    lease: SurfaceLeaseTag,
  ): Promise<Record<string, unknown>> {
    const sessionId = typeof params.session_id === 'string' ? params.session_id.trim() : '';
    const controlId = typeof params.control_id === 'string' ? params.control_id.trim() : '';
    if (params.consent_verified !== true) {
      const existing = this.sessions.get(sessionId);
      if (
        existing &&
        existing.lease.plugin_id === lease.plugin_id &&
        existing.lease.generation === lease.generation
      ) {
        this.invalidateEntryControls(existing, false);
      }
      throw new Error('browser.commit rejected: host consent verification required');
    }

    const entry = this.assertSessionLease(sessionId, lease);
    try {
      this.validateLiveSession(entry);
      if (entry.dirty) {
        throw new Error('browser_drift_page_changed');
      }

      const control = entry.controls.get(controlId);
      entry.controls.delete(controlId);
      if (!control) {
        throw new Error(`Located browser control '${controlId}' not found or already consumed`);
      }
      if (typeof params.action === 'string' && params.action !== control.action) {
        throw new Error('browser.commit action mismatch');
      }

      const dbg = entry.win.webContents.debugger;
      if (!dbg.isAttached()) {
        throw new Error('Isolated browser debugger not attached for commit');
      }
      if (!control.previewPixelHash || !control.previewLocked) {
        throw new Error('browser.commit rejected: browser.preview must run before commit');
      }
      if (
        control.action === 'type' &&
        (!control.pendingValue || control.pendingValue.trim().length === 0)
      ) {
        throw new Error('browser.commit rejected: type action missing previewed replacement text');
      }
      const clip = computePreviewClip(control.box);
      const preShot = await sendAllowlistedCdpCommand<{ data?: string }>(
        dbg,
        'Page.captureScreenshot',
        {
          format: 'png',
          clip: { x: clip.x, y: clip.y, width: clip.width, height: clip.height, scale: 1 },
        },
      );
      const preHash = preShot.data ? sha256Prefixed(Buffer.from(preShot.data, 'base64')) : null;
      if (!preHash || preHash !== control.previewPixelHash) {
        throw new Error('browser_drift_pixel_changed');
      }
      await this.assertControlCurrent(dbg, control);

      const commitResp = await sendAllowlistedCdpCommand<{
        exceptionDetails?: unknown;
        result?: {
          value?: {
            committed?: boolean;
            confirmed?: boolean;
            domChanged?: boolean;
            afterDomHash?: string | null;
          };
        };
      }>(dbg, 'Runtime.callFunctionOn', {
        objectId: control.objectId,
        functionDeclaration: 'function(words, until) { return this.commit(words, until); }',
        arguments: [{ value: control.pendingValue }, { value: Date.now() + 500 }],
        returnByValue: true,
        awaitPromise: true,
      });
      const val = commitResp.result?.value;
      if (commitResp.exceptionDetails || !val || val.committed !== true) {
        throw new Error('browser_commit_rejected_or_changed');
      }

      const postShot = await sendAllowlistedCdpCommand<{ data?: string }>(
        dbg,
        'Page.captureScreenshot',
        {
          format: 'png',
          clip: { x: clip.x, y: clip.y, width: clip.width, height: clip.height, scale: 1 },
        },
      );
      const afterPixelHash = postShot.data
        ? sha256Prefixed(Buffer.from(postShot.data, 'base64'))
        : null;
      const afterDomHash = val.afterDomHash ? sha256Prefixed(val.afterDomHash) : null;
      const domChanged = Boolean(val.domChanged);
      const pixelChanged =
        afterPixelHash !== null && afterPixelHash !== control.previewPixelHash;
      const confirmed =
        control.action === 'click' ? domChanged || pixelChanged : domChanged;

      return {
        session_id: entry.sessionId,
        control_id: control.controlId,
        action: control.action,
        committed: true,
        confirmed,
        dom_changed: domChanged,
        pixel_changed: pixelChanged,
        before_dom_hash: control.beforeDomHash,
        after_dom_hash: afterDomHash,
        before_pixel_hash: control.previewPixelHash,
        after_pixel_hash: afterPixelHash,
      };
    } finally {
      this.invalidateEntryControls(entry, false);
    }
  }

  async close(
    params: { session_id?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<{ closed: boolean; session_id: string }> {
    const sessionId = typeof params.session_id === 'string' ? params.session_id.trim() : '';
    if (!sessionId || sessionId === 'default') {
      throw new Error('browser.close requires an explicit session_id');
    }
    const entry = this.sessions.get(sessionId);
    if (!entry) {
      await Promise.allSettled([...this.pendingCleanups]);
      return { closed: false, session_id: sessionId };
    }
    this.assertSessionLease(sessionId, lease);
    await this.cleanupSession(entry);
    return { closed: true, session_id: sessionId };
  }

  async releaseGeneration(pluginId: string, generation: number): Promise<void> {
    const tasks: Promise<void>[] = [];
    for (const entry of [...this.sessions.values()]) {
      if (entry.lease.plugin_id === pluginId && entry.lease.generation === generation) {
        tasks.push(this.cleanupSession(entry));
      }
    }
    await Promise.allSettled([...tasks, ...this.pendingCleanups]);
  }

  async revokePlugin(pluginId: string): Promise<void> {
    const tasks: Promise<void>[] = [];
    for (const entry of [...this.sessions.values()]) {
      if (entry.lease.plugin_id === pluginId) {
        tasks.push(this.cleanupSession(entry));
      }
    }
    await Promise.allSettled([...tasks, ...this.pendingCleanups]);
  }

  async destroy(): Promise<void> {
    const tasks = [...this.sessions.values()].map((entry) => this.cleanupSession(entry));
    await Promise.allSettled([...tasks, ...this.pendingCleanups]);
  }

  private async assertControlCurrent(
    dbg: DebuggerLike,
    control: LocatedControlEntry,
  ): Promise<void> {
    const check = await sendAllowlistedCdpCommand<{
      exceptionDetails?: unknown;
      result?: { value?: boolean };
    }>(dbg, 'Runtime.callFunctionOn', {
      objectId: control.objectId,
      functionDeclaration: 'function() { return this.current(); }',
      returnByValue: true,
      awaitPromise: true,
    });
    if (check.exceptionDetails || check.result?.value !== true) {
      throw new Error('browser_drift_control_changed');
    }
  }

  private detachDebuggerSafe(entry: BrowserSessionEntry): void {
    try {
      if (!entry.win.isDestroyed() && !entry.win.webContents.isDestroyed()) {
        const dbg = entry.win.webContents.debugger;
        if (dbg.isAttached()) {
          dbg.detach();
        }
      }
    } catch {
      // Ignore detach failures during teardown
    }
  }

  private cleanupSession(entry: BrowserSessionEntry): Promise<void> {
    if (entry.cleanupPromise) {
      return entry.cleanupPromise;
    }
    entry.cleanedUp = true;
    this.clearDetachTimer(entry);
    entry.controls.clear();
    this.sessions.delete(entry.sessionId);

    let finish!: () => void;
    const task = new Promise<void>((resolve) => {
      finish = resolve;
    });
    entry.cleanupPromise = task;
    this.pendingCleanups.add(task);

    this.detachDebuggerSafe(entry);
    if (!entry.win.isDestroyed()) {
      try {
        entry.win.destroy();
      } catch {
        // Ignore already-destroyed window errors
      }
    }

    const safeCall = (fn: () => Promise<void> | void | undefined): Promise<void> =>
      Promise.resolve().then(() => fn());
    void Promise.allSettled([
      safeCall(() => entry.session.closeAllConnections?.()),
      safeCall(() => entry.session.clearCache?.()),
      safeCall(() => entry.session.clearStorageData?.()),
      safeCall(() => entry.session.clearData?.()),
    ]).finally(() => {
      this.pendingCleanups.delete(task);
      finish();
    });

    return task;
  }
}

export function attachIsolatedBrowserToBridge(
  bridge: SurfaceBridgeServer,
  controller: IsolatedBrowserController,
): () => void {
  bridge.registerMethod('browser.open', (params, ctx) => controller.open(params, ctx.lease));
  bridge.registerMethod('browser.locate', (params, ctx) => controller.locate(params, ctx.lease));
  bridge.registerMethod('browser.preview', (params, ctx) => controller.preview(params, ctx.lease));
  bridge.registerMethod('browser.commit', (params, ctx) => controller.commit(params, ctx.lease));
  bridge.registerMethod('browser.close', (params, ctx) => controller.close(params, ctx.lease));
  bridge.registerMethod('browser.release', (_params, ctx) => {
    controller.invalidatePluginGeneration(ctx.lease.plugin_id, ctx.lease.generation);
    return { released: true };
  });

  const removeLifecycle = bridge.addLifecycleHook({
    releaseGeneration: (pluginId, generation) => controller.releaseGeneration(pluginId, generation),
    revokePlugin: (pluginId) => controller.revokePlugin(pluginId),
    onTeardown: () => controller.destroy(),
  });

  return () => {
    removeLifecycle();
    for (const method of [...ISOLATED_BROWSER_RPC_METHODS, 'browser.release']) {
      bridge.unregisterMethod(method);
    }
  };
}

export function createElectronIsolatedBrowserController(
  electronMod: typeof import('electron'),
  opts: {
    readonly getBaseUrl: () => string | null;
    readonly getTrustedOrigins: () => ReadonlySet<string>;
    readonly getBridgePort: () => number | null;
  },
): IsolatedBrowserController {
  const { BrowserWindow, session } = electronMod;
  return new IsolatedBrowserController({
    getBlockedPorts: () =>
      collectBlockedBrowserPorts(
        opts.getBaseUrl(),
        opts.getTrustedOrigins(),
        opts.getBridgePort(),
      ),
    createSession: (partition, options) =>
      session.fromPartition(partition, options) as unknown as IsolatedBrowserSessionLike,
    createWindow: (spec) =>
      new BrowserWindow({
        title: spec.title,
        width: spec.width,
        height: spec.height,
        show: spec.show,
        autoHideMenuBar: spec.autoHideMenuBar,
        fullscreenable: spec.fullscreenable,
        webPreferences: {
          ...spec.webPreferences,
          session: spec.webPreferences.session as unknown as Electron.Session,
        },
      }) as unknown as IsolatedBrowserWindowLike,
  });
}
