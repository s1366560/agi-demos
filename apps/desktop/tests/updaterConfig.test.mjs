import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const updaterConfig = require('../dist/updaterConfig.js');

function makeTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('exports canonical updater constants', () => {
  assert.equal(updaterConfig.DEFAULT_UPDATE_RELEASE_REPO, 's1366560/agi-demos-releases');
  assert.equal(updaterConfig.UPDATE_PREFERENCES_FILE, 'update-preferences.json');
  assert.equal(updaterConfig.BUILD_META_FILE, 'build-meta.json');
});

test('resolveUpdateChannel and resolveManifestFileName map all 6 supported platform/arch pairs', () => {
  const cases = [
    ['darwin', 'arm64', null, 'latest-mac.yml'],
    ['darwin', 'x64', null, 'latest-mac.yml'],
    ['win32', 'x64', null, 'latest.yml'],
    ['win32', 'arm64', 'latest-arm64', 'latest-arm64.yml'],
    ['linux', 'x64', null, 'latest-linux.yml'],
    ['linux', 'arm64', null, 'latest-linux-arm64.yml'],
  ];

  for (const [platform, arch, expectedChannel, expectedManifest] of cases) {
    assert.equal(
      updaterConfig.resolveUpdateChannel(platform, arch),
      expectedChannel,
      `channel mismatch for ${platform}/${arch}`,
    );
    assert.equal(
      updaterConfig.resolveManifestFileName(platform, arch),
      expectedManifest,
      `manifest mismatch for ${platform}/${arch}`,
    );
  }
});

test('resolveUpdateChannel and resolveManifestFileName reject unsupported platform/arch pairs', () => {
  const unsupported = [
    ['freebsd', 'x64'],
    ['win32', 'ia32'],
    ['linux', 'arm'],
    ['darwin', 'ia32'],
    ['aix', 'ppc64'],
  ];

  for (const [platform, arch] of unsupported) {
    assert.throws(
      () => updaterConfig.resolveUpdateChannel(platform, arch),
      /unsupported/i,
      `resolveUpdateChannel must reject ${platform}/${arch}`,
    );
    assert.throws(
      () => updaterConfig.resolveManifestFileName(platform, arch),
      /unsupported/i,
      `resolveManifestFileName must reject ${platform}/${arch}`,
    );
  }
});

test('resolvePackagedInitialWorkspace returns trimmed AGISTACK_WORKSPACE when explicitly set', (t) => {
  const homeDir = makeTempDir(t, 'agistack-ws-explicit-');
  const resolvedPackaged = updaterConfig.resolvePackagedInitialWorkspace({
    env: { AGISTACK_WORKSPACE: '  /custom/workspace  ' },
    isPackaged: true,
    cwd: '/',
    homeDir,
  });
  assert.equal(resolvedPackaged, '/custom/workspace');
  assert.equal(fs.existsSync(path.join(homeDir, '.agi-stack')), false);

  const resolvedDev = updaterConfig.resolvePackagedInitialWorkspace({
    env: { AGISTACK_WORKSPACE: '\t/dev/override\n' },
    isPackaged: false,
    cwd: '/repo/cwd',
    homeDir,
  });
  assert.equal(resolvedDev, '/dev/override');
});

test('resolvePackagedInitialWorkspace returns cwd when unpackaged and AGISTACK_WORKSPACE is unset or blank', (t) => {
  const homeDir = makeTempDir(t, 'agistack-ws-dev-');
  assert.equal(
    updaterConfig.resolvePackagedInitialWorkspace({
      env: {},
      isPackaged: false,
      cwd: '/repo/current-dir',
      homeDir,
    }),
    '/repo/current-dir',
  );
  assert.equal(
    updaterConfig.resolvePackagedInitialWorkspace({
      env: { AGISTACK_WORKSPACE: '   ' },
      isPackaged: false,
      cwd: '/repo/current-dir',
      homeDir,
    }),
    '/repo/current-dir',
  );
  assert.equal(fs.existsSync(path.join(homeDir, '.agi-stack')), false);
});

test('resolvePackagedInitialWorkspace creates and returns real <homeDir>/.agi-stack when packaged', (t) => {
  const homeDir = makeTempDir(t, 'agistack-ws-pkg-');
  const expected = path.join(homeDir, '.agi-stack');

  const first = updaterConfig.resolvePackagedInitialWorkspace({
    env: {},
    isPackaged: true,
    cwd: '/',
    homeDir,
  });
  assert.equal(first, expected);

  const stat = fs.lstatSync(first);
  assert.equal(stat.isDirectory(), true);
  assert.equal(stat.isSymbolicLink(), false);

  // Calling again when the real directory already exists succeeds idempotently.
  const second = updaterConfig.resolvePackagedInitialWorkspace({
    env: { AGISTACK_WORKSPACE: '   ' },
    isPackaged: true,
    cwd: '/Applications/AGI Stack.app',
    homeDir,
  });
  assert.equal(second, expected);
});

