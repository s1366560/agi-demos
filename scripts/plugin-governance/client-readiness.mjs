// Client-First formal release readiness verifier and transitive deferral engine.
// Verifies actual signed Desktop/Host GitHub Releases (6 platforms, 5 unified
// manifests + Ed25519 signatures, SHA256SUMS.txt, and signed host-contracts.json).
// Never treats PR CI green, draft releases, partial platform sets, or beta
// releases (for stable plugins) as release readiness.
import {
  UNIFIED_MANIFEST_NAMES,
  parseManifestYaml,
  verifyDetachedEd25519,
} from '../desktop-update-manifest.mjs';
import {
  compareSemver,
  isPrerelease,
  parseSemver,
  trySatisfiesRange,
  validateSemverRange,
} from './semver.mjs';

export const DESKTOP_REQUIRED_PLATFORMS = Object.freeze([
  'macos-x86_64',
  'macos-aarch64',
  'windows-x86_64',
  'windows-aarch64',
  'linux-x86_64',
  'linux-aarch64',
]);

/**
 * Parse canonical Desktop GitHub Release tags published in the dedicated
 * Desktop release repository (e.g. `v0.2.0`, `v0.2.0-beta.1`, `v0.3.0`).
 * Rejects non-canonical tags (`desktop-v*`, plugin tags, malformed SemVer).
 */
export function parseDesktopReleaseTag(rawTag) {
  if (typeof rawTag !== 'string') return null;
  const trimmed = rawTag.trim();
  if (!trimmed.startsWith('v')) return null;
  const verRaw = trimmed.slice(1);
  if (!verRaw) return null;
  try {
    const parsed = parseSemver(verRaw);
    return {
      tag: trimmed,
      version: parsed.raw,
      prerelease: parsed.prerelease.length > 0,
    };
  } catch {
    return null;
  }
}

function compareSchemaVersions(a, b) {
  const parse = (raw) => String(raw ?? '2.0').split('.').map((n) => Number.parseInt(n, 10) || 0);
  const pa = parse(a);
  const pb = parse(b);
  const len = Math.max(pa.length, pb.length);
  for (let i = 0; i < len; i += 1) {
    const x = pa[i] ?? 0;
    const y = pb[i] ?? 0;
    if (x !== y) return x < y ? -1 : 1;
  }
  return 0;
}

function toUtf8Buffer(value) {
  if (Buffer.isBuffer(value)) return value;
  if (value instanceof Uint8Array) return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
  if (typeof value === 'string') return Buffer.from(value, 'utf8');
  return null;
}

function hasNonEmptyAsset(assets, name) {
  if (!assets || typeof assets !== 'object') return false;
  const val = assets[name];
  if (typeof val === 'string') return val.trim().length > 0;
  if (Buffer.isBuffer(val) || val instanceof Uint8Array) return val.byteLength > 0;
  return false;
}

const SHA256SUM_LINE_RE = /^([0-9a-f]{64})\s+\*?([^\s/\\]+)$/i;

function parseSha256Sums(rawText) {
  const entries = new Map();
  for (const rawLine of String(rawText ?? '').split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    const match = SHA256SUM_LINE_RE.exec(trimmed);
    if (!match) return { ok: false, error: `Malformed SHA256SUMS.txt line: '${trimmed}'` };
    entries.set(match[2], match[1].toLowerCase());
  }
  if (entries.size === 0) return { ok: false, error: 'SHA256SUMS.txt contains no checksum entries' };
  return { ok: true, entries };
}

