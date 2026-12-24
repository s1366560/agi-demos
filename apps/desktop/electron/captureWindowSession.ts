import fs from 'node:fs';
import path from 'node:path';
import {
  buildCaptureBlankDocumentHtml,
  CAPTURE_PARTITION_PREFIX,
  CAPTURE_PCM_WORKLET_URL,
  CAPTURE_WINDOW_CSP,
  CAPTURE_WINDOW_ORIGIN,
  CAPTURE_WINDOW_URL,
  isAllowedCaptureRequestUrl,
  type CaptureSessionLike,
  type CaptureWindowControllerDeps,
  type CaptureWindowLike,
  type CaptureWindowSpec,
} from './captureWindowPolicy';

export interface HardenedCaptureHooks {
  readonly partitionSuffix: string;
  readonly preloadPath: string;
  readonly isRecordingActive: () => boolean;
  readonly isAudioStreamActive: () => boolean;
}

let cachedPcmWorkletSource: string | null = null;

function resolvePcmWorkletSource(override?: string): string {
  if (typeof override === 'string' && override.length > 0) {
    return override;
  }
  if (cachedPcmWorkletSource !== null) {
    return cachedPcmWorkletSource;
  }
  const candidates = [
    path.join(__dirname, 'pcmWorklet.js'),
    path.join(__dirname, '..', 'electron', 'pcmWorklet.js'),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      cachedPcmWorkletSource = fs.readFileSync(candidate, 'utf8');
      return cachedPcmWorkletSource;
    }
  }
  throw new Error('Unable to locate pcmWorklet.js for hidden capture window');
}

function parseOrigin(raw?: string): string | null {
  if (typeof raw !== 'string' || raw.trim().length === 0) return null;
  const trimmed = raw.trim();
  if (trimmed === CAPTURE_WINDOW_ORIGIN) return CAPTURE_WINDOW_ORIGIN;
  try {
    return new URL(trimmed).origin;
  } catch {
    return null;
  }
}

function isCaptureOriginAuthorized(
  wc: unknown,
  origin?: string,
  details?: { requestingUrl?: string; securityOrigin?: string },
): boolean {
  if (origin !== undefined) {
    return parseOrigin(origin) === CAPTURE_WINDOW_ORIGIN;
  }
  if (details?.securityOrigin !== undefined) {
    return parseOrigin(details.securityOrigin) === CAPTURE_WINDOW_ORIGIN;
  }
  if (details?.requestingUrl !== undefined) {
    return parseOrigin(details.requestingUrl) === CAPTURE_WINDOW_ORIGIN;
  }
  const frameOrigin = (wc as { mainFrame?: { origin?: unknown } } | null | undefined)?.mainFrame
    ?.origin;
  return typeof frameOrigin === 'string' && parseOrigin(frameOrigin) === CAPTURE_WINDOW_ORIGIN;
}

export interface DefaultSessionPermissionLike {
  setPermissionCheckHandler(
    handler: ((wc: unknown, permission: string, origin: string) => boolean) | null,
  ): void;
  setPermissionRequestHandler(
    handler:
      | ((
          wc: unknown,
          permission: string,
          callback: (permissionGranted: boolean) => void,
        ) => void)
      | null,
  ): void;
  setDisplayMediaRequestHandler?(
    handler: ((request: unknown, callback: (streams: Record<string, never>) => void) => void) | null,
  ): void;
}

const DEFAULT_SESSION_DENIED_PERMISSIONS: ReadonlySet<string> = new Set([
  'media',
  'display-capture',
]);

/**
 * Installs fail-closed media/display-capture permission handlers on Electron's
 * `session.defaultSession` so neither the main window nor `FloatingBarView` can
 * ever silently acquire microphone or screen permissions.
 */
export function installDefaultSessionMediaDenial(
  defaultSession: DefaultSessionPermissionLike,
): void {
  defaultSession.setPermissionCheckHandler((_wc, permission) => {
    if (DEFAULT_SESSION_DENIED_PERMISSIONS.has(permission)) {
      return false;
    }
    return true;
  });
  defaultSession.setPermissionRequestHandler((_wc, permission, callback) => {
    if (DEFAULT_SESSION_DENIED_PERMISSIONS.has(permission)) {
      callback(false);
      return;
    }
    callback(true);
  });
  defaultSession.setDisplayMediaRequestHandler?.((_req, callback) => {
    callback({});
  });
}

function isMediaPermissionAllowed(
  permission: string,
  details: { mediaType?: string; mediaTypes?: string[] } | undefined,
  hooks: Pick<HardenedCaptureHooks, 'isRecordingActive' | 'isAudioStreamActive'>,
): boolean {
  if (permission === 'display-capture') {
    return hooks.isRecordingActive();
  }
  if (permission !== 'media') {
    return false;
  }
  const hasMediaTypes = Array.isArray(details?.mediaTypes) && details.mediaTypes.length > 0;
  const wantsAudio =
    details?.mediaType === 'audio' || (hasMediaTypes && details.mediaTypes!.includes('audio'));
  const wantsVideo =
    details?.mediaType === 'video' || (hasMediaTypes && details.mediaTypes!.includes('video'));
  if (!wantsAudio && !wantsVideo) {
    return false;
  }
  if (wantsAudio && !hooks.isAudioStreamActive()) {
    return false;
  }
  if (wantsVideo && !hooks.isRecordingActive()) {
    return false;
  }
  return true;
}

/**
 * Creates a fresh per-window ephemeral capture session (`ephemeral-capture-<uuid>`,
 * `cache: false`), serves the blank HTML document and pinned AudioWorklet module
 * strictly in-process on `https://capture.agistack.invalid/*` (ensuring a real
 * Chromium SecureContext for `navigator.mediaDevices` and `AudioContext.audioWorklet`
 * with zero external network egress), and locks down navigation, popups, downloads,
 * and media permissions exclusively to `CAPTURE_WINDOW_ORIGIN`.
 */
