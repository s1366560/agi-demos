import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron';

export interface DesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
}

contextBridge.exposeInMainWorld('agistackDesktop', {
  getInfo: (): Promise<DesktopInfo> => ipcRenderer.invoke('desktop:get-info'),
  openExternal: (url: string): Promise<boolean> =>
    ipcRenderer.invoke('desktop:open-external', url),
  pickWorkspace: (): Promise<string | null> => ipcRenderer.invoke('desktop:pick-workspace'),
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