function classifyManifestPlatforms(manifestName, files) {
  const urls = files.map((f) => String(f.url ?? ''));
  const hasArm = (url) => /arm64|aarch64/i.test(url);
  switch (manifestName) {
    case 'latest-mac.yml': {
      const out = [];
      if (urls.some((u) => !hasArm(u))) out.push('macos-x86_64');
      if (urls.some((u) => hasArm(u))) out.push('macos-aarch64');
      return out;
    }
    case 'latest.yml':
      return urls.some((u) => !hasArm(u)) ? ['windows-x86_64'] : [];
    case 'latest-arm64.yml':
      return urls.some((u) => hasArm(u)) ? ['windows-aarch64'] : [];
    case 'latest-linux.yml':
      return urls.some((u) => !hasArm(u)) ? ['linux-x86_64'] : [];
    case 'latest-linux-arm64.yml':
      return urls.some((u) => hasArm(u)) ? ['linux-aarch64'] : [];
    default:
      return [];
  }
}

export function verifyClientReleaseReadiness({
  release,
  trustedKeys,
  requiredChannel = 'stable',
  requiredContracts = {},
  requiredServiceFingerprints = {},
  requiredHostApi = null,
  requiredSchemaVersion = null,
  requiredCapabilities = [],
  minHostVersion = null,
  minClientVersion = null,
} = {}) {
  // 1) Reject PR CI or non-release sources fail-closed.
  if (!release || typeof release !== 'object' || release.source === 'pr_ci' || (release.source && release.source !== 'github_release')) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_NOT_RELEASED',
      message: `Client release source '${String(release?.source ?? 'missing')}' is not a formal GitHub Release; PR CI green is never release readiness`,
    };
  }

  // 2) Reject unpublished draft releases.
  if (release.draft === true) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_DRAFT_RELEASE',
      message: `Client release '${String(release.tag ?? release.version ?? 'unknown')}' is still a draft`,
    };
  }

  // 2.5) Strictly validate canonical Desktop release tag format (`v<semver>`) and bind it to version.
  let tagVersion = null;
  if (release.tag !== undefined && release.tag !== null) {
    const parsedTag = parseDesktopReleaseTag(release.tag);
    if (!parsedTag) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_TAG_INVALID',
        message: `Client release tag '${String(release.tag)}' does not match canonical Desktop release tag format 'v<semver>'`,
      };
    }
    tagVersion = parsedTag.version;
    if (
      typeof release.version === 'string'
      && release.version.trim()
      && release.version.trim() !== tagVersion
    ) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_TAG_INVALID',
        message: `Client release tag '${release.tag}' version '${tagVersion}' mismatches declared version '${release.version.trim()}'`,
      };
    }
  }

  // 3) Enforce channel discipline: beta Desktop unlocks prerelease plugins ONLY, never stable.
  const isBeta = release.prerelease === true
    || release.channel === 'beta'
    || (tagVersion !== null && isPrerelease(tagVersion));
  if (requiredChannel === 'stable' && isBeta) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_CHANNEL_MISMATCH',
      message: `Prerelease/beta Client '${String(release.version ?? release.tag)}' cannot unlock stable plugin publication`,
    };
  }

  // 4) Check declared platforms if supplied (real artifact completeness is also verified below).
  if (Array.isArray(release.platforms)) {
    const declaredPlatforms = new Set(release.platforms);
    const missingDeclared = DESKTOP_REQUIRED_PLATFORMS.filter((p) => !declaredPlatforms.has(p));
    if (missingDeclared.length > 0) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_PARTIAL_PLATFORMS',
        missing_platforms: missingDeclared,
        message: `Client release '${String(release.version ?? release.tag)}' is missing platform(s): ${missingDeclared.join(', ')}`,
      };
    }
  }

  // 5) Verify all 5 unified update manifests, their detached .sig files, SHA256SUMS.txt, and signed host-contracts.json.
  const assets = release.assets && typeof release.assets === 'object' ? release.assets : {};
  const requiredAssetNames = [
    ...UNIFIED_MANIFEST_NAMES,
    ...UNIFIED_MANIFEST_NAMES.map((name) => `${name}.sig`),
    'SHA256SUMS.txt',
    'host-contracts.json',
    'host-contracts.json.sig',
  ];
  const missingAssets = requiredAssetNames.filter((name) => !hasNonEmptyAsset(assets, name));
  if (missingAssets.length > 0) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_ASSETS_INCOMPLETE',
      missing_assets: missingAssets,
      message: `Client release '${String(release.version ?? release.tag)}' is missing required asset(s): ${missingAssets.join(', ')}`,
    };
  }

  const parsedSums = parseSha256Sums(toUtf8Buffer(assets['SHA256SUMS.txt']).toString('utf8'));
  if (!parsedSums.ok) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_ASSETS_INCOMPLETE',
      message: parsedSums.error,
    };
  }
  const availableAssetNames = new Set([
    ...Object.keys(assets),
    ...(Array.isArray(release.asset_names) ? release.asset_names : []),
  ]);

  // 6) Cryptographic Ed25519 signature verification over every manifest and host-contracts.json,
  //    plus actual installer presence & SHA256SUMS.txt binding for all 6 platforms.
  const verifiedPlatforms = new Set();
  const missingInstallers = [];
  let verifiedVersion = tagVersion
    ?? (typeof release.version === 'string' && release.version.trim() ? release.version.trim() : null);
  try {
    for (const name of UNIFIED_MANIFEST_NAMES) {
      const payloadBuf = toUtf8Buffer(assets[name]);
      const sigRaw = typeof assets[`${name}.sig`] === 'string'
        ? assets[`${name}.sig`]
        : toUtf8Buffer(assets[`${name}.sig`])?.toString('utf8');
      verifyDetachedEd25519(payloadBuf, sigRaw, trustedKeys);
      const parsed = parseManifestYaml(payloadBuf.toString('utf8'));
      if (typeof parsed.version !== 'string' || !parsed.version.trim()) {
        return {
          ready: false,
          code: 'BLOCK_CLIENT_SIGNATURE_INVALID',
          message: `Manifest ${name} is missing a valid version`,
        };
      }
      if (verifiedVersion === null) {
        verifiedVersion = parsed.version.trim();
      } else if (parsed.version.trim() !== verifiedVersion) {
        return {
          ready: false,
          code: 'BLOCK_CLIENT_SIGNATURE_INVALID',
          message: `Manifest ${name} version '${parsed.version}' mismatches release version '${verifiedVersion}'`,
        };
      }
      const presentFiles = [];
      for (const file of parsed.files) {
        const presentInRelease = availableAssetNames.has(file.url);
        const presentInSums = parsedSums.entries.has(file.url);
        if (!presentInRelease || !presentInSums) {
          missingInstallers.push(`${file.url}(asset=${presentInRelease},sha256=${presentInSums})`);
          continue;
        }
        presentFiles.push(file);
      }
      for (const plat of classifyManifestPlatforms(name, presentFiles)) {
        verifiedPlatforms.add(plat);
      }
    }
    const contractsBuf = toUtf8Buffer(assets['host-contracts.json']);
    const contractsSigRaw = typeof assets['host-contracts.json.sig'] === 'string'
      ? assets['host-contracts.json.sig']
      : toUtf8Buffer(assets['host-contracts.json.sig'])?.toString('utf8');
    verifyDetachedEd25519(contractsBuf, contractsSigRaw, trustedKeys);
  } catch (err) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_SIGNATURE_INVALID',
      message: err instanceof Error ? err.message : String(err),
    };
  }

  const missingVerifiedPlatforms = DESKTOP_REQUIRED_PLATFORMS.filter((p) => !verifiedPlatforms.has(p));
  if (missingVerifiedPlatforms.length > 0 || missingInstallers.length > 0) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_PARTIAL_PLATFORMS',
      missing_platforms: missingVerifiedPlatforms,
      missing_installers: missingInstallers,
      message: `Client release '${String(release.version ?? release.tag)}' lacks verified platform installers/checksums (missing platforms: [${missingVerifiedPlatforms.join(', ')}], missing files: [${missingInstallers.join(', ')}])`,
    };
  }

  // 7) Parse signed host-contracts.json, bind it to the verified release/manifest version,
  //    and verify contract satisfaction.
  let hostContracts;
  try {
    hostContracts = JSON.parse(toUtf8Buffer(assets['host-contracts.json']).toString('utf8'));
  } catch (err) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
      message: `Invalid host-contracts.json payload: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  if (typeof hostContracts?.host_version !== 'string' || hostContracts.host_version.trim() !== verifiedVersion) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_SIGNATURE_INVALID',
      message: `Signed host-contracts.json host_version '${String(hostContracts?.host_version ?? 'missing')}' mismatches verified release version '${String(verifiedVersion)}'`,
    };
  }
  if (
    hostContracts?.client_version !== undefined
    && hostContracts.client_version !== null
    && String(hostContracts.client_version).trim() !== verifiedVersion
  ) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_SIGNATURE_INVALID',
      message: `Signed host-contracts.json client_version '${String(hostContracts.client_version)}' mismatches verified release version '${String(verifiedVersion)}'`,
    };
  }
  if (requiredChannel === 'stable' && (hostContracts.channel === 'beta' || isPrerelease(verifiedVersion))) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_CHANNEL_MISMATCH',
      message: `Prerelease/beta Client '${verifiedVersion}' cannot unlock stable plugin publication`,
    };
  }

  if (minHostVersion) {
    try {
      parseSemver(minHostVersion);
    } catch (err) {
      return {
        ready: false,
        code: 'BLOCK_INVALID_SEMVER_RANGE',
        message: `Invalid min_host_version '${String(minHostVersion)}': ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    if (compareSemver(hostContracts.host_version, minHostVersion) < 0) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: `Client host_version '${hostContracts.host_version}' is below required min_host_version '${minHostVersion}'`,
      };
    }
  }

  if (minClientVersion) {
    try {
      parseSemver(minClientVersion);
    } catch (err) {
      return {
        ready: false,
        code: 'BLOCK_INVALID_SEMVER_RANGE',
        message: `Invalid min_client_version '${String(minClientVersion)}': ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    if (compareSemver(verifiedVersion, minClientVersion) < 0) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: `Client version '${verifiedVersion}' is below required min_client_version '${minClientVersion}'`,
      };
    }
  }

  if (requiredHostApi) {
    try {
      validateSemverRange(requiredHostApi);
    } catch (err) {
      return {
        ready: false,
        code: 'BLOCK_INVALID_SEMVER_RANGE',
        message: `Invalid required host_api range '${requiredHostApi}': ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    const apiMatch = hostContracts?.host_api
      ? trySatisfiesRange(hostContracts.host_api, requiredHostApi)
      : { ok: true, matched: false };
    if (!apiMatch.ok || !apiMatch.matched) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: `Client host_api '${String(hostContracts?.host_api ?? 'missing')}' does not satisfy '${requiredHostApi}'`,
      };
    }
  }

  if (
    requiredSchemaVersion
    && (!hostContracts?.max_schema_version || compareSchemaVersions(hostContracts.max_schema_version, requiredSchemaVersion) < 0)
  ) {
    return {
      ready: false,
      code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
      message: `Client max_schema_version '${String(hostContracts?.max_schema_version ?? 'missing')}' is below required '${requiredSchemaVersion}'`,
    };
  }

  const hostCaps = new Set(Array.isArray(hostContracts?.capabilities) ? hostContracts.capabilities : []);
  for (const cap of requiredCapabilities ?? []) {
    if (!hostCaps.has(cap)) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: `Client release '${String(release.version ?? hostContracts?.host_version)}' lacks required capability '${cap}'`,
      };
    }
  }

  const hostServiceContracts = hostContracts?.service_contracts && typeof hostContracts.service_contracts === 'object'
    ? hostContracts.service_contracts
    : {};
  const expectedFingerprints = requiredServiceFingerprints && typeof requiredServiceFingerprints === 'object'
    ? requiredServiceFingerprints
    : {};
  for (const [service, range] of Object.entries(requiredContracts ?? {})) {
    try {
      validateSemverRange(range);
    } catch (err) {
      return {
        ready: false,
        code: 'BLOCK_INVALID_SEMVER_RANGE',
        message: `Invalid required service contract range ${service}@'${range}': ${err instanceof Error ? err.message : String(err)}`,
      };
    }
    const expectedFp = typeof expectedFingerprints[service] === 'string' && expectedFingerprints[service].trim()
      ? expectedFingerprints[service].trim()
      : null;
    const supported = Array.isArray(hostServiceContracts[service]) ? hostServiceContracts[service] : [];
    const matched = supported.some((entry) => {
      const ver = typeof entry === 'string' ? entry : entry?.contract_version;
      if (typeof ver !== 'string' || !trySatisfiesRange(ver, range).matched) return false;
      if (!expectedFp) return true;
      return typeof entry === 'object' && entry !== null && entry.fingerprint === expectedFp;
    });
    if (!matched) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: expectedFp
          ? `Client release '${String(release.version ?? hostContracts?.host_version)}' does not satisfy service contract ${service}@${range} with fingerprint ${expectedFp}`
          : `Client release '${String(release.version ?? hostContracts?.host_version)}' does not satisfy service contract ${service}@${range}`,
      };
    }
  }
  for (const [service, rawFp] of Object.entries(expectedFingerprints)) {
    if (Object.prototype.hasOwnProperty.call(requiredContracts ?? {}, service)) continue;
    const expectedFp = typeof rawFp === 'string' ? rawFp.trim() : '';
    if (!expectedFp) continue;
    const supported = Array.isArray(hostServiceContracts[service]) ? hostServiceContracts[service] : [];
    const matched = supported.some(
      (entry) => typeof entry === 'object' && entry !== null && entry.fingerprint === expectedFp,
    );
    if (!matched) {
      return {
        ready: false,
        code: 'BLOCK_CLIENT_CONTRACT_UNSATISFIED',
        message: `Client release '${String(release.version ?? hostContracts?.host_version)}' does not advertise matching service fingerprint ${expectedFp} for ${service}`,
      };
    }
  }

  return {
    ready: true,
    code: 'CLIENT_READY',
    client_version: release.version ?? hostContracts.host_version,
    channel: isBeta ? 'beta' : 'stable',
    host_contracts: hostContracts,
  };
}

