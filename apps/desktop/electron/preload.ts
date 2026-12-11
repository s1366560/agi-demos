import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron';

export interface DesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
  safeMode?: boolean;
}

contextBridge.exposeInMainWorld('agistackDesktop', {
  getInfo: (): Promise<DesktopInfo> => ipcRenderer.invoke('desktop:get-info'),
  openExternal: (url: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:open-external', url),
  pickWorkspace: (): Promise<string | null> => ipcRenderer.invoke('desktop:pick-workspace'),
  revealPath: (targetPath: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:reveal-path', targetPath),
  openPathInApp: (targetPath: string, appName?: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:open-in-app', targetPath, appName ?? null),
  setThemeSource: (source: 'light' | 'dark' | 'system'): Promise<boolean> =>
    ipcRenderer.invoke('desktop:set-theme-source', source),
  setLocale: (locale: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:set-locale', locale),
  onWorkspacePicked: (cb: (workspacePath: string) => void): (() => void) => {
    const listener = (_event: IpcRendererEvent, workspacePath: unknown): void => {
      if (typeof workspacePath === 'string' && workspacePath.length > 0) {
        cb(workspacePath);
      }
    };
    ipcRenderer.on('desktop:workspace-picked', listener);
    return () => ipcRenderer.removeListener('desktop:workspace-picked', listener);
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
