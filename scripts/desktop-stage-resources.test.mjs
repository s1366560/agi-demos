import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  MAX_LINUX_GLIBC,
  assertLinuxGlibcFloor,
  buildElectronBuilderOverride,
  isGlibcVersionAllowed,
  parseMaxGlibcVersion,
  parseWindowsPublisherNames,
  stageDesktopResources,
  verifyPackagedMetadata,
} from './desktop-stage-resources.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const DESKTOP_DIR = path.join(REPO_ROOT, 'apps/desktop');
const CLI_PATH = path.join(__dirname, 'desktop-stage-resources.mjs');
const DESKTOP_UPDATER_CONFIG_JS = path.join(DESKTOP_DIR, 'dist/updaterConfig.js');
const DESKTOP_ELECTRON_BUILDER_PKG = path.join(DESKTOP_DIR, 'node_modules/electron-builder/package.json');

function makeTempDir(t, prefix = 'agistack-stage-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('parseMaxGlibcVersion and isGlibcVersionAllowed use numeric tuple comparison and enforce Ubuntu 22.04 GLIBC 2.35 floor', () => {
  assert.equal(MAX_LINUX_GLIBC, '2.35');

  const readelf235 = [
    '    1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND __libc_start_main@GLIBC_2.34 (2)',
    '    2: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND close_range@GLIBC_2.35 (3)',
    '    3: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND memcpy@GLIBC_2.14 (4)',
    '    4: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND strlen@GLIBC_2.2.5 (5)',
    '    5: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND _dl_sym@GLIBC_PRIVATE (6)',
  ].join('\n');
  assert.equal(parseMaxGlibcVersion(readelf235), '2.35');
  assert.equal(isGlibcVersionAllowed('2.35'), true);
  assert.equal(isGlibcVersionAllowed('2.35.0'), true);
  assert.equal(isGlibcVersionAllowed('2.35.1'), false);
  assert.equal(isGlibcVersionAllowed('2.36'), false);
  assert.equal(isGlibcVersionAllowed('2.38'), false);
  assert.equal(isGlibcVersionAllowed('2.39'), false);

  // Numeric tuple comparison must treat 2.17 > 2.2.5 and 2.10 > 2.9 (not lexicographical!).
  const objdumpNumeric = [
    '0000000000000000      DF *UND*\t0000000000000000 (GLIBC_2.2.5) strlen',
    '0000000000000000      DF *UND*\t0000000000000000  GLIBC_2.17   clock_gettime',
    '0000000000000000      DF *UND*\t0000000000000000  GLIBC_2.9    pipe2',
  ].join('\n');
  assert.equal(parseMaxGlibcVersion(objdumpNumeric), '2.17');
  assert.equal(parseMaxGlibcVersion('0000 DF *UND* GLIBC_2.9 foo\n0000 DF *UND* GLIBC_2.10 bar'), '2.10');
  assert.equal(parseMaxGlibcVersion('static musl binary with no glibc symbols'), null);
  assert.equal(isGlibcVersionAllowed(null), true);

  // assertLinuxGlibcFloor passes for <= 2.35 and throws for 2.36 / 2.38 / 2.39.
  assert.deepEqual(
    assertLinuxGlibcFloor('/fake/agistack-host', '2.35', () => readelf235),
    { maxVersion: '2.35' },
  );
  assert.deepEqual(
    assertLinuxGlibcFloor('/fake/agistack-host-musl', '2.35', () => ''),
    { maxVersion: null },
  );
  for (const badVer of ['2.36', '2.38', '2.39']) {
    assert.throws(
      () => assertLinuxGlibcFloor('/fake/agistack-host', '2.35', () => `UND sym@GLIBC_${badVer} (7)`),
      new RegExp(`GLIBC_${badVer.replace('.', '\\.')}`, 'i'),
    );
  }
});