export function findReadyClientRelease({
  clientReleases = [],
  trustedKeys = {},
  requiredChannel = 'stable',
  requiredContracts = {},
  requiredServiceFingerprints = {},
  requiredHostApi = null,
  requiredSchemaVersion = null,
  requiredCapabilities = [],
  minHostVersion = null,
  minClientVersion = null,
} = {}) {
  const readyMatches = [];
  const failures = [];
  for (const release of clientReleases ?? []) {
    const check = verifyClientReleaseReadiness({
      release,
      trustedKeys,
      requiredChannel,
      requiredContracts,
      requiredServiceFingerprints,
      requiredHostApi,
      requiredSchemaVersion,
      requiredCapabilities,
      minHostVersion,
      minClientVersion,
    });
    if (check.ready) {
      readyMatches.push(check);
    } else {
      failures.push({
        tag: release?.tag ?? release?.version ?? 'unknown',
        code: check.code,
        message: check.message,
      });
    }
  }
  if (readyMatches.length > 0) {
    readyMatches.sort((a, b) => compareSemver(b.client_version, a.client_version));
    return { ready: true, match: readyMatches[0], failures };
  }
  return {
    ready: false,
    match: null,
    failures: failures.length > 0
      ? failures
      : [{ tag: 'none', code: 'BLOCK_CLIENT_NOT_RELEASED', message: 'No released Client artifacts available' }],
  };
}

