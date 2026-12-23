#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { parseWindowsPublisherNames } from './desktop-stage-resources.mjs';
import { matchesWindowsPublisherNames } from './lib/rfc2253-dn.mjs';

export const MANIFEST_TRUST_SCOPE_NOTE =
  'Update manifest Ed25519 verification (scripts/desktop-update-manifest.mjs verify) validates release metadata and SHA-512 hashes only; it does not establish macOS Gatekeeper/notarization or Windows Authenticode/SmartScreen OS trust.';

export const MACOS_OS_SIGNING_BLOCKERS = Object.freeze([
  'Missing Apple Developer ID Application certificate secrets (APPLE_CERT_B64, APPLE_CERT_PASSWORD)',
  'Missing App Store Connect API Key notarization secrets (APPLE_API_KEY_B64 or PEM APPLE_API_KEY, APPLE_API_KEY_ID, APPLE_API_ISSUER)',
]);

export const WINDOWS_OS_SIGNING_BLOCKERS = Object.freeze([
  'Windows Authenticode code signing is not configured (Windows installers ship unsigned with Ed25519 manifest and SHA-512 verification)',
  'Windows publisher pin variable (DESKTOP_WINDOWS_PUBLISHER_NAME) is required only when Windows Authenticode signing is enabled',
]);

const REPEATABLE_CLI_FLAGS = new Set(['win-publisher']);

function defaultExec(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
    ...options,
  });
  return {
    status: typeof res.status === 'number' ? res.status : 1,
    stdout: typeof res.stdout === 'string' ? res.stdout : '',
    stderr: typeof res.stderr === 'string' ? res.stderr : '',
    error: res.error ? res.error.message : null,
  };
}

function combinedOutput(res) {
  return [res.stdout, res.stderr, res.error].filter((s) => typeof s === 'string' && s.trim()).join('\n').trim();
}

function assertRegularNonEmptyFile(filePath, label) {
  if (!filePath || !fs.existsSync(filePath)) throw new Error(`Missing required ${label}: ${filePath}`);
  const st = fs.lstatSync(filePath);
  if (st.isSymbolicLink() || !st.isFile() || st.size <= 0) {
    throw new Error(`${label} must be a non-empty regular file: ${filePath}`);
  }
  return st;
}

function assertNonSymlinkDirectory(dirPath, label) {
  if (!dirPath || !fs.existsSync(dirPath)) throw new Error(`Missing required ${label}: ${dirPath}`);
  const st = fs.lstatSync(dirPath);
  if (st.isSymbolicLink() || !st.isDirectory()) {
    throw new Error(`${label} must be a directory: ${dirPath}`);
  }
  return st;
}

export function parseCodesignDetails(text) {
  const raw = typeof text === 'string' ? text : '';
  const authorities = [];
  let identifier = null;
  let format = null;
  let signatureType = 'unknown';
  let teamIdentifier = null;
  let flags = [];
  let timestamp = null;
  let sealedResources = null;

  for (const rawLine of raw.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    if (line.startsWith('Identifier=')) identifier = line.slice('Identifier='.length).trim() || null;
    else if (line.startsWith('Format=')) format = line.slice('Format='.length).trim() || null;
    else if (line.startsWith('Signature=')) {
      const sig = line.slice('Signature='.length).trim().toLowerCase();
      if (sig === 'adhoc') signatureType = 'adhoc';
    } else if (line.startsWith('Authority=')) {
      const auth = line.slice('Authority='.length).trim();
      if (auth) {
        authorities.push(auth);
        signatureType = 'certificate';
      }
    } else if (line.startsWith('TeamIdentifier=')) {
      const team = line.slice('TeamIdentifier='.length).trim();
      teamIdentifier = team && team.toLowerCase() !== 'not set' ? team : null;
    } else if (line.startsWith('CodeDirectory ')) {
      const m = /\bflags=0x[0-9a-f]+\(([^)]+)\)/i.exec(line);
      if (m) flags = m[1].split(',').map((s) => s.trim().toLowerCase()).filter(Boolean);
    } else if (line.startsWith('Timestamp=')) {
      timestamp = line.slice('Timestamp='.length).trim() || null;
    } else if (line.startsWith('Sealed Resources ')) {
      sealedResources = line.slice('Sealed Resources '.length).trim() || null;
    }
  }

  return {
    identifier,
    format,
    signatureType,
    authorities,
    teamIdentifier,
    flags,
    hasHardenedRuntime: flags.includes('runtime'),
    timestamp,
    sealedResources,
  };
}

