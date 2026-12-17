import type { LocalRecovery } from '@agistack/plugin-ui-sdk';
export interface AgiStackDesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
}

export interface AgiStackDesktopBridge {
  reportRestore?: (stage: string, result: string, elapsedMs: number) => Promise<void>;
  startupRecovery?: () => Promise<void>;
  recovery?: (key: string, update?: unknown) => Promise<LocalRecovery>;
  panelState?: (key: string, value?: string) => Promise<string | null>;
  getInfo: () => Promise<AgiStackDesktopInfo>;
  openExternal: (url: string) => Promise<boolean>;
  pickWorkspace?: () => Promise<string | null>;
  pickWorkspaceFolders?: () => Promise<string[]>;
  revealPath?: (targetPath: string) => Promise<boolean>;
  openPathInApp?: (targetPath: string, appName?: string) => Promise<boolean>;
  setThemeSource?: (source: 'light' | 'dark' | 'system') => Promise<boolean>;
  setLocale?: (locale: string) => Promise<boolean>;
  onWorkspacePicked?: (cb: (workspacePath: string, selected?: string[]) => void) => () => void;
  onFoldersAdded?: (cb: (folderPaths: string[]) => void) => () => void;
  onMenuCommand?: (cb: (command: string) => void) => () => void;
}

declare global {
  interface Window {
    agistackDesktop?: AgiStackDesktopBridge;
  }
}

export {};