test('parseWindowsPublisherNames splits newlines and pipes, trims, drops blanks, and deduplicates in order', () => {
  assert.deepEqual(parseWindowsPublisherNames(undefined), []);
  assert.deepEqual(parseWindowsPublisherNames(null), []);
  assert.deepEqual(parseWindowsPublisherNames(''), []);
  assert.deepEqual(parseWindowsPublisherNames('   \r\n | \n  '), []);
  assert.deepEqual(parseWindowsPublisherNames('AGI Stack Inc.'), ['AGI Stack Inc.']);
  assert.deepEqual(
    parseWindowsPublisherNames('CN=Old Corp, O=Old Corp, C=US\r\nCN=New Corp, O=New Corp, C=US\nCN=Old Corp, O=Old Corp, C=US'),
    ['CN=Old Corp, O=Old Corp, C=US', 'CN=New Corp, O=New Corp, C=US'],
  );
  assert.deepEqual(
    parseWindowsPublisherNames('  CN=First, O=First, C=US | | CN=Second, O=Second, C=US | CN=First, O=First, C=US  '),
    ['CN=First, O=First, C=US', 'CN=Second, O=Second, C=US'],
  );
  assert.deepEqual(
    parseWindowsPublisherNames(['  CN=A, O=A, C=US  ', '', 'CN=B, O=B, C=US\nCN=A, O=A, C=US', 'CN=C, O=C, C=US|CN=B, O=B, C=US']),
    ['CN=A, O=A, C=US', 'CN=B, O=B, C=US', 'CN=C, O=C, C=US'],
  );
});

