import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const electronUpdaterEntry = fs.realpathSync(require.resolve('electron-updater'));
const { AppUpdater } = require('electron-updater');
const { HttpExecutor } = createRequire(electronUpdaterEntry)('builder-util-runtime');

const { DesktopUpdateManager } = require('../dist/updateManager.js');
const { classifyUpdateError } = require('../dist/updateFeed.js');
const {
  MAX_MANIFEST_BYTES,
  UpdateVerificationError,
  computeEd25519KeyId,
  fetchNewestGitHubReleaseTag,
  parseNewestTagFromAtom,
  verifyRemoteUpdateManifest,
} = require('../dist/updateSignature.js');
const { BUILD_META_FILE, DEFAULT_UPDATE_RELEASE_REPO } = require('../dist/updaterConfig.js');
const { BoundedLogBuffer } = require('../dist/hostRecovery.js');

const REPO = DEFAULT_UPDATE_RELEASE_REPO;
const [OWNER, REPO_NAME] = REPO.split('/');
const ED25519_SPKI_PREFIX_LEN = 12;

function makeTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function generateSigner() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const rawPub = publicKey.export({ format: 'der', type: 'spki' }).subarray(ED25519_SPKI_PREFIX_LEN);
  const keyId = computeEd25519KeyId(rawPub);
  const publicKeyB64 = rawPub.toString('base64');
  return {
    privateKey,
    keyId,
    publicKeyB64,
    trustedKeys: { [keyId]: { public_key_ed25519: publicKeyB64, label: 'Matrix Test Key' } },
  };
}

function signManifest(yamlText, signer) {
  const bytes = Buffer.from(yamlText, 'utf8');
  const signature = crypto.sign(null, bytes, signer.privateKey).toString('base64');
  return JSON.stringify({
    created_at_utc: '2026-12-22T00:00:00Z',
    key_id: signer.keyId,
    public_key_ed25519: signer.publicKeyB64,
    signature,
  });
}

function buildReleaseManifests(version, signer) {
  const mk = (entries, primaryUrl, primarySha) => {
    const yaml = [
      `version: ${version}`,
      'files:',
      ...entries.flatMap((e) => [`  - url: ${e.url}`, `    sha512: ${e.sha512}`, `    size: ${e.size}`]),
      `path: ${primaryUrl}`,
      `sha512: ${primarySha}`,
      "releaseDate: '2026-12-22T00:00:00.000Z'",
      '',
    ].join('\n');
    return { yaml, sig: signManifest(yaml, signer) };
  };
  const sha = (tag) => crypto.createHash('sha512').update(`${version}:${tag}`).digest('base64');
  const macArm = `AGI-Stack-${version}-mac-arm64.zip`;
  const macX64 = `AGI-Stack-${version}-mac-x64.zip`;
  const winX64 = `AGI-Stack-Setup-${version}-x64.exe`;
  const winArm = `AGI-Stack-Setup-${version}-arm64.exe`;
  const linX64 = `AGI-Stack-${version}-linux-x64.AppImage`;
  const linArm = `AGI-Stack-${version}-linux-arm64.AppImage`;
  return {
    'latest-mac.yml': mk(
      [
        { url: macArm, sha512: sha('mac-arm64'), size: 1001 },
        { url: macX64, sha512: sha('mac-x64'), size: 1002 },
      ],
      macArm,
      sha('mac-arm64'),
    ),
    'latest.yml': mk([{ url: winX64, sha512: sha('win-x64'), size: 2001 }], winX64, sha('win-x64')),
    'latest-arm64.yml': mk([{ url: winArm, sha512: sha('win-arm64'), size: 2002 }], winArm, sha('win-arm64')),
    'latest-linux.yml': mk([{ url: linX64, sha512: sha('linux-x64'), size: 3001 }], linX64, sha('linux-x64')),
    'latest-linux-arm64.yml': mk([{ url: linArm, sha512: sha('linux-arm64'), size: 3002 }], linArm, sha('linux-arm64')),
  };
}

