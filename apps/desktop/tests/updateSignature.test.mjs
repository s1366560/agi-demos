import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const updateSig = require('../dist/updateSignature.js');

const ED25519_SPKI_PREFIX_LEN = 12;
const HTTPS_MANIFEST_URL = 'https://github.com/s1366560/agi-stack-releases/releases/download/v0.3.0/latest-mac.yml';
const HTTPS_SIG_URL = `${HTTPS_MANIFEST_URL}.sig`;

function makeTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function generateTestSigner(label = 'Test Release Key') {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const rawPublicKey = publicKey.export({ format: 'der', type: 'spki' }).subarray(ED25519_SPKI_PREFIX_LEN);
  assert.equal(rawPublicKey.length, 32);
  const publicKeyB64 = rawPublicKey.toString('base64');
  const keyId = crypto.createHash('sha256').update(rawPublicKey).digest('hex').slice(0, 32);
  return {
    privateKey,
    rawPublicKey,
    publicKeyB64,
    keyId,
    trustedKeys: { [keyId]: { public_key_ed25519: publicKeyB64, label } },
  };
}

function signPayload(payloadBytes, signer, overrides = {}) {
  const signature = crypto.sign(null, payloadBytes, signer.privateKey).toString('base64');
  return JSON.stringify({
    created_at_utc: '2026-12-22T00:00:00Z',
    key_id: signer.keyId,
    public_key_ed25519: signer.publicKeyB64,
    signature,
    ...overrides,
  });
}

const SAMPLE_MAC_YAML = [
  'version: 0.3.0',
  'files:',
  '  - url: AGI-Stack-0.3.0-mac-arm64.zip',
  '    sha512: AAAArm64Hash==',
  '    size: 123456789',
  '    blockMapSize: 123456',
  '  - url: AGI-Stack-0.3.0-mac-x64.zip',
  '    sha512: BBBX64Hash==',
  '    size: 124567890',
  '    blockMapSize: 124567',
  'path: AGI-Stack-0.3.0-mac-arm64.zip',
  'sha512: AAAArm64Hash==',
  "releaseDate: '2026-12-22T00:00:00.000Z'",
  '',
].join('\n');

const SAMPLE_MAC_UPDATE_INFO = {
  version: '0.3.0',
  path: 'AGI-Stack-0.3.0-mac-arm64.zip',
  sha512: 'AAAArm64Hash==',
  files: [
    { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 123456789 },
    { url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'BBBX64Hash==', size: 124567890 },
  ],
};

function remoteOpts(signer, overrides = {}) {
  return {
    manifestUrl: HTTPS_MANIFEST_URL,
    sigUrl: HTTPS_SIG_URL,
    updateInfo: SAMPLE_MAC_UPDATE_INFO,
    platform: 'darwin',
    arch: 'arm64',
    currentVersion: '0.2.0',
    trustedKeys: signer.trustedKeys,
    ...overrides,
  };
}

function makeResponse(body, { status = 200, url = '', headers = {} } = {}) {
  const resp = new Response(body, { status, headers });
  if (url) Object.defineProperty(resp, 'url', { value: url, configurable: true });
  return resp;
}

function makeStreamingResponse(chunkCount, chunkSize, { status = 200, url = '' } = {}) {
  let produced = 0;
  let canceled = false;
  const stream = new ReadableStream({
    pull(controller) {
      if (produced >= chunkCount) { controller.close(); return; }
      produced += 1;
      controller.enqueue(new Uint8Array(chunkSize).fill(0x61));
    },
    cancel() { canceled = true; },
  });
  return { resp: makeResponse(stream, { status, url }), getProduced: () => produced, wasCanceled: () => canceled };
}

function assertVerificationError(err, expectedCode) {
  assert.ok(err instanceof updateSig.UpdateVerificationError, `expected UpdateVerificationError, got ${err}`);
  assert.equal(err.code, expectedCode, `expected code ${expectedCode}, got ${err.code}: ${err.message}`);
  return true;
}

test('exports canonical byte limits, timeout constant, and UpdateVerificationError', () => {
  assert.equal(updateSig.MAX_MANIFEST_BYTES, 1_048_576);
  assert.equal(updateSig.MAX_SIGNATURE_BYTES, 16_384);
  assert.equal(updateSig.MANIFEST_FETCH_TIMEOUT_MS, 15_000);
  const err = new updateSig.UpdateVerificationError('verification_failed', 'bad sig');
  assert.ok(err instanceof Error);
  assert.equal(err.name, 'UpdateVerificationError');
  assert.equal(err.code, 'verification_failed');
});

