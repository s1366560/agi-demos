import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  DEFAULT_RELEASE_REPO,
  UNIFIED_MANIFEST_NAMES,
  computeEd25519KeyId,
  evaluateReleaseGates,
  evaluateSigningCredentials,
  extractRawPublicKeyFromPkcs8,
  generateEd25519Keypair,
  mergeMacManifests,
  parseManifestYaml,
  serializeManifestYaml,
  signManifestDirectory,
  signPayloadEd25519,
  verifyDetachedEd25519,
  verifyReleaseDirectory,
} from './desktop-update-manifest.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const CLI_PATH = path.join(__dirname, 'desktop-update-manifest.mjs');
const DESKTOP_UPDATE_SIG_JS = path.join(REPO_ROOT, 'apps/desktop/dist/updateSignature.js');

function makeTempDir(t, prefix = 'agistack-manifest-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function sha512B64(bytes) {
  return crypto.createHash('sha512').update(bytes).digest('base64');
}

function makeEphemeralKeypair(t, label = 'Test Signing Key') {
  const keyDir = makeTempDir(t, 'agistack-key-');
  const keyPath = path.join(keyDir, 'release.key');
  const generated = generateEd25519Keypair(keyPath);
  const privateKeyDer = fs.readFileSync(keyPath);
  const trustedKeys = {
    [generated.keyId]: { public_key_ed25519: generated.publicKeyBase64, label },
  };
  return { ...generated, privateKeyDer, pkcs8B64: privateKeyDer.toString('base64'), trustedKeys };
}

function buildSyntheticReleaseDir(t, version = '0.3.0') {
  const dir = makeTempDir(t, 'agistack-rel-');
  const key = makeEphemeralKeypair(t);
  const releaseDate = '2026-12-22T01:02:03.000Z';

  const writeArtifact = (name, seed) => {
    const buf = Buffer.from(`synthetic-${version}-${seed}-${'x'.repeat(256)}`, 'utf8');
    fs.writeFileSync(path.join(dir, name), buf);
    return { url: name, sha512: sha512B64(buf), size: buf.byteLength };
  };
  const writeBlockmap = (installerName, seed) => {
    const buf = Buffer.from(`blockmap-${version}-${seed}`, 'utf8');
    fs.writeFileSync(path.join(dir, `${installerName}.blockmap`), buf);
    return buf.byteLength;
  };

  const macArmZip = writeArtifact(`AGI-Stack-${version}-mac-arm64.zip`, 'mac-arm64-zip');
  macArmZip.blockMapSize = writeBlockmap(macArmZip.url, 'mac-arm64');
  const macX64Zip = writeArtifact(`AGI-Stack-${version}-mac-x64.zip`, 'mac-x64-zip');
  macX64Zip.blockMapSize = writeBlockmap(macX64Zip.url, 'mac-x64');
  writeArtifact(`AGI-Stack-${version}-mac-arm64.dmg`, 'mac-arm64-dmg');
  writeArtifact(`AGI-Stack-${version}-mac-x64.dmg`, 'mac-x64-dmg');

  const winX64 = writeArtifact(`AGI-Stack-Setup-${version}-x64.exe`, 'win-x64');
  winX64.blockMapSize = writeBlockmap(winX64.url, 'win-x64');
  const winArm64 = writeArtifact(`AGI-Stack-Setup-${version}-arm64.exe`, 'win-arm64');
  winArm64.blockMapSize = writeBlockmap(winArm64.url, 'win-arm64');

  const linuxX64 = writeArtifact(`AGI-Stack-${version}-linux-x64.AppImage`, 'linux-x64');
  const linuxArm64 = writeArtifact(`AGI-Stack-${version}-linux-arm64.AppImage`, 'linux-arm64');

  const arm64MacYaml = serializeManifestYaml({
    version,
    files: [macArmZip],
    path: macArmZip.url,
    sha512: macArmZip.sha512,
    releaseDate,
  });
  const x64MacYaml = serializeManifestYaml({
    version,
    files: [macX64Zip],
    path: macX64Zip.url,
    sha512: macX64Zip.sha512,
    releaseDate,
  });

  fs.writeFileSync(
    path.join(dir, 'latest-mac.yml'),
    mergeMacManifests({ arm64Yaml: arm64MacYaml, x64Yaml: x64MacYaml }),
    'utf8',
  );
  fs.writeFileSync(
    path.join(dir, 'latest.yml'),
    serializeManifestYaml({ version, files: [winX64], path: winX64.url, sha512: winX64.sha512, releaseDate }),
    'utf8',
  );
  fs.writeFileSync(
    path.join(dir, 'latest-arm64.yml'),
    serializeManifestYaml({ version, files: [winArm64], path: winArm64.url, sha512: winArm64.sha512, releaseDate }),
    'utf8',
  );
  fs.writeFileSync(
    path.join(dir, 'latest-linux.yml'),
    serializeManifestYaml({ version, files: [linuxX64], path: linuxX64.url, sha512: linuxX64.sha512, releaseDate }),
    'utf8',
  );
  fs.writeFileSync(
    path.join(dir, 'latest-linux-arm64.yml'),
    serializeManifestYaml({
      version,
      files: [linuxArm64],
      path: linuxArm64.url,
      sha512: linuxArm64.sha512,
      releaseDate,
    }),
    'utf8',
  );

  const signed = signManifestDirectory({ dir, privateKeyDer: key.privateKeyDer });
  assert.equal(signed.length, 5);
  return { dir, key, version, arm64MacYaml, x64MacYaml, macArmZip, macX64Zip };
}

