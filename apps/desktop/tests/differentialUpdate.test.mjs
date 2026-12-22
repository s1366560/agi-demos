import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { NsisUpdater } = require('electron-updater');
const electronUpdaterEntry = fs.realpathSync(require.resolve('electron-updater'));
const {
  HttpExecutor,
  configureRequestUrl,
  configureRequestOptions,
  CURRENT_APP_INSTALLER_FILE_NAME,
} = createRequire(electronUpdaterEntry)('builder-util-runtime');

const { DesktopUpdateManager } = require('../dist/updateManager.js');
const {
  computeEd25519KeyId,
  verifyDetachedEd25519,
  verifyRemoteUpdateManifest,
} = require('../dist/updateSignature.js');
const { BUILD_META_FILE, DEFAULT_UPDATE_RELEASE_REPO } = require('../dist/updaterConfig.js');
const { BoundedLogBuffer } = require('../dist/hostRecovery.js');

const ED25519_SPKI_PREFIX_LEN = 12;
const BLOCK_SIZE = 32 * 1024;
const BLOCK_COUNT = 16;
const CHANGED_BLOCK_INDICES = [3, 11];
const TOTAL_SIZE = BLOCK_SIZE * BLOCK_COUNT;
const EXPECTED_DIFF_BYTES = BLOCK_SIZE * CHANGED_BLOCK_INDICES.length;
const UPDATER_CACHE_DIR_NAME = 'agistack-updater-cache';

function makeTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function sha512Base64(buf) {
  return crypto.createHash('sha512').update(buf).digest('base64');
}

function buildDeterministicBlock(seed, blockIndex) {
  const out = Buffer.allocUnsafe(BLOCK_SIZE);
  let offset = 0;
  let counter = 0;
  while (offset < BLOCK_SIZE) {
    const digest = crypto.createHash('sha256').update(`${seed}:${blockIndex}:${counter}`).digest();
    const n = Math.min(digest.byteLength, BLOCK_SIZE - offset);
    digest.copy(out, offset, 0, n);
    offset += n;
    counter += 1;
  }
  return out;
}

function buildBlockMap(buf) {
  const checksums = [];
  const sizes = [];
  for (let offset = 0; offset < buf.byteLength; offset += BLOCK_SIZE) {
    const slice = buf.subarray(offset, Math.min(offset + BLOCK_SIZE, buf.byteLength));
    checksums.push(crypto.createHash('sha256').update(slice).digest('base64'));
    sizes.push(slice.byteLength);
  }
  return { version: '2', files: [{ name: 'file', offset: 0, checksums, sizes }] };
}

function generateTestSigner(label = 'Local Differential Test Key') {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const rawPublicKey = publicKey.export({ format: 'der', type: 'spki' }).subarray(ED25519_SPKI_PREFIX_LEN);
  assert.equal(rawPublicKey.byteLength, 32);
  const publicKeyB64 = rawPublicKey.toString('base64');
  const keyId = computeEd25519KeyId(rawPublicKey);
  return {
    privateKey,
    rawPublicKey,
    publicKeyB64,
    keyId,
    trustedKeys: { [keyId]: { public_key_ed25519: publicKeyB64, label } },
  };
}

function signManifestBytes(payloadBytes, signer) {
  const signature = crypto.sign(null, payloadBytes, signer.privateKey).toString('base64');
  return JSON.stringify({
    created_at_utc: '2026-12-22T00:00:00Z',
    key_id: signer.keyId,
    public_key_ed25519: signer.publicKeyB64,
    signature,
  });
}

