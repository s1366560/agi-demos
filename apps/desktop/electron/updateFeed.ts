import {
  compareSemver, isValidReleaseRepo,
  type DesktopUpdateProgress, type UpdateCapabilityMode, type UpdateErrorCode, type UpdateTrack,
} from './updaterConfig';
import {
  UpdateVerificationError,
  type FetchNewestReleaseTagOptions, type UpdateInfoLike,
} from './updateSignature';

export interface AutoUpdaterAdapter {
  autoDownload: boolean;
  autoInstallOnAppQuit: boolean;
  allowDowngrade: boolean;
  allowPrerelease: boolean;
  channel: string | null;
  forceDevUpdateConfig?: boolean;
  setFeedURL(options: Record<string, unknown> | string): void;
  checkForUpdates(): Promise<unknown>;
  downloadUpdate(): Promise<unknown>;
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

const NO_RELEASE_CODES = new Set([
  'ERR_UPDATER_NO_PUBLISHED_VERSIONS',
  'ERR_UPDATER_LATEST_VERSION_NOT_FOUND',
  'ERR_UPDATER_CHANNEL_FILE_NOT_FOUND',
]);
const SAFE_TAG_RE = /^[A-Za-z0-9._+-]+$/;

export const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

export const extractErrorMessage = (err: unknown, fallback: string): string =>
  err instanceof Error && err.message.trim()
    ? err.message.trim()
    : typeof err === 'string' && err.trim()
      ? err.trim()
      : fallback;

export const toUpdateInfoLike = (v: unknown): UpdateInfoLike | null =>
  isRecord(v) && typeof v.version === 'string' && v.version.trim()
    ? (v as unknown as UpdateInfoLike)
    : null;

export function classifyUpdateError(err: unknown, stage: 'check' | 'download'): UpdateErrorCode {
  if (err instanceof UpdateVerificationError) return err.code;
  const code = isRecord(err) && 'code' in err ? String(err.code) : '';
  const msg = extractErrorMessage(err, '');
  if (NO_RELEASE_CODES.has(code) || /no published versions on github/i.test(msg)) return 'no_published_release';
  if (code === 'ERR_UPDATER_INVALID_SIGNATURE' || /code signature|not signed by the application owner/i.test(msg)) {
    return 'signature_unsupported';
  }
  if (code === 'ERR_CHECKSUM_MISMATCH' || /sha512 checksum mismatch/i.test(msg)) return 'verification_failed';
  return stage === 'download' ? 'download_failed' : 'network_error';
}

export function toUpdateProgress(v: unknown): DesktopUpdateProgress | null {
  if (!isRecord(v)) return null;
  const num = (n: unknown): number => (typeof n === 'number' && Number.isFinite(n) ? Math.max(0, n) : 0);
  return {
    percent: Math.min(100, num(v.percent)),
    bytesPerSecond: num(v.bytesPerSecond),
    transferred: num(v.transferred),
    total: num(v.total),
  };
}

function splitReleaseRepo(releaseRepo: string): [string, string] {
  if (!isValidReleaseRepo(releaseRepo)) {
    throw new UpdateVerificationError('verification_failed', `Invalid release repo slug: ${releaseRepo}`);
  }
  const [owner, repo] = releaseRepo.split('/');
  return [owner, repo];
}

export function buildWinArm64BetaFeedOptions(releaseRepo: string, tag: string): Record<string, unknown> {
  const [owner, repo] = splitReleaseRepo(releaseRepo);
  if (typeof tag !== 'string' || !SAFE_TAG_RE.test(tag)) {
    throw new UpdateVerificationError('verification_failed', `Invalid GitHub release tag: ${String(tag)}`);
  }
  try { compareSemver(tag, tag); } catch (err) {
    throw new UpdateVerificationError('verification_failed', `Invalid SemVer release tag: ${tag}`, { cause: err });
  }
  return {
    provider: 'generic',
    url: `https://github.com/${owner}/${repo}/releases/download/${tag}`,
    channel: 'latest-arm64',
    useMultipleRangeRequest: false,
  };
}

export function buildWinArm64StableFeedOptions(releaseRepo: string): Record<string, unknown> {
  const [owner, repo] = splitReleaseRepo(releaseRepo);
  return {
    provider: 'github',
    owner,
    repo,
    releaseType: 'release',
    vPrefixedTagName: true,
  };
}

export function syncUpdaterAdapterFlags(
  adapter: AutoUpdaterAdapter,
  opts: {
    track: UpdateTrack;
    channel: string | null;
    platform: NodeJS.Platform;
    capability: UpdateCapabilityMode;
    feedBaseUrlOverride: string | null;
    initial: boolean;
  },
): void {
  adapter.autoDownload = false;
  adapter.autoInstallOnAppQuit = false;
  adapter.allowPrerelease = opts.track === 'beta';
  if (opts.channel !== null && (opts.initial || adapter.channel !== opts.channel)) adapter.channel = opts.channel;
  else if (opts.initial && adapter.channel === undefined) adapter.channel = null;
  // electron-updater flips allowDowngrade = true inside `set channel(...)`; re-assert false after.
  adapter.allowDowngrade = false;
  if (opts.initial && (opts.feedBaseUrlOverride || (opts.capability === 'notify-only' && opts.platform === 'linux'))) {
    adapter.forceDevUpdateConfig = true;
  }
  if (opts.initial && opts.feedBaseUrlOverride) {
    adapter.setFeedURL({
      provider: 'generic',
      url: opts.feedBaseUrlOverride,
      useMultipleRangeRequest: false,
      ...(opts.channel ? { channel: opts.channel } : {}),
    });
  }
}

export async function prepareUpdaterFeedForCheck(
  adapter: AutoUpdaterAdapter,
  opts: {
    platform: NodeJS.Platform;
    arch: string;
    track: UpdateTrack;
    releaseRepo: string;
    feedBaseUrlOverride: string | null;
    resolveNewestReleaseTag: (o: FetchNewestReleaseTagOptions) => Promise<string | null>;
    isStale: () => boolean;
  },
): Promise<'ready' | 'empty' | 'stale'> {
  if (opts.platform !== 'win32' || opts.arch !== 'arm64' || opts.feedBaseUrlOverride) return 'ready';
  if (opts.track === 'beta') {
    const tag = await opts.resolveNewestReleaseTag({ releaseRepo: opts.releaseRepo });
    if (opts.isStale()) return 'stale';
    if (!tag) return 'empty';
    adapter.setFeedURL(buildWinArm64BetaFeedOptions(opts.releaseRepo, tag));
    if (adapter.channel !== 'latest-arm64') adapter.channel = 'latest-arm64';
    adapter.allowDowngrade = false;
    return 'ready';
  }
  adapter.setFeedURL(buildWinArm64StableFeedOptions(opts.releaseRepo));
  if (adapter.channel !== 'latest-arm64') adapter.channel = 'latest-arm64';
  adapter.allowPrerelease = false;
  adapter.allowDowngrade = false;
  return 'ready';
}