test('exports canonical release repo and unified 5 manifest filenames', () => {
  assert.equal(DEFAULT_RELEASE_REPO, 's1366560/agi-stack-releases');
  assert.deepEqual([...UNIFIED_MANIFEST_NAMES], [
    'latest-mac.yml',
    'latest.yml',
    'latest-arm64.yml',
    'latest-linux.yml',
    'latest-linux-arm64.yml',
  ]);
});

test('generateEd25519Keypair creates 0o600 PKCS#8 DER file, derives keyId + pubkey, and refuses overwrite', (t) => {
  const tmp = makeTempDir(t);
  const keyPath = path.join(tmp, 'keys', 'desktop-release.pkcs8');

  const res = generateEd25519Keypair(keyPath);
  assert.equal(res.privateKeyPath, path.resolve(keyPath));
  assert.match(res.keyId, /^[0-9a-f]{32}$/);

  const der = fs.readFileSync(keyPath);
  const rawPub = extractRawPublicKeyFromPkcs8(der);
  assert.equal(rawPub.byteLength, 32);
  assert.equal(rawPub.toString('base64'), res.publicKeyBase64);
  assert.equal(computeEd25519KeyId(rawPub), res.keyId);

  if (process.platform !== 'win32') {
    const mode = fs.statSync(keyPath).mode & 0o777;
    assert.equal(mode, 0o600, `expected 0o600 private key mode, got 0o${mode.toString(8)}`);
  }

  assert.throws(() => generateEd25519Keypair(keyPath), /exists|overwrite/i);
});

test('parseManifestYaml and serializeManifestYaml round-trip cleanly and reject malformed YAML', () => {
  const input = {
    version: '0.3.0',
    files: [
      { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'AAAArm64Hash==', size: 123456789, blockMapSize: 4096 },
      { url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'BBBX64Hash==', size: 124567890, blockMapSize: 4100 },
    ],
    path: 'AGI-Stack-0.3.0-mac-arm64.zip',
    sha512: 'AAAArm64Hash==',
    releaseDate: '2026-12-22T00:00:00.000Z',
  };
  const yaml = serializeManifestYaml(input);
  assert.deepEqual(parseManifestYaml(yaml), input);

  assert.throws(() => parseManifestYaml('version: 0.3.0\nfiles:\n\t- url: a.zip\n\t  sha512: x'), /tab/i);
  assert.throws(() => parseManifestYaml('version: 0.3.0\nfiles:\n  - url: a.zip\n    sha512: x\n  - url: a.zip\n    sha512: y'), /duplicate/i);
  assert.throws(() => parseManifestYaml('version: 0.3.0\n'), /files/i);
});

test('mergeMacManifests merges arm64 and x64 zips cleanly and rejects dmg, mismatch, duplicates, or missing arch', () => {
  const arm64Yaml = serializeManifestYaml({
    version: '0.3.0',
    files: [{ url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'ArmHash==', size: 1000, blockMapSize: 120 }],
    path: 'AGI-Stack-0.3.0-mac-arm64.zip',
    sha512: 'ArmHash==',
    releaseDate: '2026-12-22T01:00:00.000Z',
  });
  const x64Yaml = serializeManifestYaml({
    version: '0.3.0',
    files: [{ url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'X64Hash==', size: 2000, blockMapSize: 140 }],
    path: 'AGI-Stack-0.3.0-mac-x64.zip',
    sha512: 'X64Hash==',
    releaseDate: '2026-12-22T02:00:00.000Z',
  });

  const merged = mergeMacManifests({ arm64Yaml, x64Yaml });
  const parsed = parseManifestYaml(merged);
  assert.equal(parsed.version, '0.3.0');
  assert.equal(parsed.path, 'AGI-Stack-0.3.0-mac-arm64.zip');
  assert.equal(parsed.sha512, 'ArmHash==');
  assert.equal(parsed.releaseDate, '2026-12-22T02:00:00.000Z');
  assert.deepEqual(parsed.files, [
    { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'ArmHash==', size: 1000, blockMapSize: 120 },
    { url: 'AGI-Stack-0.3.0-mac-x64.zip', sha512: 'X64Hash==', size: 2000, blockMapSize: 140 },
  ]);

  // Rejects missing arch input.
  assert.throws(() => mergeMacManifests({ arm64Yaml: '', x64Yaml }), /arm64/i);
  assert.throws(() => mergeMacManifests({ arm64Yaml, x64Yaml: '' }), /x64/i);

  // Rejects version mismatch.
  const wrongVerX64 = x64Yaml.replace('version: 0.3.0', 'version: 0.3.1');
  assert.throws(() => mergeMacManifests({ arm64Yaml, x64Yaml: wrongVerX64 }), /version mismatch/i);

  // Rejects .dmg entries in files[] or path.
  const dmgArm64 = serializeManifestYaml({
    version: '0.3.0',
    files: [
      { url: 'AGI-Stack-0.3.0-mac-arm64.zip', sha512: 'ArmHash==', size: 1000 },
      { url: 'AGI-Stack-0.3.0-mac-arm64.dmg', sha512: 'DmgHash==', size: 1500 },
    ],
    path: 'AGI-Stack-0.3.0-mac-arm64.zip',
    sha512: 'ArmHash==',
  });
  assert.throws(() => mergeMacManifests({ arm64Yaml: dmgArm64, x64Yaml }), /\.dmg/i);

  // Rejects duplicate URLs / wrong arch in x64 slot.
  assert.throws(() => mergeMacManifests({ arm64Yaml, x64Yaml: arm64Yaml }), /arm64|duplicate/i);
});

