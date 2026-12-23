import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import defaultSign, {
  AZURE_ARTIFACT_SIGNING_CLIENT,
  DEFAULT_AZURE_TIMESTAMP_URL,
  buildAzureMetadata,
  buildAzureSignToolArgs,
  isTransientSigningError,
  redactAzureSecrets,
  resolveSignToolPath,
  sign,
  signFileWithAzure,
  validateAzureEndpoint,
  verifyNugetPackageSha512,
  writeAzureMetadataFile,
} from './desktop-win-azure-sign.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.join(__dirname, 'desktop-win-azure-sign.mjs');

function makeTempDir(t, prefix = 'agistack-azure-sign-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('constants match pinned Microsoft.ArtifactSigning.Client 1.0.151 spec and default timestamp URL', () => {
  assert.equal(Object.isFrozen(AZURE_ARTIFACT_SIGNING_CLIENT), true);
  assert.deepEqual(AZURE_ARTIFACT_SIGNING_CLIENT, {
    packageId: 'Microsoft.ArtifactSigning.Client',
    version: '1.0.151',
    nupkgUrl:
      'https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/1.0.151/microsoft.artifactsigning.client.1.0.151.nupkg',
    sha512Base64:
      'BvPApD/Bxbzj2uf8qBYJ0wPoZYvAySHfrsIMZ2JkMQXy7NdTbQ81Gs71A0n/tOYOIWk3xpKY3YVZ1VtH0jcZhQ==',
    dlibRelativePath: 'bin/x64/Azure.CodeSigning.Dlib.dll',
  });
  assert.equal(DEFAULT_AZURE_TIMESTAMP_URL, 'http://timestamp.acs.microsoft.com');
  assert.equal(defaultSign, sign);
});

test('validateAzureEndpoint normalizes valid Azure Artifact Signing endpoints and rejects invalid values', () => {
  assert.equal(
    validateAzureEndpoint('https://eus.codesigning.azure.net'),
    'https://eus.codesigning.azure.net',
  );
  assert.equal(
    validateAzureEndpoint('https://wus2.codesigning.azure.net/'),
    'https://wus2.codesigning.azure.net',
  );
  assert.equal(
    validateAzureEndpoint('HTTPS://WEU-1.CodeSigning.Azure.NET/'),
    'https://weu-1.codesigning.azure.net',
  );

  for (const invalid of [
    'http://eus.codesigning.azure.net',
    'https://evil.example.com',
    'https://eus.codesigning.azure.net/path',
    'https://eus.codesigning.azure.net?foo=bar',
    'https://.codesigning.azure.net',
    'https://sub.eus.codesigning.azure.net',
    '',
    '   ',
    null,
    undefined,
  ]) {
    assert.throws(() => validateAzureEndpoint(invalid), /endpoint/i);
  }
});

test('buildAzureMetadata isolates credential providers strictly per authMode and validates inputs', () => {
  const secretMeta = buildAzureMetadata({
    endpoint: 'https://eus.codesigning.azure.net/',
    accountName: 'agistack-sign',
    certProfileName: 'agistack-public-trust',
    authMode: 'client_secret',
  });
  assert.equal(secretMeta.Endpoint, 'https://eus.codesigning.azure.net');
  assert.equal(secretMeta.CodeSigningAccountName, 'agistack-sign');
  assert.equal(secretMeta.CertificateProfileName, 'agistack-public-trust');
  assert.equal(secretMeta.ExcludeCredentials.includes('AzureCliCredential'), true);
  assert.equal(secretMeta.ExcludeCredentials.includes('WorkloadIdentityCredential'), true);
  assert.equal(secretMeta.ExcludeCredentials.includes('EnvironmentCredential'), false);

  const oidcMeta = buildAzureMetadata({
    endpoint: 'https://wus2.codesigning.azure.net',
    accountName: 'agistack-sign',
    certProfileName: 'agistack-public-trust',
    authMode: 'oidc',
  });
  assert.equal(oidcMeta.ExcludeCredentials.includes('EnvironmentCredential'), true);
  assert.equal(oidcMeta.ExcludeCredentials.includes('AzureCliCredential'), false);
  assert.equal(oidcMeta.ExcludeCredentials.includes('WorkloadIdentityCredential'), false);

  assert.throws(
    () =>
      buildAzureMetadata({
        endpoint: 'https://eus.codesigning.azure.net',
        accountName: 'agistack-sign',
        certProfileName: 'agistack-public-trust',
        authMode: 'managed_identity',
      }),
    /authMode/i,
  );
  assert.throws(
    () =>
      buildAzureMetadata({
        endpoint: 'https://eus.codesigning.azure.net',
        accountName: '   ',
        certProfileName: 'agistack-public-trust',
        authMode: 'oidc',
      }),
    /accountName/i,
  );
  assert.throws(
    () =>
      buildAzureMetadata({
        endpoint: 'https://eus.codesigning.azure.net',
        accountName: 'agistack-sign',
        certProfileName: '',
        authMode: 'oidc',
      }),
    /certProfileName/i,
  );
});

