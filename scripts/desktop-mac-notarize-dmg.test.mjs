import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  parseDeveloperIdIdentityHash,
  parseKeychainList,
  parseNotarySubmitJson,
  signNotarizeAndStapleDmg,
} from './desktop-mac-notarize-dmg.mjs';

const SCRIPT_PATH = path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'desktop-mac-notarize-dmg.mjs');

const HASH_A = 'A1B2C3D4E5F60718293A4B5C6D7E8F90A1B2C3D4';
const HASH_B = '11223344556677889900AABBCCDDEEFF00112233';
const HASH_C = 'DEADBEEFDEADBEEFDEADBEEFDEADBEEFDEADBEEF';

function makeTempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-dmg-sign-test-'));
}

function makeFakeExec(handler) {
  const calls = [];
  const execFn = (cmd, args) => {
    calls.push({ cmd, args: [...args] });
    return handler(cmd, args, calls);
  };
  return { calls, execFn };
}

function ok(stdout = '', stderr = '') {
  return { status: 0, stdout, stderr, error: null };
}

function findCall(calls, cmd, predicate) {
  return calls.find((call) => call.cmd === cmd && predicate(call.args));
}

function findCallIndex(calls, cmd, predicate) {
  return calls.findIndex((call) => call.cmd === cmd && predicate(call.args));
}

test('parseKeychainList parses quoted macOS security list-keychains output', () => {
  const output = [
    '    "/Users/runner/Library/Keychains/login.keychain-db"',
    '    "/Users/runner/Library/Keychains/My \\"Custom\\" Keychain.keychain-db"',
    '    "/Library/Keychains/System.keychain"',
    '',
    '   ',
  ].join('\n');

  assert.deepEqual(parseKeychainList(output), [
    '/Users/runner/Library/Keychains/login.keychain-db',
    '/Users/runner/Library/Keychains/My "Custom" Keychain.keychain-db',
    '/Library/Keychains/System.keychain',
  ]);
  assert.deepEqual(parseKeychainList(''), []);
  assert.deepEqual(parseKeychainList('   \n\t\n'), []);
});

test('parseDeveloperIdIdentityHash selects unique Developer ID Application identity', () => {
  const output = [
    `  1) ${HASH_B} "Apple Development: Dev User (TEAM123456)"`,
    `  2) ${HASH_C} "Developer ID Installer: Example Corp (TEAM123456)"`,
    `  3) ${HASH_A.toLowerCase()} "Developer ID Application: Example Corp (TEAM123456)"`,
    `  4) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"`,
    '     4 valid identities found',
  ].join('\n');

  assert.equal(parseDeveloperIdIdentityHash(output), HASH_A);
});

test('parseDeveloperIdIdentityHash rejects zero, invalid, or ambiguous matches', () => {
  const onlyOther = [
    `  1) ${HASH_B} "Apple Development: Dev User (TEAM123456)"`,
    `  2) ${HASH_C} "Developer ID Installer: Example Corp (TEAM123456)"`,
    '     2 valid identities found',
  ].join('\n');
  assert.throws(() => parseDeveloperIdIdentityHash(onlyOther), /found 0/);
  assert.throws(() => parseDeveloperIdIdentityHash('     0 valid identities found\n'), /found 0/);

  const withCssmerr = `  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)" (CSSMERR_TP_CERT_REVOKED)\n`;
  assert.throws(() => parseDeveloperIdIdentityHash(withCssmerr), /found 0/);

  const twoDistinct = [
    `  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"`,
    `  2) ${HASH_B} "Developer ID Application: Other Corp (TEAM999999)"`,
    '     2 valid identities found',
  ].join('\n');
  assert.throws(() => parseDeveloperIdIdentityHash(twoDistinct), /found 2/);
});

