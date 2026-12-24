// Unified real publisher gate combining contract/runtime-feature auditing,
// Legacy v1 compatibility protection, Client-First 6-platform signed Desktop
// release verification, and baseline rollback-coverage auditing.
import { UNIFIED_MANIFEST_NAMES } from '../desktop-update-manifest.mjs';
import { findReadyClientRelease, parseDesktopReleaseTag } from './client-readiness.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import {
  compareSemver,
  isPrerelease,
  parseSemver,
  trySatisfiesRange,
  validateSemverRange,
} from './semver.mjs';

export const DEFAULT_DESKTOP_RELEASE_REPO = 's1366560/agi-stack-releases';
const GITHUB_REPO_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
export { parseDesktopReleaseTag };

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

export function baselineSupportsRequirements(baseline, {
  hostApi = null,
  schemaVersion = null,
  requiredCapabilities = [],
  serviceContracts = {},
  minHostVersion = null,
  minClientVersion = null,
}) {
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
  const hostServices = baseline.service_contracts && typeof baseline.service_contracts === 'object'
    ? baseline.service_contracts
    : {};
  for (const [svc, range] of Object.entries(serviceContracts ?? {})) {
    const versions = Array.isArray(hostServices[svc]) ? hostServices[svc] : [];
    const ok = versions.some((v) => typeof v === 'string' && trySatisfiesRange(v, range).matched);
    if (!ok) return false;
  }
  return true;
}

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
  const fingerprints = Object.values(contracts.service_fingerprints ?? {});
  return {
    version: latest.version,
    contract_fingerprint: fingerprints.length > 0 ? fingerprints[0] : null,
    service_contracts: contracts.service_contracts ?? {},
    host_api: contracts.host_api ?? latest.engine_range ?? null,
    schema_version: contracts.schema_version ?? null,
    required_capabilities: contracts.required_capabilities ?? [],
    runtime_execution: contracts.runtime_execution ?? null,
  };
}