export function parseSpctlAssessment(result) {
  const raw = combinedOutput(result);
  const sourceMatch = /\bsource=([^\r\n]+)/i.exec(raw);
  const source = sourceMatch ? sourceMatch[1].trim() : null;
  const accepted = result.status === 0 && /:\s*accepted\b/i.test(raw);
  return { accepted, source, exitCode: result.status, raw };
}

export function parseAuthenticodeJson(text) {
  const trimmed = typeof text === 'string' ? text.trim() : '';
  if (!trimmed) {
    return { status: 'Unknown', statusMessage: 'Empty Authenticode output', subject: null, thumbprint: null, timestampSubject: null };
  }
  const parsed = JSON.parse(trimmed);
  return {
    status: typeof parsed.Status === 'string' ? parsed.Status : 'Unknown',
    statusMessage: typeof parsed.StatusMessage === 'string' ? parsed.StatusMessage : '',
    subject: typeof parsed.Subject === 'string' && parsed.Subject.trim() ? parsed.Subject.trim() : null,
    thumbprint: typeof parsed.Thumbprint === 'string' && parsed.Thumbprint.trim() ? parsed.Thumbprint.trim() : null,
    timestampSubject:
      typeof parsed.TimestampSubject === 'string' && parsed.TimestampSubject.trim() ? parsed.TimestampSubject.trim() : null,
  };
}

function hasValidTimestamp(codesign) {
  return Boolean(codesign?.timestamp && codesign.timestamp.toLowerCase() !== 'none');
}

function validateMacCodesignDetails(label, detailRes, codesign, { osSigned, requireHardenedRuntime }) {
  const errors = [];
  if (detailRes.status !== 0) {
    errors.push(`${label} codesign -dvv failed: ${combinedOutput(detailRes) || `exit ${detailRes.status}`}`);
    return errors;
  }
  if (osSigned) {
    if (codesign.signatureType !== 'certificate') {
      errors.push(`${label} expected Developer ID certificate signature when osSigned=true, got '${codesign.signatureType}'`);
    }
    if (!codesign.authorities.some((a) => a.startsWith('Developer ID Application:'))) {
      errors.push(`${label} missing 'Developer ID Application:' authority (authorities=${JSON.stringify(codesign.authorities)})`);
    }
    if (requireHardenedRuntime && !codesign.hasHardenedRuntime) {
      errors.push(`${label} missing Hardened Runtime flag when osSigned=true`);
    }
    if (!hasValidTimestamp(codesign)) {
      errors.push(`${label} missing secure timestamp when osSigned=true`);
    }
  } else if (codesign.signatureType !== 'adhoc') {
    errors.push(`${label} expected ad-hoc signature when osSigned=false, got '${codesign.signatureType}'`);
  }
  return errors;
}

