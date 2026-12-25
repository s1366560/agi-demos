// Trusted published release-state ledger initializer and consistency validator
// for Stage 4B plugin version governance.
// Imports strictly from node:* built-ins and sibling plugin-governance modules.
import { createHash, createPublicKey, verify as cryptoVerify } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { normalizeBaselineDocument } from './baseline.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { compareSemver, isPrerelease } from './semver.mjs';

const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const KEY_ID_RE = /^[a-f0-9]{32}$/;
const SHA256_RE = /^[a-f0-9]{64}$/;

export function computeKeyId(rawPubKey) {
  return createHash('sha256').update(rawPubKey).digest('hex').slice(0, 32);
}

export function loadTrustedKeyBuffers(keysPath) {
  const doc = JSON.parse(readFileSync(keysPath, 'utf8'));
  const trusted = new Map();
  if (Array.isArray(doc)) {
    for (const entry of doc) {
      if (typeof entry !== 'string' || !entry.trim()) continue;
      const raw = Buffer.from(entry.trim(), 'base64');
      if (raw.length === 32) trusted.set(computeKeyId(raw), raw);
    }
  } else if (doc && typeof doc === 'object') {
    for (const [keyId, val] of Object.entries(doc)) {
      const b64 = typeof val === 'string' ? val : val?.public_key_ed25519;
      if (typeof b64 !== 'string' || !b64.trim()) continue;
      const raw = Buffer.from(b64.trim(), 'base64');
      if (raw.length !== 32) throw new Error(`Invalid Ed25519 key length for ${keyId}`);
      const derived = computeKeyId(raw);
      if (derived !== keyId) throw new Error(`Trusted key ID mismatch: ${keyId} != ${derived}`);
      trusted.set(derived, raw);
    }
  }
  if (trusted.size === 0) throw new Error(`No trusted publisher keys found in ${keysPath}`);
  return trusted;
}

export function verifyDetachedEd25519Signature(payloadBytes, sigBytes, trustedKeys) {
  if (!Buffer.isBuffer(payloadBytes) || payloadBytes.length === 0) {
    throw new Error('Empty signed payload');
  }
  if (!Buffer.isBuffer(sigBytes) || sigBytes.length === 0 || sigBytes.length > 4096) {
    throw new Error('Missing or oversized detached signature');
  }
  const record = JSON.parse(sigBytes.toString('utf8'));
  if (!record || typeof record !== 'object' || Array.isArray(record)) {
    throw new Error('Malformed detached signature JSON');
  }
  const keys = Object.keys(record).sort();
  if (keys.join(',') !== 'created_at_utc,key_id,public_key_ed25519,signature') {
    throw new Error(`Unexpected signature envelope keys: ${keys.join(',')}`);
  }
  const { key_id: keyId, public_key_ed25519: pubB64, created_at_utc: createdAt, signature: sigB64 } = record;
  if (typeof keyId !== 'string' || typeof pubB64 !== 'string' || typeof createdAt !== 'string' || typeof sigB64 !== 'string') {
    throw new Error('Signature envelope missing required string fields');
  }
  if (!createdAt.endsWith('Z') || Number.isNaN(Date.parse(createdAt))) {
    throw new Error(`Invalid signature timestamp: ${createdAt}`);
  }
  const rawPub = Buffer.from(pubB64.trim(), 'base64');
  if (rawPub.length !== 32 || computeKeyId(rawPub) !== keyId) {
    throw new Error(`Signature key_id ${keyId} does not match embedded public key`);
  }
  const trustedRaw = trustedKeys.get(keyId);
  if (!trustedRaw || !trustedRaw.equals(rawPub)) {
    throw new Error(`Untrusted market index signer: ${keyId}`);
  }
  const pubKey = createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, rawPub]),
    format: 'der',
    type: 'spki',
  });
  const sig = Buffer.from(sigB64.trim(), 'base64');
  if (!cryptoVerify(null, payloadBytes, pubKey, sig)) {
    throw new Error(`Ed25519 signature verification failed for signer ${keyId}`);
  }
  return { keyId, createdAt };
}

