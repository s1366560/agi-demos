import { contextBridge, ipcRenderer } from 'electron';

function finiteDimension(value: unknown, min: number, max: number): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    return null;
  }
  return Math.max(min, Math.min(max, Math.round(value)));
}

// Floating bar exposes strictly 3 non-privileged surface channels.
// Zero approval, workspace, shell, or media IPC is exposed here.
contextBridge.exposeInMainWorld('agistackSurfaceBar', {
  resize: (width: number, height: number): Promise<boolean> => {
    const safeWidth = finiteDimension(width, 200, 1400);
    const safeHeight = finiteDimension(height, 44, 800);
    if (safeWidth === null || safeHeight === null) {
      return Promise.resolve(false);
    }
    return ipcRenderer.invoke('surface:bar-resize', { width: safeWidth, height: safeHeight });
  },
  hide: (): Promise<boolean> => ipcRenderer.invoke('surface:bar-hide'),
  focusMain: (): Promise<boolean> => ipcRenderer.invoke('surface:focus-main'),
});