test('computeEd25519KeyId produces 32 lowercase hex chars matching sha256(raw32) and Rust vector', () => {
  const signer = generateTestSigner();
  assert.equal(updateSig.computeEd25519KeyId(signer.rawPublicKey), signer.keyId);
  assert.match(signer.keyId, /^[0-9a-f]{32}$/);

  const officialRaw = Buffer.from('7iEaAj88ZEoy18luPOgHtC/h2oEBbJ5/L4xynjxlCvo=', 'base64');
  assert.equal(updateSig.computeEd25519KeyId(officialRaw), '59bd41e38fbcfd96a988853575e5a3e8');

  for (const badLen of [0, 31, 33]) {
    assert.throws(
      () => updateSig.computeEd25519KeyId(Buffer.alloc(badLen)),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
});

test('loadTrustedUpdateKeys validates key_id consistency, drops malformed entries, and handles absent files', (t) => {
  const dir = makeTempDir(t, 'agistack-trust-keys-');
  assert.deepEqual(updateSig.loadTrustedUpdateKeys(path.join(dir, 'missing.json')), {});

  const signerA = generateTestSigner('Primary CI');
  const signerB = generateTestSigner('Secondary CI');
  const mixedPath = path.join(dir, 'keys.json');
  fs.writeFileSync(mixedPath, JSON.stringify({
    [signerA.keyId]: { public_key_ed25519: signerA.publicKeyB64, label: 'Primary CI' },
    '00000000000000000000000000000000': { public_key_ed25519: signerB.publicKeyB64, label: 'Wrong ID' },
    [signerB.keyId]: { public_key_ed25519: 'not-valid-base64!!!' },
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa': { public_key_ed25519: Buffer.alloc(16).toString('base64') },
    'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb': 'raw-string-not-object',
  }), 'utf8');

  const loaded = updateSig.loadTrustedUpdateKeys(mixedPath);
  assert.deepEqual(Object.keys(loaded), [signerA.keyId]);
  assert.deepEqual(loaded[signerA.keyId], { public_key_ed25519: signerA.publicKeyB64, label: 'Primary CI' });

  const corruptPath = path.join(dir, 'corrupt.json');
  fs.writeFileSync(corruptPath, '{not json', 'utf8');
  assert.deepEqual(updateSig.loadTrustedUpdateKeys(corruptPath), {});

  const arrayPath = path.join(dir, 'array.json');
  fs.writeFileSync(arrayPath, JSON.stringify([signerA.publicKeyB64]), 'utf8');
  assert.deepEqual(updateSig.loadTrustedUpdateKeys(arrayPath), {});

  const linkPath = path.join(dir, 'keys-link.json');
  fs.symlinkSync(mixedPath, linkPath);
  assert.deepEqual(updateSig.loadTrustedUpdateKeys(linkPath), {});
});

test('verifyDetachedEd25519 accepts validly signed latest-mac.yml envelope', () => {
  const signer = generateTestSigner();
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');
  const envelopeRaw = signPayload(payload, signer);

  assert.deepEqual(updateSig.verifyDetachedEd25519(payload, envelopeRaw, signer.trustedKeys), {
    keyId: signer.keyId,
    createdAtUtc: '2026-12-22T00:00:00Z',
  });
  const pretty = JSON.stringify(JSON.parse(envelopeRaw), null, 2);
  assert.equal(updateSig.verifyDetachedEd25519(payload, pretty, signer.trustedKeys).keyId, signer.keyId);
});

test('verifyDetachedEd25519 fails closed on empty trust store, mutations, tampering, unknown keys, and bad metadata', () => {
  const signer = generateTestSigner();
  const untrusted = generateTestSigner('Untrusted');
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');
  const validEnvelope = signPayload(payload, signer);

  const mutatedPayload = Buffer.from(payload);
  mutatedPayload[0] ^= 0x01;

  const parsed = JSON.parse(validEnvelope);
  const badSigBuf = Buffer.from(parsed.signature, 'base64');
  badSigBuf[0] ^= 0xff;
  const tamperedSig = JSON.stringify({ ...parsed, signature: badSigBuf.toString('base64') });

  const failCases = [
    [payload, validEnvelope, {}],
    [mutatedPayload, validEnvelope, signer.trustedKeys],
    [payload, tamperedSig, signer.trustedKeys],
    [payload, signPayload(payload, signer, { key_id: untrusted.keyId }), { ...signer.trustedKeys, ...untrusted.trustedKeys }],
    [payload, signPayload(payload, untrusted), signer.trustedKeys],
    [payload, validEnvelope, { [signer.keyId]: { public_key_ed25519: untrusted.publicKeyB64 } }],
    [payload, signPayload(payload, signer, { extra: 'forbidden' }), signer.trustedKeys],
    [payload, signPayload(payload, signer, { created_at_utc: '2026-12-22T00:00:00+00:00' }), signer.trustedKeys],
    [payload, signPayload(payload, signer, { created_at_utc: '2026-02-30T00:00:00Z' }), signer.trustedKeys],
    [payload, signPayload(payload, signer, { created_at_utc: 'not-a-timestamp' }), signer.trustedKeys],
    [payload, signPayload(payload, signer, { signature: Buffer.alloc(63).toString('base64') }), signer.trustedKeys],
    [payload, signPayload(payload, signer, { public_key_ed25519: Buffer.alloc(31).toString('base64') }), signer.trustedKeys],
    [payload, `${' '.repeat(updateSig.MAX_SIGNATURE_BYTES + 1)}${validEnvelope}`, signer.trustedKeys],
  ];
  for (const [bytes, env, trust] of failCases) {
    assert.throws(
      () => updateSig.verifyDetachedEd25519(bytes, env, trust),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
});

test('parseUpdateManifestYaml parses multi-arch mac, single-arch win/linux, quoted values, and rejects malformed YAML', () => {
  const mac = updateSig.parseUpdateManifestYaml(SAMPLE_MAC_YAML);
  assert.equal(mac.version, '0.3.0');
  assert.equal(mac.path, 'AGI-Stack-0.3.0-mac-arm64.zip');
  assert.equal(mac.sha512, 'AAAArm64Hash==');
  assert.equal(mac.releaseDate, '2026-12-22T00:00:00.000Z');
  assert.deepEqual(mac.files, [
    { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 123456789, blockMapSize: 123456 },
    { url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'BBBX64Hash==', size: 124567890, blockMapSize: 124567 },
  ]);

  const winYaml = [
    '# generated by electron-builder',
    'version: "0.4.0-beta.1"',
    'minimumSystemVersion: "10.0"',
    'files:',
    '  - url: "AGI-Stack-Setup-0.4.0-beta.1-x64.exe" # installer',
    '    sha512: WinHash512==',
    '    size: 98765432',
    '    isAdminRightsRequired: false',
    "path: 'AGI-Stack-Setup-0.4.0-beta.1-x64.exe'",
    'sha512: WinHash512==',
    "releaseDate: '2026-12-22T01:02:03.000Z'",
  ].join('\r\n');
  const win = updateSig.parseUpdateManifestYaml(winYaml);
  assert.equal(win.version, '0.4.0-beta.1');
  assert.deepEqual(win.files, [{ url: 'AGI-Stack-Setup-0.4.0-beta.1-x64.exe', sha512: 'WinHash512==', size: 98765432 }]);

  const linux = updateSig.parseUpdateManifestYaml(
    'version: 0.3.0\nfiles:\n  - url: AGI-Stack-0.3.0-linux-x64.AppImage\n    sha512: LinuxHash==\n    size: 11223344\n',
  );
  assert.equal(linux.files[0].url, 'AGI-Stack-0.3.0-linux-x64.AppImage');

  const invalidYamls = [
    'files:\n  - url: a.zip\n    sha512: h==\n',
    'version: 0.3.0\npath: a.zip\n',
    'version: 0.3.0\nfiles:\n',
    'version: 0.3.0\nfiles:\n  - url: a.zip\n',
    'version: 0.3.0\nfiles:\n  - url: a.zip\n    sha512: h==\n    size: bad\n',
    'version: 0.3.0\nversion: 0.4.0\nfiles:\n  - url: a.zip\n    sha512: h==\n',
    'version: !!js/function "function(){}"\nfiles:\n  - url: a.zip\n    sha512: h==\n',
    'version: 0.3.0\nfiles:\n  - url: a.zip\n    sha512: h==\n  - url: a.zip\n    sha512: h2==\n',
  ];
  for (const bad of invalidYamls) {
    assert.throws(
      () => updateSig.parseUpdateManifestYaml(bad),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
});

test('assertManifestMatchesUpdateInfo enforces version, file binding, and platform/arch rules', () => {
  const macManifest = updateSig.parseUpdateManifestYaml(SAMPLE_MAC_YAML);
  updateSig.assertManifestMatchesUpdateInfo(macManifest, SAMPLE_MAC_UPDATE_INFO, 'darwin', 'arm64');
  updateSig.assertManifestMatchesUpdateInfo(macManifest, SAMPLE_MAC_UPDATE_INFO, 'darwin', 'x64');

  const winManifest = { version: '0.3.0', files: [{ url: 'AGI-Stack-Setup-0.3.0-x64.exe', sha512: 'WinHash==', size: 42 }] };
  const linuxManifest = { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-linux-arm64.AppImage', sha512: 'LinHash==', size: 84 }] };
  updateSig.assertManifestMatchesUpdateInfo(winManifest, { version: '0.3.0', files: winManifest.files }, 'win32', 'x64');
  updateSig.assertManifestMatchesUpdateInfo(winManifest, { version: '0.3.0', files: winManifest.files }, 'win32', 'arm64');
  updateSig.assertManifestMatchesUpdateInfo(linuxManifest, { version: '0.3.0', files: linuxManifest.files }, 'linux', 'x64');
  updateSig.assertManifestMatchesUpdateInfo(linuxManifest, { version: '0.3.0', files: linuxManifest.files }, 'linux', 'arm64');

  const dmgFilesManifest = {
    version: '0.3.0',
    path: 'AGI-Stack-0.3.0-mac-arm64.zip',
    files: [
      { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 10 },
      { url: 'AGI-Stack-0.3.0-mac-arm64.dmg', sha512: 'DMGHash==', size: 20 },
    ],
  };
  const dmgPathManifest = {
    version: '0.3.0',
    path: 'AGI-Stack-0.3.0-mac-arm64.dmg',
    files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 10 }],
  };
  const x64Only = { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'BBBX64Hash==', size: 124567890 }] };
  const arm64Only = { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 123456789 }] };

  const failCases = [
    [macManifest, { ...SAMPLE_MAC_UPDATE_INFO, version: '0.3.1' }, 'darwin', 'arm64'],
    [macManifest, { ...SAMPLE_MAC_UPDATE_INFO, files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'WRONG==', size: 123456789 }] }, 'darwin', 'arm64'],
    [macManifest, { ...SAMPLE_MAC_UPDATE_INFO, files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', size: 123456789 }] }, 'darwin', 'arm64'],
    [macManifest, { ...SAMPLE_MAC_UPDATE_INFO, files: [{ url: 'AGI-Stack-0.3.0-mac-arm64-evil.zip', sha512: 'AAAArm64Hash==', size: 123456789 }] }, 'darwin', 'arm64'],
    [macManifest, { ...SAMPLE_MAC_UPDATE_INFO, files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 999 }] }, 'darwin', 'arm64'],
    [dmgFilesManifest, { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 10 }] }, 'darwin', 'arm64'],
    [dmgPathManifest, { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 10 }] }, 'darwin', 'arm64'],
    [x64Only, { version: '0.3.0', files: x64Only.files }, 'darwin', 'arm64'],
    [arm64Only, { version: '0.3.0', files: arm64Only.files }, 'darwin', 'x64'],
    [macManifest, { version: '0.3.0', files: [{ url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'BBBX64Hash==', size: 124567890 }] }, 'darwin', 'arm64'],
  ];
  for (const [manifest, info, platform, arch] of failCases) {
    assert.throws(
      () => updateSig.assertManifestMatchesUpdateInfo(manifest, info, platform, arch),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
});