export function loadReleaseState(filePath) {
  if (!existsSync(filePath)) {
    throw new Error(`Missing release state ledger: ${filePath}`);
  }
  const doc = JSON.parse(readFileSync(filePath, 'utf8'));
  if (!doc || typeof doc !== 'object' || Array.isArray(doc) || doc.schema_version !== 1) {
    throw new Error(`Invalid release state schema at ${filePath}: expected schema_version=1`);
  }
  if (!doc.packages || typeof doc.packages !== 'object' || Array.isArray(doc.packages)) {
    throw new Error(`Invalid release state at ${filePath}: packages must be an object`);
  }
  return doc;
}

export function buildReleaseStateFromLiveIndex({
  repoRoot,
  v2Bytes,
  v2SigBytes = null,
  v2Index = null,
  sourceSha = null,
  requireSignature = true,
  trustedKeysPath = null,
}) {
  const root = path.resolve(repoRoot);
  const keysFile = trustedKeysPath ?? path.join(root, 'market/trusted-publishers.json');
  const trustedKeyMap = loadTrustedKeyBuffers(keysFile);

  if (requireSignature) {
    if (!v2Bytes || !v2SigBytes) {
      throw new Error('Initializing release-state requires both v2/index.json bytes and v2/index.json.sig');
    }
    verifyDetachedEd25519Signature(v2Bytes, v2SigBytes, trustedKeyMap);
  }

  const parsedV2 = v2Index ?? JSON.parse(v2Bytes.toString('utf8'));
  if (!parsedV2 || parsedV2.version !== 2 || !Array.isArray(parsedV2.packages)) {
    throw new Error('Expected Contract-Aware v2 market index (version=2)');
  }

  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const liveBaseline = normalizeBaselineDocument(parsedV2, {
    trustedKeyIds: [...trustedKeyIds],
    sourceLabel: 'live-v2-index',
  });

  const packages = {};
  for (const plugin of [...inventory.allPlugins].sort((a, b) => a.id.localeCompare(b.id))) {
    const livePkg = liveBaseline.packages[plugin.id];
    if (!livePkg) {
      throw new Error(`Cannot initialize release-state: workspace plugin '${plugin.id}' is absent from live v2 index`);
    }
    if (livePkg.corrupted) {
      throw new Error(`Cannot initialize release-state: live v2 entry for '${plugin.id}' is corrupted`);
    }
    if (!livePkg.trusted || !livePkg.signer_key_id || !trustedKeyIds.has(livePkg.signer_key_id)) {
      throw new Error(
        `Cannot initialize release-state: live v2 signer '${String(livePkg.signer_key_id)}' for '${plugin.id}' is untrusted`,
      );
    }

    const expectedVersions = plugin.origin === 'curated' ? plugin.exportedVersions : [plugin.version];
    const publishedSet = new Set(livePkg.exported_versions ?? []);
    for (const ver of expectedVersions) {
      if (!publishedSet.has(ver)) {
        throw new Error(
          `Cannot initialize release-state: workspace ${plugin.origin} version ${plugin.id}@${ver} is not published in live v2 index`,
        );
      }
    }

    const node = graph.nodes.get(plugin.id);
    const activeVersion = plugin.origin === 'curated'
      ? (livePkg.latest_stable_version ?? livePkg.latest_prerelease_version ?? plugin.version)
      : plugin.version;
    const exportedSorted = [...new Set(expectedVersions)].sort((a, b) => compareSemver(b, a));
    const latestStable = plugin.origin === 'curated'
      ? (livePkg.latest_stable_version ?? null)
      : (isPrerelease(plugin.version) ? (livePkg.latest_stable_version ?? null) : plugin.version);
    const latestPre = plugin.origin === 'curated'
      ? (livePkg.latest_prerelease_version ?? null)
      : (isPrerelease(plugin.version) ? plugin.version : (livePkg.latest_prerelease_version ?? null));

    const entry = {
      kind: plugin.origin,
      latest_stable_version: latestStable,
      latest_prerelease_version: latestPre,
      exported_versions: exportedSorted,
      source_sha: sourceSha ?? null,
      schema_version: livePkg.schema_version ?? plugin.schemaVersion ?? null,
      input_digest: node.inputDigest,
      content_digest: node.contentDigest,
      checksums_sha256: livePkg.checksums_sha256 ?? null,
      archive_sha256: livePkg.archive_sha256 ?? null,
      signer_key_id: livePkg.signer_key_id,
      trusted: true,
      corrupted: false,
      release_tag: `${plugin.id}@${activeVersion}`,
    };

    if (livePkg.host_api ?? plugin.hostApiRange) entry.host_api = livePkg.host_api ?? plugin.hostApiRange;
    if (livePkg.service_contracts ?? (plugin.serviceContracts && Object.keys(plugin.serviceContracts).length > 0 ? plugin.serviceContracts : null)) {
      entry.service_contracts = livePkg.service_contracts ?? plugin.serviceContracts;
    }
    if (livePkg.service_fingerprints) entry.service_fingerprints = livePkg.service_fingerprints;
    if (livePkg.contract_fingerprint ?? plugin.contractFingerprint) {
      entry.contract_fingerprint = livePkg.contract_fingerprint ?? plugin.contractFingerprint;
    }
    if (livePkg.required_capabilities ?? (plugin.requiredCapabilities?.length ? plugin.requiredCapabilities : null)) {
      entry.required_capabilities = livePkg.required_capabilities ?? plugin.requiredCapabilities;
    }
    if (livePkg.min_host_version) entry.min_host_version = livePkg.min_host_version;
    if (livePkg.min_client_version) entry.min_client_version = livePkg.min_client_version;
    if (livePkg.verified_baselines) entry.verified_baselines = livePkg.verified_baselines;

    packages[plugin.id] = entry;
  }

  return {
    schema_version: 1,
    last_release_source_sha: sourceSha ?? null,
    generated_from_index_at: parsedV2.generated_at ?? null,
    trusted_publisher_key_id: inventory.trustedPublisherKeyIds[0] ?? null,
    packages,
  };
}