function buildSyntheticRelease({
  version = '0.3.0',
  fileName = `AGI-Stack-Setup-${version}-x64.exe`,
  manifestFileName = 'latest.yml',
} = {}) {
  const v1Blocks = [];
  const v2Blocks = [];
  const changed = new Set(CHANGED_BLOCK_INDICES);
  for (let i = 0; i < BLOCK_COUNT; i += 1) {
    const baseBlock = buildDeterministicBlock('agistack-v1', i);
    v1Blocks.push(baseBlock);
    v2Blocks.push(changed.has(i) ? buildDeterministicBlock(`agistack-${version}`, i) : Buffer.from(baseBlock));
  }
  const v1 = Buffer.concat(v1Blocks, TOTAL_SIZE);
  const v2 = Buffer.concat(v2Blocks, TOTAL_SIZE);
  assert.equal(v1.byteLength, TOTAL_SIZE);
  assert.equal(v2.byteLength, TOTAL_SIZE);
  assert.notEqual(Buffer.compare(v1, v2), 0);

  const oldBlockMapGz = zlib.gzipSync(Buffer.from(JSON.stringify(buildBlockMap(v1)), 'utf8'));
  const newBlockMapGz = zlib.gzipSync(Buffer.from(JSON.stringify(buildBlockMap(v2)), 'utf8'));
  const v2Sha512 = sha512Base64(v2);
  const manifestYaml = [
    `version: ${version}`,
    'files:',
    `  - url: ${fileName}`,
    `    sha512: ${v2Sha512}`,
    `    size: ${v2.byteLength}`,
    `path: ${fileName}`,
    `sha512: ${v2Sha512}`,
    "releaseDate: '2026-12-22T00:00:00.000Z'",
    '',
  ].join('\n');
  const manifestBytes = Buffer.from(manifestYaml, 'utf8');
  const signer = generateTestSigner();
  const sigJson = signManifestBytes(manifestBytes, signer);

  return {
    version,
    fileName,
    manifestFileName,
    v1,
    v2,
    v2Sha512,
    oldBlockMapGz,
    newBlockMapGz,
    manifestYaml,
    manifestBytes,
    sigJson,
    signer,
  };
}

class NodeHttpExecutor extends HttpExecutor {
  createRequest(options, callback) {
    const { redirect: _redirect, ...rest } = options;
    const hostname = String(rest.hostname ?? '').toLowerCase();
    if (rest.protocol !== 'http:' || (hostname !== '127.0.0.1' && hostname !== 'localhost')) {
      throw new Error(`Refusing non-loopback test HTTP request: ${rest.protocol}//${hostname}`);
    }
    return http.request({ ...rest, agent: false }, (res) => {
      callback(res);
      // Drain rejected 4xx/5xx responses whose consumer did not attach a stream listener so sockets close promptly.
      if ((res.statusCode ?? 0) >= 400 && res.listenerCount('data') === 0 && !res.destroyed) {
        res.resume();
      }
    });
  }

  async download(url, destination, options) {
    return await options.cancellationToken.createPromise((resolve, reject, onCancel) => {
      const requestOptions = { headers: options.headers || undefined, redirect: 'manual' };
      configureRequestUrl(url, requestOptions);
      configureRequestOptions(requestOptions);
      this.doDownload(requestOptions, {
        destination,
        options,
        onCancel,
        callback: (error) => (error == null ? resolve(destination) : reject(error)),
        responseHandler: null,
      }, 0);
    });
  }
}

class NodeNsisUpdater extends NsisUpdater {
  constructor(appAdapter, httpExecutor, logger) {
    super(null, appAdapter);
    this.httpExecutor = httpExecutor;
    this.logger = logger;
    this.disableWebInstaller = true;
    this.lastDownloadSettled = Promise.resolve();
  }

  createProviderRuntimeOptions() {
    return { isUseMultipleRangeRequest: true, platform: 'win32', executor: this.httpExecutor };
  }

  downloadUpdate(cancellationToken) {
    const promise = super.downloadUpdate(cancellationToken);
    this.lastDownloadSettled = promise.then(() => {}, () => {});
    return promise;
  }
}