test('resolvePackagedInitialWorkspace refuses symlinked <homeDir>/.agi-stack targets', (t) => {
  const homeDir = makeTempDir(t, 'agistack-ws-symlink-');
  const targetDir = makeTempDir(t, 'agistack-ws-target-');
  const linkPath = path.join(homeDir, '.agi-stack');
  fs.symlinkSync(targetDir, linkPath);

  assert.throws(
    () =>
      updaterConfig.resolvePackagedInitialWorkspace({
        env: {},
        isPackaged: true,
        cwd: '/',
        homeDir,
      }),
    /symlink/i,
  );

  // Also refuse symlinks pointing to protected system directories like /etc.
  fs.rmSync(linkPath);
  fs.symlinkSync('/etc', linkPath);
  assert.throws(
    () =>
      updaterConfig.resolvePackagedInitialWorkspace({
        env: {},
        isPackaged: true,
        cwd: '/',
        homeDir,
      }),
    /symlink/i,
  );

  // Also refuse dangling symlinks.
  fs.rmSync(linkPath);
  fs.symlinkSync(path.join(homeDir, 'does-not-exist'), linkPath);
  assert.throws(
    () =>
      updaterConfig.resolvePackagedInitialWorkspace({
        env: {},
        isPackaged: true,
        cwd: '/',
        homeDir,
      }),
    /symlink/i,
  );
});

test('resolvePackagedInitialWorkspace refuses regular file at <homeDir>/.agi-stack', (t) => {
  const homeDir = makeTempDir(t, 'agistack-ws-file-');
  fs.writeFileSync(path.join(homeDir, '.agi-stack'), 'not-a-directory', 'utf8');

  assert.throws(
    () =>
      updaterConfig.resolvePackagedInitialWorkspace({
        env: {},
        isPackaged: true,
        cwd: '/',
        homeDir,
      }),
    /not a directory/i,
  );
});

test('resolvePackagedInitialWorkspace preserves isProtectedWorkspaceRoot boundary for protected homeDir', (t) => {
  const tempRoot = makeTempDir(t, 'agistack-ws-protected-');
  const symlinkedHome = path.join(tempRoot, 'etc-link');
  fs.symlinkSync('/etc', symlinkedHome);

  for (const badHome of ['/', '/etc', '/root', symlinkedHome]) {
    assert.throws(
      () =>
        updaterConfig.resolvePackagedInitialWorkspace({
          env: {},
          isPackaged: true,
          cwd: '/',
          homeDir: badHome,
          platform: 'linux',
        }),
      /protected/i,
      `must reject protected homeDir ${badHome}`,
    );
  }
});

test('readBuildMeta parses valid build-meta.json and falls back safely on missing or corrupt files', (t) => {
  const resourcesDir = makeTempDir(t, 'agistack-meta-');

  // Missing file -> safe defaults
  assert.deepEqual(updaterConfig.readBuildMeta(resourcesDir), {
    osSigned: false,
    releaseRepo: updaterConfig.DEFAULT_UPDATE_RELEASE_REPO,
    channel: 'latest',
  });

  // Valid full metadata
  fs.writeFileSync(
    path.join(resourcesDir, updaterConfig.BUILD_META_FILE),
    JSON.stringify({
      osSigned: true,
      releaseRepo: 'acme/desktop-releases',
      channel: 'latest-arm64',
      targetArch: 'arm64',
    }),
    'utf8',
  );
  assert.deepEqual(updaterConfig.readBuildMeta(resourcesDir), {
    osSigned: true,
    releaseRepo: 'acme/desktop-releases',
    channel: 'latest-arm64',
    targetArch: 'arm64',
  });

  // Invalid individual fields are sanitized fail-closed
  fs.writeFileSync(
    path.join(resourcesDir, updaterConfig.BUILD_META_FILE),
    JSON.stringify({
      osSigned: 'true',
      releaseRepo: '../evil',
      channel: 'beta',
      targetArch: '   ',
    }),
    'utf8',
  );
  assert.deepEqual(updaterConfig.readBuildMeta(resourcesDir), {
    osSigned: false,
    releaseRepo: updaterConfig.DEFAULT_UPDATE_RELEASE_REPO,
    channel: 'latest',
  });

  // Malformed JSON -> safe defaults
  fs.writeFileSync(path.join(resourcesDir, updaterConfig.BUILD_META_FILE), '{not-valid-json', 'utf8');
  assert.deepEqual(updaterConfig.readBuildMeta(resourcesDir), {
    osSigned: false,
    releaseRepo: updaterConfig.DEFAULT_UPDATE_RELEASE_REPO,
    channel: 'latest',
  });

  // Unreadable path (directory instead of file) -> safe defaults
  const dirResources = makeTempDir(t, 'agistack-meta-dir-');
  fs.mkdirSync(path.join(dirResources, updaterConfig.BUILD_META_FILE));
  assert.deepEqual(updaterConfig.readBuildMeta(dirResources), {
    osSigned: false,
    releaseRepo: updaterConfig.DEFAULT_UPDATE_RELEASE_REPO,
    channel: 'latest',
  });
});

