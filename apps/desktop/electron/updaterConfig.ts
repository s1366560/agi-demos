import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import { isProtectedWorkspaceRoot, isSafeExternalUrl } from './securityGuards';

export const DEFAULT_UPDATE_RELEASE_REPO = 's1366560/agi-demos-releases';
export const UPDATE_PREFERENCES_FILE = 'update-preferences.json';
export const BUILD_META_FILE = 'build-meta.json';

export type UpdateTrack = 'stable' | 'beta';
export type UpdateCapabilityMode = 'auto' | 'notify-only' | 'disabled';
export type UpdateStatusPhase =
  | 'idle' | 'checking' | 'available' | 'downloading'
  | 'downloaded' | 'not-available' | 'error' | 'unsupported';
export type UpdateErrorCode =
  | 'network_error' | 'verification_failed' | 'signature_unsupported'
  | 'download_failed' | 'no_published_release' | 'install_failed';

export interface DesktopBuildMeta {
  osSigned: boolean;
  releaseRepo: string;
  channel: 'latest' | 'latest-arm64';
  targetArch?: string;
}

export interface DesktopUpdateProgress {
  percent: number;
  bytesPerSecond: number;
  transferred: number;
  total: number;
}

export interface DesktopUpdatePreferences {
  track: UpdateTrack;
  autoCheck: boolean;
  autoDownload: boolean;
}

export interface DesktopUpdateState {
  currentVersion: string;
  capability: UpdateCapabilityMode;
  phase: UpdateStatusPhase;
  availableVersion: string | null;
  downloadedVersion: string | null;
  releaseUrl: string | null;
  progress: DesktopUpdateProgress | null;
  lastCheckedAt: string | null;
  errorCode: UpdateErrorCode | null;
  errorMessage: string | null;
  preferences: DesktopUpdatePreferences;
  osSigned: boolean;
  releaseRepo: string;
}

type TargetSpec = { readonly channel: 'latest-arm64' | null; readonly manifest: string };
type ParsedSemver = { readonly core: readonly [bigint, bigint, bigint]; readonly prerelease: readonly string[]; readonly normalized: string };

const TARGET_SPECS = new Map<string, TargetSpec>([
  ['darwin:arm64', { channel: null, manifest: 'latest-mac.yml' }],
  ['darwin:x64', { channel: null, manifest: 'latest-mac.yml' }],
  ['win32:x64', { channel: null, manifest: 'latest.yml' }],
  ['win32:arm64', { channel: 'latest-arm64', manifest: 'latest-arm64.yml' }],
  ['linux:x64', { channel: null, manifest: 'latest-linux.yml' }],
  ['linux:arm64', { channel: null, manifest: 'latest-linux-arm64.yml' }],
]);

const DEFAULT_PREFS: Readonly<DesktopUpdatePreferences> = Object.freeze({ track: 'stable', autoCheck: true, autoDownload: true });
const SEMVER_RE =
  /^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const REPO_SEGMENT_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const NUMERIC_IDENT_RE = /^\d+$/;
const WIN_UNINSTALLER_NAME = 'Uninstall AGI Stack.exe';

const defaultBuildMeta = (): DesktopBuildMeta => ({ osSigned: false, releaseRepo: DEFAULT_UPDATE_RELEASE_REPO, channel: 'latest' });
const errnoCode = (err: unknown): string | undefined => (err as NodeJS.ErrnoException).code;

function resolveTargetSpec(platform: NodeJS.Platform, arch: string): TargetSpec {
  const spec = TARGET_SPECS.get(`${platform}:${arch}`);
  if (!spec) throw new Error(`Unsupported update target: ${platform}/${arch}`);
  return spec;
}

export function isValidReleaseRepo(value: unknown): value is string {
  if (typeof value !== 'string') return false;
  const parts = value.split('/');
  if (parts.length !== 2) return false;
  const [owner, repo] = parts;
  return REPO_SEGMENT_RE.test(owner) && REPO_SEGMENT_RE.test(repo) && !owner.includes('..') && !repo.includes('..');
}