test('signPayloadEd25519 produces canonical JCS envelope verified by both script and apps/desktop/dist/updateSignature.js', (t) => {
  const { dir, key, macArmZip, macX64Zip } = buildSyntheticReleaseDir(t, '0.3.0');
  const manifestPath = path.join(dir, 'latest-mac.yml');
  const manifestBytes = fs.readFileSync(manifestPath);
  const sigText = signPayloadEd25519(manifestBytes, key.privateKeyDer, '2026-12-22T03:00:00Z');

  // Verify exact canonical alphabetical key order and compact JSON.
  const parsedEnv = JSON.parse(sigText);
  assert.deepEqual(Object.keys(parsedEnv), ['created_at_utc', 'key_id', 'public_key_ed25519', 'signature']);
  assert.equal(sigText, JSON.stringify(parsedEnv));

  const localRes = verifyDetachedEd25519(manifestBytes, sigText, key.trustedKeys);
  assert.deepEqual(localRes, { keyId: key.keyId, createdAtUtc: '2026-12-22T03:00:00Z' });

  // Mutated payload fails verification.
  const mutated = Buffer.from(manifestBytes);
  mutated[0] ^= 0x01;
  assert.throws(() => verifyDetachedEd25519(mutated, sigText, key.trustedKeys), /signature/i);

  // Cross-compatibility with compiled Electron verifier (skipped only if desktop dist not built, e.g. Rust-only CI).
  if (!fs.existsSync(DESKTOP_UPDATE_SIG_JS)) {
    t.skip('apps/desktop/dist/updateSignature.js not built in this environment');
    return;
  }
  const require = createRequire(import.meta.url);
  const desktopSig = require(DESKTOP_UPDATE_SIG_JS);
  const verified = desktopSig.verifyDetachedEd25519(manifestBytes, sigText, key.trustedKeys);
  assert.deepEqual(verified, { keyId: key.keyId, createdAtUtc: '2026-12-22T03:00:00Z' });
  const parsedByDesktop = desktopSig.parseUpdateManifestYaml(manifestBytes.toString('utf8'));
  const updateInfo = {
    version: '0.3.0',
    path: macArmZip.url,
    sha512: macArmZip.sha512,
    files: [
      { url: macArmZip.url, sha512: macArmZip.sha512, size: macArmZip.size },
      { url: macX64Zip.url, sha512: macX64Zip.sha512, size: macX64Zip.size },
    ],
  };
  desktopSig.assertManifestMatchesUpdateInfo(parsedByDesktop, updateInfo, 'darwin', 'arm64');
  desktopSig.assertManifestMatchesUpdateInfo(parsedByDesktop, updateInfo, 'darwin', 'x64');
});

