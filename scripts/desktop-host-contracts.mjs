#!/usr/bin/env node
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  DEFAULT_RELEASE_REPO,
  UNIFIED_MANIFEST_NAMES,
  parseManifestYaml,
  verifyDetachedEd25519,
} from './desktop-update-manifest.mjs';

export const HOST_CONTRACTS_SCHEMA_VERSION = '1.0';
export const HOST_CONTRACTS_FILENAME = 'host-contracts.json';
export const HOST_CONTRACTS_SIG_FILENAME = 'host-contracts.json.sig';
export const SHA256SUMS_FILENAME = 'SHA256SUMS.txt';
export const EXPECTED_STAGED_RELEASE_FILES = 25;

export const DESKTOP_REQUIRED_PLATFORMS = Object.freeze([
  'macos-x86_64',
  'macos-aarch64',
  'windows-x86_64',
  'windows-aarch64',
  'linux-x86_64',
  'linux-aarch64',
]);

const REQUIRED_PLATFORM_SET = new Set(DESKTOP_REQUIRED_PLATFORMS);
const PLATFORM_ARCH_TO_OS_ARCH = Object.freeze({
  'darwin:x64': 'macos-x86_64',
  'darwin:arm64': 'macos-aarch64',
  'win32:x64': 'windows-x86_64',
  'win32:arm64': 'windows-aarch64',
  'linux:x64': 'linux-x86_64',
  'linux:arm64': 'linux-aarch64',
});

const STRICT_SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const SCHEMA_VERSION_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
const FINGERPRINT_RE = /^sha256:[0-9a-f]{64}$/;
const SERVICE_NAME_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const CAPABILITY_RE = /^[a-z0-9][a-z0-9._:-]{0,127}$/;
const SHA256SUM_LINE_RE = /^([0-9a-f]{64})\s+\*?([^\s/\\]+)$/i;
const REPO_SEG_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const ALLOWED_CONTRACT_SUMMARY_KEYS = new Set(['service', 'contract_version', 'fingerprint', 'parallel', 'legacy_versions']);
const ALLOWED_PROFILES = new Set(['desktop', 'cloud', 'headless', 'acp']);
const MAX_CONTRACTS_BYTES = 1_048_576;

const isPlainObj = (v) => typeof v === 'object' && v !== null && !Array.isArray(v);
const fail = (msg) => { throw new Error(msg); };

export function isStrictSemver(value) {
  return typeof value === 'string' && STRICT_SEMVER_RE.test(value);
}

export function isPrereleaseSemver(version) {
  const m = typeof version === 'string' ? STRICT_SEMVER_RE.exec(version) : null;
  if (!m) fail(`Invalid strict SemVer version: '${version}'`);
  return Boolean(m[4]);
}

export function resolveCanonicalOsArch(platform, arch) {
  const key = `${platform}:${arch}`;
  const mapped = PLATFORM_ARCH_TO_OS_ARCH[key];
  if (!mapped) fail(`Unsupported desktop platform/arch: '${platform}/${arch}'`);
  return mapped;
}

export function resolveReleaseChannel(version, requestedChannel = 'auto') {
  if (!isStrictSemver(version)) fail(`Invalid strict SemVer version: '${version}'`);
  const pre = isPrereleaseSemver(version);
  const req = typeof requestedChannel === 'string' ? requestedChannel.trim() : '';
  if (!req || req === 'auto') return pre ? 'beta' : 'stable';
  if (req !== 'beta' && req !== 'stable') fail(`Unsupported release channel: '${req}'`);
  if (req === 'stable' && pre) fail(`Prerelease version '${version}' cannot be published on stable channel`);
  if (req === 'beta' && !pre) fail(`Non-prerelease version '${version}' cannot be published on beta channel`);
  return req;
}

export function expectedArtifactsForPlatform(osArch, version) {
  if (!REQUIRED_PLATFORM_SET.has(osArch)) fail(`Unsupported platform '${osArch}'`);
  if (!isStrictSemver(version)) fail(`Invalid strict SemVer version: '${version}'`);
  const specs = {
    'macos-aarch64': ['latest-mac.yml', `AGI-Stack-${version}-mac-arm64.zip`, `AGI-Stack-${version}-mac-arm64.zip.blockmap`, `AGI-Stack-${version}-mac-arm64.dmg`],
    'macos-x86_64': ['latest-mac.yml', `AGI-Stack-${version}-mac-x64.zip`, `AGI-Stack-${version}-mac-x64.zip.blockmap`, `AGI-Stack-${version}-mac-x64.dmg`],
    'windows-x86_64': ['latest.yml', `AGI-Stack-Setup-${version}-x64.exe`, `AGI-Stack-Setup-${version}-x64.exe.blockmap`, null],
    'windows-aarch64': ['latest-arm64.yml', `AGI-Stack-Setup-${version}-arm64.exe`, `AGI-Stack-Setup-${version}-arm64.exe.blockmap`, null],
    'linux-x86_64': ['latest-linux.yml', `AGI-Stack-${version}-linux-x64.AppImage`, null, null],
    'linux-aarch64': ['latest-linux-arm64.yml', `AGI-Stack-${version}-linux-arm64.AppImage`, null, null],
  };
  const [manifestFile, installerFile, blockmapFile, dmgFile] = specs[osArch];
  return { manifestFile, installerFile, blockmapFile, dmgFile };
}