export function evaluatePluginsClientReadiness({
  items,
  inventory,
  changesets = null,
  reusableVersionByPlugin = null,
  clientReleases = [],
  trustedKeys = {},
}) {
  const byId = new Map(items.map((item) => [item.plugin_id, item]));
  const deferredPluginIds = new Set();
  const deferItem = (item, extraFields, reasonTag) => {
    const retainedVersion = reusableVersionByPlugin?.has(item.plugin_id)
      ? reusableVersionByPlugin.get(item.plugin_id)
      : item.from_version;
    item.deferred_target_version = item.to_version;
    item.action = 'deferred_waiting_for_client';
    item.verdict = 'DEFERRED_WAITING_FOR_CLIENT';
    item.to_version = retainedVersion;
    item.prerelease = Boolean(retainedVersion && isPrerelease(retainedVersion));
    Object.assign(item, extraFields);
    item.trigger_reasons = [...(item.trigger_reasons ?? []), reasonTag];
    deferredPluginIds.add(item.plugin_id);
  };

  // Pass 1: defer contract-upgrading publish items whose Client release is not yet ready.
  for (const item of items) {
    if (item.action !== 'publish' || item.requires_client_first !== true) continue;
    const plugin = inventory.byId.get(item.plugin_id);
    const check = findReadyClientRelease({
      clientReleases,
      trustedKeys,
      requiredChannel: item.prerelease ? 'beta' : 'stable',
      requiredContracts: item.required_service_contracts ?? plugin?.serviceContracts ?? {},
      requiredServiceFingerprints: plugin?.serviceFingerprints ?? {},
      requiredHostApi: item.host_api_range ?? plugin?.hostApiRange ?? null,
      requiredSchemaVersion: item.schema_version ?? plugin?.schemaVersion ?? null,
      requiredCapabilities: item.required_capabilities ?? plugin?.requiredCapabilities ?? [],
      minHostVersion: item.min_host_version ?? null,
      minClientVersion: item.min_client_version ?? null,
    });
    if (check.ready) {
      item.satisfied_by_client_version = check.match.client_version;
      continue;
    }
    deferItem(
      item,
      { client_readiness_failures: check.failures },
      `waiting_for_client_release:${check.failures[0].code}`,
    );
  }

  // Pass 2: fixed-point propagation for (a) plugins depending on a deferred plugin's
  // new version and (b) sibling plugins co-declared in the same multi-plugin changeset
  // file so every changeset is consumed atomically without leaving stale bump entries.
  const csFiles = Array.isArray(changesets?.files) ? changesets.files : [];
  let changed = true;
  while (changed) {
    changed = false;
    for (const item of items) {
      if (item.action !== 'publish') continue;
      const plugin = inventory.byId.get(item.plugin_id);
      if (!plugin) continue;
      let deferredByDep = null;
      for (const dep of plugin.dependencies ?? []) {
        if (!deferredPluginIds.has(dep.target)) continue;
        const depItem = byId.get(dep.target);
        const currentDepVer = depItem?.to_version ?? null;
        if (dep.optional) {
          if (!dep.version_range || !currentDepVer || trySatisfiesRange(currentDepVer, dep.version_range).matched) {
            continue;
          }
          deferredByDep = dep.target;
          break;
        }
        const satisfiedByCurrent = currentDepVer
          && (!dep.version_range || trySatisfiesRange(currentDepVer, dep.version_range).matched);
        if (!satisfiedByCurrent) {
          deferredByDep = dep.target;
          break;
        }
      }
      if (deferredByDep) {
        deferItem(
          item,
          { blocked_by_dependency: deferredByDep },
          `waiting_for_deferred_dependency:${deferredByDep}`,
        );
        changed = true;
        continue;
      }

      const sharedCs = csFiles.find((cs) => Array.isArray(cs.changes)
        && cs.changes.some((c) => c.plugin_id === item.plugin_id && c.bump !== 'none')
        && cs.changes.some((c) => deferredPluginIds.has(c.plugin_id)));
      if (sharedCs) {
        deferItem(
          item,
          { blocked_by_shared_changeset: sharedCs.id },
          `waiting_for_shared_changeset:${sharedCs.id}`,
        );
        changed = true;
      }
    }
  }

  return { deferredPluginIds };
}
