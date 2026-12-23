import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const BLOCKED_POSIX_SYSTEM_ROOTS: readonly string[] = [
  '/etc',
  '/private/etc',
  '/proc',
  '/sys',
  '/dev',
  '/boot',
  '/root',
  '/run',
  '/sbin',
  '/usr/sbin',
  '/var/run',
  '/private/var/run',
];

export const BLOCKED_HOME_SUBDIRS: readonly string[] = ['.ssh', '.gnupg', '.aws', '.kube'];

export const BLOCKED_WINDOWS_SYSTEM_DIRS: readonly string[] = [
  'windows',
  'program files',
  'program files (x86)',
  'programdata',
];

export const BLOCKED_OPEN_EXTENSIONS: ReadonlySet<string> = new Set([
  '.app',
  '.appimage',
  '.bat',
  '.cjs',
  '.cmd',
  '.com',
  '.command',
  '.desktop',
  '.dmg',
  '.exe',
  '.jar',
  '.js',
  '.lnk',
  '.mjs',
  '.msi',
  '.pkg',
  '.ps1',
  '.py',
  '.rb',
  '.scr',
  '.sh',
  '.vbs',
]);

export interface WebFrameLike {
  readonly url?: string;
  readonly origin?: string;
  readonly top?: WebFrameLike | null;
}

export interface MainWindowLike {
  readonly destroyed: boolean;
  readonly webContentsId: number;
  readonly mainFrame: WebFrameLike | null;
}

export interface BeforeSendHeadersLike {
  readonly webContentsId?: number;
  readonly resourceType: string;
  readonly url: string;
  readonly frame?: WebFrameLike | null;
  readonly requestHeaders: Record<string, string>;
}

export interface IpcSenderEventLike {
  readonly sender: { readonly id: number };
  readonly senderFrame: WebFrameLike | null;
}

export function buildTrustedOrigins(hostUrl: string, devUrl?: string): Set<string> {
  const origins = new Set<string>();
  for (const candidate of [hostUrl, devUrl]) {
    if (!candidate) continue;
    try {
      const origin = new URL(candidate).origin;
      if (origin && origin !== 'null') {
        origins.add(origin);
      }
    } catch {
      // Ignore malformed URLs
    }
  }
  return origins;
}

export function getHeaderCaseInsensitive(
  headers: Record<string, string>,
  targetLower: string,
): string | undefined {
  for (const [key, value] of Object.entries(headers)) {
    if (key.toLowerCase() === targetLower) {
      return value;
    }
  }
  return undefined;
}

export function stripHeaderCaseInsensitive(
  headers: Record<string, string>,
  targetLower: string,
): Record<string, string> {
  const cleaned: Record<string, string> = {};
  for (const [key, value] of Object.entries(headers)) {
    if (key.toLowerCase() !== targetLower) {
      cleaned[key] = value;
    }
  }
  return cleaned;
}

export const FLOATING_BAR_IPC_CHANNELS = Object.freeze([
  'surface:bar-resize',
  'surface:bar-hide',
  'surface:focus-main',
] as const);

export type FloatingBarIpcChannel = (typeof FLOATING_BAR_IPC_CHANNELS)[number];

export function shouldInjectIpcSecret(
  details: BeforeSendHeadersLike,
  trustedWindows: MainWindowLike | readonly (MainWindowLike | null | undefined)[] | null,
  trustedOrigins: ReadonlySet<string>,
): boolean {
  if (!trustedWindows) {
    return false;
  }
  const candidates: readonly (MainWindowLike | null | undefined)[] = Array.isArray(trustedWindows)
    ? trustedWindows
    : [trustedWindows as MainWindowLike];
  const matchedWin = candidates.find(
    (win): win is MainWindowLike =>
      Boolean(win && !win.destroyed && win.mainFrame && details.webContentsId === win.webContentsId),
  );
  if (!matchedWin || !matchedWin.mainFrame) {
    return false;
  }
  if (details.resourceType === 'subFrame') {
    return false;
  }

  if (details.frame != null) {
    if (details.frame !== matchedWin.mainFrame) {
      return false;
    }
    if (details.frame.top !== undefined && details.frame.top !== details.frame) {
      return false;
    }
  } else if (details.resourceType !== 'mainFrame') {
    return false;
  }

  const originHeader = getHeaderCaseInsensitive(details.requestHeaders, 'origin');
  if (originHeader !== undefined) {
    const trimmedOrigin = originHeader.trim();
    if (trimmedOrigin === '' || trimmedOrigin === 'null' || !trustedOrigins.has(trimmedOrigin)) {
      return false;
    }
  }

  if (details.resourceType === 'mainFrame') {
    try {
      const targetOrigin = new URL(details.url).origin;
      return targetOrigin !== 'null' && trustedOrigins.has(targetOrigin);
    } catch {
      return false;
    }
  }

  const frameOrigin = details.frame?.origin ?? '';
  if (frameOrigin === '' || frameOrigin === 'null' || !trustedOrigins.has(frameOrigin)) {
    return false;
  }
  if (details.frame?.url) {
    try {
      const frameUrlOrigin = new URL(details.frame.url).origin;
      if (frameUrlOrigin === 'null' || !trustedOrigins.has(frameUrlOrigin)) {
        return false;
      }
    } catch {
      return false;
    }
  }
  return true;
}