async function startRangeUpdateServer(t, release, options = {}) {
  const state = {
    blockmap404: options.blockmap404 === true,
    missingSig: options.missingSig === true,
    manifestBytes: options.manifestBytes ?? release.manifestBytes,
    sigBytes: Buffer.from(options.sigJson ?? release.sigJson, 'utf8'),
    binaryBytes: options.binaryBytes ?? release.v2,
    blockmapGz: options.blockmapGz ?? release.newBlockMapGz,
  };
  const requests = [];
  const manifestPath = `/${release.manifestFileName}`;
  const sigPath = `${manifestPath}.sig`;
  const binaryPath = `/${release.fileName}`;
  const blockmapPath = `${binaryPath}.blockmap`;

  const send = (res, req, pathname, statusCode, headers, body) => {
    const payload = Buffer.isBuffer(body) ? body : Buffer.from(body, 'utf8');
    requests.push({
      path: pathname,
      method: req.method ?? 'GET',
      rangeHeader: typeof req.headers.range === 'string' ? req.headers.range : null,
      statusCode,
      bytesSent: payload.byteLength,
    });
    res.writeHead(statusCode, { ...headers, 'Content-Length': String(payload.byteLength), Connection: 'close' });
    res.end(payload);
  };

  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;
    if (pathname === manifestPath) {
      send(res, req, pathname, 200, { 'Content-Type': 'text/yaml; charset=utf-8' }, state.manifestBytes);
      return;
    }
    if (pathname === sigPath) {
      if (state.missingSig) {
        send(res, req, pathname, 404, { 'Content-Type': 'text/plain; charset=utf-8' }, 'Not Found');
        return;
      }
      send(res, req, pathname, 200, { 'Content-Type': 'application/json; charset=utf-8' }, state.sigBytes);
      return;
    }
    if (pathname === blockmapPath) {
      if (state.blockmap404) {
        send(res, req, pathname, 404, { 'Content-Type': 'text/plain; charset=utf-8' }, 'Not Found');
        return;
      }
      send(res, req, pathname, 200, { 'Content-Type': 'application/gzip' }, state.blockmapGz);
      return;
    }
    if (pathname === binaryPath) {
      const range = req.headers.range;
      if (typeof range === 'string') {
        if (range.includes(',')) {
          send(res, req, pathname, 400, { 'Content-Type': 'text/plain; charset=utf-8' }, 'Multi-range forbidden');
          return;
        }
        const match = /^bytes=(\d+)-(\d+)$/.exec(range.trim());
        const start = match ? Number(match[1]) : -1;
        const end = match ? Number(match[2]) : -1;
        if (!match || !Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end || end >= state.binaryBytes.byteLength) {
          send(res, req, pathname, 416, { 'Content-Range': `bytes */${state.binaryBytes.byteLength}` }, 'Range Not Satisfiable');
          return;
        }
        send(
          res,
          req,
          pathname,
          206,
          {
            'Accept-Ranges': 'bytes',
            'Content-Type': 'application/octet-stream',
            'Content-Range': `bytes ${start}-${end}/${state.binaryBytes.byteLength}`,
          },
          state.binaryBytes.subarray(start, end + 1),
        );
        return;
      }
      send(res, req, pathname, 200, { 'Accept-Ranges': 'bytes', 'Content-Type': 'application/octet-stream' }, state.binaryBytes);
      return;
    }
    send(res, req, pathname, 404, { 'Content-Type': 'text/plain; charset=utf-8' }, 'Not Found');
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });

  t.after(async () => {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(() => resolve()));
  });

  const addr = server.address();
  assert.ok(addr && typeof addr === 'object');
  return { baseUrl: `http://127.0.0.1:${addr.port}`, requests, state, paths: { manifestPath, sigPath, binaryPath, blockmapPath } };
}

function createSilentRecordingLogger() {
  const entries = [];
  const push = (level) => (...args) => entries.push({ level, message: args.map(String).join(' ') });
  return { entries, logger: { info: push('info'), warn: push('warn'), error: push('error'), debug: push('debug') } };
}

