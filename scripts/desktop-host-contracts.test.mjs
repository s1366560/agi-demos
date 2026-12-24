import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  DEFAULT_RELEASE_REPO,
  UNIFIED_MANIFEST_NAMES,
  computeEd25519KeyId,
  evaluateReleaseGates,
  extractRawPublicKeyFromPkcs8,
  mergeMacManifests,
  serializeManifestYaml,
  signManifestDirectory,
  signPayloadEd25519,
  verifyReleaseDirectory,
} from './desktop-update-manifest.mjs';
import {
  DESKTOP_REQUIRED_PLATFORMS,
  EXPECTED_STAGED_RELEASE_FILES,
  HOST_CONTRACTS_FILENAME,
  HOST_CONTRACTS_SIG_FILENAME,
  SHA256SUMS_FILENAME,
  expectedArtifactsForPlatform,
  expectedReleaseAssetNames,
  mergePlatformHostContracts,
  resolveCanonicalOsArch,
  validatePlatformHostExport,
  verifyDirectorySha256Sums,
  verifyHostContractsRelease,
  verifyNoSameVersionDrift,
} from './desktop-host-contracts.mjs';
import { verifyClientReleaseReadiness } from './plugin-governance/client-readiness.mjs';

const SCRIPTS_DIR = path.dirname(fileURLToPath(import.meta.url));
const CONTRACTS_CLI = path.join(SCRIPTS_DIR, 'desktop-host-contracts.mjs');
const MANIFEST_CLI = path.join(SCRIPTS_DIR, 'desktop-update-manifest.mjs');

function makeKeypair() {
  const pkcs8Der = crypto.generateKeyPairSync('ed25519').privateKey.export({ format: 'der', type: 'pkcs8' });
  const rawPub = extractRawPublicKeyFromPkcs8(pkcs8Der);
  const keyId = computeEd25519KeyId(rawPub);
  const trustedKeys = {
    [keyId]: { public_key_ed25519: rawPub.toString('base64'), label: 'C6 Test Signing Key' },
  };
  return { pkcs8Der, keyId, trustedKeys };
}

function sha256Hex(buf) {
  return crypto.createHash('sha256').update(buf).digest('hex');
}

function sha512B64(buf) {
  return crypto.createHash('sha512').update(buf).digest('base64');
}

function sampleServiceContracts() {
  return {
    bot: [
      { service: 'bot', contract_version: '2.1.0', fingerprint: `sha256:${'a'.repeat(64)}`, parallel: false },
      {
        service: 'bot',
        contract_version: '2.0.0',
        fingerprint: `sha256:${'b'.repeat(64)}`,
        parallel: false,
        legacy_versions: ['0.3.0', '0.3.7'],
      },
      {
        service: 'bot',
        contract_version: '1.1.0',
        fingerprint: `sha256:${'c'.repeat(64)}`,
        parallel: false,
        legacy_versions: ['0.2.4'],
      },
      {
        service: 'bot',
        contract_version: '1.0.0',
        fingerprint: `sha256:${'d'.repeat(64)}`,
        parallel: false,
        legacy_versions: ['0.2.1', '0.2.3'],
      },
    ],
  };
}

function makePlatformExport(osArch, version, overrides = {}) {
  return {
    schema_version: '1.0',
    host_version: version,
    cargo_pkg_version: '0.2.0',
    host_api: '0.2.0',
    max_schema_version: '2.2',
    profile: 'desktop',
    os_arch: osArch,
    capabilities: ['execution:process'],
    service_contracts: sampleServiceContracts(),
    host_binary_sha256: sha256Hex(Buffer.from(`host-bin-${osArch}-${version}`)),
    host_binary_size: 42_000_000,
    plugin_host_binary_sha256: sha256Hex(Buffer.from(`plugin-host-${osArch}-${version}`)),
    plugin_host_binary_size: 18_000_000,
    ...overrides,
  };
}