function inspectMacAppBundle({ label, appPath, osSigned, requireOsTrust, execFn }) {
  const integrityErrors = [];
  const policyErrors = [];
  const resolvedApp = path.resolve(appPath);
  try {
    assertNonSymlinkDirectory(resolvedApp, `${label} .app bundle`);
  } catch (err) {
    return {
      label,
      appPath: resolvedApp,
      codeResourcesPresent: false,
      deepVerifyPassed: false,
      hostBinarySigned: false,
      pluginHostBinarySigned: false,
      codesign: null,
      hostCodesign: null,
      pluginHostCodesign: null,
      gatekeeper: null,
      stapler: null,
      integrityErrors: [err.message],
      policyErrors: [],
    };
  }

  const codeResourcesPath = path.join(resolvedApp, 'Contents', '_CodeSignature', 'CodeResources');
  let codeResourcesPresent = false;
  try {
    assertRegularNonEmptyFile(codeResourcesPath, `${label} top-level _CodeSignature/CodeResources`);
    codeResourcesPresent = true;
  } catch (err) {
    integrityErrors.push(err.message);
  }

  const deepVerify = execFn('codesign', ['--verify', '--deep', '--strict', '--verbose=2', resolvedApp]);
  const deepVerifyPassed = deepVerify.status === 0;
  if (!deepVerifyPassed) {
    integrityErrors.push(`${label} codesign --verify --deep --strict failed: ${combinedOutput(deepVerify) || `exit ${deepVerify.status}`}`);
  }

  const verifyEmbeddedBinary = (binaryName) => {
    const binPath = path.join(resolvedApp, 'Contents', 'Resources', binaryName);
    let signed = false;
    let details = null;
    try {
      assertRegularNonEmptyFile(binPath, `${label} embedded ${binaryName}`);
      const binVerify = execFn('codesign', ['--verify', '--strict', '--verbose=2', binPath]);
      signed = binVerify.status === 0;
      if (!signed) {
        integrityErrors.push(
          `${label} embedded ${binaryName} codesign verify failed: ${combinedOutput(binVerify) || `exit ${binVerify.status}`}`,
        );
      }
      const binDetailRes = execFn('codesign', ['-dvv', binPath]);
      details = parseCodesignDetails(combinedOutput(binDetailRes));
      integrityErrors.push(
        ...validateMacCodesignDetails(`${label} embedded ${binaryName}`, binDetailRes, details, {
          osSigned,
          requireHardenedRuntime: true,
        }),
      );
    } catch (err) {
      integrityErrors.push(err.message);
    }
    return { signed, details };
  };
  const { signed: hostBinarySigned, details: hostCodesign } = verifyEmbeddedBinary('agistack-host');
  const { signed: pluginHostBinarySigned, details: pluginHostCodesign } = verifyEmbeddedBinary('agistack-plugin-host');

  const detailRes = execFn('codesign', ['-dvv', resolvedApp]);
  const codesign = parseCodesignDetails(combinedOutput(detailRes));
  integrityErrors.push(
    ...validateMacCodesignDetails(label, detailRes, codesign, {
      osSigned,
      requireHardenedRuntime: true,
    }),
  );

  // Read-only OS security policy assessment (never bypasses Gatekeeper or strips quarantine).
  const gatekeeper = parseSpctlAssessment(execFn('spctl', ['--assess', '--type', 'execute', '--verbose=4', resolvedApp]));
  const staplerRes = execFn('xcrun', ['stapler', 'validate', resolvedApp]);
  const stapler = { validated: staplerRes.status === 0, exitCode: staplerRes.status, raw: combinedOutput(staplerRes) };

  if (osSigned || requireOsTrust) {
    if (!gatekeeper.accepted) {
      policyErrors.push(`${label} failed macOS Gatekeeper assessment (spctl): ${gatekeeper.raw || `exit ${gatekeeper.exitCode}`}`);
    }
    if (!stapler.validated) {
      policyErrors.push(`${label} failed Apple notarization staple validation (xcrun stapler validate): ${stapler.raw || `exit ${stapler.exitCode}`}`);
    }
  }

  return {
    label,
    appPath: resolvedApp,
    codeResourcesPresent,
    deepVerifyPassed,
    hostBinarySigned,
    pluginHostBinarySigned,
    codesign,
    hostCodesign,
    pluginHostCodesign,
    gatekeeper,
    stapler,
    integrityErrors,
    policyErrors,
  };
}

function findSingleAppBundle(dir) {
  const entries = fs.readdirSync(dir, { withFileTypes: true }).filter((d) => d.isDirectory() && d.name.endsWith('.app'));
  if (entries.length === 1) return path.join(dir, entries[0].name);
  if (entries.length > 1) throw new Error(`Expected exactly 1 .app bundle in extracted zip, found ${entries.length}`);
  throw new Error(`No .app bundle found in extracted zip directory: ${dir}`);
}