export function validateReleaseStateIntegrity({ releaseState, inventory }) {
  const issues = [];
  if (!releaseState || releaseState.schema_version !== 1 || !releaseState.packages || typeof releaseState.packages !== 'object') {
    return [{ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: '*', message: 'Malformed market/release-state.json' }];
  }
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  if (trustedKeyIds.size === 0) {
    issues.push({ code: 'BLOCK_SIGNER_MISMATCH', plugin_id: '*', message: 'Empty trusted publisher key allowlist' });
  }
  for (const [id, pkg] of Object.entries(releaseState.packages)) {
    if (!pkg || typeof pkg !== 'object') {
      issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: id, message: `Malformed release-state entry for ${id}` });
      continue;
    }
    if (pkg.corrupted === true) {
      issues.push({ code: 'BLOCK_CORRUPTED_BASELINE', plugin_id: id, message: `Release state marks ${id} as corrupted` });
    }
    if (!pkg.signer_key_id || !KEY_ID_RE.test(pkg.signer_key_id) || !trustedKeyIds.has(pkg.signer_key_id)) {
      issues.push({
        code: 'BLOCK_SIGNER_MISMATCH',
        plugin_id: id,
        message: `Release state signer '${String(pkg.signer_key_id ?? 'missing')}' for ${id} is untrusted`,
      });
    }
    if (pkg.archive_sha256 && !SHA256_RE.test(pkg.archive_sha256)) {
      issues.push({ code: 'BLOCK_CORRUPTED_BASELINE', plugin_id: id, message: `Malformed archive_sha256 for ${id}` });
    }
    if (pkg.checksums_sha256 && !SHA256_RE.test(pkg.checksums_sha256)) {
      issues.push({ code: 'BLOCK_CORRUPTED_BASELINE', plugin_id: id, message: `Malformed checksums_sha256 for ${id}` });
    }
    const activeVersion = pkg.latest_stable_version ?? pkg.latest_prerelease_version;
    if (!activeVersion) {
      issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: id, message: `Release state for ${id} has no active version` });
    }
  }
  return issues;
}