export function expectedReleaseAssetNames(version) {
  if (!isStrictSemver(version)) fail(`Invalid strict SemVer version: '${version}'`);
  const names = new Set([
    ...UNIFIED_MANIFEST_NAMES,
    ...UNIFIED_MANIFEST_NAMES.map((m) => `${m}.sig`),
    HOST_CONTRACTS_FILENAME,
    HOST_CONTRACTS_SIG_FILENAME,
    SHA256SUMS_FILENAME,
  ]);
  for (const osArch of DESKTOP_REQUIRED_PLATFORMS) {
    const spec = expectedArtifactsForPlatform(osArch, version);
    names.add(spec.installerFile);
    if (spec.blockmapFile) names.add(spec.blockmapFile);
    if (spec.dmgFile) names.add(spec.dmgFile);
  }
  return [...names].sort();
}

function assertValidReleaseRepo(raw) {
  const [owner, repo, extra] = typeof raw === 'string' ? raw.trim().split('/') : [];
  if (extra !== undefined || !owner || !repo || !REPO_SEG_RE.test(owner) || !REPO_SEG_RE.test(repo) || owner.includes('..') || repo.includes('..')) {
    fail(`Invalid release_repo slug: '${raw}'`);
  }
  return `${owner}/${repo}`;
}

function assertSafeRegularFile(dir, name) {
  if (typeof name !== 'string' || !name || path.basename(name) !== name || /[/\\]/.test(name) || name === '.' || name === '..') {
    fail(`Unsafe release filename: '${name}'`);
  }
  const full = path.join(dir, name);
  if (!fs.existsSync(full)) fail(`Missing required release file: ${name}`);
  const st = fs.lstatSync(full);
  if (st.isSymbolicLink() || !st.isFile()) fail(`Release artifact must be a regular file: ${name}`);
  return { full, size: st.size };
}

function hashFileDigests(fullPath) {
  const bytes = fs.readFileSync(fullPath);
  return {
    size: bytes.byteLength,
    sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
    sha512: crypto.createHash('sha512').update(bytes).digest('base64'),
  };
}

function normalizeCapabilities(raw, { requireExecutionProcess = true } = {}) {
  if (!Array.isArray(raw)) fail('Host contracts capabilities must be an array');
  const seen = new Set();
  for (const item of raw) {
    if (typeof item !== 'string' || !CAPABILITY_RE.test(item)) fail(`Invalid host capability: '${String(item)}'`);
    if (seen.has(item)) fail(`Duplicate host capability: '${item}'`);
    seen.add(item);
  }
  if (requireExecutionProcess && !seen.has('execution:process')) {
    fail("Host contracts missing required capability 'execution:process'");
  }
  return [...seen].sort();
}

function normalizeServiceContracts(raw) {
  if (!isPlainObj(raw)) fail('Host contracts service_contracts must be an object');
  const serviceNames = Object.keys(raw).sort();
  if (serviceNames.length === 0) fail('Unknown or empty host service_contracts: at least one service contract is required');
  const normalized = {};
  for (const service of serviceNames) {
    if (!SERVICE_NAME_RE.test(service)) fail(`Invalid service_contracts key '${service}'`);
    const list = raw[service];
    if (!Array.isArray(list) || list.length === 0) {
      fail(`service_contracts['${service}'] must be a non-empty array`);
    }
    const seenVersions = new Set();
    normalized[service] = list.map((entry, idx) => {
      if (!isPlainObj(entry)) fail(`service_contracts['${service}'][${idx}] must be an object`);
      for (const k of Object.keys(entry)) if (!ALLOWED_CONTRACT_SUMMARY_KEYS.has(k)) fail(`Unknown field '${k}' in service_contracts['${service}'][${idx}]`);
      if (entry.service !== service) fail(`service_contracts['${service}'][${idx}].service expected '${service}', got '${String(entry.service)}'`);
      if (!isStrictSemver(entry.contract_version)) fail(`Invalid contract_version '${String(entry.contract_version)}' for service '${service}'`);
      if (seenVersions.has(entry.contract_version)) fail(`Duplicate contract_version '${entry.contract_version}' for service '${service}'`);
      seenVersions.add(entry.contract_version);
      if (typeof entry.fingerprint !== 'string' || !FINGERPRINT_RE.test(entry.fingerprint)) fail(`Invalid contract fingerprint for ${service}@${entry.contract_version}`);
      if (typeof entry.parallel !== 'boolean') fail(`Invalid parallel flag for ${service}@${entry.contract_version}`);
      const clean = { service, contract_version: entry.contract_version, fingerprint: entry.fingerprint, parallel: entry.parallel };
      if (entry.legacy_versions !== undefined) {
        if (!Array.isArray(entry.legacy_versions) || !entry.legacy_versions.every((v) => isStrictSemver(v))) fail(`Invalid legacy_versions for ${service}@${entry.contract_version}`);
        if (entry.legacy_versions.length > 0) clean.legacy_versions = [...entry.legacy_versions];
      }
      return clean;
    });
  }
  return normalized;
}