test('resolveManifestUrls builds default GitHub release URLs and feedBaseUrlOverride URLs', () => {
  assert.deepEqual(
    updateSig.resolveManifestUrls({ releaseRepo: 's1366560/agi-stack-releases', version: '0.3.0', platform: 'win32', arch: 'arm64' }),
    {
      manifestFileName: 'latest-arm64.yml',
      manifestUrl: 'https://github.com/s1366560/agi-stack-releases/releases/download/v0.3.0/latest-arm64.yml',
      sigUrl: 'https://github.com/s1366560/agi-stack-releases/releases/download/v0.3.0/latest-arm64.yml.sig',
    },
  );
  assert.equal(
    updateSig.resolveManifestUrls({ releaseRepo: 's1366560/agi-stack-releases', version: 'v0.3.0', platform: 'darwin', arch: 'arm64' }).manifestUrl,
    HTTPS_MANIFEST_URL,
  );
  assert.deepEqual(
    updateSig.resolveManifestUrls({
      releaseRepo: 's1366560/agi-stack-releases',
      version: '0.3.0',
      platform: 'linux',
      arch: 'x64',
      feedBaseUrlOverride: 'http://127.0.0.1:4567',
    }),
    {
      manifestFileName: 'latest-linux.yml',
      manifestUrl: 'http://127.0.0.1:4567/latest-linux.yml',
      sigUrl: 'http://127.0.0.1:4567/latest-linux.yml.sig',
    },
  );
  const nested = updateSig.resolveManifestUrls({
    releaseRepo: 's1366560/agi-stack-releases',
    version: '0.3.0',
    platform: 'linux',
    arch: 'arm64',
    feedBaseUrlOverride: 'http://127.0.0.1:4567/feed/',
  });
  assert.equal(nested.manifestUrl, 'http://127.0.0.1:4567/feed/latest-linux-arm64.yml');
  assert.equal(nested.sigUrl, 'http://127.0.0.1:4567/feed/latest-linux-arm64.yml.sig');

  assert.throws(
    () => updateSig.resolveManifestUrls({ releaseRepo: 'bad/repo/extra', version: '0.3.0', platform: 'linux', arch: 'x64' }),
    (err) => assertVerificationError(err, 'verification_failed'),
  );
});