function writeSha256Sums(dir) {
  const files = fs.readdirSync(dir).filter((f) => f !== SHA256SUMS_FILENAME).sort();
  const lines = files.map((name) => `${sha256Hex(fs.readFileSync(path.join(dir, name)))}  ${name}`);
  const text = `${lines.join('\n')}\n`;
  fs.writeFileSync(path.join(dir, SHA256SUMS_FILENAME), text, 'utf8');
  return text;
}

function createReleaseFixture({
  rootDir,
  version,
  channel = 'auto',
  appleSigned = true,
  windowsSigned = false,
  keypair = makeKeypair(),
  seed = 'v1',
  finalize = true,
  exportOverrides = {},
} = {}) {
  const stageDir = path.join(rootDir, `stage-${version}-${seed}`);
  fs.mkdirSync(stageDir, { recursive: true });

  const writePayload = (name, text) => {
    const buf = Buffer.from(text, 'utf8');
    fs.writeFileSync(path.join(stageDir, name), buf);
    return { size: buf.byteLength, sha512: sha512B64(buf), sha256: sha256Hex(buf) };
  };

  const armZip = `AGI-Stack-${version}-mac-arm64.zip`;
  const x64Zip = `AGI-Stack-${version}-mac-x64.zip`;
  const armMeta = writePayload(armZip, `mac-arm64-zip-${version}-${seed}`);
  const x64Meta = writePayload(x64Zip, `mac-x64-zip-${version}-${seed}`);
  const armBm = writePayload(`${armZip}.blockmap`, `bm-mac-arm64-${version}-${seed}`);
  const x64Bm = writePayload(`${x64Zip}.blockmap`, `bm-mac-x64-${version}-${seed}`);
  writePayload(`AGI-Stack-${version}-mac-arm64.dmg`, `mac-arm64-dmg-${version}-${seed}`);
  writePayload(`AGI-Stack-${version}-mac-x64.dmg`, `mac-x64-dmg-${version}-${seed}`);

  const macArmYaml = serializeManifestYaml({
    version,
    files: [{ url: armZip, sha512: armMeta.sha512, size: armMeta.size, blockMapSize: armBm.size }],
    path: armZip,
    sha512: armMeta.sha512,
    releaseDate: '2026-12-24T00:00:00.000Z',
  });
  const macX64Yaml = serializeManifestYaml({
    version,
    files: [{ url: x64Zip, sha512: x64Meta.sha512, size: x64Meta.size, blockMapSize: x64Bm.size }],
    path: x64Zip,
    sha512: x64Meta.sha512,
    releaseDate: '2026-12-24T00:00:00.000Z',
  });
  fs.writeFileSync(path.join(stageDir, 'latest-mac.yml'), mergeMacManifests({ arm64Yaml: macArmYaml, x64Yaml: macX64Yaml }), 'utf8');

  for (const [arch, manifestName] of [['x64', 'latest.yml'], ['arm64', 'latest-arm64.yml']]) {
    const exe = `AGI-Stack-Setup-${version}-${arch}.exe`;
    const meta = writePayload(exe, `win-${arch}-exe-${version}-${seed}`);
    const bm = writePayload(`${exe}.blockmap`, `bm-win-${arch}-${version}-${seed}`);
    fs.writeFileSync(
      path.join(stageDir, manifestName),
      serializeManifestYaml({
        version,
        files: [{ url: exe, sha512: meta.sha512, size: meta.size, blockMapSize: bm.size }],
        path: exe,
        sha512: meta.sha512,
        releaseDate: '2026-12-24T00:00:00.000Z',
      }),
      'utf8',
    );
  }

  for (const [arch, manifestName] of [['x64', 'latest-linux.yml'], ['arm64', 'latest-linux-arm64.yml']]) {
    const appImage = `AGI-Stack-${version}-linux-${arch}.AppImage`;
    const meta = writePayload(appImage, `linux-${arch}-appimage-${version}-${seed}`);
    fs.writeFileSync(
      path.join(stageDir, manifestName),
      serializeManifestYaml({
        version,
        files: [{ url: appImage, sha512: meta.sha512, size: meta.size }],
        path: appImage,
        sha512: meta.sha512,
        releaseDate: '2026-12-24T00:00:00.000Z',
      }),
      'utf8',
    );
  }

  for (const plat of DESKTOP_REQUIRED_PLATFORMS) {
    const exp = makePlatformExport(plat, version, exportOverrides[plat] ?? {});
    fs.writeFileSync(path.join(stageDir, `host-contracts-${plat}.json`), `${JSON.stringify(exp, null, 2)}\n`, 'utf8');
  }

  const keyPath = path.join(rootDir, `signing-${version}-${seed}.key`);
  const trustedPath = path.join(rootDir, `trusted-${version}-${seed}.json`);
  fs.writeFileSync(keyPath, keypair.pkcs8Der, { mode: 0o600 });
  fs.writeFileSync(trustedPath, `${JSON.stringify(keypair.trustedKeys, null, 2)}\n`, 'utf8');

  if (!finalize) {
    return { stageDir, keyPath, trustedPath, keypair };
  }

  mergePlatformHostContracts({
    inputsDir: stageDir,
    version,
    channel,
    releaseRepo: DEFAULT_RELEASE_REPO,
    appleSigned,
    windowsSigned,
    outPath: path.join(stageDir, HOST_CONTRACTS_FILENAME),
  });
  for (const plat of DESKTOP_REQUIRED_PLATFORMS) {
    fs.rmSync(path.join(stageDir, `host-contracts-${plat}.json`));
  }
  const signed = signManifestDirectory({ dir: stageDir, privateKeyDer: keypair.pkcs8Der, requireHostContracts: true });
  assert.equal(signed.length, UNIFIED_MANIFEST_NAMES.length + 1);
  const sumsText = writeSha256Sums(stageDir);
  return { stageDir, keyPath, trustedPath, keypair, sumsText };
}

