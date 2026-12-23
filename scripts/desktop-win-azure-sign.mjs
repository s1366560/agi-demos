#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const AZURE_ARTIFACT_SIGNING_CLIENT = Object.freeze({
  packageId: 'Microsoft.ArtifactSigning.Client',
  version: '1.0.151',
  nupkgUrl:
    'https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/1.0.151/microsoft.artifactsigning.client.1.0.151.nupkg',
  sha512Base64:
    'BvPApD/Bxbzj2uf8qBYJ0wPoZYvAySHfrsIMZ2JkMQXy7NdTbQ81Gs71A0n/tOYOIWk3xpKY3YVZ1VtH0jcZhQ==',
  dlibRelativePath: 'bin/x64/Azure.CodeSigning.Dlib.dll',
});

export const DEFAULT_AZURE_TIMESTAMP_URL = 'http://timestamp.acs.microsoft.com';

const AZURE_ENDPOINT_RE = /^https:\/\/[a-z0-9-]+\.codesigning\.azure\.net\/?$/i;

const ALL_AZURE_CREDENTIAL_PROVIDERS = Object.freeze([
  'EnvironmentCredential',
  'WorkloadIdentityCredential',
  'ManagedIdentityCredential',
  'SharedTokenCacheCredential',
  'VisualStudioCredential',
  'VisualStudioCodeCredential',
  'AzureCliCredential',
  'AzurePowerShellCredential',
  'AzureDeveloperCliCredential',
  'InteractiveBrowserCredential',
]);

const ALLOWED_PROVIDERS_BY_AUTH_MODE = Object.freeze({
  client_secret: Object.freeze(['EnvironmentCredential']),
  oidc: Object.freeze(['AzureCliCredential', 'WorkloadIdentityCredential']),
});

const SENSITIVE_ENV_KEYS = Object.freeze([
  'AZURE_CLIENT_SECRET',
  'AZURE_FEDERATED_TOKEN',
  'AZURE_ACCESS_TOKEN',
  'ACTIONS_ID_TOKEN_REQUEST_TOKEN',
]);

const NON_TRANSIENT_ERROR_RE =
  /\b(401|403)\b|unauthorized|forbidden|authentication\s*failed|authenticationfailed|invalid_client|invalid_grant|aadsts\d+|authorizationfailed|access\s+denied|does\s+not\s+have\s+permission|\brbac\b|certificateprofilenotfound|certificate\s+profile\s+not\s+found|account\s+not\s+found|invalid\s+endpoint|no\s+certificates\s+were\s+found|credentialunavailableexception|failed\s+to\s+retrieve\s+a\s+token/i;

const TRANSIENT_ERROR_RE =
  /\b(429|500|502|503|504)\b|too\s+many\s+requests|timed?\s*out|timestamp\s+server.*(?:could\s+not\s+be\s+reached|unable\s+to|unreachable|failed)|being\s+used\s+by\s+another\s+process|econnreset|etimedout|eai_again|enotfound|socket\s+hang\s+up|temporarily\s+unavailable|service\s+unavailable|\btransient\b/i;

function assertNonEmptyString(value, label) {
  if (typeof value !== 'string' || !value.trim()) {
    throw new Error(`Missing or empty ${label}`);
  }
  return value.trim();
}

function defaultExec(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
    windowsHide: true,
    shell: false,
    ...options,
  });
  return {
    status: typeof res.status === 'number' ? res.status : 1,
    stdout: typeof res.stdout === 'string' ? res.stdout : '',
    stderr: typeof res.stderr === 'string' ? res.stderr : '',
    error: res.error ? res.error.message : null,
  };
}

function defaultSleep(ms) {
  return ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();
}

function combineOutput(res) {
  return [res?.stdout, res?.stderr, res?.error]
    .filter((part) => typeof part === 'string' && part.trim())
    .join('\n')
    .trim();
}

export function validateAzureEndpoint(rawEndpoint) {
  if (typeof rawEndpoint !== 'string') {
    throw new Error('Invalid Azure Artifact Signing endpoint: expected a string');
  }
  const trimmed = rawEndpoint.trim();
  if (!trimmed || !AZURE_ENDPOINT_RE.test(trimmed)) {
    throw new Error(
      `Invalid Azure Artifact Signing endpoint '${trimmed}'; expected https://<region>.codesigning.azure.net`,
    );
  }
  return trimmed.replace(/\/$/, '').toLowerCase();
}

