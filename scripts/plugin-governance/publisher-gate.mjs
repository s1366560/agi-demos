// Unified real publisher gate combining contract/runtime-feature auditing,
// Legacy v1 compatibility protection, Client-First 6-platform signed Desktop
// release verification, and baseline rollback-coverage auditing.
import { UNIFIED_MANIFEST_NAMES } from '../desktop-update-manifest.mjs';
import { findReadyClientRelease, parseDesktopReleaseTag } from './client-readiness.mjs';
import { auditPluginContractChange, baselineSupportsRequirements } from './contract-audit.mjs';
import { validatePolicyPackageOverrides } from './contract-continuity.mjs';
import { compareSemver, isPrerelease, trySatisfiesRange } from './semver.mjs';

export const DEFAULT_DESKTOP_RELEASE_REPO = 's1366560/agi-stack-releases';
const GITHUB_REPO_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
const TRANSIENT_HTTP_STATUSES = new Set([408, 429, 500, 502, 503, 504]);
const DEFAULT_FETCH_MAX_ATTEMPTS = 3;
const MAX_FETCH_ATTEMPTS_BOUND = 5;
const DEFAULT_FETCH_BASE_DELAY_MS = 250;
const MAX_FETCH_BASE_DELAY_MS = 5000;

export { baselineSupportsRequirements, parseDesktopReleaseTag };

/**
 * Audit host-compatibility.json for:
 * 1) Never forging a prerelease/beta client as channel="stable" in host_releases.
 * 2) Flagging verified_baselines entries (e.g. Bot 0.3.6/0.3.7) that satisfy a newly
 *    registered stable baseline's service contracts yet omit that baseline ID, which
 *    would cause compat_resolver.rs to classify them UnsupportedOrUnknown and block
 *    legitimate rollback until verified with real evidence and registered.
 */
export function auditBaselineRollbackCoverage(policy) {
  const blockers = [];
  const unverifiedRollbackEntries = [];
  const hostReleases = Array.isArray(policy?.host_releases) ? policy.host_releases : [];

  for (const rel of hostReleases) {
    if (!rel || typeof rel !== 'object' || typeof rel.id !== 'string' || !rel.id) {
      blockers.push({
        code: 'BLOCK_FORGED_STABLE_BASELINE',
        plugin_id: '*',
        message: 'host_releases contains malformed entry without valid id',
      });
      continue;
    }
    const hostPre = typeof rel.host_version === 'string' && isPrerelease(rel.host_version);
    const clientPre = typeof rel.client_version === 'string' && isPrerelease(rel.client_version);
    if (rel.channel !== 'stable' || hostPre || clientPre) {
      blockers.push({
        code: 'BLOCK_FORGED_STABLE_BASELINE',
        plugin_id: '*',
        message: `host_releases entry '${rel.id}' (host=${String(rel.host_version)}, client=${String(rel.client_version)}, channel=${String(rel.channel)}) must be a real stable release, never a prerelease/beta`,
      });
    }
  }

  const overrides = policy?.package_overrides && typeof policy.package_overrides === 'object'
    ? policy.package_overrides
    : {};
  for (const [pkgKey, ov] of Object.entries(overrides)) {
    if (!ov || !Array.isArray(ov.verified_baselines) || ov.verified_baselines.length === 0) continue;
    const verifiedSet = new Set(ov.verified_baselines);
    for (const rel of hostReleases) {
      if (!rel?.id || verifiedSet.has(rel.id)) continue;
      if (baselineSupportsRequirements(rel, {
        requiredCapabilities: ov.required_capabilities ?? [],
        serviceContracts: ov.service_contracts ?? {},
      })) {
        unverifiedRollbackEntries.push({
          package: pkgKey,
          missing_baseline: rel.id,
          reason: `${pkgKey} satisfies ${rel.id} contracts but omits '${rel.id}' from verified_baselines; compat_resolver will block rollback on ${rel.id} until verified with real signed-package evidence and registered`,
        });
      }
    }
  }

  return {
    blockers,
    unverified_rollback_entries: unverifiedRollbackEntries,
  };
}