export function validatePlatformHostExport(raw, {
  expectedVersion = null,
  expectedOsArch = null,
  expectedProfile = 'desktop',
  requirePluginHost = true,
} = {}) {
  if (!isPlainObj(raw)) fail('Platform host-contracts export must be a JSON object');
  if (raw.schema_version !== HOST_CONTRACTS_SCHEMA_VERSION) {
    fail(`Unsupported host-contracts schema_version '${String(raw.schema_version)}'`);
  }
  if (!isStrictSemver(raw.host_version)) fail(`Invalid host_version '${String(raw.host_version)}'`);
  if (expectedVersion !== null && raw.host_version !== expectedVersion) {
    fail(`Candidate Host self-reported version '${raw.host_version}' mismatches expected '${expectedVersion}'`);
  }
  if (!isStrictSemver(raw.cargo_pkg_version)) fail(`Invalid cargo_pkg_version '${String(raw.cargo_pkg_version)}'`);
  if (!isStrictSemver(raw.host_api)) fail(`Invalid host_api '${String(raw.host_api)}'`);
  if (typeof raw.max_schema_version !== 'string' || !SCHEMA_VERSION_RE.test(raw.max_schema_version)) {
    fail(`Invalid max_schema_version '${String(raw.max_schema_version)}'`);
  }
  if (typeof raw.profile !== 'string' || !ALLOWED_PROFILES.has(raw.profile)) {
    fail(`Invalid host profile '${String(raw.profile)}'`);
  }
  if (expectedProfile !== null && raw.profile !== expectedProfile) {
    fail(`Host profile mismatch: expected '${expectedProfile}', got '${raw.profile}'`);
  }
  if (typeof raw.os_arch !== 'string' || !REQUIRED_PLATFORM_SET.has(raw.os_arch)) {
    fail(`Unsupported platform os_arch '${String(raw.os_arch)}'`);
  }
  if (expectedOsArch !== null && raw.os_arch !== expectedOsArch) {
    fail(`Platform os_arch mismatch: expected '${expectedOsArch}', got '${raw.os_arch}'`);
  }
  const capabilities = normalizeCapabilities(raw.capabilities, { requireExecutionProcess: requirePluginHost });
  const service_contracts = normalizeServiceContracts(raw.service_contracts);
  if (typeof raw.host_binary_sha256 !== 'string' || !SHA256_HEX_RE.test(raw.host_binary_sha256)) {
    fail(`Invalid host_binary_sha256 for ${raw.os_arch}`);
  }
  if (!Number.isSafeInteger(raw.host_binary_size) || raw.host_binary_size <= 0) {
    fail(`Invalid host_binary_size for ${raw.os_arch}`);
  }
  if (requirePluginHost) {
    if (typeof raw.plugin_host_binary_sha256 !== 'string' || !SHA256_HEX_RE.test(raw.plugin_host_binary_sha256)) {
      fail(`Missing or invalid plugin_host_binary_sha256 for ${raw.os_arch}`);
    }
    if (!Number.isSafeInteger(raw.plugin_host_binary_size) || raw.plugin_host_binary_size <= 0) {
      fail(`Missing or invalid plugin_host_binary_size for ${raw.os_arch}`);
    }
  } else {
    const hasSha = raw.plugin_host_binary_sha256 !== null && raw.plugin_host_binary_sha256 !== undefined;
    const hasSize = raw.plugin_host_binary_size !== null && raw.plugin_host_binary_size !== undefined;
    if (hasSha !== hasSize) fail(`Mismatched optional plugin_host_binary_sha256/size presence for ${raw.os_arch}`);
    if (hasSha && (typeof raw.plugin_host_binary_sha256 !== 'string' || !SHA256_HEX_RE.test(raw.plugin_host_binary_sha256))) {
      fail(`Invalid plugin_host_binary_sha256 for ${raw.os_arch}`);
    }
    if (hasSize && (!Number.isSafeInteger(raw.plugin_host_binary_size) || raw.plugin_host_binary_size <= 0)) {
      fail(`Invalid plugin_host_binary_size for ${raw.os_arch}`);
    }
  }

  return {
    schema_version: HOST_CONTRACTS_SCHEMA_VERSION,
    host_version: raw.host_version,
    cargo_pkg_version: raw.cargo_pkg_version,
    host_api: raw.host_api,
    max_schema_version: raw.max_schema_version,
    profile: raw.profile,
    os_arch: raw.os_arch,
    capabilities,
    service_contracts,
    host_binary_sha256: raw.host_binary_sha256,
    host_binary_size: raw.host_binary_size,
    plugin_host_binary_sha256: raw.plugin_host_binary_sha256 ?? null,
    plugin_host_binary_size: raw.plugin_host_binary_size ?? null,
  };
}

export function parseSha256Sums(rawText) {
  if (typeof rawText !== 'string' || rawText.includes('\0') || Buffer.byteLength(rawText, 'utf8') > MAX_CONTRACTS_BYTES) {
    fail('Invalid or oversized SHA256SUMS.txt');
  }
  const entries = new Map();
  for (const rawLine of rawText.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    const m = SHA256SUM_LINE_RE.exec(trimmed);
    if (!m) fail(`Malformed SHA256SUMS.txt line: '${trimmed}'`);
    const [, hash, filename] = m;
    if (filename === '.' || filename === '..' || filename === SHA256SUMS_FILENAME) {
      fail(`Forbidden filename in SHA256SUMS.txt: '${filename}'`);
    }
    if (entries.has(filename)) fail(`Duplicate entry in SHA256SUMS.txt: '${filename}'`);
    entries.set(filename, hash.toLowerCase());
  }
  if (entries.size === 0) fail('SHA256SUMS.txt contains no checksum entries');
  return entries;
}