test('buildElectronBuilderOverride scopes channel and Windows publisherName accurately with zero forbidden keys', () => {
  const expectedWinSignConfig = (publisherName) => ({
    signtoolOptions: {
      publisherName,
      signingHashAlgorithms: ['sha256'],
    },
  });

  const winArm64Signed = buildElectronBuilderOverride({
    releaseRepo: 'acme/agi-releases',
    platform: 'win32',
    arch: 'arm64',
    osSigned: true,
    windowsPublisherName: 'AGI Stack Inc.',
  });
  assert.equal(winArm64Signed.extends, './electron-builder.yml');
  assert.deepEqual(winArm64Signed.publish, {
    provider: 'github',
    owner: 'acme',
    repo: 'agi-releases',
    releaseType: 'release',
    vPrefixedTagName: true,
    channel: 'latest-arm64',
  });
  assert.equal('useMultipleRangeRequest' in winArm64Signed.publish, false);
  assert.equal(winArm64Signed.forceCodeSigning, true);
  assert.deepEqual(winArm64Signed.win, expectedWinSignConfig(['AGI Stack Inc.']));

  // Signed Windows with empty or missing windowsPublisherName fails closed.
  for (const emptyPublisher of [undefined, '', '   ', '\n | \r\n', []]) {
    assert.throws(
      () =>
        buildElectronBuilderOverride({
          releaseRepo: 'acme/agi-releases',
          platform: 'win32',
          arch: 'x64',
          osSigned: true,
          windowsPublisherName: emptyPublisher,
        }),
      /publisher/i,
    );
  }

  // Signed Windows with multi-publisher input preserves both entries in order.
  const winMultiSigned = buildElectronBuilderOverride({
    releaseRepo: 'acme/agi-releases',
    platform: 'win32',
    arch: 'x64',
    osSigned: true,
    windowsPublisherName: 'CN=Old Corp, O=Old Corp, C=US\nCN=New Corp, O=New Corp, C=US',
  });
  assert.deepEqual(
    winMultiSigned.win,
    expectedWinSignConfig(['CN=Old Corp, O=Old Corp, C=US', 'CN=New Corp, O=New Corp, C=US']),
  );

  // Windows arm64 unsigned must NOT set win.signtoolOptions.publisherName or forceCodeSigning.
  const winArm64Unsigned = buildElectronBuilderOverride({
    releaseRepo: 'acme/agi-releases',
    platform: 'win32',
    arch: 'arm64',
    osSigned: false,
    windowsPublisherName: 'AGI Stack Inc.',
  });
  assert.equal(winArm64Unsigned.publish.channel, 'latest-arm64');
  assert.equal(winArm64Unsigned.forceCodeSigning, undefined);
  assert.equal(winArm64Unsigned.win, undefined);

  // Windows x64 signed sets publisherName, signingHashAlgorithms, and forceCodeSigning, must NOT set channel.
  const winX64Signed = buildElectronBuilderOverride({
    releaseRepo: 'acme/agi-releases',
    platform: 'win32',
    arch: 'x64',
    osSigned: true,
    windowsPublisherName: 'AGI Stack Inc.',
  });
  assert.equal(winX64Signed.publish.channel, undefined);
  assert.equal(winX64Signed.forceCodeSigning, true);
  assert.deepEqual(winX64Signed.win, expectedWinSignConfig(['AGI Stack Inc.']));

  // macOS unsigned explicitly enables ad-hoc signing with timestamp=none and notarize=false
  // so top-level _CodeSignature/CodeResources is sealed instead of skipped.
  const macUnsigned = buildElectronBuilderOverride({
    releaseRepo: 'acme/agi-releases',
    platform: 'darwin',
    arch: 'arm64',
    osSigned: false,
  });
  assert.equal(macUnsigned.forceCodeSigning, undefined);
  assert.deepEqual(macUnsigned.mac, {
    identity: '-',
    hardenedRuntime: false,
    timestamp: 'none',
    notarize: false,
    strictVerify: true,
  });
  assert.deepEqual(macUnsigned.dmg, { sign: false });

  // macOS and Linux (x64 & arm64) must NOT set channel or win; macOS signed enables forceCodeSigning
  // and keeps dmg.sign false because Task 3 signs/notarizes/staples DMGs post-build.
  for (const [platform, arch] of [
    ['darwin', 'arm64'],
    ['darwin', 'x64'],
    ['linux', 'x64'],
    ['linux', 'arm64'],
  ]) {
    const cfg = buildElectronBuilderOverride({
      releaseRepo: 'acme/agi-releases',
      platform,
      arch,
      osSigned: true,
      windowsPublisherName: 'AGI Stack Inc.',
    });
    assert.equal(cfg.publish.channel, undefined, `${platform}/${arch} must not set publish.channel`);
    assert.equal(cfg.win, undefined, `${platform}/${arch} must not set win override`);
    if (platform === 'darwin') {
      assert.equal(cfg.forceCodeSigning, true);
      assert.deepEqual(cfg.mac, { strictVerify: true });
      assert.deepEqual(cfg.dmg, { sign: false });
    } else if (platform === 'linux' && arch === 'x64') {
      assert.equal(cfg.forceCodeSigning, undefined);
      assert.deepEqual(cfg.linux, { artifactName: 'AGI-Stack-${version}-linux-x64.${ext}' });
    } else {
      assert.equal(cfg.forceCodeSigning, undefined);
      assert.equal(cfg.linux, undefined, `${platform}/${arch} must not set linux override`);
    }
    assert.equal(cfg.publish.owner, 'acme');
    assert.equal(cfg.publish.repo, 'agi-releases');
  }
});