test('verifyRemoteUpdateManifest rejects downgrade, equal versions, and empty trust store with ZERO HTTP calls', async () => {
  const signer = generateTestSigner();
  let fetchCalls = 0;
  const fetchFn = async () => { fetchCalls += 1; throw new Error('must not call fetch'); };

  for (const version of ['0.1.0', '0.2.0']) {
    await assert.rejects(
      () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
        updateInfo: { ...SAMPLE_MAC_UPDATE_INFO, version },
        fetchFn,
      })),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
  await assert.rejects(
    () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, { trustedKeys: {}, fetchFn })),
    (err) => assertVerificationError(err, 'verification_failed'),
  );
  assert.equal(fetchCalls, 0);

  const repoTrustedKeys = updateSig.loadTrustedUpdateKeys(
    path.resolve(path.dirname(new URL(import.meta.url).pathname), '../update-trusted-keys.json'),
  );
  assert.ok(Object.keys(repoTrustedKeys).length >= 1, 'bootstrapped update-trusted-keys.json must contain at least one trusted Ed25519 key');
});

test('verifyRemoteUpdateManifest enforces HTTPS transport, loopback opt-in, and redirect downgrade blocking', async () => {
  const signer = generateTestSigner();
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');
  const sig = signPayload(payload, signer);
  let fetchCalls = 0;

  const mockFetch = (mUrl, sUrl, overrides = {}) => async (url) => {
    fetchCalls += 1;
    if (String(url) === mUrl) return makeResponse(payload, { url: overrides.manifestRespUrl ?? mUrl });
    if (String(url) === sUrl) return makeResponse(sig, { url: overrides.sigRespUrl ?? sUrl });
    return makeResponse('not found', { status: 404, url: String(url) });
  };

  for (const [base, allowLoopbackHttp] of [
    ['http://example.com', false],
    ['http://127.0.0.1:4567', false],
    ['http://example.com', true],
  ]) {
    const mUrl = `${base}/latest-mac.yml`;
    const sUrl = `${mUrl}.sig`;
    await assert.rejects(
      () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
        manifestUrl: mUrl,
        sigUrl: sUrl,
        allowLoopbackHttp,
        fetchFn: mockFetch(mUrl, sUrl),
      })),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
  assert.equal(fetchCalls, 0);

  for (const host of ['127.0.0.1', 'localhost']) {
    const mUrl = `http://${host}:4567/latest-mac.yml`;
    const sUrl = `${mUrl}.sig`;
    const res = await updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
      manifestUrl: mUrl,
      sigUrl: sUrl,
      allowLoopbackHttp: true,
      fetchFn: mockFetch(mUrl, sUrl),
    }));
    assert.equal(res.keyId, signer.keyId);
    assert.equal(res.manifest.version, '0.3.0');
  }

  for (const redirectOverrides of [
    { manifestRespUrl: 'http://downgraded.example.com/latest-mac.yml' },
    { manifestRespUrl: 'http://127.0.0.1:4567/latest-mac.yml' },
    { sigRespUrl: 'http://downgraded.example.com/latest-mac.yml.sig' },
  ]) {
    await assert.rejects(
      () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
        fetchFn: mockFetch(HTTPS_MANIFEST_URL, HTTPS_SIG_URL, redirectOverrides),
      })),
      (err) => assertVerificationError(err, 'verification_failed'),
    );
  }
});

