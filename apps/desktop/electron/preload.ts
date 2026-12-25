import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron';
import type { DesktopUpdatePreferences, DesktopUpdateState } from './updaterConfig';

export interface DesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
  safeMode?: boolean;
}

const UPDATE_CAPABILITIES = new Set(['auto', 'notify-only', 'disabled']);
const UPDATE_PHASES = new Set([
  'idle',
  'checking',
  'available',
  'downloading',
  'downloaded',
  'not-available',
  'error',
  'unsupported',
]);
const UPDATE_TRACKS = new Set(['stable', 'beta']);

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === 'string';
}

function isDesktopUpdateState(value: unknown): value is DesktopUpdateState {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const rec = value as Record<string, unknown>;
  if (
    typeof rec.currentVersion !== 'string' ||
    typeof rec.capability !== 'string' || !UPDATE_CAPABILITIES.has(rec.capability) ||
    typeof rec.phase !== 'string' || !UPDATE_PHASES.has(rec.phase) ||
    !isNullableString(rec.availableVersion) ||
    !isNullableString(rec.downloadedVersion) ||
    !isNullableString(rec.releaseUrl) ||
    !isNullableString(rec.lastCheckedAt) ||
    !isNullableString(rec.errorCode) ||
    !isNullableString(rec.errorMessage) ||
    typeof rec.osSigned !== 'boolean' ||
    typeof rec.releaseRepo !== 'string'
  ) {
    return false;
  }
  if (rec.progress !== null) {
    if (!rec.progress || typeof rec.progress !== 'object' || Array.isArray(rec.progress)) {
      return false;
    }
    const pr = rec.progress as Record<string, unknown>;
    if (
      typeof pr.percent !== 'number' ||
      typeof pr.bytesPerSecond !== 'number' ||
      typeof pr.transferred !== 'number' ||
      typeof pr.total !== 'number'
    ) {
      return false;
    }
  }
  const prefs = rec.preferences;
  if (!prefs || typeof prefs !== 'object' || Array.isArray(prefs)) return false;
  const p = prefs as Record<string, unknown>;
  return (
    typeof p.track === 'string' && UPDATE_TRACKS.has(p.track) &&
    typeof p.autoCheck === 'boolean' &&
    typeof p.autoDownload === 'boolean'
  );
}

contextBridge.exposeInMainWorld('agistackDesktop', {
  reportRestore: (stage: string, result: string, elapsed: number) =>
    ipcRenderer.invoke('desktop:restore-stage', stage, result, elapsed),
  startupRecovery: () => ipcRenderer.invoke('desktop:startup-recovery'),
  recovery: (key: string, update?: unknown) => ipcRenderer.invoke('desktop:recovery', key, update),
  panelState: (key: string, value?: string): Promise<string | null> =>
    ipcRenderer.invoke('desktop:panel-state', key, value),
  getInfo: (): Promise<DesktopInfo> => ipcRenderer.invoke('desktop:get-info'),
  openExternal: (url: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:open-external', url),
  pickWorkspace: (): Promise<string | null> => ipcRenderer.invoke('desktop:pick-workspace'),
  pickWorkspaceFolders: (): Promise<string[]> =>
    ipcRenderer.invoke('desktop:pick-workspace-folders'),
  revealPath: (targetPath: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:reveal-path', targetPath),
  // Opens a validated workspace file with the OS default application only;
  // explicit non-empty appName targets are unsupported and fail closed (false).
  openPathInApp: (targetPath: string, appName?: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:open-in-app', targetPath, appName ?? null),
  setThemeSource: (source: 'light' | 'dark' | 'system'): Promise<boolean> =>
    ipcRenderer.invoke('desktop:set-theme-source', source),
  setLocale: (locale: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:set-locale', locale),
  onWorkspacePicked: (cb: (workspacePath: string, selected?: string[]) => void): (() => void) => {
    const listener = (_event: IpcRendererEvent, workspacePath: unknown): void => {
      if (typeof workspacePath === 'string' && workspacePath.length > 0) {
        cb(workspacePath);
      } else if (Array.isArray(workspacePath) && workspacePath.length &&
        workspacePath.every(p => typeof p === 'string' && p.length > 0)) {
        cb(workspacePath[0], workspacePath);
      }
    };
    ipcRenderer.on('desktop:workspace-picked', listener);
    return () => ipcRenderer.removeListener('desktop:workspace-picked', listener);
  },
  onFoldersAdded: (cb: (folderPaths: string[]) => void): (() => void) => {
    const listener = (_event: IpcRendererEvent, folderPaths: unknown): void => {
      if (Array.isArray(folderPaths)) {
        const clean = folderPaths.filter(
          (item): item is string => typeof item === 'string' && item.length > 0,
        );
        if (clean.length > 0) cb(clean);
      }
    };
    ipcRenderer.on('desktop:folders-added', listener);
    return () => ipcRenderer.removeListener('desktop:folders-added', listener);
  },
  onMenuCommand: (cb: (command: string) => void): (() => void) => {
    const listener = (_event: IpcRendererEvent, command: unknown): void => {
      if (typeof command === 'string') {
        cb(command);
      }
    };
    ipcRenderer.on('desktop:menu-command', listener);
    return () => ipcRenderer.removeListener('desktop:menu-command', listener);
  },
  updater: {
    getState: (): Promise<DesktopUpdateState> =>
      ipcRenderer.invoke('desktop:update-get-state'),
    checkForUpdates: (): Promise<DesktopUpdateState> =>
      ipcRenderer.invoke('desktop:update-check'),
    downloadUpdate: (): Promise<DesktopUpdateState> =>
      ipcRenderer.invoke('desktop:update-download'),
    installAndRestart: (): Promise<boolean> =>
      ipcRenderer.invoke('desktop:update-install'),
    setPreferences: (
      patch: Partial<DesktopUpdatePreferences>,
    ): Promise<DesktopUpdatePreferences> =>
      ipcRenderer.invoke('desktop:update-set-preferences', patch),
    openReleasePage: (): Promise<boolean> =>
      ipcRenderer.invoke('desktop:update-open-release'),
    onStateChange: (cb: (state: DesktopUpdateState) => void): (() => void) => {
      const listener = (_event: IpcRendererEvent, state: unknown): void => {
        if (isDesktopUpdateState(state)) {
          cb(state);
        }
      };
      ipcRenderer.on('desktop:update-state', listener);
      return () => ipcRenderer.removeListener('desktop:update-state', listener);
    },
  },
});
