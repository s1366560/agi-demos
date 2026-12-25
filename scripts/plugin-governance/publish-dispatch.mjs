// Stage 4B plan-driven publication dispatcher for Plugin Market Index and plugin-programs.
// Cryptographically verifies live signed v2/index.json (when signature provided/required)
// and determines whether main should execute an unfulfilled Unified Release PR plan
// (building/signing/publishing strictly unfulfilled action=publish targets) or reuse all
// verified published packages without re-packing unpublished dev-PR workspace changes.
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { normalizeBaselineDocument } from './baseline.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import {
  loadReleaseState,
  loadTrustedKeyBuffers,
  validateReleaseStateAgainstPlan,
  validateReleaseStateIntegrity,
  verifyDetachedEd25519Signature,
} from './release-state.mjs';
import { compareSemver } from './semver.mjs';
import { computePlanSha256 } from './version-planner.mjs';

export const DISPATCH_MODE = Object.freeze({
  EXECUTE_RELEASE_PLAN: 'EXECUTE_RELEASE_PLAN',
  INDEX_ONLY_REUSE_PUBLISHED: 'INDEX_ONLY_REUSE_PUBLISHED',
  PLAN_ALREADY_FULFILLED_INDEX_ONLY: 'PLAN_ALREADY_FULFILLED_INDEX_ONLY',
  BLOCKED: 'BLOCKED',
});

const MCP_PLUGIN_IDS = new Set(['agistack.browser', 'agistack.lsp']);

function buildPublishedAssetIndex(githubReleases) {
  if (!Array.isArray(githubReleases)) return null;
  const byTag = new Map();
  for (const rel of githubReleases) {
    if (!rel || rel.draft === true) continue;
    const tag = String(rel.tag_name ?? '');
    if (!tag) continue;
    if (!byTag.has(tag)) byTag.set(tag, new Set());
    for (const asset of rel.assets ?? []) {
      const name = String(asset?.name ?? '');
      if (name.endsWith('.agipkg')) byTag.get(tag).add(name);
    }
  }
  return byTag;
}

function isReleaseInGithubReleases(pluginId, version, publishedAssetsByTag) {
  if (!publishedAssetsByTag) return null;
  return Boolean(publishedAssetsByTag.get(`${pluginId}@${version}`)?.has(`${pluginId}-${version}.agipkg`));
}

function isReleasePublishedInLive(pluginId, version, liveBaseline, publishedAssetsByTag, trustedKeyIds) {
  const livePkg = liveBaseline?.packages?.[pluginId];
  if (!livePkg || livePkg.corrupted === true || livePkg.trusted === false) return false;
  if (!livePkg.signer_key_id || !trustedKeyIds.has(livePkg.signer_key_id)) return false;
  const versions = Array.isArray(livePkg.exported_versions) ? livePkg.exported_versions : [];
  if (!versions.includes(version)) return false;
  if (publishedAssetsByTag && !isReleaseInGithubReleases(pluginId, version, publishedAssetsByTag)) {
    return false;
  }
  return true;
}

function receiptVersionForStateEntry(pluginId, statePkg) {
  if (typeof statePkg?.release_tag === 'string' && statePkg.release_tag.startsWith(`${pluginId}@`)) {
    const fromTag = statePkg.release_tag.slice(pluginId.length + 1);
    if (fromTag) return fromTag;
  }
  return statePkg?.latest_stable_version ?? statePkg?.latest_prerelease_version ?? null;
}