function parseSemver(raw: string): ParsedSemver | null {
  if (typeof raw !== 'string') return null;
  const match = SEMVER_RE.exec(raw);
  if (!match) return null;
  return {
    core: [BigInt(match[1]), BigInt(match[2]), BigInt(match[3])],
    prerelease: match[4] ? match[4].split('.') : [],
    normalized: raw.startsWith('v') ? raw.slice(1) : raw,
  };
}

function compareParsedSemver(a: ParsedSemver, b: ParsedSemver): number {
  for (let i = 0; i < 3; i += 1) {
    if (a.core[i] !== b.core[i]) return a.core[i] < b.core[i] ? -1 : 1;
  }
  const [preA, preB] = [a.prerelease, b.prerelease];
  if (preA.length === 0 && preB.length === 0) return 0;
  if (preA.length === 0) return 1;
  if (preB.length === 0) return -1;
  for (let i = 0; i < Math.min(preA.length, preB.length); i += 1) {
    if (preA[i] === preB[i]) continue;
    const [numA, numB] = [NUMERIC_IDENT_RE.test(preA[i]), NUMERIC_IDENT_RE.test(preB[i])];
    if (numA && numB) return BigInt(preA[i]) < BigInt(preB[i]) ? -1 : 1;
    if (numA !== numB) return numA ? -1 : 1;
    return preA[i] < preB[i] ? -1 : 1;
  }
  return preA.length === preB.length ? 0 : preA.length < preB.length ? -1 : 1;
}

function sanitizeUpdatePreferences(raw: unknown): DesktopUpdatePreferences {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { ...DEFAULT_PREFS };
  const rec = raw as Record<string, unknown>;
  return {
    track: rec.track === 'beta' ? 'beta' : 'stable',
    autoCheck: typeof rec.autoCheck === 'boolean' ? rec.autoCheck : DEFAULT_PREFS.autoCheck,
    autoDownload: typeof rec.autoDownload === 'boolean' ? rec.autoDownload : DEFAULT_PREFS.autoDownload,
  };
}

function assertNonSymlinkDirectory(dirPath: string): void {
  const stat = fs.lstatSync(dirPath);
  if (stat.isSymbolicLink()) throw new Error(`Refusing symlinked default workspace: ${dirPath}`);
  if (!stat.isDirectory()) throw new Error(`Default workspace path is not a directory: ${dirPath}`);
}

function assertUnprotected(targetPath: string, platform: NodeJS.Platform, homeDir: string): void {
  if (isProtectedWorkspaceRoot(targetPath, platform, homeDir)) {
    throw new Error(`Refusing protected default workspace path: ${targetPath}`);
  }
}

export function resolvePackagedInitialWorkspace(opts: {
  env: NodeJS.ProcessEnv;
  isPackaged: boolean;
  cwd: string;
  homeDir: string;
  platform?: NodeJS.Platform;
}): string {
  const explicit = opts.env.AGISTACK_WORKSPACE?.trim();
  if (explicit) return explicit;
  if (!opts.isPackaged) return opts.cwd;

  const platform = opts.platform ?? process.platform;
  const trimmedHome = opts.homeDir.trim();
  if (!trimmedHome || trimmedHome.includes('\0')) {
    throw new Error('Cannot resolve packaged default workspace: invalid home directory');
  }

  const defaultDir = path.join(trimmedHome, '.agi-stack');
  assertUnprotected(trimmedHome, platform, trimmedHome);
  assertUnprotected(defaultDir, platform, trimmedHome);

  try {
    const realHome = fs.realpathSync(trimmedHome);
    assertUnprotected(realHome, platform, trimmedHome);
    assertUnprotected(path.join(realHome, '.agi-stack'), platform, trimmedHome);
  } catch (err) {
    if (errnoCode(err) !== 'ENOENT') throw err;
  }

  try {
    assertNonSymlinkDirectory(defaultDir);
  } catch (err) {
    if (errnoCode(err) !== 'ENOENT') throw err;
    try {
      fs.mkdirSync(defaultDir, { recursive: true, mode: 0o700 });
    } catch (mkdirErr) {
      if (errnoCode(mkdirErr) !== 'EEXIST') throw mkdirErr;
    }
    assertNonSymlinkDirectory(defaultDir);
  }

  assertUnprotected(fs.realpathSync(defaultDir), platform, trimmedHome);
  return defaultDir;
}