test('Review Focus #4: verifyReleaseDirectory passes complete 6-arch stable & beta dirs and catches missing or 1-byte mutated files', (t) => {
  // Stable complete 6-arch release passes.
  const stable = buildSyntheticReleaseDir(t, '0.3.0');
  const ok = verifyReleaseDirectory({
    dir: stable.dir,
    trustedKeys: stable.key.trustedKeys,
    expectedVersion: '0.3.0',
    requireAllArches: true,
  });
  assert.equal(ok.ok, true);
  assert.equal(ok.verifiedManifests.length, 5);

  // Beta release with same unified 5 manifests passes.
  const beta = buildSyntheticReleaseDir(t, '0.3.0-beta.1');
  const betaOk = verifyReleaseDirectory({
    dir: beta.dir,
    trustedKeys: beta.key.trustedKeys,
    expectedVersion: '0.3.0-beta.1',
    requireAllArches: true,
  });
  assert.equal(betaOk.ok, true);

  // Removing ANY required blockmap, sig, manifest, dmg, or installer must fail.
  const criticalFiles = [
    'AGI-Stack-Setup-0.3.0-x64.exe.blockmap',
    'AGI-Stack-Setup-0.3.0-arm64.exe.blockmap',
    'AGI-Stack-0.3.0-mac-arm64.zip.blockmap',
    'AGI-Stack-0.3.0-mac-x64.zip.blockmap',
    'AGI-Stack-0.3.0-mac-arm64.dmg',
    'AGI-Stack-0.3.0-mac-x64.dmg',
    'latest-mac.yml.sig',
    'latest-arm64.yml.sig',
    'latest-arm64.yml',
    'AGI-Stack-Setup-0.3.0-x64.exe',
    'AGI-Stack-Setup-0.3.0-arm64.exe',
    'AGI-Stack-0.3.0-mac-arm64.zip',
    'AGI-Stack-0.3.0-mac-x64.zip',
    'AGI-Stack-0.3.0-linux-x64.AppImage',
    'AGI-Stack-0.3.0-linux-arm64.AppImage',
  ];
  for (const relFile of criticalFiles) {
    const full = path.join(stable.dir, relFile);
    const backup = fs.readFileSync(full);
    fs.rmSync(full);
    try {
      assert.throws(
        () =>
          verifyReleaseDirectory({
            dir: stable.dir,
            trustedKeys: stable.key.trustedKeys,
            expectedVersion: '0.3.0',
            requireAllArches: true,
          }),
        new RegExp(relFile.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'i'),
        `verifyReleaseDirectory must fail when ${relFile} is missing`,
      );
    } finally {
      fs.writeFileSync(full, backup);
    }
  }

  // Mutating 1 byte of an installer (same byte length!) fails SHA-512 verification.
  const exePath = path.join(stable.dir, 'AGI-Stack-Setup-0.3.0-arm64.exe');
  const origExe = fs.readFileSync(exePath);
  const tamperedExe = Buffer.from(origExe);
  tamperedExe[tamperedExe.length - 1] ^= 0xff;
  fs.writeFileSync(exePath, tamperedExe);
  try {
    assert.throws(
      () =>
        verifyReleaseDirectory({
          dir: stable.dir,
          trustedKeys: stable.key.trustedKeys,
          expectedVersion: '0.3.0',
        }),
      /sha-?512|hash|checksum/i,
    );
  } finally {
    fs.writeFileSync(exePath, origExe);
  }

  // Mutating .blockmap size fails blockMapSize check.
  const bmPath = path.join(stable.dir, 'AGI-Stack-0.3.0-mac-arm64.zip.blockmap');
  const origBm = fs.readFileSync(bmPath);
  fs.writeFileSync(bmPath, origBm.subarray(0, origBm.length - 1));
  try {
    assert.throws(
      () => verifyReleaseDirectory({ dir: stable.dir, trustedKeys: stable.key.trustedKeys, expectedVersion: '0.3.0' }),
      /blockMapSize/i,
    );
  } finally {
    fs.writeFileSync(bmPath, origBm);
  }

  // Stray non-canonical manifests (unmerged latest-mac-arm64.yml, beta.yml, beta-mac.yml, alpha.yaml) fail verification.
  for (const strayName of ['latest-mac-arm64.yml', 'beta.yml', 'beta-mac.yml', 'alpha.yaml']) {
    const strayPath = path.join(stable.dir, strayName);
    fs.writeFileSync(strayPath, stable.arm64MacYaml, 'utf8');
    try {
      assert.throws(
        () => verifyReleaseDirectory({ dir: stable.dir, trustedKeys: stable.key.trustedKeys, expectedVersion: '0.3.0' }),
        /non-canonical/i,
        `verifyReleaseDirectory must reject stray manifest ${strayName}`,
      );
    } finally {
      fs.rmSync(strayPath, { force: true });
    }
  }

  // Trust-store schema parity: verifyReleaseDirectory and verifyDetachedEd25519 reject unknown fields or non-string label.
  const trustedWithExtraField = {
    [stable.key.keyId]: { public_key_ed25519: stable.key.publicKeyBase64, label: 'Ok', note: 'extra-field' },
  };
  const trustedWithBadLabel = {
    [stable.key.keyId]: { public_key_ed25519: stable.key.publicKeyBase64, label: 123 },
  };
  const macBytes = fs.readFileSync(path.join(stable.dir, 'latest-mac.yml'));
  const macSig = fs.readFileSync(path.join(stable.dir, 'latest-mac.yml.sig'), 'utf8');
  for (const badStore of [trustedWithExtraField, trustedWithBadLabel]) {
    assert.throws(() => verifyDetachedEd25519(macBytes, macSig, badStore), /malformed trustedKeys/i);
    assert.throws(
      () => verifyReleaseDirectory({ dir: stable.dir, trustedKeys: badStore, expectedVersion: '0.3.0' }),
      /malformed trustedKeys/i,
    );
  }

  // Mutating 1 byte of a manifest after signing fails Ed25519 signature verification.
  const macManifestPath = path.join(stable.dir, 'latest-mac.yml');
  const origManifest = fs.readFileSync(macManifestPath);
  fs.writeFileSync(macManifestPath, Buffer.concat([origManifest, Buffer.from(' ')]));
  try {
    assert.throws(
      () =>
        verifyReleaseDirectory({
          dir: stable.dir,
          trustedKeys: stable.key.trustedKeys,
          expectedVersion: '0.3.0',
        }),
      /signature/i,
    );
  } finally {
    fs.writeFileSync(macManifestPath, origManifest);
  }

  // requireAllArches=false allows single-manifest subset directory.
  const subset = makeTempDir(t, 'agistack-subset-');
  for (const f of ['AGI-Stack-0.3.0-linux-x64.AppImage', 'latest-linux.yml', 'latest-linux.yml.sig']) {
    fs.copyFileSync(path.join(stable.dir, f), path.join(subset, f));
  }
  const subOk = verifyReleaseDirectory({
    dir: subset,
    trustedKeys: stable.key.trustedKeys,
    expectedVersion: '0.3.0',
    requireAllArches: false,
  });
  assert.equal(subOk.trustDomain, 'ed25519-update-manifest');
  assert.equal(subOk.osSecurityPolicyChecked, false);
  assert.deepEqual(subOk.verifiedManifests, ['latest-linux.yml']);
});

