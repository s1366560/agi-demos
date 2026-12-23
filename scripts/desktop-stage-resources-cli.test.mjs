import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { verifyPackagedMetadata } from './desktop-stage-resources.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.join(__dirname, 'desktop-stage-resources.mjs');

function makeTempDir(t, prefix = 'agistack-stage-cli-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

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
  const pluginHostBin = path.join(work, 'agistack-plugin-host');
  fs.mkdirSync(desktopDir, { recursive: true });
  fs.mkdirSync(webDist, { recursive: true });
  fs.writeFileSync(path.join(webDist, 'index.html'), '<h1>ok</h1>', 'utf8');
  fs.writeFileSync(hostBin, '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  fs.writeFileSync(pluginHostBin, '#!/bin/sh\nexit 0\n', { mode: 0o755 });

  const stageOut = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'stage',
      '--desktop-dir',
      desktopDir,
      '--host-bin',
      hostBin,
      '--plugin-host-bin',
      pluginHostBin,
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
  const stageParsed = JSON.parse(stageOut);
  assert.equal(stageParsed.buildMeta.channel, 'latest-arm64');
  assert.equal(path.basename(stageParsed.pluginHostBinPath), 'agistack-plugin-host.exe');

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