export function validateReleaseStateAgainstPlan({ releaseState, plan, inventory }) {
  const issues = validateReleaseStateIntegrity({ releaseState, inventory });
  if (!plan || !Array.isArray(plan.items)) {
    issues.push({ code: 'PLAN_TAMPERED', plugin_id: '*', message: 'Missing or invalid release plan' });
    return issues;
  }

  const stateSyncedToPlan = Boolean(releaseState.plan_id && releaseState.plan_id === plan.plan_id);
  if (stateSyncedToPlan && releaseState.plan_sha256 !== plan.plan_sha256) {
    issues.push({
      code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
      plugin_id: '*',
      message: `market/release-state.json plan_sha256 (${String(releaseState.plan_sha256)}) does not match market/release-plan.json (${plan.plan_sha256})`,
    });
  }

  for (const item of plan.items) {
    const pkg = releaseState.packages?.[item.plugin_id] ?? null;
    if (item.action === 'publish') {
      const expectedVer = stateSyncedToPlan ? item.to_version : item.from_version;
      if (expectedVer === null) {
        if (pkg && !stateSyncedToPlan) {
          issues.push({
            code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
            plugin_id: item.plugin_id,
            message: `Initial publish ${item.plugin_id}@${item.to_version} already exists in pre-sync release-state.json`,
          });
        }
        continue;
      }
      if (!pkg) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `Missing ${item.plugin_id} in market/release-state.json (expected ${expectedVer})`,
        });
        continue;
      }
      const stateVer = isPrerelease(expectedVer)
        ? (pkg.latest_prerelease_version ?? pkg.latest_stable_version)
        : (pkg.latest_stable_version ?? pkg.latest_prerelease_version);
      const curatedMatch = item.origin === 'curated'
        && Array.isArray(pkg.exported_versions)
        && pkg.exported_versions.includes(expectedVer);
      if (stateVer !== expectedVer && !curatedMatch) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `market/release-state.json version '${String(stateVer)}' for ${item.plugin_id} does not match expected '${expectedVer}'`,
        });
      }
      if (stateSyncedToPlan && pkg.content_digest && pkg.content_digest !== item.content_digest) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `Synced market/release-state.json content_digest for ${item.plugin_id} does not match release-plan.json`,
        });
      }
    } else if (item.action === 'reuse') {
      if (!pkg) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `Reused plugin ${item.plugin_id}@${item.to_version} missing from market/release-state.json`,
        });
        continue;
      }
      const stateVer = isPrerelease(item.to_version)
        ? (pkg.latest_prerelease_version ?? pkg.latest_stable_version)
        : (pkg.latest_stable_version ?? pkg.latest_prerelease_version);
      const curatedMatch = item.origin === 'curated'
        && Array.isArray(pkg.exported_versions)
        && pkg.exported_versions.includes(item.to_version);
      if (stateVer !== item.to_version && !curatedMatch) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `Reused plugin ${item.plugin_id} version mismatch: release-state=${String(stateVer)} vs plan=${item.to_version}`,
        });
      }
    } else if (item.action === 'deferred_waiting_for_client') {
      if (item.from_version === null && pkg) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: item.plugin_id,
          message: `Deferred unpublished initial plugin ${item.plugin_id} must not be recorded in market/release-state.json`,
        });
      } else if (item.from_version !== null && pkg) {
        const stateVer = isPrerelease(item.from_version)
          ? (pkg.latest_prerelease_version ?? pkg.latest_stable_version)
          : (pkg.latest_stable_version ?? pkg.latest_prerelease_version);
        if (stateVer !== item.from_version) {
          issues.push({
            code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
            plugin_id: item.plugin_id,
            message: `Deferred plugin ${item.plugin_id} must preserve previously published version ${item.from_version} in market/release-state.json (got ${String(stateVer)})`,
          });
        }
      }
    }
  }
  return issues;
}
