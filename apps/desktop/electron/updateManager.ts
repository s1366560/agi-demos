import path from 'node:path';
import type { BoundedLogBuffer } from './hostRecovery';
import { redactSecrets } from './hostRecovery';
import {
  buildReleaseTagUrl, detectUpdateCapability, isAllowedReleaseUrl, loadUpdatePreferences,
  readBuildMeta, resolveUpdateChannel, saveUpdatePreferences, validatePreferencesPatch,
  type DesktopUpdatePreferences, type DesktopUpdateProgress, type DesktopUpdateState,
  type UpdateCapabilityMode, type UpdateErrorCode, type UpdateStatusPhase,
} from './updaterConfig';
import {
  loadTrustedUpdateKeys, resolveManifestUrls, UpdateVerificationError, verifyRemoteUpdateManifest,
  type UpdateInfoLike, type VerifiedManifestResult, type VerifyRemoteManifestOptions,
} from './updateSignature';

export { isAllowedReleaseUrl, validatePreferencesPatch } from './updaterConfig';
export const STARTUP_CHECK_DELAY_MS = 15_000;
export const PERIODIC_CHECK_INTERVAL_MS = 6 * 60 * 60 * 1_000;
export const BACKGROUND_RETRY_DELAY_MS = 2_000;

export interface AutoUpdaterAdapter {
  autoDownload: boolean; autoInstallOnAppQuit: boolean; allowDowngrade: boolean;
  allowPrerelease: boolean; channel: string | null; forceDevUpdateConfig?: boolean;
  setFeedURL(options: Record<string, unknown> | string): void;
  checkForUpdates(): Promise<unknown>; downloadUpdate(): Promise<unknown>;
  quitAndInstall(isSilent?: boolean, isForceRunAfter?: boolean): void;
  on(event: string, listener: (...args: unknown[]) => void): unknown;
  off?(event: string, listener: (...args: unknown[]) => void): unknown;
  removeListener?(event: string, listener: (...args: unknown[]) => void): unknown;
}

export function createElectronAutoUpdaterAdapter(): AutoUpdaterAdapter {
  // Lazy require keeps unit tests runnable under plain Node without Electron.
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  return (require('electron-updater') as { autoUpdater: unknown }).autoUpdater as AutoUpdaterAdapter;
}

export interface DesktopUpdateManagerDeps {
  readonly currentVersion: string; readonly platform: NodeJS.Platform; readonly arch: string;
  readonly isPackaged: boolean; readonly execPath: string; readonly resourcesPath: string;
  readonly dataDir: string; readonly env: NodeJS.ProcessEnv; readonly argv: readonly string[];
  readonly logBuffer: Pick<BoundedLogBuffer, 'pushLine'>;
  readonly stopHost: () => Promise<void>; readonly restartHost: () => Promise<void>;
  readonly beginUpdateQuit: () => void; readonly endUpdateQuit: () => void;
  readonly openExternal: (url: string) => Promise<unknown> | unknown;
  readonly adapter?: AutoUpdaterAdapter; readonly trustedKeysPath?: string;
  readonly feedBaseUrlOverride?: string | null; readonly allowLoopbackHttp?: boolean;
  readonly verifyManifest?: (opts: VerifyRemoteManifestOptions) => Promise<VerifiedManifestResult>;
  readonly onStateChange?: (state: DesktopUpdateState) => void;
  readonly startupDelayMs?: number; readonly periodicIntervalMs?: number; readonly retryDelayMs?: number;
}

const NO_RELEASE_CODES = new Set(['ERR_UPDATER_NO_PUBLISHED_VERSIONS', 'ERR_UPDATER_LATEST_VERSION_NOT_FOUND', 'ERR_UPDATER_CHANNEL_FILE_NOT_FOUND']);
const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const errMsg = (err: unknown, fallback: string): string =>
  err instanceof Error && err.message.trim() ? err.message.trim() : typeof err === 'string' && err.trim() ? err.trim() : fallback;