export function resolveUpdateChannel(platform: NodeJS.Platform, arch: string): string | null {
  return resolveTargetSpec(platform, arch).channel;
}

export function resolveManifestFileName(platform: NodeJS.Platform, arch: string): string {
  return resolveTargetSpec(platform, arch).manifest;
}

export function readBuildMeta(resourcesPath: string): DesktopBuildMeta {
  if (!resourcesPath?.trim()) return defaultBuildMeta();
  try {
    const raw: unknown = JSON.parse(fs.readFileSync(path.join(resourcesPath, BUILD_META_FILE), 'utf8'));
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return defaultBuildMeta();
    const record = raw as Record<string, unknown>;
    const meta: DesktopBuildMeta = {
      osSigned: record.osSigned === true,
      releaseRepo: isValidReleaseRepo(record.releaseRepo)
        ? record.releaseRepo
        : DEFAULT_UPDATE_RELEASE_REPO,
      channel: record.channel === 'latest-arm64' ? 'latest-arm64' : 'latest',
    };
    if (typeof record.targetArch === 'string' && record.targetArch.trim().length > 0) {
      meta.targetArch = record.targetArch.trim();
    }
    return meta;
  } catch {
    return defaultBuildMeta();
  }
}

export function detectUpdateCapability(opts: {
  isPackaged: boolean;
  platform: NodeJS.Platform;
  execPath: string;
  resourcesPath: string;
  env: NodeJS.ProcessEnv;
  argv: readonly string[];
  hasTestFeedOverride?: boolean;
}): UpdateCapabilityMode {
  if (opts.env.AGISTACK_DISABLE_AUTO_UPDATE === '1' || opts.argv.includes('--disable-auto-update')) {
    return 'disabled';
  }
  if (opts.hasTestFeedOverride === true) return 'auto';
  if (!opts.isPackaged) return 'disabled';

  switch (opts.platform) {
    case 'win32': {
      if (opts.env.PORTABLE_EXECUTABLE_FILE?.trim() || !opts.execPath.trim()) return 'notify-only';
      try {
        const uninstaller = path.join(path.dirname(opts.execPath), WIN_UNINSTALLER_NAME);
        return fs.statSync(uninstaller).isFile() ? 'auto' : 'notify-only';
      } catch {
        return 'notify-only';
      }
    }
    case 'linux':
      return opts.env.APPIMAGE?.trim() ? 'auto' : 'notify-only';
    case 'darwin':
      return readBuildMeta(opts.resourcesPath).osSigned ? 'auto' : 'notify-only';
    default:
      return 'disabled';
  }
}

export function compareSemver(a: string, b: string): number {
  const parsedA = parseSemver(a);
  if (!parsedA) throw new Error(`Invalid SemVer version: ${a}`);
  const parsedB = parseSemver(b);
  if (!parsedB) throw new Error(`Invalid SemVer version: ${b}`);
  return compareParsedSemver(parsedA, parsedB);
}

export function isNewerVersion(candidate: string, current: string): boolean {
  const parsedCandidate = parseSemver(candidate);
  const parsedCurrent = parseSemver(current);
  return parsedCandidate !== null && parsedCurrent !== null && compareParsedSemver(parsedCandidate, parsedCurrent) > 0;
}

