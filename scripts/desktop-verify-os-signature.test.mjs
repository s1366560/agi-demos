import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  MACOS_OS_SIGNING_BLOCKERS,
  WINDOWS_OS_SIGNING_BLOCKERS,
  formatMarkdownSummary,
  parseAuthenticodeJson,
  parseCodesignDetails,
  parseSpctlAssessment,
  verifyLinuxArtifacts,
  verifyMacOsArtifacts,
  verifyWindowsArtifacts,
} from './desktop-verify-os-signature.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.join(__dirname, 'desktop-verify-os-signature.mjs');

function makeTempDir(t, prefix = 'agistack-os-sig-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function createFakeMacApp(rootDir, { withCodeResources = true, withHost = true, withPluginHost = true } = {}) {
  const appPath = path.join(rootDir, 'AGI Stack.app');
  fs.mkdirSync(path.join(appPath, 'Contents', 'MacOS'), { recursive: true });
  fs.mkdirSync(path.join(appPath, 'Contents', 'Resources'), { recursive: true });
  fs.writeFileSync(path.join(appPath, 'Contents', 'MacOS', 'AGI Stack'), Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]));
  if (withHost) {
    fs.writeFileSync(path.join(appPath, 'Contents', 'Resources', 'agistack-host'), Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]));
  }
  if (withPluginHost) {
    fs.writeFileSync(path.join(appPath, 'Contents', 'Resources', 'agistack-plugin-host'), Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]));
  }
  if (withCodeResources) {
    fs.mkdirSync(path.join(appPath, 'Contents', '_CodeSignature'), { recursive: true });
    fs.writeFileSync(path.join(appPath, 'Contents', '_CodeSignature', 'CodeResources'), '<plist></plist>\n', 'utf8');
  }
  return appPath;
}

const ADHOC_CODESIGN_DVV = [
  'Executable=/tmp/AGI Stack.app/Contents/MacOS/AGI Stack',
  'Identifier=com.agistack.desktop',
  'Format=app bundle with Mach-O thin (arm64)',
  'CodeDirectory v=20400 size=420 flags=0x2(adhoc) hashes=7+7 location=embedded',
  'Signature=adhoc',
  'Info.plist entries=22',
  'TeamIdentifier=not set',
  'Sealed Resources version=2 rules=13 files=204',
  'Timestamp=none',
].join('\n');

const DEVID_CODESIGN_DVV = [
  'Executable=/tmp/AGI Stack.app/Contents/MacOS/AGI Stack',
  'Identifier=com.agistack.desktop',
  'Format=app bundle with Mach-O thin (arm64)',
  'CodeDirectory v=20500 size=512 flags=0x10000(runtime) hashes=9+7 location=embedded',
  'Authority=Developer ID Application: AGI Stack Inc. (ABCDE12345)',
  'Authority=Developer ID Certification Authority',
  'Authority=Apple Root CA',
  'Timestamp=Dec 22, 2026 at 10:00:00 AM',
  'TeamIdentifier=ABCDE12345',
  'Sealed Resources version=2 rules=13 files=204',
].join('\n');