function mergePolicyPackageOverrides({ pluginId, version, policy, audit, baselinePackage }) {
  const serviceContracts = { ...(audit.requiredContracts ?? {}) };
  const requiredCapSet = new Set(audit.requiredCapabilities ?? []);
  let minHostVersion = null;
  let minClientVersion = null;
  const overrides = policy?.package_overrides && typeof policy.package_overrides === 'object'
    ? policy.package_overrides
    : {};

  // Mirror crates/plugins/src/market_index/v2.rs::HostCompatibilityPolicy::apply_to_contracts:
  // apply wildcard `<id>@*` first, then exact `<id>@<version>`.
  for (const key of [`${pluginId}@*`, `${pluginId}@${version}`]) {
    const ov = overrides[key];
    if (!ov || typeof ov !== 'object') continue;
    for (const [svc, range] of Object.entries(ov.service_contracts ?? {})) {
      if (typeof range !== 'string' || !range.trim()) continue;
      try {
        validateSemverRange(range);
      } catch (err) {
        return {
          error: {
            code: 'BLOCK_INVALID_SEMVER_RANGE',
            message: `Policy override '${key}' declares invalid service_contracts.${svc} range '${range}': ${err instanceof Error ? err.message : String(err)}`,
          },
        };
      }
      if (!Object.prototype.hasOwnProperty.call(serviceContracts, svc)) {
        serviceContracts[svc] = range.trim();
      }
    }
    for (const cap of Array.isArray(ov.required_capabilities) ? ov.required_capabilities : []) {
      if (typeof cap === 'string' && cap.trim()) requiredCapSet.add(cap.trim());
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

  const requiredCapabilities = [...requiredCapSet].sort();
  const prevContracts = baselinePackage?.service_contracts ?? {};
  const prevCaps = new Set(baselinePackage?.required_capabilities ?? []);
  const overrideBumpedService = Object.entries(serviceContracts).some(([svc, range]) => prevContracts[svc] !== range);
  const overrideAddedCap = requiredCapabilities.some((cap) => !prevCaps.has(cap));
  const requiresClientFirst = audit.requiresClientFirst
    || overrideBumpedService
    || overrideAddedCap
    || Boolean(minHostVersion)
    || Boolean(minClientVersion);

  return {
    error: null,
    serviceContracts,
    requiredCapabilities,
    minHostVersion,
    minClientVersion,
    requiresClientFirst,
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
    });
    const effective = mergePolicyPackageOverrides({
      pluginId: plugin.id,
      version: plugin.version,
      policy,
      audit,
      baselinePackage,
    });

    checkedPlugins.push({
      plugin_id: plugin.id,
      version: plugin.version,
      already_published: alreadyPublished,
      requires_client_first: effective.error ? true : effective.requiresClientFirst,
      blocked: audit.blocked || Boolean(effective.error),
    });

    // Always block invalid SemVer ranges, undeclared contract mutations, or undeclared
    // runtime features (e.g. activation=on_tool under ^0.2.0) even before version bump.
    if (audit.blocked) {
      blockers.push({ code: audit.code, plugin_id: plugin.id, message: audit.message });
      continue;
    }
    if (effective.error) {
      blockers.push({ code: effective.error.code, plugin_id: plugin.id, message: effective.error.message });
      continue;
    }

    if (alreadyPublished) continue;
    newReleases.push(`${plugin.id}@${plugin.version}`);

    const legacySupported = legacyBaseline
      ? baselineSupportsRequirements(legacyBaseline, {
        hostApi: audit.hostApi,
        schemaVersion: audit.schemaVersion,
        requiredCapabilities: effective.requiredCapabilities,
        serviceContracts: effective.serviceContracts,
        minHostVersion: effective.minHostVersion,
        minClientVersion: effective.minClientVersion,
      })
      : true;

    if (!legacySupported && !Object.prototype.hasOwnProperty.call(legacyCaps, plugin.id)) {
      blockers.push({
        code: 'BLOCK_LEGACY_V1_UNPROTECTED',
        plugin_id: plugin.id,
        message: `${plugin.id}@${plugin.version} is incompatible with ${legacyBaseline.id} (schema=${audit.schemaVersion}, host_api=${String(audit.hostApi)}, capabilities=[${effective.requiredCapabilities.join(',')}], contracts=${JSON.stringify(effective.serviceContracts)}, min_client=${String(effective.minClientVersion)}) but has no legacy_v1_caps protection in market/host-compatibility.json`,
      });
    }

    if (effective.requiresClientFirst || !legacySupported) {
      const check = findReadyClientRelease({
        clientReleases,
        trustedKeys: trustedClientKeys,
        requiredChannel: isPrerelease(plugin.version) ? 'beta' : 'stable',
        requiredContracts: effective.serviceContracts,
        requiredServiceFingerprints: audit.serviceFingerprints ?? plugin.serviceFingerprints ?? {},
        requiredHostApi: audit.hostApi,
        requiredSchemaVersion: audit.schemaVersion,
        requiredCapabilities: effective.requiredCapabilities,
        minHostVersion: effective.minHostVersion,
        minClientVersion: effective.minClientVersion,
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
export async function fetchGithubDesktopReleases({
  repo = DEFAULT_DESKTOP_RELEASE_REPO,
  token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN || '',
  maxPages = 10,
  fetchImpl = globalThis.fetch,
} = {}) {
  const targetRepo = typeof repo === 'string' && repo.trim() ? repo.trim() : DEFAULT_DESKTOP_RELEASE_REPO;
  if (!GITHUB_REPO_RE.test(targetRepo)) {
    throw new Error(`Invalid Desktop release repository '${String(repo)}'`);
  }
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
    const resp = await fetchImpl(nextUrl, { headers });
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
          const assetResp = await fetchImpl(asset.browser_download_url, { headers: { 'User-Agent': 'agistack-plugin-governance' } });
          if (!assetResp.ok) continue;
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