export function verifyMacOsArtifacts({
  appPath,
  zipPath,
  dmgPath,
  osSigned = false,
  requireOsTrust = osSigned,
  execFn = defaultExec,
} = {}) {
  const signed = osSigned === true;
  const mustTrust = requireOsTrust === true;
  if (!appPath && !zipPath) throw new Error('verifyMacOsArtifacts requires --app-path and/or --zip-path');

  const targets = [];
  const integrityErrors = [];
  const policyErrors = [];
  let tmpExtractDir = null;

  try {
    if (appPath) {
      const report = inspectMacAppBundle({ label: 'unpacked-app', appPath, osSigned: signed, requireOsTrust: mustTrust, execFn });
      targets.push(report);
      integrityErrors.push(...report.integrityErrors);
      policyErrors.push(...report.policyErrors);
    }

    if (zipPath) {
      const resolvedZip = path.resolve(zipPath);
      assertRegularNonEmptyFile(resolvedZip, 'macOS distributable .zip');
      tmpExtractDir = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-mac-verify-'));
      const extractRes = execFn('ditto', ['-x', '-k', resolvedZip, tmpExtractDir]);
      if (extractRes.status !== 0) {
        integrityErrors.push(`Failed to extract ${resolvedZip} with ditto: ${combinedOutput(extractRes) || `exit ${extractRes.status}`}`);
      } else {
        const extractedApp = findSingleAppBundle(tmpExtractDir);
        const report = inspectMacAppBundle({ label: 'zip-extracted-app', appPath: extractedApp, osSigned: signed, requireOsTrust: mustTrust, execFn });
        targets.push(report);
        integrityErrors.push(...report.integrityErrors);
        policyErrors.push(...report.policyErrors);
      }
    }
  } finally {
    if (tmpExtractDir) fs.rmSync(tmpExtractDir, { recursive: true, force: true });
  }

  let dmgReport = null;
  if (dmgPath) {
    const resolvedDmg = path.resolve(dmgPath);
    try {
      const st = assertRegularNonEmptyFile(resolvedDmg, 'macOS .dmg installer');
      dmgReport = {
        path: resolvedDmg,
        size: st.size,
        codesignVerified: null,
        authorities: [],
        timestamp: null,
        codesign: null,
        gatekeeper: null,
        stapler: null,
      };
      if (signed || mustTrust) {
        const dmgVerify = execFn('codesign', ['--verify', '--verbose=2', resolvedDmg]);
        const dmgDetailRes = execFn('codesign', ['-dvv', resolvedDmg]);
        const dmgDetails = parseCodesignDetails(combinedOutput(dmgDetailRes));
        dmgReport.codesignVerified = dmgVerify.status === 0;
        dmgReport.codesign = dmgDetails;
        dmgReport.authorities = dmgDetails.authorities;
        dmgReport.timestamp = dmgDetails.timestamp;
        if (dmgVerify.status !== 0) {
          integrityErrors.push(`macOS .dmg codesign --verify failed: ${combinedOutput(dmgVerify) || `exit ${dmgVerify.status}`}`);
        }
        if (dmgDetailRes.status !== 0) {
          integrityErrors.push(`macOS .dmg codesign -dvv failed: ${combinedOutput(dmgDetailRes) || `exit ${dmgDetailRes.status}`}`);
        } else {
          if (!dmgDetails.authorities.some((a) => a.startsWith('Developer ID Application:'))) {
            policyErrors.push(`macOS .dmg missing 'Developer ID Application:' authority`);
          }
          if (!hasValidTimestamp(dmgDetails)) {
            policyErrors.push('macOS .dmg missing secure timestamp');
          }
        }
        const dmgGatekeeper = parseSpctlAssessment(
          execFn('spctl', ['--assess', '--type', 'open', '--context', 'context:primary-signature', '--verbose=4', resolvedDmg]),
        );
        const dmgStaplerRes = execFn('xcrun', ['stapler', 'validate', resolvedDmg]);
        const dmgStapler = { validated: dmgStaplerRes.status === 0, exitCode: dmgStaplerRes.status, raw: combinedOutput(dmgStaplerRes) };
        dmgReport.gatekeeper = dmgGatekeeper;
        dmgReport.stapler = dmgStapler;
        if (!dmgGatekeeper.accepted) {
          policyErrors.push(`macOS .dmg failed Gatekeeper assessment (spctl --type open): ${dmgGatekeeper.raw || `exit ${dmgGatekeeper.exitCode}`}`);
        }
        if (!dmgStapler.validated) {
          policyErrors.push(`macOS .dmg failed Apple notarization staple validation (xcrun stapler validate): ${dmgStapler.raw || `exit ${dmgStapler.exitCode}`}`);
        }
      }
    } catch (err) {
      integrityErrors.push(err.message);
    }
  }

  const hasDmg = Boolean(dmgPath);
  const allGatekeeperAccepted = targets.length > 0 && targets.every((t) => t.gatekeeper?.accepted === true);
  const allStapled = targets.length > 0 && targets.every((t) => t.stapler?.validated === true);
  const dmgGatekeeperAccepted = hasDmg ? dmgReport?.gatekeeper?.accepted === true : null;
  const dmgNotarizedStapled = hasDmg ? dmgReport?.stapler?.validated === true : null;
  const policyReady =
    signed &&
    allGatekeeperAccepted &&
    allStapled &&
    (!hasDmg || (dmgGatekeeperAccepted === true && dmgNotarizedStapled === true)) &&
    policyErrors.length === 0;
  if (mustTrust && !policyReady && policyErrors.length === 0) {
    policyErrors.push('macOS normal OS security policy acceptance (Gatekeeper + Notarization) is not satisfied');
  }
  const errors = [...integrityErrors, ...policyErrors];

  return {
    ok: errors.length === 0,
    platform: 'darwin',
    trustDomain: 'os-artifact-code-signing',
    manifestVerificationNote: MANIFEST_TRUST_SCOPE_NOTE,
    osSigned: signed,
    requireOsTrust: mustTrust,
    artifactIntegrity: {
      passed: integrityErrors.length === 0,
      signingMode: signed ? 'developer-id-notarized' : 'ad-hoc',
      targets: targets.map(({ integrityErrors: _ie, policyErrors: _pe, ...rest }) => rest),
      dmg: dmgReport,
    },
    osSecurityPolicy: {
      policy: 'macos-gatekeeper-and-notarization',
      ready: policyReady,
      gatekeeperAccepted: allGatekeeperAccepted,
      notarizedStapled: allStapled,
      dmgGatekeeperAccepted,
      dmgNotarizedStapled,
      blockers: policyReady ? [] : [...MACOS_OS_SIGNING_BLOCKERS],
    },
    errors,
  };
}