export function verifyDirectorySha256Sums({ dir, expectedFiles = null } = {}) {
  if (!dir || !fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) fail(`Release directory not found: ${dir}`);
  const sumsFile = assertSafeRegularFile(dir, SHA256SUMS_FILENAME);
  const entries = parseSha256Sums(fs.readFileSync(sumsFile.full, 'utf8'));

  const diskNames = [];
  for (const dirent of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, dirent.name);
    const st = fs.lstatSync(full);
    if (st.isSymbolicLink() || !st.isFile()) fail(`Release directory contains non-regular entry: ${dirent.name}`);
    diskNames.push(dirent.name);
  }
  diskNames.sort();

  const nonSumsDisk = diskNames.filter((n) => n !== SHA256SUMS_FILENAME);
  const missingFromSums = nonSumsDisk.filter((n) => !entries.has(n));
  if (missingFromSums.length > 0) fail(`SHA256SUMS.txt missing staged file(s): ${missingFromSums.join(', ')}`);
  const extraInSums = [...entries.keys()].filter((n) => !nonSumsDisk.includes(n));
  if (extraInSums.length > 0) fail(`SHA256SUMS.txt references missing file(s): ${extraInSums.join(', ')}`);

  if (Array.isArray(expectedFiles)) {
    const expectedSorted = [...expectedFiles].sort();
    const missingExpected = expectedSorted.filter((n) => !diskNames.includes(n));
    const unexpectedDisk = diskNames.filter((n) => !expectedSorted.includes(n));
    if (missingExpected.length > 0) fail(`Release directory missing required file(s): ${missingExpected.join(', ')}`);
    if (unexpectedDisk.length > 0) fail(`Release directory contains unexpected file(s): ${unexpectedDisk.join(', ')}`);
  }

  for (const name of nonSumsDisk) {
    const { full } = assertSafeRegularFile(dir, name);
    const actual = hashFileDigests(full).sha256;
    const expected = entries.get(name);
    if (actual !== expected) {
      fail(`SHA-256 mismatch for ${name}: SHA256SUMS.txt=${expected}, disk=${actual}`);
    }
  }
  return { ok: true, entries, verifiedCount: nonSumsDisk.length };
}

function loadManifestMap(dir, expectedVersion, trustedKeys = null) {
  const map = new Map();
  for (const name of UNIFIED_MANIFEST_NAMES) {
    const { full } = assertSafeRegularFile(dir, name);
    const bytes = fs.readFileSync(full);
    if (trustedKeys) {
      verifyDetachedEd25519(bytes, fs.readFileSync(assertSafeRegularFile(dir, `${name}.sig`).full, 'utf8'), trustedKeys);
    }
    const parsed = parseManifestYaml(bytes.toString('utf8'));
    if (parsed.version !== expectedVersion) {
      fail(`${name} version mismatch: expected '${expectedVersion}', got '${parsed.version}'`);
    }
    map.set(name, parsed);
  }
  return map;
}

