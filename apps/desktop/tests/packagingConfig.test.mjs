import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, '..');

function loadBuilderTools() {
  const desktopRequire = createRequire(path.join(desktopDir, 'package.json'));
  const builderEntry = desktopRequire.resolve('electron-builder');
  const builderRequire = createRequire(builderEntry);
  const appBuilderLibEntry = builderRequire.resolve('app-builder-lib');
  const appBuilderRequire = createRequire(appBuilderLibEntry);
  const yaml = appBuilderRequire('js-yaml');
  const { validateConfiguration } = builderRequire('app-builder-lib/out/util/config/config');
  const { createClient } = desktopRequire('electron-updater/out/providerFactory');
  return { yaml, validateConfiguration, createClient };
}

function hasTarget(targets, expected) {
  assert.ok(Array.isArray(targets), `expected target array containing ${expected}`);
  return targets.some((entry) =>
    typeof entry === 'string' ? entry === expected : entry && entry.target === expected,
  );
}

test('apps/desktop/package.json declares packaging dependencies, metadata, scripts, and zero keychain deps', () => {
  const pkgPath = path.join(desktopDir, 'package.json');
  const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));

  assert.match(
    String(pkg.dependencies?.['electron-updater'] ?? ''),
    /^\^6\.8\./,
    'dependencies["electron-updater"] must match ^6.8.',
  );
  assert.match(
    String(pkg.devDependencies?.['electron-builder'] ?? ''),
    /^\^26\.18\./,
    'devDependencies["electron-builder"] must match ^26.18.',
  );

  for (const field of ['description', 'homepage', 'author']) {
    const val = pkg[field];
    const nonEmpty =
      (typeof val === 'string' && val.trim().length > 0) ||
      (typeof val === 'object' && val !== null && typeof val.name === 'string' && val.name.trim().length > 0);
    assert.ok(nonEmpty, `package.json must declare non-empty ${field}`);
  }

  assert.equal(typeof pkg.scripts?.['pack:dir'], 'string', 'package.json must define scripts["pack:dir"]');
  assert.ok(pkg.scripts['pack:dir'].trim().length > 0, 'scripts["pack:dir"] must be non-empty');
  assert.ok(pkg.scripts['pack:dir'].includes('--publish never'), 'scripts["pack:dir"] must pass --publish never');

  const forbidden = new Set(['keyring', 'keytar', 'secret-service', 'oo7', 'security-framework']);
  for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
    for (const depName of Object.keys(pkg[section] ?? {})) {
      assert.ok(!forbidden.has(depName), `forbidden OS keychain dependency "${depName}" in ${section}`);
    }
  }
});