test('buildElectronBuilderOverride merges cleanly with apps/desktop/electron-builder.yml and passes app-builder-lib schema validation', async (t) => {
  if (!fs.existsSync(DESKTOP_ELECTRON_BUILDER_PKG)) {
    t.skip('apps/desktop/node_modules/electron-builder not installed in this environment');
    return;
  }
  const desktopRequire = createRequire(path.join(DESKTOP_DIR, 'package.json'));
  const builderRequire = createRequire(desktopRequire.resolve('electron-builder'));
  const { getConfig, validateConfiguration } = builderRequire('app-builder-lib/out/util/config/config');
  const { getPublishConfigs } = builderRequire('app-builder-lib/out/publish/PublishManager');
  const { Platform, Arch } = builderRequire('app-builder-lib');

  const tmpDesktop = makeTempDir(t, 'agistack-eb-validate-');
  fs.copyFileSync(path.join(DESKTOP_DIR, 'electron-builder.yml'), path.join(tmpDesktop, 'electron-builder.yml'));
  fs.copyFileSync(path.join(DESKTOP_DIR, 'package.json'), path.join(tmpDesktop, 'package.json'));
  fs.mkdirSync(path.join(tmpDesktop, 'staged'), { recursive: true });

  const matrix = [
    ['darwin', 'arm64', Platform.MAC, Arch.arm64, true, undefined],
    ['darwin', 'x64', Platform.MAC, Arch.x64, false, undefined],
    ['win32', 'x64', Platform.WINDOWS, Arch.x64, false, undefined],
    ['win32', 'arm64', Platform.WINDOWS, Arch.arm64, false, undefined],
    ['win32', 'x64', Platform.WINDOWS, Arch.x64, true, 'AGI Stack Inc.'],
    ['linux', 'x64', Platform.LINUX, Arch.x64, false, undefined],
    ['linux', 'arm64', Platform.LINUX, Arch.arm64, false, undefined],
  ];

  for (const [platform, arch, ebPlatform, ebArch, osSigned, windowsPublisherName] of matrix) {
    const override = buildElectronBuilderOverride({
      releaseRepo: 'acme/custom-releases',
      platform,
      arch,
      osSigned,
      windowsPublisherName,
    });
    const overrideRel = `staged/builder-override-${platform}-${arch}-${osSigned ? 'signed' : 'unsigned'}.json`;
    fs.writeFileSync(path.join(tmpDesktop, overrideRel), `${JSON.stringify(override, null, 2)}\n`, 'utf8');

    const merged = await getConfig(tmpDesktop, overrideRel, null);
    await validateConfiguration(merged, { isEnabled: false, add() {} });
    assert.equal(merged.toolsets.winCodeSign, '1.1.0');

    if (platform === 'darwin') {
      assert.deepEqual(merged.mac.target, ['dmg', 'zip']);
      assert.equal(merged.dmg.writeUpdateInfo, false);
      assert.equal(merged.mac.strictVerify, true);
      assert.equal(merged.dmg.sign, false);
      if (osSigned) {
        assert.equal(merged.forceCodeSigning, true);
        assert.equal(merged.mac.hardenedRuntime, true);
        assert.equal(merged.mac.identity, undefined);
      } else {
        assert.equal(merged.mac.identity, '-');
        assert.equal(merged.mac.hardenedRuntime, false);
        assert.equal(merged.mac.timestamp, 'none');
        assert.equal(merged.mac.notarize, false);
      }
    }
    if (platform === 'win32') {
      assert.deepEqual(merged.win.signtoolOptions.signingHashAlgorithms, ['sha256']);
      assert.equal(merged.win.signtoolOptions.sign, undefined);
      if (osSigned) {
        assert.equal(merged.forceCodeSigning, true);
        assert.deepEqual(merged.win.signtoolOptions.publisherName, ['AGI Stack Inc.']);
      } else {
        assert.equal(merged.forceCodeSigning, undefined);
        assert.equal(merged.win.signtoolOptions.publisherName, undefined);
      }
    }
    if (platform === 'linux') {
      assert.equal(merged.linux.executableName, 'agi-stack');
      assert.deepEqual(merged.linux.target, ['AppImage']);
      assert.equal(
        merged.linux.artifactName,
        arch === 'x64' ? 'AGI-Stack-${version}-linux-x64.${ext}' : 'AGI-Stack-${version}-linux-${arch}.${ext}',
      );
    }

    const fakePackager = {
      config: merged,
      platformSpecificBuildOptions: platform === 'win32' ? merged.win : platform === 'darwin' ? merged.mac : merged.linux,
      platform: ebPlatform,
      info: { appInfo: { version: '0.3.0', channel: null }, config: merged },
      appInfo: { version: '0.3.0', channel: null },
      expandMacro: (v) => v,
    };
    const resolvedPublish = await getPublishConfigs(fakePackager, null, ebArch, true);
    assert.equal(resolvedPublish.length, 1, `override must replace base publish array for ${platform}/${arch}`);
    assert.equal(resolvedPublish[0].owner, 'acme');
    assert.equal(resolvedPublish[0].repo, 'custom-releases');
    if (platform === 'win32' && arch === 'arm64') {
      assert.equal(resolvedPublish[0].channel, 'latest-arm64');
    } else {
      assert.equal(resolvedPublish[0].channel, undefined);
    }
  }
});

