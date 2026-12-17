import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron';

export interface DesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
  safeMode?: boolean;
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
});