function hasMagicBytes(filePath, expected) {
  const fd = fs.openSync(filePath, 'r');
  try {
    const buf = Buffer.alloc(expected.length);
    const read = fs.readSync(fd, buf, 0, expected.length, 0);
    return read === expected.length && buf.equals(expected);
  } finally {
    fs.closeSync(fd);
  }
}

export function verifyWindowsArtifacts({
  exePath,
  hostPath,
  pluginHostPath,
  elevatePath,
  installerPath,
  osSigned = false,
  requireOsTrust = osSigned,
  windowsPublisherName = '',
  execFn = defaultExec,
} = {}) {
  const signed = osSigned === true;
  const mustTrust = requireOsTrust === true;
  const expectedPublishers = parseWindowsPublisherNames(windowsPublisherName);
  const specs = [
    ['desktop-exe', exePath],
    ['host-exe', hostPath],
    ['plugin-host-exe', pluginHostPath],
    ['elevate-exe', elevatePath],
    ['nsis-installer', installerPath],
  ].filter(([, p]) => Boolean(p));
  if (specs.length === 0) {
    throw new Error(
      'verifyWindowsArtifacts requires at least one of --exe-path, --host-path, --plugin-host-path, --elevate-path, --installer-path',
    );
  }

  const integrityErrors = [];
  const policyErrors = [];
  const files = [];

  if ((signed || mustTrust) && expectedPublishers.length === 0) {
    policyErrors.push('Windows publisher pin (DESKTOP_WINDOWS_PUBLISHER_NAME / --win-publisher) is required when verifying signed Windows artifacts');
  }

  for (const [label, filePath] of specs) {
    const resolved = path.resolve(filePath);
    try {
      const st = assertRegularNonEmptyFile(resolved, label);
      const isPe = hasMagicBytes(resolved, Buffer.from('MZ', 'ascii'));
      if (!isPe) integrityErrors.push(`${label} is not a valid PE binary (missing MZ header): ${resolved}`);

      let authenticode = null;
      let publisherMatch = null;
      if (signed || mustTrust) {
        const psScript = [
          '[Console]::OutputEncoding = [System.Text.Encoding]::UTF8',
          '$sig = Get-AuthenticodeSignature -LiteralPath $env:AGISTACK_VERIFY_PATH',
          '[pscustomobject]@{ Status = [string]$sig.Status; StatusMessage = [string]$sig.StatusMessage; Subject = if ($sig.SignerCertificate) { [string]$sig.SignerCertificate.Subject } else { "" }; Thumbprint = if ($sig.SignerCertificate) { [string]$sig.SignerCertificate.Thumbprint } else { "" }; TimestampSubject = if ($sig.TimeStamperCertificate) { [string]$sig.TimeStamperCertificate.Subject } else { "" } } | ConvertTo-Json -Compress',
        ].join('; ');
        const psRes = execFn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', psScript], {
          env: { ...process.env, AGISTACK_VERIFY_PATH: resolved },
        });
        if (psRes.status !== 0) {
          policyErrors.push(`${label} Get-AuthenticodeSignature failed: ${combinedOutput(psRes) || `exit ${psRes.status}`}`);
        } else {
          authenticode = parseAuthenticodeJson(psRes.stdout);
          if (authenticode.status !== 'Valid') {
            policyErrors.push(`${label} Authenticode signature status is '${authenticode.status}' (${authenticode.statusMessage || 'not valid'})`);
          }
          if (!authenticode.timestampSubject) {
            policyErrors.push(`${label} Authenticode RFC 3161 timestamp is missing (TimeStamperCertificate Subject is empty)`);
          }
          if (!authenticode.subject) {
            policyErrors.push(`${label} Authenticode SignerCertificate Subject is missing`);
          } else if (expectedPublishers.length > 0) {
            publisherMatch = matchesWindowsPublisherNames(authenticode.subject, expectedPublishers);
            if (!publisherMatch.matched) {
              policyErrors.push(`${label} Authenticode subject '${authenticode.subject}' does not match publisher allowlist ${JSON.stringify(expectedPublishers)}`);
            }
          }
        }
      }
      files.push({ label, path: resolved, size: st.size, peHeaderValid: isPe, authenticode, publisherMatch });
    } catch (err) {
      integrityErrors.push(err.message);
    }
  }

  const allValid = files.length > 0 && files.every((f) => f.authenticode?.status === 'Valid');
  const policyReady = signed && allValid && policyErrors.length === 0;
  if (mustTrust && !policyReady && policyErrors.length === 0) {
    policyErrors.push('Windows normal OS security policy acceptance (Authenticode) is not satisfied');
  }
  const errors = [...integrityErrors, ...policyErrors];

  return {
    ok: errors.length === 0,
    platform: 'win32',
    trustDomain: 'os-artifact-code-signing',
    manifestVerificationNote: MANIFEST_TRUST_SCOPE_NOTE,
    osSigned: signed,
    requireOsTrust: mustTrust,
    artifactIntegrity: {
      passed: integrityErrors.length === 0,
      signingMode: signed ? 'authenticode' : 'unsigned',
      files,
    },
    osSecurityPolicy: {
      policy: 'windows-authenticode',
      ready: policyReady,
      authenticodeValid: allValid,
      blockers: policyReady ? [] : [...WINDOWS_OS_SIGNING_BLOCKERS],
    },
    errors,
  };
}

