export function makeDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

export function createFakeCaptureHarness(
  captureWindow,
  {
    deferClearStorage = false,
    sources,
    getSourcesHook,
    loadUrlHook,
    stopFlushTimeoutMs,
    safetyGraceMs,
  } = {},
) {
  const sessions = [];
  const windows = [];
  const ipcListeners = new Map();

  const ipcMain = {
    on(channel, listener) {
      const list = ipcListeners.get(channel) ?? [];
      list.push(listener);
      ipcListeners.set(channel, list);
    },
    removeListener(channel, listener) {
      const list = ipcListeners.get(channel) ?? [];
      const next = list.filter((fn) => fn !== listener);
      if (next.length === 0) {
        ipcListeners.delete(channel);
      } else {
        ipcListeners.set(channel, next);
      }
    },
    emit(channel, event, payload) {
      for (const fn of [...(ipcListeners.get(channel) ?? [])]) {
        fn(event, payload);
      }
    },
  };

  const createSession = (partition, options) => {
    let onBeforeRequest = null;
    let onHeadersReceived = null;
    let permissionCheckHandler = null;
    let permissionRequestHandler = null;
    let devicePermissionHandler = null;
    const protocolHandlers = new Map();
    const listeners = new Map();
    const clearStorageDeferred = deferClearStorage ? makeDeferred() : null;
    const calls = {
      protocolUnhandle: 0,
      closeAllConnections: 0,
      clearCache: 0,
      clearStorageData: 0,
      clearData: 0,
    };

    const sess = {
      partition,
      options,
      calls,
      protocolHandlers,
      clearStorageDeferred,
      get willDownloadListenerCount() {
        return (listeners.get('will-download') ?? []).length;
      },
      get onBeforeRequest() {
        return onBeforeRequest;
      },
      get onHeadersReceived() {
        return onHeadersReceived;
      },
      get permissionCheckHandler() {
        return permissionCheckHandler;
      },
      get permissionRequestHandler() {
        return permissionRequestHandler;
      },
      get devicePermissionHandler() {
        return devicePermissionHandler;
      },
      protocol: {
        handle(scheme, handler) {
          protocolHandlers.set(scheme, handler);
        },
        unhandle(scheme) {
          calls.protocolUnhandle += 1;
          protocolHandlers.delete(scheme);
        },
      },
      setPermissionCheckHandler(fn) {
        permissionCheckHandler = fn;
      },
      setPermissionRequestHandler(fn) {
        permissionRequestHandler = fn;
      },
      setDevicePermissionHandler(fn) {
        devicePermissionHandler = fn;
      },
      on(event, listener) {
        const list = listeners.get(event) ?? [];
        list.push(listener);
        listeners.set(event, list);
      },
      emit(event, ...args) {
        for (const fn of listeners.get(event) ?? []) {
          fn(...args);
        }
      },
      webRequest: {
        onBeforeRequest(fn) {
          onBeforeRequest = fn;
        },
        onHeadersReceived(fn) {
          onHeadersReceived = fn;
        },
      },
      async closeAllConnections() {
        calls.closeAllConnections += 1;
      },
      async clearCache() {
        calls.clearCache += 1;
      },
      async clearStorageData() {
        calls.clearStorageData += 1;
        if (clearStorageDeferred) {
          await clearStorageDeferred.promise;
        }
      },
      async clearData() {
        calls.clearData += 1;
      },
    };
    sessions.push(sess);
    return sess;
  };

  let nextWcId = 700;
  const createWindow = (spec) => {
    const wcId = nextWcId++;
    let destroyed = false;
    let loadedUrl = '';
    const sentMessages = [];
    const winListeners = new Map();
    const wcListeners = new Map();
    const mainFrame = {
      url: captureWindow.CAPTURE_WINDOW_URL,
      origin: captureWindow.CAPTURE_WINDOW_ORIGIN,
    };
    mainFrame.top = mainFrame;

    const emit = (map, event, ...args) => {
      for (const fn of [...(map.get(event) ?? [])]) {
        fn(...args);
      }
    };

    const win = {
      spec,
      sentMessages,
      webContents: {
        id: wcId,
        mainFrame,
        isDestroyed: () => destroyed,
        send(channel, payload) {
          sentMessages.push({ channel, payload });
        },
        setWindowOpenHandler(fn) {
          win.windowOpenHandler = fn;
        },
        setWebRTCIPHandlingPolicy(policy) {
          win.webrtcPolicy = policy;
        },
        on(event, fn) {
          const list = wcListeners.get(event) ?? [];
          list.push(fn);
          wcListeners.set(event, list);
        },
        once(event, fn) {
          const wrapped = (...args) => {
            const list = wcListeners.get(event) ?? [];
            wcListeners.set(
              event,
              list.filter((item) => item !== wrapped),
            );
            fn(...args);
          };
          const list = wcListeners.get(event) ?? [];
          list.push(wrapped);
          wcListeners.set(event, list);
        },
        emit(event, ...args) {
          emit(wcListeners, event, ...args);
        },
      },
      async loadURL(url) {
        if (loadUrlHook) {
          await loadUrlHook(url, win);
        }
        loadedUrl = url;
        mainFrame.url = url;
        try {
          mainFrame.origin = new URL(url).origin;
        } catch {
          mainFrame.origin = 'null';
        }
        emit(wcListeners, 'did-finish-load');
      },
      get loadedUrl() {
        return loadedUrl;
      },
      isDestroyed: () => destroyed,
      destroy() {
        if (destroyed) return;
        destroyed = true;
        emit(winListeners, 'closed');
      },
      on(event, fn) {
        const list = winListeners.get(event) ?? [];
        list.push(fn);
        winListeners.set(event, list);
      },
      once(event, fn) {
        const wrapped = (...args) => {
          const list = winListeners.get(event) ?? [];
          winListeners.set(
            event,
            list.filter((item) => item !== wrapped),
          );
          fn(...args);
        };
        const list = winListeners.get(event) ?? [];
        list.push(wrapped);
        winListeners.set(event, list);
      },
      removeMenu() {
        win.menuRemoved = true;
      },
    };
    windows.push(win);
    return win;
  };

  const getDesktopSources = async (opts) => {
    if (getSourcesHook) {
      return await getSourcesHook(opts);
    }
    if (sources) return sources;
    if (opts.types.includes('window')) {
      return [{ id: 'window:42:0', name: 'Demo Window', display_id: '1' }];
    }
    return [{ id: 'screen:1:0', name: 'Primary Display', display_id: '1' }];
  };

  return {
    sessions,
    windows,
    ipcMain,
    ipcListeners,
    deps: {
      ipcMain,
      createSession,
      createWindow,
      getDesktopSources,
      ...(stopFlushTimeoutMs !== undefined ? { stopFlushTimeoutMs } : {}),
      ...(safetyGraceMs !== undefined ? { safetyGraceMs } : {}),
    },
  };
}
