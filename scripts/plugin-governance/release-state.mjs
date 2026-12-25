// Trusted published release-state ledger initializer and consistency validator
// for Stage 4B plugin version governance.
// Imports strictly from node:* built-ins and sibling plugin-governance modules.
import { execFileSync } from 'node:child_process';
import { createHash, createPublicKey, verify as cryptoVerify } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { normalizeBaselineDocument } from './baseline.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { compareSemver, isPrerelease } from './semver.mjs';
import { computePlanSha256 } from './version-planner.mjs';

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

function assertCleanHeadMatchesSourceSha(root, sourceSha) {
  if (typeof sourceSha !== 'string' || !/^[a-f0-9]{7,40}$/i.test(sourceSha)) {
    throw new Error(
      'Recording workspace input digests requires an explicit git commit --source-sha matching a clean HEAD',
    );
  }
  if (!existsSync(path.join(root, '.git'))) return;
  const headSha = execFileSync('git', ['rev-parse', 'HEAD'], {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
  if (!headSha.startsWith(sourceSha) && headSha !== sourceSha) {
    throw new Error(
      `Refusing to stamp workspace digests under --source-sha ${sourceSha}: current HEAD is ${headSha}`,
    );
  }
  const dirty = execFileSync('git', ['status', '--porcelain'], {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
  if (dirty.length > 0) {
    throw new Error(
      'Refusing to stamp workspace digests from a dirty worktree; commit or use bootstrap mode (input_digest=null)',
    );
  }
}

export function buildReleaseStateFromLiveIndex({
  repoRoot,
  v2Bytes = null,
  v2SigBytes = null,
  v2Index = null,
  prevState = null,
  fulfilledPlan = null,
  sourceSha = null,
  includeWorkspaceDigests = false,
  verifySourceShaMatchesHead = true,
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

  if (fulfilledPlan) {
    if (
      fulfilledPlan.schema_version !== 1
      || !Array.isArray(fulfilledPlan.items)
      || computePlanSha256(fulfilledPlan) !== fulfilledPlan.plan_sha256
    ) {
      throw new Error('Cannot refresh release-state: fulfilledPlan failed schema or plan_sha256 verification');
    }
  }

  if (includeWorkspaceDigests && !prevState && !fulfilledPlan && verifySourceShaMatchesHead) {
    assertCleanHeadMatchesSourceSha(root, sourceSha);
  }

  const parsedV2 = v2Index ?? JSON.parse(v2Bytes.toString('utf8'));
  if (!parsedV2 || parsedV2.version !== 2 || !Array.isArray(parsedV2.packages)) {
    throw new Error('Expected Contract-Aware v2 market index (version=2)');
  }
  const liveIndexSha256 = createHash('sha256')
    .update(v2Bytes ?? Buffer.from(JSON.stringify(parsedV2)))
    .digest('hex');

  const inventory = loadWorkspaceInventory(root);
  const graph = includeWorkspaceDigests ? resolvePluginGraph(root, inventory) : null;
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const liveBaseline = normalizeBaselineDocument(parsedV2, {
    trustedKeyIds: [...trustedKeyIds],
    sourceLabel: 'live-v2-index',
  });
  const rawV2ById = new Map(parsedV2.packages.map((pkg) => [pkg.id, pkg]));
  const plannedPublishById = new Map(
    (fulfilledPlan?.items ?? [])
      .filter((item) => item.action === 'publish')
      .map((item) => [item.plugin_id, item]),
  );

  const packages = {};
  let withDigestCount = 0;
  for (const plugin of [...inventory.allPlugins].sort((a, b) => a.id.localeCompare(b.id))) {
    const livePkg = liveBaseline.packages[plugin.id];
    const rawPkg = rawV2ById.get(plugin.id);
    const prevPkg = prevState?.packages?.[plugin.id] ?? null;
    const planItem = plannedPublishById.get(plugin.id) ?? null;
    if (!livePkg || !rawPkg) {
      // During a post-publication refresh (prevState supplied), a brand-new unpublished plugin
      // with neither a prior published entry nor a fulfilled publish target stays excluded from
      // market/release-state.json rather than blocking refresh of existing releases.
      if (prevState && !prevPkg && !planItem) {
        continue;
      }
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

    const rawVersionsByVer = new Map((rawPkg.versions ?? []).map((v) => [v.version, v]));
    const latestStable = plugin.origin === 'curated'
      ? (livePkg.latest_stable_version ?? null)
      : (isPrerelease(plugin.version) ? (livePkg.latest_stable_version ?? null) : plugin.version);
    const latestPre = plugin.origin === 'curated'
      ? (livePkg.latest_prerelease_version ?? null)
      : (isPrerelease(plugin.version) ? plugin.version : (livePkg.latest_prerelease_version ?? null));
    const expectedVersions = plugin.origin === 'curated'
      ? plugin.exportedVersions
      : [...new Set([plugin.version, ...(latestStable ? [latestStable] : []), ...(latestPre ? [latestPre] : [])])];

    for (const ver of expectedVersions) {
      const rawVer = rawVersionsByVer.get(ver);
      if (!rawVer) {
        throw new Error(
          `Cannot initialize release-state: workspace ${plugin.origin} version ${plugin.id}@${ver} is not published in live v2 index`,
        );
      }
      if (!SHA256_RE.test(rawVer.sha256 ?? '') || !trustedKeyIds.has(rawVer.signer_key_id ?? '')) {
        throw new Error(
          `Cannot initialize release-state: live v2 asset ${plugin.id}@${ver} has invalid digest or untrusted signer`,
        );
      }
    }

    const node = graph?.nodes.get(plugin.id) ?? null;
    const activeVersion = plugin.origin === 'curated'
      ? (livePkg.latest_stable_version ?? livePkg.latest_prerelease_version ?? plugin.version)
      : plugin.version;
    const activeRaw = rawVersionsByVer.get(activeVersion);
    const exportedSorted = [...new Set(expectedVersions)].sort((a, b) => compareSemver(b, a));

    const versionDigests = {};
    for (const ver of exportedSorted) {
      const rv = rawVersionsByVer.get(ver);
      versionDigests[ver] = rv.sha256;
    }

    // Never stamp unverified current-checkout source digests onto unchanged or post-release modified
    // packages: newly published planned items inherit their exact verified planItem.content_digest,
    // unchanged packages preserve prior published provenance verbatim, and bootstrap stays null.
    let entrySourceSha = null;
    let entryInputDigest = null;
    let entryContentDigest = null;
    if (planItem) {
      entryContentDigest = typeof planItem.content_digest === 'string' ? planItem.content_digest : null;
      entrySourceSha = fulfilledPlan?.base_source_sha ?? null;
      if (includeWorkspaceDigests && node && entryContentDigest && node.contentDigest === entryContentDigest) {
        entryInputDigest = node.inputDigest;
        if (!entrySourceSha && sourceSha) entrySourceSha = sourceSha;
      }
    } else if (prevPkg) {
      entrySourceSha = prevPkg.source_sha ?? null;
      entryInputDigest = prevPkg.input_digest ?? null;
      entryContentDigest = prevPkg.content_digest ?? null;
    } else if (includeWorkspaceDigests) {
      entrySourceSha = sourceSha;
      entryInputDigest = node?.inputDigest ?? null;
      entryContentDigest = node?.contentDigest ?? null;
    }
    if (entryContentDigest !== null) withDigestCount += 1;

    const entry = {
      kind: plugin.origin,
      latest_stable_version: latestStable,
      latest_prerelease_version: latestPre,
      exported_versions: exportedSorted,
      source_sha: entrySourceSha,
      published_at: activeRaw?.published_at ?? null,
      schema_version: livePkg.schema_version ?? plugin.schemaVersion ?? null,
      input_digest: entryInputDigest,
      content_digest: entryContentDigest,
      checksums_sha256: livePkg.checksums_sha256 ?? null,
      archive_sha256: activeRaw?.sha256 ?? livePkg.archive_sha256 ?? null,
      ...((plugin.origin === 'curated' || exportedSorted.length > 1) ? { version_digests: versionDigests } : {}),
      signer_key_id: activeRaw?.signer_key_id ?? livePkg.signer_key_id,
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

  const totalCount = Object.keys(packages).length;
  const baselineMode = withDigestCount === 0
    ? 'stage4b_bootstrap'
    : (withDigestCount === totalCount
      ? (fulfilledPlan ? 'verified_plan_digests' : 'verified_source_snapshot')
      : 'stage4b_hybrid');
  const lastReleaseSourceSha = fulfilledPlan?.base_source_sha
    ?? prevState?.last_release_source_sha
    ?? (includeWorkspaceDigests && !prevState ? sourceSha : null);

  return {
    schema_version: 1,
    baseline_mode: baselineMode,
    last_release_source_sha: lastReleaseSourceSha,
    generated_from_index_at: parsedV2.generated_at ?? null,
    live_index_sha256: liveIndexSha256,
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
    if (pkg.version_digests !== undefined) {
      if (!pkg.version_digests || typeof pkg.version_digests !== 'object' || Array.isArray(pkg.version_digests)) {
        issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: id, message: `Malformed version_digests for ${id}` });
      } else {
        for (const [ver, sha] of Object.entries(pkg.version_digests)) {
          if (!SHA256_RE.test(String(sha ?? ''))) {
            issues.push({ code: 'BLOCK_CORRUPTED_BASELINE', plugin_id: id, message: `Malformed version_digests.${ver} for ${id}` });
          }
        }
      }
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

  // release-state.json is strictly the already-published ledger and must NOT pre-record
  // unpublished plan target versions without verified archive_sha256 receipts.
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
      if (stateSyncedToPlan) {
        if (!pkg || !SHA256_RE.test(String(pkg.archive_sha256 ?? ''))) {
          issues.push({
            code: 'BLOCK_PREMATURE_RELEASE_STATE_MUTATION',
            plugin_id: item.plugin_id,
            message: `market/release-state.json claims ${item.plugin_id}@${item.to_version} is synced to plan ${plan.plan_id} without a verified published archive_sha256`,
          });
          continue;
        }
      }
      const expectedVer = stateSyncedToPlan ? item.to_version : item.from_version;
      if (expectedVer === null) {
        if (pkg && !stateSyncedToPlan) {
          issues.push({
            code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
            plugin_id: item.plugin_id,
            message: `Initial publish ${item.plugin_id}@${item.to_version} already exists in published release-state.json`,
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