test('apps/desktop/electron-builder.yml validates against electron-builder schema and defines canonical packaging rules', async () => {
  const configPath = path.join(desktopDir, 'electron-builder.yml');
  assert.ok(fs.existsSync(configPath), 'apps/desktop/electron-builder.yml must exist');

  const { yaml, validateConfiguration, createClient } = loadBuilderTools();
  const config = yaml.load(fs.readFileSync(configPath, 'utf8'));
  assert.equal(typeof config, 'object');
  assert.ok(config !== null);

  // Validate directly against installed app-builder-lib/scheme.json (zero unknown properties).
  await validateConfiguration(config, { isEnabled: false, add() {} });

  assert.equal(config.appId, 'com.agistack.desktop');
  assert.equal(config.productName, 'AGI Stack');
  assert.equal(config.toolsets?.appimage, '1.0.3');
  assert.equal(config.toolsets?.winCodeSign, '1.1.0');

  assert.ok(Array.isArray(config.publish) && config.publish.length > 0, 'publish must be a non-empty array');
  const pub = config.publish[0];
  assert.equal(pub.provider, 'github');
  assert.equal(pub.owner, 's1366560');
  assert.equal(pub.repo, 'agi-stack-releases');
  assert.equal(pub.vPrefixedTagName, true);
  assert.equal(pub.releaseType, 'release');

  // app-builder-lib@26.18.1 forbids useMultipleRangeRequest on root and GithubOptions;
  // verify electron-updater's GitHubProvider enforces isUseMultipleRangeRequest === false.
  assert.equal(config.useMultipleRangeRequest, undefined);
  assert.equal(pub.useMultipleRangeRequest, undefined);
  const provider = createClient(pub, {}, { executor: {}, isUseMultipleRangeRequest: true });
  assert.equal(provider.isUseMultipleRangeRequest, false);

  assert.equal(config.nsis?.differentialPackage, true);
  assert.equal(config.nsis?.deleteAppDataOnUninstall, false);
  assert.equal(config.nsis?.oneClick, false);
  assert.equal(config.nsis?.allowToChangeInstallationDirectory, true);
  assert.equal(config.nsis?.perMachine, false);
  assert.match(
    String(config.nsis?.guid ?? ''),
    /^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i,
    'nsis.guid must be a pinned deterministic UUIDv5',
  );

  assert.equal(config.dmg?.writeUpdateInfo, false);
  assert.equal(config.mac?.hardenedRuntime, true);
  assert.equal(config.mac?.entitlements, 'build/entitlements.mac.plist');
  assert.equal(config.mac?.entitlementsInherit, 'build/entitlements.mac.plist');
  assert.equal(config.mac?.artifactName, 'AGI-Stack-${version}-mac-${arch}.${ext}');
  assert.ok(hasTarget(config.mac?.target, 'dmg'), 'mac.target must include dmg');
  assert.ok(hasTarget(config.mac?.target, 'zip'), 'mac.target must include zip');

  assert.equal(config.win?.artifactName, 'AGI-Stack-Setup-${version}-${arch}.${ext}');
  assert.ok(hasTarget(config.win?.target, 'nsis'), 'win.target must include nsis');
  assert.deepEqual(config.win?.signtoolOptions?.signingHashAlgorithms, ['sha256']);

  assert.equal(config.linux?.executableName, 'agi-stack');
  assert.equal(config.linux?.artifactName, 'AGI-Stack-${version}-linux-${arch}.${ext}');
  assert.ok(hasTarget(config.linux?.target, 'AppImage'), 'linux.target must include AppImage');

  assert.ok(Array.isArray(config.extraResources), 'extraResources must be an array');
  const binRes = config.extraResources.find((r) => r && r.from === 'staged/bin' && r.to === '.');
  assert.ok(binRes, 'extraResources must map staged/bin -> .');
  const binFilter = Array.isArray(binRes.filter) ? binRes.filter : [binRes.filter];
  assert.ok(binFilter.includes('agistack-host'), 'staged/bin filter must include agistack-host');
  assert.ok(binFilter.includes('agistack-host.exe'), 'staged/bin filter must include agistack-host.exe');
  assert.ok(binFilter.includes('agistack-plugin-host'), 'staged/bin filter must include agistack-plugin-host');
  assert.ok(binFilter.includes('agistack-plugin-host.exe'), 'staged/bin filter must include agistack-plugin-host.exe');

  assert.ok(
    config.extraResources.some((r) => r && r.from === 'staged/web-dist' && r.to === 'web-dist'),
    'extraResources must map staged/web-dist -> web-dist',
  );
  assert.ok(
    config.extraResources.some((r) => r && r.from === 'staged/build-meta.json' && r.to === 'build-meta.json'),
    'extraResources must map staged/build-meta.json -> build-meta.json',
  );

  assert.ok(Array.isArray(config.files), 'files must be an array');
  for (const requiredFile of ['dist/**/*', 'update-trusted-keys.json', 'package.json']) {
    assert.ok(config.files.includes(requiredFile), `files must include ${requiredFile}`);
  }
});

test('apps/desktop/update-trusted-keys.json contains valid bootstrapped Ed25519 trust store entries', () => {
  const keysPath = path.join(desktopDir, 'update-trusted-keys.json');
  assert.ok(fs.existsSync(keysPath), 'apps/desktop/update-trusted-keys.json must exist');
  const parsed = JSON.parse(fs.readFileSync(keysPath, 'utf8'));
  assert.equal(typeof parsed, 'object');
  assert.ok(parsed !== null && !Array.isArray(parsed));
  const entries = Object.entries(parsed);
  assert.ok(entries.length >= 1, 'update-trusted-keys.json must contain at least one trusted release key');
  for (const [keyId, entry] of entries) {
    assert.match(keyId, /^[0-9a-f]{32}$/, `invalid key_id: ${keyId}`);
    assert.equal(typeof entry, 'object');
    assert.ok(entry !== null && !Array.isArray(entry));
    assert.ok(
      Object.keys(entry).every((k) => k === 'public_key_ed25519' || k === 'label'),
      `unexpected keys in trust-store entry ${keyId}`,
    );
    assert.equal(typeof entry.public_key_ed25519, 'string');
    if (entry.label !== undefined) assert.equal(typeof entry.label, 'string');
    const rawPub = Buffer.from(entry.public_key_ed25519, 'base64');
    assert.equal(rawPub.byteLength, 32, `public_key_ed25519 for ${keyId} must be 32 raw bytes`);
    assert.equal(rawPub.toString('base64'), entry.public_key_ed25519, `public_key_ed25519 for ${keyId} must be canonical base64`);
    const derivedKeyId = crypto.createHash('sha256').update(rawPub).digest('hex').slice(0, 32);
    assert.equal(derivedKeyId, keyId, `key_id ${keyId} must match sha256(rawPub)[0..32]`);
  }
});