function buildAtomXml(tags, repo = REPO) {
  const entries = tags.map((tag, i) => [
    '  <entry>',
    `    <id>tag:github.com,2008:Repository/1/${tag}</id>`,
    `    <updated>2026-12-22T0${i}:00:00Z</updated>`,
    `    <link rel="alternate" type="text/html" href="https://github.com/${repo}/releases/tag/${tag}"/>`,
    `    <title>AGI Stack Desktop ${tag}</title>`,
    `    <content type="html">&lt;p&gt;Release ${tag}&lt;/p&gt;</content>`,
    '  </entry>',
  ].join('\n'));
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<feed xmlns="http://www.w3.org/2005/Atom">',
    `  <id>tag:github.com,2008:https://github.com/${repo}/releases</id>`,
    `  <link type="application/atom+xml" rel="self" href="https://github.com/${repo}/releases.atom"/>`,
    ...entries,
    '</feed>',
    '',
  ].join('\n');
}

class LoopbackGitHubHttpExecutor extends HttpExecutor {
  constructor(port, log) {
    super();
    this.port = port;
    this.log = log;
  }

  createRequest(options, callback) {
    assert.equal(options.protocol, 'https:', `expected HTTPS request, got ${options.protocol}`);
    assert.equal(options.hostname, 'github.com', `expected github.com host, got ${options.hostname}`);
    this.log.push(options.path);
    const { redirect: _r, protocol: _p, hostname: _h, port: _pt, ...rest } = options;
    return http.request({ ...rest, protocol: 'http:', hostname: '127.0.0.1', port: this.port, agent: false }, (res) => {
      callback(res);
      if ((res.statusCode ?? 0) >= 400 && res.listenerCount('data') === 0 && !res.destroyed) res.resume();
    });
  }
}

class RealMatrixAppUpdater extends AppUpdater {
  constructor({ platform, currentVersion, userDataDir, httpExecutor, initialFeed }) {
    const appAdapter = {
      version: currentVersion,
      name: 'AGI Stack',
      isPackaged: true,
      appUpdateConfigPath: path.join(userDataDir, 'app-update.yml'),
      userDataPath: userDataDir,
      baseCachePath: userDataDir,
      whenReady: () => Promise.resolve(),
      onQuit: () => {},
    };
    super(null, appAdapter);
    this._targetPlatform = platform;
    this.httpExecutor = httpExecutor;
    this.logger = { info() {}, warn() {}, error() {}, debug() {} };
    this.setFeedURL(initialFeed);
  }

  createProviderRuntimeOptions() {
    return { isUseMultipleRangeRequest: true, platform: this._targetPlatform, executor: this.httpExecutor };
  }

  doDownloadUpdate() {
    return Promise.resolve([]);
  }

  quitAndInstall() {}
}

async function startMockGitHubServer(t, signer) {
  const state = {
    latestTag: 'v0.2.5',
    atomTags: ['v0.3.0-beta.1', 'v0.2.5'],
    releases: {
      'v0.2.5': buildReleaseManifests('0.2.5', signer),
      'v0.3.0-beta.1': buildReleaseManifests('0.3.0-beta.1', signer),
      'v0.3.0': buildReleaseManifests('0.3.0', signer),
    },
    requests: [],
  };

  const server = http.createServer((req, res) => {
    const cleanPath = (req.url || '/').split('?')[0];
    state.requests.push(cleanPath);
    if (cleanPath === `/${REPO}/releases.atom`) {
      res.writeHead(200, { 'content-type': 'application/atom+xml; charset=utf-8' });
      res.end(buildAtomXml(state.atomTags));
      return;
    }
    if (cleanPath === `/${REPO}/releases/latest`) {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ tag_name: state.latestTag }));
      return;
    }
    const dlMatch = /^\/[^/]+\/[^/]+\/releases\/download\/([^/]+)\/([^/]+)$/.exec(cleanPath);
    if (dlMatch) {
      const [, tag, fileName] = dlMatch;
      const rel = state.releases[tag];
      if (rel) {
        if (fileName.endsWith('.sig')) {
          const base = fileName.slice(0, -4);
          if (rel[base]) {
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end(rel[base].sig);
            return;
          }
        } else if (rel[fileName]) {
          res.writeHead(200, { 'content-type': 'text/yaml; charset=utf-8' });
          res.end(rel[fileName].yaml);
          return;
        }
      }
    }
    res.writeHead(404);
    res.end('Not Found');
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => server.close(() => resolve())));
  const { port } = server.address();

  const httpsGitHubFetch = async (url, init) => {
    const parsed = new URL(String(url));
    assert.equal(parsed.protocol, 'https:');
    assert.equal(parsed.hostname, 'github.com');
    const localUrl = `http://127.0.0.1:${port}${parsed.pathname}${parsed.search}`;
    const resp = await fetch(localUrl, init);
    Object.defineProperty(resp, 'url', { value: String(url), configurable: true });
    return resp;
  };

  return { port, state, httpsGitHubFetch };
}

