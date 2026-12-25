import type { LocalRecovery } from '@agistack/plugin-ui-sdk';
export interface AgiStackDesktopInfo {
  platform: string;
  appVersion: string;
  hostUrl: string;
  profile: string;
}

export type DesktopUpdateTrack = 'stable' | 'beta';
export type DesktopUpdateCapabilityMode = 'auto' | 'notify-only' | 'disabled';
export type DesktopUpdateStatusPhase =
  | 'idle'
  | 'checking'
  | 'available'
  | 'downloading'
  | 'downloaded'
  | 'not-available'
  | 'error'
  | 'unsupported';
export type DesktopUpdateErrorCode =
  | 'network_error'
  | 'verification_failed'
  | 'signature_unsupported'
  | 'download_failed'
  | 'no_published_release'
  | 'install_failed';

export interface DesktopUpdateProgress {
  percent: number;
  bytesPerSecond: number;
  transferred: number;
  total: number;
}

export interface DesktopUpdatePreferences {
  track: DesktopUpdateTrack;
  autoCheck: boolean;
  autoDownload: boolean;
}

export interface DesktopUpdateState {
  currentVersion: string;
  capability: DesktopUpdateCapabilityMode;
  phase: DesktopUpdateStatusPhase;
  availableVersion: string | null;
  downloadedVersion: string | null;
  releaseUrl: string | null;
  progress: DesktopUpdateProgress | null;
  lastCheckedAt: string | null;
  errorCode: DesktopUpdateErrorCode | null;
  errorMessage: string | null;
  preferences: DesktopUpdatePreferences;
  osSigned: boolean;
  releaseRepo: string;
}

export interface DesktopUpdaterBridge {
  getState: () => Promise<DesktopUpdateState>;
  checkForUpdates: () => Promise<DesktopUpdateState>;
  downloadUpdate: () => Promise<DesktopUpdateState>;
  installAndRestart: () => Promise<boolean>;
  setPreferences: (
    patch: Partial<DesktopUpdatePreferences>,
  ) => Promise<DesktopUpdatePreferences>;
  openReleasePage: () => Promise<boolean>;
  onStateChange: (cb: (state: DesktopUpdateState) => void) => () => void;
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
  /**
   * Opens a validated workspace file with the OS default application only.
   * Passing an explicit non-empty `appName` is unsupported and returns `false`
   * fail-closed instead of silently falling back to the OS default app.
   */
  openPathInApp?: (targetPath: string, appName?: string) => Promise<boolean>;
  setThemeSource?: (source: 'light' | 'dark' | 'system') => Promise<boolean>;
  setLocale?: (locale: string) => Promise<boolean>;
  onWorkspacePicked?: (cb: (workspacePath: string, selected?: string[]) => void) => () => void;
  onFoldersAdded?: (cb: (folderPaths: string[]) => void) => () => void;
  onMenuCommand?: (cb: (command: string) => void) => () => void;
  updater?: DesktopUpdaterBridge;
}

declare global {
  interface Window {
    agistackDesktop?: AgiStackDesktopBridge;
  }
}

export {};
