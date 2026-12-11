export interface AgiStackDesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
}

export interface AgiStackDesktopBridge {
  getInfo: () => Promise<AgiStackDesktopInfo>;
  openExternal: (url: string) => Promise<boolean>;
  pickWorkspace?: () => Promise<string | null>;
  pickWorkspaceFolders?: () => Promise<string[]>;
  revealPath?: (targetPath: string) => Promise<boolean>;
  openPathInApp?: (targetPath: string, appName?: string) => Promise<boolean>;
  setThemeSource?: (source: 'light' | 'dark' | 'system') => Promise<boolean>;
  setLocale?: (locale: string) => Promise<boolean>;
  onWorkspacePicked?: (cb: (workspacePath: string) => void) => () => void;
  onFoldersAdded?: (cb: (folderPaths: string[]) => void) => () => void;
  onMenuCommand?: (cb: (command: string) => void) => () => void;
}

declare global {
  interface Window {
    agistackDesktop?: AgiStackDesktopBridge;
  }
}

export {};