export function loadUpdatePreferences(dataDir: string): DesktopUpdatePreferences {
  if (!dataDir?.trim()) return { ...DEFAULT_PREFS };
  const filePath = path.join(dataDir, UPDATE_PREFERENCES_FILE);
  try {
    const stat = fs.lstatSync(filePath);
    if (stat.isSymbolicLink() || !stat.isFile()) return { ...DEFAULT_PREFS };
    return sanitizeUpdatePreferences(JSON.parse(fs.readFileSync(filePath, 'utf8')));
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

export function saveUpdatePreferences(
  dataDir: string,
  next: DesktopUpdatePreferences,
): DesktopUpdatePreferences {
  const sanitized = sanitizeUpdatePreferences(next);
  fs.mkdirSync(dataDir, { recursive: true, mode: 0o700 });
  const filePath = path.join(dataDir, UPDATE_PREFERENCES_FILE);
  try {
    const stat = fs.lstatSync(filePath);
    if (stat.isSymbolicLink() || !stat.isFile()) {
      throw new Error(`Refusing non-regular update preferences path: ${filePath}`);
    }
  } catch (err) {
    if (errnoCode(err) !== 'ENOENT') throw err;
  }
  const tmpPath = `${filePath}.${crypto.randomUUID()}.tmp`;
  try {
    fs.writeFileSync(tmpPath, `${JSON.stringify(sanitized, null, 2)}\n`, {
      encoding: 'utf8',
      flag: 'wx',
      mode: 0o600,
    });
    fs.renameSync(tmpPath, filePath);
  } catch (err) {
    fs.rmSync(tmpPath, { force: true });
    throw err;
  }
  return sanitized;
}

export function buildReleaseTagUrl(releaseRepo: string, version: string): string {
  if (!isValidReleaseRepo(releaseRepo)) throw new Error(`Invalid release repo slug: ${releaseRepo}`);
  const parsed = parseSemver(version);
  if (!parsed) throw new Error(`Invalid release version: ${version}`);
  return `https://github.com/${releaseRepo}/releases/tag/v${parsed.normalized}`;
}

const ALLOWED_PREF_KEYS = new Set(['track', 'autoCheck', 'autoDownload']);

export function validatePreferencesPatch(patch: unknown): Partial<DesktopUpdatePreferences> {
  if (!patch || typeof patch !== 'object' || Array.isArray(patch)) {
    throw new Error('Invalid update preferences patch');
  }
  const rec = patch as Record<string, unknown>;
  for (const key of Object.keys(rec)) {
    if (!ALLOWED_PREF_KEYS.has(key)) throw new Error(`Invalid update preference key: ${key}`);
  }
  const out: Partial<DesktopUpdatePreferences> = {};
  if ('track' in rec && rec.track !== undefined) {
    if (rec.track !== 'stable' && rec.track !== 'beta') throw new Error('Invalid update preference: track');
    out.track = rec.track;
  }
  for (const key of ['autoCheck', 'autoDownload'] as const) {
    if (key in rec && rec[key] !== undefined) {
      if (typeof rec[key] !== 'boolean') throw new Error(`Invalid update preference: ${key}`);
      out[key] = rec[key];
    }
  }
  return out;
}

export function isAllowedReleaseUrl(rawUrl: unknown, releaseRepo: string): rawUrl is string {
  if (!isValidReleaseRepo(releaseRepo) || !isSafeExternalUrl(rawUrl)) return false;
  let parsed: URL;
  try { parsed = new URL(rawUrl); } catch { return false; }
  if (
    parsed.protocol !== 'https:' ||
    parsed.hostname.toLowerCase() !== 'github.com' ||
    parsed.port !== '' ||
    parsed.username !== '' ||
    parsed.password !== ''
  ) {
    return false;
  }
  const prefix = `/${releaseRepo}/releases`;
  if (parsed.pathname !== prefix && !parsed.pathname.startsWith(`${prefix}/`)) return false;
  try {
    const decoded = decodeURIComponent(parsed.pathname);
    return !decoded.includes('..') && !decoded.includes('\\');
  } catch {
    return false;
  }
}