function buildReuseTargetsFromState(releaseState, extraTargets = []) {
  const byTag = new Map();
  for (const id of Object.keys(releaseState.packages).sort()) {
    const pkg = releaseState.packages[id];
    const receiptVer = receiptVersionForStateEntry(id, pkg);
    const versions = pkg.kind === 'curated'
      ? [...new Set(pkg.exported_versions ?? [])].sort((a, b) => compareSemver(b, a))
      : [...new Set([pkg.latest_stable_version, pkg.latest_prerelease_version, receiptVer].filter(Boolean))]
        .sort((a, b) => compareSemver(b, a));
    for (const version of versions) {
      const tag = `${id}@${version}`;
      byTag.set(tag, {
        plugin_id: id,
        origin: pkg.kind,
        version,
        tag,
        pkg_file: `${id}-${version}.agipkg`,
      });
    }
  }
  for (const extra of extraTargets) {
    byTag.set(extra.tag, extra);
  }
  return [...byTag.values()].sort(
    (a, b) => a.plugin_id.localeCompare(b.plugin_id) || compareSemver(b.version, a.version),
  );
}

function buildLiveShaByTag(parsedV2) {
  const byTag = new Map();
  for (const pkg of parsedV2?.packages ?? []) {
    if (!pkg || typeof pkg.id !== 'string') continue;
    for (const v of pkg.versions ?? []) {
      if (typeof v?.version === 'string' && typeof v?.sha256 === 'string') {
        byTag.set(`${pkg.id}@${v.version}`, v.sha256.toLowerCase());
      }
    }
  }
  return byTag;
}

function expectedStateArchiveSha(releaseState, pluginId, version) {
  const statePkg = releaseState?.packages?.[pluginId];
  if (!statePkg || typeof statePkg !== 'object') return null;
  if (statePkg.version_digests && typeof statePkg.version_digests[version] === 'string') {
    return statePkg.version_digests[version].toLowerCase();
  }
  // Bind top-level archive_sha256 strictly to its recorded release_tag version (never
  // mis-attributing a prerelease receipt to latest_stable_version or vice versa).
  const receiptVer = receiptVersionForStateEntry(pluginId, statePkg);
  if (version === receiptVer && typeof statePkg.archive_sha256 === 'string') {
    return statePkg.archive_sha256.toLowerCase();
  }
  return null;
}

function verifyReuseTargetsLive(
  reuseTargets,
  liveBaseline,
  publishedAssetsByTag,
  trustedKeyIds,
  { liveShaByTag = null, releaseState = null } = {},
) {
  const blockers = [];
  const indexRepairTargets = [];
  for (const target of reuseTargets) {
    const livePkg = liveBaseline?.packages?.[target.plugin_id] ?? null;
    const inLiveVersions = Boolean(livePkg?.exported_versions?.includes(target.version));
    if (
      livePkg
      && (livePkg.corrupted === true
        || livePkg.trusted === false
        || !livePkg.signer_key_id
        || !trustedKeyIds.has(livePkg.signer_key_id))
    ) {
      blockers.push({
        code: 'BLOCK_MISSING_PUBLISHED_RELEASE',
        plugin_id: target.plugin_id,
        message: `Published release ${target.tag} (${target.pkg_file}) has untrusted or corrupted entry in live v2 index`,
      });
      continue;
    }
    if (publishedAssetsByTag) {
      if (!isReleaseInGithubReleases(target.plugin_id, target.version, publishedAssetsByTag)) {
        blockers.push({
          code: 'BLOCK_MISSING_PUBLISHED_RELEASE',
          plugin_id: target.plugin_id,
          message: `Published release ${target.tag} (${target.pkg_file}) is missing from GitHub Releases`,
        });
        continue;
      }
      if (!inLiveVersions) {
        // Immutable GitHub Release asset still exists; allow index-only regeneration where
        // `agistack-host plugin index-gen` independently verifies every .agipkg signature.
        indexRepairTargets.push(target.tag);
        continue;
      }
    } else if (!inLiveVersions) {
      blockers.push({
        code: 'BLOCK_MISSING_PUBLISHED_RELEASE',
        plugin_id: target.plugin_id,
        message: `Published release ${target.tag} (${target.pkg_file}) is missing, untrusted, or corrupted in live index/GitHub Releases`,
      });
      continue;
    }
    if (liveShaByTag && releaseState) {
      const liveSha = liveShaByTag.get(target.tag) ?? null;
      const stateSha = expectedStateArchiveSha(releaseState, target.plugin_id, target.version);
      if (liveSha && stateSha && liveSha !== stateSha) {
        blockers.push({
          code: 'BLOCK_RELEASE_STATE_LIVE_DIGEST_MISMATCH',
          plugin_id: target.plugin_id,
          message: `market/release-state.json digest (${stateSha}) for ${target.tag} does not match live signed v2/index.json (${liveSha})`,
        });
      }
    }
  }
  return { blockers, indexRepairTargets };
}