test('parseNotarySubmitJson extracts id and status from clean or noisy output', () => {
  assert.deepEqual(
    parseNotarySubmitJson('{"id":"sub-001","message":"Processing complete","status":"Accepted"}'),
    { id: 'sub-001', status: 'Accepted' },
  );
  assert.deepEqual(
    parseNotarySubmitJson('Note: using API key\n{"id":"sub-002","status":"Invalid"}\n'),
    { id: 'sub-002', status: 'Invalid' },
  );
  assert.deepEqual(parseNotarySubmitJson('not json at all'), { id: null, status: null });
  assert.deepEqual(parseNotarySubmitJson(''), { id: null, status: null });
});

test('signNotarizeAndStapleDmg executes full keychain, codesign, notarytool, stapler retry, and cleanup flow', async () => {
  const tempDir = makeTempDir();
  const sleeps = [];
  let stapleCalls = 0;
  let capturedKeychainPath = null;
  let capturedKeychainPassword = null;
  const origList = [
    '/Users/runner/Library/Keychains/login.keychain-db',
    '/Library/Keychains/System.keychain',
  ];

  try {
    const { calls, execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok(origList.map((entry) => `    "${entry}"`).join('\n'));
      }
      if (cmd === 'security' && args[0] === 'create-keychain') {
        capturedKeychainPassword = args[2];
        capturedKeychainPath = args[3];
        return ok();
      }
      if (cmd === 'security' && args[0] === 'find-identity') {
        return ok([
          `  1) ${HASH_B} "Apple Development: Dev User (TEAM123456)"`,
          `  2) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"`,
          '     2 valid identities found',
        ].join('\n'));
      }
      if (cmd === 'xcrun' && args[0] === 'notarytool' && args[1] === 'submit') {
        return ok(JSON.stringify({ id: 'sub-happy-1', status: 'Accepted' }));
      }
      if (cmd === 'xcrun' && args[0] === 'stapler' && args[1] === 'staple') {
        stapleCalls += 1;
        if (stapleCalls === 1) {
          return {
            status: 65,
            stdout: 'Could not find record in CloudKit',
            stderr: 'Error 65',
            error: null,
          };
        }
        return ok('The staple and validate action worked!');
      }
      return ok();
    });

    const result = await signNotarizeAndStapleDmg({
      dmgPath: '/tmp/App-1.0.0-arm64.dmg',
      p12Path: '/tmp/dev-id.p12',
      p12Password: 'super-secret-p12-pass',
      apiKeyPath: '/tmp/AuthKey_ABC.p8',
      apiKeyId: 'KEY1234567',
      apiIssuer: '11111111-2222-3333-4444-555555555555',
      tempDir,
      stapleAttempts: 3,
      stapleBackoffMs: 25,
      execFn,
      sleepFn: async (ms) => {
        sleeps.push(ms);
      },
    });

    assert.deepEqual(result, {
      ok: true,
      dmgPath: '/tmp/App-1.0.0-arm64.dmg',
      identityHash: HASH_A,
      submissionId: 'sub-happy-1',
      stapleAttempts: 2,
    });
    assert.deepEqual(sleeps, [25]);

    assert.ok(capturedKeychainPath, 'ephemeral keychain path must be created');
    assert.ok(capturedKeychainPath.startsWith(tempDir), 'ephemeral keychain must live under tempDir');
    assert.ok(
      typeof capturedKeychainPassword === 'string' && capturedKeychainPassword.length >= 32,
      'ephemeral keychain password must be strong CSPRNG string',
    );
    assert.notEqual(capturedKeychainPassword, 'super-secret-p12-pass');

    const idxListRead = findCallIndex(calls, 'security', (a) => a[0] === 'list-keychains' && !a.includes('-s'));
    const idxCreate = findCallIndex(calls, 'security', (a) => a[0] === 'create-keychain');
    const idxUnlock = findCallIndex(calls, 'security', (a) => a[0] === 'unlock-keychain');
    const idxSettings = findCallIndex(calls, 'security', (a) => a[0] === 'set-keychain-settings');
    const idxListSet = findCallIndex(calls, 'security', (a) => a[0] === 'list-keychains' && a.includes('-s'));
    const idxImport = findCallIndex(calls, 'security', (a) => a[0] === 'import');
    const idxPartition = findCallIndex(calls, 'security', (a) => a[0] === 'set-key-partition-list');
    const idxFind = findCallIndex(calls, 'security', (a) => a[0] === 'find-identity');
    const idxCodesign = findCallIndex(calls, 'codesign', () => true);
    const idxNotary = findCallIndex(calls, 'xcrun', (a) => a[0] === 'notarytool' && a[1] === 'submit');
    const idxStaple = findCallIndex(calls, 'xcrun', (a) => a[0] === 'stapler' && a[1] === 'staple');
    const idxRestore = calls.findIndex(
      (call, i) =>
        i > idxStaple &&
        call.cmd === 'security' &&
        call.args[0] === 'list-keychains' &&
        call.args.includes('-s'),
    );
    const idxDelete = findCallIndex(calls, 'security', (a) => a[0] === 'delete-keychain');

    assert.ok(
      idxListRead < idxCreate &&
        idxCreate < idxUnlock &&
        idxUnlock < idxSettings &&
        idxSettings < idxListSet &&
        idxListSet < idxImport &&
        idxImport < idxPartition &&
        idxPartition < idxFind &&
        idxFind < idxCodesign &&
        idxCodesign < idxNotary &&
        idxNotary < idxStaple &&
        idxStaple < idxRestore &&
        idxRestore < idxDelete,
      `unexpected command order: ${calls.map((c) => `${c.cmd} ${c.args[0]}`).join(' -> ')}`,
    );

    assert.deepEqual(calls[idxUnlock].args, ['unlock-keychain', '-p', capturedKeychainPassword, capturedKeychainPath]);
    assert.deepEqual(calls[idxListSet].args, ['list-keychains', '-d', 'user', '-s', capturedKeychainPath, ...origList]);
    assert.deepEqual(calls[idxImport].args, [
      'import',
      '/tmp/dev-id.p12',
      '-k',
      capturedKeychainPath,
      '-P',
      'super-secret-p12-pass',
      '-f',
      'pkcs12',
      '-T',
      '/usr/bin/codesign',
    ]);
    assert.ok(!calls[idxImport].args.includes('-A'), 'must not pass -A to security import');
    assert.deepEqual(calls[idxPartition].args, [
      'set-key-partition-list',
      '-S',
      'apple-tool:,apple:',
      '-s',
      '-k',
      capturedKeychainPassword,
      capturedKeychainPath,
    ]);
    assert.deepEqual(calls[idxFind].args, ['find-identity', '-v', '-p', 'codesigning', capturedKeychainPath]);
    assert.deepEqual(calls[idxCodesign].args, [
      '--force',
      '--timestamp',
      '--sign',
      HASH_A,
      '--keychain',
      capturedKeychainPath,
      '/tmp/App-1.0.0-arm64.dmg',
    ]);
    assert.deepEqual(calls[idxNotary].args, [
      'notarytool',
      'submit',
      '/tmp/App-1.0.0-arm64.dmg',
      '--key',
      '/tmp/AuthKey_ABC.p8',
      '--key-id',
      'KEY1234567',
      '--issuer',
      '11111111-2222-3333-4444-555555555555',
      '--wait',
      '--output-format',
      'json',
    ]);
    assert.deepEqual(calls[idxRestore].args, ['list-keychains', '-d', 'user', '-s', ...origList]);
    assert.deepEqual(calls[idxDelete].args, ['delete-keychain', capturedKeychainPath]);
    assert.deepEqual(fs.readdirSync(tempDir), []);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('signNotarizeAndStapleDmg fetches notarytool log on Invalid status and restores/deletes keychain', async () => {
  const tempDir = makeTempDir();
  const origList = ['/Users/runner/Library/Keychains/login.keychain-db'];
  let capturedKeychainPath = null;
  let capturedKeychainPassword = null;
  const p12Password = 'p12-secret-value-xyz';

  try {
    const { calls, execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok(`    "${origList[0]}"\n`);
      }
      if (cmd === 'security' && args[0] === 'create-keychain') {
        capturedKeychainPassword = args[2];
        capturedKeychainPath = args[3];
        return ok();
      }
      if (cmd === 'security' && args[0] === 'find-identity') {
        return ok(`  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"\n`);
      }
      if (cmd === 'xcrun' && args[0] === 'notarytool' && args[1] === 'submit') {
        return ok(JSON.stringify({ id: 'sub-123', status: 'Invalid' }));
      }
      if (cmd === 'xcrun' && args[0] === 'notarytool' && args[1] === 'log') {
        return ok(`{"status":"Invalid","issues":[{"message":"Hardened runtime missing (${p12Password} / ${capturedKeychainPassword})"}]}`);
      }
      return ok();
    });

    await assert.rejects(
      () =>
        signNotarizeAndStapleDmg({
          dmgPath: '/tmp/App.dmg',
          p12Path: '/tmp/dev-id.p12',
          p12Password,
          apiKeyPath: '/tmp/AuthKey.p8',
          apiKeyId: 'KEY1234567',
          apiIssuer: '11111111-2222-3333-4444-555555555555',
          tempDir,
          execFn,
          sleepFn: async () => {},
        }),
      (err) => {
        assert.match(err.message, /sub-123/);
        assert.match(err.message, /Invalid/);
        assert.match(err.message, /Hardened runtime missing/);
        assert.ok(!err.message.includes(p12Password), 'must redact p12Password');
        assert.ok(!err.message.includes(capturedKeychainPassword), 'must redact keychainPassword');
        return true;
      },
    );

    const logCall = findCall(calls, 'xcrun', (a) => a[0] === 'notarytool' && a[1] === 'log');
    assert.deepEqual(logCall.args, [
      'notarytool',
      'log',
      'sub-123',
      '--key',
      '/tmp/AuthKey.p8',
      '--key-id',
      'KEY1234567',
      '--issuer',
      '11111111-2222-3333-4444-555555555555',
    ]);

    const restoreCall = calls.findLast(
      (call) => call.cmd === 'security' && call.args[0] === 'list-keychains' && call.args.includes('-s'),
    );
    assert.deepEqual(restoreCall.args, ['list-keychains', '-d', 'user', '-s', ...origList]);

    const deleteCall = findCall(calls, 'security', (a) => a[0] === 'delete-keychain');
    assert.deepEqual(deleteCall.args, ['delete-keychain', capturedKeychainPath]);
    assert.deepEqual(fs.readdirSync(tempDir), []);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('signNotarizeAndStapleDmg cleans up keychain and redacts secrets when codesign fails', async () => {
  const tempDir = makeTempDir();
  const origList = ['/Users/runner/Library/Keychains/login.keychain-db'];
  let capturedKeychainPath = null;
  let capturedKeychainPassword = null;
  const p12Password = 'ultra-secret-p12!';

  try {
    const { calls, execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok(`    "${origList[0]}"\n`);
      }
      if (cmd === 'security' && args[0] === 'create-keychain') {
        capturedKeychainPassword = args[2];
        capturedKeychainPath = args[3];
        return ok();
      }
      if (cmd === 'security' && args[0] === 'find-identity') {
        return ok(`  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"\n`);
      }
      if (cmd === 'codesign') {
        return {
          status: 1,
          stdout: '',
          stderr: `errSecInternalComponent p12=${p12Password} kc=${capturedKeychainPassword}`,
          error: null,
        };
      }
      return ok();
    });

    await assert.rejects(
      () =>
        signNotarizeAndStapleDmg({
          dmgPath: '/tmp/App.dmg',
          p12Path: '/tmp/dev-id.p12',
          p12Password,
          apiKeyPath: '/tmp/AuthKey.p8',
          apiKeyId: 'KEY1234567',
          apiIssuer: '11111111-2222-3333-4444-555555555555',
          tempDir,
          execFn,
          sleepFn: async () => {},
        }),
      (err) => {
        assert.match(err.message, /codesign failed/i);
        assert.match(err.message, /errSecInternalComponent/);
        assert.ok(!err.message.includes(p12Password), 'must redact p12Password');
        assert.ok(!err.message.includes(capturedKeychainPassword), 'must redact keychainPassword');
        return true;
      },
    );

    const restoreCall = calls.findLast(
      (call) => call.cmd === 'security' && call.args[0] === 'list-keychains' && call.args.includes('-s'),
    );
    assert.deepEqual(restoreCall.args, ['list-keychains', '-d', 'user', '-s', ...origList]);
    assert.ok(findCall(calls, 'security', (a) => a[0] === 'delete-keychain'));
    assert.deepEqual(fs.readdirSync(tempDir), []);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('signNotarizeAndStapleDmg retries stapler only on exit 65 and cleans up on exhaustion', async () => {
  const tempDir = makeTempDir();
  const origList = ['/Users/runner/Library/Keychains/login.keychain-db'];
  const sleeps = [];
  let stapleCalls = 0;

  try {
    const { calls, execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok(`    "${origList[0]}"\n`);
      }
      if (cmd === 'security' && args[0] === 'find-identity') {
        return ok(`  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"\n`);
      }
      if (cmd === 'xcrun' && args[0] === 'notarytool' && args[1] === 'submit') {
        return ok(JSON.stringify({ id: 'sub-999', status: 'Accepted' }));
      }
      if (cmd === 'xcrun' && args[0] === 'stapler') {
        stapleCalls += 1;
        return { status: 65, stdout: '', stderr: 'CloudKit record missing', error: null };
      }
      return ok();
    });

    await assert.rejects(
      () =>
        signNotarizeAndStapleDmg({
          dmgPath: '/tmp/App.dmg',
          p12Path: '/tmp/dev-id.p12',
          p12Password: 'pw-test',
          apiKeyPath: '/tmp/AuthKey.p8',
          apiKeyId: 'KEY1234567',
          apiIssuer: '11111111-2222-3333-4444-555555555555',
          tempDir,
          stapleAttempts: 3,
          stapleBackoffMs: 10,
          execFn,
          sleepFn: async (ms) => {
            sleeps.push(ms);
          },
        }),
      /stapler.*3\/3/i,
    );

    assert.equal(stapleCalls, 3);
    assert.deepEqual(sleeps, [10, 20]);
    assert.ok(findCall(calls, 'security', (a) => a[0] === 'delete-keychain'));
    assert.deepEqual(fs.readdirSync(tempDir), []);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('signNotarizeAndStapleDmg fails fast when stapler exits with non-65 status', async () => {
  const tempDir = makeTempDir();
  let stapleCalls = 0;

  try {
    const { execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok('    "/Users/runner/Library/Keychains/login.keychain-db"\n');
      }
      if (cmd === 'security' && args[0] === 'find-identity') {
        return ok(`  1) ${HASH_A} "Developer ID Application: Example Corp (TEAM123456)"\n`);
      }
      if (cmd === 'xcrun' && args[0] === 'notarytool' && args[1] === 'submit') {
        return ok(JSON.stringify({ id: 'sub-fail-fast', status: 'Accepted' }));
      }
      if (cmd === 'xcrun' && args[0] === 'stapler') {
        stapleCalls += 1;
        return { status: 1, stdout: '', stderr: 'Unrecognized file format', error: null };
      }
      return ok();
    });

    await assert.rejects(
      () =>
        signNotarizeAndStapleDmg({
          dmgPath: '/tmp/App.dmg',
          p12Path: '/tmp/dev-id.p12',
          p12Password: 'pw-test',
          apiKeyPath: '/tmp/AuthKey.p8',
          apiKeyId: 'KEY1234567',
          apiIssuer: '11111111-2222-3333-4444-555555555555',
          tempDir,
          stapleAttempts: 4,
          stapleBackoffMs: 10,
          execFn,
          sleepFn: async () => {},
        }),
      /Unrecognized file format/,
    );

    assert.equal(stapleCalls, 1);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('signNotarizeAndStapleDmg redacts password if security import fails before keychain delete', async () => {
  const tempDir = makeTempDir();
  const p12Password = 'import-secret-password!';

  try {
    const { calls, execFn } = makeFakeExec((cmd, args) => {
      if (cmd === 'security' && args[0] === 'list-keychains' && !args.includes('-s')) {
        return ok('    "/Users/runner/Library/Keychains/login.keychain-db"\n');
      }
      if (cmd === 'security' && args[0] === 'import') {
        return { status: 1, stdout: '', stderr: `MAC verification failed for ${p12Password}`, error: null };
      }
      return ok();
    });

    await assert.rejects(
      () =>
        signNotarizeAndStapleDmg({
          dmgPath: '/tmp/App.dmg',
          p12Path: '/tmp/dev-id.p12',
          p12Password,
          apiKeyPath: '/tmp/AuthKey.p8',
          apiKeyId: 'KEY1234567',
          apiIssuer: '11111111-2222-3333-4444-555555555555',
          tempDir,
          execFn,
          sleepFn: async () => {},
        }),
      (err) => {
        assert.match(err.message, /security import failed/i);
        assert.ok(!err.message.includes(p12Password));
        return true;
      },
    );

    assert.ok(findCall(calls, 'security', (a) => a[0] === 'delete-keychain'));
    assert.deepEqual(fs.readdirSync(tempDir), []);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});

test('CLI exits 1 on missing required flags, disallowed password flag, or missing password env var', () => {
  const missingFlags = spawnSync(process.execPath, [SCRIPT_PATH, '--dmg', '/tmp/App.dmg'], {
    encoding: 'utf8',
    shell: false,
  });
  assert.equal(missingFlags.status, 1);
  assert.match(missingFlags.stderr, /--p12/);

  const disallowedPassFlag = spawnSync(
    process.execPath,
    [
      SCRIPT_PATH,
      '--dmg',
      '/tmp/App.dmg',
      '--p12',
      '/tmp/dev.p12',
      '--api-key',
      '/tmp/key.p8',
      '--api-key-id',
      'KEY123',
      '--api-issuer',
      '11111111-2222-3333-4444-555555555555',
      '--p12-password',
      'never-allow-cli-secret',
    ],
    { encoding: 'utf8', shell: false },
  );
  assert.equal(disallowedPassFlag.status, 1);
  assert.match(disallowedPassFlag.stderr, /--p12-password-env/);
  assert.ok(!disallowedPassFlag.stderr.includes('never-allow-cli-secret'));

  const envWithoutSecret = { ...process.env };
  delete envWithoutSecret.CUSTOM_CERT_PW;
  const missingEnv = spawnSync(
    process.execPath,
    [
      SCRIPT_PATH,
      '--dmg',
      '/tmp/App.dmg',
      '--p12',
      '/tmp/dev.p12',
      '--api-key',
      '/tmp/key.p8',
      '--api-key-id',
      'KEY123',
      '--api-issuer',
      '11111111-2222-3333-4444-555555555555',
      '--p12-password-env',
      'CUSTOM_CERT_PW',
    ],
    { encoding: 'utf8', env: envWithoutSecret, shell: false },
  );
  assert.equal(missingEnv.status, 1);
  assert.match(missingEnv.stderr, /CUSTOM_CERT_PW/);
});