const toUpdateInfoLike = (v: unknown): UpdateInfoLike | null =>
  isRecord(v) && typeof v.version === 'string' && v.version.trim() ? (v as unknown as UpdateInfoLike) : null;

function classifyError(err: unknown, stage: 'check' | 'download'): UpdateErrorCode {
  if (err instanceof UpdateVerificationError) return err.code;
  const code = isRecord(err) && 'code' in err ? String(err.code) : '';
  const msg = errMsg(err, '');
  if (NO_RELEASE_CODES.has(code) || /no published versions on github/i.test(msg)) return 'no_published_release';
  if (code === 'ERR_UPDATER_INVALID_SIGNATURE' || /code signature|not signed by the application owner/i.test(msg)) return 'signature_unsupported';
  if (/sha512 checksum mismatch/i.test(msg)) return 'verification_failed';
  return stage === 'download' ? 'download_failed' : 'network_error';
}

function toProgress(v: unknown): DesktopUpdateProgress | null {
  if (!isRecord(v)) return null;
  const num = (n: unknown): number => (typeof n === 'number' && Number.isFinite(n) ? Math.max(0, n) : 0);
  return { percent: Math.min(100, num(v.percent)), bytesPerSecond: num(v.bytesPerSecond), transferred: num(v.transferred), total: num(v.total) };
}

export class DesktopUpdateManager {
  private readonly capability: UpdateCapabilityMode;
  private readonly channel: string | null;
  private readonly feedBaseUrlOverride: string | null;
  private readonly allowLoopbackHttp: boolean;
  private readonly trustedKeysPath: string;
  private readonly verifyManifest: (opts: VerifyRemoteManifestOptions) => Promise<VerifiedManifestResult>;
  private readonly adapter: AutoUpdaterAdapter | null;
  private readonly listeners: Array<[string, (...args: unknown[]) => void]> = [];
  private state: DesktopUpdateState;
  private verified: { ok: boolean; version: string | null } = { ok: false, version: null };
  private flags = { installing: false, shuttingDown: false, started: false, disposed: false };
  private install: { phase: 'none' | 'stopping' | 'sync-quit' | 'post-quit'; syncErr: { triggered: boolean; err: unknown } | null } = { phase: 'none', syncErr: null };
  private inflight: {
    check: Promise<DesktopUpdateState> | null; source: 'auto' | 'manual';
    download: Promise<DesktopUpdateState> | null; downloadRejected: boolean; available: UpdateInfoLike | null;
  } = { check: null, source: 'auto', download: null, downloadRejected: false, available: null };
  private timers: {
    startup: ReturnType<typeof setTimeout> | null; periodic: ReturnType<typeof setInterval> | null;
    retry: ReturnType<typeof setTimeout> | null; retryCancel: (() => void) | null;
  } = { startup: null, periodic: null, retry: null, retryCancel: null };

  constructor(private readonly deps: DesktopUpdateManagerDeps) {
    const buildMeta = readBuildMeta(deps.resourcesPath);
    this.feedBaseUrlOverride = !deps.isPackaged ? deps.feedBaseUrlOverride?.trim() || null : null;
    this.allowLoopbackHttp = !deps.isPackaged && deps.allowLoopbackHttp === true;
    this.trustedKeysPath = deps.trustedKeysPath ?? path.resolve(__dirname, '..', 'update-trusted-keys.json');
    this.verifyManifest = deps.verifyManifest ?? verifyRemoteUpdateManifest;
    let detected = detectUpdateCapability({
      isPackaged: deps.isPackaged, platform: deps.platform, execPath: deps.execPath,
      resourcesPath: deps.resourcesPath, env: deps.env, argv: deps.argv, hasTestFeedOverride: Boolean(this.feedBaseUrlOverride),
    });
    let channel: string | null = null;
    try { channel = resolveUpdateChannel(deps.platform, deps.arch); } catch { detected = 'disabled'; }
    this.capability = detected;
    this.channel = channel;
    this.state = {
      currentVersion: deps.currentVersion, capability: detected, phase: detected === 'disabled' ? 'unsupported' : 'idle',
      availableVersion: null, downloadedVersion: null, releaseUrl: null, progress: null, lastCheckedAt: null,
      errorCode: null, errorMessage: null, preferences: loadUpdatePreferences(deps.dataDir),
      osSigned: buildMeta.osSigned, releaseRepo: buildMeta.releaseRepo,
    };
    this.adapter = deps.adapter ?? (detected !== 'disabled' ? createElectronAutoUpdaterAdapter() : null);
    if (this.adapter) { this.syncAdapterFlags(this.adapter, true); this.attachAdapterListeners(this.adapter); }
  }

