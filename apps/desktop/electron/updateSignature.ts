import crypto from 'node:crypto';
import fs from 'node:fs';
import {
  buildReleaseTagUrl, compareSemver, isNewerVersion, isValidReleaseRepo, resolveManifestFileName,
} from './updaterConfig';

export const MAX_MANIFEST_BYTES = 1_048_576;
export const MAX_SIGNATURE_BYTES = 16_384;
export const MANIFEST_FETCH_TIMEOUT_MS = 15_000;

export interface TrustedKeyEntry { public_key_ed25519: string; label?: string; }
export type TrustedKeyMap = Record<string, TrustedKeyEntry>;
export interface SignatureEnvelope { created_at_utc: string; key_id: string; public_key_ed25519: string; signature: string; }
export interface ParsedManifestFile { url: string; sha512: string; size?: number; blockMapSize?: number; }
export interface ParsedUpdateManifest { version: string; path?: string; sha512?: string; releaseDate?: string; files: ParsedManifestFile[]; }
export interface UpdateInfoLike { version: string; path?: string; sha512?: string; files?: ReadonlyArray<{ url: string; sha512?: string; size?: number }>; }
export interface VerifiedManifestResult { keyId: string; createdAtUtc: string; manifest: ParsedUpdateManifest; }
export interface VerifyRemoteManifestOptions {
  manifestUrl: string; sigUrl: string; updateInfo: UpdateInfoLike; platform: NodeJS.Platform; arch: string;
  currentVersion: string; trustedKeys: TrustedKeyMap; allowLoopbackHttp?: boolean; fetchFn?: typeof fetch; timeoutMs?: number;
}
export interface FetchNewestReleaseTagOptions {
  releaseRepo: string; fetchFn?: typeof fetch; timeoutMs?: number; allowLoopbackHttp?: boolean;
}

export class UpdateVerificationError extends Error {
  readonly code: 'verification_failed' | 'network_error';
  constructor(code: 'verification_failed' | 'network_error', message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = 'UpdateVerificationError';
    this.code = code;
  }
}

const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const KEY_ID_RE = /^[0-9a-f]{32}$/;
const BASE64_RE = /^[A-Za-z0-9+/]+={0,2}$/;
const RFC3339_UTC_RE = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d{1,9})?Z$/;
const YAML_KEY_RE = /^([A-Za-z_][A-Za-z0-9_-]*):(?:\s(.*)|\s*)$/;
const SINGLE_QUOTED_RE = /^'((?:[^']|'')*)'(?:\s*(?:#.*)?)?$/;
const DOUBLE_QUOTED_RE = /^"((?:\\.|[^"\\])*)"(?:\s*(?:#.*)?)?$/;
const NON_NEG_INT_RE = /^\d+$/;
const ENVELOPE_KEYS = new Set(['created_at_utc', 'key_id', 'public_key_ed25519', 'signature']);
const TOP_SCALAR_KEYS = new Set(['version', 'path', 'sha512', 'releaseDate']);
const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '[::1]', '::1']);

const verifyFail = (msg: string, cause?: unknown): UpdateVerificationError =>
  new UpdateVerificationError('verification_failed', msg, cause === undefined ? undefined : { cause });
const networkFail = (msg: string, cause?: unknown): UpdateVerificationError =>
  new UpdateVerificationError('network_error', msg, cause === undefined ? undefined : { cause });
const isPlainObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const stripQueryAndHash = (url: string): string => url.split(/[?#]/, 1)[0].toLowerCase();

function requireManifestFileName(platform: NodeJS.Platform, arch: string): string {
  try { return resolveManifestFileName(platform, arch); }
  catch (err) { throw verifyFail(err instanceof Error ? err.message : `Unsupported target ${platform}/${arch}`, err); }
}

function parseUrlWithoutCreds(rawUrl: string, label: string): URL {
  let parsed: URL;
  try { parsed = new URL(rawUrl); } catch (err) { throw verifyFail(`Invalid ${label}: ${rawUrl}`, err); }
  if (parsed.username || parsed.password) throw verifyFail(`${label} must not contain embedded credentials`);
  return parsed;
}

function decodeStrictBase64(value: unknown, expectedBytes: number, label: string): Buffer {
  if (typeof value !== 'string' || !value || value.length % 4 !== 0 || !BASE64_RE.test(value)) throw verifyFail(`Invalid base64 for ${label}`);
  const buf = Buffer.from(value, 'base64');
  if (buf.byteLength !== expectedBytes || buf.toString('base64') !== value) throw verifyFail(`Invalid byte length or non-canonical base64 for ${label}`);
  return buf;
}

function decodeKeyForId(b64: unknown, keyId: string, label: string): Buffer {
  const raw = decodeStrictBase64(b64, 32, label);
  if (computeEd25519KeyId(raw) !== keyId) throw verifyFail(`${label} does not match key_id ${keyId}`);
  return raw;
}

function isValidUtcRfc3339(value: string): boolean {
  const m = RFC3339_UTC_RE.exec(value);
  if (!m) return false;
  const [y, mo, d, hh, mm, ss] = m.slice(1, 7).map(Number);
  const dt = new Date(Date.UTC(y, mo - 1, d, hh, mm, ss));
  return dt.getUTCFullYear() === y && dt.getUTCMonth() === mo - 1 && dt.getUTCDate() === d
    && dt.getUTCHours() === hh && dt.getUTCMinutes() === mm && dt.getUTCSeconds() === ss;
}

export function computeEd25519KeyId(rawPublicKey32: Buffer): string {
  if (!Buffer.isBuffer(rawPublicKey32) || rawPublicKey32.byteLength !== 32) throw verifyFail('Ed25519 public key must be 32 bytes');
  return crypto.createHash('sha256').update(rawPublicKey32).digest('hex').slice(0, 32);
}

export function loadTrustedUpdateKeys(filePath: string): TrustedKeyMap {
  if (!filePath?.trim()) return {};
  let parsed: unknown;
  try {
    const stat = fs.lstatSync(filePath);
    if (stat.isSymbolicLink() || !stat.isFile() || stat.size > MAX_MANIFEST_BYTES) return {};
    parsed = JSON.parse(fs.readFileSync(filePath, 'utf8'));
  } catch { return {}; }
  if (!isPlainObject(parsed)) return {};
  const trusted: TrustedKeyMap = {};
  for (const [keyId, entry] of Object.entries(parsed)) {
    if (!KEY_ID_RE.test(keyId) || !isPlainObject(entry) || !Object.keys(entry).every((k) => k === 'public_key_ed25519' || k === 'label')
      || typeof entry.public_key_ed25519 !== 'string' || (entry.label !== undefined && typeof entry.label !== 'string')) continue;
    try {
      const trimmedKey = entry.public_key_ed25519.trim(), trimmedLabel = entry.label?.trim();
      decodeKeyForId(trimmedKey, keyId, 'trusted public key');
      trusted[keyId] = trimmedLabel ? { public_key_ed25519: trimmedKey, label: trimmedLabel } : { public_key_ed25519: trimmedKey };
    } catch { continue; }
  }
  return trusted;
}

export function verifyDetachedEd25519(payloadBytes: Buffer, envelopeRaw: string, trustedKeys: TrustedKeyMap): { keyId: string; createdAtUtc: string } {
  if (!Buffer.isBuffer(payloadBytes)) throw verifyFail('Manifest payload must be a Buffer');
  if (typeof envelopeRaw !== 'string' || Buffer.byteLength(envelopeRaw, 'utf8') > MAX_SIGNATURE_BYTES) throw verifyFail('Signature envelope missing or oversized');
  if (!isPlainObject(trustedKeys) || Object.keys(trustedKeys).length === 0) throw verifyFail('No trusted update signing keys configured');
  let raw: unknown;
  try { raw = JSON.parse(envelopeRaw); } catch (err) { throw verifyFail('Malformed JSON in signature envelope', err); }
  if (!isPlainObject(raw)) throw verifyFail('Signature envelope must be a JSON object');
  const keys = Object.keys(raw);
  if (keys.length !== ENVELOPE_KEYS.size || !keys.every((k) => ENVELOPE_KEYS.has(k) && typeof raw[k] === 'string')) throw verifyFail('Signature envelope must contain only canonical string fields');
  const env = raw as unknown as SignatureEnvelope;
  if (!isValidUtcRfc3339(env.created_at_utc) || !KEY_ID_RE.test(env.key_id)) throw verifyFail('Invalid signature envelope metadata');
  const rawPubKey = decodeKeyForId(env.public_key_ed25519, env.key_id, 'public_key_ed25519');
  if (!Object.prototype.hasOwnProperty.call(trustedKeys, env.key_id)) throw verifyFail(`Signing key ${env.key_id} is not trusted`);
  const trustedPubKey = decodeKeyForId(trustedKeys[env.key_id]?.public_key_ed25519, env.key_id, 'trusted public key');
  if (!crypto.timingSafeEqual(trustedPubKey, rawPubKey)) throw verifyFail('Envelope public key mismatch with trust store');
  const sigBytes = decodeStrictBase64(env.signature, 64, 'signature');
  const keyObj = crypto.createPublicKey({ key: Buffer.concat([ED25519_SPKI_PREFIX, trustedPubKey]), format: 'der', type: 'spki' });
  if (!crypto.verify(null, payloadBytes, keyObj, sigBytes)) throw verifyFail('Ed25519 manifest signature verification failed');
  return { keyId: env.key_id, createdAtUtc: env.created_at_utc };
}

function parseYamlScalar(rawValue: string, lineNo: number): string {
  const s = rawValue.trim();
  if (!s) return '';
  if (s[0] === "'") { const m = SINGLE_QUOTED_RE.exec(s); if (!m) throw verifyFail(`Invalid single-quoted scalar on line ${lineNo}`); return m[1].replace(/''/g, "'"); }
  if (s[0] === '"') {
    const m = DOUBLE_QUOTED_RE.exec(s);
    if (!m) throw verifyFail(`Invalid double-quoted scalar on line ${lineNo}`);
    try { return JSON.parse(`"${m[1]}"`) as string; } catch (err) { throw verifyFail(`Invalid double-quoted scalar on line ${lineNo}`, err); }
  }
  if (/^[!&*{[|>%@`]/.test(s)) throw verifyFail(`Unsupported YAML syntax on line ${lineNo}`);
  return s.replace(/\s+#.*$/, '').trim();
}

function parseYamlKeyVal(kv: string, seen: Set<string>, lineNo: number): [string, string] {
  const m = YAML_KEY_RE.exec(kv);
  if (!m) throw verifyFail(`Malformed YAML mapping on line ${lineNo}`);
  const [, key, rawVal = ''] = m;
  if (seen.has(key)) throw verifyFail(`Duplicate YAML key '${key}' on line ${lineNo}`);
  seen.add(key);
  return [key, parseYamlScalar(rawVal, lineNo)];
}

export function parseUpdateManifestYaml(yamlText: string): ParsedUpdateManifest {
  if (typeof yamlText !== 'string' || yamlText.includes('\0') || Buffer.byteLength(yamlText, 'utf8') > MAX_MANIFEST_BYTES) {
    throw verifyFail('Update manifest YAML is missing, malformed, or exceeds size limit');
  }
  const top: Record<string, string> = {}, seenTop = new Set<string>();
  const rawFiles: Array<{ fields: Record<string, string | number>; seen: Set<string> }> = [];
  let inFiles = false, itemDashIndent = -1, sawContent = false;
  const setFileField = (entry: { fields: Record<string, string | number>; seen: Set<string> }, kv: string, lineNo: number): void => {
    const [key, val] = parseYamlKeyVal(kv, entry.seen, lineNo);
    if (key === 'size' || key === 'blockMapSize') {
      const num = NON_NEG_INT_RE.test(val) ? Number(val) : NaN;
      if (!Number.isSafeInteger(num)) throw verifyFail(`Invalid integer for ${key} on line ${lineNo}`);
      entry.fields[key] = num;
    } else if (key === 'url' || key === 'sha512') entry.fields[key] = val;
  };
  for (const [idx, rawLine] of yamlText.split(/\r?\n/).entries()) {
    const lineNo = idx + 1, trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#') || (!sawContent && trimmed === '---')) continue;
    if (trimmed === '...') break;
    const indent = rawLine.length - rawLine.trimStart().length;
    if (rawLine.slice(0, indent).includes('\t')) throw verifyFail(`Tab indentation forbidden on line ${lineNo}`);
    sawContent = true;
    if (indent === 0 && !trimmed.startsWith('-')) {
      inFiles = false;
      const [key, val] = parseYamlKeyVal(trimmed, seenTop, lineNo);
      if (key === 'files') { if (val) throw verifyFail(`Expected block list for 'files' on line ${lineNo}`); inFiles = true; }
      else if (TOP_SCALAR_KEYS.has(key)) top[key] = val;
      continue;
    }
    if (!inFiles) throw verifyFail(`Unexpected indentation on line ${lineNo}`);
    if (trimmed === '-' || trimmed.startsWith('- ')) {
      if (itemDashIndent < 0) itemDashIndent = indent;
      else if (indent !== itemDashIndent) throw verifyFail(`Inconsistent list indentation on line ${lineNo}`);
      const entry = { fields: {} as Record<string, string | number>, seen: new Set<string>() };
      rawFiles.push(entry);
      const rest = trimmed.slice(1).trim();
      if (rest && !rest.startsWith('#')) setFileField(entry, rest, lineNo);
    } else {
      const current = rawFiles[rawFiles.length - 1];
      if (!current || indent <= itemDashIndent) throw verifyFail(`Malformed list property indentation on line ${lineNo}`);
      setFileField(current, trimmed, lineNo);
    }
  }
  if (!top.version || rawFiles.length === 0) throw verifyFail('Update manifest YAML requires version and non-empty files');
  const seenUrls = new Set<string>();
  const files: ParsedManifestFile[] = rawFiles.map((entry, idx) => {
    const { url, sha512, size, blockMapSize } = entry.fields;
    if (typeof url !== 'string' || !url || typeof sha512 !== 'string' || !sha512 || seenUrls.has(url)) throw verifyFail(`Invalid or duplicate manifest files[${idx}]`);
    seenUrls.add(url);
    return { url, sha512, ...(typeof size === 'number' ? { size } : {}), ...(typeof blockMapSize === 'number' ? { blockMapSize } : {}) };
  });
  return { version: top.version, files, ...(top.path ? { path: top.path } : {}), ...(top.sha512 ? { sha512: top.sha512 } : {}), ...(top.releaseDate ? { releaseDate: top.releaseDate } : {}) };
}

export function assertManifestMatchesUpdateInfo(manifest: ParsedUpdateManifest, updateInfo: UpdateInfoLike, platform: NodeJS.Platform, arch: string): void {
  requireManifestFileName(platform, arch);
  if (!manifest.version || manifest.version !== updateInfo.version) throw verifyFail(`Manifest version '${manifest.version}' mismatch`);
  if (!Array.isArray(manifest.files) || manifest.files.length === 0) throw verifyFail('Signed manifest contains no files');
  const signedByUrl = new Map<string, ParsedManifestFile>();
  for (const f of manifest.files) {
    if (!f.url || !f.sha512 || signedByUrl.has(f.url)) throw verifyFail(`Invalid or duplicate manifest file '${f.url}'`);
    signedByUrl.set(f.url, f);
  }
  const updateFiles: ReadonlyArray<{ url: string; sha512?: string; size?: number }> = updateInfo.files?.length
    ? updateInfo.files : updateInfo.path && updateInfo.sha512 ? [{ url: updateInfo.path, sha512: updateInfo.sha512 }] : [];
  if (updateFiles.length === 0) throw verifyFail('UpdateInfo contains no verifiable files');
  if (updateInfo.path !== undefined && ((manifest.path !== undefined && updateInfo.path !== manifest.path) || !signedByUrl.has(updateInfo.path))) throw verifyFail('UpdateInfo path mismatch');
  if (updateInfo.sha512 !== undefined && ((manifest.sha512 !== undefined && updateInfo.sha512 !== manifest.sha512)
    || (updateInfo.path !== undefined && signedByUrl.get(updateInfo.path)?.sha512 !== updateInfo.sha512))) throw verifyFail('UpdateInfo sha512 mismatch');
  for (const uFile of updateFiles) {
    const signed = uFile.url && uFile.sha512 ? signedByUrl.get(uFile.url) : undefined;
    if (!signed || signed.sha512 !== uFile.sha512 || (uFile.size !== undefined && signed.size !== uFile.size)) throw verifyFail(`UpdateInfo file '${uFile.url}' failed binding`);
  }
  if (platform !== 'darwin') return;
  if ((manifest.path && stripQueryAndHash(manifest.path).endsWith('.dmg')) || (updateInfo.path && stripQueryAndHash(updateInfo.path).endsWith('.dmg'))) throw verifyFail('macOS path must not reference .dmg');
  for (const [list, label] of [[manifest.files, 'manifest'], [updateFiles, 'updateInfo']] as const) {
    if (list.some((i) => stripQueryAndHash(i.url).endsWith('.dmg'))) throw verifyFail(`macOS ${label} must not reference .dmg`);
    if (!list.some((i) => { const c = stripQueryAndHash(i.url); return c.endsWith('.zip') && (arch === 'arm64' ? c.includes('arm64') : !c.includes('arm64')); })) {
      throw verifyFail(`macOS ${label} missing required .zip for darwin/${arch}`);
    }
  }
}

export function resolveManifestUrls(opts: {
  releaseRepo: string; version: string; platform: NodeJS.Platform; arch: string; feedBaseUrlOverride?: string | null;
}): { manifestUrl: string; sigUrl: string; manifestFileName: string } {
  const manifestFileName = requireManifestFileName(opts.platform, opts.arch);
  const override = opts.feedBaseUrlOverride?.trim();
  if (override) {
    const base = parseUrlWithoutCreds(override, 'feedBaseUrlOverride');
    if (base.search || base.hash) throw verifyFail('feedBaseUrlOverride must not contain query or fragment');
    base.pathname = `${base.pathname.replace(/\/+$/, '')}/${manifestFileName}`;
    const manifestUrl = base.toString();
    return { manifestUrl, sigUrl: `${manifestUrl}.sig`, manifestFileName };
  }
  let downloadBase: string;
  try { downloadBase = buildReleaseTagUrl(opts.releaseRepo, opts.version).replace('/releases/tag/', '/releases/download/'); }
  catch (err) { throw verifyFail(err instanceof Error ? err.message : 'Invalid release repo or version', err); }
  const manifestUrl = `${downloadBase}/${manifestFileName}`;
  return { manifestUrl, sigUrl: `${manifestUrl}.sig`, manifestFileName };
}

function assertAllowedUpdateUrl(rawUrl: string, allowLoopbackHttp: boolean): void {
  const parsed = parseUrlWithoutCreds(rawUrl, 'update URL');
  if (parsed.protocol === 'https:') return;
  if (parsed.protocol === 'http:' && allowLoopbackHttp && LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) return;
  throw verifyFail(`Refusing insecure update URL protocol/host: ${parsed.protocol}//${parsed.host}`);
}

async function fetchBoundedBytes(
  url: string, maxBytes: number, label: string,
  opts: { allowLoopbackHttp: boolean; fetchFn: typeof fetch; timeoutMs: number; isSignature: boolean; headers?: Record<string, string> },
): Promise<Buffer> {
  assertAllowedUpdateUrl(url, opts.allowLoopbackHttp);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), opts.timeoutMs);
  try {
    let resp: Response;
    try { resp = await opts.fetchFn(url, { signal: controller.signal, redirect: 'follow', ...(opts.headers ? { headers: opts.headers } : {}) }); }
    catch (err) { throw networkFail(`Failed to fetch ${label}`, err); }
    if (resp.url) assertAllowedUpdateUrl(resp.url, opts.allowLoopbackHttp);
    if (!resp.ok) {
      await resp.body?.cancel?.().catch(() => {});
      if (opts.isSignature && (resp.status === 404 || resp.status === 410)) throw verifyFail(`Missing detached signature (HTTP ${resp.status})`);
      throw networkFail(`HTTP ${resp.status} while fetching ${label}`);
    }
    const cl = resp.headers?.get?.('content-length');
    if (cl && Number(cl) > maxBytes) { await resp.body?.cancel?.().catch(() => {}); throw verifyFail(`${label} exceeds ${maxBytes} bytes`); }
    try {
      if (!resp.body || typeof resp.body.getReader !== 'function') {
        const buf = Buffer.from(await resp.arrayBuffer());
        if (buf.byteLength > maxBytes) throw verifyFail(`${label} exceeds ${maxBytes} bytes`);
        return buf;
      }
      const reader = resp.body.getReader(), chunks: Uint8Array[] = [];
      let total = 0;
      for (let step = await reader.read(); !step.done; step = await reader.read()) {
        if (!step.value) continue;
        total += step.value.byteLength;
        if (total > maxBytes) { await reader.cancel().catch(() => {}); throw verifyFail(`${label} exceeds ${maxBytes} bytes`); }
        chunks.push(step.value);
      }
      return Buffer.concat(chunks, total);
    } catch (err) { throw err instanceof UpdateVerificationError ? err : networkFail(`Stream read error for ${label}`, err); }
  } finally { clearTimeout(timer); }
}

const ATOM_ENTRY_RE = /<entry\b[^>]*>([\s\S]*?)<\/entry>/gi;
const ATOM_BODY_STRIP_RE = /<!\[CDATA\[[\s\S]*?\]\]>|<content\b[^>]*>[\s\S]*?<\/content>|<summary\b[^>]*>[\s\S]*?<\/summary>/gi;
const ATOM_LINK_RE = /<link\b([^>]*)\/?>/gi;
const ATOM_HREF_RE = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')/i;
const GITHUB_TAG_PATH_RE = /^\/([^/]+)\/([^/]+)\/releases\/tag\/([A-Za-z0-9._+-]+)$/;

export function parseNewestTagFromAtom(atomXml: string, expectedReleaseRepo?: string): string | null {
  if (typeof atomXml !== 'string' || atomXml.includes('\0') || Buffer.byteLength(atomXml, 'utf8') > MAX_MANIFEST_BYTES) {
    throw verifyFail('GitHub releases feed is missing, malformed, or exceeds size limit');
  }
  if (expectedReleaseRepo !== undefined && !isValidReleaseRepo(expectedReleaseRepo)) {
    throw verifyFail(`Invalid release repo slug: ${expectedReleaseRepo}`);
  }
  const expectedLower = expectedReleaseRepo?.toLowerCase();
  let bestTag: string | null = null;
  for (const entryMatch of atomXml.matchAll(ATOM_ENTRY_RE)) {
    const headerSlice = entryMatch[1].replace(ATOM_BODY_STRIP_RE, '');
    for (const linkMatch of headerSlice.matchAll(ATOM_LINK_RE)) {
      const hrefMatch = ATOM_HREF_RE.exec(linkMatch[1]);
      const rawHref = (hrefMatch?.[1] ?? hrefMatch?.[2] ?? '').trim();
      if (!rawHref) continue;
      let parsed: URL;
      try { parsed = new URL(rawHref); } catch { continue; }
      if (parsed.protocol !== 'https:' || parsed.hostname.toLowerCase() !== 'github.com'
          || parsed.port !== '' || parsed.username || parsed.password || parsed.search || parsed.hash) continue;
      const pathMatch = GITHUB_TAG_PATH_RE.exec(parsed.pathname);
      if (!pathMatch) continue;
      const [, owner, repo, tag] = pathMatch;
      if (expectedLower && `${owner}/${repo}`.toLowerCase() !== expectedLower) continue;
      let cmp: number;
      try { cmp = bestTag === null ? (compareSemver(tag, tag), 1) : compareSemver(tag, bestTag); } catch { continue; }
      if (cmp > 0) bestTag = tag;
    }
  }
  return bestTag;
}

export async function fetchNewestGitHubReleaseTag(opts: FetchNewestReleaseTagOptions): Promise<string | null> {
  if (!isValidReleaseRepo(opts.releaseRepo)) throw verifyFail(`Invalid release repo slug: ${opts.releaseRepo}`);
  const fetchFn = opts.fetchFn ?? globalThis.fetch;
  const timeoutMs = typeof opts.timeoutMs === 'number' && opts.timeoutMs > 0 ? opts.timeoutMs : MANIFEST_FETCH_TIMEOUT_MS;
  const atomUrl = `https://github.com/${opts.releaseRepo}/releases.atom`;
  const atomBytes = await fetchBoundedBytes(atomUrl, MAX_MANIFEST_BYTES, 'GitHub releases feed', {
    allowLoopbackHttp: opts.allowLoopbackHttp === true, fetchFn, timeoutMs, isSignature: false,
    headers: { accept: 'application/atom+xml, application/xml, text/xml;q=0.9' },
  });
  return parseNewestTagFromAtom(atomBytes.toString('utf8'), opts.releaseRepo);
}

export async function verifyRemoteUpdateManifest(opts: VerifyRemoteManifestOptions): Promise<VerifiedManifestResult> {
  requireManifestFileName(opts.platform, opts.arch);
  if (!isNewerVersion(opts.updateInfo.version, opts.currentVersion)) throw verifyFail(`Refusing downgrade or equal version (${opts.updateInfo.version} <= ${opts.currentVersion})`);
  const allowLoopbackHttp = opts.allowLoopbackHttp === true;
  assertAllowedUpdateUrl(opts.manifestUrl, allowLoopbackHttp);
  assertAllowedUpdateUrl(opts.sigUrl, allowLoopbackHttp);
  if (!isPlainObject(opts.trustedKeys) || Object.keys(opts.trustedKeys).length === 0) throw verifyFail('No trusted update signing keys configured');
  const fetchFn = opts.fetchFn ?? globalThis.fetch;
  const timeoutMs = typeof opts.timeoutMs === 'number' && opts.timeoutMs > 0 ? opts.timeoutMs : MANIFEST_FETCH_TIMEOUT_MS;
  const manifestBytes = await fetchBoundedBytes(opts.manifestUrl, MAX_MANIFEST_BYTES, 'update manifest', { allowLoopbackHttp, fetchFn, timeoutMs, isSignature: false });
  const sigBytes = await fetchBoundedBytes(opts.sigUrl, MAX_SIGNATURE_BYTES, 'manifest signature', { allowLoopbackHttp, fetchFn, timeoutMs, isSignature: true });
  const { keyId, createdAtUtc } = verifyDetachedEd25519(manifestBytes, sigBytes.toString('utf8'), opts.trustedKeys);
  const manifest = parseUpdateManifestYaml(manifestBytes.toString('utf8'));
  if (!isNewerVersion(manifest.version, opts.currentVersion)) throw verifyFail(`Signed manifest version (${manifest.version}) is not newer than ${opts.currentVersion}`);
  assertManifestMatchesUpdateInfo(manifest, opts.updateInfo, opts.platform, opts.arch);
  return { keyId, createdAtUtc, manifest };
}