test('writeAzureMetadataFile writes mode 0600 JSON and returns resolved path', (t) => {
  const dir = makeTempDir(t);
  const outPath = path.join(dir, 'nested', 'azure-metadata.json');
  const resolved = writeAzureMetadataFile(outPath, {
    endpoint: 'https://eus.codesigning.azure.net/',
    accountName: 'acct',
    certProfileName: 'profile',
    authMode: 'oidc',
  });
  assert.equal(resolved, path.resolve(outPath));
  const parsed = JSON.parse(fs.readFileSync(resolved, 'utf8'));
  assert.equal(parsed.Endpoint, 'https://eus.codesigning.azure.net');
  assert.equal(parsed.CodeSigningAccountName, 'acct');
  assert.equal(parsed.CertificateProfileName, 'profile');
  assert.equal(parsed.ExcludeCredentials.includes('EnvironmentCredential'), true);
  if (process.platform !== 'win32') {
    assert.equal(fs.statSync(resolved).mode & 0o777, 0o600);
  }
});

test('buildAzureSignToolArgs emits exact signtool Dlib arguments and omits optional /d and /du when absent', () => {
  const dlibPath = 'C:\\temp\\Azure.CodeSigning.Dlib.dll';
  const metadataPath = 'C:\\temp\\azure-metadata.json';
  const filePath = 'C:\\dist\\win-unpacked\\AGI Stack.exe';

  assert.deepEqual(
    buildAzureSignToolArgs({
      filePath,
      dlibPath,
      metadataPath,
      timestampUrl: DEFAULT_AZURE_TIMESTAMP_URL,
      name: 'AGI Stack',
      site: 'https://github.com/s1366560/agi-stack',
    }),
    [
      'sign',
      '/v',
      '/debug',
      '/fd',
      'SHA256',
      '/tr',
      'http://timestamp.acs.microsoft.com',
      '/td',
      'SHA256',
      '/dlib',
      dlibPath,
      '/dmdf',
      metadataPath,
      '/d',
      'AGI Stack',
      '/du',
      'https://github.com/s1366560/agi-stack',
      filePath,
    ],
  );

  assert.deepEqual(
    buildAzureSignToolArgs({
      filePath,
      dlibPath,
      metadataPath,
      timestampUrl: DEFAULT_AZURE_TIMESTAMP_URL,
    }),
    [
      'sign',
      '/v',
      '/debug',
      '/fd',
      'SHA256',
      '/tr',
      'http://timestamp.acs.microsoft.com',
      '/td',
      'SHA256',
      '/dlib',
      dlibPath,
      '/dmdf',
      metadataPath,
      filePath,
    ],
  );

  const blankOptional = buildAzureSignToolArgs({
    filePath,
    dlibPath,
    metadataPath,
    name: '  ',
    site: '',
  });
  assert.equal(blankOptional.includes('/d'), false);
  assert.equal(blankOptional.includes('/du'), false);
});

