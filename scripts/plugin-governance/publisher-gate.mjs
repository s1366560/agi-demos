// Unified real publisher gate combining contract/runtime-feature auditing,
// Legacy v1 compatibility protection, Client-First 6-platform signed Desktop
// release verification, and baseline rollback-coverage auditing.
import { UNIFIED_MANIFEST_NAMES } from '../desktop-update-manifest.mjs';
import { findReadyClientRelease, parseDesktopReleaseTag } from './client-readiness.mjs';
import { auditPluginContractChange, baselineSupportsRequirements } from './contract-audit.mjs';
import { isPrerelease } from './semver.mjs';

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

function buildBaselineFromV2Package(v2Pkg) {
  if (!v2Pkg || !Array.isArray(v2Pkg.versions) || v2Pkg.versions.length === 0) return null;
  const latest = v2Pkg.versions.find((v) => v.version === v2Pkg.version) ?? v2Pkg.versions[0];
  const contracts = latest?.contracts ?? {};
  const serviceFingerprints = contracts.service_fingerprints && typeof contracts.service_fingerprints === 'object'
    ? contracts.service_fingerprints
    : {};
  const fingerprints = Object.values(serviceFingerprints);
  const minHostVersion = contracts.min_host_version ?? latest?.compatibility_hints?.min_host_version ?? null;
  const minClientVersion = contracts.min_client_version ?? latest?.compatibility_hints?.min_client_version ?? null;
  return {
    version: latest.version,
    contract_fingerprint: fingerprints.length > 0 ? fingerprints[0] : null,
    service_fingerprints: serviceFingerprints,
    service_contracts: contracts.service_contracts ?? {},
    host_api: contracts.host_api ?? latest.engine_range ?? null,
    schema_version: contracts.schema_version ?? null,
    required_capabilities: contracts.required_capabilities ?? [],
    runtime_execution: contracts.runtime_execution ?? null,
    min_host_version: typeof minHostVersion === 'string' && minHostVersion.trim() ? minHostVersion.trim() : null,
    min_client_version: typeof minClientVersion === 'string' && minClientVersion.trim() ? minClientVersion.trim() : null,
    verified_baselines: Array.isArray(contracts.verified_baselines) ? contracts.verified_baselines : [],
  };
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

  const v2ById = new Map(
    (Array.isArray(v2Index?.packages) ? v2Index.packages : []).map((pkg) => [pkg.id, pkg]),
  );
  const legacyBaseline = (policy?.host_releases ?? []).find((r) => r.id === 'desktop-0.2.0')
    ?? (policy?.host_releases ?? [])[0]
    ?? null;
  const legacyCaps = policy?.legacy_v1_caps ?? {};

  for (const plugin of inventory.officialPlugins) {
    const v2Pkg = v2ById.get(plugin.id) ?? null;
    const publishedVersions = new Set((v2Pkg?.versions ?? []).map((v) => v.version));
    const alreadyPublished = publishedVersions.has(plugin.version);
    const baselinePackage = buildBaselineFromV2Package(v2Pkg);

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

    if (alreadyPublished) continue;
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