function buildBaselineFromV2Asset(asset) {
  if (!asset) return null;
  const contracts = asset?.contracts ?? {};
  const serviceFingerprints = contracts.service_fingerprints && typeof contracts.service_fingerprints === 'object'
    ? contracts.service_fingerprints
    : {};
  const fingerprints = Object.values(serviceFingerprints);
  const minHostVersion = contracts.min_host_version ?? asset?.compatibility_hints?.min_host_version ?? null;
  const minClientVersion = contracts.min_client_version ?? asset?.compatibility_hints?.min_client_version ?? null;
  return {
    version: asset.version,
    contract_fingerprint: fingerprints.length > 0 ? fingerprints[0] : null,
    service_fingerprints: serviceFingerprints,
    service_contracts: contracts.service_contracts ?? {},
    host_api: contracts.host_api ?? asset.engine_range ?? null,
    schema_version: contracts.schema_version ?? null,
    required_capabilities: contracts.required_capabilities ?? [],
    runtime_execution: contracts.runtime_execution ?? null,
    min_host_version: typeof minHostVersion === 'string' && minHostVersion.trim() ? minHostVersion.trim() : null,
    min_client_version: typeof minClientVersion === 'string' && minClientVersion.trim() ? minClientVersion.trim() : null,
    verified_baselines: Array.isArray(contracts.verified_baselines) ? contracts.verified_baselines : [],
  };
}

function buildBaselineFromV2Package(v2Pkg) {
  if (!v2Pkg || !Array.isArray(v2Pkg.versions) || v2Pkg.versions.length === 0) return null;
  const latest = v2Pkg.versions.find((v) => v.version === v2Pkg.version) ?? v2Pkg.versions[0];
  return buildBaselineFromV2Asset(latest);
}

function findPrecedingPublishedBaseline(v2Pkg, targetVersion) {
  if (!v2Pkg || !Array.isArray(v2Pkg.versions) || v2Pkg.versions.length === 0) return null;
  const older = v2Pkg.versions
    .filter((v) => {
      try {
        return compareSemver(v.version, targetVersion) < 0;
      } catch {
        return false;
      }
    })
    .sort((a, b) => compareSemver(b.version, a.version));
  return older.length > 0 ? buildBaselineFromV2Asset(older[0]) : null;
}

function checkPublishedSelfImmutability({ plugin, selfAsset, audit, policy }) {
  const selfBase = buildBaselineFromV2Asset(selfAsset);
  if (!selfBase) return null;
  const knownBaselines = Array.isArray(policy?.host_releases) ? policy.host_releases : [];
  const knownById = new Map(knownBaselines.filter((r) => r?.id).map((r) => [r.id, r]));

  for (const [svc, prevRange] of Object.entries(selfBase.service_contracts ?? {})) {
    const effRange = audit.requiredContracts?.[svc];
    if (!effRange) {
      return {
        code: 'BLOCK_DROPPED_SERVICE_CONTRACT',
        plugin_id: plugin.id,
        message: `Published ${plugin.id}@${plugin.version} cannot drop service_contracts.${svc} ('${prevRange}')`,
      };
    }
    if (effRange !== prevRange) {
      for (const rel of knownBaselines) {
        const hostVersions = Array.isArray(rel?.service_contracts?.[svc]) ? rel.service_contracts[svc] : [];
        const prevMatched = hostVersions.some((v) => typeof v === 'string' && trySatisfiesRange(v, prevRange).matched);
        const effMatched = hostVersions.some((v) => typeof v === 'string' && trySatisfiesRange(v, effRange).matched);
        if (!prevMatched && effMatched) {
          return {
            code: 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION',
            plugin_id: plugin.id,
            message: `Published ${plugin.id}@${plugin.version} cannot downgrade service_contracts.${svc} ('${prevRange}' -> '${effRange}') on the same immutable artifact`,
          };
        }
      }
    }
  }

  if (selfBase.host_api && !audit.hostApi) {
    return {
      code: 'BLOCK_DROPPED_HOST_API',
      plugin_id: plugin.id,
      message: `Published ${plugin.id}@${plugin.version} cannot drop compatibility.host_api ('${selfBase.host_api}')`,
    };
  }

  const effCapSet = new Set(audit.requiredCapabilities ?? []);
  for (const prevCap of selfBase.required_capabilities ?? []) {
    if (!effCapSet.has(prevCap)) {
      return {
        code: 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION',
        plugin_id: plugin.id,
        message: `Published ${plugin.id}@${plugin.version} cannot drop required_capabilities '${prevCap}' on the same immutable artifact`,
      };
    }
  }

  const verifiedList = Array.isArray(audit.verifiedBaselines) ? audit.verifiedBaselines : [];
  for (const [field, relField, prevMin, effMin] of [
    ['min_host_version', 'host_version', selfBase.min_host_version, audit.minHostVersion],
    ['min_client_version', 'client_version', selfBase.min_client_version, audit.minClientVersion],
  ]) {
    if (!prevMin) continue;
    if (!effMin) {
      return {
        code: 'BLOCK_DROPPED_MIN_VERSION',
        plugin_id: plugin.id,
        message: `Published ${plugin.id}@${plugin.version} lost ${field} '${prevMin}'`,
      };
    }
    if (compareSemver(effMin, prevMin) < 0) {
      const supportedByPinnedReceipt = verifiedList.some((bid) => {
        const rel = knownById.get(bid);
        if (!rel || typeof rel[relField] !== 'string') return false;
        try {
          return compareSemver(rel[relField], effMin) <= 0 && compareSemver(rel[relField], prevMin) < 0;
        } catch {
          return false;
        }
      });
      if (!supportedByPinnedReceipt) {
        return {
          code: 'BLOCK_RELAXED_MIN_VERSION',
          plugin_id: plugin.id,
          message: `Published ${plugin.id}@${plugin.version} lowered ${field} from '${prevMin}' to '${effMin}' without a digest-pinned verified_baselines receipt`,
        };
      }
    }
  }
  return null;
}