test('verifyRemoteUpdateManifest classifies missing .sig (404) as verification_failed and transient failures as network_error', async () => {
  const signer = generateTestSigner();
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');

  await assert.rejects(
    () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
      fetchFn: async (url) => (String(url) === HTTPS_MANIFEST_URL
        ? makeResponse(payload, { status: 200, url: HTTPS_MANIFEST_URL })
        : makeResponse('Not Found', { status: 404, url: HTTPS_SIG_URL })),
    })),
    (err) => assertVerificationError(err, 'verification_failed'),
  );

  const networkFetchers = [
    async () => makeResponse('Service Unavailable', { status: 503, url: HTTPS_MANIFEST_URL }),
    async (url) => (String(url) === HTTPS_MANIFEST_URL
      ? makeResponse(payload, { status: 200, url: HTTPS_MANIFEST_URL })
      : makeResponse('Service Unavailable', { status: 503, url: HTTPS_SIG_URL })),
    async () => { throw new TypeError('fetch failed: ECONNREFUSED'); },
    (_url, init) => new Promise((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
    }),
  ];
  for (const fetchFn of networkFetchers) {
    await assert.rejects(
      () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, { timeoutMs: 25, fetchFn })),
      (err) => assertVerificationError(err, 'network_error'),
    );
  }
});

