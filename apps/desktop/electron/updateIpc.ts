import {
  isAllowedReleaseUrl,
  validatePreferencesPatch,
  type DesktopUpdateState,
} from './updaterConfig';
import type { DesktopUpdateManager } from './updateManager';

export const DEFAULT_UPDATE_BROADCAST_THROTTLE_MS = 250;

export interface BindDesktopUpdateIpcDeps {
  readonly ipcMain: Pick<Electron.IpcMain, 'handle'>;
  readonly assertTrustedSender: (event: Electron.IpcMainInvokeEvent) => void;
  readonly manager: Pick<
    DesktopUpdateManager,
    | 'getState'
    | 'checkForUpdates'
    | 'downloadUpdate'
    | 'installAndRestart'
    | 'setPreferences'
    | 'openReleasePage'
  >;
  readonly getWebContents: () => {
    isDestroyed(): boolean;
    send(channel: string, ...args: unknown[]): void;
  } | null;
  readonly throttleMs?: number;
}

export function bindDesktopUpdateIpc(deps: BindDesktopUpdateIpcDeps): {
  broadcastState(state: DesktopUpdateState): void;
  dispose(): void;
} {
  deps.ipcMain.handle('desktop:update-get-state', (event) => {
    deps.assertTrustedSender(event);
    return deps.manager.getState();
  });

  deps.ipcMain.handle('desktop:update-check', async (event) => {
    deps.assertTrustedSender(event);
    return deps.manager.checkForUpdates('manual');
  });

  deps.ipcMain.handle('desktop:update-download', async (event) => {
    deps.assertTrustedSender(event);
    return deps.manager.downloadUpdate();
  });

  deps.ipcMain.handle('desktop:update-install', async (event) => {
    deps.assertTrustedSender(event);
    return deps.manager.installAndRestart();
  });

  deps.ipcMain.handle('desktop:update-set-preferences', async (event, patch: unknown) => {
    deps.assertTrustedSender(event);
    const validated = validatePreferencesPatch(patch);
    return deps.manager.setPreferences(validated);
  });

  deps.ipcMain.handle('desktop:update-open-release', async (event, rawUrl?: unknown) => {
    deps.assertTrustedSender(event);
    const state = deps.manager.getState();
    if (rawUrl !== undefined) {
      if (!isAllowedReleaseUrl(rawUrl, state.releaseRepo)) return false;
      return deps.manager.openReleasePage(rawUrl);
    }
    if (state.releaseUrl !== null && !isAllowedReleaseUrl(state.releaseUrl, state.releaseRepo)) {
      return false;
    }
    return deps.manager.openReleasePage();
  });

  const throttleMs = Math.max(1, deps.throttleMs ?? DEFAULT_UPDATE_BROADCAST_THROTTLE_MS);
  let disposed = false;
  let lastDownloadingSentAt = -Infinity;
  let pendingState: DesktopUpdateState | null = null;
  let pendingTimer: ReturnType<typeof setTimeout> | null = null;

  const sendNow = (state: DesktopUpdateState): void => {
    if (disposed) return;
    const wc = deps.getWebContents();
    if (!wc || wc.isDestroyed()) return;
    wc.send('desktop:update-state', state);
  };

  const clearPending = (): void => {
    if (pendingTimer !== null) {
      clearTimeout(pendingTimer);
      pendingTimer = null;
    }
    pendingState = null;
  };

  const broadcastState = (state: DesktopUpdateState): void => {
    if (disposed) return;
    if (state.phase !== 'downloading') {
      clearPending();
      lastDownloadingSentAt = -Infinity;
      sendNow(state);
      return;
    }

    const now = Date.now();
    const elapsed = now - lastDownloadingSentAt;
    if (elapsed >= throttleMs) {
      clearPending();
      lastDownloadingSentAt = now;
      sendNow(state);
      return;
    }

    pendingState = state;
    if (pendingTimer === null) {
      pendingTimer = setTimeout(() => {
        pendingTimer = null;
        if (disposed || !pendingState) return;
        const next = pendingState;
        pendingState = null;
        lastDownloadingSentAt = Date.now();
        sendNow(next);
      }, Math.max(1, throttleMs - elapsed));
      pendingTimer.unref();
    }
  };

  const dispose = (): void => {
    disposed = true;
    clearPending();
  };

  return { broadcastState, dispose };
}