async function waitForPhase(manager, predicate, timeoutMs = 2_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const st = manager.getState();
    if (predicate(st)) return st;
    await new Promise((r) => setTimeout(r, 10));
  }
  throw new Error(`Timed out waiting for phase; current state=${JSON.stringify(manager.getState())}`);
}

test('parseNewestTagFromAtom and fetchNewestGitHubReleaseTag pick highest SemVer safely under strict bounds', async () => {
  // Out-of-order publish dates + non-SemVer tags + spoofed links inside <content>/<summary>/CDATA + wrong repo/http.
  const trickyXml = `<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <link rel="self" href="https://github.com/${REPO}/releases.atom"/>
  <entry>
    <link rel="alternate" href="https://github.com/${REPO}/releases/tag/v0.2.1"/>
    <content type="html"><link href="https://github.com/${REPO}/releases/tag/v99.0.0"/></content>
    <summary><link href="https://github.com/${REPO}/releases/tag/v98.0.0"/></summary>
  </entry>
  <entry>
    <link rel="alternate" href="https://github.com/${REPO}/releases/tag/desktop-v5.0.0"/>
    <link rel="alternate" href="https://github.com/other/repo/releases/tag/v9.0.0"/>
    <link rel="alternate" href="http://github.com/${REPO}/releases/tag/v8.0.0"/>
  </entry>
  <entry>
    <link rel="alternate" href="https://github.com/${REPO}/releases/tag/v0.3.0-beta.2"/>
    <content><![CDATA[<link href="https://github.com/${REPO}/releases/tag/v97.0.0"/>]]></content>
  </entry>
  <entry>
    <link rel="alternate" href="https://github.com/${REPO}/releases/tag/v0.3.0-beta.10"/>
  </entry>
</feed>`;
  assert.equal(parseNewestTagFromAtom(trickyXml, REPO), 'v0.3.0-beta.10');
  assert.equal(parseNewestTagFromAtom(buildAtomXml(['v0.3.0-beta.10', 'v0.3.0', 'v0.2.9']), REPO), 'v0.3.0');
  assert.equal(parseNewestTagFromAtom('<feed xmlns="http://www.w3.org/2005/Atom"></feed>', REPO), null);
  assert.equal(parseNewestTagFromAtom(buildAtomXml(['nightly', 'docs-v1']), REPO), null);

  assert.throws(
    () => parseNewestTagFromAtom('x'.repeat(MAX_MANIFEST_BYTES + 1), REPO),
    (err) => err instanceof UpdateVerificationError && err.code === 'verification_failed',
  );
  assert.throws(
    () => parseNewestTagFromAtom('<feed>\0</feed>', REPO),
    (err) => err instanceof UpdateVerificationError && err.code === 'verification_failed',
  );

  // Rejects invalid repo slug.
  await assert.rejects(
    () => fetchNewestGitHubReleaseTag({ releaseRepo: '../bad', fetchFn: async () => new Response('') }),
    (err) => err instanceof UpdateVerificationError && err.code === 'verification_failed',
  );

  // Rejects insecure HTTP redirect target.
  await assert.rejects(
    () =>
      fetchNewestGitHubReleaseTag({
        releaseRepo: REPO,
        fetchFn: async () => {
          const resp = new Response(buildAtomXml(['v0.3.0']), { status: 200 });
          Object.defineProperty(resp, 'url', { value: 'http://evil.example/releases.atom' });
          return resp;
        },
      }),
    (err) => err instanceof UpdateVerificationError && err.code === 'verification_failed',
  );

  // Enforces 1 MiB streaming cap and cancels reader.
  let canceled = false;
  await assert.rejects(
    () =>
      fetchNewestGitHubReleaseTag({
        releaseRepo: REPO,
        fetchFn: async () => {
          let emitted = 0;
          const stream = new ReadableStream({
            pull(ctrl) {
              if (emitted >= 20) { ctrl.close(); return; }
              emitted += 1;
              ctrl.enqueue(new Uint8Array(128 * 1024).fill(0x61));
            },
            cancel() { canceled = true; },
          });
          return new Response(stream, { status: 200 });
        },
      }),
    (err) => err instanceof UpdateVerificationError && err.code === 'verification_failed',
  );
  assert.equal(canceled, true);

  // Enforces timeout as network_error.
  await assert.rejects(
    () =>
      fetchNewestGitHubReleaseTag({
        releaseRepo: REPO,
        timeoutMs: 20,
        fetchFn: (_url, init) =>
          new Promise((_resolve, reject) => {
            init.signal.addEventListener('abort', () => reject(new Error('aborted')));
          }),
      }),
    (err) => err instanceof UpdateVerificationError && err.code === 'network_error',
  );
});

