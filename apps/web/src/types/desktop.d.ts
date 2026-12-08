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
  onWorkspacePicked?: (cb: (workspacePath: string) => void) => () => void;
  onMenuCommand?: (cb: (command: string) => void) => () => void;
}

declare global {
  interface Window {
    agistackDesktop?: AgiStackDesktopBridge;
  }
}

export {};