test('stageDesktopResources stages binary with exec mode, copies web-dist, writes build-meta and override, and enforces glibc', (t) => {
  const work = makeTempDir(t);
  const desktopDir = path.join(work, 'desktop');
  const webDist = path.join(work, 'web-dist');
  const hostBin = path.join(work, 'agistack-host');

  fs.mkdirSync(path.join(desktopDir, 'staged', 'bin'), { recursive: true });
  fs.writeFileSync(path.join(desktopDir, 'staged', 'bin', 'stale-file'), 'old', 'utf8');
  fs.mkdirSync(path.join(webDist, 'assets'), { recursive: true });
  fs.writeFileSync(path.join(webDist, 'index.html'), '<!doctype html><title>AGI Stack</title>', 'utf8');
  fs.writeFileSync(path.join(webDist, 'assets', 'app.js'), 'console.log("ok");', 'utf8');
  fs.writeFileSync(hostBin, '#!/bin/sh\necho host\n', { mode: 0o755 });

  // Linux with GLIBC_2.38 fails when glibc check is enabled.
  assert.throws(
    () =>
      stageDesktopResources({
        desktopDir,
        hostBin,
        webDist,
        releaseRepo: 'acme/agi-releases',
        platform: 'linux',
        arch: 'x64',
        osSigned: false,
        skipGlibcCheck: false,
        readSymbolsFn: () => 'UND __isoc23_strtol@GLIBC_2.38 (9)',
      }),
    /GLIBC_2\.38/,
  );

  // Linux with GLIBC_2.35 passes and stages cleanly.
  const res = stageDesktopResources({
    desktopDir,
    hostBin,
    webDist,
    releaseRepo: 'acme/agi-releases',
    platform: 'linux',
    arch: 'x64',
    osSigned: false,
    skipGlibcCheck: false,
    readSymbolsFn: () => 'UND close_range@GLIBC_2.35 (3)',
  });

  assert.equal(fs.existsSync(path.join(desktopDir, 'staged', 'bin', 'stale-file')), false, 'stale staged files must be cleaned');
  assert.equal(fs.existsSync(res.hostBinPath), true);
  assert.equal(path.basename(res.hostBinPath), 'agistack-host');
  if (process.platform !== 'win32') {
    const mode = fs.statSync(res.hostBinPath).mode & 0o777;
    assert.ok((mode & 0o111) !== 0, `staged host binary must be executable, got 0o${mode.toString(8)}`);
  }
  assert.equal(fs.readFileSync(path.join(res.webDistPath, 'index.html'), 'utf8').includes('AGI Stack'), true);
  assert.equal(fs.existsSync(path.join(res.webDistPath, 'assets', 'app.js')), true);

  const meta = JSON.parse(fs.readFileSync(res.buildMetaPath, 'utf8'));
  assert.deepEqual(meta, {
    osSigned: false,
    releaseRepo: 'acme/agi-releases',
    channel: 'latest',
    targetArch: 'x64',
  });
  const override = JSON.parse(fs.readFileSync(res.builderOverridePath, 'utf8'));
  assert.equal(override.publish.owner, 'acme');
  assert.equal(override.publish.repo, 'agi-releases');

  // Verify build-meta.json is parsed identically by apps/desktop/dist/updaterConfig.js if built.
  if (fs.existsSync(DESKTOP_UPDATER_CONFIG_JS)) {
    const require = createRequire(import.meta.url);
    const { readBuildMeta } = require(DESKTOP_UPDATER_CONFIG_JS);
    assert.deepEqual(readBuildMeta(res.stagedDir), meta);
  }

  // Windows arm64 stages agistack-host.exe + latest-arm64 channel + signtoolOptions.publisherName when signed.
  const winRes = stageDesktopResources({
    desktopDir,
    hostBin,
    webDist,
    releaseRepo: 'acme/agi-releases',
    platform: 'win32',
    arch: 'arm64',
    osSigned: true,
    windowsPublisherName: 'AGI Stack Inc.',
  });
  assert.equal(path.basename(winRes.hostBinPath), 'agistack-host.exe');
  const winMeta = JSON.parse(fs.readFileSync(winRes.buildMetaPath, 'utf8'));
  assert.equal(winMeta.channel, 'latest-arm64');
  assert.equal(winMeta.osSigned, true);
  const winOverride = JSON.parse(fs.readFileSync(winRes.builderOverridePath, 'utf8'));
  assert.equal(winOverride.publish.channel, 'latest-arm64');
  assert.deepEqual(winOverride.win, {
    signtoolOptions: {
      publisherName: ['AGI Stack Inc.'],
      signingHashAlgorithms: ['sha256'],
    },
  });
});