test('apps/desktop/build/entitlements.mac.plist and docs/desktop-signing.md accurately reflect current macOS packaging permissions', () => {
  const plistPath = path.join(desktopDir, 'build/entitlements.mac.plist');
  assert.ok(fs.existsSync(plistPath), 'apps/desktop/build/entitlements.mac.plist must exist');
  const content = fs.readFileSync(plistPath, 'utf8');

  // Hardened Runtime code-signing entitlements currently declared (any tightening requires human security review).
  const hardenedRuntimeKeys = [
    'com.apple.security.cs.allow-jit',
    'com.apple.security.cs.allow-unsigned-executable-memory',
    'com.apple.security.cs.disable-library-validation',
  ];
  // App Sandbox network entitlements retained as non-sandbox no-op declarations pending human review.
  const appSandboxNetworkKeys = [
    'com.apple.security.network.client',
    'com.apple.security.network.server',
  ];
  for (const key of [...hardenedRuntimeKeys, ...appSandboxNetworkKeys]) {
    const pattern = new RegExp(`<key>${key.replaceAll('.', '\\.')}</key>\\s*<true\\s*/>`);
    assert.match(content, pattern, `entitlements.mac.plist must keep declared baseline key ${key}`);
  }
  assert.doesNotMatch(
    content,
    /<key>com\.apple\.security\.app-sandbox<\/key>/,
    'Developer ID build must not claim App Sandbox unless explicitly enabled and reviewed',
  );

  // Confirm packaged electron-builder.yml does not declare undocumented macOS TCC usage descriptions.
  const { yaml } = loadBuilderTools();
  const builderConfig = yaml.load(fs.readFileSync(path.join(desktopDir, 'electron-builder.yml'), 'utf8'));
  const extendInfo = builderConfig?.mac?.extendInfo ?? {};
  for (const tccKey of [
    'NSCameraUsageDescription',
    'NSMicrophoneUsageDescription',
    'NSScreenCaptureUsageDescription',
    'NSAppleEventsUsageDescription',
  ]) {
    assert.equal(extendInfo[tccKey], undefined, `electron-builder.yml must not declare undocumented ${tccKey}`);
  }

  // Confirm docs/desktop-signing.md documents the actual packaged permission inventory and both embedded binaries.
  const signingDocPath = path.resolve(desktopDir, '../../docs/desktop-signing.md');
  const signingDoc = fs.readFileSync(signingDocPath, 'utf8');
  assert.match(signingDoc, /Packaged OS Permissions & Entitlements Inventory/);
  assert.match(signingDoc, /com\.apple\.security\.cs\.allow-jit/);
  assert.match(signingDoc, /com\.apple\.security\.cs\.disable-library-validation/);
  assert.match(signingDoc, /com\.apple\.security\.network\.client/);
  assert.match(signingDoc, /com\.apple\.security\.app-sandbox/);
  assert.match(signingDoc, /clipboard-sanitized-write/);
  assert.match(signingDoc, /desktop:open-in-app/);
  assert.match(signingDoc, /Contents\/Resources\/agistack-plugin-host/);
  assert.match(signingDoc, /resources\/agistack-plugin-host\.exe/);
});

test('apps/desktop/build/icons assets exist with valid binary signatures and dimensions', () => {
  const iconsDir = path.join(desktopDir, 'build/icons');

  const svgPath = path.join(iconsDir, 'icon.svg');
  assert.ok(fs.existsSync(svgPath), 'icon.svg must exist');
  assert.match(fs.readFileSync(svgPath, 'utf8'), /<svg\b/, 'icon.svg must contain an <svg> element');

  const pngBuf = fs.readFileSync(path.join(iconsDir, 'icon.png'));
  assert.equal(pngBuf.subarray(0, 8).toString('hex'), '89504e470d0a1a0a', 'icon.png must start with PNG magic bytes');
  assert.equal(pngBuf.readUInt32BE(16), 512, 'icon.png width must be 512');
  assert.equal(pngBuf.readUInt32BE(20), 512, 'icon.png height must be 512');

  const icoBuf = fs.readFileSync(path.join(iconsDir, 'icon.ico'));
  assert.equal(icoBuf.subarray(0, 4).toString('hex'), '00000100', 'icon.ico must start with ICO header 00000100');
  const icoCount = icoBuf.readUInt16LE(4);
  assert.ok(icoCount >= 1, 'icon.ico must include at least one icon image');

  const icnsBuf = fs.readFileSync(path.join(iconsDir, 'icon.icns'));
  assert.equal(icnsBuf.subarray(0, 4).toString('hex'), '69636e73', 'icon.icns must start with ICNS magic "icns"');
  assert.equal(icnsBuf.readUInt32BE(4), icnsBuf.length, 'icon.icns header length must match file size');
  assert.ok(icnsBuf.includes(Buffer.from('ic09', 'ascii')), 'icon.icns must include ic09 (512x512) PNG chunk');
});
