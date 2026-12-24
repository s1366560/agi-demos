#!/usr/bin/env node
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const DEFAULT_RELEASE_REPO = 's1366560/agi-stack-releases';
export const UNIFIED_MANIFEST_NAMES = Object.freeze(['latest-mac.yml', 'latest.yml', 'latest-arm64.yml', 'latest-linux.yml', 'latest-linux-arm64.yml']);

const MAX_MANIFEST_BYTES = 1_048_576, MAX_SIGNATURE_BYTES = 16_384;
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const KEY_ID_RE = /^[0-9a-f]{32}$/, BASE64_RE = /^[A-Za-z0-9+/]+={0,2}$/, NON_NEG_INT_RE = /^\d+$/;
const RFC3339_UTC_RE = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d{1,9})?Z$/;
const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const REPO_SEG_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/, YAML_KEY_RE = /^([A-Za-z_][A-Za-z0-9_-]*):(?:\s(.*)|\s*)$/;
const SINGLE_Q_RE = /^'((?:[^']|'')*)'(?:\s*(?:#.*)?)?$/, DOUBLE_Q_RE = /^"((?:\\.|[^"\\])*)"(?:\s*(?:#.*)?)?$/;
const ENVELOPE_KEYS = new Set(['created_at_utc', 'key_id', 'public_key_ed25519', 'signature']);
const TOP_SCALARS = new Set(['version', 'path', 'sha512', 'releaseDate']), UNIFIED_SET = new Set(UNIFIED_MANIFEST_NAMES);
const SHA256SUM_LINE_RE = /^([0-9a-f]{64})\s+\*?([^\s/\\]+)$/i;
const HOST_CONTRACTS_FILE = 'host-contracts.json';
const REQUIRED_PLATFORMS = Object.freeze(['macos-x86_64', 'macos-aarch64', 'windows-x86_64', 'windows-aarch64', 'linux-x86_64', 'linux-aarch64']);

