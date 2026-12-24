// Effective compatibility policy resolution, minimum client/Host derivation,
// and fail-closed contract continuity checks across historical published baselines.
import {
  compareSemver,
  isPrerelease,
  parseSemver,
  trySatisfiesRange,
  validateSemverRange,
} from './semver.mjs';

export const DEFAULT_DESKTOP_020_BASELINE = Object.freeze({
  id: 'desktop-0.2.0',
  host_version: '0.2.0',
  client_version: '0.2.0',
  host_api: '0.2.0',
  max_schema_version: '2.2',
  channel: 'stable',
  capabilities: ['execution:process'],
  service_contracts: { bot: ['2.0.0'] },
});

const SHA256_HEX_RE = /^[a-f0-9]{64}$/i;

function isPlainObject(value) {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function cmpCodepoint(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

export function normalizeContractMap(map) {
  if (!isPlainObject(map)) return {};
  const out = {};
  for (const key of Object.keys(map).sort(cmpCodepoint)) {
    if (typeof map[key] === 'string' && map[key].trim()) {
      out[key] = map[key].trim();
    }
  }
  return out;
}

export function compareSchemaVersions(a, b) {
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

export function baselineSupportsRequirements(baseline, {
  hostApi = null,
  schemaVersion = null,
  requiredCapabilities = [],
  serviceContracts = {},
  minHostVersion = null,
  minClientVersion = null,
  serviceNames = [],
  verifiedBaselines = null,
} = {}) {
  if (!baseline || typeof baseline !== 'object') return false;
  if (minHostVersion && baseline.host_version) {
    try {
      if (compareSemver(baseline.host_version, minHostVersion) < 0) return false;
    } catch {
      return false;
    }
  }
  if (minClientVersion && baseline.client_version) {
    try {
      if (compareSemver(baseline.client_version, minClientVersion) < 0) return false;
    } catch {
      return false;
    }
  }
  if (schemaVersion && baseline.max_schema_version
    && compareSchemaVersions(schemaVersion, baseline.max_schema_version) > 0) {
    return false;
  }
  if (hostApi) {
    const res = trySatisfiesRange(baseline.host_api ?? '0.0.0', hostApi);
    if (!res.ok || !res.matched) return false;
  }
  const caps = new Set(Array.isArray(baseline.capabilities) ? baseline.capabilities : []);
  for (const cap of requiredCapabilities ?? []) {
    if (!caps.has(cap)) return false;
  }
  const hostServices = isPlainObject(baseline.service_contracts) ? baseline.service_contracts : {};
  for (const [svc, range] of Object.entries(serviceContracts ?? {})) {
    const versions = Array.isArray(hostServices[svc]) ? hostServices[svc] : [];
    const ok = versions.some((v) => typeof v === 'string' && trySatisfiesRange(v, range).matched);
    if (!ok) return false;
  }
  if (Array.isArray(serviceNames) && serviceNames.length > 0 && verifiedBaselines) {
    const allDeclared = serviceNames.every((svc) => Object.prototype.hasOwnProperty.call(serviceContracts ?? {}, svc));
    const verifiedSet = verifiedBaselines instanceof Set ? verifiedBaselines : new Set(verifiedBaselines);
    if (!allDeclared && !verifiedSet.has(baseline.id)) {
      return false;
    }
  }
  return true;
}

/**
 * Mirror crates/plugins/src/compat_resolver.rs::derive_min_versions:
 * pick the lowest-client-version Host release baseline that satisfies all
 * effective contracts on the target channel.
 */
export function deriveMinVersionsForPolicy(requirements, hostReleases, channel = 'stable') {
  const releases = Array.isArray(hostReleases) ? hostReleases : [];
  const isBetaChannel = channel === 'beta' || channel === 'prerelease';
  const matching = [];
  for (const rel of releases) {
    if (!rel || typeof rel !== 'object') continue;
    if (!isBetaChannel && rel.channel !== 'stable') continue;
    if (!baselineSupportsRequirements(rel, requirements)) continue;
    if (typeof rel.client_version !== 'string' || typeof rel.host_version !== 'string') continue;
    try {
      parseSemver(rel.client_version);
      parseSemver(rel.host_version);
      matching.push(rel);
    } catch {
      // Malformed baseline entries are caught by auditBaselineRollbackCoverage.
    }
  }
  matching.sort((a, b) => compareSemver(a.client_version, b.client_version));
  if (matching.length === 0) {
    return { minHostVersion: null, minClientVersion: null };
  }
  return {
    minHostVersion: matching[0].host_version,
    minClientVersion: matching[0].client_version,
  };
}

export function validatePolicyPackageOverrides(policy) {
  const blockers = [];
  const overrides = isPlainObject(policy?.package_overrides) ? policy.package_overrides : {};
  const knownBaselineIds = new Set(
    (Array.isArray(policy?.host_releases) ? policy.host_releases : [])
      .map((r) => (typeof r?.id === 'string' ? r.id.trim() : ''))
      .filter(Boolean),
  );

  for (const [key, ov] of Object.entries(overrides)) {
    const at = key.indexOf('@');
    const pluginId = at > 0 ? key.slice(0, at).trim() : '';
    const ver = at > 0 ? key.slice(at + 1).trim() : '';
    if (!pluginId || !ver || !isPlainObject(ov)) {
      blockers.push({
        code: 'BLOCK_INVALID_POLICY_OVERRIDE',
        plugin_id: pluginId || '*',
        message: `Invalid compatibility policy override '${key}' (expected '<plugin_id>@<version>' or '<plugin_id>@*')`,
      });
      continue;
    }
    const isWildcard = ver === '*';
    const rawVerified = Array.isArray(ov.verified_baselines) ? ov.verified_baselines : [];
    const verifiedList = rawVerified.filter((b) => typeof b === 'string' && b.trim());
    const hasExpectedShaField = ov.expected_sha256 !== undefined && ov.expected_sha256 !== null;
    const expectedSha = typeof ov.expected_sha256 === 'string' ? ov.expected_sha256.trim() : '';

    if (isWildcard && rawVerified.length > 0) {
      blockers.push({
        code: 'BLOCK_WILDCARD_VERIFIED_BASELINES',
        plugin_id: pluginId,
        message: `Wildcard policy override '${key}' must not declare verified_baselines (verification receipts must bind an exact version and expected_sha256)`,
      });
    }
    if (isWildcard && hasExpectedShaField) {
      blockers.push({
        code: 'BLOCK_WILDCARD_EXPECTED_SHA256',
        plugin_id: pluginId,
        message: `Wildcard policy override '${key}' must not declare expected_sha256`,
      });
    }
    if (hasExpectedShaField && (!expectedSha || !SHA256_HEX_RE.test(expectedSha))) {
      blockers.push({
        code: 'BLOCK_INVALID_EXPECTED_SHA256',
        plugin_id: pluginId,
        message: `Policy override '${key}' has invalid expected_sha256 '${String(ov.expected_sha256)}' (expected 64 hex chars)`,
      });
    }
    if (!isWildcard && rawVerified.length > 0 && (!expectedSha || !SHA256_HEX_RE.test(expectedSha))) {
      blockers.push({
        code: 'BLOCK_UNPINNED_VERIFIED_BASELINES',
        plugin_id: pluginId,
        message: `Policy override '${key}' declares verified_baselines without pinning immutable expected_sha256`,
      });
    }
    for (const rawId of rawVerified) {
      const baselineId = typeof rawId === 'string' ? rawId.trim() : '';
      if (!baselineId || (knownBaselineIds.size > 0 && !knownBaselineIds.has(baselineId))) {
        blockers.push({
          code: 'BLOCK_UNKNOWN_VERIFIED_BASELINE',
          plugin_id: pluginId,
          message: `Policy override '${key}' references unknown verified_baselines entry '${String(rawId)}' not in host_releases`,
        });
      }
    }
    if (verifiedList.length !== rawVerified.length) {
      // Already recorded as BLOCK_UNKNOWN_VERIFIED_BASELINE above.
    }
  }
  return blockers;
}

/**
 * Mirror crates/plugins/src/market_index/v2.rs::HostCompatibilityPolicy::apply_to_contracts:
 * - Precedence: manifest > exact `<id>@<version>` > wildcard `<id>@*`.
 * - Fail closed on manifest vs exact override `service_contracts` conflict.
 * - Wildcards may never declare `verified_baselines` or `expected_sha256`.
 * - `verified_baselines` requires a valid 64-hex `expected_sha256`.
 */
export function resolvePolicyPackageOverrides({
  pluginId,
  version,
  policy = null,
  baseServiceContracts = {},
  baseCapabilities = [],
  knownBaselineIds = null,
} = {}) {
  const manifestContracts = normalizeContractMap(baseServiceContracts);
  const serviceContracts = { ...manifestContracts };
  const capSet = new Set(Array.isArray(baseCapabilities) ? baseCapabilities : []);
  const verifiedBaselines = new Set();
  let minHostVersion = null;
  let minClientVersion = null;
  let expectedSha256 = null;
  const overrides = isPlainObject(policy?.package_overrides) ? policy.package_overrides : {};

  const wildcardKey = `${pluginId}@*`;
  const exactKey = version ? `${pluginId}@${version}` : null;
  const wildcardOv = isPlainObject(overrides[wildcardKey]) ? overrides[wildcardKey] : null;
  const exactOv = exactKey && isPlainObject(overrides[exactKey]) ? overrides[exactKey] : null;

  // Reject wildcard receipts or digest pins fail-closed.
  if (wildcardOv) {
    if (Array.isArray(wildcardOv.verified_baselines) && wildcardOv.verified_baselines.some((b) => typeof b === 'string' && b.trim())) {
      return {
        error: {
          code: 'BLOCK_WILDCARD_VERIFIED_BASELINES',
          message: `Wildcard policy override '${wildcardKey}' must not declare verified_baselines (receipts must bind an exact version and expected_sha256)`,
        },
      };
    }
    if (typeof wildcardOv.expected_sha256 === 'string' && wildcardOv.expected_sha256.trim()) {
      return {
        error: {
          code: 'BLOCK_WILDCARD_EXPECTED_SHA256',
          message: `Wildcard policy override '${wildcardKey}' must not declare expected_sha256`,
        },
      };
    }
  }

  // Exact <id>@<version> service_contracts: fail-closed on conflict with manifest; otherwise override wildcard.
  if (exactOv) {
    if (typeof exactOv.expected_sha256 === 'string' && exactOv.expected_sha256.trim()) {
      const sha = exactOv.expected_sha256.trim();
      if (!SHA256_HEX_RE.test(sha)) {
        return {
          error: {
            code: 'BLOCK_INVALID_EXPECTED_SHA256',
            message: `Policy override '${exactKey}' has invalid expected_sha256 '${sha}' (expected 64 hex chars)`,
          },
        };
      }
      expectedSha256 = sha.toLowerCase();
    }
    for (const [svc, range] of Object.entries(exactOv.service_contracts ?? {})) {
      if (typeof range !== 'string' || !range.trim()) continue;
      const cleanRange = range.trim();
      try {
        validateSemverRange(cleanRange);
      } catch (err) {
        return {
          error: {
            code: 'BLOCK_INVALID_SEMVER_RANGE',
            message: `Policy override '${exactKey}' declares invalid service_contracts.${svc} range '${range}': ${err instanceof Error ? err.message : String(err)}`,
          },
        };
      }
      if (Object.prototype.hasOwnProperty.call(manifestContracts, svc)) {
        if (manifestContracts[svc] !== cleanRange) {
          return {
            error: {
              code: 'BLOCK_CONTRACT_OVERRIDE_CONFLICT',
              message: `Compatibility policy override conflict for '${exactKey}' service_contracts.${svc}: manifest declares '${manifestContracts[svc]}', exact policy override declares '${cleanRange}'`,
            },
          };
        }
      } else {
        serviceContracts[svc] = cleanRange;
      }
    }
  }

  // Wildcard <id>@* service_contracts: apply ONLY when neither manifest nor exact <id>@<version> set it.
  if (wildcardOv) {
    for (const [svc, range] of Object.entries(wildcardOv.service_contracts ?? {})) {
      if (typeof range !== 'string' || !range.trim()) continue;
      const cleanRange = range.trim();
      try {
        validateSemverRange(cleanRange);
      } catch (err) {
        return {
          error: {
            code: 'BLOCK_INVALID_SEMVER_RANGE',
            message: `Policy override '${wildcardKey}' declares invalid service_contracts.${svc} range '${range}': ${err instanceof Error ? err.message : String(err)}`,
          },
        };
      }
      if (!Object.prototype.hasOwnProperty.call(serviceContracts, svc)) {
        serviceContracts[svc] = cleanRange;
      }
    }
  }

  // Additive capabilities and exact-over-wildcard min versions.
  for (const [key, ov] of [[wildcardKey, wildcardOv], [exactKey, exactOv]]) {
    if (!ov) continue;
    for (const cap of Array.isArray(ov.required_capabilities) ? ov.required_capabilities : []) {
      if (typeof cap === 'string' && cap.trim()) capSet.add(cap.trim());
    }
    if (typeof ov.min_host_version === 'string' && ov.min_host_version.trim()) {
      try {
        parseSemver(ov.min_host_version.trim());
      } catch (err) {
        return {
          error: {
            code: 'BLOCK_INVALID_SEMVER_RANGE',
            message: `Policy override '${key}' declares invalid min_host_version '${ov.min_host_version}': ${err instanceof Error ? err.message : String(err)}`,
          },
        };
      }
      minHostVersion = ov.min_host_version.trim();
    }
    if (typeof ov.min_client_version === 'string' && ov.min_client_version.trim()) {
      try {
        parseSemver(ov.min_client_version.trim());
      } catch (err) {
        return {
          error: {
            code: 'BLOCK_INVALID_SEMVER_RANGE',
            message: `Policy override '${key}' declares invalid min_client_version '${ov.min_client_version}': ${err instanceof Error ? err.message : String(err)}`,
          },
        };
      }
      minClientVersion = ov.min_client_version.trim();
    }
  }

  // Exact-only digest-pinned verified_baselines.
  if (exactOv) {
    const rawVerified = Array.isArray(exactOv.verified_baselines)
      ? exactOv.verified_baselines.filter((b) => typeof b === 'string' && b.trim())
      : [];
    if (rawVerified.length > 0 && !expectedSha256) {
      return {
        error: {
          code: 'BLOCK_UNPINNED_VERIFIED_BASELINES',
          message: `Policy override '${exactKey}' declares verified_baselines without pinning immutable expected_sha256`,
        },
      };
    }
    for (const rawId of rawVerified) {
      const baselineId = rawId.trim();
      if (knownBaselineIds && !knownBaselineIds.has(baselineId)) {
        return {
          error: {
            code: 'BLOCK_UNKNOWN_VERIFIED_BASELINE',
            message: `Policy override '${exactKey}' references unknown verified_baselines entry '${baselineId}' not in host_releases`,
          },
        };
      }
      verifiedBaselines.add(baselineId);
    }
  }

  return {
    error: null,
    serviceContracts,
    requiredCapabilities: [...capSet].sort(cmpCodepoint),
    minHostVersion,
    minClientVersion,
    expectedSha256,
    verifiedBaselines: [...verifiedBaselines].sort(cmpCodepoint),
  };
}

/**
 * Evaluate fail-closed contract continuity between a historical published baseline
 * and a candidate version's effective constraints (manifest + policy overrides +
 * derived host_releases minimum versions).
 */
export function evaluateContractContinuity({
  pluginId,
  candidateVersion,
  baselineVersion,
  summary,
  effectiveContracts,
  effectiveCapabilities,
  explicitMinHost,
  explicitMinClient,
  verifiedBaselines,
  prevContracts,
  prevHostApi,
  prevSchemaVersion,
  prevCapabilities,
  prevMinHostVersion,
  prevMinClientVersion,
  prevFingerprint,
  fingerprintChanged,
  knownBaselines,
  knownBaselineById,
  hasBaseline,
}) {
  const verifiedSet = new Set(verifiedBaselines);
  const channel = candidateVersion && isPrerelease(candidateVersion) ? 'beta' : 'stable';
  const candidateReq = {
    hostApi: summary.hostApi,
    schemaVersion: summary.schemaVersion,
    requiredCapabilities: effectiveCapabilities,
    serviceContracts: effectiveContracts,
    minHostVersion: explicitMinHost,
    minClientVersion: explicitMinClient,
  };
  const derivedMin = deriveMinVersionsForPolicy(
    { ...candidateReq, serviceNames: summary.serviceNames, verifiedBaselines: verifiedSet },
    knownBaselines,
    channel,
  );
  const effectiveMinHost = explicitMinHost ?? derivedMin.minHostVersion;
  const effectiveMinClient = explicitMinClient ?? derivedMin.minClientVersion;

  if (!hasBaseline) {
    return { error: null, effectiveMinHost, effectiveMinClient, channel };
  }

  const prevReq = {
    hostApi: prevHostApi,
    schemaVersion: prevSchemaVersion,
    requiredCapabilities: [...prevCapabilities],
    serviceContracts: prevContracts,
    minHostVersion: prevMinHostVersion,
    minClientVersion: prevMinClientVersion,
  };
  const label = `${pluginId}@${candidateVersion ?? 'unknown'}`;
  const baseLabel = baselineVersion ?? 'previous';

  // 1) Effective service_contracts continuity.
  for (const [svc, prevRange] of Object.entries(prevContracts)) {
    if (Object.prototype.hasOwnProperty.call(effectiveContracts, svc)) continue;
    if (summary.serviceNames.includes(svc)) {
      return {
        error: {
          code: 'BLOCK_DROPPED_SERVICE_CONTRACT',
          message: `${label} still binds host.service.${svc} but dropped inherited service_contracts.${svc} ('${prevRange}') from published baseline ${baseLabel}; declare [compatibility.service_contracts] in agistack-plugin.toml`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
    const unverifiedUnlock = knownBaselines.find((rel) => (
      !baselineSupportsRequirements(rel, prevReq)
      && baselineSupportsRequirements(rel, candidateReq)
      && !verifiedSet.has(rel.id)
    ));
    if (unverifiedUnlock) {
      return {
        error: {
          code: 'BLOCK_DROPPED_SERVICE_CONTRACT',
          message: `${label} dropped inherited service_contracts.${svc} ('${prevRange}') from published baseline ${baseLabel} and newly matches ${unverifiedUnlock.id} without verified_baselines evidence`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
  }

  // 2) Effective host_api continuity.
  if (prevHostApi && !summary.hostApi) {
    return {
      error: {
        code: 'BLOCK_DROPPED_HOST_API',
        message: `${label} dropped inherited compatibility.host_api ('${prevHostApi}') from published baseline ${baseLabel}`,
      },
      effectiveMinHost,
      effectiveMinClient,
      channel,
    };
  }

  // 3) Unverified compatibility relaxation across known baselines (both overall
  //    baseline eligibility and per-service contract downgrade with unchanged fingerprint).
  for (const rel of knownBaselines) {
    if (summary.serviceNames.length > 0 && prevFingerprint && !fingerprintChanged) {
      for (const [svc, prevRange] of Object.entries(prevContracts)) {
        const effRange = effectiveContracts[svc];
        if (!effRange || effRange === prevRange) continue;
        const hostVersions = Array.isArray(rel?.service_contracts?.[svc]) ? rel.service_contracts[svc] : [];
        const prevMatched = hostVersions.some((v) => typeof v === 'string' && trySatisfiesRange(v, prevRange).matched);
        const effMatched = hostVersions.some((v) => typeof v === 'string' && trySatisfiesRange(v, effRange).matched);
        if (!prevMatched && effMatched) {
          return {
            error: {
              code: 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION',
              message: `${label} downgraded service_contracts.${svc} ('${prevRange}' -> '${effRange}') to match ${rel.id} while keeping unchanged incompatible service fingerprint (${prevFingerprint.slice(0, 19)})`,
            },
            effectiveMinHost,
            effectiveMinClient,
            channel,
          };
        }
      }
    }
    if (baselineSupportsRequirements(rel, prevReq)) continue;
    if (!baselineSupportsRequirements(rel, candidateReq)) continue;
    if (summary.serviceNames.length > 0 && prevFingerprint && !fingerprintChanged) {
      return {
        error: {
          code: 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION',
          message: `${label} keeps unchanged incompatible service fingerprint (${prevFingerprint.slice(0, 19)}) from ${baseLabel} and cannot claim compatibility with ${rel.id}`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
    if (!verifiedSet.has(rel.id)) {
      return {
        error: {
          code: 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION',
          message: `${label} relaxes compatibility from published baseline ${baseLabel} to match ${rel.id} without trusted verified_baselines evidence`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
  }

  // 4) Effective min_host_version & min_client_version continuity.
  const hasVerifiedLowerBaseline = (field, targetVer, prevVer) => {
    if (summary.serviceNames.length > 0 && prevFingerprint && !fingerprintChanged) return false;
    return [...verifiedSet].some((baselineId) => {
      const rel = knownBaselineById.get(baselineId);
      if (!rel || typeof rel[field] !== 'string') return false;
      try {
        return compareSemver(rel[field], targetVer) <= 0 && compareSemver(rel[field], prevVer) < 0;
      } catch {
        return false;
      }
    });
  };

  for (const [labelField, relField, prevMin, effMin] of [
    ['min_host_version', 'host_version', prevMinHostVersion, effectiveMinHost],
    ['min_client_version', 'client_version', prevMinClientVersion, effectiveMinClient],
  ]) {
    if (!prevMin) continue;
    try {
      parseSemver(prevMin);
    } catch (err) {
      return {
        error: {
          code: 'BLOCK_INVALID_SEMVER_RANGE',
          message: `${label} baseline ${baseLabel} has invalid ${labelField} '${prevMin}': ${err instanceof Error ? err.message : String(err)}`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
    if (!effMin) {
      return {
        error: {
          code: 'BLOCK_DROPPED_MIN_VERSION',
          message: `${label} lost inherited ${labelField} '${prevMin}' from published baseline ${baseLabel} (neither set in policy package_overrides nor derivable from host_releases)`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
    if (compareSemver(effMin, prevMin) < 0 && !hasVerifiedLowerBaseline(relField, effMin, prevMin)) {
      return {
        error: {
          code: 'BLOCK_RELAXED_MIN_VERSION',
          message: `${label} lowered ${labelField} from '${prevMin}' to '${effMin}' without trusted verified_baselines compatibility evidence`,
        },
        effectiveMinHost,
        effectiveMinClient,
        channel,
      };
    }
  }

  return { error: null, effectiveMinHost, effectiveMinClient, channel };
}
