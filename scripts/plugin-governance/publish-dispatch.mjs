// Stage 4B plan-driven publication dispatcher for Plugin Market Index and plugin-programs.
// Determines whether main should execute an unfulfilled Unified Release PR plan
// (building/signing/publishing strictly action=publish targets) or reuse all
// verified published packages without re-packing unpublished dev-PR workspace changes.
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { normalizeBaselineDocument } from './baseline.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import {
  loadReleaseState,
  validateReleaseStateAgainstPlan,
  validateReleaseStateIntegrity,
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

function isReleasePublishedInLive(pluginId, version, liveBaseline, publishedAssetsByTag, trustedKeyIds) {
  const livePkg = liveBaseline?.packages?.[pluginId];
  if (!livePkg || livePkg.corrupted === true || livePkg.trusted === false) return false;
  if (!livePkg.signer_key_id || !trustedKeyIds.has(livePkg.signer_key_id)) return false;
  const versions = Array.isArray(livePkg.exported_versions) ? livePkg.exported_versions : [];
  if (!versions.includes(version)) return false;
  if (publishedAssetsByTag) {
    const tag = `${pluginId}@${version}`;
    const pkgFile = `${pluginId}-${version}.agipkg`;
    if (!publishedAssetsByTag.get(tag)?.has(pkgFile)) return false;
  }
  return true;
}

function buildReuseTargetsFromState(releaseState) {
  const targets = [];
  for (const id of Object.keys(releaseState.packages).sort()) {
    const pkg = releaseState.packages[id];
    const versions = pkg.kind === 'curated'
      ? [...new Set(pkg.exported_versions ?? [])].sort((a, b) => compareSemver(b, a))
      : [pkg.latest_stable_version ?? pkg.latest_prerelease_version].filter(Boolean);
    for (const version of versions) {
      targets.push({
        plugin_id: id,
        origin: pkg.kind,
        version,
        tag: `${id}@${version}`,
        pkg_file: `${id}-${version}.agipkg`,
      });
    }
  }
  return targets;
}

function verifyReuseTargetsLive(reuseTargets, liveBaseline, publishedAssetsByTag, trustedKeyIds) {
  const blockers = [];
  for (const target of reuseTargets) {
    if (!isReleasePublishedInLive(target.plugin_id, target.version, liveBaseline, publishedAssetsByTag, trustedKeyIds)) {
      blockers.push({
        code: 'BLOCK_MISSING_PUBLISHED_RELEASE',
        plugin_id: target.plugin_id,
        message: `Published release ${target.tag} (${target.pkg_file}) is missing, untrusted, or corrupted in live index/GitHub Releases`,
      });
    }
  }
  return blockers;
}

export function evaluatePublishDispatch({
  repoRoot,
  liveV2Index,
  releaseStatePath = 'market/release-state.json',
  planPath = 'market/release-plan.json',
  policyPath = 'market/host-compatibility.json',
  githubReleases = null,
}) {
  const root = path.resolve(repoRoot);
  const absStatePath = path.resolve(root, releaseStatePath);
  const absPlanPath = path.resolve(root, planPath);
  const absPolicyPath = path.resolve(root, policyPath);

  const inventory = loadWorkspaceInventory(root);
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const liveBaseline = normalizeBaselineDocument(liveV2Index, {
    trustedKeyIds: [...trustedKeyIds],
    sourceLabel: 'live-v2-index',
  });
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
    const missingReuse = verifyReuseTargetsLive(reuseTargets, liveBaseline, publishedAssetsByTag, trustedKeyIds);
    if (missingReuse.length > 0) {
      return {
        status: 'BLOCKED',
        mode: DISPATCH_MODE.BLOCKED,
        plan_id: null,
        plan_sha256: null,
        needs_mcp_build: false,
        publish_targets: [],
        reuse_targets: reuseTargets,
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

  // If every planned publish item is already live & trusted (e.g. subsequent ordinary dev PRs
  // landed on main after the Release PR finished publishing), do NOT re-pack workspace sources.
  if (unfulfilledPublishItems.length === 0) {
    const reuseTargets = buildReuseTargetsFromState(releaseState);
    const missingReuse = verifyReuseTargetsLive(reuseTargets, liveBaseline, publishedAssetsByTag, trustedKeyIds);
    if (missingReuse.length > 0) {
      return {
        status: 'BLOCKED',
        mode: DISPATCH_MODE.BLOCKED,
        plan_id: plan.plan_id,
        plan_sha256: plan.plan_sha256,
        needs_mcp_build: false,
        publish_targets: [],
        reuse_targets: reuseTargets,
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
      blockers: [],
    };
  }

  // Active unfulfilled Release Plan: fail-closed full post-transaction verification + state consistency.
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
    };
  });

  const fulfilledPublishItems = plannedPublishItems.filter(
    (item) => !unfulfilledPublishItems.some((u) => u.plugin_id === item.plugin_id),
  );

  const reuseTargets = [];
  for (const item of fulfilledPublishItems) {
    reuseTargets.push({
      plugin_id: item.plugin_id,
      origin: item.origin,
      version: item.to_version,
      tag: `${item.plugin_id}@${item.to_version}`,
      pkg_file: `${item.plugin_id}-${item.to_version}.agipkg`,
      fulfilled_from_plan: true,
    });
  }
  for (const item of plan.items.sort((a, b) => a.plugin_id.localeCompare(b.plugin_id))) {
    if (item.action === 'reuse' || (item.action === 'deferred_waiting_for_client' && item.from_version !== null)) {
      const statePkg = releaseState.packages[item.plugin_id];
      const versions = item.origin === 'curated' && Array.isArray(statePkg?.exported_versions)
        ? [...new Set(statePkg.exported_versions)].sort((a, b) => compareSemver(b, a))
        : [item.action === 'deferred_waiting_for_client' ? item.from_version : item.to_version];
      for (const ver of versions) {
        reuseTargets.push({
          plugin_id: item.plugin_id,
          origin: item.origin,
          version: ver,
          tag: `${item.plugin_id}@${ver}`,
          pkg_file: `${item.plugin_id}-${ver}.agipkg`,
        });
      }
    }
  }
  reuseTargets.sort((a, b) => a.plugin_id.localeCompare(b.plugin_id) || compareSemver(b.version, a.version));

  const missingReuse = verifyReuseTargetsLive(reuseTargets, liveBaseline, publishedAssetsByTag, trustedKeyIds);
  if (missingReuse.length > 0) {
    return {
      status: 'BLOCKED',
      mode: DISPATCH_MODE.BLOCKED,
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      needs_mcp_build: false,
      publish_targets: [],
      reuse_targets: reuseTargets,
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
    blockers: [],
  };
}
