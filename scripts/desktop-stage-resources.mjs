#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const MAX_LINUX_GLIBC = '2.35';

const GLIBC_TOKEN_RE = /\bGLIBC_(\d+(?:\.\d+)+)\b/g;
const VERSION_TUPLE_RE = /^\d+(?:\.\d+)+$/;
const REPO_SEGMENT_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const YAML_KV_RE = /^([A-Za-z_][A-Za-z0-9_-]*):(?:\s(.*)|\s*)$/;
const YAML_LIST_ITEM_RE = /^-(?:\s+(.*)|\s*)$/;
const SINGLE_QUOTED_RE = /^'((?:[^']|'')*)'(?:\s*(?:#.*)?)?$/;
const DOUBLE_QUOTED_RE = /^"((?:\\.|[^"\\])*)"(?:\s*(?:#.*)?)?$/;
const SUPPORTED_TARGETS = new Set([
  'darwin:arm64',
  'darwin:x64',
  'win32:x64',
  'win32:arm64',
  'linux:x64',
  'linux:arm64',
]);

function parseReleaseRepo(releaseRepo) {
  if (typeof releaseRepo !== 'string') throw new Error(`Invalid releaseRepo: ${releaseRepo}`);
  const parts = releaseRepo.trim().split('/');
  if (parts.length !== 2) throw new Error(`Invalid releaseRepo slug (expected owner/repo): ${releaseRepo}`);
  const [owner, repo] = parts;
  if (!REPO_SEGMENT_RE.test(owner) || !REPO_SEGMENT_RE.test(repo) || owner.includes('..') || repo.includes('..')) {
    throw new Error(`Invalid releaseRepo slug: ${releaseRepo}`);
  }
  return { owner, repo, slug: `${owner}/${repo}` };
}

function assertSupportedTarget(platform, arch) {
  const key = `${platform}:${arch}`;
  if (!SUPPORTED_TARGETS.has(key)) throw new Error(`Unsupported desktop target: ${platform}/${arch}`);
}

function compareVersionTuples(a, b) {
  const pa = a.split('.').map((n) => Number.parseInt(n, 10));
  const pb = b.split('.').map((n) => Number.parseInt(n, 10));
  const len = Math.max(pa.length, pb.length);
  for (let i = 0; i < len; i += 1) {
    const va = pa[i] ?? 0;
    const vb = pb[i] ?? 0;
    if (va !== vb) return va < vb ? -1 : 1;
  }
  return 0;
}

export function parseMaxGlibcVersion(symbolOutput) {
  if (typeof symbolOutput !== 'string' || !symbolOutput) return null;
  let maxVer = null;
  GLIBC_TOKEN_RE.lastIndex = 0;
  let match;
  while ((match = GLIBC_TOKEN_RE.exec(symbolOutput)) !== null) {
    const ver = match[1];
    if (maxVer === null || compareVersionTuples(ver, maxVer) > 0) maxVer = ver;
  }
  return maxVer;
}

export function isGlibcVersionAllowed(version, maxAllowed = MAX_LINUX_GLIBC) {
  if (typeof maxAllowed !== 'string' || !VERSION_TUPLE_RE.test(maxAllowed)) {
    throw new Error(`Invalid maxAllowed GLIBC version: ${maxAllowed}`);
  }
  if (version === null || version === undefined) return true;
  if (typeof version !== 'string' || !VERSION_TUPLE_RE.test(version)) {
    throw new Error(`Invalid GLIBC version: ${version}`);
  }
  return compareVersionTuples(version, maxAllowed) <= 0;
}