test('Critical #1: real electron-updater@6.8.12 resolves all 12 (platform, arch, track) combinations + beta graduation', async (t) => {
  const signer = generateSigner();
  const { port, state, httpsGitHubFetch } = await startMockGitHubServer(t, signer);

  const targets = [
    { platform: 'darwin', arch: 'arm64', manifest: 'latest-mac.yml', artifact: (v) => `AGI-Stack-${v}-mac-arm64.zip` },
    { platform: 'darwin', arch: 'x64', manifest: 'latest-mac.yml', artifact: (v) => `AGI-Stack-${v}-mac-x64.zip` },
    { platform: 'win32', arch: 'x64', manifest: 'latest.yml', artifact: (v) => `AGI-Stack-Setup-${v}-x64.exe` },
    { platform: 'win32', arch: 'arm64', manifest: 'latest-arm64.yml', artifact: (v) => `AGI-Stack-Setup-${v}-arm64.exe` },
    { platform: 'linux', arch: 'x64', manifest: 'latest-linux.yml', artifact: (v) => `AGI-Stack-${v}-linux-x64.AppImage` },
    { platform: 'linux', arch: 'arm64', manifest: 'latest-linux-arm64.yml', artifact: (v) => `AGI-Stack-${v}-linux-arm64.AppImage` },
  ];

  const runTargetCheck = async ({ platform, arch, track, currentVersion, expectedVersion, expectedManifest, expectedArtifact }) => {
    const prevTestArch = process.env.TEST_UPDATER_ARCH;
    process.env.TEST_UPDATER_ARCH = arch;
    try {
      const work = makeTempDir(t, `agistack-mat-${platform}-${arch}-`);
      const dataDir = path.join(work, 'data');
      const resourcesPath = path.join(work, 'resources');
      const binDir = path.join(work, 'app');
      fs.mkdirSync(dataDir, { recursive: true });
      fs.mkdirSync(resourcesPath, { recursive: true });
      fs.mkdirSync(binDir, { recursive: true });
      fs.writeFileSync(path.join(resourcesPath, BUILD_META_FILE), JSON.stringify({
        osSigned: true,
        releaseRepo: REPO,
        channel: platform === 'win32' && arch === 'arm64' ? 'latest-arm64' : 'latest',
      }));
      const trustedKeysPath = path.join(work, 'trusted-keys.json');
      fs.writeFileSync(trustedKeysPath, JSON.stringify(signer.trustedKeys), 'utf8');
      const execPath = path.join(binDir, platform === 'win32' ? 'AGI Stack.exe' : 'AGI Stack');
      fs.writeFileSync(execPath, '');
      if (platform === 'win32') fs.writeFileSync(path.join(binDir, 'Uninstall AGI Stack.exe'), '');

      const reqLog = [];
      const executor = new LoopbackGitHubHttpExecutor(port, reqLog);
      const updater = new RealMatrixAppUpdater({
        platform,
        currentVersion,
        userDataDir: dataDir,
        httpExecutor: executor,
        initialFeed: {
          provider: 'github',
          owner: OWNER,
          repo: REPO_NAME,
          releaseType: 'release',
          vPrefixedTagName: true,
          ...(platform === 'win32' && arch === 'arm64' ? { channel: 'latest-arm64' } : {}),
        },
      });

      const mgr = new DesktopUpdateManager({
        currentVersion,
        platform,
        arch,
        isPackaged: true,
        execPath,
        resourcesPath,
        dataDir,
        env: platform === 'linux' ? { APPIMAGE: execPath } : {},
        argv: [],
        logBuffer: new BoundedLogBuffer(50),
        stopHost: async () => {},
        restartHost: async () => {},
        beginUpdateQuit: () => {},
        endUpdateQuit: () => {},
        openExternal: async () => {},
        adapter: updater,
        trustedKeysPath,
        verifyManifest: (opts) => verifyRemoteUpdateManifest({ ...opts, fetchFn: httpsGitHubFetch }),
        resolveNewestReleaseTag: (opts) => fetchNewestGitHubReleaseTag({ ...opts, fetchFn: httpsGitHubFetch }),
      });
      t.after(() => mgr.dispose());

      await mgr.setPreferences({ autoDownload: false });
      if (track === 'beta') {
        await mgr.setPreferences({ track: 'beta' });
        await waitForPhase(mgr, (s) => s.phase === 'available' || s.phase === 'error' || s.phase === 'not-available');
      } else {
        await mgr.checkForUpdates('manual');
      }

      const finalState = mgr.getState();
      assert.equal(finalState.phase, 'available', `${platform}/${arch}/${track} failed: ${finalState.errorMessage}`);
      assert.equal(finalState.availableVersion, expectedVersion);
      assert.equal(updater.allowDowngrade, false, `${platform}/${arch}/${track} must keep allowDowngrade=false`);

      const provider = updater.updateInfoAndProvider.provider;
      assert.equal(provider.isUseMultipleRangeRequest, false, `${platform}/${arch}/${track} must disable multi-range`);
      if (platform === 'win32' && arch === 'arm64' && track === 'beta') {
        assert.equal(provider.constructor.name, 'GenericProvider');
      } else {
        assert.equal(provider.constructor.name, 'GitHubProvider');
      }

      const expectedManifestPath = `/${REPO}/releases/download/v${expectedVersion}/${expectedManifest}`;
      assert.ok(
        reqLog.some((p) => p.split('?')[0] === expectedManifestPath),
        `${platform}/${arch}/${track} expected request ${expectedManifestPath}, got ${JSON.stringify(reqLog)}`,
      );
      const resolvedUrls = provider.resolveFiles(updater.updateInfoAndProvider.info).map((f) => f.url.href);
      const expectedArtifactUrl = `https://github.com/${REPO}/releases/download/v${expectedVersion}/${expectedArtifact}`;
      assert.ok(
        resolvedUrls.includes(expectedArtifactUrl),
        `${platform}/${arch}/${track} expected resolved file ${expectedArtifactUrl}, got ${JSON.stringify(resolvedUrls)}`,
      );
    } finally {
      if (prevTestArch === undefined) delete process.env.TEST_UPDATER_ARCH;
      else process.env.TEST_UPDATER_ARCH = prevTestArch;
    }
  };

  // Phase 1: latest stable = v0.2.5, beta prerelease = v0.3.0-beta.1 (all 12 combinations).
  for (const tgt of targets) {
    await runTargetCheck({
      ...tgt, track: 'stable', currentVersion: '0.2.0',
      expectedVersion: '0.2.5', expectedManifest: tgt.manifest, expectedArtifact: tgt.artifact('0.2.5'),
    });
    await runTargetCheck({
      ...tgt, track: 'beta', currentVersion: '0.2.0',
      expectedVersion: '0.3.0-beta.1', expectedManifest: tgt.manifest, expectedArtifact: tgt.artifact('0.3.0-beta.1'),
    });
  }

  // Phase 2: stable v0.3.0 published -> all 6 beta users graduate cleanly from 0.3.0-beta.1 -> 0.3.0.
  state.latestTag = 'v0.3.0';
  state.atomTags = ['v0.3.0', 'v0.3.0-beta.1', 'v0.2.5'];
  for (const tgt of targets) {
    await runTargetCheck({
      ...tgt, track: 'beta', currentVersion: '0.3.0-beta.1',
      expectedVersion: '0.3.0', expectedManifest: tgt.manifest, expectedArtifact: tgt.artifact('0.3.0'),
    });
  }
});

