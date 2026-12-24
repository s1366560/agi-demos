import {
  ISOLATED_BROWSER_CSP,
  isSameIsolatedOrigin,
  type IsolatedBrowserControllerDeps,
  type IsolatedBrowserSessionLike,
  type IsolatedBrowserWindowLike,
} from './isolatedBrowserPolicy';

export interface HardenedWindowHooks {
  readonly origin: string;
  readonly partition: string;
  readonly getBlockedPorts: () => ReadonlySet<number>;
  readonly onDirty: () => void;
  readonly onOriginViolation: () => void;
  readonly onClosed: () => void;
}

export function createHardenedIsolatedSessionAndWindow(
  deps: IsolatedBrowserControllerDeps,
  hooks: HardenedWindowHooks,
): { session: IsolatedBrowserSessionLike; win: IsolatedBrowserWindowLike } {
  const { origin, partition, getBlockedPorts } = hooks;
  const isolatedSession = deps.createSession(partition, { cache: false });

  isolatedSession.setPermissionCheckHandler(() => false);
  isolatedSession.setPermissionRequestHandler((_wc, _permission, callback) => callback(false));
  isolatedSession.setDevicePermissionHandler?.(() => false);
  isolatedSession.setDisplayMediaRequestHandler?.((_req, callback) => callback({}));
  isolatedSession.on('will-download', (event) => event.preventDefault());
  isolatedSession.webRequest.onBeforeRequest(({ url, resourceType }, callback) => {
    const allowed =
      resourceType !== 'subFrame' && isSameIsolatedOrigin(url, origin, getBlockedPorts());
    callback({ cancel: !allowed });
  });
  isolatedSession.webRequest.onHeadersReceived((details, callback) => {
    if (details.resourceType !== 'mainFrame') {
      callback({});
      return;
    }
    const headers = details.responseHeaders ?? {};
    const existingKey =
      Object.keys(headers).find((k) => k.toLowerCase() === 'content-security-policy') ??
      'Content-Security-Policy';
    callback({
      responseHeaders: {
        ...headers,
        [existingKey]: [...(headers[existingKey] ?? []), ISOLATED_BROWSER_CSP],
      },
    });
  });

  const win = deps.createWindow({
    title: origin,
    width: 1180,
    height: 800,
    show: false,
    autoHideMenuBar: true,
    fullscreenable: false,
    webPreferences: {
      session: isolatedSession,
      preload: undefined,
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
  });

  const wc = win.webContents;
  win.removeMenu?.();
  win.on('page-title-updated', (event: unknown) => {
    (event as { preventDefault?: () => void })?.preventDefault?.();
  });
  wc.setWindowOpenHandler(() => ({ action: 'deny' }));
  wc.setWebRTCIPHandlingPolicy('disable_non_proxied_udp');

  const preventEvent = (event: unknown): void => {
    (event as { preventDefault?: () => void })?.preventDefault?.();
  };
  wc.on('will-attach-webview', preventEvent);
  wc.on('will-prevent-unload', preventEvent);
  wc.on('login', (event: unknown, _d: unknown, _i: unknown, cb: unknown) => {
    preventEvent(event);
    if (typeof cb === 'function') (cb as () => void)();
  });
  wc.on('select-client-certificate', (event: unknown, _u: unknown, _c: unknown, cb: unknown) => {
    preventEvent(event);
    if (typeof cb === 'function') (cb as () => void)();
  });
  wc.on('select-bluetooth-device', (event: unknown, _d: unknown, cb: unknown) => {
    preventEvent(event);
    if (typeof cb === 'function') (cb as (id: string) => void)('');
  });

  const guardNavEvent = (event: unknown, navUrl?: unknown): void => {
    const ev = event as { isMainFrame?: boolean; url?: string; preventDefault?: () => void };
    const targetUrl = typeof navUrl === 'string' ? navUrl : ev.url;
    const isMain = ev.isMainFrame !== undefined ? ev.isMainFrame : true;
    if (!isMain || !isSameIsolatedOrigin(targetUrl, origin, getBlockedPorts())) {
      ev.preventDefault?.();
    }
  };
  wc.on('will-navigate', guardNavEvent);
  wc.on('will-frame-navigate', guardNavEvent);
  wc.on('will-redirect', guardNavEvent);
  wc.on('did-navigate', (_event: unknown, url: unknown) => {
    hooks.onDirty();
    if (!isSameIsolatedOrigin(url, origin, getBlockedPorts())) {
      hooks.onOriginViolation();
    }
  });

  wc.on('before-input-event', hooks.onDirty);
  wc.on('did-start-navigation', hooks.onDirty);
  wc.on('did-navigate-in-page', hooks.onDirty);
  wc.on('render-process-gone', hooks.onDirty);
  win.once('closed', hooks.onClosed);

  return { session: isolatedSession, win };
}