export function buildAzureMetadata({ endpoint, accountName, certProfileName, authMode } = {}) {
  const normalizedEndpoint = validateAzureEndpoint(endpoint);
  const cleanAccount = assertNonEmptyString(accountName, 'accountName');
  const cleanProfile = assertNonEmptyString(certProfileName, 'certProfileName');
  if (authMode !== 'oidc' && authMode !== 'client_secret') {
    throw new Error(`Invalid authMode '${String(authMode)}'; expected 'oidc' or 'client_secret'`);
  }
  const allowed = ALLOWED_PROVIDERS_BY_AUTH_MODE[authMode];
  const excludeCredentials = ALL_AZURE_CREDENTIAL_PROVIDERS.filter((name) => !allowed.includes(name));
  return {
    Endpoint: normalizedEndpoint,
    CodeSigningAccountName: cleanAccount,
    CertificateProfileName: cleanProfile,
    ExcludeCredentials: excludeCredentials,
  };
}

export function writeAzureMetadataFile(outPath, opts) {
  const target = assertNonEmptyString(outPath, 'outPath');
  const metadata = buildAzureMetadata(opts);
  const resolved = path.resolve(target);
  fs.mkdirSync(path.dirname(resolved), { recursive: true });
  fs.writeFileSync(resolved, `${JSON.stringify(metadata, null, 2)}\n`, {
    encoding: 'utf8',
    mode: 0o600,
  });
  if (process.platform !== 'win32') {
    fs.chmodSync(resolved, 0o600);
  }
  return resolved;
}

export function verifyNugetPackageSha512(
  filePath,
  expectedSha512Base64 = AZURE_ARTIFACT_SIGNING_CLIENT.sha512Base64,
) {
  const target = assertNonEmptyString(filePath, 'filePath');
  const expected = assertNonEmptyString(expectedSha512Base64, 'expectedSha512Base64');
  if (!fs.existsSync(target)) {
    throw new Error(`Missing NuGet package file: ${target}`);
  }
  const st = fs.lstatSync(target);
  if (st.isSymbolicLink() || !st.isFile() || st.size <= 0) {
    throw new Error(`NuGet package must be a non-empty regular file: ${target}`);
  }
  const payload = fs.readFileSync(target);
  const actual = crypto.createHash('sha512').update(payload).digest('base64');
  const expectedBuf = Buffer.from(expected, 'utf8');
  const actualBuf = Buffer.from(actual, 'utf8');
  if (expectedBuf.length !== actualBuf.length || !crypto.timingSafeEqual(expectedBuf, actualBuf)) {
    throw new Error(
      `NuGet package SHA-512 mismatch for ${target}: expected ${expected}, got ${actual}`,
    );
  }
  return { ok: true, sha512Base64: actual, bytes: payload.length };
}

export function buildAzureSignToolArgs({
  filePath,
  dlibPath,
  metadataPath,
  timestampUrl = DEFAULT_AZURE_TIMESTAMP_URL,
  name,
  site,
} = {}) {
  const cleanFile = assertNonEmptyString(filePath, 'filePath');
  const cleanDlib = assertNonEmptyString(dlibPath, 'dlibPath');
  const cleanMetadata = assertNonEmptyString(metadataPath, 'metadataPath');
  const cleanTimestamp = assertNonEmptyString(timestampUrl, 'timestampUrl');
  if (!/^https?:\/\/\S+$/i.test(cleanTimestamp)) {
    throw new Error(`Invalid timestampUrl '${cleanTimestamp}'; expected http(s) URL`);
  }
  const args = [
    'sign',
    '/v',
    '/debug',
    '/fd',
    'SHA256',
    '/tr',
    cleanTimestamp,
    '/td',
    'SHA256',
    '/dlib',
    cleanDlib,
    '/dmdf',
    cleanMetadata,
  ];
  if (typeof name === 'string' && name.trim()) {
    args.push('/d', name.trim());
  }
  if (typeof site === 'string' && site.trim()) {
    args.push('/du', site.trim());
  }
  args.push(cleanFile);
  return args;
}