test('parseCodesignDetails, parseSpctlAssessment, and parseAuthenticodeJson parse ad-hoc and certified outputs accurately', () => {
  const adhoc = parseCodesignDetails(ADHOC_CODESIGN_DVV);
  assert.equal(adhoc.identifier, 'com.agistack.desktop');
  assert.equal(adhoc.signatureType, 'adhoc');
  assert.deepEqual(adhoc.authorities, []);
  assert.equal(adhoc.teamIdentifier, null);
  assert.equal(adhoc.hasHardenedRuntime, false);
  assert.equal(adhoc.timestamp, 'none');

  const devid = parseCodesignDetails(DEVID_CODESIGN_DVV);
  assert.equal(devid.signatureType, 'certificate');
  assert.equal(devid.authorities[0], 'Developer ID Application: AGI Stack Inc. (ABCDE12345)');
  assert.equal(devid.teamIdentifier, 'ABCDE12345');
  assert.equal(devid.hasHardenedRuntime, true);
  assert.equal(devid.timestamp, 'Dec 22, 2026 at 10:00:00 AM');

  assert.deepEqual(
    parseSpctlAssessment({ status: 0, stdout: '', stderr: '/tmp/AGI Stack.app: accepted\nsource=Notarized Developer ID\n' }),
    {
      accepted: true,
      source: 'Notarized Developer ID',
      exitCode: 0,
      raw: '/tmp/AGI Stack.app: accepted\nsource=Notarized Developer ID',
    },
  );
  const rejected = parseSpctlAssessment({
    status: 3,
    stdout: '',
    stderr: '/tmp/AGI Stack.app: rejected\nsource=no usable signature\n',
  });
  assert.equal(rejected.accepted, false);
  assert.equal(rejected.source, 'no usable signature');

  const auth = parseAuthenticodeJson(
    JSON.stringify({
      Status: 'Valid',
      StatusMessage: 'Signature verified.',
      Subject: 'CN=AGI Stack Inc., O=AGI Stack Inc.',
      Thumbprint: 'ABCDEF',
      TimestampSubject: 'CN=DigiCert Timestamp',
    }),
  );
  assert.equal(auth.status, 'Valid');
  assert.equal(auth.subject, 'CN=AGI Stack Inc., O=AGI Stack Inc.');
});

test('verifyMacOsArtifacts catches missing top-level _CodeSignature/CodeResources (beta.1 regression)', (t) => {
  const work = makeTempDir(t);
  const appPath = createFakeMacApp(work, { withCodeResources: false, withHost: true });

  const res = verifyMacOsArtifacts({
    appPath,
    osSigned: false,
    requireOsTrust: false,
    execFn: (cmd, args) => {
      if (cmd === 'codesign' && args.includes('--deep')) {
        return { status: 1, stdout: '', stderr: 'code object is not signed at all' };
      }
      if (cmd === 'codesign' && args.includes('-dvv')) {
        return { status: 1, stdout: '', stderr: 'code object is not signed at all' };
      }
      if (cmd === 'codesign') return { status: 0, stdout: '', stderr: '' };
      if (cmd === 'spctl') return { status: 3, stdout: '', stderr: 'AGI Stack.app: rejected\nsource=no usable signature' };
      if (cmd === 'xcrun') return { status: 65, stdout: '', stderr: 'The validate action worked, no ticket' };
      throw new Error(`unexpected cmd ${cmd}`);
    },
  });

  assert.equal(res.ok, false);
  assert.equal(res.artifactIntegrity.passed, false);
  assert.equal(res.osSecurityPolicy.ready, false);
  assert.ok(res.errors.some((e) => /_CodeSignature\/CodeResources/.test(e)));
  assert.ok(res.errors.some((e) => /codesign --verify --deep --strict/.test(e)));
});