export function verifyLinuxArtifacts({ appImagePath, hostPath, pluginHostPath, osSigned = false } = {}) {
  const resolved = path.resolve(appImagePath || '');
  const integrityErrors = [];
  const checkElfExecutable = (filePath, label) => {
    const resolvedFile = path.resolve(filePath || '');
    const st = assertRegularNonEmptyFile(resolvedFile, label);
    const elfValid = hasMagicBytes(resolvedFile, Buffer.from([0x7f, 0x45, 0x4c, 0x46]));
    if (!elfValid) integrityErrors.push(`${label} is not a valid ELF binary: ${resolvedFile}`);
    const executable = process.platform === 'win32' ? true : (st.mode & 0o111) !== 0;
    if (!executable) integrityErrors.push(`${label} is missing executable permission bits: ${resolvedFile}`);
    return { path: resolvedFile, size: st.size, elfValid, executable };
  };
  let size = 0;
  let elfValid = false;
  let executable = false;
  try {
    ({ size, elfValid, executable } = checkElfExecutable(resolved, 'Linux .AppImage'));
  } catch (err) {
    integrityErrors.push(err.message);
  }
  const embeddedBinaries = [];
  for (const [label, binPath] of [
    ['Linux embedded agistack-host', hostPath],
    ['Linux embedded agistack-plugin-host', pluginHostPath],
  ]) {
    if (!binPath) continue;
    try {
      embeddedBinaries.push({ label, ...checkElfExecutable(binPath, label) });
    } catch (err) {
      integrityErrors.push(err.message);
    }
  }

  return {
    ok: integrityErrors.length === 0,
    platform: 'linux',
    trustDomain: 'os-artifact-code-signing',
    manifestVerificationNote: MANIFEST_TRUST_SCOPE_NOTE,
    osSigned: osSigned === true,
    requireOsTrust: false,
    artifactIntegrity: {
      passed: integrityErrors.length === 0,
      signingMode: 'checksum-and-ed25519-manifest',
      path: resolved,
      size,
      elfValid,
      executable,
      embeddedBinaries,
    },
    osSecurityPolicy: {
      policy: 'linux-checksum-and-ed25519-manifest',
      ready: integrityErrors.length === 0,
      blockers: [],
    },
    errors: integrityErrors,
  };
}