function compareVersionsDesc(a, b) {
  const pa = a.split('.').map(Number);
  const pb = b.split('.').map(Number);
  for (let i = 0; i < Math.max(pa.length, pb.length); i += 1) {
    const diff = (pb[i] ?? 0) - (pa[i] ?? 0);
    if (diff !== 0) return diff;
  }
  return 0;
}

function findSignToolInWindowsKits({
  env = process.env,
  existsSyncFn = fs.existsSync,
  readdirSyncFn = fs.readdirSync,
} = {}) {
  const programFilesX86 = env?.['ProgramFiles(x86)'] || 'C:\\Program Files (x86)';
  const joinFn = programFilesX86.includes('\\') ? path.win32.join : path.join;
  const binRoot = joinFn(programFilesX86, 'Windows Kits', '10', 'bin');
  let entries;
  try {
    entries = readdirSyncFn(binRoot);
  } catch {
    return null;
  }
  const versions = entries
    .map((entry) => (typeof entry === 'string' ? entry : entry.name))
    .filter((name) => /^\d+\.\d+\.\d+\.\d+$/.test(name))
    .sort(compareVersionsDesc);
  for (const version of versions) {
    const candidate = joinFn(binRoot, version, 'x64', 'signtool.exe');
    if (existsSyncFn(candidate)) return candidate;
  }
  return null;
}

export async function resolveSignToolPath({
  env = process.env,
  packager,
  existsSyncFn = fs.existsSync,
  findInKitsFn = findSignToolInWindowsKits,
} = {}) {
  const envCandidate = typeof env?.SIGNTOOL_PATH === 'string' ? env.SIGNTOOL_PATH.trim() : '';
  if (envCandidate && existsSyncFn(envCandidate)) {
    return envCandidate;
  }

  if (packager?.signingManager?.value) {
    try {
      const manager = await packager.signingManager.value;
      if (manager && typeof manager.getToolPath === 'function') {
        const tool = await manager.getToolPath(true);
        const managerCandidate = typeof tool === 'string' ? tool : tool?.path;
        if (typeof managerCandidate === 'string' && managerCandidate && existsSyncFn(managerCandidate)) {
          return managerCandidate;
        }
      }
    } catch {
      // Fall through to Windows Kits lookup if packager signingManager fails to resolve.
    }
  }

  const kitsCandidate = findInKitsFn({ env, existsSyncFn });
  if (typeof kitsCandidate === 'string' && kitsCandidate && existsSyncFn(kitsCandidate)) {
    return kitsCandidate;
  }

  throw new Error(
    'Unable to locate signtool.exe (checked SIGNTOOL_PATH, packager.signingManager, and Windows Kits 10 bin/*/x64/signtool.exe)',
  );
}

export function isTransientSigningError(message) {
  const text = typeof message === 'string' ? message : String(message ?? '');
  if (!text.trim()) return false;
  if (NON_TRANSIENT_ERROR_RE.test(text)) return false;
  return TRANSIENT_ERROR_RE.test(text);
}