test('verifyMacOsArtifacts separates ad-hoc bundle integrity from blocked Gatekeeper policy on osSigned=false', (t) => {
  const work = makeTempDir(t);
  const appPath = createFakeMacApp(work, { withCodeResources: true, withHost: true });
  const zipPath = path.join(work, 'AGI-Stack-0.2.0-beta.1-mac-arm64.zip');
  const dmgPath = path.join(work, 'AGI-Stack-0.2.0-beta.1-mac-arm64.dmg');
  fs.writeFileSync(zipPath, Buffer.from('PK\x03\x04fakezip'));
  fs.writeFileSync(dmgPath, Buffer.from('fakedmgdata'));

  const execFn = (cmd, args) => {
    if (cmd === 'ditto') {
      createFakeMacApp(args[3], { withCodeResources: true, withHost: true });
      return { status: 0, stdout: '', stderr: '' };
    }
    if (cmd === 'codesign' && args.includes('-dvv')) return { status: 0, stdout: '', stderr: ADHOC_CODESIGN_DVV };
    if (cmd === 'codesign' && args.includes('--verify')) return { status: 0, stdout: '', stderr: 'valid on disk' };
    if (cmd === 'spctl') return { status: 3, stdout: '', stderr: 'AGI Stack.app: rejected\nsource=no usable signature' };
    if (cmd === 'xcrun') return { status: 65, stdout: '', stderr: 'does not have a ticket stapled' };
    throw new Error(`unexpected command: ${cmd} ${args.join(' ')}`);
  };

  // With requireOsTrust=false, structural integrity passes while OS Gatekeeper policy stays explicitly blocked.
  const adhocOk = verifyMacOsArtifacts({ appPath, zipPath, dmgPath, osSigned: false, requireOsTrust: false, execFn });
  assert.equal(adhocOk.ok, true, `unexpected errors: ${adhocOk.errors.join('; ')}`);
  assert.equal(adhocOk.artifactIntegrity.passed, true);
  assert.equal(adhocOk.artifactIntegrity.signingMode, 'ad-hoc');
  assert.equal(adhocOk.artifactIntegrity.targets.length, 2);
  assert.equal(adhocOk.osSecurityPolicy.ready, false);
  assert.equal(adhocOk.osSecurityPolicy.gatekeeperAccepted, false);
  assert.equal(adhocOk.osSecurityPolicy.notarizedStapled, false);
  assert.deepEqual(adhocOk.osSecurityPolicy.blockers, [...MACOS_OS_SIGNING_BLOCKERS]);

  // Same artifact MUST fail closed when normal OS security trust is required (--require-os-trust true).
  const strictFail = verifyMacOsArtifacts({ appPath, zipPath, dmgPath, osSigned: false, requireOsTrust: true, execFn });
  assert.equal(strictFail.ok, false);
  assert.equal(strictFail.artifactIntegrity.passed, true);
  assert.equal(strictFail.osSecurityPolicy.ready, false);
  assert.ok(strictFail.errors.some((e) => /Gatekeeper/i.test(e)));
  assert.ok(strictFail.errors.some((e) => /notarization/i.test(e)));
});