export function formatMarkdownSummary(report, arch = '') {
  const title = arch ? `${report.platform}-${arch}` : report.platform;
  const lines = [
    `### OS Artifact Verification (${title})`,
    '',
    '| Check | Result |',
    '| --- | --- |',
    `| Update Manifest Trust | Separate (\`scripts/desktop-update-manifest.mjs verify\`; Ed25519 + SHA-512 only) |`,
    `| Artifact Code-Signature / Binary Integrity | \`${report.artifactIntegrity.passed}\` (mode: \`${report.artifactIntegrity.signingMode}\`) |`,
    `| Normal OS Security Policy (\`${report.osSecurityPolicy.policy}\`) | \`${report.osSecurityPolicy.ready ? 'ready' : 'blocked_unsigned'}\` |`,
  ];
  if (report.platform === 'darwin') {
    lines.push(`| macOS Gatekeeper (\`spctl --assess\`) | \`${report.osSecurityPolicy.gatekeeperAccepted}\` |`);
    lines.push(`| Apple Notarization (\`xcrun stapler validate\`) | \`${report.osSecurityPolicy.notarizedStapled}\` |`);
    if (report.osSecurityPolicy.dmgGatekeeperAccepted !== null && report.osSecurityPolicy.dmgGatekeeperAccepted !== undefined) {
      lines.push(`| macOS DMG Gatekeeper (\`spctl --assess --type open\`) | \`${report.osSecurityPolicy.dmgGatekeeperAccepted}\` |`);
    }
    if (report.osSecurityPolicy.dmgNotarizedStapled !== null && report.osSecurityPolicy.dmgNotarizedStapled !== undefined) {
      lines.push(`| macOS DMG Notarization (\`xcrun stapler validate\`) | \`${report.osSecurityPolicy.dmgNotarizedStapled}\` |`);
    }
  } else if (report.platform === 'win32') {
    lines.push(`| Windows Authenticode (\`Get-AuthenticodeSignature\`) | \`${report.osSecurityPolicy.authenticodeValid}\` |`);
  }
  if (report.osSecurityPolicy.blockers.length > 0) {
    lines.push(`| OS Trust Blockers | ${report.osSecurityPolicy.blockers.join('; ')} |`);
  }
  lines.push('');
  return `${lines.join('\n')}\n`;
}