test('detectUpdateCapability handles unpackaged mode, test feed override, and explicit disable flags', (t) => {
  const resDir = makeTempDir(t, 'agistack-cap-base-');
  fs.writeFileSync(
    path.join(resDir, updaterConfig.BUILD_META_FILE),
    JSON.stringify({ osSigned: true, releaseRepo: 's1366560/agi-demos-releases', channel: 'latest' }),
    'utf8',
  );

  // Unpackaged without test feed override -> disabled
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: false,
      platform: 'darwin',
      execPath: '/tmp/Electron',
      resourcesPath: resDir,
      env: {},
      argv: [],
    }),
    'disabled',
  );

  // Unpackaged with test feed override -> auto (for local test harness)
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: false,
      platform: 'linux',
      execPath: '/tmp/electron',
      resourcesPath: resDir,
      env: {},
      argv: [],
      hasTestFeedOverride: true,
    }),
    'auto',
  );

  // Explicit env disable flag overrides packaged and test feed override
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'linux',
      execPath: '/tmp/app',
      resourcesPath: resDir,
      env: { APPIMAGE: '/opt/AGI-Stack.AppImage', AGISTACK_DISABLE_AUTO_UPDATE: '1' },
      argv: [],
    }),
    'disabled',
  );
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: false,
      platform: 'linux',
      execPath: '/tmp/app',
      resourcesPath: resDir,
      env: { AGISTACK_DISABLE_AUTO_UPDATE: '1' },
      argv: [],
      hasTestFeedOverride: true,
    }),
    'disabled',
  );

  // Explicit CLI flag overrides packaged and test feed override
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'darwin',
      execPath: '/Applications/AGI Stack.app/Contents/MacOS/AGI Stack',
      resourcesPath: resDir,
      env: {},
      argv: ['agistack', '--disable-auto-update'],
    }),
    'disabled',
  );
});

test('detectUpdateCapability evaluates win32, linux, and darwin packaged rules', (t) => {
  // win32: requires Uninstall AGI Stack.exe beside execPath AND no PORTABLE_EXECUTABLE_FILE
  const winDir = makeTempDir(t, 'agistack-cap-win-');
  const winExe = path.join(winDir, 'AGI Stack.exe');
  fs.writeFileSync(winExe, '', 'utf8');

  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'win32',
      execPath: winExe,
      resourcesPath: winDir,
      env: {},
      argv: [],
    }),
    'notify-only',
  );

  fs.writeFileSync(path.join(winDir, 'Uninstall AGI Stack.exe'), '', 'utf8');
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'win32',
      execPath: winExe,
      resourcesPath: winDir,
      env: {},
      argv: [],
    }),
    'auto',
  );

  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'win32',
      execPath: winExe,
      resourcesPath: winDir,
      env: { PORTABLE_EXECUTABLE_FILE: 'C:\\Portable\\AGI Stack.exe' },
      argv: [],
    }),
    'notify-only',
  );

  // linux: requires non-empty env.APPIMAGE
  const linuxRes = makeTempDir(t, 'agistack-cap-linux-');
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'linux',
      execPath: '/tmp/.mount/agistack',
      resourcesPath: linuxRes,
      env: { APPIMAGE: '/home/user/AGI-Stack.AppImage' },
      argv: [],
    }),
    'auto',
  );
  for (const env of [{}, { APPIMAGE: '' }, { APPIMAGE: '   ' }]) {
    assert.equal(
      updaterConfig.detectUpdateCapability({
        isPackaged: true,
        platform: 'linux',
        execPath: '/usr/bin/agistack',
        resourcesPath: linuxRes,
        env,
        argv: [],
      }),
      'notify-only',
    );
  }

  // darwin: requires build-meta.json with osSigned: true
  const macRes = makeTempDir(t, 'agistack-cap-mac-');
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'darwin',
      execPath: '/Applications/AGI Stack.app/Contents/MacOS/AGI Stack',
      resourcesPath: macRes,
      env: {},
      argv: [],
    }),
    'notify-only',
  );

  fs.writeFileSync(
    path.join(macRes, updaterConfig.BUILD_META_FILE),
    JSON.stringify({ osSigned: false, releaseRepo: 's1366560/agi-demos-releases', channel: 'latest' }),
    'utf8',
  );
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'darwin',
      execPath: '/Applications/AGI Stack.app/Contents/MacOS/AGI Stack',
      resourcesPath: macRes,
      env: {},
      argv: [],
    }),
    'notify-only',
  );

  fs.writeFileSync(
    path.join(macRes, updaterConfig.BUILD_META_FILE),
    JSON.stringify({ osSigned: true, releaseRepo: 's1366560/agi-demos-releases', channel: 'latest' }),
    'utf8',
  );
  assert.equal(
    updaterConfig.detectUpdateCapability({
      isPackaged: true,
      platform: 'darwin',
      execPath: '/Applications/AGI Stack.app/Contents/MacOS/AGI Stack',
      resourcesPath: macRes,
      env: {},
      argv: [],
    }),
    'auto',
  );
});