  get isInstalling(): boolean { return this.flags.installing; }
  getState(): DesktopUpdateState {
    return { ...this.state, preferences: { ...this.state.preferences }, progress: this.state.progress ? { ...this.state.progress } : null };
  }

  start(): void {
    if (this.flags.started || this.flags.disposed) return;
    this.flags.started = true;
    if (this.capability === 'disabled' || !this.state.preferences.autoCheck) return;
    this.timers.startup = setTimeout(() => {
      this.timers.startup = null;
      if (!this.flags.disposed && this.state.preferences.autoCheck) void this.checkForUpdates('auto');
    }, this.deps.startupDelayMs ?? STARTUP_CHECK_DELAY_MS);
    this.timers.startup.unref();
    this.schedulePeriodicTimer();
  }

  dispose(): void {
    this.flags.disposed = true;
    this.clearTimers();
    if (this.timers.retry) { clearTimeout(this.timers.retry); this.timers.retry = null; }
    if (this.timers.retryCancel) { this.timers.retryCancel(); this.timers.retryCancel = null; }
    if (this.adapter) {
      for (const [event, fn] of this.listeners) {
        if (typeof this.adapter.removeListener === 'function') this.adapter.removeListener(event, fn);
        else if (typeof this.adapter.off === 'function') this.adapter.off(event, fn);
      }
    }
    this.listeners.length = 0;
  }

  notifyOsShutdown(): void {
    this.flags.shuttingDown = true;
    if (this.adapter) this.adapter.autoInstallOnAppQuit = false;
    this.log('os shutdown detected; blocking update install handoff');
  }

  async checkForUpdates(source: 'auto' | 'manual' = 'manual'): Promise<DesktopUpdateState> {
    if (this.flags.disposed || this.capability === 'disabled' || !this.adapter || this.flags.installing || this.inflight.download) return this.getState();
    if (source === 'auto' && this.state.phase === 'downloaded') return this.getState();
    if (this.inflight.check) { if (source === 'manual') this.inflight.source = 'manual'; return this.inflight.check; }
    this.inflight.source = source;
    const run = this.executeCheck(this.adapter, this.state.phase).finally(() => { if (this.inflight.check === run) this.inflight.check = null; });
    this.inflight.check = run;
    return run;
  }

