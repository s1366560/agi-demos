// Read-only baseline loader supporting both market/release-state.json and
// DSH v1 static market index.json outputs from `agistack-host plugin index-gen`.
import { readFileSync } from 'node:fs';
import { isPrerelease, maxSemver } from './semver.mjs';

const SHA256_RE = /^[a-f0-9]{64}$/;
const KEY_ID_RE = /^[a-f0-9]{32}$/;

function normalizeDshV1Index(doc, trustedKeyIds) {
  const trustedSet = new Set(trustedKeyIds ?? []);
  const packages = {};

  for (const pkg of doc.packages) {
    if (!pkg || typeof pkg.id !== 'string') continue;
    const versions = Array.isArray(pkg.versions) ? pkg.versions : [];
    const stableVers = [];
    const preVers = [];
    let latestEntry = null;
    let latestVer = null;

    for (const v of versions) {
      if (!v || typeof v.version !== 'string') continue;
      const pre = v.prerelease === true || isPrerelease(v.version);
      if (pre) preVers.push(v.version);
      else stableVers.push(v.version);
      if (latestVer === null || maxSemver([latestVer, v.version]) === v.version) {
        latestVer = v.version;
        latestEntry = v;
      }
    }

    const latestStable = maxSemver(stableVers);
    const latestPre = maxSemver(preVers);
    const activeEntry = versions.find((v) => v.version === (latestStable ?? latestPre)) ?? latestEntry;

    let anyCorrupted = !activeEntry;
    let anyUntrusted = !activeEntry;
    let firstUntrustedSigner = null;
    for (const v of versions) {
      if (!v || typeof v.version !== 'string') continue;
      const vSha = v.sha256 ?? null;
      if (vSha !== null && !SHA256_RE.test(vSha)) anyCorrupted = true;
      const vSigner = v.signer_key_id ?? null;
      const vTrusted = typeof vSigner === 'string'
        && KEY_ID_RE.test(vSigner)
        && trustedSet.size > 0
        && trustedSet.has(vSigner);
      if (!vTrusted) {
        anyUntrusted = true;
        if (firstUntrustedSigner === null) firstUntrustedSigner = vSigner;
      }
    }

    const signer = anyUntrusted ? firstUntrustedSigner : (activeEntry?.signer_key_id ?? null);
    const sha = activeEntry?.sha256 ?? null;
    const corrupted = anyCorrupted;
    const trusted = !anyUntrusted;
    const entryContracts = activeEntry?.contracts && typeof activeEntry.contracts === 'object'
      ? activeEntry.contracts
      : null;
    const entryCompat = activeEntry?.compatibility && typeof activeEntry.compatibility === 'object'
      ? activeEntry.compatibility
      : null;
    const hostApi = [
      entryContracts?.host_api,
      entryCompat?.host_api,
      activeEntry?.host_api,
      pkg.engine_range,
    ].find((v) => typeof v === 'string' && v.trim().length > 0) ?? null;
    const schemaVersion = [
      entryContracts?.schema_version,
      activeEntry?.schema_version,
    ].find((v) => typeof v === 'string' && v.trim().length > 0) ?? null;
    const serviceContracts = [
      entryContracts?.service_contracts,
      entryCompat?.service_contracts,
      activeEntry?.service_contracts,
    ].find((v) => v && typeof v === 'object' && !Array.isArray(v) && Object.keys(v).length > 0) ?? null;
    const requiredCapabilities = [
      entryContracts?.required_capabilities,
      entryCompat?.required_capabilities,
      activeEntry?.required_capabilities,
    ].find((v) => Array.isArray(v) && v.length > 0) ?? null;
    const serviceFingerprints = entryContracts?.service_fingerprints && typeof entryContracts.service_fingerprints === 'object'
      ? entryContracts.service_fingerprints
      : null;
    const contractFingerprint = typeof activeEntry?.contract_fingerprint === 'string'
      ? activeEntry.contract_fingerprint
      : (serviceFingerprints
        ? Object.values(serviceFingerprints).find((v) => typeof v === 'string' && v.startsWith('sha256:')) ?? null
        : null);
    const minHostVersion = [
      entryContracts?.min_host_version,
      activeEntry?.compatibility_hints?.min_host_version,
    ].find((v) => typeof v === 'string' && v.trim().length > 0) ?? null;
    const minClientVersion = [
      entryContracts?.min_client_version,
      activeEntry?.compatibility_hints?.min_client_version,
    ].find((v) => typeof v === 'string' && v.trim().length > 0) ?? null;
    const verifiedBaselines = Array.isArray(entryContracts?.verified_baselines) && entryContracts.verified_baselines.length > 0
      ? entryContracts.verified_baselines.filter((b) => typeof b === 'string' && b.trim().length > 0)
      : null;

    packages[pkg.id] = {
      kind: pkg.id.startsWith('agistack.') ? 'official' : 'curated',
      validated_version: activeEntry?.version ?? null,
      latest_stable_version: latestStable,
      latest_prerelease_version: latestPre,
      exported_versions: versions.map((v) => v.version).filter(Boolean),
      input_digest: null,
      content_digest: null,
      checksums_sha256: null,
      archive_sha256: sha,
      signer_key_id: signer,
      trusted,
      corrupted,
      ...(schemaVersion ? { schema_version: schemaVersion } : {}),
      ...(contractFingerprint ? { contract_fingerprint: contractFingerprint } : {}),
      ...(serviceFingerprints ? { service_fingerprints: serviceFingerprints } : {}),
      ...(serviceContracts ? { service_contracts: serviceContracts } : {}),
      ...(hostApi ? { host_api: hostApi } : {}),
      ...(requiredCapabilities ? { required_capabilities: requiredCapabilities } : {}),
      ...(minHostVersion ? { min_host_version: minHostVersion } : {}),
      ...(minClientVersion ? { min_client_version: minClientVersion } : {}),
      ...(verifiedBaselines ? { verified_baselines: verifiedBaselines } : {}),
    };
  }

  return {
    schema_version: 1,
    source_format: doc.version === 2 ? 'dsh_v2_index' : 'dsh_v1_index',
    trusted_publisher_key_id: trustedKeyIds?.[0] ?? null,
    packages,
  };
}