async function createEndToEndHarness(t, release, opts = {}) {
  const rootDir = makeTempDir(t, 'agistack-diff-upd-');
  const dataDir = path.join(rootDir, 'data');
  const resourcesPath = path.join(rootDir, 'resources');
  const userDataPath = path.join(rootDir, 'user-data');
  const baseCachePath = path.join(rootDir, 'cache');
  const updaterCacheDir = path.join(baseCachePath, UPDATER_CACHE_DIR_NAME);
  for (const dir of [dataDir, resourcesPath, userDataPath, updaterCacheDir]) {
    fs.mkdirSync(dir, { recursive: true });
  }

  fs.writeFileSync(
    path.join(resourcesPath, BUILD_META_FILE),
    JSON.stringify({ osSigned: true, releaseRepo: DEFAULT_UPDATE_RELEASE_REPO, channel: 'latest' }),
    'utf8',
  );
  const trustedKeysPath = path.join(rootDir, 'trusted-keys.json');
  fs.writeFileSync(trustedKeysPath, JSON.stringify(release.signer.trustedKeys, null, 2), 'utf8');

  if (opts.seedOldInstall !== false) {
    fs.writeFileSync(path.join(updaterCacheDir, CURRENT_APP_INSTALLER_FILE_NAME), release.v1);
    fs.writeFileSync(path.join(updaterCacheDir, 'current.blockmap'), release.oldBlockMapGz);
  }

  const server = await startRangeUpdateServer(t, release, opts.serverOptions);
  const appUpdateConfigPath = path.join(rootDir, 'app-update.yml');
  fs.writeFileSync(
    appUpdateConfigPath,
    ['provider: generic', `url: ${server.baseUrl}`, `updaterCacheDirName: ${UPDATER_CACHE_DIR_NAME}`, ''].join('\n'),
    'utf8',
  );

  const currentVersion = opts.currentVersion ?? '0.2.0';
  const appAdapter = {
    version: currentVersion,
    name: 'AGI Stack',
    isPackaged: false,
    appUpdateConfigPath,
    userDataPath,
    baseCachePath,
    whenReady: async () => {},
    relaunch: () => {},
    quit: () => {},
    onQuit: () => {},
  };

  const { entries: updaterLogs, logger } = createSilentRecordingLogger();
  const updater = new NodeNsisUpdater(appAdapter, new NodeHttpExecutor(), logger);
  const logBuffer = new BoundedLogBuffer(200);
  const states = [];
  const waiters = [];

  const manager = new DesktopUpdateManager({
    currentVersion,
    platform: 'win32',
    arch: opts.arch ?? 'x64',
    isPackaged: false,
    execPath: path.join(rootDir, 'AGI Stack.exe'),
    resourcesPath,
    dataDir,
    env: {},
    argv: [],
    logBuffer,
    stopHost: async () => {},
    restartHost: async () => {},
    beginUpdateQuit: () => {},
    endUpdateQuit: () => {},
    openExternal: async () => {},
    adapter: updater,
    trustedKeysPath,
    feedBaseUrlOverride: server.baseUrl,
    allowLoopbackHttp: true,
    verifyManifest: verifyRemoteUpdateManifest,
    onStateChange: (s) => {
      states.push(s);
      if (s.phase === 'downloaded' || s.phase === 'error') {
        while (waiters.length > 0) waiters.shift()(s);
      }
    },
    retryDelayMs: 5,
  });
  t.after(() => manager.dispose());

  async function waitForAutoDownloadTerminal() {
    const cur = manager.getState();
    if (cur.phase !== 'downloaded' && cur.phase !== 'error') {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`Timed out waiting for download (phase=${manager.getState().phase})`)), 10_000);
        timer.unref();
        waiters.push((state) => {
          clearTimeout(timer);
          resolve(state);
        });
      });
    }
    await updater.lastDownloadSettled;
    return manager.getState();
  }

  return { manager, updater, server, states, updaterLogs, waitForAutoDownloadTerminal };
}

function assertNoBinaryOrBlockmapRequests(server) {
  assert.equal(server.requests.filter((r) => r.path === server.paths.binaryPath).length, 0);
  assert.equal(server.requests.filter((r) => r.path === server.paths.blockmapPath).length, 0);
}