export function mergePlatformHostContracts({
  inputsDir,
  version,
  channel = 'auto',
  releaseRepo = DEFAULT_RELEASE_REPO,
  appleSigned = false,
  windowsSigned = false,
  outPath = null,
} = {}) {
  if (!inputsDir || !fs.existsSync(inputsDir) || !fs.statSync(inputsDir).isDirectory()) {
    fail(`Inputs directory not found: ${inputsDir}`);
  }
  if (!isStrictSemver(version)) fail(`Invalid strict SemVer version: '${version}'`);
  const resolvedChannel = resolveReleaseChannel(version, channel);
  const cleanRepo = assertValidReleaseRepo(releaseRepo);

  const exportFiles = fs.readdirSync(inputsDir).filter((f) => /^host-contracts-.+\.json$/.test(f)).sort();
  for (const file of exportFiles) {
    const plat = file.slice('host-contracts-'.length, -'.json'.length);
    if (!REQUIRED_PLATFORM_SET.has(plat)) fail(`Unsupported platform host-contracts export: ${file}`);
  }
  const missingExports = DESKTOP_REQUIRED_PLATFORMS.filter(
    (plat) => !exportFiles.includes(`host-contracts-${plat}.json`),
  );
  if (missingExports.length > 0) {
    fail(`Missing per-platform host-contracts export(s): ${missingExports.join(', ')}`);
  }

  const manifests = loadManifestMap(inputsDir, version);
  const exportsByPlatform = new Map();
  for (const plat of DESKTOP_REQUIRED_PLATFORMS) {
    const { full } = assertSafeRegularFile(inputsDir, `host-contracts-${plat}.json`);
    let raw;
    try { raw = JSON.parse(fs.readFileSync(full, 'utf8')); }
    catch (err) { fail(`Malformed JSON in host-contracts-${plat}.json: ${err.message}`); }
    exportsByPlatform.set(plat, validatePlatformHostExport(raw, {
      expectedVersion: version,
      expectedOsArch: plat,
      expectedProfile: 'desktop',
      requirePluginHost: true,
    }));
  }

  const baseline = exportsByPlatform.get(DESKTOP_REQUIRED_PLATFORMS[0]);
  const baselineCapsJson = JSON.stringify(baseline.capabilities);
  const baselineContractsJson = JSON.stringify(baseline.service_contracts);
  for (const plat of DESKTOP_REQUIRED_PLATFORMS.slice(1)) {
    const cur = exportsByPlatform.get(plat);
    if (cur.cargo_pkg_version !== baseline.cargo_pkg_version) {
      fail(`Cross-platform cargo_pkg_version drift: ${plat}=${cur.cargo_pkg_version} vs ${baseline.os_arch}=${baseline.cargo_pkg_version}`);
    }
    if (cur.host_api !== baseline.host_api) {
      fail(`Cross-platform host_api drift: ${plat}=${cur.host_api} vs ${baseline.os_arch}=${baseline.host_api}`);
    }
    if (cur.max_schema_version !== baseline.max_schema_version) {
      fail(`Cross-platform max_schema_version drift: ${plat}=${cur.max_schema_version} vs ${baseline.os_arch}=${baseline.max_schema_version}`);
    }
    if (JSON.stringify(cur.capabilities) !== baselineCapsJson) {
      fail(`Cross-platform capabilities drift on ${plat}`);
    }
    if (JSON.stringify(cur.service_contracts) !== baselineContractsJson) {
      fail(`Cross-platform service_contracts drift on ${plat}`);
    }
  }

  const platforms = {};
  for (const plat of [...DESKTOP_REQUIRED_PLATFORMS].sort()) {
    const exp = exportsByPlatform.get(plat);
    const spec = expectedArtifactsForPlatform(plat, version);
    const manifest = manifests.get(spec.manifestFile);
    const mfEntry = manifest.files.find((f) => f.url === spec.installerFile);
    if (!mfEntry) fail(`${spec.manifestFile} missing installer entry '${spec.installerFile}' for ${plat}`);

    const installer = hashFileDigests(assertSafeRegularFile(inputsDir, spec.installerFile).full);
    if (typeof mfEntry.size !== 'number' || mfEntry.size !== installer.size) {
      fail(`Installer size mismatch for ${spec.installerFile}: manifest=${mfEntry.size}, disk=${installer.size}`);
    }
    if (mfEntry.sha512 !== installer.sha512) {
      fail(`Installer SHA-512 mismatch for ${spec.installerFile}: manifest=${mfEntry.sha512}, disk=${installer.sha512}`);
    }

    const platformRecord = {
      os_arch: plat,
      host_version: exp.host_version,
      cargo_pkg_version: exp.cargo_pkg_version,
      host_api: exp.host_api,
      max_schema_version: exp.max_schema_version,
      host_binary_sha256: exp.host_binary_sha256,
      host_binary_size: exp.host_binary_size,
      plugin_host_binary_sha256: exp.plugin_host_binary_sha256,
      plugin_host_binary_size: exp.plugin_host_binary_size,
      manifest_file: spec.manifestFile,
      installer_file: spec.installerFile,
      installer_size: installer.size,
      installer_sha256: installer.sha256,
      installer_sha512: installer.sha512,
    };
    if (spec.blockmapFile) {
      const bm = hashFileDigests(assertSafeRegularFile(inputsDir, spec.blockmapFile).full);
      if (bm.size <= 0) fail(`Empty blockmap file: ${spec.blockmapFile}`);
      if (mfEntry.blockMapSize !== undefined && mfEntry.blockMapSize !== bm.size) {
        fail(`blockMapSize mismatch for ${spec.blockmapFile}: manifest=${mfEntry.blockMapSize}, disk=${bm.size}`);
      }
      platformRecord.blockmap_file = spec.blockmapFile;
      platformRecord.blockmap_size = bm.size;
      platformRecord.blockmap_sha256 = bm.sha256;
    }
    if (spec.dmgFile) {
      const dmg = hashFileDigests(assertSafeRegularFile(inputsDir, spec.dmgFile).full);
      if (dmg.size <= 0) fail(`Empty macOS DMG file: ${spec.dmgFile}`);
      platformRecord.dmg_file = spec.dmgFile;
      platformRecord.dmg_size = dmg.size;
      platformRecord.dmg_sha256 = dmg.sha256;
    }
    platformRecord.os_signed = plat.startsWith('macos-')
      ? appleSigned === true
      : plat.startsWith('windows-')
        ? windowsSigned === true
        : false;
    platforms[plat] = platformRecord;
  }

  const merged = {
    schema_version: HOST_CONTRACTS_SCHEMA_VERSION,
    host_version: version,
    client_version: version,
    cargo_pkg_version: baseline.cargo_pkg_version,
    channel: resolvedChannel,
    release_repo: cleanRepo,
    profile: baseline.profile,
    host_api: baseline.host_api,
    max_schema_version: baseline.max_schema_version,
    capabilities: baseline.capabilities,
    service_contracts: baseline.service_contracts,
    platforms,
  };
  const jsonText = `${JSON.stringify(merged, null, 2)}\n`;
  if (outPath) {
    fs.mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
    fs.writeFileSync(outPath, jsonText, 'utf8');
  }
  return { ok: true, merged, jsonText };
}