test('Review Focus #4: evaluateReleaseGates enforces all-or-nothing OS signing, bootstrap trust gate, key match, and version/channel rules', (t) => {
  const keyA = makeEphemeralKeypair(t, 'Key A');
  const keyB = makeEphemeralKeypair(t, 'Key B');

  const validReal = {
    tagOrVersion: 'desktop-v0.3.0',
    packageVersion: '0.3.0',
    releaseRepo: DEFAULT_RELEASE_REPO,
    channel: '',
    dryRun: false,
    hasAppleSigning: true,
    hasWindowsSigning: true,
    requireOsSigning: true,
    trustedKeys: keyA.trustedKeys,
    signingKeyPkcs8B64: keyA.pkcs8B64,
    hasReleaseToken: true,
  };
  const passRes = evaluateReleaseGates(validReal);
  assert.equal(passRes.ok, true, `unexpected errors: ${passRes.errors.join('; ')}`);
  assert.equal(passRes.version, '0.3.0');
  assert.equal(passRes.channel, 'stable');
  assert.equal(passRes.osSigned, true);
  assert.equal(passRes.manifestTrust.trustDomain, 'ed25519-update-manifest');
  assert.equal(passRes.manifestTrust.signingKeyId, keyA.keyId);
  assert.equal(passRes.osTrust.trustDomain, 'os-artifact-code-signing');
  assert.equal(passRes.osTrust.normalOsSecurityReady, true);
  assert.equal(passRes.osTrust.macosSigningMode, 'developer-id-notarized');
  assert.equal(passRes.osTrust.windowsSigningMode, 'authenticode');
  assert.deepEqual(passRes.osTrust.blockers, []);
  assert.equal(passRes.releaseOwner, 's1366560');
  assert.equal(passRes.releaseRepoName, 'agi-stack-releases');
  assert.deepEqual(passRes.errors, []);

  // Unsigned beta dry-run separates manifestTrust from blocked osTrust with explicit credential blockers.
  const unsignedBeta = evaluateReleaseGates({
    ...validReal,
    tagOrVersion: 'desktop-v0.3.0-beta.1',
    packageVersion: '0.3.0-beta.1',
    hasAppleSigning: false,
    hasWindowsSigning: false,
    requireOsSigning: false,
    dryRun: false,
  });
  assert.equal(unsignedBeta.ok, true);
  assert.equal(unsignedBeta.manifestTrust.ed25519Required, true);
  assert.equal(unsignedBeta.osTrust.osSigned, false);
  assert.equal(unsignedBeta.osTrust.normalOsSecurityReady, false);
  assert.equal(unsignedBeta.osTrust.macosSigningMode, 'ad-hoc');
  assert.equal(unsignedBeta.osTrust.windowsSigningMode, 'unsigned');
  assert.equal(unsignedBeta.osTrust.blockers.length, 2);
  assert.ok(unsignedBeta.osTrust.blockers.some((b) => /APPLE_CERT_B64/.test(b) && /APPLE_API_KEY_B64/.test(b) && !/APPLE_ID\b/.test(b)));
  assert.ok(unsignedBeta.osTrust.blockers.some((b) => /AZURE_ARTIFACT_SIGNING_ENDPOINT/.test(b) && /DESKTOP_WINDOWS_PUBLISHER_NAME/.test(b) && /AZURE_TENANT_ID/.test(b) && !/WIN_CSC_CERT_B64/.test(b)));

  // Infers beta channel for prerelease semver.
  const betaRes = evaluateReleaseGates({
    ...validReal,
    tagOrVersion: 'desktop-v0.3.0-beta.1',
    packageVersion: '0.3.0-beta.1',
  });
  assert.equal(betaRes.ok, true);
  assert.equal(betaRes.channel, 'beta');
  assert.equal(betaRes.version, '0.3.0-beta.1');

  // Rejects mixed OS signing on BOTH dryRun=false and dryRun=true.
  for (const dryRun of [false, true]) {
    for (const [hasAppleSigning, hasWindowsSigning] of [
      [true, false],
      [false, true],
    ]) {
      const mixed = evaluateReleaseGates({
        ...validReal,
        dryRun,
        hasAppleSigning,
        hasWindowsSigning,
        requireOsSigning: false,
      });
      assert.equal(mixed.ok, false, `mixed OS signing must fail (dryRun=${dryRun}, apple=${hasAppleSigning}, win=${hasWindowsSigning})`);
      assert.ok(mixed.errors.some((e) => /mixed os signing/i.test(e)));
    }
  }

  // Rejects empty trustedKeys={} on dryRun=false, allows on dryRun=true without signing key or release token.
  const emptyTrustedReal = evaluateReleaseGates({ ...validReal, trustedKeys: {} });
  assert.equal(emptyTrustedReal.ok, false);
  assert.ok(emptyTrustedReal.errors.some((e) => /trusted/i.test(e)));

  const emptyTrustedDryRun = evaluateReleaseGates({
    tagOrVersion: 'desktop-v0.3.0',
    packageVersion: '0.3.0',
    releaseRepo: DEFAULT_RELEASE_REPO,
    channel: '',
    dryRun: true,
    hasAppleSigning: false,
    hasWindowsSigning: false,
    requireOsSigning: true,
    trustedKeys: {},
    signingKeyPkcs8B64: '',
    hasReleaseToken: false,
  });
  assert.equal(emptyTrustedDryRun.ok, true, `dryRun empty trustedKeys should pass: ${emptyTrustedDryRun.errors.join('; ')}`);
  assert.equal(emptyTrustedDryRun.osSigned, false);

  // Truthy string dryRun='false' must NEVER bypass non-dry-run release gates.
  const stringDryRun = evaluateReleaseGates({
    ...validReal,
    dryRun: 'false',
    trustedKeys: {},
    signingKeyPkcs8B64: '',
    hasReleaseToken: false,
  });
  assert.equal(stringDryRun.ok, false);
  assert.ok(stringDryRun.errors.some((e) => /empty|bootstrap/i.test(e)));

  // Rejects trustedKeys entries with unknown fields or non-string label (parity with loadTrustedUpdateKeys).
  const extraFieldGate = evaluateReleaseGates({
    ...validReal,
    trustedKeys: {
      [keyA.keyId]: { public_key_ed25519: keyA.publicKeyBase64, label: 'Key A', created_at: '2026-12-22T00:00:00Z' },
    },
  });
  assert.equal(extraFieldGate.ok, false);
  assert.ok(extraFieldGate.errors.some((e) => /malformed trustedKeys/i.test(e)));

  const nonStringLabelGate = evaluateReleaseGates({
    ...validReal,
    trustedKeys: {
      [keyA.keyId]: { public_key_ed25519: keyA.publicKeyBase64, label: 42 },
    },
  });
  assert.equal(nonStringLabelGate.ok, false);
  assert.ok(nonStringLabelGate.errors.some((e) => /malformed trustedKeys/i.test(e)));

  // Rejects signing key whose public key is NOT in trustedKeys on dryRun=false.
  const mismatchedKey = evaluateReleaseGates({
    ...validReal,
    trustedKeys: keyA.trustedKeys,
    signingKeyPkcs8B64: keyB.pkcs8B64,
  });
  assert.equal(mismatchedKey.ok, false);
  assert.ok(mismatchedKey.errors.some((e) => /not.*trusted|not registered|mismatch/i.test(e)));

  // Rejects osSigned=false when requireOsSigning=true and dryRun=false.
  const unsignedRequired = evaluateReleaseGates({
    ...validReal,
    hasAppleSigning: false,
    hasWindowsSigning: false,
    requireOsSigning: true,
    dryRun: false,
  });
  assert.equal(unsignedRequired.ok, false);
  assert.ok(unsignedRequired.errors.some((e) => /os signing/i.test(e)));

  // Rejects desktop-v0.4.0 when packageVersion is 0.3.0.
  const versionMismatch = evaluateReleaseGates({
    ...validReal,
    tagOrVersion: 'desktop-v0.4.0',
    packageVersion: '0.3.0',
  });
  assert.equal(versionMismatch.ok, false);
  assert.ok(versionMismatch.errors.some((e) => /version mismatch/i.test(e)));

  // Rejects missing release token on dryRun=false.
  const missingToken = evaluateReleaseGates({ ...validReal, hasReleaseToken: false });
  assert.equal(missingToken.ok, false);
  assert.ok(missingToken.errors.some((e) => /token/i.test(e)));
});