test('verifyPackagedMetadata passes on matching metadata and throws on repo, channel, provider, or osSigned mismatch', (t) => {
  const resDir = makeTempDir(t, 'agistack-resources-');
  const writeMeta = (appUpdateYaml, buildMetaObj) => {
    fs.writeFileSync(path.join(resDir, 'app-update.yml'), appUpdateYaml, 'utf8');
    fs.writeFileSync(path.join(resDir, 'build-meta.json'), `${JSON.stringify(buildMetaObj, null, 2)}\n`, 'utf8');
  };

  // Standard latest channel (app-update.yml omits channel).
  writeMeta(
    ['provider: github', 'owner: acme', 'repo: agi-releases', 'releaseType: release', 'vPrefixedTagName: true', ''].join('\n'),
    { osSigned: true, releaseRepo: 'acme/agi-releases', channel: 'latest', targetArch: 'arm64' },
  );
  const okLatest = verifyPackagedMetadata({
    unpackedResourcesDir: resDir,
    expectedRepo: 'acme/agi-releases',
    expectedChannel: 'latest',
    expectedOsSigned: true,
  });
  assert.equal(okLatest.ok, true);

  // Windows arm64 latest-arm64 channel requires explicit channel in app-update.yml.
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
      }),
    /channel/i,
  );

  writeMeta(
    [
      'provider: github',
      'owner: acme',
      'repo: agi-releases',
      'channel: latest-arm64',
      'releaseType: release',
      'vPrefixedTagName: true',
      '',
    ].join('\n'),
    { osSigned: false, releaseRepo: 'acme/agi-releases', channel: 'latest-arm64', targetArch: 'arm64' },
  );
  const okArm64 = verifyPackagedMetadata({
    unpackedResourcesDir: resDir,
    expectedRepo: 'acme/agi-releases',
    expectedChannel: 'latest-arm64',
    expectedOsSigned: false,
  });
  assert.equal(okArm64.ok, true);

  // Rejects wrong repo, wrong channel, wrong osSigned, and wrong provider.
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'other/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: false,
      }),
    /owner|repo/i,
  );
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest',
        expectedOsSigned: false,
      }),
    /channel/i,
  );
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
      }),
    /osSigned/i,
  );
  writeMeta(
    ['provider: generic', 'owner: acme', 'repo: agi-releases', 'channel: latest-arm64', ''].join('\n'),
    { osSigned: false, releaseRepo: 'acme/agi-releases', channel: 'latest-arm64' },
  );
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: false,
      }),
    /provider/i,
  );
});