test('Scenario A: differential .blockmap hit downloads < 50% via single-range HTTP 206 and matches v2 SHA-512', async (t) => {
  const release = buildSyntheticRelease({ version: '0.3.0' });
  const { manager, updater, server, states, updaterLogs, waitForAutoDownloadTerminal } = await createEndToEndHarness(t, release);

  assert.equal(manager.getState().capability, 'auto');
  const provider = await updater.clientPromise;
  assert.equal(provider.isUseMultipleRangeRequest, false);

  const afterCheck = await manager.checkForUpdates('manual');
  assert.ok(afterCheck.phase === 'downloading' || afterCheck.phase === 'downloaded', `auto-download must start automatically, got ${afterCheck.phase}`);
  const finalState = await waitForAutoDownloadTerminal();

  assert.equal(finalState.phase, 'downloaded');
  assert.equal(finalState.availableVersion, '0.3.0');
  assert.equal(finalState.downloadedVersion, '0.3.0');
  assert.equal(finalState.errorCode, null);
  assert.equal(finalState.errorMessage, null);

  const phases = states.map((s) => s.phase);
  assert.ok(phases.includes('checking'));
  assert.ok(phases.includes('available'));
  assert.ok(phases.includes('downloading'));
  assert.equal(phases[phases.length - 1], 'downloaded');

  const manifestReqs = server.requests.filter((r) => r.path === server.paths.manifestPath);
  const sigReqs = server.requests.filter((r) => r.path === server.paths.sigPath);
  const blockmapReqs = server.requests.filter((r) => r.path === server.paths.blockmapPath);
  const binaryReqs = server.requests.filter((r) => r.path === server.paths.binaryPath);

  assert.ok(manifestReqs.length >= 2 && manifestReqs.every((r) => r.statusCode === 200));
  assert.equal(sigReqs.length, 1);
  assert.equal(sigReqs[0].statusCode, 200);
  assert.equal(blockmapReqs.length, 1);
  assert.equal(blockmapReqs[0].statusCode, 200);
  assert.equal(server.requests.some((r) => r.statusCode >= 400), false);

  // Two non-contiguous changed blocks force two separate single-range 206 requests (proving useMultipleRangeRequest: false).
  assert.equal(binaryReqs.length, CHANGED_BLOCK_INDICES.length);
  for (const req of binaryReqs) {
    assert.equal(req.statusCode, 206);
    assert.ok(typeof req.rangeHeader === 'string' && /^bytes=\d+-\d+$/.test(req.rangeHeader), `expected single Range header, got ${req.rangeHeader}`);
    assert.equal(req.rangeHeader.includes(','), false, `multi-range header forbidden: ${req.rangeHeader}`);
  }
  assert.deepEqual(
    binaryReqs.map((r) => r.rangeHeader),
    CHANGED_BLOCK_INDICES.map((idx) => `bytes=${idx * BLOCK_SIZE}-${(idx + 1) * BLOCK_SIZE - 1}`),
  );

  const binaryBytesSent = binaryReqs.reduce((sum, r) => sum + r.bytesSent, 0);
  assert.equal(binaryBytesSent, EXPECTED_DIFF_BYTES);
  assert.ok(
    binaryBytesSent < release.v2.byteLength * 0.5,
    `expected differential transfer (${binaryBytesSent}) < 50% of full size (${release.v2.byteLength})`,
  );

  assert.ok(states.some((s) => s.phase === 'downloading' && s.progress && s.progress.total === EXPECTED_DIFF_BYTES));
  assert.ok(updaterLogs.some((e) => e.message.includes('Differential download:')));
  assert.ok(updaterLogs.some((e) => e.message.includes('has 2 changed blocks')));

  assert.ok(updater.installerPath && fs.existsSync(updater.installerPath));
  const assembledBytes = fs.readFileSync(updater.installerPath);
  assert.equal(assembledBytes.byteLength, release.v2.byteLength);
  assert.equal(sha512Base64(assembledBytes), release.v2Sha512);
  assert.equal(Buffer.compare(assembledBytes, release.v2), 0);
});

test('Scenario B: missing .blockmap (404) falls back cleanly to full HTTP 200 download with verified SHA-512', async (t) => {
  const release = buildSyntheticRelease({ version: '0.3.0' });
  const { manager, updater, server, updaterLogs, waitForAutoDownloadTerminal } = await createEndToEndHarness(t, release, {
    serverOptions: { blockmap404: true },
  });

  const afterCheck = await manager.checkForUpdates('manual');
  assert.ok(afterCheck.phase === 'downloading' || afterCheck.phase === 'downloaded');
  const finalState = await waitForAutoDownloadTerminal();

  assert.equal(finalState.phase, 'downloaded');
  assert.equal(finalState.availableVersion, '0.3.0');
  assert.equal(finalState.downloadedVersion, '0.3.0');
  assert.equal(finalState.errorCode, null);

  const manifestReqs = server.requests.filter((r) => r.path === server.paths.manifestPath);
  const sigReqs = server.requests.filter((r) => r.path === server.paths.sigPath);
  const blockmapReqs = server.requests.filter((r) => r.path === server.paths.blockmapPath);
  const binaryReqs = server.requests.filter((r) => r.path === server.paths.binaryPath);

  assert.ok(manifestReqs.length >= 2 && manifestReqs.every((r) => r.statusCode === 200));
  assert.equal(sigReqs.length, 1);
  assert.equal(sigReqs[0].statusCode, 200);
  assert.equal(blockmapReqs.length, 1);
  assert.equal(blockmapReqs[0].statusCode, 404);
  assert.equal(binaryReqs.length, 1);
  assert.equal(binaryReqs[0].statusCode, 200);
  assert.equal(binaryReqs[0].rangeHeader, null);
  assert.equal(binaryReqs[0].bytesSent, release.v2.byteLength);
  assert.ok(updaterLogs.some((e) => e.message.includes('Cannot download differentially, fallback to full download')));

  assert.ok(updater.installerPath && fs.existsSync(updater.installerPath));
  const fullBytes = fs.readFileSync(updater.installerPath);
  assert.equal(fullBytes.byteLength, release.v2.byteLength);
  assert.equal(sha512Base64(fullBytes), release.v2Sha512);
  assert.equal(Buffer.compare(fullBytes, release.v2), 0);
});