export function createHardenedCaptureSessionAndWindow(
  deps: CaptureWindowControllerDeps,
  hooks: HardenedCaptureHooks,
): { partition: string; session: CaptureSessionLike; win: CaptureWindowLike } {
  const partition = `${CAPTURE_PARTITION_PREFIX}${hooks.partitionSuffix}`;
  const isolatedSession = deps.createSession(partition, { cache: false });

  isolatedSession.protocol.handle('https', (request) => {
    const url = typeof request.url === 'string' ? request.url.trim() : '';
    if (url === CAPTURE_WINDOW_URL) {
      return new Response(buildCaptureBlankDocumentHtml(), {
        status: 200,
        headers: {
          'Content-Type': 'text/html; charset=utf-8',
          'Content-Security-Policy': CAPTURE_WINDOW_CSP,
          'Cache-Control': 'no-store',
        },
      });
    }
    if (url === CAPTURE_PCM_WORKLET_URL) {
      return new Response(resolvePcmWorkletSource(deps.pcmWorkletSource), {
        status: 200,
        headers: {
          'Content-Type': 'application/javascript; charset=utf-8',
          'Content-Security-Policy': CAPTURE_WINDOW_CSP,
          'Cache-Control': 'no-store',
        },
      });
    }
    return new Response('Forbidden', {
      status: 403,
      headers: { 'Content-Type': 'text/plain; charset=utf-8' },
    });
  });

  isolatedSession.setPermissionCheckHandler((wc, permission, origin, details) => {
    if (!isCaptureOriginAuthorized(wc, origin, details)) {
      return false;
    }
    return isMediaPermissionAllowed(permission, details, hooks);
  });

  isolatedSession.setPermissionRequestHandler((wc, permission, callback, details) => {
    if (!isCaptureOriginAuthorized(wc, undefined, details)) {
      callback(false);
      return;
    }
    callback(isMediaPermissionAllowed(permission, details, hooks));
  });

  isolatedSession.setDevicePermissionHandler?.(() => false);
  isolatedSession.on('will-download', (event) => event.preventDefault());
  isolatedSession.webRequest.onBeforeRequest(({ url }, callback) => {
    callback({ cancel: !isAllowedCaptureRequestUrl(url) });
  });
  isolatedSession.webRequest.onHeadersReceived((details, callback) => {
    const headers = details.responseHeaders ?? {};
    const existingKey =
      Object.keys(headers).find((k) => k.toLowerCase() === 'content-security-policy') ??
      'Content-Security-Policy';
    callback({
      responseHeaders: { ...headers, [existingKey]: [CAPTURE_WINDOW_CSP] },
    });
  });

  const spec: CaptureWindowSpec = {
    width: 1,
    height: 1,
    show: false,
    frame: false,
    focusable: false,
    skipTaskbar: true,
    resizable: false,
    autoHideMenuBar: true,
    fullscreenable: false,
    partition,
    partitionCache: false,
    csp: CAPTURE_WINDOW_CSP,
    webPreferences: {
      session: isolatedSession,
      preload: hooks.preloadPath,
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
      nodeIntegrationInWorker: false,
      nodeIntegrationInSubFrames: false,
      webviewTag: false,
      devTools: false,
      navigateOnDragDrop: false,
      disableDialogs: true,
      spellcheck: false,
      backgroundThrottling: false,
      webSecurity: true,
      allowRunningInsecureContent: false,
    },
  };

  const win = deps.createWindow(spec);
  win.removeMenu?.();
  const wc = win.webContents;
  wc.setWindowOpenHandler(() => ({ action: 'deny' }));
  wc.setWebRTCIPHandlingPolicy('disable_non_proxied_udp');
  const prevent = (event: unknown): void => {
    (event as { preventDefault?: () => void })?.preventDefault?.();
  };
  wc.on('will-navigate', prevent);
  wc.on('will-redirect', prevent);
  wc.on('will-attach-webview', prevent);

  return { partition, session: isolatedSession, win };
}

export interface ManagedCaptureWindowLike {
  readonly partition: string;
  readonly session: CaptureSessionLike;
  readonly win: CaptureWindowLike;
  readonly readyPromise: Promise<void>;
  ready: boolean;
  cleanedUp: boolean;
  cleanupPromise: Promise<void> | null;
}

/**
 * Destroys the hidden capture window once and clears its ephemeral partition
 * storage/cache/connections, assigning `cleanupPromise` BEFORE synchronous
 * `win.destroy()` so re-entrant `'closed'` events share the exact same task.
 */
export function teardownManagedCaptureWindow(
  entry: ManagedCaptureWindowLike,
  pendingCleanups: Set<Promise<void>>,
  onMarkCleaned: () => void,
): Promise<void> {
  if (entry.cleanupPromise) {
    return entry.cleanupPromise;
  }
  entry.cleanedUp = true;
  entry.ready = false;
  onMarkCleaned();

  let finish!: () => void;
  const task = new Promise<void>((resolve) => {
    finish = resolve;
  });
  entry.cleanupPromise = task;
  pendingCleanups.add(task);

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
    safeCall(() => entry.session.protocol.unhandle?.('https')),
    safeCall(() => entry.session.closeAllConnections?.()),
    safeCall(() => entry.session.clearCache?.()),
    safeCall(() => entry.session.clearStorageData?.()),
    safeCall(() => entry.session.clearData?.()),
  ]).finally(() => {
    pendingCleanups.delete(task);
    finish();
  });

  return task;
}