export function normalizeBaselineDocument(doc, { trustedKeyIds = [], sourceLabel = 'baseline' } = {}) {
  if (!doc || typeof doc !== 'object' || Array.isArray(doc)) {
    throw new Error(`Invalid baseline JSON at ${sourceLabel}`);
  }
  if ((doc.version === 1 || doc.version === 2) && Array.isArray(doc.packages)) {
    return normalizeDshV1Index(doc, trustedKeyIds);
  }
  if (doc.schema_version === 1 && doc.packages && typeof doc.packages === 'object' && !Array.isArray(doc.packages)) {
    return {
      source_format: 'release_state',
      ...doc,
    };
  }
  throw new Error(`Unsupported baseline format at ${sourceLabel} (expected release-state schema_version=1 or DSH v1/v2 index.json)`);
}

export function loadBaseline(filePath, { trustedKeyIds = [] } = {}) {
  const doc = JSON.parse(readFileSync(filePath, 'utf8'));
  return normalizeBaselineDocument(doc, { trustedKeyIds, sourceLabel: filePath });
}

function resolveVersionFloors(versions) {
  const stable = [];
  const pre = [];
  for (const ver of versions) {
    if (typeof ver !== 'string' || !ver) continue;
    if (isPrerelease(ver)) pre.push(ver);
    else stable.push(ver);
  }
  return {
    latestStable: maxSemver(stable),
    latestPre: maxSemver(pre),
  };
}

export function buildDigestlessBaseline(inventory, baseVersions = null) {
  const packages = {};
  const signer = inventory.trustedPublisherKeyIds[0] ?? null;
  for (const plugin of inventory.allPlugins) {
    let exported = plugin.origin === 'curated' ? plugin.exportedVersions : [plugin.version];
    if (baseVersions && plugin.origin === 'official') {
      if (typeof baseVersions[plugin.id] !== 'string') continue;
      exported = [baseVersions[plugin.id]];
    }
    const { latestStable, latestPre } = resolveVersionFloors(exported);
    packages[plugin.id] = {
      kind: plugin.origin,
      latest_stable_version: latestStable,
      latest_prerelease_version: latestPre,
      exported_versions: exported,
      schema_version: plugin.schemaVersion,
      input_digest: null,
      content_digest: null,
      checksums_sha256: null,
      signer_key_id: signer,
      trusted: signer !== null,
      corrupted: false,
    };
  }
  return {
    schema_version: 1,
    source_format: 'digestless_bootstrap',
    trusted_publisher_key_id: signer,
    packages,
  };
}

export function buildSnapshotBaseline(inventory, graph) {
  const packages = {};
  const signer = inventory.trustedPublisherKeyIds[0] ?? null;
  for (const plugin of inventory.allPlugins) {
    const node = graph.nodes.get(plugin.id);
    const exported = plugin.exportedVersions?.length ? plugin.exportedVersions : [plugin.version];
    const { latestStable, latestPre } = resolveVersionFloors(exported);
    packages[plugin.id] = {
      kind: plugin.origin,
      latest_stable_version: latestStable,
      latest_prerelease_version: latestPre,
      exported_versions: exported,
      schema_version: plugin.schemaVersion,
      input_digest: node.inputDigest,
      content_digest: node.contentDigest,
      checksums_sha256: null,
      signer_key_id: signer,
      trusted: signer !== null,
      corrupted: false,
      ...(plugin.contractFingerprint ? { contract_fingerprint: plugin.contractFingerprint } : {}),
      ...(plugin.serviceContracts && Object.keys(plugin.serviceContracts).length > 0
        ? { service_contracts: plugin.serviceContracts }
        : {}),
      ...(plugin.hostApiRange ? { host_api: plugin.hostApiRange } : {}),
      ...(Array.isArray(plugin.requiredCapabilities) && plugin.requiredCapabilities.length > 0
        ? { required_capabilities: [...plugin.requiredCapabilities] }
        : {}),
    };
  }
  return {
    schema_version: 1,
    trusted_publisher_key_id: signer,
    packages,
  };
}