const isPlainObj = (v) => typeof v === 'object' && v !== null && !Array.isArray(v);
const stripQH = (url) => String(url).split(/[?#]/, 1)[0].toLowerCase();
const fail = (msg) => { throw new Error(msg); };
const toBuf = (v, label) => (Buffer.isBuffer(v) ? v : v instanceof Uint8Array ? Buffer.from(v.buffer, v.byteOffset, v.byteLength) : fail(`${label} must be binary`));

function decodeStrictB64(value, expectedBytes, label) {
  if (typeof value !== 'string' || !value || value.length % 4 !== 0 || !BASE64_RE.test(value)) fail(`Invalid base64 for ${label}`);
  const buf = Buffer.from(value, 'base64');
  if (buf.byteLength !== expectedBytes || buf.toString('base64') !== value) fail(`Invalid byte length or non-canonical base64 for ${label}`);
  return buf;
}
function isValidUtcRfc3339(value) {
  const m = typeof value === 'string' ? RFC3339_UTC_RE.exec(value) : null;
  if (!m) return false;
  const [y, mo, d, hh, mm, ss] = m.slice(1, 7).map(Number), dt = new Date(Date.UTC(y, mo - 1, d, hh, mm, ss));
  return dt.getUTCFullYear() === y && dt.getUTCMonth() === mo - 1 && dt.getUTCDate() === d && dt.getUTCHours() === hh && dt.getUTCMinutes() === mm && dt.getUTCSeconds() === ss;
}
function parseReleaseRepo(raw) {
  const [owner, repo, extra] = typeof raw === 'string' ? raw.trim().split('/') : [];
  return extra === undefined && owner && repo && REPO_SEG_RE.test(owner) && REPO_SEG_RE.test(repo) && !owner.includes('..') && !repo.includes('..') ? { owner, repo } : null;
}
export function computeEd25519KeyId(rawPublicKey32) {
  const buf = toBuf(rawPublicKey32, 'Ed25519 public key');
  if (buf.byteLength !== 32) fail('Ed25519 public key must be 32 bytes');
  return crypto.createHash('sha256').update(buf).digest('hex').slice(0, 32);
}
export function extractRawPublicKeyFromPkcs8(pkcs8Der) {
  const priv = crypto.createPrivateKey({ key: toBuf(pkcs8Der, 'PKCS#8 private key'), format: 'der', type: 'pkcs8' });
  if (priv.asymmetricKeyType !== 'ed25519') fail(`Expected Ed25519 key, got ${priv.asymmetricKeyType}`);
  const spki = crypto.createPublicKey(priv).export({ format: 'der', type: 'spki' });
  if (spki.byteLength !== 44 || !spki.subarray(0, 12).equals(ED25519_SPKI_PREFIX)) fail('Unexpected Ed25519 SPKI header');
  return Buffer.from(spki.subarray(12));
}
export function generateEd25519Keypair(outPath) {
  if (typeof outPath !== 'string' || !outPath.trim()) fail('Output key path is required');
  const resolved = path.resolve(outPath.trim());
  if (resolved.endsWith('.pub')) fail('Private key path must not end in .pub');
  fs.mkdirSync(path.dirname(resolved), { recursive: true });
  const pkcs8Der = crypto.generateKeyPairSync('ed25519').privateKey.export({ format: 'der', type: 'pkcs8' });
  try { fs.writeFileSync(resolved, pkcs8Der, { flag: 'wx', mode: 0o600 }); }
  catch (err) { if (err && err.code === 'EEXIST') fail(`Refusing to overwrite existing key file: ${resolved}`); throw err; }
  if (process.platform !== 'win32') fs.chmodSync(resolved, 0o600);
  const rawPub = extractRawPublicKeyFromPkcs8(pkcs8Der);
  return { keyId: computeEd25519KeyId(rawPub), publicKeyBase64: rawPub.toString('base64'), privateKeyPath: resolved };
}
function parseYamlKeyVal(kv, seen, lineNo) {
  const m = YAML_KEY_RE.exec(kv);
  if (!m) fail(`Malformed YAML mapping on line ${lineNo}`);
  const [, key, rawVal = ''] = m;
  if (seen.has(key)) fail(`Duplicate YAML key '${key}' on line ${lineNo}`);
  seen.add(key);
  const s = rawVal.trim();
  if (!s) return [key, ''];
  if (s[0] === "'") { const q = SINGLE_Q_RE.exec(s); return q ? [key, q[1].replace(/''/g, "'")] : fail(`Invalid single-quoted scalar on line ${lineNo}`); }
  if (s[0] === '"') { const q = DOUBLE_Q_RE.exec(s); return q ? [key, JSON.parse(`"${q[1]}"`)] : fail(`Invalid double-quoted scalar on line ${lineNo}`); }
  if (/^[!&*{[|>%@`]/.test(s)) fail(`Unsupported YAML syntax on line ${lineNo}`);
  return [key, s.replace(/\s+#.*$/, '').trim()];
}

export function parseManifestYaml(yamlText) {
  if (typeof yamlText !== 'string' || yamlText.includes('\0') || Buffer.byteLength(yamlText, 'utf8') > MAX_MANIFEST_BYTES) fail('Invalid or oversized manifest YAML');
  const top = {}, seenTop = new Set(), rawFiles = [];
  let inFiles = false, dashIndent = -1, sawContent = false;
  const setField = (entry, kv, lineNo) => {
    const [key, val] = parseYamlKeyVal(kv, entry.seen, lineNo);
    if (key === 'size' || key === 'blockMapSize') {
      const num = NON_NEG_INT_RE.test(val) ? Number(val) : NaN;
      if (!Number.isSafeInteger(num)) fail(`Invalid integer for ${key} on line ${lineNo}`);
      entry.fields[key] = num;
    } else if (key === 'url' || key === 'sha512') entry.fields[key] = val;
  };
  for (const [idx, rawLine] of yamlText.split(/\r?\n/).entries()) {
    const lineNo = idx + 1, trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#') || (!sawContent && trimmed === '---')) continue;
    if (trimmed === '...') break;
    const indent = rawLine.length - rawLine.trimStart().length;
    if (rawLine.slice(0, indent).includes('\t')) fail(`Tab indentation forbidden on line ${lineNo}`);
    sawContent = true;
    if (indent === 0 && !trimmed.startsWith('-')) {
      inFiles = false;
      const [key, val] = parseYamlKeyVal(trimmed, seenTop, lineNo);
      if (key === 'files') { if (val) fail(`Expected block list for 'files' on line ${lineNo}`); inFiles = true; }
      else if (TOP_SCALARS.has(key)) top[key] = val;
    } else if (!inFiles) fail(`Unexpected indentation on line ${lineNo}`);
    else if (trimmed === '-' || trimmed.startsWith('- ')) {
      if (dashIndent < 0) dashIndent = indent;
      else if (indent !== dashIndent) fail(`Inconsistent list indentation on line ${lineNo}`);
      const entry = { fields: {}, seen: new Set() }, rest = trimmed.slice(1).trim();
      rawFiles.push(entry);
      if (rest && !rest.startsWith('#')) setField(entry, rest, lineNo);
    } else {
      const cur = rawFiles[rawFiles.length - 1];
      if (!cur || indent <= dashIndent) fail(`Malformed list property indentation on line ${lineNo}`);
      setField(cur, trimmed, lineNo);
    }
  }
  if (!top.version || rawFiles.length === 0) fail('Update manifest YAML requires version and non-empty files');
  const seenUrls = new Set();
  const files = rawFiles.map((entry, idx) => {
    const { url, sha512, size, blockMapSize } = entry.fields;
    if (typeof url !== 'string' || !url || typeof sha512 !== 'string' || !sha512 || seenUrls.has(url)) fail(`Invalid or duplicate manifest files[${idx}]`);
    seenUrls.add(url);
    return { url, sha512, ...(typeof size === 'number' ? { size } : {}), ...(typeof blockMapSize === 'number' ? { blockMapSize } : {}) };
  });
  return { version: top.version, files, ...(top.path ? { path: top.path } : {}), ...(top.sha512 ? { sha512: top.sha512 } : {}), ...(top.releaseDate ? { releaseDate: top.releaseDate } : {}) };
}

function fmtYamlScalar(value, forceQuote = false) {
  if (typeof value !== 'string' || /[\r\n\0]/.test(value)) fail('Manifest scalar must be a single-line string');
  return forceQuote || value === '' || /^\s|\s$|[:#]|^[!&*{[|>%@`'"]/.test(value) ? `'${value.replace(/'/g, "''")}'` : value;
}

export function serializeManifestYaml(manifest) {
  if (!isPlainObj(manifest) || typeof manifest.version !== 'string' || !manifest.version.trim()) fail('Manifest requires non-empty version');
  if (!Array.isArray(manifest.files) || manifest.files.length === 0) fail('Manifest requires non-empty files');
  const lines = [`version: ${fmtYamlScalar(manifest.version)}`, 'files:'], seenUrls = new Set();
  for (const f of manifest.files) {
    if (!isPlainObj(f) || typeof f.url !== 'string' || !f.url || typeof f.sha512 !== 'string' || !f.sha512) fail('Manifest file entry requires url and sha512');
    if (seenUrls.has(f.url)) fail(`Duplicate manifest file url: ${f.url}`);
    seenUrls.add(f.url);
    lines.push(`  - url: ${fmtYamlScalar(f.url)}`, `    sha512: ${fmtYamlScalar(f.sha512)}`);
    for (const k of ['size', 'blockMapSize']) if (f[k] !== undefined) {
      if (!Number.isSafeInteger(f[k]) || f[k] < 0) fail(`Invalid ${k} for ${f.url}`);
      lines.push(`    ${k}: ${f[k]}`);
    }
  }
  if (manifest.path) lines.push(`path: ${fmtYamlScalar(manifest.path)}`);
  if (manifest.sha512) lines.push(`sha512: ${fmtYamlScalar(manifest.sha512)}`);
  if (manifest.releaseDate) lines.push(`releaseDate: ${fmtYamlScalar(manifest.releaseDate, true)}`);
  return `${lines.join('\n')}\n`;
}

export function mergeMacManifests({ arm64Yaml, x64Yaml } = {}) {
  if (typeof arm64Yaml !== 'string' || !arm64Yaml.trim()) fail('Missing macOS arm64 manifest YAML');
  if (typeof x64Yaml !== 'string' || !x64Yaml.trim()) fail('Missing macOS x64 manifest YAML');
  const arm64 = parseManifestYaml(arm64Yaml), x64 = parseManifestYaml(x64Yaml);
  if (arm64.version !== x64.version) fail(`macOS manifest version mismatch: arm64=${arm64.version} vs x64=${x64.version}`);
  for (const [m, arch] of [[arm64, 'arm64'], [x64, 'x64']]) {
    if (m.path && stripQH(m.path).endsWith('.dmg')) fail(`macOS ${arch} path must not reference .dmg: ${m.path}`);
    for (const f of m.files) {
      const clean = stripQH(f.url);
      if (clean.endsWith('.dmg')) fail(`macOS ${arch} manifest must not contain .dmg: ${f.url}`);
      if (!clean.endsWith('.zip')) fail(`macOS ${arch} manifest entry must be .zip: ${f.url}`);
      if (arch === 'arm64' && !clean.includes('arm64')) fail(`macOS arm64 manifest has non-arm64 entry: ${f.url}`);
      if (arch === 'x64' && clean.includes('arm64')) fail(`macOS x64 manifest has arm64 entry: ${f.url}`);
    }
  }
  const files = [...arm64.files, ...x64.files], urls = new Set();
  for (const f of files) { if (urls.has(f.url)) fail(`Duplicate URL across merged macOS manifests: ${f.url}`); urls.add(f.url); }
  const releaseDate = arm64.releaseDate && x64.releaseDate
    ? (arm64.releaseDate >= x64.releaseDate ? arm64.releaseDate : x64.releaseDate) : arm64.releaseDate || x64.releaseDate;
  return serializeManifestYaml({ version: arm64.version, files, path: arm64.files[0].url, sha512: arm64.files[0].sha512, ...(releaseDate ? { releaseDate } : {}) });
}

export function signPayloadEd25519(payloadBytes, pkcs8Der, createdAtUtc) {
  const payload = toBuf(payloadBytes, 'payloadBytes'), der = toBuf(pkcs8Der, 'pkcs8Der');
  const ts = createdAtUtc ?? new Date().toISOString().replace(/\.\d{3}Z$/, 'Z');
  if (!isValidUtcRfc3339(ts)) fail(`Invalid UTC RFC3339 timestamp: ${ts}`);
  const privKey = crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
  if (privKey.asymmetricKeyType !== 'ed25519') fail('Expected Ed25519 PKCS#8 private key');
  const rawPub = extractRawPublicKeyFromPkcs8(der);
  return JSON.stringify({ created_at_utc: ts, key_id: computeEd25519KeyId(rawPub), public_key_ed25519: rawPub.toString('base64'), signature: crypto.sign(null, payload, privKey).toString('base64') });
}
function validateTrustedKeyEntry(kId, entry) {
  if (!KEY_ID_RE.test(kId) || !isPlainObj(entry) || !Object.keys(entry).every((k) => k === 'public_key_ed25519' || k === 'label') || typeof entry.public_key_ed25519 !== 'string' || (entry.label !== undefined && typeof entry.label !== 'string')) {
    fail(`Malformed trustedKeys entry '${kId}': only string public_key_ed25519 and optional string label are allowed`);
  }
  const rawPub = decodeStrictB64(entry.public_key_ed25519, 32, `trustedKeys[${kId}]`);
  if (computeEd25519KeyId(rawPub) !== kId) fail(`trustedKeys key_id mismatch for ${kId}`);
  return rawPub;
}
export function verifyDetachedEd25519(payloadBytes, envelopeRaw, trustedKeys) {
  const payload = toBuf(payloadBytes, 'payloadBytes');
  if (typeof envelopeRaw !== 'string' || Buffer.byteLength(envelopeRaw, 'utf8') > MAX_SIGNATURE_BYTES) fail('Signature envelope missing or oversized');
  if (!isPlainObj(trustedKeys) || Object.keys(trustedKeys).length === 0) fail('No trusted signing keys configured');
  let env;
  try { env = JSON.parse(envelopeRaw); } catch { fail('Malformed JSON in signature envelope'); }
  const keys = isPlainObj(env) ? Object.keys(env) : [];
  if (keys.length !== ENVELOPE_KEYS.size || !keys.every((k) => ENVELOPE_KEYS.has(k) && typeof env[k] === 'string')) fail('Invalid signature envelope fields');
  if (!isValidUtcRfc3339(env.created_at_utc) || !KEY_ID_RE.test(env.key_id)) fail('Invalid signature metadata');
  const rawPub = decodeStrictB64(env.public_key_ed25519, 32, 'public_key_ed25519');
  if (computeEd25519KeyId(rawPub) !== env.key_id) fail('Envelope public_key_ed25519 does not match key_id');
  if (!Object.prototype.hasOwnProperty.call(trustedKeys, env.key_id)) fail(`Signing key ${env.key_id} is not trusted`);
  const trustedPub = validateTrustedKeyEntry(env.key_id, trustedKeys[env.key_id]);
  if (!crypto.timingSafeEqual(trustedPub, rawPub)) fail('Envelope public key mismatch with trust store');
  const keyObj = crypto.createPublicKey({ key: Buffer.concat([ED25519_SPKI_PREFIX, trustedPub]), format: 'der', type: 'spki' });
  if (!crypto.verify(null, payload, keyObj, decodeStrictB64(env.signature, 64, 'signature'))) fail('Ed25519 manifest signature verification failed');
  return { keyId: env.key_id, createdAtUtc: env.created_at_utc };
}
export function signManifestDirectory({ dir, privateKeyDer, requireHostContracts = false }) {
  if (!dir || !fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) fail(`Manifest directory not found: ${dir}`);
  const manifests = fs.readdirSync(dir).filter((f) => /^latest.*\.yml$/.test(f)).sort();
  if (manifests.length === 0) fail(`No latest*.yml manifests found in ${dir}`);
  const signed = [];
  for (const name of manifests) {
    const full = path.join(dir, name), bytes = fs.readFileSync(full);
    parseManifestYaml(bytes.toString('utf8'));
    fs.writeFileSync(`${full}.sig`, signPayloadEd25519(bytes, privateKeyDer), 'utf8');
    signed.push(name);
  }
  const contractsFull = path.join(dir, HOST_CONTRACTS_FILE);
  if (fs.existsSync(contractsFull)) {
    const st = fs.lstatSync(contractsFull);
    if (st.isSymbolicLink() || !st.isFile()) fail(`Release artifact must be a regular file: ${HOST_CONTRACTS_FILE}`);
    const bytes = fs.readFileSync(contractsFull);
    const parsed = JSON.parse(bytes.toString('utf8'));
    if (!isPlainObj(parsed)) fail(`${HOST_CONTRACTS_FILE} must be a JSON object`);
    fs.writeFileSync(`${contractsFull}.sig`, signPayloadEd25519(bytes, privateKeyDer), 'utf8');
    signed.push(HOST_CONTRACTS_FILE);
  } else if (requireHostContracts === true) {
    fail(`Missing required ${HOST_CONTRACTS_FILE} in ${dir}`);
  }
  return signed;
}
function assertRegularFile(dir, name) {
  if (!name || path.basename(name) !== name || /[/\\]/.test(name) || name === '.' || name === '..') fail(`Unsafe artifact filename: ${name}`);
  const full = path.join(dir, name);
  if (!fs.existsSync(full)) fail(`Missing required release file: ${name}`);
  const st = fs.lstatSync(full);
  if (st.isSymbolicLink() || !st.isFile()) fail(`Release artifact must be a regular file: ${name}`);
  return { full, size: st.size };
}
function verifySha256SumsInDir(dir) {
  const sumsFull = assertRegularFile(dir, 'SHA256SUMS.txt').full;
  const entries = new Map();
  for (const rawLine of fs.readFileSync(sumsFull, 'utf8').split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    const m = SHA256SUM_LINE_RE.exec(trimmed);
    if (!m) fail(`Malformed SHA256SUMS.txt line: '${trimmed}'`);
    if (m[2] === 'SHA256SUMS.txt' || entries.has(m[2])) fail(`Invalid or duplicate SHA256SUMS.txt entry: '${m[2]}'`);
    entries.set(m[2], m[1].toLowerCase());
  }
  if (entries.size === 0) fail('SHA256SUMS.txt contains no entries');
  const diskFiles = fs.readdirSync(dir).filter((f) => f !== 'SHA256SUMS.txt').sort();
  for (const f of diskFiles) {
    const { full } = assertRegularFile(dir, f);
    const expected = entries.get(f);
    if (!expected) fail(`SHA256SUMS.txt missing entry for staged file: ${f}`);
    const actual = crypto.createHash('sha256').update(fs.readFileSync(full)).digest('hex');
    if (actual !== expected) fail(`SHA-256 mismatch for ${f}: SHA256SUMS.txt=${expected}, disk=${actual}`);
  }
  for (const listed of entries.keys()) {
    if (!diskFiles.includes(listed)) fail(`SHA256SUMS.txt references missing file: ${listed}`);
  }
  return entries.size;
}
export function verifyReleaseDirectory({
  dir, trustedKeys, expectedVersion, requireAllArches = true,
  requireHostContracts = false, requireSha256Sums = false, expectedChannel = null,
}) {
  if (!dir || !fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) fail(`Release directory not found: ${dir}`);
  if (typeof expectedVersion !== 'string' || !SEMVER_RE.test(expectedVersion)) fail(`Invalid expectedVersion: ${expectedVersion}`);
  if (!isPlainObj(trustedKeys) || Object.keys(trustedKeys).length === 0) fail('No trusted signing keys configured');
  for (const [kId, entry] of Object.entries(trustedKeys)) validateTrustedKeyEntry(kId, entry);
  const ver = expectedVersion, expectedByManifest = {
    'latest-mac.yml': [`AGI-Stack-${ver}-mac-arm64.zip`, `AGI-Stack-${ver}-mac-x64.zip`],
    'latest.yml': [`AGI-Stack-Setup-${ver}-x64.exe`], 'latest-arm64.yml': [`AGI-Stack-Setup-${ver}-arm64.exe`],
    'latest-linux.yml': [`AGI-Stack-${ver}-linux-x64.AppImage`], 'latest-linux-arm64.yml': [`AGI-Stack-${ver}-linux-arm64.AppImage`],
  };
  const present = fs.readdirSync(dir).filter((f) => /\.ya?ml$/i.test(f)).sort();
  for (const m of present) if (!UNIFIED_SET.has(m)) fail(`Unexpected non-canonical manifest: ${m}`);
  const manifests = requireAllArches ? [...UNIFIED_MANIFEST_NAMES] : present;
  if (manifests.length === 0) fail(`No manifests found in release directory: ${dir}`);
  if (requireAllArches) for (const dmg of [`AGI-Stack-${ver}-mac-arm64.dmg`, `AGI-Stack-${ver}-mac-x64.dmg`]) {
    if (assertRegularFile(dir, dmg).size <= 0) fail(`macOS DMG file is empty: ${dmg}`);
  }
  const verifiedFiles = new Set();
  for (const name of manifests) {
    const manifestBytes = fs.readFileSync(assertRegularFile(dir, name).full);
    verifyDetachedEd25519(manifestBytes, fs.readFileSync(assertRegularFile(dir, `${name}.sig`).full, 'utf8'), trustedKeys);
    const parsed = parseManifestYaml(manifestBytes.toString('utf8'));
    if (parsed.version !== ver) fail(`${name} version mismatch: expected ${ver}, got ${parsed.version}`);
    if (name === 'latest-mac.yml' && ((parsed.path && stripQH(parsed.path).endsWith('.dmg')) || parsed.files.some((f) => stripQH(f.url).endsWith('.dmg')))) fail('latest-mac.yml must not reference .dmg');
    const urlMap = new Map(parsed.files.map((f) => [f.url, f]));
    if (parsed.path && !urlMap.has(parsed.path)) fail(`${name} path '${parsed.path}' missing from files[]`);
    if (parsed.path && parsed.sha512 && urlMap.get(parsed.path).sha512 !== parsed.sha512) fail(`${name} sha512 mismatch`);
    if (requireAllArches) for (const reqUrl of expectedByManifest[name]) if (!urlMap.has(reqUrl)) fail(`${name} missing expected installer: ${reqUrl}`);
    for (const f of parsed.files) {
      const { full, size } = assertRegularFile(dir, f.url);
      if (typeof f.size !== 'number' || size !== f.size) fail(`Size mismatch for ${f.url}: manifest=${f.size}, disk=${size}`);
      if (crypto.createHash('sha512').update(fs.readFileSync(full)).digest('base64') !== f.sha512) fail(`SHA-512 mismatch for ${f.url} referenced by ${name}`);
      if (/\.(exe|zip)$/i.test(f.url)) {
        const bm = assertRegularFile(dir, `${f.url}.blockmap`);
        if (bm.size <= 0) fail(`Empty blockmap file: ${f.url}.blockmap`);
        if (f.blockMapSize !== undefined && bm.size !== f.blockMapSize) fail(`blockMapSize mismatch for ${f.url}.blockmap`);
      }
      verifiedFiles.add(f.url);
    }
  }
  let hostContractsVerified = false;
  if (requireHostContracts === true) {
    const cBytes = fs.readFileSync(assertRegularFile(dir, HOST_CONTRACTS_FILE).full);
    verifyDetachedEd25519(cBytes, fs.readFileSync(assertRegularFile(dir, `${HOST_CONTRACTS_FILE}.sig`).full, 'utf8'), trustedKeys);
    const cDoc = JSON.parse(cBytes.toString('utf8'));
    if (!isPlainObj(cDoc) || cDoc.host_version !== ver || cDoc.client_version !== ver) {
      fail(`${HOST_CONTRACTS_FILE} version mismatch: expected '${ver}'`);
    }
    const isPre = Boolean(SEMVER_RE.exec(ver)?.[4]);
    const expCh = isPre ? 'beta' : 'stable';
    if (cDoc.channel !== expCh) fail(`${HOST_CONTRACTS_FILE} channel mismatch: expected '${expCh}', got '${String(cDoc.channel)}'`);
    if (expectedChannel && expectedChannel !== 'auto' && cDoc.channel !== expectedChannel) {
      fail(`${HOST_CONTRACTS_FILE} channel '${cDoc.channel}' mismatches requested '${expectedChannel}'`);
    }
    if (!isPlainObj(cDoc.platforms)) fail(`${HOST_CONTRACTS_FILE} missing platforms map`);
    const plats = Object.keys(cDoc.platforms);
    for (const p of plats) if (!REQUIRED_PLATFORMS.includes(p)) fail(`Unsupported platform '${p}' in ${HOST_CONTRACTS_FILE}`);
    if (requireAllArches && REQUIRED_PLATFORMS.some((p) => !plats.includes(p))) {
      fail(`${HOST_CONTRACTS_FILE} missing required platform(s)`);
    }
    hostContractsVerified = true;
  }
  const sha256VerifiedCount = requireSha256Sums === true ? verifySha256SumsInDir(dir) : 0;
  return {
    ok: true,
    trustDomain: 'ed25519-update-manifest',
    osSecurityPolicyChecked: false,
    version: ver,
    verifiedManifests: manifests,
    verifiedFiles: [...verifiedFiles].sort(),
    ...(hostContractsVerified ? { hostContractsVerified: true } : {}),
    ...(requireSha256Sums === true ? { sha256VerifiedCount } : {}),
  };
}
export function evaluateSigningCredentials({
  appleCertPresent = false,
  appleCertPasswordPresent = false,
  appleApiKeyB64Present = false,
  appleApiKeyRawPresent = false,
  appleApiKeyRawIsPem = false,
  appleApiKeyIdPresent = false,
  appleApiIssuerPresent = false,
} = {}) {
  const errors = [];
  const cert = appleCertPresent === true;
  const certPwd = appleCertPasswordPresent === true;
  const keyB64 = appleApiKeyB64Present === true;
  const keyRaw = appleApiKeyRawPresent === true;
  const keyRawPem = appleApiKeyRawIsPem === true;
  const keyId = appleApiKeyIdPresent === true;
  const issuer = appleApiIssuerPresent === true;
  const anyApple = cert || certPwd || keyB64 || keyRaw || keyId || issuer;
  let hasAppleSigning = false;
  if (anyApple) {
    const start = errors.length;
    if (!cert) errors.push('Missing APPLE_CERT_B64 (required when any Apple signing credential is configured)');
    if (!certPwd) errors.push('Missing APPLE_CERT_PASSWORD (required when any Apple signing credential is configured)');
    if (!keyB64 && !keyRaw) errors.push('Missing APPLE_API_KEY_B64 or APPLE_API_KEY (required when any Apple signing credential is configured)');
    else if (!keyB64 && keyRaw && !keyRawPem) {
      errors.push('APPLE_API_KEY is set without APPLE_API_KEY_B64 and does not contain a PEM header (-----BEGIN); provide base64 in APPLE_API_KEY_B64 or raw PEM in APPLE_API_KEY');
    }
    if (!keyId) errors.push('Missing APPLE_API_KEY_ID (required when any Apple signing credential is configured)');
    if (!issuer) errors.push('Missing APPLE_API_ISSUER (required when any Apple signing credential is configured)');
    hasAppleSigning = errors.length === start;
  }

  return { ok: errors.length === 0, hasAppleSigning, errors };
}

export function evaluateReleaseGates({
  tagOrVersion, packageVersion, cargoWorkspaceVersion = '', releaseRepo = DEFAULT_RELEASE_REPO, channel = '', dryRun = false,
  hasAppleSigning = false, hasWindowsSigning = false, requireOsSigning = false, trustedKeys = {}, signingKeyPkcs8B64 = '', hasReleaseToken = false,
} = {}) {
  const errors = [], isDryRun = dryRun === true, raw = tagOrVersion === undefined ? String(packageVersion ?? '') : String(tagOrVersion);
  const stripped = raw.startsWith('desktop-v') ? raw.slice(9) : raw.startsWith('v') ? raw.slice(1) : raw;
  const verMatch = SEMVER_RE.exec(stripped), hasPre = Boolean(verMatch && verMatch[4]);
  if (!verMatch) errors.push(`Invalid release tag or SemVer version: '${raw}'`);
  if (typeof packageVersion !== 'string' || !SEMVER_RE.test(packageVersion)) errors.push(`Invalid packageVersion: '${packageVersion}'`);
  else if (verMatch && stripped !== packageVersion) errors.push(`Version mismatch: tag '${stripped}' != packageVersion '${packageVersion}'`);
  const cargoVer = typeof cargoWorkspaceVersion === 'string' ? cargoWorkspaceVersion.trim() : '';
  if (cargoVer && !SEMVER_RE.test(cargoVer)) errors.push(`Invalid cargoWorkspaceVersion: '${cargoWorkspaceVersion}'`);
  const reqCh = typeof channel === 'string' ? channel.trim() : '';
  let resolvedChannel = hasPre ? 'beta' : 'stable';
  if (reqCh && reqCh !== 'auto') {
    if (reqCh !== 'stable' && reqCh !== 'beta') errors.push(`Unsupported release channel: '${reqCh}'`);
    else {
      resolvedChannel = reqCh;
      if (reqCh === 'stable' && hasPre) errors.push(`Prerelease '${stripped}' cannot publish on stable channel`);
      if (reqCh === 'beta' && !hasPre) errors.push(`Non-prerelease '${stripped}' cannot publish on beta channel`);
    }
  }
  const repoInfo = parseReleaseRepo(releaseRepo), apple = hasAppleSigning === true, win = hasWindowsSigning === true, osSigned = apple && win;
  if (!repoInfo) errors.push(`Invalid releaseRepo slug: '${releaseRepo}'`);
  if (!isDryRun && requireOsSigning === true && !apple) {
    errors.push('Apple OS signing is required (requireOsSigning=true) for non-dry-run release');
  }
  const validTrusted = new Map();
  if (!isPlainObj(trustedKeys)) errors.push('trustedKeys must be a JSON object');
  else for (const [kId, entry] of Object.entries(trustedKeys)) {
    try { validTrusted.set(kId, validateTrustedKeyEntry(kId, entry)); } catch (err) { errors.push(err.message); }
  }
  const keyB64 = typeof signingKeyPkcs8B64 === 'string' ? signingKeyPkcs8B64.replace(/\s+/g, '') : '';
  let derived = null;
  if (keyB64) {
    try {
      if (keyB64.length % 4 !== 0 || !BASE64_RE.test(keyB64)) fail('invalid base64 encoding');
      const rawPub = extractRawPublicKeyFromPkcs8(Buffer.from(keyB64, 'base64'));
      derived = { keyId: computeEd25519KeyId(rawPub), rawPub };
    } catch (err) { errors.push(`Invalid DESKTOP_UPDATE_SIGNING_KEY_B64: ${err.message}`); }
  }
  if (!isDryRun) {
    if (validTrusted.size === 0) errors.push('apps/desktop/update-trusted-keys.json is empty; bootstrap a trusted key first');
    if (!keyB64) errors.push('Missing DESKTOP_UPDATE_SIGNING_KEY_B64 for non-dry-run release');
    else if (derived && validTrusted.size > 0) {
      const trustedPub = validTrusted.get(derived.keyId);
      if (!trustedPub || !crypto.timingSafeEqual(trustedPub, derived.rawPub)) errors.push(`Signing key ${derived.keyId} is not registered in trustedKeys`);
    }
    if (hasReleaseToken !== true) errors.push('Missing DESKTOP_RELEASE_REPO_TOKEN for non-dry-run release');
  }
  const osTrustBlockers = [];
  if (!apple) {
    osTrustBlockers.push(
      'Missing Apple Developer ID Application certificate secrets (APPLE_CERT_B64, APPLE_CERT_PASSWORD) and App Store Connect API Key credentials (APPLE_API_KEY_B64 or PEM APPLE_API_KEY, plus APPLE_API_KEY_ID and APPLE_API_ISSUER)',
    );
  }
  if (!win) {
    osTrustBlockers.push(
      'Windows Authenticode signing is not configured (Windows installers ship unsigned with Ed25519 manifest and SHA-512 verification)',
    );
  }
  return {
    ok: errors.length === 0, version: verMatch ? stripped : '', channel: resolvedChannel,
    appleSigned: apple, windowsSigned: win, osSigned,
    releaseOwner: repoInfo ? repoInfo.owner : '', releaseRepoName: repoInfo ? repoInfo.repo : '',
    ...(cargoVer ? {
      versionSync: {
        packageVersion,
        cargoWorkspaceVersion: cargoVer,
        hostReleaseVersion: verMatch ? stripped : '',
        hostApiVersion: cargoVer,
        usesReleaseVersionOverride: Boolean(verMatch && stripped !== cargoVer),
        workspaceBumpRequired: false,
      },
    } : {}),
    manifestTrust: {
      trustDomain: 'ed25519-update-manifest',
      ed25519Required: !isDryRun,
      trustedKeyCount: validTrusted.size,
      signingKeyId: derived ? derived.keyId : null,
    },
    osTrust: {
      trustDomain: 'os-artifact-code-signing',
      appleSigned: apple,
      windowsSigned: win,
      osSigned,
      requireOsSigning: requireOsSigning === true,
      macosOsSecurityReady: apple,
      windowsOsSecurityReady: win,
      normalOsSecurityReady: osSigned,
      macosSigningMode: apple ? 'developer-id-notarized' : 'ad-hoc',
      windowsSigningMode: win ? 'authenticode' : 'unsigned',
      blockers: osTrustBlockers,
    },
    errors,
  };
}

function parseCliFlags(args) {
  const flags = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) fail(`Unexpected positional argument: ${tok}`);
    if (tok.startsWith('--no-')) { flags[tok.slice(5)] = 'false'; continue; }
    const eq = tok.indexOf('='), next = args[i + 1];
    if (eq > 0) flags[tok.slice(2, eq)] = tok.slice(eq + 1);
    else if (next !== undefined && !next.startsWith('--')) { flags[tok.slice(2)] = next; i += 1; } else flags[tok.slice(2)] = 'true';
  }
  return flags;
}
const parseBool = (v, fb = false) => (v === undefined ? fb : v === 'true' || v === '1' ? true : v === 'false' || v === '0' ? false : fail(`Invalid boolean flag: ${v}`));
const writeJson = (obj, pretty = true) => process.stdout.write(`${JSON.stringify(obj, null, pretty ? 2 : 0)}\n`);

function runCli(argv) {
  const [cmd, ...rest] = argv, f = parseCliFlags(rest);
  if (cmd === 'keygen') {
    const res = generateEd25519Keypair(f.out);
    writeJson({ [res.keyId]: { public_key_ed25519: res.publicKeyBase64, label: f.label || 'AGI Stack Desktop Release Key' } });
    process.stderr.write(`Wrote 0o600 Ed25519 PKCS#8 private key to ${res.privateKeyPath} (key_id=${res.keyId})\n`);
  } else if (cmd === 'merge-mac') {
    const arm64File = f.inputs ? path.join(f.inputs, 'latest-mac-arm64.yml') : f.arm64;
    const x64File = f.inputs ? path.join(f.inputs, 'latest-mac-x64.yml') : f.x64;
    if (!arm64File || !x64File || !f.out) fail('merge-mac requires (--arm64 & --x64) or --inputs, plus --out');
    const merged = mergeMacManifests({ arm64Yaml: fs.readFileSync(arm64File, 'utf8'), x64Yaml: fs.readFileSync(x64File, 'utf8') });
    fs.mkdirSync(path.dirname(path.resolve(f.out)), { recursive: true });
    fs.writeFileSync(f.out, merged, 'utf8');
    writeJson({ ok: true, out: path.resolve(f.out) }, false);
  } else if (cmd === 'sign') {
    if (!f.dir || !f.key) fail('sign requires --dir and --key');
    writeJson({ ok: true, dir: path.resolve(f.dir), signed: signManifestDirectory({ dir: f.dir, privateKeyDer: fs.readFileSync(f.key), requireHostContracts: parseBool(f['require-host-contracts'], false) }) }, false);
  } else if (cmd === 'verify') {
    if (!f.dir || !f['trusted-keys'] || !f.version) fail('verify requires --dir, --trusted-keys, and --version');
    writeJson(verifyReleaseDirectory({
      dir: f.dir,
      trustedKeys: JSON.parse(fs.readFileSync(f['trusted-keys'], 'utf8')),
      expectedVersion: f.version,
      requireAllArches: parseBool(f['require-all-arches'], true),
      requireHostContracts: parseBool(f['require-host-contracts'], false),
      requireSha256Sums: parseBool(f['require-sha256sums'], false),
      expectedChannel: f.channel ?? null,
    }));
  } else if (cmd === 'check-signing-creds') {
    const res = evaluateSigningCredentials({
      appleCertPresent: parseBool(f['apple-cert-present'], false),
      appleCertPasswordPresent: parseBool(f['apple-cert-password-present'], false),
      appleApiKeyB64Present: parseBool(f['apple-api-key-b64-present'], false),
      appleApiKeyRawPresent: parseBool(f['apple-api-key-raw-present'], false),
      appleApiKeyRawIsPem: parseBool(f['apple-api-key-raw-is-pem'], false),
      appleApiKeyIdPresent: parseBool(f['apple-api-key-id-present'], false),
      appleApiIssuerPresent: parseBool(f['apple-api-issuer-present'], false),
    });
    writeJson(res);
    if (!res.ok) { for (const err of res.errors) process.stderr.write(`ERROR: ${err}\n`); process.exitCode = 1; }
  } else if (cmd === 'check-release-gates') {
    const packageVersion = f['package-version'] ?? JSON.parse(fs.readFileSync(f['package-json'] || 'apps/desktop/package.json', 'utf8')).version;
    const trustedKeys = JSON.parse(fs.readFileSync(f['trusted-keys'] || 'apps/desktop/update-trusted-keys.json', 'utf8'));
    const signingKeyPkcs8B64 = f['signing-key-file'] ? fs.readFileSync(f['signing-key-file']).toString('base64') : process.env[f['signing-key-env'] || 'DESKTOP_UPDATE_SIGNING_KEY_B64'] || '';
    const needAppleEnv = f['has-apple-signing'] === undefined;
    const envCreds = needAppleEnv
      ? evaluateSigningCredentials({
        appleCertPresent: Boolean(process.env.APPLE_CERT_B64?.trim()),
        appleCertPasswordPresent: Boolean(process.env.APPLE_CERT_PASSWORD?.trim()),
        appleApiKeyB64Present: Boolean(process.env.APPLE_API_KEY_B64?.trim()),
        appleApiKeyRawPresent: Boolean(process.env.APPLE_API_KEY?.trim()),
        appleApiKeyRawIsPem: Boolean(process.env.APPLE_API_KEY?.includes('-----BEGIN')),
        appleApiKeyIdPresent: Boolean(process.env.APPLE_API_KEY_ID?.trim()),
        appleApiIssuerPresent: Boolean(process.env.APPLE_API_ISSUER?.trim()),
      })
      : null;
    const res = evaluateReleaseGates({
      tagOrVersion: f.tag ?? f['tag-or-version'] ?? f.version, packageVersion,
      cargoWorkspaceVersion: f['cargo-workspace-version'] ?? '',
      releaseRepo: f['release-repo'] || process.env.DESKTOP_RELEASE_REPO || DEFAULT_RELEASE_REPO, channel: f.channel || '',
      dryRun: parseBool(f['dry-run'], false), hasAppleSigning: parseBool(f['has-apple-signing'], envCreds?.hasAppleSigning ?? false),
      hasWindowsSigning: parseBool(f['has-windows-signing'], false),
      requireOsSigning: parseBool(f['require-os-signing'], false), trustedKeys, signingKeyPkcs8B64,
      hasReleaseToken: parseBool(f['has-release-token'], Boolean(process.env.DESKTOP_RELEASE_REPO_TOKEN?.trim())),
    });
    if (envCreds && envCreds.errors.length > 0) {
      res.errors.unshift(...envCreds.errors);
      res.ok = res.errors.length === 0;
    }
    writeJson(res);
    if (!res.ok) { for (const err of res.errors) process.stderr.write(`ERROR: ${err}\n`); process.exitCode = 1; }
  } else fail(`Unknown subcommand '${cmd ?? ''}'. Expected: keygen | merge-mac | sign | verify | check-signing-creds | check-release-gates`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { runCli(process.argv.slice(2)); }
  catch (err) { process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`); process.exitCode = 1; }
}