test('CLI subcommands keygen, merge-mac, sign, verify, and check-release-gates work end-to-end', (t) => {
  const work = makeTempDir(t, 'agistack-cli-');
  const keyFile = path.join(work, 'release.pkcs8');

  const keygenOut = execFileSync(process.execPath, [CLI_PATH, 'keygen', '--out', keyFile], { encoding: 'utf8' });
  const trustedJson = JSON.parse(keygenOut);
  const keyIds = Object.keys(trustedJson);
  assert.equal(keyIds.length, 1);
  assert.match(keyIds[0], /^[0-9a-f]{32}$/);
  const trustedFile = path.join(work, 'update-trusted-keys.json');
  fs.writeFileSync(trustedFile, `${JSON.stringify(trustedJson, null, 2)}\n`, 'utf8');

  // Test merge-mac via --inputs <dir>.
  const release = buildSyntheticReleaseDir(t, '0.3.0');
  const inputsDir = makeTempDir(t, 'agistack-mac-in-');
  fs.writeFileSync(path.join(inputsDir, 'latest-mac-arm64.yml'), release.arm64MacYaml, 'utf8');
  fs.writeFileSync(path.join(inputsDir, 'latest-mac-x64.yml'), release.x64MacYaml, 'utf8');
  const mergedOut = path.join(release.dir, 'latest-mac.yml');
  execFileSync(process.execPath, [CLI_PATH, 'merge-mac', '--inputs', inputsDir, '--out', mergedOut], {
    encoding: 'utf8',
  });

  // Re-sign release dir with CLI key and verify via CLI.
  execFileSync(process.execPath, [CLI_PATH, 'sign', '--dir', release.dir, '--key', keyFile], { encoding: 'utf8' });
  const verifyOut = execFileSync(
    process.execPath,
    [CLI_PATH, 'verify', '--dir', release.dir, '--trusted-keys', trustedFile, '--version', '0.3.0', '--require-all-arches'],
    { encoding: 'utf8' },
  );
  assert.equal(JSON.parse(verifyOut).ok, true);

  // check-release-gates CLI passes with env key and fails cleanly on empty trusted keys with dry-run=false.
  const pkgPath = path.join(work, 'package.json');
  fs.writeFileSync(pkgPath, JSON.stringify({ name: '@agistack/desktop', version: '0.3.0' }), 'utf8');
  const keyB64 = fs.readFileSync(keyFile).toString('base64');
  const gateOut = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'check-release-gates',
      '--tag',
      'desktop-v0.3.0',
      '--package-json',
      pkgPath,
      '--trusted-keys',
      trustedFile,
      '--release-repo',
      DEFAULT_RELEASE_REPO,
      '--dry-run',
      'false',
      '--has-apple-signing',
      'true',
      '--has-windows-signing',
      'true',
      '--require-os-signing',
      'true',
      '--has-release-token',
      'true',
    ],
    { encoding: 'utf8', env: { ...process.env, DESKTOP_UPDATE_SIGNING_KEY_B64: keyB64 } },
  );
  const gateJson = JSON.parse(gateOut);
  assert.equal(gateJson.ok, true);
  assert.equal(gateOut.includes(keyB64), false, 'CLI output must never leak signing key secret');

  // Empty trusted keys on dry-run=false exits non-zero from check-release-gates CLI.
  const emptyTrusted = path.join(work, 'empty-keys.json');
  fs.writeFileSync(emptyTrusted, '{}\n', 'utf8');
  assert.throws(
    () =>
      execFileSync(
        process.execPath,
        [
          CLI_PATH,
          'check-release-gates',
          '--tag',
          'desktop-v0.3.0',
          '--package-json',
          pkgPath,
          '--trusted-keys',
          emptyTrusted,
          '--dry-run',
          'false',
          '--has-release-token',
          'true',
        ],
        { encoding: 'utf8', stdio: 'pipe', env: { ...process.env, DESKTOP_UPDATE_SIGNING_KEY_B64: keyB64 } },
      ),
    (err) => err && err.status === 1 && /empty|bootstrap/i.test(String(err.stderr)),
  );

  // merge-mac also supports explicit --arm64 and --x64 file flags.
  const explicitMerged = path.join(work, 'explicit-latest-mac.yml');
  execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'merge-mac',
      '--arm64',
      path.join(inputsDir, 'latest-mac-arm64.yml'),
      '--x64',
      path.join(inputsDir, 'latest-mac-x64.yml'),
      '--out',
      explicitMerged,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(parseManifestYaml(fs.readFileSync(explicitMerged, 'utf8')).files.length, 2);
});