test('verifyPackagedMetadata validates Windows publisherName YAML sequences including quoted DNs with commas', (t) => {
  const resDir = makeTempDir(t, 'agistack-resources-win-');
  const writeMeta = (appUpdateYaml, buildMetaObj) => {
    fs.writeFileSync(path.join(resDir, 'app-update.yml'), appUpdateYaml, 'utf8');
    fs.writeFileSync(path.join(resDir, 'build-meta.json'), `${JSON.stringify(buildMetaObj, null, 2)}\n`, 'utf8');
  };

  // Single unquoted DN with commas.
  writeMeta(
    [
      'provider: github',
      'owner: acme',
      'repo: agi-releases',
      'publisherName:',
      '  - CN=AGI Stack Inc., O=AGI Stack Inc., C=US',
      'releaseType: release',
      '',
    ].join('\n'),
    { osSigned: true, releaseRepo: 'acme/agi-releases', channel: 'latest', targetArch: 'x64' },
  );
  assert.equal(
    verifyPackagedMetadata({
      unpackedResourcesDir: resDir,
      expectedRepo: 'acme/agi-releases',
      expectedChannel: 'latest',
      expectedOsSigned: true,
      platform: 'win32',
      expectedWinPublishers: ['CN=AGI Stack Inc., O=AGI Stack Inc., C=US'],
    }).ok,
    true,
  );

  // Multiple entries with single-quoted and double-quoted DNs containing commas and escaped quotes.
  const expectedMulti = [
    "CN=O'Brien Corp, O=O'Brien Corp, C=US",
    'CN=New "AGI" Corp, O=New Corp, C=US',
  ];
  writeMeta(
    [
      'provider: github',
      'owner: acme',
      'repo: agi-releases',
      'channel: latest-arm64',
      'publisherName:',
      "  - 'CN=O''Brien Corp, O=O''Brien Corp, C=US'",
      '  - "CN=New \\"AGI\\" Corp, O=New Corp, C=US"',
      'releaseType: release',
      '',
    ].join('\n'),
    { osSigned: true, releaseRepo: 'acme/agi-releases', channel: 'latest-arm64', targetArch: 'arm64' },
  );
  const okMulti = verifyPackagedMetadata({
    unpackedResourcesDir: resDir,
    expectedRepo: 'acme/agi-releases',
    expectedChannel: 'latest-arm64',
    expectedOsSigned: true,
    platform: 'win32',
    expectedWinPublishers: expectedMulti,
  });
  assert.equal(okMulti.ok, true);
  assert.deepEqual(okMulti.appUpdate.publisherName, expectedMulti);

  // Fails closed on wrong order.
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
        platform: 'win32',
        expectedWinPublishers: [...expectedMulti].reverse(),
      }),
    /publisherName/i,
  );

  // Fails closed on mismatched publisherName even when platform is omitted if expectedWinPublishers is provided.
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
        expectedWinPublishers: ['CN=Other Corp, O=Other Corp, C=US'],
      }),
    /publisherName/i,
  );

  // Fails closed when expectedWinPublishers is omitted or blank for signed Windows.
  for (const emptyPub of [undefined, '', '  |  ', []]) {
    assert.throws(
      () =>
        verifyPackagedMetadata({
          unpackedResourcesDir: resDir,
          expectedRepo: 'acme/agi-releases',
          expectedChannel: 'latest-arm64',
          expectedOsSigned: true,
          platform: 'win32',
          expectedWinPublishers: emptyPub,
        }),
      /publisher/i,
    );
  }

  // Fails closed when app-update.yml omits publisherName on signed Windows.
  writeMeta(
    ['provider: github', 'owner: acme', 'repo: agi-releases', 'channel: latest-arm64', ''].join('\n'),
    { osSigned: true, releaseRepo: 'acme/agi-releases', channel: 'latest-arm64', targetArch: 'arm64' },
  );
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
        platform: 'win32',
        expectedWinPublishers: ['CN=AGI Stack Inc., O=AGI Stack Inc., C=US'],
      }),
    /publisherName/i,
  );

  // Fails closed when app-update.yml uses a scalar string instead of a YAML sequence for publisherName.
  writeMeta(
    [
      'provider: github',
      'owner: acme',
      'repo: agi-releases',
      'channel: latest-arm64',
      'publisherName: CN=AGI Stack Inc., O=AGI Stack Inc., C=US',
      '',
    ].join('\n'),
    { osSigned: true, releaseRepo: 'acme/agi-releases', channel: 'latest-arm64', targetArch: 'arm64' },
  );
  assert.throws(
    () =>
      verifyPackagedMetadata({
        unpackedResourcesDir: resDir,
        expectedRepo: 'acme/agi-releases',
        expectedChannel: 'latest-arm64',
        expectedOsSigned: true,
        platform: 'win32',
        expectedWinPublishers: ['CN=AGI Stack Inc., O=AGI Stack Inc., C=US'],
      }),
    /publisherName/i,
  );
});