function validatePolicyReceiptsAgainstPublishedIndex(policy, v2ById) {
  const blockers = [];
  const overrides = policy?.package_overrides && typeof policy.package_overrides === 'object'
    ? policy.package_overrides
    : {};
  for (const [key, ov] of Object.entries(overrides)) {
    const at = key.indexOf('@');
    if (at <= 0 || !ov || typeof ov !== 'object') continue;
    const pluginId = key.slice(0, at).trim();
    const ver = key.slice(at + 1).trim();
    if (!pluginId || !ver || ver === '*') continue;
    const expectedSha = typeof ov.expected_sha256 === 'string' && ov.expected_sha256.trim()
      ? ov.expected_sha256.trim().toLowerCase()
      : null;
    const verifiedList = Array.isArray(ov.verified_baselines)
      ? ov.verified_baselines.filter((b) => typeof b === 'string' && b.trim())
      : [];
    if (!expectedSha && verifiedList.length === 0) continue;

    const v2Pkg = v2ById.get(pluginId);
    const v2Asset = Array.isArray(v2Pkg?.versions)
      ? v2Pkg.versions.find((v) => v.version === ver) ?? null
      : null;
    if (!v2Asset) {
      blockers.push({
        code: 'BLOCK_UNPUBLISHED_VERIFICATION_RECEIPT',
        plugin_id: pluginId,
        message: `Policy override '${key}' declares expected_sha256/verified_baselines for unpublished version '${ver}'; immutable verification receipts may only be registered after the artifact is published and empirically verified`,
      });
      continue;
    }
    if (expectedSha) {
      const actualSha = typeof v2Asset.sha256 === 'string' && v2Asset.sha256.trim()
        ? v2Asset.sha256.trim().toLowerCase()
        : null;
      if (!actualSha || actualSha !== expectedSha) {
        blockers.push({
          code: 'BLOCK_EXPECTED_SHA256_MISMATCH',
          plugin_id: pluginId,
          message: `Policy override '${key}' expected_sha256 '${expectedSha}' mismatches published v2 index digest '${String(actualSha ?? 'missing')}'`,
        });
      }
    }
  }
  return blockers;
}

/**
 * Evaluate all official workspace plugins against live verified v2 index,
 * market/host-compatibility.json, and real signed 6-platform Desktop Releases.
 */