test('Critical #1: win32/arm64 cleanly switches stable -> beta -> stable -> empty beta Atom feed', async (t) => {
  const signer = generateSigner();
  const { port, state, httpsGitHubFetch } = await startMockGitHubServer(t, signer);

  const work = makeTempDir(t, 'agistack-win-arm64-switch-');
  const dataDir = path.join(work, 'data');
  const resourcesPath = path.join(work, 'resources');
  const binDir = path.join(work, 'app');
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(resourcesPath, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(resourcesPath, BUILD_META_FILE), JSON.stringify({
    osSigned: true, releaseRepo: REPO, channel: 'latest-arm64',
  }));
  const trustedKeysPath = path.join(work, 'trusted-keys.json');
  fs.writeFileSync(trustedKeysPath, JSON.stringify(signer.trustedKeys), 'utf8');
  const execPath = path.join(binDir, 'AGI Stack.exe');
  fs.writeFileSync(execPath, '');
  fs.writeFileSync(path.join(binDir, 'Uninstall AGI Stack.exe'), '');

  const reqLog = [];
  const updater = new RealMatrixAppUpdater({
    platform: 'win32',
    currentVersion: '0.2.0',
    userDataDir: dataDir,
    httpExecutor: new LoopbackGitHubHttpExecutor(port, reqLog),
    initialFeed: { provider: 'github', owner: OWNER, repo: REPO_NAME, releaseType: 'release', vPrefixedTagName: true, channel: 'latest-arm64' },
  });

  const mgr = new DesktopUpdateManager({
    currentVersion: '0.2.0', platform: 'win32', arch: 'arm64', isPackaged: true,
    execPath, resourcesPath, dataDir, env: {}, argv: [], logBuffer: new BoundedLogBuffer(50),
    stopHost: async () => {}, restartHost: async () => {}, beginUpdateQuit: () => {}, endUpdateQuit: () => {},
    openExternal: async () => {}, adapter: updater, trustedKeysPath,
    verifyManifest: (opts) => verifyRemoteUpdateManifest({ ...opts, fetchFn: httpsGitHubFetch }),
    resolveNewestReleaseTag: (opts) => fetchNewestGitHubReleaseTag({ ...opts, fetchFn: httpsGitHubFetch }),
  });
  t.after(() => mgr.dispose());
  await mgr.setPreferences({ autoDownload: false });

  // 1) Initial stable -> v0.2.5 via GitHubProvider
  const stStable1 = await mgr.checkForUpdates('manual');
  assert.equal(stStable1.phase, 'available');
  assert.equal(stStable1.availableVersion, '0.2.5');
  assert.equal(updater.updateInfoAndProvider.provider.constructor.name, 'GitHubProvider');
  assert.equal(updater.allowDowngrade, false);

  // 2) Switch stable -> beta -> v0.3.0-beta.1 via GenericProvider
  await mgr.setPreferences({ track: 'beta' });
  const stBeta = await waitForPhase(mgr, (s) => s.phase === 'available' || s.phase === 'error');
  assert.equal(stBeta.phase, 'available');
  assert.equal(stBeta.availableVersion, '0.3.0-beta.1');
  assert.equal(updater.updateInfoAndProvider.provider.constructor.name, 'GenericProvider');
  assert.equal(updater.updateInfoAndProvider.provider.isUseMultipleRangeRequest, false);
  assert.equal(updater.allowDowngrade, false);

  // 3) Switch beta -> stable -> v0.2.5 via restored GitHubProvider
  await mgr.setPreferences({ track: 'stable' });
  const stStable2 = await waitForPhase(mgr, (s) => s.phase === 'available' || s.phase === 'error');
  assert.equal(stStable2.phase, 'available');
  assert.equal(stStable2.availableVersion, '0.2.5');
  assert.equal(updater.updateInfoAndProvider.provider.constructor.name, 'GitHubProvider');
  assert.equal(updater.channel, 'latest-arm64');
  assert.equal(updater.allowPrerelease, false);
  assert.equal(updater.allowDowngrade, false);

  // 4) Switch back to beta when Atom feed has zero tags -> clean not-available (no error!)
  state.atomTags = [];
  await mgr.setPreferences({ track: 'beta' });
  const stEmpty = await waitForPhase(mgr, (s) => s.phase === 'not-available' || s.phase === 'error');
  assert.equal(stEmpty.phase, 'not-available');
  assert.equal(stEmpty.errorCode, null);
  assert.equal(stEmpty.downloadedVersion, null);
});