function assertPinnedWindowIpcSender(
  event: IpcSenderEventLike,
  targetWin: MainWindowLike | null,
  trustedOrigins: ReadonlySet<string>,
  label: string,
): void {
  if (!targetWin || targetWin.destroyed || event.sender.id !== targetWin.webContentsId) {
    throw new Error(`Untrusted ${label}IPC sender`);
  }
  if (!event.senderFrame || !targetWin.mainFrame || event.senderFrame !== targetWin.mainFrame) {
    throw new Error(`${label ? `${label.trim()} ` : ''}IPC forbidden from subframe or missing senderFrame`);
  }
  const frameUrl = event.senderFrame.url;
  if (!frameUrl) {
    throw new Error(`Untrusted ${label}IPC senderFrame URL`);
  }
  let origin: string;
  try {
    origin = new URL(frameUrl).origin;
  } catch {
    throw new Error(`Malformed ${label}IPC senderFrame URL`);
  }
  if (origin === 'null' || !trustedOrigins.has(origin)) {
    throw new Error(`Untrusted ${label}IPC sender origin`);
  }
}

export function assertTrustedIpcSender(
  event: IpcSenderEventLike,
  mainWin: MainWindowLike | null,
  trustedOrigins: ReadonlySet<string>,
): void {
  assertPinnedWindowIpcSender(event, mainWin, trustedOrigins, '');
}

export function assertFloatingBarIpcSender(
  event: IpcSenderEventLike,
  barWin: MainWindowLike | null,
  trustedOrigins: ReadonlySet<string>,
): void {
  assertPinnedWindowIpcSender(event, barWin, trustedOrigins, 'floating bar ');
}

export function isTrustedNavigationUrl(
  rawUrl: string,
  trustedOrigins: ReadonlySet<string>,
): boolean {
  try {
    const origin = new URL(rawUrl).origin;
    return origin !== 'null' && trustedOrigins.has(origin);
  } catch {
    return false;
  }
}

export function isSafeExternalUrl(rawUrl: unknown): rawUrl is string {
  if (typeof rawUrl !== 'string' || rawUrl.trim().length === 0) {
    return false;
  }
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === 'https:' || parsed.protocol === 'http:';
  } catch {
    return false;
  }
}

export function canonicalizeDirectory(dirPath: string): string | null {
  if (!dirPath || dirPath.trim().length === 0 || dirPath.includes('\0')) {
    return null;
  }
  try {
    const real = fs.realpathSync(dirPath.trim());
    return fs.statSync(real).isDirectory() ? real : null;
  } catch {
    return null;
  }
}

export function addAllowedWorkspaceRoot(
  allowedWorkspaceRoots: Set<string>,
  candidateDir: string,
): string | null {
  const canonical = canonicalizeDirectory(candidateDir);
  if (canonical) {
    allowedWorkspaceRoots.add(canonical);
  }
  return canonical;
}

export function parseAllowedWorkspaceRoots(
  rawEnv: string | undefined,
  delimiter = path.delimiter,
): string[] {
  if (!rawEnv || rawEnv.trim().length === 0) {
    return [];
  }
  const roots: string[] = [];
  const seen = new Set<string>();
  for (const piece of rawEnv.split(delimiter)) {
    const canonical = canonicalizeDirectory(piece);
    if (canonical && !seen.has(canonical)) {
      seen.add(canonical);
      roots.push(canonical);
    }
  }
  return roots;
}

export function isPathWithinRoot(
  realTarget: string,
  realRoot: string,
  platform: NodeJS.Platform = process.platform,
): boolean {
  let normalizedTarget = path.resolve(realTarget);
  let normalizedRoot = path.resolve(realRoot);
  if (platform === 'win32') {
    normalizedTarget = normalizedTarget.toLowerCase();
    normalizedRoot = normalizedRoot.toLowerCase();
  }
  if (normalizedTarget === normalizedRoot) {
    return true;
  }
  const rootWithSep = normalizedRoot.endsWith(path.sep)
    ? normalizedRoot
    : `${normalizedRoot}${path.sep}`;
  return normalizedTarget.startsWith(rootWithSep);
}