export function evaluatePublisherGate({
  inventory,
  v2Index,
  policy,
  clientReleases = [],
  trustedClientKeys = {},
}) {
  const blockers = [];
  const checkedPlugins = [];
  const newReleases = [];

  const baselineAudit = auditBaselineRollbackCoverage(policy);
  blockers.push(...baselineAudit.blockers);
  blockers.push(...validatePolicyPackageOverrides(policy));

  const v2ById = new Map(
    (Array.isArray(v2Index?.packages) ? v2Index.packages : []).map((pkg) => [pkg.id, pkg]),
  );
  blockers.push(...validatePolicyReceiptsAgainstPublishedIndex(policy, v2ById));
  const legacyBaseline = (policy?.host_releases ?? []).find((r) => r.id === 'desktop-0.2.0')
    ?? (policy?.host_releases ?? [])[0]
    ?? null;
  const legacyCaps = policy?.legacy_v1_caps ?? {};

  for (const plugin of inventory.officialPlugins) {
    const v2Pkg = v2ById.get(plugin.id) ?? null;
    const selfAsset = Array.isArray(v2Pkg?.versions)
      ? v2Pkg.versions.find((v) => v.version === plugin.version) ?? null
      : null;
    const alreadyPublished = selfAsset !== null;
    const baselinePackage = alreadyPublished
      ? findPrecedingPublishedBaseline(v2Pkg, plugin.version)
      : buildBaselineFromV2Package(v2Pkg);

    const audit = auditPluginContractChange({
      manifest: plugin.manifest,
      baselinePackage,
      hostCompatibilityPolicy: policy,
      targetVersion: plugin.version,
    });

    checkedPlugins.push({
      plugin_id: plugin.id,
      version: plugin.version,
      already_published: alreadyPublished,
      requires_client_first: audit.requiresClientFirst,
      blocked: audit.blocked,
    });

    // Always block invalid SemVer ranges, undeclared contract mutations, dropped/weakened
    // inherited constraints, or undeclared runtime features even before version bump.
    if (audit.blocked) {
      blockers.push({ code: audit.code, plugin_id: plugin.id, message: audit.message });
      continue;
    }

    if (alreadyPublished) {
      const selfErr = checkPublishedSelfImmutability({ plugin, selfAsset, audit, policy });
      if (selfErr) blockers.push(selfErr);
      continue;
    }
    newReleases.push(`${plugin.id}@${plugin.version}`);

    const legacySupported = legacyBaseline
      ? baselineSupportsRequirements(legacyBaseline, {
        hostApi: audit.hostApi,
        schemaVersion: audit.schemaVersion,
        requiredCapabilities: audit.requiredCapabilities,
        serviceContracts: audit.requiredContracts,
        minHostVersion: audit.minHostVersion,
        minClientVersion: audit.minClientVersion,
      })
      : true;

    if (!legacySupported && !Object.prototype.hasOwnProperty.call(legacyCaps, plugin.id)) {
      blockers.push({
        code: 'BLOCK_LEGACY_V1_UNPROTECTED',
        plugin_id: plugin.id,
        message: `${plugin.id}@${plugin.version} is incompatible with ${legacyBaseline.id} (schema=${audit.schemaVersion}, host_api=${String(audit.hostApi)}, capabilities=[${audit.requiredCapabilities.join(',')}], contracts=${JSON.stringify(audit.requiredContracts)}, min_client=${String(audit.minClientVersion)}) but has no legacy_v1_caps protection in market/host-compatibility.json`,
      });
    }

    if (audit.requiresClientFirst || !legacySupported) {
      const check = findReadyClientRelease({
        clientReleases,
        trustedKeys: trustedClientKeys,
        requiredChannel: isPrerelease(plugin.version) ? 'beta' : 'stable',
        requiredContracts: audit.requiredContracts,
        requiredServiceFingerprints: audit.serviceFingerprints ?? plugin.serviceFingerprints ?? {},
        requiredHostApi: audit.hostApi,
        requiredSchemaVersion: audit.schemaVersion,
        requiredCapabilities: audit.requiredCapabilities,
        minHostVersion: audit.minHostVersion,
        minClientVersion: audit.minClientVersion,
      });
      if (!check.ready) {
        blockers.push({
          code: check.failures[0].code,
          plugin_id: plugin.id,
          message: check.failures[0].message,
        });
      }
    }
  }

  return {
    status: blockers.length > 0 ? 'BLOCKED' : 'READY',
    checked_plugins: checkedPlugins,
    new_releases: newReleases,
    blockers,
    unverified_rollback_entries: baselineAudit.unverified_rollback_entries,
  };
}

function parseNextLink(linkHeader) {
  if (typeof linkHeader !== 'string' || !linkHeader) return null;
  for (const part of linkHeader.split(',')) {
    const match = /<([^>]+)>;\s*rel="next"/i.exec(part.trim());
    if (match) return match[1];
  }
  return null;
}

/**
 * Fetch real Desktop GitHub Releases (`v<semver>`) from the dedicated Desktop
 * release repository (`vars.DESKTOP_RELEASE_REPO || 's1366560/agi-stack-releases'`)
 * across paginated release lists and download their small verification assets
 * (5 unified manifests + .sig, SHA256SUMS.txt, host-contracts.json + .sig) using
 * read-only public GitHub API access. Never treats drafts, unknown tags, or PR CI as releases.
 */
function defaultSleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function clampInt(value, fallback, min, max) {
  if (!Number.isFinite(value)) return fallback;
  return Math.max(min, Math.min(max, Math.trunc(value)));
}

/**
 * Bounded transient retry for read-only public GitHub API / release asset GETs.
 * Retries ONLY on network/transport errors or transient 408/429/5xx HTTP statuses;
 * never retries deterministic 4xx responses and never relaxes verification.
 */