test('verifyRemoteUpdateManifest rejects oversized manifest or signature via streaming reader without Content-Length', async () => {
  const signer = generateTestSigner();
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');

  const oversizedManifest = makeStreamingResponse(32, 65_536, { url: HTTPS_MANIFEST_URL });
  await assert.rejects(
    () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, { fetchFn: async () => oversizedManifest.resp })),
    (err) => assertVerificationError(err, 'verification_failed'),
  );
  assert.equal(oversizedManifest.wasCanceled(), true);
  assert.ok(oversizedManifest.getProduced() < 32);

  const oversizedSig = makeStreamingResponse(8, 4_096, { url: HTTPS_SIG_URL });
  await assert.rejects(
    () => updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
      fetchFn: async (url) => (String(url) === HTTPS_MANIFEST_URL
        ? makeResponse(payload, { url: HTTPS_MANIFEST_URL })
        : oversizedSig.resp),
    })),
    (err) => assertVerificationError(err, 'verification_failed'),
  );
  assert.equal(oversizedSig.wasCanceled(), true);
  assert.ok(oversizedSig.getProduced() < 8);
});

test('verifyRemoteUpdateManifest verifies signed manifest end-to-end against a real loopback HTTP server', async (t) => {
  const signer = generateTestSigner();
  const payload = Buffer.from(SAMPLE_MAC_YAML, 'utf8');
  const sig = signPayload(payload, signer);

  const server = http.createServer((req, res) => {
    if (req.url === '/latest-mac.yml') {
      res.writeHead(200, { 'Content-Type': 'text/yaml; charset=utf-8' });
      res.end(payload);
      return;
    }
    if (req.url === '/latest-mac.yml.sig') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(sig);
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const urls = updateSig.resolveManifestUrls({
    releaseRepo: 's1366560/agi-stack-releases',
    version: '0.3.0',
    platform: 'darwin',
    arch: 'arm64',
    feedBaseUrlOverride: baseUrl,
  });

  const result = await updateSig.verifyRemoteUpdateManifest(remoteOpts(signer, {
    manifestUrl: urls.manifestUrl,
    sigUrl: urls.sigUrl,
    allowLoopbackHttp: true,
  }));
  assert.equal(result.keyId, signer.keyId);
  assert.equal(result.createdAtUtc, '2026-12-22T00:00:00Z');
  assert.equal(result.manifest.version, '0.3.0');
  assert.equal(result.manifest.files.length, 2);
});