function buildGithubReleaseFromDir(stageDir, { version, channel, prerelease }) {
  const assets = {};
  const asset_names = [];
  for (const name of fs.readdirSync(stageDir).sort()) {
    asset_names.push(name);
    assets[name] = fs.readFileSync(path.join(stageDir, name));
  }
  return {
    source: 'github_release',
    draft: false,
    prerelease,
    channel,
    tag: `v${version}`,
    version,
    platforms: [...DESKTOP_REQUIRED_PLATFORMS],
    assets,
    asset_names,
  };
}

test('full 25-asset 0.3.0-beta.1 and 0.3.0 releases pass merge, sign, verify, CLI, and #272 client-readiness interop', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-full-'));
  try {
    assert.equal(resolveCanonicalOsArch('darwin', 'arm64'), 'macos-aarch64');
    assert.equal(resolveCanonicalOsArch('win32', 'x64'), 'windows-x86_64');
    assert.equal(expectedReleaseAssetNames('0.3.0-beta.1').length, EXPECTED_STAGED_RELEASE_FILES);

    const keypair = makeKeypair();
    const beta = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', channel: 'auto', keypair, seed: 'beta' });
    const stable = createReleaseFixture({ rootDir: tmp, version: '0.3.0', channel: 'auto', keypair, seed: 'stable' });

    assert.equal(fs.readdirSync(beta.stageDir).length, 25);
    assert.equal(fs.readdirSync(stable.stageDir).length, 25);

    const betaManifestCheck = verifyReleaseDirectory({
      dir: beta.stageDir,
      trustedKeys: keypair.trustedKeys,
      expectedVersion: '0.3.0-beta.1',
      requireAllArches: true,
      requireHostContracts: true,
      requireSha256Sums: true,
      expectedChannel: 'beta',
    });
    assert.equal(betaManifestCheck.ok, true);
    assert.equal(betaManifestCheck.hostContractsVerified, true);
    assert.equal(betaManifestCheck.sha256VerifiedCount, 24);

    const betaContractCheck = verifyHostContractsRelease({
      dir: beta.stageDir,
      trustedKeys: keypair.trustedKeys,
      expectedVersion: '0.3.0-beta.1',
      expectedChannel: 'beta',
      requiredChannel: 'beta',
    });
    assert.equal(betaContractCheck.ok, true);
    assert.equal(betaContractCheck.channel, 'beta');
    assert.equal(betaContractCheck.platforms.length, 6);

    // Beta MUST NOT unlock stable channel (both in C6 verifier and #272 client-readiness.mjs).
    assert.throws(
      () => verifyHostContractsRelease({
        dir: beta.stageDir,
        trustedKeys: keypair.trustedKeys,
        expectedVersion: '0.3.0-beta.1',
        requiredChannel: 'stable',
      }),
      /BETA_CANNOT_UNLOCK_STABLE/,
    );

    const betaGhRelease = buildGithubReleaseFromDir(beta.stageDir, { version: '0.3.0-beta.1', channel: 'beta', prerelease: true });
    const betaForStable = verifyClientReleaseReadiness({
      release: betaGhRelease,
      trustedKeys: keypair.trustedKeys,
      requiredChannel: 'stable',
      requiredContracts: { bot: '^2.1.0' },
      requiredHostApi: '^0.2.0',
      requiredSchemaVersion: '2.2',
      requiredCapabilities: ['execution:process'],
    });
    assert.equal(betaForStable.ready, false);
    assert.equal(betaForStable.code, 'BLOCK_CLIENT_CHANNEL_MISMATCH');

    const betaForBeta = verifyClientReleaseReadiness({
      release: betaGhRelease,
      trustedKeys: keypair.trustedKeys,
      requiredChannel: 'beta',
      requiredContracts: { bot: '^2.1.0' },
      requiredHostApi: '^0.2.0',
      requiredSchemaVersion: '2.2',
      requiredCapabilities: ['execution:process'],
    });
    assert.equal(betaForBeta.ready, true);
    assert.equal(betaForBeta.code, 'CLIENT_READY');

    // Stable 0.3.0 unlocks stable bot@^2.1.0 + schema 2.2 + host_api ^0.2.0 + execution:process.
    const stableGhRelease = buildGithubReleaseFromDir(stable.stageDir, { version: '0.3.0', channel: 'stable', prerelease: false });
    const stableForStable = verifyClientReleaseReadiness({
      release: stableGhRelease,
      trustedKeys: keypair.trustedKeys,
      requiredChannel: 'stable',
      requiredContracts: { bot: '^2.1.0' },
      requiredHostApi: '^0.2.0',
      requiredSchemaVersion: '2.2',
      requiredCapabilities: ['execution:process'],
    });
    assert.equal(stableForStable.ready, true);
    assert.equal(stableForStable.code, 'CLIENT_READY');
    assert.equal(stableForStable.client_version, '0.3.0');
    assert.equal(stableForStable.channel, 'stable');

    // CLI round-trip verification for both desktop-host-contracts.mjs and desktop-update-manifest.mjs.
    const cliOsArch = execFileSync(process.execPath, [CONTRACTS_CLI, 'canonical-os-arch', '--platform', 'darwin', '--arch', 'arm64'], { encoding: 'utf8' }).trim();
    assert.equal(cliOsArch, 'macos-aarch64');

    const cliVerify = JSON.parse(execFileSync(process.execPath, [
      CONTRACTS_CLI, 'verify',
      '--dir', stable.stageDir,
      '--trusted-keys', stable.trustedPath,
      '--version', '0.3.0',
      '--channel', 'stable',
      '--required-channel', 'stable',
    ], { encoding: 'utf8' }));
    assert.equal(cliVerify.ok, true);
    assert.equal(cliVerify.sha256VerifiedCount, 24);

    const cliManifestVerify = JSON.parse(execFileSync(process.execPath, [
      MANIFEST_CLI, 'verify',
      '--dir', stable.stageDir,
      '--trusted-keys', stable.trustedPath,
      '--version', '0.3.0',
      '--channel', 'stable',
      '--require-all-arches',
      '--require-host-contracts',
      '--require-sha256sums',
    ], { encoding: 'utf8' }));
    assert.equal(cliManifestVerify.ok, true);
    assert.equal(cliManifestVerify.hostContractsVerified, true);
    assert.equal(cliManifestVerify.sha256VerifiedCount, 24);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('missing any of the 6 platforms, missing DMG/blockmap, or incomplete SHA256SUMS.txt hard-blocks', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-missing-'));
  try {
    // Missing any 1 of 6 per-platform exports blocks merge.
    for (const missingPlat of DESKTOP_REQUIRED_PLATFORMS) {
      const fix = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', seed: `miss-${missingPlat}`, finalize: false });
      fs.rmSync(path.join(fix.stageDir, `host-contracts-${missingPlat}.json`));
      assert.throws(
        () => mergePlatformHostContracts({ inputsDir: fix.stageDir, version: '0.3.0-beta.1', channel: 'beta', appleSigned: true }),
        new RegExp(`Missing per-platform host-contracts export.*${missingPlat}`),
      );
    }

    // Missing 1 platform inside signed host-contracts.json blocks verify.
    const fix = createReleaseFixture({ rootDir: tmp, version: '0.3.0', seed: 'drop-plat' });
    const contractsPath = path.join(fix.stageDir, HOST_CONTRACTS_FILENAME);
    const doc = JSON.parse(fs.readFileSync(contractsPath, 'utf8'));
    delete doc.platforms['linux-aarch64'];
    fs.writeFileSync(contractsPath, `${JSON.stringify(doc, null, 2)}\n`, 'utf8');
    fs.writeFileSync(path.join(fix.stageDir, HOST_CONTRACTS_SIG_FILENAME), signPayloadEd25519(fs.readFileSync(contractsPath), fix.keypair.pkcs8Der), 'utf8');
    writeSha256Sums(fix.stageDir);
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: fix.keypair.trustedKeys, expectedVersion: '0.3.0' }),
      /MISSING_PLATFORM.*linux-aarch64/,
    );

    // Missing macOS DMG blocks verify.
    const fixDmg = createReleaseFixture({ rootDir: tmp, version: '0.3.0', seed: 'drop-dmg' });
    fs.rmSync(path.join(fixDmg.stageDir, 'AGI-Stack-0.3.0-mac-arm64.dmg'));
    assert.throws(
      () => verifyHostContractsRelease({ dir: fixDmg.stageDir, trustedKeys: fixDmg.keypair.trustedKeys, expectedVersion: '0.3.0' }),
      /SHA256SUMS\.txt references missing file|Missing required release file/,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('signature mismatch, untrusted signing key, and payload tampering hard-block', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-sig-'));
  try {
    const fix = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', seed: 'sig' });
    const contractsPath = path.join(fix.stageDir, HOST_CONTRACTS_FILENAME);
    const original = fs.readFileSync(contractsPath, 'utf8');

    // 1-byte tamper of host-contracts.json without re-signing fails Ed25519 verification.
    fs.writeFileSync(contractsPath, original.replace('"0.2.0"', '"0.2.1"'), 'utf8');
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: fix.keypair.trustedKeys, expectedVersion: '0.3.0-beta.1' }),
      /Ed25519 manifest signature verification failed/,
    );
    fs.writeFileSync(contractsPath, original, 'utf8');

    // Signed with an untrusted Ed25519 key fails closed.
    const rogue = makeKeypair();
    fs.writeFileSync(path.join(fix.stageDir, HOST_CONTRACTS_SIG_FILENAME), signPayloadEd25519(fs.readFileSync(contractsPath), rogue.pkcs8Der), 'utf8');
    writeSha256Sums(fix.stageDir);
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: fix.keypair.trustedKeys, expectedVersion: '0.3.0-beta.1' }),
      /is not trusted/,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('unsupported platforms and unknown/malformed/drifted service contracts hard-block', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-contract-'));
  try {
    assert.throws(() => resolveCanonicalOsArch('freebsd', 'x64'), /Unsupported desktop platform/);
    assert.throws(
      () => validatePlatformHostExport(makePlatformExport('macos-aarch64', '0.3.0-beta.1', { os_arch: 'freebsd-x86_64' })),
      /Unsupported platform os_arch/,
    );

    // Extra unsupported platform export file blocks merge.
    const badPlatFix = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', seed: 'bad-plat', finalize: false });
    fs.writeFileSync(path.join(badPlatFix.stageDir, 'host-contracts-freebsd-x86_64.json'), '{}', 'utf8');
    assert.throws(
      () => mergePlatformHostContracts({ inputsDir: badPlatFix.stageDir, version: '0.3.0-beta.1' }),
      /Unsupported platform host-contracts export/,
    );

    // Empty/unknown service contracts, malformed fingerprint, missing execution:process all fail closed.
    assert.throws(
      () => validatePlatformHostExport(makePlatformExport('macos-aarch64', '0.3.0', { service_contracts: {} })),
      /Unknown or empty host service_contracts/,
    );
    assert.throws(
      () => validatePlatformHostExport(makePlatformExport('macos-aarch64', '0.3.0', {
        service_contracts: { bot: [{ service: 'bot', contract_version: '2.1.0', fingerprint: 'a'.repeat(64), parallel: false }] },
      })),
      /Invalid contract fingerprint/,
    );
    assert.throws(
      () => validatePlatformHostExport(makePlatformExport('macos-aarch64', '0.3.0', { capabilities: [] })),
      /execution:process/,
    );

    // Cross-platform service_contracts drift between runners blocks merge.
    const drifted = sampleServiceContracts();
    drifted.bot.shift();
    const driftFix = createReleaseFixture({
      rootDir: tmp,
      version: '0.3.0',
      seed: 'xplat-drift',
      finalize: false,
      exportOverrides: { 'windows-aarch64': { service_contracts: drifted } },
    });
    assert.throws(
      () => mergePlatformHostContracts({ inputsDir: driftFix.stageDir, version: '0.3.0' }),
      /Cross-platform service_contracts drift on windows-aarch64/,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('version consistency, candidate Host self-reported version, and preflight versionSync gates', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-ver-'));
  try {
    // Candidate Host self-reporting 0.2.0 when release expects 0.3.0-beta.1 fails closed.
    assert.throws(
      () => validatePlatformHostExport(makePlatformExport('macos-aarch64', '0.2.0'), {
        expectedVersion: '0.3.0-beta.1',
        expectedOsArch: 'macos-aarch64',
      }),
      /self-reported version '0\.2\.0' mismatches expected '0\.3\.0-beta\.1'/,
    );

    const staleHostFix = createReleaseFixture({
      rootDir: tmp,
      version: '0.3.0-beta.1',
      seed: 'stale-host',
      finalize: false,
      exportOverrides: { 'linux-x86_64': { host_version: '0.2.0' } },
    });
    assert.throws(
      () => mergePlatformHostContracts({ inputsDir: staleHostFix.stageDir, version: '0.3.0-beta.1' }),
      /self-reported version '0\.2\.0' mismatches expected '0\.3\.0-beta\.1'/,
    );

    // Preflight release gates report explicit versionSync metadata (Electron 0.3.0-beta.1 vs Cargo 0.2.0).
    const keypair = makeKeypair();
    const betaGate = evaluateReleaseGates({
      tagOrVersion: 'desktop-v0.3.0-beta.1',
      packageVersion: '0.3.0-beta.1',
      cargoWorkspaceVersion: '0.2.0',
      channel: 'auto',
      dryRun: false,
      hasAppleSigning: true,
      hasWindowsSigning: false,
      requireOsSigning: true,
      trustedKeys: keypair.trustedKeys,
      signingKeyPkcs8B64: keypair.pkcs8Der.toString('base64'),
      hasReleaseToken: true,
    });
    assert.equal(betaGate.ok, true);
    assert.equal(betaGate.channel, 'beta');
    assert.deepEqual(betaGate.versionSync, {
      packageVersion: '0.3.0-beta.1',
      cargoWorkspaceVersion: '0.2.0',
      hostReleaseVersion: '0.3.0-beta.1',
      hostApiVersion: '0.2.0',
      usesReleaseVersionOverride: true,
      workspaceBumpRequired: false,
    });

    const betaAsStable = evaluateReleaseGates({
      tagOrVersion: 'desktop-v0.3.0-beta.1',
      packageVersion: '0.3.0-beta.1',
      cargoWorkspaceVersion: '0.2.0',
      channel: 'stable',
      dryRun: true,
      trustedKeys: keypair.trustedKeys,
    });
    assert.equal(betaAsStable.ok, false);
    assert.ok(betaAsStable.errors.some((e) => /cannot publish on stable channel/.test(e)));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('real-byte SHA-256 and SHA-512 reconciliation detects silent byte corruption and unlisted files', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-digest-'));
  try {
    const fix = createReleaseFixture({ rootDir: tmp, version: '0.3.0', seed: 'digest' });
    const linuxInstaller = path.join(fix.stageDir, expectedArtifactsForPlatform('linux-x86_64', '0.3.0').installerFile);
    const origBytes = fs.readFileSync(linuxInstaller);

    // Flip 1 byte in installer without updating SHA256SUMS.txt or latest-linux.yml.
    const mutated = Buffer.from(origBytes);
    mutated[0] ^= 0xff;
    fs.writeFileSync(linuxInstaller, mutated);
    assert.throws(
      () => verifyDirectorySha256Sums({ dir: fix.stageDir }),
      /SHA-256 mismatch for AGI-Stack-0\.3\.0-linux-x64\.AppImage/,
    );
    assert.throws(
      () => verifyReleaseDirectory({
        dir: fix.stageDir,
        trustedKeys: fix.keypair.trustedKeys,
        expectedVersion: '0.3.0',
        requireHostContracts: true,
        requireSha256Sums: true,
      }),
      /SHA-512 mismatch for AGI-Stack-0\.3\.0-linux-x64\.AppImage/,
    );
    fs.writeFileSync(linuxInstaller, origBytes);

    // Extra unlisted file in staging directory fails closed.
    const extraPath = path.join(fix.stageDir, 'unlisted-extra.bin');
    fs.writeFileSync(extraPath, 'extra');
    assert.throws(
      () => verifyDirectorySha256Sums({ dir: fix.stageDir }),
      /SHA256SUMS\.txt missing staged file\(s\): unlisted-extra\.bin/,
    );
    fs.rmSync(extraPath);
    assert.equal(verifyDirectorySha256Sums({ dir: fix.stageDir }).verifiedCount, 24);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('same-version content drift hard-blocks on installer, host binary digest, or file-set drift while allowing new versions', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-drift-'));
  try {
    const keypair = makeKeypair();
    const baseline = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', keypair, seed: 'base' });
    const baselineContractsRaw = fs.readFileSync(path.join(baseline.stageDir, HOST_CONTRACTS_FILENAME), 'utf8');

    // Identical bytes pass same-version check.
    const identical = verifyNoSameVersionDrift({
      candidateDir: baseline.stageDir,
      baselineSumsText: baseline.sumsText,
      baselineContractsRaw,
    });
    assert.equal(identical.ok, true);
    assert.equal(identical.sameVersion, true);
    assert.equal(identical.checkedFiles, 24);

    // Rebuilt candidate with identical version 0.3.0-beta.1 but different installer/host bytes MUST block.
    const drifted = createReleaseFixture({ rootDir: tmp, version: '0.3.0-beta.1', keypair, seed: 'rebuilt' });
    assert.throws(
      () => verifyHostContractsRelease({
        dir: drifted.stageDir,
        trustedKeys: keypair.trustedKeys,
        expectedVersion: '0.3.0-beta.1',
        baselineSumsText: baseline.sumsText,
        baselineContractsRaw,
      }),
      /SAME_VERSION_CONTENT_DRIFT/,
    );

    // New version 0.3.0 against 0.3.0-beta.1 baseline is allowed (sameVersion: false).
    const nextStable = createReleaseFixture({ rootDir: tmp, version: '0.3.0', keypair, seed: 'next' });
    const nextCheck = verifyNoSameVersionDrift({
      candidateDir: nextStable.stageDir,
      baselineSumsText: baseline.sumsText,
      baselineContractsRaw,
    });
    assert.equal(nextCheck.ok, true);
    assert.equal(nextCheck.sameVersion, false);

    // Standalone check-drift reconciles real disk bytes even if SHA256SUMS.txt is untouched.
    const linuxInstaller = path.join(baseline.stageDir, expectedArtifactsForPlatform('linux-x86_64', '0.3.0-beta.1').installerFile);
    const origInstaller = fs.readFileSync(linuxInstaller);
    const tampered = Buffer.from(origInstaller);
    tampered[0] ^= 0xff;
    fs.writeFileSync(linuxInstaller, tampered);
    assert.throws(
      () => verifyNoSameVersionDrift({ candidateDir: baseline.stageDir, baselineSumsText: baseline.sumsText, baselineContractsRaw }),
      /SHA-256 mismatch/,
    );
    fs.writeFileSync(linuxInstaller, origInstaller);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('standalone verifyHostContractsRelease strictly rejects missing/auto channel, invalid requiredChannel, tampered manifest sig, and mismatched optional plugin-host fields', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-c6-strict-'));
  try {
    const keypair = makeKeypair();
    const fix = createReleaseFixture({ rootDir: tmp, version: '0.3.0', keypair, seed: 'strict' });
    const contractsPath = path.join(fix.stageDir, HOST_CONTRACTS_FILENAME);
    const originalDoc = JSON.parse(fs.readFileSync(contractsPath, 'utf8'));

    // Invalid requiredChannel / expectedChannel fail closed instead of silently passing.
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: keypair.trustedKeys, expectedVersion: '0.3.0', requiredChannel: 'canary' }),
      /Unsupported requiredChannel/,
    );
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: keypair.trustedKeys, expectedVersion: '0.3.0', expectedChannel: 'canary' }),
      /Unsupported expectedChannel/,
    );

    // Missing or 'auto' channel inside signed host-contracts.json fails closed.
    for (const badChannel of [undefined, '', 'auto', null]) {
      const badDoc = { ...originalDoc };
      if (badChannel === undefined) delete badDoc.channel;
      else badDoc.channel = badChannel;
      fs.writeFileSync(contractsPath, `${JSON.stringify(badDoc, null, 2)}\n`, 'utf8');
      fs.writeFileSync(path.join(fix.stageDir, HOST_CONTRACTS_SIG_FILENAME), signPayloadEd25519(fs.readFileSync(contractsPath), keypair.pkcs8Der), 'utf8');
      writeSha256Sums(fix.stageDir);
      assert.throws(
        () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: keypair.trustedKeys, expectedVersion: '0.3.0' }),
        /Invalid host-contracts\.json channel/,
      );
    }

    // Restore valid contracts, then tamper latest-linux.yml.sig -> standalone verify must fail closed.
    fs.writeFileSync(contractsPath, `${JSON.stringify(originalDoc, null, 2)}\n`, 'utf8');
    fs.writeFileSync(path.join(fix.stageDir, HOST_CONTRACTS_SIG_FILENAME), signPayloadEd25519(fs.readFileSync(contractsPath), keypair.pkcs8Der), 'utf8');
    const rogue = makeKeypair();
    fs.writeFileSync(path.join(fix.stageDir, 'latest-linux.yml.sig'), signPayloadEd25519(fs.readFileSync(path.join(fix.stageDir, 'latest-linux.yml')), rogue.pkcs8Der), 'utf8');
    writeSha256Sums(fix.stageDir);
    assert.throws(
      () => verifyHostContractsRelease({ dir: fix.stageDir, trustedKeys: keypair.trustedKeys, expectedVersion: '0.3.0' }),
      /is not trusted/,
    );

    // Optional plugin-host sha/size mismatch when requirePluginHost=false fails closed.
    assert.throws(
      () => validatePlatformHostExport(
        makePlatformExport('linux-x86_64', '0.3.0', { capabilities: [], plugin_host_binary_size: null }),
        { requirePluginHost: false },
      ),
      /Mismatched optional plugin_host_binary_sha256\/size/,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