test('compareSemver and isNewerVersion enforce SemVer 2.0.0 precedence and optional v prefix', () => {
  const ordered = [
    '0.3.0-beta.1',
    '0.3.0-beta.2',
    '0.3.0-beta.10',
    '0.3.0',
    '0.3.1-beta.1',
    '1.0.0',
  ];

  for (let i = 0; i < ordered.length; i += 1) {
    for (let j = 0; j < ordered.length; j += 1) {
      const cmp = updaterConfig.compareSemver(ordered[i], ordered[j]);
      assert.equal(
        Math.sign(cmp),
        Math.sign(i - j),
        `compareSemver(${ordered[i]}, ${ordered[j]}) expected sign ${Math.sign(i - j)}, got ${cmp}`,
      );
      assert.equal(
        updaterConfig.isNewerVersion(ordered[j], ordered[i]),
        j > i,
        `isNewerVersion(${ordered[j]}, ${ordered[i]}) expected ${j > i}`,
      );
    }
  }

  // Optional single leading v and build metadata handling
  assert.equal(updaterConfig.compareSemver('v0.3.0', '0.3.0'), 0);
  assert.equal(updaterConfig.compareSemver('0.3.0+build.1', 'v0.3.0+build.99'), 0);
  assert.equal(updaterConfig.compareSemver('0.3.0-1', '0.3.0-alpha') < 0, true);
  assert.equal(updaterConfig.compareSemver('0.3.0-beta', '0.3.0-beta.1') < 0, true);
  assert.equal(updaterConfig.isNewerVersion('v0.3.1', '0.3.0'), true);
  assert.equal(updaterConfig.isNewerVersion('v0.3.0', '0.3.0'), false);
  assert.equal(updaterConfig.isNewerVersion('0.2.9', '0.3.0'), false);

  // Malformed versions: compareSemver throws, isNewerVersion returns false
  for (const invalid of ['', 'not-a-semver', 'vv0.3.0', '0.3', '01.2.3', '0.3.0-beta.01', '0.3.0/evil']) {
    assert.throws(() => updaterConfig.compareSemver(invalid, '0.3.0'));
    assert.equal(updaterConfig.isNewerVersion(invalid, '0.3.0'), false);
    assert.equal(updaterConfig.isNewerVersion('0.3.0', invalid), false);
  }
});