export function evaluatePublishDispatch({
  repoRoot,
  liveV2Index = null,
  v2Bytes = null,
  v2SigBytes = null,
  requireV2Signature = false,
  trustedKeysPath = null,
  releaseStatePath = 'market/release-state.json',
  planPath = 'market/release-plan.json',
  policyPath = 'market/host-compatibility.json',
  githubReleases = null,
}) {
  const root = path.resolve(repoRoot);
  const absStatePath = path.resolve(root, releaseStatePath);
  const absPlanPath = path.resolve(root, planPath);
  const absPolicyPath = path.resolve(root, policyPath);

  if (requireV2Signature || v2SigBytes !== null) {
    try {
      const keysFile = trustedKeysPath ?? path.join(root, 'market/trusted-publishers.json');
      const trustedKeyMap = loadTrustedKeyBuffers(keysFile);
      if (!v2Bytes || !v2SigBytes) {
        throw new Error('Live v2/index.json and detached v2/index.json.sig are required for signature verification');
      }
      verifyDetachedEd25519Signature(v2Bytes, v2SigBytes, trustedKeyMap);
    } catch (err) {
      return {
        status: 'BLOCKED',
        mode: DISPATCH_MODE.BLOCKED,
        plan_id: null,
        plan_sha256: null,
        needs_mcp_build: false,
        publish_targets: [],
        reuse_targets: [],
        blockers: [{ code: 'BLOCK_INVALID_INDEX_SIGNATURE', plugin_id: '*', message: err.message }],
      };
    }
  }

  let parsedV2;
  try {
    parsedV2 = liveV2Index ?? JSON.parse(v2Bytes.toString('utf8'));
  } catch (err) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: null,
      plan_sha256: null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers: [{ code: 'BLOCK_INVALID_LIVE_INDEX', plugin_id: '*', message: `Malformed live v2 index JSON: ${err.message}` }],
    };
  }

  const inventory = loadWorkspaceInventory(root);
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const liveBaseline = normalizeBaselineDocument(parsedV2, {
    trustedKeyIds: [...trustedKeyIds],
    sourceLabel: 'live-v2-index',
  });
  const liveShaByTag = buildLiveShaByTag(parsedV2);
  const publishedAssetsByTag = buildPublishedAssetIndex(githubReleases);
  const hostCompatibilityPolicy = existsSync(absPolicyPath)
    ? JSON.parse(readFileSync(absPolicyPath, 'utf8'))
    : null;

  let releaseState;
  try {
    releaseState = loadReleaseState(absStatePath);
  } catch (err) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: null,
      plan_sha256: null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers: [{ code: 'BLOCK_MISSING_RELEASE_STATE', plugin_id: '*', message: err.message }],
    };
  }

  const stateIssues = validateReleaseStateIntegrity({ releaseState, inventory });
  if (stateIssues.length > 0) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: null,
      plan_sha256: null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers: stateIssues,
    };
  }

  if (!existsSync(absPlanPath)) {
    const reuseTargets = buildReuseTargetsFromState(releaseState);
    const { blockers: missingReuse, indexRepairTargets } = verifyReuseTargetsLive(
      reuseTargets,
      liveBaseline,
      publishedAssetsByTag,
      trustedKeyIds,
      { liveShaByTag, releaseState },
    );
    if (missingReuse.length > 0) {
      return {
        status: 'BLOCKED',
        mode: DISPATCH_MODE.BLOCKED,
        plan_id: null,
        plan_sha256: null,
        needs_mcp_build: false,
        publish_targets: [],
        reuse_targets: reuseTargets,
        index_repair_targets: indexRepairTargets,
        blockers: missingReuse,
      };
    }
    return {
      status: 'READY',
      mode: DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED,
      plan_id: null,
      plan_sha256: null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: reuseTargets,
      index_repair_targets: indexRepairTargets,
      blockers: [],
    };
  }

  let plan;
  try {
    plan = JSON.parse(readFileSync(absPlanPath, 'utf8'));
  } catch (err) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: null,
      plan_sha256: null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers: [{ code: 'PLAN_TAMPERED', plugin_id: '*', message: `Invalid release plan JSON: ${err.message}` }],
    };
  }

  if (plan.schema_version !== 1 || !Array.isArray(plan.items) || computePlanSha256(plan) !== plan.plan_sha256) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: plan.plan_id ?? null,
      plan_sha256: plan.plan_sha256 ?? null,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers: [{ code: 'PLAN_TAMPERED', plugin_id: '*', message: 'market/release-plan.json failed schema or plan_sha256 integrity verification' }],
    };
  }

  const plannedPublishItems = plan.items
    .filter((item) => item.action === 'publish')
    .sort((a, b) => a.plugin_id.localeCompare(b.plugin_id));

  const unfulfilledPublishItems = plannedPublishItems.filter(
    (item) => !isReleasePublishedInLive(item.plugin_id, item.to_version, liveBaseline, publishedAssetsByTag, trustedKeyIds),
  );
  const fulfilledPublishItems = plannedPublishItems.filter(
    (item) => !unfulfilledPublishItems.some((u) => u.plugin_id === item.plugin_id),
  );

  // If every planned publish item is already live & trusted in BOTH GitHub Releases and live v2,
  // treat the plan as fulfilled and reuse all verified published packages (zero workspace packing).
  if (unfulfilledPublishItems.length === 0) {
    const fulfilledExtras = fulfilledPublishItems.map((item) => ({
      plugin_id: item.plugin_id,
      origin: item.origin,
      version: item.to_version,
      tag: `${item.plugin_id}@${item.to_version}`,
      pkg_file: `${item.plugin_id}-${item.to_version}.agipkg`,
      fulfilled_from_plan: true,
    }));
    const reuseTargets = buildReuseTargetsFromState(releaseState, fulfilledExtras);
    const { blockers: missingReuse, indexRepairTargets } = verifyReuseTargetsLive(
      reuseTargets,
      liveBaseline,
      publishedAssetsByTag,
      trustedKeyIds,
      { liveShaByTag, releaseState },
    );
    if (missingReuse.length > 0) {
      return {
        status: 'BLOCKED',
        mode: DISPATCH_MODE.BLOCKED,
        plan_id: plan.plan_id,
        plan_sha256: plan.plan_sha256,
        needs_mcp_build: false,
        publish_targets: [],
        reuse_targets: reuseTargets,
        index_repair_targets: indexRepairTargets,
        blockers: missingReuse,
      };
    }
    return {
      status: 'READY',
      mode: DISPATCH_MODE.PLAN_ALREADY_FULFILLED_INDEX_ONLY,
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: reuseTargets,
      index_repair_targets: indexRepairTargets,
      blockers: [],
    };
  }

  // Active unfulfilled Release Plan: fail-closed post-transaction verification + state consistency.
  const verify = verifyReleasePlan({
    repoRoot: root,
    planPath,
    liveBaseline,
    allowAlreadyPublishedSameVersion: true,
    hostCompatibilityPolicy,
  });
  const statePlanIssues = validateReleaseStateAgainstPlan({ releaseState, plan, inventory });
  const blockers = [...verify.issues, ...statePlanIssues];
  if (!verify.valid || blockers.length > 0) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: [],
      blockers,
    };
  }

  const publishTargets = unfulfilledPublishItems.map((item) => {
    const plugin = inventory.byId.get(item.plugin_id);
    const inGh = isReleaseInGithubReleases(item.plugin_id, item.to_version, publishedAssetsByTag);
    return {
      plugin_id: item.plugin_id,
      origin: item.origin,
      version: item.to_version,
      from_version: item.from_version ?? null,
      tag: `${item.plugin_id}@${item.to_version}`,
      pkg_file: `${item.plugin_id}-${item.to_version}.agipkg`,
      dir: plugin?.dir ?? null,
      prerelease: item.prerelease === true,
      is_mcp: MCP_PLUGIN_IDS.has(item.plugin_id),
      already_in_live_v2: false,
      ...(inGh !== null ? { already_in_github_releases: inGh } : {}),
    };
  });

  const reuseByTag = new Map();
  for (const item of fulfilledPublishItems) {
    const tag = `${item.plugin_id}@${item.to_version}`;
    reuseByTag.set(tag, {
      plugin_id: item.plugin_id,
      origin: item.origin,
      version: item.to_version,
      tag,
      pkg_file: `${item.plugin_id}-${item.to_version}.agipkg`,
      fulfilled_from_plan: true,
    });
  }
  for (const item of plan.items.sort((a, b) => a.plugin_id.localeCompare(b.plugin_id))) {
    const statePkg = releaseState.packages[item.plugin_id];
    if (item.action === 'publish' && item.origin === 'curated' && Array.isArray(statePkg?.exported_versions)) {
      // Preserve frozen historical curated exports alongside the new curated version.
      for (const ver of statePkg.exported_versions) {
        if (ver === item.to_version) continue;
        const tag = `${item.plugin_id}@${ver}`;
        reuseByTag.set(tag, {
          plugin_id: item.plugin_id,
          origin: 'curated',
          version: ver,
          tag,
          pkg_file: `${item.plugin_id}-${ver}.agipkg`,
          curated_frozen_history: true,
        });
      }
      continue;
    }
    if (item.action === 'reuse' || (item.action === 'deferred_waiting_for_client' && item.from_version !== null)) {
      const versions = item.origin === 'curated' && Array.isArray(statePkg?.exported_versions)
        ? [...new Set(statePkg.exported_versions)].sort((a, b) => compareSemver(b, a))
        : [item.action === 'deferred_waiting_for_client' ? item.from_version : item.to_version];
      for (const ver of versions) {
        const tag = `${item.plugin_id}@${ver}`;
        reuseByTag.set(tag, {
          plugin_id: item.plugin_id,
          origin: item.origin,
          version: ver,
          tag,
          pkg_file: `${item.plugin_id}-${ver}.agipkg`,
        });
      }
    }
  }
  const reuseTargets = [...reuseByTag.values()].sort(
    (a, b) => a.plugin_id.localeCompare(b.plugin_id) || compareSemver(b.version, a.version),
  );

  const { blockers: missingReuse, indexRepairTargets } = verifyReuseTargetsLive(
    reuseTargets,
    liveBaseline,
    publishedAssetsByTag,
    trustedKeyIds,
    { liveShaByTag, releaseState },
  );
  if (missingReuse.length > 0) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: reuseTargets,
      index_repair_targets: indexRepairTargets,
      blockers: missingReuse,
    };
  }

  return {
    status: 'READY',
    mode: DISPATCH_MODE.EXECUTE_RELEASE_PLAN,
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    needs_mcp_build: publishTargets.some((t) => t.is_mcp),
    publish_targets: publishTargets,
    reuse_targets: reuseTargets,
    index_repair_targets: indexRepairTargets,
    blockers: [],
  };
}