test('resolveSignToolPath enforces SIGNTOOL_PATH -> packager.signingManager -> Windows Kits precedence', async () => {
  const envPath = 'C:\\custom\\signtool.exe';
  const managerPath = 'C:\\cache\\winCodeSign-1.1.0\\x64\\signtool.exe';
  const kitsPath = 'C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\x64\\signtool.exe';

  const makePackager = (toolPath) => ({
    signingManager: {
      value: Promise.resolve({
        getToolPath: async (isWin) => {
          assert.equal(isWin, true);
          return { path: toolPath };
        },
      }),
    },
  });

  // 1. SIGNTOOL_PATH wins when it exists.
  const fromEnv = await resolveSignToolPath({
    env: { SIGNTOOL_PATH: envPath },
    packager: makePackager(managerPath),
    existsSyncFn: (p) => p === envPath || p === managerPath,
    findInKitsFn: () => kitsPath,
  });
  assert.equal(fromEnv, envPath);

  // 2. Falls through to packager.signingManager when SIGNTOOL_PATH is missing or unset.
  const fromManager = await resolveSignToolPath({
    env: { SIGNTOOL_PATH: 'C:\\missing\\signtool.exe' },
    packager: makePackager(managerPath),
    existsSyncFn: (p) => p === managerPath,
    findInKitsFn: () => kitsPath,
  });
  assert.equal(fromManager, managerPath);

  // 3. Falls through to Windows Kits when neither SIGNTOOL_PATH nor signingManager yields an existing path.
  const fromKits = await resolveSignToolPath({
    env: {},
    packager: makePackager('C:\\missing\\manager-signtool.exe'),
    existsSyncFn: (p) => p === kitsPath,
    findInKitsFn: () => kitsPath,
  });
  assert.equal(fromKits, kitsPath);

  // 4. Throws when none are found.
  await assert.rejects(
    () =>
      resolveSignToolPath({
        env: {},
        packager: undefined,
        existsSyncFn: () => false,
        findInKitsFn: () => null,
      }),
    /signtool\.exe/i,
  );
});

test('resolveSignToolPath default Windows Kits lookup selects highest numeric version', async (t) => {
  const dir = makeTempDir(t);
  const older = path.join(dir, 'Windows Kits', '10', 'bin', '10.0.9999.0', 'x64', 'signtool.exe');
  const newer = path.join(dir, 'Windows Kits', '10', 'bin', '10.0.26100.0', 'x64', 'signtool.exe');
  const mid = path.join(dir, 'Windows Kits', '10', 'bin', '10.0.22621.0', 'x64', 'signtool.exe');
  for (const file of [older, mid, newer]) {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, '');
  }
  const found = await resolveSignToolPath({
    env: { 'ProgramFiles(x86)': dir },
  });
  assert.equal(found, newer);
});

test('sign rejects missing configuration.path or missing Azure env file paths', async (t) => {
  const savedDlib = process.env.AGISTACK_AZURE_DLIB_PATH;
  const savedMeta = process.env.AGISTACK_AZURE_METADATA_PATH;
  t.after(() => {
    if (savedDlib === undefined) delete process.env.AGISTACK_AZURE_DLIB_PATH;
    else process.env.AGISTACK_AZURE_DLIB_PATH = savedDlib;
    if (savedMeta === undefined) delete process.env.AGISTACK_AZURE_METADATA_PATH;
    else process.env.AGISTACK_AZURE_METADATA_PATH = savedMeta;
  });

  delete process.env.AGISTACK_AZURE_DLIB_PATH;
  delete process.env.AGISTACK_AZURE_METADATA_PATH;

  await assert.rejects(() => sign({}, undefined), /configuration\.path/i);
  await assert.rejects(
    () => sign({ path: 'C:\\out\\AGI Stack.exe' }, undefined),
    /AGISTACK_AZURE_DLIB_PATH/,
  );

  const dir = makeTempDir(t);
  process.env.AGISTACK_AZURE_DLIB_PATH = path.join(dir, 'missing.dll');
  process.env.AGISTACK_AZURE_METADATA_PATH = path.join(dir, 'missing.json');
  await assert.rejects(
    () => sign({ path: 'C:\\out\\AGI Stack.exe' }, undefined),
    /Missing Azure signing Dlib/i,
  );
});