function setCliFlag(flags, key, value) {
  if (!REPEATABLE_CLI_FLAGS.has(key)) {
    flags[key] = value;
    return;
  }
  if (flags[key] === undefined) flags[key] = [value];
  else flags[key].push(value);
}

function parseCliFlags(args) {
  const flags = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) throw new Error(`Unexpected positional argument: ${tok}`);
    if (tok.startsWith('--no-')) { setCliFlag(flags, tok.slice(5), 'false'); continue; }
    const eq = tok.indexOf('=');
    if (eq > 0) { setCliFlag(flags, tok.slice(2, eq), tok.slice(eq + 1)); continue; }
    const key = tok.slice(2);
    const next = args[i + 1];
    if (next !== undefined && !next.startsWith('--')) { setCliFlag(flags, key, next); i += 1; }
    else setCliFlag(flags, key, 'true');
  }
  return flags;
}

const parseBool = (val, fallback = false) => {
  if (val === undefined) return fallback;
  if (val === 'true' || val === '1') return true;
  if (val === 'false' || val === '0') return false;
  throw new Error(`Invalid boolean flag value: ${val}`);
};

function runCli(argv) {
  const [cmd, ...rest] = argv;
  if (cmd !== 'verify') throw new Error(`Unknown subcommand '${cmd ?? ''}'. Expected: verify`);
  const f = parseCliFlags(rest);
  const platform = f.platform || process.platform;
  const osSigned = parseBool(f['os-signed'], false);
  const requireOsTrust = parseBool(f['require-os-trust'], osSigned);

  let result;
  if (platform === 'darwin') {
    result = verifyMacOsArtifacts({
      appPath: f['app-path'],
      zipPath: f['zip-path'],
      dmgPath: f['dmg-path'],
      osSigned,
      requireOsTrust,
    });
  } else if (platform === 'win32') {
    result = verifyWindowsArtifacts({
      exePath: f['exe-path'],
      hostPath: f['host-path'],
      pluginHostPath: f['plugin-host-path'],
      elevatePath: f['elevate-path'],
      installerPath: f['installer-path'],
      osSigned,
      requireOsTrust,
      windowsPublisherName: f['win-publisher'] ?? '',
    });
  } else if (platform === 'linux') {
    result = verifyLinuxArtifacts({
      appImagePath: f['appimage-path'],
      hostPath: f['host-path'],
      pluginHostPath: f['plugin-host-path'],
      osSigned,
    });
  } else {
    throw new Error(`Unsupported platform for OS artifact verification: ${platform}`);
  }

  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  if (f['summary-file']) {
    fs.appendFileSync(f['summary-file'], formatMarkdownSummary(result, f.arch || ''), 'utf8');
  }
  if (!result.ok) {
    for (const err of result.errors) process.stderr.write(`ERROR: ${err}\n`);
    process.exitCode = 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { runCli(process.argv.slice(2)); }
  catch (err) { process.stderr.write(`ERROR: ${err instanceof Error ? err.message : String(err)}\n`); process.exitCode = 1; }
}