export function verifyNoSameVersionDrift({
  candidateDir,
  baselineSumsText,
  baselineContractsRaw = null,
} = {}) {
  if (!candidateDir || !fs.existsSync(candidateDir) || !fs.statSync(candidateDir).isDirectory()) {
    fail(`Candidate release directory not found: ${candidateDir}`);
  }
  // Reconcile actual candidate bytes on disk before comparing against baseline sums.
  const candidateSums = verifyDirectorySha256Sums({ dir: candidateDir }).entries;
  const baselineSums = parseSha256Sums(baselineSumsText);

  let candidateContracts = null;
  if (fs.existsSync(path.join(candidateDir, HOST_CONTRACTS_FILENAME))) {
    const cf = assertSafeRegularFile(candidateDir, HOST_CONTRACTS_FILENAME);
    if (cf.size > MAX_CONTRACTS_BYTES) fail('Oversized host-contracts.json');
    candidateContracts = JSON.parse(fs.readFileSync(cf.full, 'utf8'));
  }

  let baselineContracts = null;
  if (baselineContractsRaw !== null && baselineContractsRaw !== undefined) {
    baselineContracts = typeof baselineContractsRaw === 'string'
      ? JSON.parse(baselineContractsRaw)
      : baselineContractsRaw;
  }

  const candVer = candidateContracts?.host_version ?? null;
  const baseVer = baselineContracts?.host_version ?? null;
  if (candVer && baseVer && candVer !== baseVer) {
    return { ok: true, sameVersion: false, candidateVersion: candVer, baselineVersion: baseVer, checkedFiles: 0 };
  }

  const candKeys = [...candidateSums.keys()].sort();
  const baseKeys = [...baselineSums.keys()].sort();
  const added = candKeys.filter((k) => !baselineSums.has(k));
  const removed = baseKeys.filter((k) => !candidateSums.has(k));
  if (added.length > 0 || removed.length > 0) {
    fail(`SAME_VERSION_CONTENT_DRIFT: file set changed (added=[${added.join(', ')}], removed=[${removed.join(', ')}])`);
  }

  const driftedFiles = [];
  for (const name of baseKeys) {
    if (candidateSums.get(name) !== baselineSums.get(name)) {
      driftedFiles.push(`${name}(baseline=${baselineSums.get(name)}, candidate=${candidateSums.get(name)})`);
    }
  }
  if (driftedFiles.length > 0) {
    fail(`SAME_VERSION_CONTENT_DRIFT: SHA-256 mismatch for same version: ${driftedFiles.join('; ')}`);
  }

  if (baselineContracts && candidateContracts) {
    if (JSON.stringify(baselineContracts) !== JSON.stringify(candidateContracts)) {
      fail('SAME_VERSION_CONTENT_DRIFT: host-contracts.json content differs from published baseline for same version');
    }
  }
  return { ok: true, sameVersion: true, version: candVer ?? baseVer, checkedFiles: baseKeys.length };
}