  async downloadUpdate(): Promise<DesktopUpdateState> {
    if (this.flags.disposed || this.capability !== 'auto' || !this.adapter || !this.verified.ok
        || !this.verified.version || this.flags.installing || this.flags.shuttingDown) return this.getState();
    if (this.state.phase === 'downloaded' && this.state.downloadedVersion === this.verified.version) return this.getState();
    if (this.inflight.download) return this.inflight.download;
    this.syncAdapterFlags(this.adapter, false);
    this.inflight.downloadRejected = false;
    this.updateState({ phase: 'downloading', errorCode: null, errorMessage: null, progress: { percent: 0, bytesPerSecond: 0, transferred: 0, total: 0 } });
    const adapter = this.adapter;
    const promise = (async (): Promise<DesktopUpdateState> => {
      try {
        await adapter.downloadUpdate();
        if (!this.flags.disposed && this.state.phase !== 'downloaded') {
          const errorCode: UpdateErrorCode = this.inflight.downloadRejected ? 'verification_failed' : 'download_failed';
          const message = this.inflight.downloadRejected
            ? 'Downloaded update metadata failed version verification'
            : 'Update download completed without a verified update-downloaded event';
          this.log(`download incomplete (${errorCode}): ${message}`);
          this.updateState({ phase: 'error', errorCode, errorMessage: message, progress: null });
        }
      } catch (err) {
        if (!this.flags.disposed) {
          const errorCode = classifyError(err, 'download');
          const message = redactSecrets(errMsg(err, 'Update download failed'));
          this.log(`download failed (${errorCode}): ${message}`);
          this.updateState({ phase: 'error', errorCode, errorMessage: message, progress: null });
        }
      }
      return this.getState();
    })().finally(() => { if (this.inflight.download === promise) this.inflight.download = null; });
    this.inflight.download = promise;
    return promise;
  }
  async installAndRestart(): Promise<boolean> {
    if (this.flags.disposed || this.flags.installing || this.flags.shuttingDown || this.capability !== 'auto'
        || this.state.phase !== 'downloaded' || !this.verified.ok || !this.adapter) return false;
    this.flags.installing = true;
    this.install = { phase: 'stopping', syncErr: null };
    this.syncAdapterFlags(this.adapter, false);
    this.deps.beginUpdateQuit();
    try { await this.deps.stopHost(); } catch (err) { return this.recoverFailedInstall(err); }
    if (this.flags.shuttingDown || this.flags.disposed) {
      this.flags.installing = false; this.install = { phase: 'none', syncErr: null }; this.deps.endUpdateQuit(); return false;
    }
    this.install = { phase: 'sync-quit', syncErr: { triggered: false, err: null } };
    try { this.adapter.quitAndInstall(true, true); }
    catch (err) { this.install.syncErr = null; return this.recoverFailedInstall(err); }
    const syncErr = this.install.syncErr;
    this.install.syncErr = null;
    if (syncErr?.triggered) return this.recoverFailedInstall(syncErr.err);
    this.install.phase = 'post-quit';
    return true;
  }
  async setPreferences(patch: unknown): Promise<DesktopUpdatePreferences> {
    const saved = saveUpdatePreferences(this.deps.dataDir, { ...this.state.preferences, ...validatePreferencesPatch(patch) });
    this.updateState({ preferences: saved });
    if (this.adapter) this.syncAdapterFlags(this.adapter, false);
    if (!saved.autoCheck) this.clearTimers();
    else if (this.flags.started && !this.flags.disposed && this.capability !== 'disabled' && !this.timers.periodic) this.schedulePeriodicTimer();
    return { ...saved };
  }
  async openReleasePage(rawUrl?: unknown): Promise<boolean> {
    const target = rawUrl !== undefined ? rawUrl : (this.state.releaseUrl ?? `https://github.com/${this.state.releaseRepo}/releases`);
    if (!isAllowedReleaseUrl(target, this.state.releaseRepo)) return false;
    await this.deps.openExternal(target);
    return true;
  }
  private syncAdapterFlags(adapter: AutoUpdaterAdapter, initial: boolean): void {
    adapter.autoDownload = false;
    adapter.autoInstallOnAppQuit = false;
    adapter.allowPrerelease = this.state.preferences.track === 'beta';
    if (this.channel !== null && (initial || adapter.channel !== this.channel)) adapter.channel = this.channel;
    else if (initial && adapter.channel === undefined) adapter.channel = null;
    // electron-updater flips allowDowngrade = true inside `set channel(...)`; re-assert false after.
    adapter.allowDowngrade = false;
    if (initial && (this.feedBaseUrlOverride || (this.capability === 'notify-only' && this.deps.platform === 'linux'))) adapter.forceDevUpdateConfig = true;
    if (initial && this.feedBaseUrlOverride) {
      adapter.setFeedURL({ provider: 'generic', url: this.feedBaseUrlOverride, useMultipleRangeRequest: false, ...(this.channel ? { channel: this.channel } : {}) });
    }
  }
  private attachAdapterListeners(adapter: AutoUpdaterAdapter): void {
    const bind = (event: string, fn: (...args: unknown[]) => void): void => { adapter.on(event, fn); this.listeners.push([event, fn]); };
    bind('update-available', (info) => { const p = toUpdateInfoLike(info); if (p) this.inflight.available = p; });
    bind('download-progress', (raw) => {
      if (this.flags.disposed || !this.verified.ok || this.state.phase !== 'downloading') return;
      const progress = toProgress(raw);
      if (progress) this.updateState({ progress });
    });
    bind('update-downloaded', (raw) => {
      if (this.flags.disposed) return;
      if (!this.verified.ok || !this.verified.version || this.capability !== 'auto' || (this.state.phase !== 'downloading' && !this.inflight.download)) {
        this.log('ignoring unverified or out-of-phase update-downloaded event'); return;
      }
      const info = toUpdateInfoLike(raw);
      if (!info || info.version !== this.verified.version) {
        this.inflight.downloadRejected = true;
        this.log(`ignoring malformed or mismatched update-downloaded event (${info?.version ?? 'missing'} !== ${this.verified.version})`); return;
      }
      this.updateState({ phase: 'downloaded', availableVersion: this.verified.version, downloadedVersion: this.verified.version, progress: null, errorCode: null, errorMessage: null });
    });
    bind('error', (err) => {
      if (this.flags.disposed) return;
      this.log(`adapter error: ${redactSecrets(errMsg(err, 'updater error'))}`);
      if (!this.flags.installing) return;
      if (this.install.phase === 'sync-quit' && this.install.syncErr && !this.install.syncErr.triggered) this.install.syncErr = { triggered: true, err };
      else if (this.install.phase === 'post-quit') void this.recoverFailedInstall(err);
    });
  }