test('isTransientSigningError distinguishes retryable failures from fail-fast auth and config errors', () => {
  for (const msg of [
    'HTTP 429 Too Many Requests',
    'Error: The specified timestamp server either could not be reached.',
    'The process cannot access the file because it is being used by another process.',
    'HTTP 500 Internal Server Error',
    '502 Bad Gateway',
    '503 Service Unavailable',
    '504 Gateway Timeout',
    'request timeout after 30s',
    'read ECONNRESET',
  ]) {
    assert.equal(isTransientSigningError(msg), true, `expected transient: ${msg}`);
  }

  for (const msg of [
    'HTTP 401 Unauthorized',
    'HTTP 403 Forbidden: caller lacks Artifact Signing Certificate Profile Signer role',
    'CertificateProfileNotFound: profile does not exist',
    'AADSTS7000215: Invalid client secret provided',
    'AuthorizationFailed even if upstream request timeout happened',
    'RBAC policy denied access',
    'CredentialUnavailableException: no usable credential',
  ]) {
    assert.equal(isTransientSigningError(msg), false, `expected non-transient: ${msg}`);
  }
});

test('signFileWithAzure retries transient errors up to 3 attempts and succeeds on attempt 3', async () => {
  const transientErrors = [
    'HTTP 429 Too Many Requests',
    'The specified timestamp server either could not be reached',
  ];
  const calls = [];
  const sleeps = [];

  const result = await signFileWithAzure({
    filePath: 'C:\\out\\AGI Stack.exe',
    dlibPath: 'C:\\dlib\\Azure.CodeSigning.Dlib.dll',
    metadataPath: 'C:\\meta\\metadata.json',
    signtoolPath: 'C:\\sdk\\signtool.exe',
    backoffMs: [10, 20],
    execFn: (cmd, args) => {
      calls.push({ cmd, args });
      if (calls.length <= transientErrors.length) {
        return { status: 1, stdout: '', stderr: transientErrors[calls.length - 1], error: null };
      }
      return { status: 0, stdout: 'Successfully signed', stderr: '', error: null };
    },
    sleepFn: async (ms) => {
      sleeps.push(ms);
    },
  });

  assert.deepEqual(result, { attempts: 3 });
  assert.equal(calls.length, 3);
  assert.deepEqual(sleeps, [10, 20]);
  assert.equal(calls[0].cmd, 'C:\\sdk\\signtool.exe');
  assert.equal(calls[0].args[calls[0].args.length - 1], 'C:\\out\\AGI Stack.exe');

  // Verify "being used by another process" also retries up to 3 attempts.
  let lockCalls = 0;
  const lockRes = await signFileWithAzure({
    filePath: 'C:\\out\\AGI Stack.exe',
    dlibPath: 'C:\\dlib\\Azure.CodeSigning.Dlib.dll',
    metadataPath: 'C:\\meta\\metadata.json',
    signtoolPath: 'C:\\sdk\\signtool.exe',
    backoffMs: [0, 0],
    execFn: () => {
      lockCalls += 1;
      if (lockCalls < 3) {
        return {
          status: 1,
          stdout: '',
          stderr: 'being used by another process',
          error: null,
        };
      }
      return { status: 0, stdout: 'ok', stderr: '', error: null };
    },
    sleepFn: async () => {},
  });
  assert.deepEqual(lockRes, { attempts: 3 });
});