test('verifyMacOsArtifacts enforces Developer ID, Hardened Runtime, Timestamp, Gatekeeper, stapler, and DMG signing on osSigned=true', (t) => {
  const work = makeTempDir(t);
  const appPath = createFakeMacApp(work);
  const dmgPath = path.join(work, 'AGI-Stack-0.2.0-mac-arm64.dmg');
  fs.writeFileSync(dmgPath, Buffer.from('signeddmg'));

  const makeExec = ({ spctlOk = true, staplerOk = true, dvv = DEVID_CODESIGN_DVV, dmgAuth = DEVID_CODESIGN_DVV } = {}) => (cmd, args) => {
    const target = args[args.length - 1];
    if (cmd === 'codesign' && args.includes('-dvv')) {
      return { status: 0, stdout: '', stderr: target.endsWith('.dmg') ? dmgAuth : dvv };
    }
    if (cmd === 'codesign' && args.includes('--verify')) return { status: 0, stdout: '', stderr: 'valid on disk' };
    if (cmd === 'spctl') {
      return spctlOk
        ? { status: 0, stdout: '', stderr: `${target}: accepted\nsource=Notarized Developer ID` }
        : { status: 3, stdout: '', stderr: `${target}: rejected\nsource=Unnotarized Developer ID` };
    }
    if (cmd === 'xcrun') {
      return staplerOk
        ? { status: 0, stdout: 'The validate action worked!', stderr: '' }
        : { status: 65, stdout: '', stderr: 'does not have a ticket stapled' };
    }
    throw new Error(`unexpected cmd: ${cmd}`);
  };

  const pass = verifyMacOsArtifacts({ appPath, dmgPath, osSigned: true, requireOsTrust: true, execFn: makeExec() });
  assert.equal(pass.ok, true, `unexpected errors: ${pass.errors.join('; ')}`);
  assert.equal(pass.artifactIntegrity.passed, true);
  assert.equal(pass.osSecurityPolicy.ready, true);
  assert.equal(pass.osSecurityPolicy.gatekeeperAccepted, true);
  assert.equal(pass.osSecurityPolicy.notarizedStapled, true);
  assert.deepEqual(pass.osSecurityPolicy.blockers, []);

  // Fails closed if ad-hoc signature leaks into osSigned=true build.
  const leakedAdhoc = verifyMacOsArtifacts({
    appPath,
    dmgPath,
    osSigned: true,
    requireOsTrust: true,
    execFn: makeExec({ dvv: ADHOC_CODESIGN_DVV }),
  });
  assert.equal(leakedAdhoc.ok, false);
  assert.ok(leakedAdhoc.errors.some((e) => /Developer ID certificate/i.test(e)));

  // Fails closed if Gatekeeper or notarization staple fails.
  const unnotarized = verifyMacOsArtifacts({
    appPath,
    dmgPath,
    osSigned: true,
    requireOsTrust: true,
    execFn: makeExec({ spctlOk: false, staplerOk: false }),
  });
  assert.equal(unnotarized.ok, false);
  assert.equal(unnotarized.osSecurityPolicy.ready, false);
  assert.ok(unnotarized.errors.some((e) => /Gatekeeper/i.test(e)));
  assert.ok(unnotarized.errors.some((e) => /stapler/i.test(e)));
  // Fails closed if embedded agistack-plugin-host is missing in macOS bundle.
  const missingPluginHostApp = createFakeMacApp(makeTempDir(t), { withPluginHost: false });
  const missingPluginHost = verifyMacOsArtifacts({
    appPath: missingPluginHostApp,
    osSigned: true,
    requireOsTrust: true,
    execFn: makeExec(),
  });
  assert.equal(missingPluginHost.ok, false);
  assert.equal(missingPluginHost.artifactIntegrity.targets[0].pluginHostBinarySigned, false);
  assert.ok(missingPluginHost.errors.some((e) => /agistack-plugin-host/.test(e)));
});

test('verifyWindowsArtifacts validates PE headers, Authenticode status, publisher matching, and unsigned blockers', (t) => {
  const work = makeTempDir(t);
  const exePath = path.join(work, 'AGI Stack.exe');
  const hostPath = path.join(work, 'agistack-host.exe');
  const pluginHostPath = path.join(work, 'agistack-plugin-host.exe');
  const installerPath = path.join(work, 'AGI-Stack-Setup-0.2.0-beta.1-x64.exe');
  for (const p of [exePath, hostPath, pluginHostPath, installerPath]) fs.writeFileSync(p, Buffer.from('MZ\x90\x00fakepe'));

  const unsignedRes = verifyWindowsArtifacts({
    exePath,
    hostPath,
    pluginHostPath,
    installerPath,
    osSigned: false,
    requireOsTrust: false,
  });
  assert.equal(unsignedRes.ok, true);
  assert.equal(unsignedRes.artifactIntegrity.passed, true);
  assert.equal(unsignedRes.artifactIntegrity.files.length, 4);
  assert.equal(unsignedRes.osSecurityPolicy.ready, false);
  assert.deepEqual(unsignedRes.osSecurityPolicy.blockers, [...WINDOWS_OS_SIGNING_BLOCKERS]);

  const signedPass = verifyWindowsArtifacts({
    exePath,
    hostPath,
    pluginHostPath,
    installerPath,
    osSigned: true,
    requireOsTrust: true,
    windowsPublisherName: 'AGI Stack Inc.',
    execFn: () => ({
      status: 0,
      stdout: JSON.stringify({
        Status: 'Valid',
        StatusMessage: 'Signature verified.',
        Subject: 'CN=AGI Stack Inc., O=AGI Stack Inc.',
        Thumbprint: '1234',
        TimestampSubject: 'CN=DigiCert',
      }),
      stderr: '',
    }),
  });
  assert.equal(signedPass.ok, true);
  assert.equal(signedPass.osSecurityPolicy.ready, true);
  assert.deepEqual(signedPass.osSecurityPolicy.blockers, []);

  // Fails closed if plugin-host-exe is missing or not a valid PE binary.
  const badPluginHost = path.join(work, 'bad-plugin-host.exe');
  fs.writeFileSync(badPluginHost, Buffer.from('NOTPE'));
  const badPe = verifyWindowsArtifacts({
    exePath,
    hostPath,
    pluginHostPath: badPluginHost,
    installerPath,
    osSigned: false,
    requireOsTrust: false,
  });
  assert.equal(badPe.ok, false);
  assert.ok(badPe.errors.some((e) => /plugin-host-exe.*valid PE/i.test(e)));

  const wrongPublisher = verifyWindowsArtifacts({
    exePath,
    pluginHostPath,
    osSigned: true,
    requireOsTrust: true,
    windowsPublisherName: 'AGI Stack Inc.',
    execFn: () => ({
      status: 0,
      stdout: JSON.stringify({ Status: 'Valid', StatusMessage: 'ok', Subject: 'CN=Other Corp', Thumbprint: '99' }),
      stderr: '',
    }),
  });
  assert.equal(wrongPublisher.ok, false);
  assert.ok(wrongPublisher.errors.some((e) => /plugin-host-exe.*does not match publisher/i.test(e)));
});