export function verifyHostContractsRelease({
  dir,
  trustedKeys,
  expectedVersion,
  expectedChannel = null,
  requiredChannel = null,
  requireAllArches = true,
  requireSha256Sums = true,
  baselineSumsText = null,
  baselineContractsRaw = null,
} = {}) {
  if (!dir || !fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) fail(`Release directory not found: ${dir}`);
  if (!isStrictSemver(expectedVersion)) fail(`Invalid expectedVersion: '${expectedVersion}'`);

  const contractsFile = assertSafeRegularFile(dir, HOST_CONTRACTS_FILENAME);
  if (contractsFile.size > MAX_CONTRACTS_BYTES) fail('Oversized host-contracts.json');
  const contractsBytes = fs.readFileSync(contractsFile.full);
  const sigRaw = fs.readFileSync(assertSafeRegularFile(dir, HOST_CONTRACTS_SIG_FILENAME).full, 'utf8');
  const sigInfo = verifyDetachedEd25519(contractsBytes, sigRaw, trustedKeys);

  let doc;
  try { doc = JSON.parse(contractsBytes.toString('utf8')); }
  catch (err) { fail(`Malformed host-contracts.json: ${err.message}`); }
  if (!isPlainObj(doc)) fail('host-contracts.json must be a JSON object');
  if (doc.schema_version !== HOST_CONTRACTS_SCHEMA_VERSION) {
    fail(`Unsupported host-contracts.json schema_version '${String(doc.schema_version)}'`);
  }
  if (doc.host_version !== expectedVersion) {
    fail(`host-contracts.json host_version '${String(doc.host_version)}' mismatches expected '${expectedVersion}'`);
  }
  if (doc.client_version !== expectedVersion) {
    fail(`host-contracts.json client_version '${String(doc.client_version)}' mismatches expected '${expectedVersion}'`);
  }
  if (!isStrictSemver(doc.cargo_pkg_version)) fail(`Invalid cargo_pkg_version '${String(doc.cargo_pkg_version)}'`);
  if (!isStrictSemver(doc.host_api)) fail(`Invalid host_api '${String(doc.host_api)}'`);
  if (typeof doc.max_schema_version !== 'string' || !SCHEMA_VERSION_RE.test(doc.max_schema_version)) {
    fail(`Invalid max_schema_version '${String(doc.max_schema_version)}'`);
  }
  if (doc.profile !== 'desktop') fail(`Expected desktop profile in host-contracts.json, got '${String(doc.profile)}'`);
  assertValidReleaseRepo(doc.release_repo);

  if (doc.channel !== 'beta' && doc.channel !== 'stable') {
    fail(`Invalid host-contracts.json channel '${String(doc.channel)}': expected 'beta' or 'stable'`);
  }
  const canonicalChannel = resolveReleaseChannel(expectedVersion, doc.channel);
  if (expectedChannel !== null && expectedChannel !== undefined && expectedChannel !== '' && expectedChannel !== 'auto') {
    if (expectedChannel !== 'beta' && expectedChannel !== 'stable') fail(`Unsupported expectedChannel: '${String(expectedChannel)}'`);
    if (canonicalChannel !== expectedChannel) fail(`Channel mismatch: expected '${expectedChannel}', got '${canonicalChannel}'`);
  }
  if (requiredChannel !== null && requiredChannel !== undefined && requiredChannel !== '') {
    if (requiredChannel !== 'beta' && requiredChannel !== 'stable') fail(`Unsupported requiredChannel: '${String(requiredChannel)}'`);
    if (requiredChannel === 'stable' && (canonicalChannel === 'beta' || isPrereleaseSemver(expectedVersion))) {
      fail(`BETA_CANNOT_UNLOCK_STABLE: prerelease/beta Desktop '${expectedVersion}' cannot satisfy stable channel`);
    }
  }

  const capabilities = normalizeCapabilities(doc.capabilities, { requireExecutionProcess: true });
  const service_contracts = normalizeServiceContracts(doc.service_contracts);

  if (!isPlainObj(doc.platforms)) fail('host-contracts.json platforms must be an object');
  const declaredPlatforms = Object.keys(doc.platforms).sort();
  for (const plat of declaredPlatforms) {
    if (!REQUIRED_PLATFORM_SET.has(plat)) fail(`UNSUPPORTED_PLATFORM: unknown platform '${plat}' in host-contracts.json`);
  }
  if (requireAllArches) {
    const missing = DESKTOP_REQUIRED_PLATFORMS.filter((p) => !declaredPlatforms.includes(p));
    if (missing.length > 0) fail(`MISSING_PLATFORM: host-contracts.json missing platform(s): ${missing.join(', ')}`);
  } else if (declaredPlatforms.length === 0) {
    fail('MISSING_PLATFORM: host-contracts.json contains zero platforms');
  }

  const sumsResult = requireSha256Sums
    ? verifyDirectorySha256Sums({
      dir,
      expectedFiles: requireAllArches ? expectedReleaseAssetNames(expectedVersion) : null,
    })
    : null;
  const manifests = requireAllArches ? loadManifestMap(dir, expectedVersion, trustedKeys) : new Map();

  for (const plat of declaredPlatforms) {
    const rec = doc.platforms[plat];
    if (!isPlainObj(rec)) fail(`Invalid platform record for '${plat}'`);
    if (rec.os_arch !== plat) fail(`Platform os_arch mismatch for '${plat}': got '${String(rec.os_arch)}'`);
    if (rec.host_version !== expectedVersion) fail(`Platform '${plat}' host_version mismatch: '${String(rec.host_version)}'`);
    if (rec.cargo_pkg_version !== doc.cargo_pkg_version) fail(`Platform '${plat}' cargo_pkg_version mismatch: '${String(rec.cargo_pkg_version)}'`);
    if (rec.host_api !== doc.host_api || rec.max_schema_version !== doc.max_schema_version) fail(`Platform '${plat}' host_api/max_schema_version mismatch`);
    if (typeof rec.host_binary_sha256 !== 'string' || !SHA256_HEX_RE.test(rec.host_binary_sha256) || !Number.isSafeInteger(rec.host_binary_size) || rec.host_binary_size <= 0) fail(`Invalid host binary digest/size on '${plat}'`);
    if (typeof rec.plugin_host_binary_sha256 !== 'string' || !SHA256_HEX_RE.test(rec.plugin_host_binary_sha256) || !Number.isSafeInteger(rec.plugin_host_binary_size) || rec.plugin_host_binary_size <= 0) fail(`Invalid plugin-host binary digest/size on '${plat}'`);
    if (typeof rec.os_signed !== 'boolean') fail(`Invalid os_signed flag on '${plat}'`);

    const spec = expectedArtifactsForPlatform(plat, expectedVersion);
    if (rec.manifest_file !== spec.manifestFile || rec.installer_file !== spec.installerFile) fail(`Unexpected artifact names on '${plat}': manifest=${rec.manifest_file}, installer=${rec.installer_file}`);
    const inst = hashFileDigests(assertSafeRegularFile(dir, spec.installerFile).full);
    if (rec.installer_size !== inst.size || rec.installer_sha256 !== inst.sha256 || rec.installer_sha512 !== inst.sha512) fail(`Real-byte installer digest mismatch for '${spec.installerFile}' on '${plat}'`);
    if (sumsResult && sumsResult.entries.get(spec.installerFile) !== rec.installer_sha256) fail(`SHA256SUMS.txt disagrees with host-contracts.json for '${spec.installerFile}'`);
    const manifest = manifests.get(spec.manifestFile);
    const mfEntry = manifest ? manifest.files.find((f) => f.url === spec.installerFile) : null;
    if (manifest && (!mfEntry || mfEntry.sha512 !== rec.installer_sha512 || mfEntry.size !== rec.installer_size)) {
      fail(`${spec.manifestFile} disagrees with host-contracts.json for '${spec.installerFile}'`);
    }
    if (spec.blockmapFile) {
      if (rec.blockmap_file !== spec.blockmapFile) fail(`Unexpected blockmap_file on '${plat}'`);
      const bm = hashFileDigests(assertSafeRegularFile(dir, spec.blockmapFile).full);
      if (rec.blockmap_size !== bm.size || rec.blockmap_sha256 !== bm.sha256) fail(`Real-byte blockmap digest mismatch for '${spec.blockmapFile}' on '${plat}'`);
      if (mfEntry && mfEntry.blockMapSize !== undefined && mfEntry.blockMapSize !== bm.size) fail(`${spec.manifestFile} blockMapSize disagrees with disk for '${spec.blockmapFile}'`);
      if (sumsResult && sumsResult.entries.get(spec.blockmapFile) !== rec.blockmap_sha256) fail(`SHA256SUMS.txt disagrees with host-contracts.json for '${spec.blockmapFile}'`);
    } else if (rec.blockmap_file !== undefined) {
      fail(`Unexpected blockmap_file on '${plat}'`);
    }
    if (spec.dmgFile) {
      if (rec.dmg_file !== spec.dmgFile) fail(`Unexpected dmg_file on '${plat}'`);
      const dmg = hashFileDigests(assertSafeRegularFile(dir, spec.dmgFile).full);
      if (rec.dmg_size !== dmg.size || rec.dmg_sha256 !== dmg.sha256) fail(`Real-byte DMG digest mismatch for '${spec.dmgFile}' on '${plat}'`);
      if (sumsResult && sumsResult.entries.get(spec.dmgFile) !== rec.dmg_sha256) fail(`SHA256SUMS.txt disagrees with host-contracts.json for '${spec.dmgFile}'`);
    } else if (rec.dmg_file !== undefined) {
      fail(`Unexpected dmg_file on '${plat}'`);
    }
  }

  let driftCheck = null;
  if (baselineSumsText !== null) {
    driftCheck = verifyNoSameVersionDrift({
      candidateDir: dir,
      baselineSumsText,
      baselineContractsRaw,
    });
  }

  return {
    ok: true,
    version: expectedVersion,
    channel: canonicalChannel,
    hostApi: doc.host_api,
    maxSchemaVersion: doc.max_schema_version,
    capabilities,
    services: Object.keys(service_contracts),
    platforms: declaredPlatforms,
    signatureKeyId: sigInfo.keyId,
    sha256VerifiedCount: sumsResult ? sumsResult.verifiedCount : 0,
    driftCheck,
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
    else if (next !== undefined && !next.startsWith('--')) { flags[tok.slice(2)] = next; i += 1; }
    else flags[tok.slice(2)] = 'true';
  }
  return flags;
}
const parseBool = (v, fb = false) => (v === undefined ? fb : v === 'true' || v === '1' ? true : v === 'false' || v === '0' ? false : fail(`Invalid boolean flag: ${v}`));
const writeJson = (obj) => process.stdout.write(`${JSON.stringify(obj, null, 2)}\n`);