function isPathWithinRootWithModule(
  realTarget: string,
  realRoot: string,
  platform: NodeJS.Platform,
): boolean {
  const pathMod = platform === 'win32' ? path.win32 : path.posix;
  let normalizedTarget = pathMod.resolve(realTarget);
  let normalizedRoot = pathMod.resolve(realRoot);
  if (platform === 'win32') {
    normalizedTarget = normalizedTarget.toLowerCase();
    normalizedRoot = normalizedRoot.toLowerCase();
  }
  if (normalizedTarget === normalizedRoot) {
    return true;
  }
  const rootWithSep = normalizedRoot.endsWith(pathMod.sep)
    ? normalizedRoot
    : `${normalizedRoot}${pathMod.sep}`;
  return normalizedTarget.startsWith(rootWithSep);
}

export function isProtectedWorkspaceRoot(
  canonicalDir: string,
  platform: NodeJS.Platform = process.platform,
  homeDir?: string,
): boolean {
  const pathMod = platform === 'win32' ? path.win32 : path.posix;
  const resolved = pathMod.resolve(canonicalDir);

  // Reject filesystem roots (e.g. "/" on POSIX, "C:\\" or UNC root on Windows).
  if (pathMod.dirname(resolved) === resolved) {
    return true;
  }

  const resolvedHome =
    homeDir ??
    (platform === 'win32'
      ? process.env.USERPROFILE || process.env.HOME
      : process.env.HOME || process.env.USERPROFILE) ??
    os.homedir();

  if (platform === 'win32') {
    const parsed = path.win32.parse(resolved);
    const rel = resolved.slice(parsed.root.length);
    const firstSegment = rel.split(/[\\/]+/).find((s) => s.length > 0)?.toLowerCase() ?? '';
    if (BLOCKED_WINDOWS_SYSTEM_DIRS.includes(firstSegment)) {
      return true;
    }
    if (resolvedHome) {
      for (const subdir of BLOCKED_HOME_SUBDIRS) {
        const sensitive = path.win32.join(resolvedHome, subdir);
        if (isPathWithinRootWithModule(resolved, sensitive, 'win32')) {
          return true;
        }
      }
    }
    return false;
  }

  for (const blocked of BLOCKED_POSIX_SYSTEM_ROOTS) {
    if (isPathWithinRootWithModule(resolved, blocked, platform)) {
      return true;
    }
    const realBlocked = canonicalizeDirectory(blocked);
    if (realBlocked && isPathWithinRootWithModule(resolved, realBlocked, platform)) {
      return true;
    }
  }

  if (resolvedHome) {
    const homeCandidates = new Set<string>([pathMod.resolve(resolvedHome)]);
    const realHome = canonicalizeDirectory(resolvedHome);
    if (realHome) {
      homeCandidates.add(pathMod.resolve(realHome));
    }
    for (const candidateHome of homeCandidates) {
      for (const subdir of BLOCKED_HOME_SUBDIRS) {
        const sensitive = pathMod.join(candidateHome, subdir);
        if (isPathWithinRootWithModule(resolved, sensitive, platform)) {
          return true;
        }
        const realSensitive = canonicalizeDirectory(sensitive);
        if (realSensitive && isPathWithinRootWithModule(resolved, realSensitive, platform)) {
          return true;
        }
      }
    }
  }

  return false;
}

export function acceptSyncedWorkspaceRoot(
  candidateDir: unknown,
  allowedWorkspaceRoots: Set<string>,
  envConstrainedRoots: ReadonlySet<string> | null,
  platform: NodeJS.Platform = process.platform,
): string | null {
  const canonical = validatedWorkspaceRoot(candidateDir, envConstrainedRoots, platform);
  if (canonical) allowedWorkspaceRoots.add(canonical);
  return canonical;
}

function validatedWorkspaceRoot(
  candidateDir: unknown,
  envConstrainedRoots: ReadonlySet<string> | null,
  platform: NodeJS.Platform,
): string | null {
  if (typeof candidateDir !== 'string') {
    return null;
  }
  const canonical = canonicalizeDirectory(candidateDir);
  if (!canonical) {
    return null;
  }
  if (isProtectedWorkspaceRoot(canonical, platform)) {
    return null;
  }
  if (envConstrainedRoots !== null) {
    // Fail closed when AGISTACK_ALLOWED_WORKSPACE_ROOTS is active but resolved to 0 valid roots.
    if (envConstrainedRoots.size === 0) {
      return null;
    }
    let withinConfigured = false;
    for (const root of envConstrainedRoots) {
      const realRoot = canonicalizeDirectory(root);
      if (
        realRoot && unchangedRoot(root, realRoot) && isPathWithinRoot(canonical, realRoot, platform)
      ) {
        withinConfigured = true;
        break;
      }
    }
    if (!withinConfigured) {
      return null;
    }
  }
  return canonical;
}