test('Important #2 & #4: track switch clears stale downloaded state & re-checks; not-available clears downloadedVersion; ERR_CHECKSUM_MISMATCH maps to verification_failed', async (t) => {
  assert.equal(classifyUpdateError(Object.assign(new Error('integrity check failed'), { code: 'ERR_CHECKSUM_MISMATCH' }), 'download'), 'verification_failed');

  class FakeAdapter extends EventEmitter {
    constructor() {
      super();
      this.autoDownload = false; this.autoInstallOnAppQuit = false;
      this.allowDowngrade = false; this.allowPrerelease = false; this.channel = null;
      this.checkCalls = 0; this.onCheck = async () => null; this.onDownload = async () => [];
    }
    setFeedURL() {}
    async checkForUpdates() { this.checkCalls += 1; return this.onCheck(this.checkCalls); }
    async downloadUpdate() { return this.onDownload(); }
    quitAndInstall() {}
  }

  const work = makeTempDir(t, 'agistack-track-reset-');
  const dataDir = path.join(work, 'data');
  const resourcesPath = path.join(work, 'resources');
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(resourcesPath, { recursive: true });
  fs.writeFileSync(path.join(resourcesPath, BUILD_META_FILE), JSON.stringify({ osSigned: true, releaseRepo: REPO, channel: 'latest' }));

  const adapter = new FakeAdapter();
  const observedStates = [];
  const mgr = new DesktopUpdateManager({
    currentVersion: '0.2.0', platform: 'linux', arch: 'x64', isPackaged: true,
    execPath: '/opt/AGI-Stack.AppImage', resourcesPath, dataDir,
    env: { APPIMAGE: '/opt/AGI-Stack.AppImage' }, argv: [], logBuffer: new BoundedLogBuffer(50),
    stopHost: async () => {}, restartHost: async () => {}, beginUpdateQuit: () => {}, endUpdateQuit: () => {},
    openExternal: async () => {}, adapter,
    verifyManifest: async (opts) => ({
      keyId: '0123456789abcdef0123456789abcdef', createdAtUtc: '2026-12-22T00:00:00Z',
      manifest: { version: opts.updateInfo.version, files: [{ url: opts.updateInfo.path, sha512: opts.updateInfo.sha512 }] },
    }),
    onStateChange: (s) => observedStates.push(s),
  });
  t.after(() => mgr.dispose());

  // 1) Download beta 0.3.0-beta.1
  const betaInfo = { version: '0.3.0-beta.1', path: 'AGI-Stack-0.3.0-beta.1-linux-x64.AppImage', sha512: 'beta-sha', files: [{ url: 'AGI-Stack-0.3.0-beta.1-linux-x64.AppImage', sha512: 'beta-sha', size: 10 }] };
  adapter.onCheck = async () => {
    if (adapter.allowPrerelease) { adapter.emit('update-available', betaInfo); return { isUpdateAvailable: true, updateInfo: betaInfo }; }
    return { isUpdateAvailable: false, updateInfo: { version: '0.2.0' } };
  };
  adapter.onDownload = async () => { adapter.emit('update-downloaded', betaInfo); return ['/tmp/beta.AppImage']; };

  await mgr.setPreferences({ track: 'beta' });
  await waitForPhase(mgr, (s) => s.phase === 'downloaded');
  assert.equal(mgr.getState().downloadedVersion, '0.3.0-beta.1');

  // 2) Switch beta -> stable: must immediately clear downloadedVersion/availableVersion/verified, refuse install, and trigger fresh stable check.
  const checksBeforeSwitch = adapter.checkCalls;
  observedStates.length = 0;
  await mgr.setPreferences({ track: 'stable' });
  assert.equal(observedStates[0].phase, 'idle');
  assert.equal(observedStates[0].availableVersion, null);
  assert.equal(observedStates[0].downloadedVersion, null);
  assert.equal(observedStates[0].releaseUrl, null);
  assert.equal(await mgr.installAndRestart(), false);

  const afterStable = await waitForPhase(mgr, (s) => s.phase === 'not-available');
  assert.equal(adapter.checkCalls, checksBeforeSwitch + 1);
  assert.equal(afterStable.downloadedVersion, null);
  assert.equal(afterStable.availableVersion, null);

  // 3) Direct manual check returning not-available after a downloaded update clears downloadedVersion.
  await mgr.setPreferences({ track: 'beta' });
  await waitForPhase(mgr, (s) => s.phase === 'downloaded');
  assert.equal(mgr.getState().downloadedVersion, '0.3.0-beta.1');
  adapter.onCheck = async () => ({ isUpdateAvailable: false, updateInfo: { version: '0.2.0' } });
  const manualNone = await mgr.checkForUpdates('manual');
  assert.equal(manualNone.phase, 'not-available');
  assert.equal(manualNone.downloadedVersion, null);

  // 4) Download error with ERR_CHECKSUM_MISMATCH classifies as verification_failed.
  await mgr.setPreferences({ autoDownload: false });
  adapter.onCheck = async () => { adapter.emit('update-available', betaInfo); return { isUpdateAvailable: true, updateInfo: betaInfo }; };
  adapter.onDownload = async () => { throw Object.assign(new Error('block integrity failed'), { code: 'ERR_CHECKSUM_MISMATCH' }); };
  await mgr.checkForUpdates('manual');
  const dlErr = await mgr.downloadUpdate();
  assert.equal(dlErr.phase, 'error');
  assert.equal(dlErr.errorCode, 'verification_failed');

  // 5) Mid-check track switch discards stale in-flight prior-track result and runs a fresh check on the new track.
  const stableInfo = { version: '0.2.5', path: 'AGI-Stack-0.2.5-linux-x64.AppImage', sha512: 'stable-sha', files: [{ url: 'AGI-Stack-0.2.5-linux-x64.AppImage', sha512: 'stable-sha', size: 10 }] };
  let releaseSlowBetaCheck;
  let slowBetaStarted;
  const slowBetaReady = new Promise((resolve) => { slowBetaStarted = resolve; });
  adapter.onCheck = async () => {
    if (adapter.allowPrerelease) {
      slowBetaStarted();
      await new Promise((resolve) => { releaseSlowBetaCheck = resolve; });
      adapter.emit('update-available', betaInfo);
      return { isUpdateAvailable: true, updateInfo: betaInfo };
    }
    adapter.emit('update-available', stableInfo);
    return { isUpdateAvailable: true, updateInfo: stableInfo };
  };
  const slowCheckPromise = mgr.checkForUpdates('manual');
  await slowBetaReady;
  // User switches back to stable while the beta check is still in flight.
  await mgr.setPreferences({ track: 'stable' });
  releaseSlowBetaCheck();
  await slowCheckPromise;
  const finalTrackState = await waitForPhase(mgr, (s) => s.phase === 'available');
  assert.equal(finalTrackState.availableVersion, '0.2.5');
  assert.equal(finalTrackState.preferences.track, 'stable');
});