export function redactAzureSecrets(text, env = process.env) {
  let out = typeof text === 'string' ? text : String(text ?? '');
  for (const key of SENSITIVE_ENV_KEYS) {
    const value = env?.[key];
    if (typeof value === 'string' && value.length >= 4) {
      out = out.split(value).join('[REDACTED]');
    }
  }
  out = out.replace(/(\bBearer\s+)[^\s"',;]+/gi, '$1[REDACTED]');
  out = out.replace(
    /(\b(?:client_secret|access_token|id_token|client_assertion|assertion)["']?\s*[:=]\s*["']?)[^\s"',&;]+/gi,
    '$1[REDACTED]',
  );
  return out;
}

export async function signFileWithAzure({
  filePath,
  dlibPath,
  metadataPath,
  signtoolPath,
  timestampUrl = DEFAULT_AZURE_TIMESTAMP_URL,
  name,
  site,
  maxAttempts = 3,
  backoffMs = [5000, 15000],
  execFn = defaultExec,
  sleepFn = defaultSleep,
  env = process.env,
} = {}) {
  if (!Number.isInteger(maxAttempts) || maxAttempts < 1) {
    throw new Error(`Invalid maxAttempts '${String(maxAttempts)}'; expected positive integer`);
  }
  const cleanSignTool = assertNonEmptyString(signtoolPath, 'signtoolPath');
  const args = buildAzureSignToolArgs({
    filePath,
    dlibPath,
    metadataPath,
    timestampUrl,
    name,
    site,
  });

  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    let res;
    try {
      res = await execFn(cleanSignTool, args, { env });
    } catch (err) {
      res = {
        status: 1,
        stdout: '',
        stderr: '',
        error: err instanceof Error ? err.message : String(err),
      };
    }

    if (res?.status === 0 && !res?.error) {
      return { attempts: attempt };
    }

    const redacted = redactAzureSecrets(combineOutput(res), env);
    if (attempt < maxAttempts && isTransientSigningError(redacted)) {
      const delay = Array.isArray(backoffMs)
        ? (backoffMs[attempt - 1] ?? backoffMs[backoffMs.length - 1] ?? 0)
        : Number(backoffMs) || 0;
      await sleepFn(delay);
      continue;
    }

    const detail = redacted || 'no diagnostic output';
    throw new Error(
      `Azure Artifact Signing failed for ${filePath} (attempt ${attempt}/${maxAttempts}, exit ${res?.status ?? 1}): ${detail}`,
    );
  }

  throw new Error(`Azure Artifact Signing failed for ${filePath}`);
}

export async function sign(configuration, packager) {
  const filePath = assertNonEmptyString(configuration?.path, 'configuration.path');
  const dlibPath = assertNonEmptyString(process.env.AGISTACK_AZURE_DLIB_PATH, 'AGISTACK_AZURE_DLIB_PATH');
  const metadataPath = assertNonEmptyString(
    process.env.AGISTACK_AZURE_METADATA_PATH,
    'AGISTACK_AZURE_METADATA_PATH',
  );
  if (!fs.existsSync(dlibPath)) {
    throw new Error(`Missing Azure signing Dlib at AGISTACK_AZURE_DLIB_PATH: ${dlibPath}`);
  }
  if (!fs.existsSync(metadataPath)) {
    throw new Error(`Missing Azure signing metadata at AGISTACK_AZURE_METADATA_PATH: ${metadataPath}`);
  }
  const timestampUrl = process.env.AGISTACK_AZURE_TIMESTAMP_URL?.trim() || DEFAULT_AZURE_TIMESTAMP_URL;
  const signtoolPath = await resolveSignToolPath({ env: process.env, packager });
  await signFileWithAzure({
    filePath,
    dlibPath,
    metadataPath,
    signtoolPath,
    timestampUrl,
    name: configuration?.name,
    site: configuration?.site,
    env: process.env,
  });
}

export default sign;

function parseCliFlags(args) {
  const flags = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) {
      throw new Error(`Unexpected positional argument: ${tok}`);
    }
    const eq = tok.indexOf('=');
    if (eq > 0) {
      flags[tok.slice(2, eq)] = tok.slice(eq + 1);
      continue;
    }
    const next = args[i + 1];
    if (next === undefined || next.startsWith('--')) {
      throw new Error(`Missing value for flag: ${tok}`);
    }
    flags[tok.slice(2)] = next;
    i += 1;
  }
  return flags;
}

function runCli(argv) {
  const [cmd, ...rest] = argv;
  if (cmd === 'print-client-spec') {
    if (rest.length > 0) {
      throw new Error(`Unexpected argument for print-client-spec: ${rest[0]}`);
    }
    process.stdout.write(`${JSON.stringify(AZURE_ARTIFACT_SIGNING_CLIENT, null, 2)}\n`);
    return;
  }

  const f = parseCliFlags(rest);
  if (cmd === 'write-metadata') {
    const outPath = writeAzureMetadataFile(f.out, {
      endpoint: f.endpoint,
      accountName: f.account,
      certProfileName: f['cert-profile'],
      authMode: f['auth-mode'],
    });
    process.stdout.write(`${JSON.stringify({ ok: true, outPath, authMode: f['auth-mode'] })}\n`);
    return;
  }

  if (cmd === 'verify-nupkg') {
    const result = verifyNugetPackageSha512(
      f.file,
      f['expected-sha512'] || AZURE_ARTIFACT_SIGNING_CLIENT.sha512Base64,
    );
    process.stdout.write(`${JSON.stringify(result)}\n`);
    return;
  }

  throw new Error(
    `Unknown subcommand '${cmd ?? ''}'. Expected: write-metadata | verify-nupkg | print-client-spec`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    runCli(process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`);
    process.exitCode = 1;
  }
}