test('loadUpdatePreferences and saveUpdatePreferences default, round-trip, and sanitize invalid fields', (t) => {
  const dataDir = makeTempDir(t, 'agistack-prefs-');

  // Missing file -> defaults
  assert.deepEqual(updaterConfig.loadUpdatePreferences(dataDir), {
    track: 'stable',
    autoCheck: true,
    autoDownload: true,
  });

  // Corrupt JSON -> defaults
  const prefsFile = path.join(dataDir, updaterConfig.UPDATE_PREFERENCES_FILE);
  fs.writeFileSync(prefsFile, '{broken', 'utf8');
  assert.deepEqual(updaterConfig.loadUpdatePreferences(dataDir), {
    track: 'stable',
    autoCheck: true,
    autoDownload: true,
  });

  // Round-trip beta preferences
  const saved = updaterConfig.saveUpdatePreferences(dataDir, {
    track: 'beta',
    autoCheck: false,
    autoDownload: false,
  });
  assert.deepEqual(saved, {
    track: 'beta',
    autoCheck: false,
    autoDownload: false,
  });
  assert.deepEqual(updaterConfig.loadUpdatePreferences(dataDir), {
    track: 'beta',
    autoCheck: false,
    autoDownload: false,
  });

  // Sanitizes invalid fields on disk back to defaults
  fs.writeFileSync(
    prefsFile,
    JSON.stringify({ track: 'nightly', autoCheck: 'yes', autoDownload: 0, extra: 42 }),
    'utf8',
  );
  assert.deepEqual(updaterConfig.loadUpdatePreferences(dataDir), {
    track: 'stable',
    autoCheck: true,
    autoDownload: true,
  });

  // Sanitizes invalid runtime fields passed to saveUpdatePreferences
  const nestedDir = path.join(dataDir, 'nested', 'dir');
  const sanitized = updaterConfig.saveUpdatePreferences(nestedDir, {
    track: 'canary',
    autoCheck: false,
    autoDownload: 'nope',
  });
  assert.deepEqual(sanitized, {
    track: 'stable',
    autoCheck: false,
    autoDownload: true,
  });
  assert.deepEqual(updaterConfig.loadUpdatePreferences(nestedDir), {
    track: 'stable',
    autoCheck: false,
    autoDownload: true,
  });

  // Refuses symlinked update-preferences.json on save and falls back to defaults on load
  const symlinkDir = makeTempDir(t, 'agistack-prefs-symlink-');
  const outsideFile = path.join(dataDir, 'outside.json');
  fs.writeFileSync(outsideFile, JSON.stringify({ track: 'beta', autoCheck: false, autoDownload: false }), 'utf8');
  fs.symlinkSync(outsideFile, path.join(symlinkDir, updaterConfig.UPDATE_PREFERENCES_FILE));
  assert.deepEqual(updaterConfig.loadUpdatePreferences(symlinkDir), {
    track: 'stable',
    autoCheck: true,
    autoDownload: true,
  });
  assert.throws(
    () =>
      updaterConfig.saveUpdatePreferences(symlinkDir, {
        track: 'beta',
        autoCheck: false,
        autoDownload: false,
      }),
    /non-regular/i,
  );
});

test('buildReleaseTagUrl normalizes v-prefix and rejects invalid repo slugs or versions', () => {
  assert.equal(
    updaterConfig.buildReleaseTagUrl('s1366560/agi-demos-releases', '0.3.0'),
    'https://github.com/s1366560/agi-demos-releases/releases/tag/v0.3.0',
  );
  assert.equal(
    updaterConfig.buildReleaseTagUrl('s1366560/agi-demos-releases', 'v0.3.0'),
    'https://github.com/s1366560/agi-demos-releases/releases/tag/v0.3.0',
  );
  assert.equal(
    updaterConfig.buildReleaseTagUrl('s1366560/agi-demos-releases', '0.3.0-beta.2'),
    'https://github.com/s1366560/agi-demos-releases/releases/tag/v0.3.0-beta.2',
  );
  assert.equal(
    updaterConfig.buildReleaseTagUrl('s1366560/agi-demos-releases', 'v0.3.0-beta.2'),
    'https://github.com/s1366560/agi-demos-releases/releases/tag/v0.3.0-beta.2',
  );

  for (const badRepo of [
    '',
    'agi-demos-releases',
    'a/b/c',
    's1366560/agi demos',
    ' s1366560/agi-demos-releases',
    '../evil',
    's1366560/..',
    's1366560/agi..demos',
    '/agi-demos-releases',
    's1366560/',
    'https://github.com/s1366560/agi-demos-releases',
  ]) {
    assert.throws(
      () => updaterConfig.buildReleaseTagUrl(badRepo, '0.3.0'),
      /release repo/i,
      `must reject invalid repo slug: ${JSON.stringify(badRepo)}`,
    );
  }

  for (const badVersion of [
    '',
    'vv0.3.0',
    '0.3.0/evil',
    '../0.3.0',
    '0.3.0..1',
    '0.3.0?foo=bar',
    '0.3.0#frag',
    '0.3.0 beta',
    'latest',
  ]) {
    assert.throws(
      () => updaterConfig.buildReleaseTagUrl('s1366560/agi-demos-releases', badVersion),
      /version/i,
      `must reject invalid version: ${JSON.stringify(badVersion)}`,
    );
  }
});