function readElfSymbols(binaryPath) {
  if (!binaryPath || !fs.existsSync(binaryPath) || !fs.statSync(binaryPath).isFile()) {
    throw new Error(`Linux binary not found: ${binaryPath}`);
  }
  try {
    return execFileSync('readelf', ['-Ws', binaryPath], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  } catch (err) {
    if (err && err.code === 'ENOENT') {
      return execFileSync('objdump', ['-T', binaryPath], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
    }
    throw err;
  }
}

export function assertLinuxGlibcFloor(binaryPath, maxAllowed = MAX_LINUX_GLIBC, readSymbolsFn) {
  const symbolOutput = typeof readSymbolsFn === 'function' ? readSymbolsFn(binaryPath) : readElfSymbols(binaryPath);
  const maxVersion = parseMaxGlibcVersion(symbolOutput);
  if (maxVersion !== null && !isGlibcVersionAllowed(maxVersion, maxAllowed)) {
    throw new Error(
      `Linux binary ${binaryPath} requires GLIBC_${maxVersion}, exceeding Ubuntu 22.04 floor GLIBC_${maxAllowed}`,
    );
  }
  return { maxVersion };
}

export function parseWindowsPublisherNames(raw) {
  const items = Array.isArray(raw) ? raw : typeof raw === 'string' ? [raw] : [];
  const seen = new Set();
  const out = [];
  for (const item of items) {
    if (typeof item !== 'string') continue;
    for (const part of item.split(/\r?\n|\|/)) {
      const trimmed = part.trim();
      if (!trimmed || seen.has(trimmed)) continue;
      seen.add(trimmed);
      out.push(trimmed);
    }
  }
  return out;
}

export function buildElectronBuilderOverride({
  releaseRepo,
  platform,
  arch,
  osSigned = false,
  windowsPublisherName,
} = {}) {
  assertSupportedTarget(platform, arch);
  const { owner, repo } = parseReleaseRepo(releaseRepo);
  const isWinArm64 = platform === 'win32' && arch === 'arm64';
  // Use single GithubOptions object with `extends` so electron-builder deepAssign replaces
  // base electron-builder.yml's `publish` array rather than appending after index 0.
  const publish = {
    provider: 'github',
    owner,
    repo,
    releaseType: 'release',
    vPrefixedTagName: true,
    ...(isWinArm64 ? { channel: 'latest-arm64' } : {}),
  };
  const override = {
    extends: './electron-builder.yml',
    publish,
  };
  if (osSigned === true && (platform === 'darwin' || platform === 'win32')) {
    override.forceCodeSigning = true;
  }
  if (platform === 'darwin') {
    // Task 3 signs, notarizes, and staples macOS DMGs post-build for signed builds.
    override.dmg = { sign: false };
    if (osSigned === true) {
      override.mac = { strictVerify: true };
    } else {
      // Explicitly opt into ad-hoc signing when Apple Developer ID credentials are absent
      // so AGI Stack.app seals top-level Contents/_CodeSignature/CodeResources and nested
      // binaries (including Contents/Resources/agistack-host and Contents/Resources/agistack-plugin-host)
      // instead of skipping codesign.
      // build-meta.json still records osSigned: false (Gatekeeper/notarization remain blocked
      // until official Apple Developer ID + notarization credentials are configured).
      override.mac = {
        identity: '-',
        hardenedRuntime: false,
        timestamp: 'none',
        notarize: false,
        strictVerify: true,
      };
    }
  }
  if (platform === 'win32' && osSigned === true) {
    const publishers = parseWindowsPublisherNames(windowsPublisherName);
    if (publishers.length === 0) {
      throw new Error('windowsPublisherName must be non-empty when osSigned is true on win32');
    }
    // app-builder-lib@26.18.1 schema requires publisherName under win.signtoolOptions (rejects win.publisherName).
    override.win = {
      signtoolOptions: {
        publisherName: publishers,
        signingHashAlgorithms: ['sha256'],
      },
    };
  }
  if (platform === 'linux' && arch === 'x64') {
    // builder-util maps ${arch} to "x86_64" for Linux x64 AppImage; pin literal "x64" to match latest-linux.yml.
    override.linux = { artifactName: 'AGI-Stack-${version}-linux-x64.${ext}' };
  }
  return override;
}

export function stageDesktopResources({
  desktopDir,
  hostBin,
  pluginHostBin,
  webDist,
  releaseRepo,
  platform,
  arch,
  osSigned = false,
  windowsPublisherName,
  skipGlibcCheck = false,
  maxGlibc = MAX_LINUX_GLIBC,
  readSymbolsFn,
} = {}) {
  assertSupportedTarget(platform, arch);
  const { slug } = parseReleaseRepo(releaseRepo);
  if (!desktopDir || !fs.existsSync(desktopDir) || !fs.statSync(desktopDir).isDirectory()) {
    throw new Error(`Desktop directory not found: ${desktopDir}`);
  }
  if (!hostBin || !fs.existsSync(hostBin) || !fs.statSync(hostBin).isFile()) {
    throw new Error(`Host binary not found: ${hostBin}`);
  }
  if (!pluginHostBin || !fs.existsSync(pluginHostBin) || !fs.statSync(pluginHostBin).isFile()) {
    throw new Error(`Plugin host binary not found: ${pluginHostBin}`);
  }
  if (!webDist || !fs.existsSync(webDist) || !fs.statSync(webDist).isDirectory()) {
    throw new Error(`Web dist directory not found: ${webDist}`);
  }
  if (fs.readdirSync(webDist).length === 0) throw new Error(`Web dist directory is empty: ${webDist}`);

  let glibcMaxVersion = null;
  let pluginHostGlibcMaxVersion = null;
  if (platform === 'linux' && !skipGlibcCheck) {
    glibcMaxVersion = assertLinuxGlibcFloor(hostBin, maxGlibc, readSymbolsFn).maxVersion;
    pluginHostGlibcMaxVersion = assertLinuxGlibcFloor(pluginHostBin, maxGlibc, readSymbolsFn).maxVersion;
    if (
      pluginHostGlibcMaxVersion !== null &&
      (glibcMaxVersion === null || compareVersionTuples(pluginHostGlibcMaxVersion, glibcMaxVersion) > 0)
    ) {
      glibcMaxVersion = pluginHostGlibcMaxVersion;
    }
  }

  const stagedDir = path.join(path.resolve(desktopDir), 'staged');
  fs.rmSync(stagedDir, { recursive: true, force: true });
  const stagedBinDir = path.join(stagedDir, 'bin');
  const webDistPath = path.join(stagedDir, 'web-dist');
  fs.mkdirSync(stagedBinDir, { recursive: true });

  const stageBinary = (srcPath, unixName, winName) => {
    const destPath = path.join(stagedBinDir, platform === 'win32' ? winName : unixName);
    fs.copyFileSync(srcPath, destPath);
    if (process.platform !== 'win32' && platform !== 'win32') {
      const srcMode = fs.statSync(srcPath).mode & 0o777;
      fs.chmodSync(destPath, srcMode & 0o111 ? srcMode : srcMode | 0o755);
    }
    return destPath;
  };
  const hostBinPath = stageBinary(hostBin, 'agistack-host', 'agistack-host.exe');
  const pluginHostBinPath = stageBinary(pluginHostBin, 'agistack-plugin-host', 'agistack-plugin-host.exe');
  fs.cpSync(webDist, webDistPath, { recursive: true });

  const channel = platform === 'win32' && arch === 'arm64' ? 'latest-arm64' : 'latest';
  const buildMeta = { osSigned: osSigned === true, releaseRepo: slug, channel, targetArch: arch };
  const buildMetaPath = path.join(stagedDir, 'build-meta.json');
  fs.writeFileSync(buildMetaPath, `${JSON.stringify(buildMeta, null, 2)}\n`, 'utf8');

  const builderOverride = buildElectronBuilderOverride({
    releaseRepo: slug, platform, arch, osSigned: osSigned === true, windowsPublisherName,
  });
  const builderOverridePath = path.join(stagedDir, 'builder-override.json');
  fs.writeFileSync(builderOverridePath, `${JSON.stringify(builderOverride, null, 2)}\n`, 'utf8');

  return {
    stagedDir, hostBinPath, pluginHostBinPath, webDistPath, buildMetaPath, builderOverridePath,
    buildMeta, builderOverride, glibcMaxVersion, pluginHostGlibcMaxVersion,
  };
}

function parseYamlScalar(rawVal, label) {
  const s = rawVal.trim();
  if (!s || s.startsWith('#')) return '';
  if (s[0] === "'") {
    const q = SINGLE_QUOTED_RE.exec(s);
    if (!q) throw new Error(`Invalid single-quoted value for ${label} in app-update.yml`);
    return q[1].replace(/''/g, "'");
  }
  if (s[0] === '"') {
    const q = DOUBLE_QUOTED_RE.exec(s);
    if (!q) throw new Error(`Invalid double-quoted value for ${label} in app-update.yml`);
    return JSON.parse(`"${q[1]}"`);
  }
  return s.replace(/\s+#.*$/, '').trim();
}

function parseAppUpdateYaml(yamlText) {
  if (typeof yamlText !== 'string' || yamlText.includes('\0')) throw new Error('Malformed app-update.yml');
  const out = {};
  let currentListKey = null;
  for (const rawLine of yamlText.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#') || trimmed === '---' || trimmed === '...') continue;
    const indent = rawLine.length - rawLine.trimStart().length;
    if (indent > 0 || (currentListKey !== null && trimmed.startsWith('-'))) {
      if (currentListKey !== null) {
        const listMatch = YAML_LIST_ITEM_RE.exec(trimmed);
        if (listMatch) {
          const itemVal = parseYamlScalar(listMatch[1] ?? '', `${currentListKey}[]`);
          if (!itemVal) throw new Error(`Malformed empty list item for ${currentListKey} in app-update.yml`);
          if (!Array.isArray(out[currentListKey])) out[currentListKey] = [];
          out[currentListKey].push(itemVal);
          continue;
        }
      }
      currentListKey = null;
      continue;
    }
    if (trimmed.startsWith('-')) continue;
    const m = YAML_KV_RE.exec(trimmed);
    if (!m) throw new Error(`Malformed line in app-update.yml: ${trimmed}`);
    const [, key, rawVal = ''] = m;
    const s = rawVal.trim();
    if (!s || s.startsWith('#')) {
      currentListKey = key;
      delete out[key];
      continue;
    }
    currentListKey = null;
    out[key] = parseYamlScalar(s, key);
  }
  return out;
}

export function verifyPackagedMetadata({
  unpackedResourcesDir,
  expectedRepo,
  expectedChannel,
  expectedOsSigned,
  platform,
  expectedWinPublishers,
} = {}) {
  const { owner, repo, slug } = parseReleaseRepo(expectedRepo);
  if (expectedChannel !== 'latest' && expectedChannel !== 'latest-arm64') {
    throw new Error(`Invalid expectedChannel: ${expectedChannel}`);
  }
  if (typeof expectedOsSigned !== 'boolean') throw new Error('expectedOsSigned must be boolean');
  if (!unpackedResourcesDir || !fs.existsSync(unpackedResourcesDir) || !fs.statSync(unpackedResourcesDir).isDirectory()) {
    throw new Error(`Packaged resources directory not found: ${unpackedResourcesDir}`);
  }

  const appUpdatePath = path.join(unpackedResourcesDir, 'app-update.yml');
  const buildMetaPath = path.join(unpackedResourcesDir, 'build-meta.json');
  for (const [p, label] of [[appUpdatePath, 'app-update.yml'], [buildMetaPath, 'build-meta.json']]) {
    if (!fs.existsSync(p)) throw new Error(`Missing packaged ${label} in ${unpackedResourcesDir}`);
    const st = fs.lstatSync(p);
    if (st.isSymbolicLink() || !st.isFile()) throw new Error(`Packaged ${label} must be a regular file`);
  }

  const appUpdate = parseAppUpdateYaml(fs.readFileSync(appUpdatePath, 'utf8'));
  const buildMeta = JSON.parse(fs.readFileSync(buildMetaPath, 'utf8'));
  const errors = [];

  if (appUpdate.provider !== 'github') errors.push(`app-update.yml provider expected 'github', got '${appUpdate.provider}'`);
  if (appUpdate.owner !== owner) errors.push(`app-update.yml owner expected '${owner}', got '${appUpdate.owner}'`);
  if (appUpdate.repo !== repo) errors.push(`app-update.yml repo expected '${repo}', got '${appUpdate.repo}'`);
  if (expectedChannel === 'latest-arm64') {
    if (appUpdate.channel !== 'latest-arm64') {
      errors.push(`app-update.yml channel expected 'latest-arm64', got '${appUpdate.channel}'`);
    }
  } else if (appUpdate.channel !== undefined && appUpdate.channel !== 'latest') {
    errors.push(`app-update.yml channel expected undefined or 'latest', got '${appUpdate.channel}'`);
  }

  const expectedPublishers = parseWindowsPublisherNames(expectedWinPublishers);
  const requiresWinPublishers =
    (platform === 'win32' && expectedOsSigned === true) || expectedPublishers.length > 0;
  if (requiresWinPublishers) {
    if (expectedPublishers.length === 0) {
      errors.push('expectedWinPublishers must be non-empty when verifying signed win32 metadata');
    } else if (
      !Array.isArray(appUpdate.publisherName) ||
      appUpdate.publisherName.length !== expectedPublishers.length ||
      appUpdate.publisherName.some((val, idx) => val !== expectedPublishers[idx])
    ) {
      errors.push(
        `app-update.yml publisherName expected ${JSON.stringify(expectedPublishers)}, got ${JSON.stringify(appUpdate.publisherName)}`,
      );
    }
  }

  if (!buildMeta || typeof buildMeta !== 'object' || Array.isArray(buildMeta)) {
    errors.push('build-meta.json must be a JSON object');
  } else {
    if (buildMeta.osSigned !== expectedOsSigned) {
      errors.push(`build-meta.json osSigned expected ${expectedOsSigned}, got ${buildMeta.osSigned}`);
    }
    if (buildMeta.releaseRepo !== slug) {
      errors.push(`build-meta.json releaseRepo expected '${slug}', got '${buildMeta.releaseRepo}'`);
    }
    if (buildMeta.channel !== expectedChannel) {
      errors.push(`build-meta.json channel expected '${expectedChannel}', got '${buildMeta.channel}'`);
    }
  }
  if (errors.length > 0) throw new Error(`Packaged metadata verification failed:\n- ${errors.join('\n- ')}`);
  return { ok: true, appUpdate, buildMeta };
}

function parseCliFlags(args) {
  const flags = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) throw new Error(`Unexpected positional argument: ${tok}`);
    if (tok.startsWith('--no-')) { flags[tok.slice(5)] = 'false'; continue; }
    const eq = tok.indexOf('=');
    if (eq > 0) { flags[tok.slice(2, eq)] = tok.slice(eq + 1); continue; }
    const key = tok.slice(2);
    const next = args[i + 1];
    if (next !== undefined && !next.startsWith('--')) { flags[key] = next; i += 1; }
    else flags[key] = 'true';
  }
  return flags;
}

const parseBool = (val, fallback = false) => {
  if (val === undefined) return fallback;
  if (val === 'true' || val === '1') return true;
  if (val === 'false' || val === '0') return false;
  throw new Error(`Invalid boolean flag value: ${val}`);
};

function runCli(argv) {
  const [cmd, ...rest] = argv;
  const f = parseCliFlags(rest);
  if (cmd === 'stage') {
    const res = stageDesktopResources({
      desktopDir: f['desktop-dir'],
      hostBin: f['host-bin'],
      pluginHostBin: f['plugin-host-bin'],
      webDist: f['web-dist'],
      releaseRepo: f['release-repo'],
      platform: f.platform,
      arch: f.arch,
      osSigned: parseBool(f['os-signed'], false),
      windowsPublisherName: f['win-publisher'],
      skipGlibcCheck: parseBool(f['skip-glibc-check'], false),
      maxGlibc: f['max-glibc'] || MAX_LINUX_GLIBC,
    });
    process.stdout.write(`${JSON.stringify({ ok: true, ...res }, null, 2)}\n`);
    return;
  }
  if (cmd === 'check-glibc') {
    if (!f.binary) throw new Error('check-glibc requires --binary');
    const maxAllowed = f.max || MAX_LINUX_GLIBC;
    const { maxVersion } = assertLinuxGlibcFloor(f.binary, maxAllowed);
    process.stdout.write(`${JSON.stringify({ ok: true, binary: path.resolve(f.binary), maxVersion, maxAllowed })}\n`);
    return;
  }
  if (cmd === 'verify-packaged') {
    if (f['os-signed'] === undefined) throw new Error('verify-packaged requires --os-signed true|false');
    const res = verifyPackagedMetadata({
      unpackedResourcesDir: f['resources-dir'],
      expectedRepo: f['release-repo'],
      expectedChannel: f.channel,
      expectedOsSigned: parseBool(f['os-signed'], false),
      platform: f.platform,
      expectedWinPublishers: f['win-publisher'],
    });
    process.stdout.write(`${JSON.stringify(res, null, 2)}\n`);
    return;
  }
  throw new Error(`Unknown subcommand '${cmd ?? ''}'. Expected: stage | check-glibc | verify-packaged`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { runCli(process.argv.slice(2)); }
  catch (err) { process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`); process.exitCode = 1; }
}