test('Scenario C1: 1-byte mutated latest.yml fails Ed25519 verification with 0 binary or .blockmap requests', async (t) => {
  const release = buildSyntheticRelease({ version: '0.3.0' });
  const tamperedBytes = Buffer.from(release.manifestYaml.replace('2026-12-22T00:00:00.000Z', '2026-12-22T00:00:00.001Z'), 'utf8');
  assert.equal(tamperedBytes.byteLength, release.manifestBytes.byteLength);
  let diffCount = 0;
  for (let i = 0; i < tamperedBytes.byteLength; i += 1) {
    if (tamperedBytes[i] !== release.manifestBytes[i]) diffCount += 1;
  }
  assert.equal(diffCount, 1);

  const { manager, server, states } = await createEndToEndHarness(t, release, {
    serverOptions: { manifestBytes: tamperedBytes },
  });

  const state = await manager.checkForUpdates('manual');
  assert.equal(state.phase, 'error');
  assert.equal(state.errorCode, 'verification_failed');
  assert.equal(state.availableVersion, null);
  assert.equal(state.downloadedVersion, null);
  assert.equal(states.some((s) => s.phase === 'available' || s.phase === 'downloading' || s.phase === 'downloaded'), false);

  const afterDownloadAttempt = await manager.downloadUpdate();
  assert.equal(afterDownloadAttempt.phase, 'error');
  assert.equal(afterDownloadAttempt.errorCode, 'verification_failed');

  const manifestReqs = server.requests.filter((r) => r.path === server.paths.manifestPath);
  const sigReqs = server.requests.filter((r) => r.path === server.paths.sigPath);
  assert.ok(manifestReqs.length >= 2 && manifestReqs.every((r) => r.statusCode === 200));
  assert.equal(sigReqs.length, 1);
  assert.equal(sigReqs[0].statusCode, 200);
  assertNoBinaryOrBlockmapRequests(server);
});

test('Scenario C2: missing latest.yml.sig (404) fails closed with verification_failed and 0 binary or .blockmap requests', async (t) => {
  const release = buildSyntheticRelease({ version: '0.3.0' });
  const { manager, server, states } = await createEndToEndHarness(t, release, {
    serverOptions: { missingSig: true },
  });

  const state = await manager.checkForUpdates('manual');
  assert.equal(state.phase, 'error');
  assert.equal(state.errorCode, 'verification_failed');
  assert.equal(state.availableVersion, null);
  assert.equal(state.downloadedVersion, null);
  assert.equal(states.some((s) => s.phase === 'available' || s.phase === 'downloading' || s.phase === 'downloaded'), false);

  await manager.downloadUpdate();
  const manifestReqs = server.requests.filter((r) => r.path === server.paths.manifestPath);
  const sigReqs = server.requests.filter((r) => r.path === server.paths.sigPath);
  assert.ok(manifestReqs.length >= 2 && manifestReqs.every((r) => r.statusCode === 200));
  assert.equal(sigReqs.length, 1);
  assert.equal(sigReqs[0].statusCode, 404);
  assertNoBinaryOrBlockmapRequests(server);
});