test('evaluateSigningCredentials enforces fail-closed Apple & Azure matrices and CLI check-signing-creds', () => {
  const fullApple = { appleCertPresent: true, appleCertPasswordPresent: true, appleApiKeyB64Present: true, appleApiKeyIdPresent: true, appleApiIssuerPresent: true };
  const fullAzure = { azureTenantIdPresent: true, azureClientIdPresent: true, azureEndpoint: 'https://eus.codesigning.azure.net/', azureAccount: 'acct', azureCertProfile: 'prof', windowsPublisherName: 'CN=AGI Stack Inc.' };

  assert.deepEqual(evaluateSigningCredentials({}), { ok: true, hasAppleSigning: false, hasWindowsSigning: false, azureAuthMode: 'none', errors: [] });
  assert.deepEqual(evaluateSigningCredentials({ ...fullApple, ...fullAzure, azureClientSecretPresent: false }), { ok: true, hasAppleSigning: true, hasWindowsSigning: true, azureAuthMode: 'oidc', errors: [] });
  assert.deepEqual(evaluateSigningCredentials({ ...fullApple, appleApiKeyB64Present: false, appleApiKeyRawPresent: true, appleApiKeyRawIsPem: true, ...fullAzure, azureClientSecretPresent: true }), { ok: true, hasAppleSigning: true, hasWindowsSigning: true, azureAuthMode: 'client_secret', errors: [] });

  const appleBad = [
    [{ ...fullApple, appleCertPresent: false }, /APPLE_CERT_B64/],
    [{ ...fullApple, appleCertPasswordPresent: false }, /APPLE_CERT_PASSWORD/],
    [{ ...fullApple, appleApiIssuerPresent: false }, /APPLE_API_ISSUER/],
    [{ ...fullApple, appleApiKeyIdPresent: false }, /APPLE_API_KEY_ID/],
    [{ appleApiKeyB64Present: true, appleApiKeyIdPresent: true, appleApiIssuerPresent: true }, /APPLE_CERT_B64/],
    [{ ...fullApple, appleApiKeyB64Present: false, appleApiKeyRawPresent: true, appleApiKeyRawIsPem: false }, /PEM|-----BEGIN/i],
    [{ appleCertPresent: true, appleCertPasswordPresent: true, appleApiKeyIdPresent: true, appleApiIssuerPresent: true }, /APPLE_API_KEY_B64/],
  ];
  for (const [cfg, re] of appleBad) {
    const r = evaluateSigningCredentials(cfg);
    assert.equal(r.ok, false);
    assert.equal(r.hasAppleSigning, false);
    assert.ok(r.errors.some((e) => re.test(e)), `expected ${re} in ${JSON.stringify(r.errors)}`);
  }

  const azureBad = [
    [{ ...fullAzure, azureTenantIdPresent: false }, /AZURE_TENANT_ID/],
    [{ ...fullAzure, azureClientIdPresent: false }, /AZURE_CLIENT_ID/],
    [{ ...fullAzure, azureAccount: '' }, /AZURE_ARTIFACT_SIGNING_ACCOUNT/],
    [{ ...fullAzure, azureCertProfile: '' }, /AZURE_ARTIFACT_SIGNING_CERT_PROFILE/],
    [{ ...fullAzure, windowsPublisherName: ' | ' }, /DESKTOP_WINDOWS_PUBLISHER_NAME/],
    [{ ...fullAzure, azureEndpoint: 'http://eus.codesigning.azure.net' }, /endpoint/i],
    [{ ...fullAzure, azureEndpoint: 'https://example.com' }, /endpoint/i],
    [{ azureClientSecretPresent: true }, /AZURE_TENANT_ID/],
  ];
  for (const [cfg, re] of azureBad) {
    const r = evaluateSigningCredentials(cfg);
    assert.equal(r.ok, false);
    assert.equal(r.hasWindowsSigning, false);
    assert.ok(r.errors.some((e) => re.test(e)), `expected ${re} in ${JSON.stringify(r.errors)}`);
  }

  const okCli = execFileSync(
    process.execPath,
    [CLI_PATH, 'check-signing-creds', '--apple-cert-present', 'true', '--apple-cert-password-present', 'true', '--apple-api-key-b64-present', 'true', '--apple-api-key-id-present', 'true', '--apple-api-issuer-present', 'true', '--azure-tenant-id-present', 'true', '--azure-client-id-present', 'true', '--azure-client-secret-present', 'false'],
    { encoding: 'utf8', env: { ...process.env, AZURE_ARTIFACT_SIGNING_ENDPOINT: fullAzure.azureEndpoint, AZURE_ARTIFACT_SIGNING_ACCOUNT: 'acct', AZURE_ARTIFACT_SIGNING_CERT_PROFILE: 'prof', DESKTOP_WINDOWS_PUBLISHER_NAME: fullAzure.windowsPublisherName } },
  );
  assert.deepEqual(JSON.parse(okCli), { ok: true, hasAppleSigning: true, hasWindowsSigning: true, azureAuthMode: 'oidc', errors: [] });

  assert.throws(
    () => execFileSync(process.execPath, [CLI_PATH, 'check-signing-creds', '--azure-client-secret-present', 'true', '--azure-endpoint', 'http://bad.example'], { encoding: 'utf8', stdio: 'pipe', env: { ...process.env, AZURE_ARTIFACT_SIGNING_ENDPOINT: '', AZURE_ARTIFACT_SIGNING_ACCOUNT: '', AZURE_ARTIFACT_SIGNING_CERT_PROFILE: '', DESKTOP_WINDOWS_PUBLISHER_NAME: '' } }),
    (err) => err?.status === 1 && JSON.parse(String(err.stdout)).ok === false && /AZURE_TENANT_ID/.test(String(err.stderr)),
  );

  // check-release-gates fails closed on partial env creds only for omitted --has-*-signing flags.
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-gate-env-'));
  try {
    const pkgPath = path.join(tmpDir, 'package.json'), keysPath = path.join(tmpDir, 'keys.json');
    fs.writeFileSync(pkgPath, '{"version":"0.3.0"}');
    fs.writeFileSync(keysPath, '{}');
    const cleanEnv = { ...process.env, APPLE_CERT_B64: '', APPLE_CERT_PASSWORD: '', APPLE_API_KEY_B64: '', APPLE_API_KEY: '', APPLE_API_KEY_ID: '', APPLE_API_ISSUER: '', AZURE_TENANT_ID: '', AZURE_CLIENT_ID: '', AZURE_CLIENT_SECRET: '', AZURE_SUBSCRIPTION_ID: '', AZURE_ARTIFACT_SIGNING_ENDPOINT: '', AZURE_ARTIFACT_SIGNING_ACCOUNT: '', AZURE_ARTIFACT_SIGNING_CERT_PROFILE: '', DESKTOP_WINDOWS_PUBLISHER_NAME: '' };
    const baseArgs = [CLI_PATH, 'check-release-gates', '--tag', 'desktop-v0.3.0', '--package-json', pkgPath, '--trusted-keys', keysPath, '--dry-run', 'true', '--require-os-signing', 'false'];
    assert.throws(
      () => execFileSync(process.execPath, baseArgs, { encoding: 'utf8', stdio: 'pipe', env: { ...cleanEnv, APPLE_CERT_B64: 'x' } }),
      (err) => err?.status === 1 && JSON.parse(String(err.stdout)).ok === false && /APPLE_CERT_PASSWORD/.test(String(err.stderr)),
    );
    assert.throws(
      () => execFileSync(process.execPath, [...baseArgs, '--has-apple-signing', 'false'], { encoding: 'utf8', stdio: 'pipe', env: { ...cleanEnv, APPLE_CERT_B64: 'x', AZURE_CLIENT_SECRET: 's' } }),
      (err) => err?.status === 1 && /AZURE_TENANT_ID/.test(String(err.stderr)) && !/APPLE_CERT_PASSWORD/.test(String(err.stderr)),
    );
    const explicitOk = execFileSync(process.execPath, [...baseArgs, '--has-apple-signing', 'false', '--has-windows-signing', 'false'], { encoding: 'utf8', env: { ...cleanEnv, APPLE_CERT_B64: 'x', AZURE_CLIENT_SECRET: 's' } });
    assert.equal(JSON.parse(explicitOk).ok, true);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