test('signFileWithAzure fails fast on attempt 1 for 403/401/CertificateProfileNotFound and redacts AZURE_CLIENT_SECRET', async () => {
  const secret = 's3cr3t-azure-value-98765';
  for (const errText of [
    `HTTP 403 Forbidden (client_secret=${secret})`,
    `HTTP 401 Unauthorized using ${secret}`,
    `CertificateProfileNotFound: missing profile (${secret})`,
  ]) {
    let calls = 0;
    const sleeps = [];
    await assert.rejects(
      () =>
        signFileWithAzure({
          filePath: 'C:\\out\\AGI Stack.exe',
          dlibPath: 'C:\\dlib\\Azure.CodeSigning.Dlib.dll',
          metadataPath: 'C:\\meta\\metadata.json',
          signtoolPath: 'C:\\sdk\\signtool.exe',
          maxAttempts: 3,
          backoffMs: [5, 15],
          env: { AZURE_CLIENT_SECRET: secret },
          execFn: () => {
            calls += 1;
            return { status: 1, stdout: '', stderr: errText, error: null };
          },
          sleepFn: async (ms) => {
            sleeps.push(ms);
          },
        }),
      (err) => {
        assert.equal(err.message.includes(secret), false, 'secret must be redacted');
        assert.equal(err.message.includes('[REDACTED]'), true);
        return true;
      },
    );
    assert.equal(calls, 1, `expected no retry for: ${errText}`);
    assert.deepEqual(sleeps, []);
  }

  const redacted = redactAzureSecrets(
    'Authorization: Bearer eyJhbGciOi.payload.sig client_secret=raw-secret-val',
    { AZURE_CLIENT_SECRET: secret },
  );
  assert.equal(redacted.includes('eyJhbGciOi.payload.sig'), false);
  assert.equal(redacted.includes('raw-secret-val'), false);
});

test('verifyNugetPackageSha512 validates matching base64 SHA-512 and rejects mismatches', (t) => {
  const dir = makeTempDir(t);
  const pkgPath = path.join(dir, 'client.nupkg');
  const payload = Buffer.from('fake-artifact-signing-nupkg-contents');
  fs.writeFileSync(pkgPath, payload);
  const expected = crypto.createHash('sha512').update(payload).digest('base64');

  assert.deepEqual(verifyNugetPackageSha512(pkgPath, expected), {
    ok: true,
    sha512Base64: expected,
    bytes: payload.length,
  });

  assert.throws(
    () => verifyNugetPackageSha512(pkgPath, Buffer.alloc(64, 0).toString('base64')),
    /SHA-512 mismatch/i,
  );
});

test('CLI subcommands print-client-spec, write-metadata, and verify-nupkg work end-to-end', (t) => {
  const dir = makeTempDir(t);

  const specOut = execFileSync(process.execPath, [CLI_PATH, 'print-client-spec'], {
    encoding: 'utf8',
  });
  assert.deepEqual(JSON.parse(specOut), AZURE_ARTIFACT_SIGNING_CLIENT);

  const metaPath = path.join(dir, 'meta.json');
  const writeOut = execFileSync(
    process.execPath,
    [
      CLI_PATH,
      'write-metadata',
      '--out',
      metaPath,
      '--endpoint',
      'https://eus.codesigning.azure.net/',
      '--account',
      'agistack',
      '--cert-profile',
      'public-profile',
      '--auth-mode',
      'client_secret',
    ],
    { encoding: 'utf8' },
  );
  const writeRes = JSON.parse(writeOut);
  assert.equal(writeRes.ok, true);
  assert.equal(writeRes.outPath, path.resolve(metaPath));
  const writtenMeta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
  assert.equal(writtenMeta.Endpoint, 'https://eus.codesigning.azure.net');
  assert.equal(writtenMeta.ExcludeCredentials.includes('AzureCliCredential'), true);
  assert.equal(writtenMeta.ExcludeCredentials.includes('EnvironmentCredential'), false);

  const pkgPath = path.join(dir, 'pkg.nupkg');
  const payload = Buffer.from('nupkg-cli-test-bytes');
  fs.writeFileSync(pkgPath, payload);
  const expectedSha512 = crypto.createHash('sha512').update(payload).digest('base64');

  const verifyOut = execFileSync(
    process.execPath,
    [CLI_PATH, 'verify-nupkg', '--file', pkgPath, '--expected-sha512', expectedSha512],
    { encoding: 'utf8' },
  );
  assert.deepEqual(JSON.parse(verifyOut), {
    ok: true,
    sha512Base64: expectedSha512,
    bytes: payload.length,
  });

  assert.throws(() => {
    execFileSync(process.execPath, [CLI_PATH, 'unknown-command'], { stdio: 'pipe' });
  });
});