test('CLI subcommands stage, check-glibc, and verify-packaged work end-to-end', (t) => {
  const work = makeTempDir(t, 'agistack-stage-cli-');
  const desktopDir = path.join(work, 'desktop');
  const webDist = path.join(work, 'web-dist');
  const hostBin = path.join(work, 'agistack-host');
  fs.mkdirSync(desktopDir, { recursive: true });
  fs.mkdirSync(webDist, { recursive: true });
  fs.writeFileSync(path.join(webDist, 'index.html'), '<h1>ok</h1>', 'utf8');
  fs.writeFileSync(hostBin, '#!/bin/sh\nexit 0\n', { mode: 0o755 });

  const stageOut = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'stage',
      '--desktop-dir',
      desktopDir,
      '--host-bin',
      hostBin,
      '--web-dist',
      webDist,
      '--release-repo',
      'acme/agi-releases',
      '--platform',
      'win32',
      '--arch',
      'arm64',
      '--os-signed',
      'true',
      '--win-publisher',
      'AGI Stack Inc.',
      '--skip-glibc-check',
    ],
    { encoding: 'utf8' },
  );
  assert.equal(JSON.parse(stageOut).buildMeta.channel, 'latest-arm64');

  const resDir = path.join(work, 'resources');
  fs.mkdirSync(resDir, { recursive: true });
  fs.copyFileSync(path.join(desktopDir, 'staged', 'build-meta.json'), path.join(resDir, 'build-meta.json'));
  fs.writeFileSync(
    path.join(resDir, 'app-update.yml'),
    [
      'provider: github',
      'owner: acme',
      'repo: agi-releases',
      'channel: latest-arm64',
      'publisherName:',
      "  - 'CN=Old Corp, O=Old Corp, C=US'",
      "  - 'CN=New Corp, O=New Corp, C=US'",
      '',
    ].join('\n'),
    'utf8',
  );
  const verifyOut = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'verify-packaged',
      '--resources-dir',
      resDir,
      '--release-repo',
      'acme/agi-releases',
      '--channel',
      'latest-arm64',
      '--os-signed',
      'true',
      '--platform',
      'win32',
      '--win-publisher',
      'CN=Old Corp, O=Old Corp, C=US|CN=New Corp, O=New Corp, C=US',
    ],
    { encoding: 'utf8' },
  );
  assert.equal(JSON.parse(verifyOut).ok, true);

  // CLI verify-packaged exits 1 when publisherName is missing on signed win32.
  fs.writeFileSync(
    path.join(resDir, 'app-update.yml'),
    'provider: github\nowner: acme\nrepo: agi-releases\nchannel: latest-arm64\n',
    'utf8',
  );
  assert.throws(
    () =>
      execFileSync(
        process.execPath,
        [
          CLI_PATH,
          'verify-packaged',
          '--resources-dir',
          resDir,
          '--release-repo',
          'acme/agi-releases',
          '--channel',
          'latest-arm64',
          '--os-signed',
          'true',
          '--platform',
          'win32',
          '--win-publisher',
          'CN=Old Corp, O=Old Corp, C=US|CN=New Corp, O=New Corp, C=US',
        ],
        { encoding: 'utf8', stdio: 'pipe' },
      ),
    (err) => err && err.status === 1 && /publisherName/i.test(String(err.stderr)),
  );

  if (process.platform === 'linux' && fs.existsSync('/bin/true')) {
    const glibcOut = execFileSync(
      process.execPath,
      [CLI_PATH, 'check-glibc', '--binary', '/bin/true', '--max', '9.99'],
      { encoding: 'utf8' },
    );
    assert.equal(JSON.parse(glibcOut).ok, true);
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [CLI_PATH, 'check-glibc', '--binary', '/bin/true', '--max', '2.0'],
          { encoding: 'utf8', stdio: 'pipe' },
        ),
      (err) => err && err.status === 1 && /GLIBC_/i.test(String(err.stderr)),
    );
  }
});