test('verifyLinuxArtifacts and CLI verify subcommand work end-to-end and write markdown summary', (t) => {
  const work = makeTempDir(t);
  const appImage = path.join(work, 'AGI-Stack-0.2.0-beta.1-linux-x64.AppImage');
  const hostBin = path.join(work, 'agistack-host');
  const pluginHostBin = path.join(work, 'agistack-plugin-host');
  const summaryFile = path.join(work, 'summary.md');
  for (const p of [appImage, hostBin, pluginHostBin]) {
    fs.writeFileSync(p, Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00]), { mode: 0o755 });
  }

  const out = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'verify',
      '--platform',
      'linux',
      '--arch',
      'x64',
      '--appimage-path',
      appImage,
      '--host-path',
      hostBin,
      '--plugin-host-path',
      pluginHostBin,
      '--os-signed',
      'false',
      '--summary-file',
      summaryFile,
    ],
    { encoding: 'utf8' },
  );
  const parsed = JSON.parse(out);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.artifactIntegrity.elfValid, true);
  assert.equal(parsed.artifactIntegrity.embeddedBinaries.length, 2);
  assert.equal(parsed.osSecurityPolicy.ready, true);

  const summary = fs.readFileSync(summaryFile, 'utf8');
  assert.match(summary, /OS Artifact Verification \(linux-x64\)/);
  assert.match(summary, /Update Manifest Trust/);
  assert.equal(formatMarkdownSummary(parsed, 'x64'), summary);

  // Rejects non-ELF binary or missing embedded agistack-plugin-host.
  const badImg = path.join(work, 'bad.AppImage');
  fs.writeFileSync(badImg, Buffer.from('not-an-elf'), { mode: 0o755 });
  const bad = verifyLinuxArtifacts({ appImagePath: badImg });
  assert.equal(bad.ok, false);
  assert.ok(bad.errors.some((e) => /valid ELF/i.test(e)));

  const missingLinuxPluginHost = verifyLinuxArtifacts({
    appImagePath: appImage,
    hostPath: hostBin,
    pluginHostPath: path.join(work, 'missing-plugin-host'),
  });
  assert.equal(missingLinuxPluginHost.ok, false);
  assert.ok(missingLinuxPluginHost.errors.some((e) => /agistack-plugin-host/.test(e)));
});