async function fetchWithTransientRetry(fetchImpl, url, init, {
  maxAttempts = DEFAULT_FETCH_MAX_ATTEMPTS,
  baseDelayMs = DEFAULT_FETCH_BASE_DELAY_MS,
  sleepImpl = defaultSleep,
} = {}) {
  const attempts = clampInt(maxAttempts, DEFAULT_FETCH_MAX_ATTEMPTS, 1, MAX_FETCH_ATTEMPTS_BOUND);
  const delayBase = clampInt(baseDelayMs, DEFAULT_FETCH_BASE_DELAY_MS, 0, MAX_FETCH_BASE_DELAY_MS);
  let lastError = null;
  let lastResp = null;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      const resp = await fetchImpl(url, init);
      if (resp.ok || !TRANSIENT_HTTP_STATUSES.has(resp.status) || attempt === attempts) {
        return resp;
      }
      lastResp = resp;
    } catch (err) {
      lastError = err;
      if (attempt === attempts) throw err;
    }
    const delayMs = delayBase * (2 ** (attempt - 1));
    if (delayMs > 0) await sleepImpl(delayMs);
  }
  if (lastResp) return lastResp;
  throw lastError ?? new Error(`Transient fetch failed for ${url}`);
}

export async function fetchGithubDesktopReleases({
  repo = DEFAULT_DESKTOP_RELEASE_REPO,
  token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN || '',
  maxPages = 10,
  fetchImpl = globalThis.fetch,
  maxAttempts = DEFAULT_FETCH_MAX_ATTEMPTS,
  baseDelayMs = DEFAULT_FETCH_BASE_DELAY_MS,
  sleepImpl = defaultSleep,
} = {}) {
  const targetRepo = typeof repo === 'string' && repo.trim() ? repo.trim() : DEFAULT_DESKTOP_RELEASE_REPO;
  if (!GITHUB_REPO_RE.test(targetRepo)) {
    throw new Error(`Invalid Desktop release repository '${String(repo)}'`);
  }
  const retryOpts = { maxAttempts, baseDelayMs, sleepImpl };
  const headers = {
    Accept: 'application/vnd.github+json',
    'User-Agent': 'agistack-plugin-governance',
  };
  if (token) headers.Authorization = `Bearer ${token}`;

  const wantedAssetNames = new Set([
    ...UNIFIED_MANIFEST_NAMES,
    ...UNIFIED_MANIFEST_NAMES.map((n) => `${n}.sig`),
    'SHA256SUMS.txt',
    'host-contracts.json',
    'host-contracts.json.sig',
  ]);

  const releases = [];
  let nextUrl = `https://api.github.com/repos/${targetRepo}/releases?per_page=100`;
  for (let page = 0; page < maxPages && nextUrl; page += 1) {
    const resp = await fetchWithTransientRetry(fetchImpl, nextUrl, { headers }, retryOpts);
    if (!resp.ok) {
      throw new Error(`Failed to fetch GitHub releases for ${targetRepo}: HTTP ${resp.status}`);
    }
    const rawReleases = await resp.json();
    for (const rel of Array.isArray(rawReleases) ? rawReleases : []) {
      const parsedTag = parseDesktopReleaseTag(rel?.tag_name);
      if (!parsedTag) continue;
      const isDraft = rel.draft === true;
      const isPre = rel.prerelease === true || parsedTag.prerelease;
      const assetList = Array.isArray(rel.assets) ? rel.assets : [];
      const assetNames = assetList.map((a) => String(a?.name ?? '')).filter(Boolean);
      const assets = {};
      if (!isDraft) {
        for (const asset of assetList) {
          if (!wantedAssetNames.has(asset.name) || !asset.browser_download_url) continue;
          const assetResp = await fetchWithTransientRetry(
            fetchImpl,
            asset.browser_download_url,
            { headers: { 'User-Agent': 'agistack-plugin-governance' } },
            retryOpts,
          );
          if (!assetResp.ok) {
            if (TRANSIENT_HTTP_STATUSES.has(assetResp.status)) {
              throw new Error(`Transient HTTP ${assetResp.status} downloading release asset '${asset.name}' for ${parsedTag.tag}`);
            }
            continue;
          }
          assets[asset.name] = await assetResp.text();
        }
      }
      releases.push({
        source: 'github_release',
        repo: targetRepo,
        tag: parsedTag.tag,
        version: parsedTag.version,
        channel: isPre ? 'beta' : 'stable',
        prerelease: isPre,
        draft: isDraft,
        asset_names: assetNames,
        assets,
      });
    }
    nextUrl = parseNextLink(resp.headers?.get?.('link') ?? null);
  }
  return releases;
}