  private async executeCheck(adapter: AutoUpdaterAdapter, prevPhase: UpdateStatusPhase): Promise<DesktopUpdateState> {
    this.syncAdapterFlags(adapter, false);
    const prevVerified = { ...this.verified };
    let adapterMutated = false;
    this.verified = { ok: false, version: null };
    this.updateState({ phase: 'checking', errorCode: null, errorMessage: null });
    const maxAttempts = this.inflight.source === 'auto' ? 2 : 1;
    for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
      if (this.flags.disposed) return this.getState();
      this.inflight.available = null;
      try {
        const result = await adapter.checkForUpdates();
        if (this.flags.disposed) return this.getState();
        const rec = isRecord(result) ? result : null;
        const info = this.inflight.available ?? (rec?.isUpdateAvailable === true ? toUpdateInfoLike(rec.updateInfo) : null);
        if (!info) {
          this.updateState({ phase: 'not-available', availableVersion: null, releaseUrl: null, progress: null, lastCheckedAt: new Date().toISOString(), errorCode: null, errorMessage: null });
          return this.getState();
        }
        adapterMutated = true;
        await this.verifyAndAccept(info);
        return this.getState();
      } catch (err) {
        if (this.flags.disposed) return this.getState();
        if (this.inflight.available) adapterMutated = true;
        const errorCode = classifyError(err, 'check');
        const message = redactSecrets(errMsg(err, 'Update check failed'));
        this.log(`check failed (${this.inflight.source}, attempt=${attempt}, ${errorCode}): ${message}`);
        if (errorCode === 'network_error' && this.inflight.source === 'auto' && attempt < maxAttempts) {
          if (!(await this.sleepRetry(this.deps.retryDelayMs ?? BACKGROUND_RETRY_DELAY_MS)) || this.flags.disposed) return this.getState();
          continue;
        }
        if (this.inflight.source === 'manual' || errorCode === 'verification_failed') {
          this.updateState({ phase: 'error', errorCode, errorMessage: message, progress: null });
        } else if (!adapterMutated && prevPhase === 'available') {
          this.verified = prevVerified;
          this.updateState({ phase: 'available', errorCode: null, errorMessage: null });
        } else if (!adapterMutated && prevPhase === 'not-available') {
          this.updateState({ phase: 'not-available', errorCode: null, errorMessage: null });
        } else {
          this.verified = { ok: false, version: null };
          this.updateState({ phase: 'idle', availableVersion: null, downloadedVersion: null, releaseUrl: null, progress: null, errorCode: null, errorMessage: null });
        }
        return this.getState();
      }
    }
    return this.getState();
  }

  private async verifyAndAccept(info: UpdateInfoLike): Promise<void> {
    const trustedKeys = loadTrustedUpdateKeys(this.trustedKeysPath);
    const { manifestUrl, sigUrl } = resolveManifestUrls({
      releaseRepo: this.state.releaseRepo, version: info.version, platform: this.deps.platform, arch: this.deps.arch, feedBaseUrlOverride: this.feedBaseUrlOverride,
    });
    let verified: VerifiedManifestResult;
    try {
      verified = await this.verifyManifest({
        manifestUrl, sigUrl, updateInfo: info, platform: this.deps.platform, arch: this.deps.arch,
        currentVersion: this.deps.currentVersion, trustedKeys, allowLoopbackHttp: this.allowLoopbackHttp,
      });
    } catch (err) {
      if (err instanceof UpdateVerificationError) throw err;
      throw new UpdateVerificationError('verification_failed', errMsg(err, 'Manifest verification failed'), { cause: err });
    }
    if (this.flags.disposed) return;
    this.verified = { ok: true, version: verified.manifest.version };
    let releaseUrl: string | null = null;
    try { releaseUrl = buildReleaseTagUrl(this.state.releaseRepo, verified.manifest.version); } catch { releaseUrl = null; }
    this.updateState({
      phase: 'available', availableVersion: verified.manifest.version, downloadedVersion: null,
      releaseUrl, progress: null, lastCheckedAt: new Date().toISOString(), errorCode: null, errorMessage: null,
    });
    if (this.capability === 'auto' && this.state.preferences.autoDownload) void this.downloadUpdate();
  }

  private async recoverFailedInstall(err: unknown): Promise<boolean> {
    if (!this.flags.installing) return false;
    const message = redactSecrets(errMsg(err, 'Failed to install update'));
    this.log(`install failed: ${message}`);
    this.flags.installing = false;
    this.install = { phase: 'none', syncErr: null };
    this.deps.endUpdateQuit();
    this.updateState({ phase: 'error', errorCode: 'install_failed', errorMessage: message });
    try { await this.deps.restartHost(); } catch (e) { this.log(`host restart after failed install failed: ${redactSecrets(errMsg(e, 'restart failed'))}`); }
    return false;
  }
  private schedulePeriodicTimer(): void {
    if (this.timers.periodic) clearInterval(this.timers.periodic);
    this.timers.periodic = setInterval(() => { if (!this.flags.disposed && this.state.preferences.autoCheck) void this.checkForUpdates('auto'); }, this.deps.periodicIntervalMs ?? PERIODIC_CHECK_INTERVAL_MS);
    this.timers.periodic.unref();
  }
  private clearTimers(): void {
    if (this.timers.startup) { clearTimeout(this.timers.startup); this.timers.startup = null; }
    if (this.timers.periodic) { clearInterval(this.timers.periodic); this.timers.periodic = null; }
  }
  private sleepRetry(ms: number): Promise<boolean> {
    return new Promise((resolve) => {
      this.timers.retryCancel = () => resolve(false);
      this.timers.retry = setTimeout(() => { this.timers.retry = null; this.timers.retryCancel = null; resolve(!this.flags.disposed); }, Math.max(0, ms));
    });
  }
  private updateState(patch: Partial<DesktopUpdateState>): void { this.state = { ...this.state, ...patch }; this.deps.onStateChange?.(this.getState()); }
  private log(message: string): void { this.deps.logBuffer.pushLine(`[updater] ${redactSecrets(message)}`); }
}