test('Scenario D: validly Ed25519-signed downgrade (0.1.0 vs running 0.2.0) is rejected before any binary or .blockmap request', async (t) => {
  const downgradeX64 = buildSyntheticRelease({
    version: '0.1.0',
    fileName: 'AGI-Stack-Setup-0.1.0-x64.exe',
    manifestFileName: 'latest.yml',
  });
  const verifiedSig = verifyDetachedEd25519(downgradeX64.manifestBytes, downgradeX64.sigJson, downgradeX64.signer.trustedKeys);
  assert.equal(verifiedSig.keyId, downgradeX64.signer.keyId);

  // D1a: Full real NsisUpdater stack on win32/x64 rejects downgrade via allowDowngrade=false.
  const h1 = await createEndToEndHarness(t, downgradeX64, { currentVersion: '0.2.0', arch: 'x64' });
  assert.equal(h1.updater.allowDowngrade, false);
  const stateX64 = await h1.manager.checkForUpdates('manual');
  assert.equal(stateX64.phase, 'not-available');
  assert.equal(stateX64.availableVersion, null);
  assert.equal(stateX64.downloadedVersion, null);
  assert.equal(h1.states.some((s) => s.phase === 'available' || s.phase === 'downloading' || s.phase === 'downloaded'), false);
  assert.equal(h1.server.requests.filter((r) => r.path === h1.server.paths.manifestPath && r.statusCode === 200).length, 1);
  assertNoBinaryOrBlockmapRequests(h1.server);

  // D1b: win32/arm64 sets channel='latest-arm64' (which flips allowDowngrade=true inside real AppUpdater);
  // DesktopUpdateManager must re-assert allowDowngrade=false so real NsisUpdater still blocks 0.1.0.
  const downgradeArm64 = buildSyntheticRelease({
    version: '0.1.0',
    fileName: 'AGI-Stack-Setup-0.1.0-arm64.exe',
    manifestFileName: 'latest-arm64.yml',
  });
  const hArm = await createEndToEndHarness(t, downgradeArm64, { currentVersion: '0.2.0', arch: 'arm64' });
  assert.equal(hArm.updater.channel, 'latest-arm64');
  assert.equal(hArm.updater.allowDowngrade, false);
  const stateArm = await hArm.manager.checkForUpdates('manual');
  assert.equal(stateArm.phase, 'not-available');
  assert.equal(hArm.states.some((s) => s.phase === 'available' || s.phase === 'downloading' || s.phase === 'downloaded'), false);
  assert.equal(hArm.server.requests.filter((r) => r.path === hArm.server.paths.manifestPath && r.statusCode === 200).length, 1);
  assertNoBinaryOrBlockmapRequests(hArm.server);

  // D2: Defense-in-depth — even if an updater adapter forced update-available for the validly signed
  // 0.1.0 manifest, DesktopUpdateManager + verifyRemoteUpdateManifest rejects BEFORE any binary download.
  const hDefense = await createEndToEndHarness(t, downgradeX64, { currentVersion: '0.2.0', arch: 'x64' });
  hDefense.updater.isUpdateAvailable = async () => true;
  const stateDefense = await hDefense.manager.checkForUpdates('manual');
  assert.equal(stateDefense.phase, 'error');
  assert.equal(stateDefense.errorCode, 'verification_failed');
  assert.equal(stateDefense.availableVersion, null);
  assert.equal(stateDefense.downloadedVersion, null);
  assert.equal(hDefense.states.some((s) => s.phase === 'available' || s.phase === 'downloading' || s.phase === 'downloaded'), false);
  assert.equal(hDefense.server.requests.filter((r) => r.path === hDefense.server.paths.manifestPath && r.statusCode === 200).length, 1);
  assertNoBinaryOrBlockmapRequests(hDefense.server);
});

test('SHA-512 payload corruption during download fails DigestTransform and reports verification_failed', async (t) => {
  const release = buildSyntheticRelease({ version: '0.3.0' });
  const corruptedBinary = Buffer.from(release.v2);
  corruptedBinary[CHANGED_BLOCK_INDICES[0] * BLOCK_SIZE] ^= 0xff;

  const { manager, server, waitForAutoDownloadTerminal } = await createEndToEndHarness(t, release, {
    serverOptions: { binaryBytes: corruptedBinary },
  });

  await manager.checkForUpdates('manual');
  const finalState = await waitForAutoDownloadTerminal();

  assert.equal(finalState.phase, 'error');
  assert.equal(finalState.errorCode, 'verification_failed');
  assert.equal(finalState.downloadedVersion, null);
  const binaryReqs = server.requests.filter((r) => r.path === server.paths.binaryPath);
  assert.ok(binaryReqs.some((r) => r.statusCode === 206));
  assert.ok(binaryReqs.some((r) => r.statusCode === 200));
});