function runCli(argv) {
  const [cmd, ...rest] = argv, f = parseCliFlags(rest);
  if (cmd === 'canonical-os-arch') {
    if (!f.platform || !f.arch) fail('canonical-os-arch requires --platform and --arch');
    process.stdout.write(`${resolveCanonicalOsArch(f.platform, f.arch)}\n`);
  } else if (cmd === 'validate-export') {
    if (!f.file) fail('validate-export requires --file');
    const raw = JSON.parse(fs.readFileSync(f.file, 'utf8'));
    const validated = validatePlatformHostExport(raw, {
      expectedVersion: f.version ?? null,
      expectedOsArch: f['os-arch'] ?? null,
      expectedProfile: f.profile ?? 'desktop',
      requirePluginHost: parseBool(f['require-plugin-host'], true),
    });
    writeJson({ ok: true, validated });
  } else if (cmd === 'merge') {
    if (!f.inputs || !f.out || !f.version) fail('merge requires --inputs, --out, and --version');
    const res = mergePlatformHostContracts({
      inputsDir: f.inputs,
      version: f.version,
      channel: f.channel ?? 'auto',
      releaseRepo: f['release-repo'] || DEFAULT_RELEASE_REPO,
      appleSigned: parseBool(f['apple-signed'], false),
      windowsSigned: parseBool(f['windows-signed'], false),
      outPath: f.out,
    });
    writeJson({ ok: true, out: path.resolve(f.out), version: res.merged.host_version, channel: res.merged.channel, platforms: Object.keys(res.merged.platforms) });
  } else if (cmd === 'verify') {
    if (!f.dir || !f['trusted-keys'] || !f.version) fail('verify requires --dir, --trusted-keys, and --version');
    const res = verifyHostContractsRelease({
      dir: f.dir,
      trustedKeys: JSON.parse(fs.readFileSync(f['trusted-keys'], 'utf8')),
      expectedVersion: f.version,
      expectedChannel: f.channel ?? null,
      requiredChannel: f['required-channel'] ?? null,
      requireAllArches: parseBool(f['require-all-arches'], true),
      requireSha256Sums: parseBool(f['require-sha256sums'], true),
      baselineSumsText: f['baseline-sums'] ? fs.readFileSync(f['baseline-sums'], 'utf8') : null,
      baselineContractsRaw: f['baseline-contracts'] ? fs.readFileSync(f['baseline-contracts'], 'utf8') : null,
    });
    writeJson(res);
  } else if (cmd === 'check-drift') {
    if (!f.dir || !f['baseline-sums']) fail('check-drift requires --dir and --baseline-sums');
    const res = verifyNoSameVersionDrift({
      candidateDir: f.dir,
      baselineSumsText: fs.readFileSync(f['baseline-sums'], 'utf8'),
      baselineContractsRaw: f['baseline-contracts'] ? fs.readFileSync(f['baseline-contracts'], 'utf8') : null,
    });
    writeJson(res);
  } else {
    fail(`Unknown subcommand '${cmd ?? ''}'. Expected: canonical-os-arch | validate-export | merge | verify | check-drift`);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { runCli(process.argv.slice(2)); }
  catch (err) { process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`); process.exitCode = 1; }
}