// The authenticated Host sends canonical paths. A symlink substituted for a
// previously mounted root cannot transfer that grant to its new destination.
function unchangedRoot(candidate: string, canonical: string): boolean {
  return path.isAbsolute(candidate) &&
    path.relative(path.toNamespacedPath(candidate), path.toNamespacedPath(canonical)) === '';
}

export function activeWorkspaceRoots(
  payload: unknown,
  envConstrainedRoots: ReadonlySet<string> | null,
): ReadonlySet<string> {
  const roots = new Set<string>();
  if (!payload || typeof payload !== 'object') return roots;
  const snapshot = payload as Record<string, unknown>;
  const primary = snapshot.current_root ?? snapshot.workspace_root;
  if (typeof primary !== 'string') return roots;
  // Support single-root Hosts, but never use saved profiles or recent history.
  const folders = snapshot.folders === undefined
    ? [{ path: primary, is_primary: true }]
    : snapshot.folders;
  if (!Array.isArray(folders) || !folders.length) return roots;
  for (const [index, folder] of folders.entries()) {
    if (!folder || typeof folder.path !== 'string' || folder.is_primary !== (index === 0)) {
      return new Set();
    }
    if (index === 0 && folder.path !== primary) return new Set();
    const canonical = validatedWorkspaceRoot(folder.path, envConstrainedRoots, process.platform);
    if (!canonical || !unchangedRoot(folder.path, canonical)) {
      if (index === 0) return new Set();
      continue;
    }
    roots.add(canonical);
  }
  return roots;
}

export function resolveAllowedWorkspacePath(
  rawPath: unknown,
  allowedWorkspaceRoots: ReadonlySet<string>,
  extraAllowedRoots: readonly string[] = [],
  platform: NodeJS.Platform = process.platform,
): string | null {
  if (typeof rawPath !== 'string') {
    return null;
  }
  const trimmed = rawPath.trim();
  if (trimmed.length === 0 || trimmed.includes('\0')) {
    return null;
  }
  let realTarget: string;
  try {
    realTarget = fs.realpathSync(trimmed);
  } catch {
    return null;
  }

  for (const root of [...allowedWorkspaceRoots, ...extraAllowedRoots]) {
    if (!root) continue;
    let realRoot: string;
    try {
      realRoot = fs.realpathSync(root);
    } catch {
      continue;
    }
    if (allowedWorkspaceRoots.has(root) && !unchangedRoot(root, realRoot)) continue;
    if (isPathWithinRoot(realTarget, realRoot, platform)) {
      return realTarget;
    }
  }
  return null;
}

export function validateRevealPath(
  rawPath: unknown,
  allowedWorkspaceRoots: ReadonlySet<string>,
  extraAllowedRoots: readonly string[] = [],
  platform: NodeJS.Platform = process.platform,
): string | null {
  return resolveAllowedWorkspacePath(rawPath, allowedWorkspaceRoots, extraAllowedRoots, platform);
}

export function validateOpenInAppPath(
  rawPath: unknown,
  allowedWorkspaceRoots: ReadonlySet<string>,
  platform: NodeJS.Platform = process.platform,
): string | null {
  if (typeof rawPath !== 'string') {
    return null;
  }
  const realTarget = resolveAllowedWorkspacePath(rawPath, allowedWorkspaceRoots, [], platform);
  if (!realTarget) {
    return null;
  }

  const rawExt = path.extname(rawPath.trim()).toLowerCase();
  const realExt = path.extname(realTarget).toLowerCase();
  if (BLOCKED_OPEN_EXTENSIONS.has(rawExt) || BLOCKED_OPEN_EXTENSIONS.has(realExt)) {
    return null;
  }

  const segments = realTarget.split(/[\\/]/);
  for (const segment of segments) {
    if (segment.toLowerCase().endsWith('.app')) {
      return null;
    }
  }

  let stat: fs.Stats;
  try {
    stat = fs.statSync(realTarget);
  } catch {
    return null;
  }
  if (!stat.isFile()) {
    return null;
  }
  if (platform !== 'win32' && (stat.mode & 0o111) !== 0) {
    return null;
  }

  return realTarget;
}
