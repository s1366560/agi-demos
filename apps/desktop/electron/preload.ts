import { contextBridge, ipcRenderer } from 'electron';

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
});
