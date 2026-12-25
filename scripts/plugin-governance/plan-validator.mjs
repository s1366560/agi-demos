// Dedicated post-transaction validator (`verify-release-plan`).
// Distinct from version allocation: validates an already-applied Release PR tree
// against market/release-plan.json and live trusted published baselines without
// proposing or allocating another version bump.
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import {
  DEFAULT_DESKTOP_020_BASELINE,
  deriveMinVersionsForPolicy,
  resolvePolicyPackageOverrides,
  validatePolicyPackageOverrides,
} from './contract-continuity.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { compareSemver, isPrerelease, maxSemver, trySatisfiesRange } from './semver.mjs';
import { parseCargoLock } from './toml.mjs';
import { computePlanSha256 } from './version-planner.mjs';

const SHA256_RE = /^[a-f0-9]{64}$/;
const KEY_ID_RE = /^[a-f0-9]{32}$/;

function listRemainingChangesetFiles(repoRoot, changesetsDir = '.changesets') {
  const dir = path.join(repoRoot, changesetsDir);
  if (!existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true })
    .filter((d) => d.isFile() && d.name.endsWith('.json'))
    .map((d) => `${changesetsDir}/${d.name}`)
    .sort();
}

function loadLocalCargoLockVersions(repoRoot) {
  const lockPath = path.join(repoRoot, 'Cargo.lock');
  if (!existsSync(lockPath)) return null;
  const parsed = parseCargoLock(readFileSync(lockPath, 'utf8'));
  const versions = new Map();
  for (const pkg of parsed.packages) {
    if (!pkg.source) versions.set(pkg.name, pkg.version);
  }
  return versions;
}

function validateBaselineEntry(pluginId, livePkg, trustedKeyIds, issues) {
  if (livePkg.corrupted === true) {
    issues.push({
      code: 'BLOCK_CORRUPTED_BASELINE',
      plugin_id: pluginId,
      message: `Live published baseline for ${pluginId} is corrupted or failed integrity checks`,
    });
    return false;
  }
  if (livePkg.checksums_sha256 && !SHA256_RE.test(livePkg.checksums_sha256)) {
    issues.push({
      code: 'BLOCK_CORRUPTED_BASELINE',
      plugin_id: pluginId,
      message: `Live published baseline for ${pluginId} has malformed checksums_sha256`,
    });
    return false;
  }
  const signer = livePkg.signer_key_id;
  const trusted = livePkg.trusted !== false
    && typeof signer === 'string'
    && KEY_ID_RE.test(signer)
    && trustedKeyIds.size > 0
    && trustedKeyIds.has(signer);
  if (!trusted) {
    issues.push({
      code: 'BLOCK_SIGNER_MISMATCH',
      plugin_id: pluginId,
      message: `Live published baseline signer '${String(signer ?? 'missing')}' for ${pluginId} is not in current trusted-publishers.json`,
    });
    return false;
  }
  return true;
}

function classifyIssuesStatus(issues) {
  if (issues.length === 0) return 'VALID';
  if (issues.some((i) => i.code === 'PLAN_TAMPERED' || i.code === 'PLAN_MISSING')) return 'PLAN_TAMPERED';
  if (issues.some((i) => i.code.startsWith('BLOCK_'))) return 'BLOCKED';
  if (issues.some((i) => i.code === 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED')) {
    return 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED';
  }
  if (issues.some((i) => i.code.startsWith('STALE_'))) return 'STALE_PLAN_REPLAN_REQUIRED';
  return 'BLOCKED';
}

export function verifyReleasePlan({
  repoRoot,
  planPath = 'market/release-plan.json',
  liveBaseline,
  allowAlreadyPublishedSameVersion = false,
  changesetsDir = '.changesets',
  hostCompatibilityPolicy = undefined,
}) {
  const root = path.resolve(repoRoot);
  const absPlanPath = path.resolve(root, planPath);
  const issues = [];
  const defaultPolicyPath = path.join(root, 'market/host-compatibility.json');
  const policy = hostCompatibilityPolicy !== undefined
    ? hostCompatibilityPolicy
    : (existsSync(defaultPolicyPath) ? JSON.parse(readFileSync(defaultPolicyPath, 'utf8')) : null);
  const knownBaselines = Array.isArray(policy?.host_releases) && policy.host_releases.length > 0
    ? policy.host_releases
    : [DEFAULT_DESKTOP_020_BASELINE];
  const knownBaselineIds = new Set(knownBaselines.filter((r) => r?.id).map((r) => r.id));
  if (policy) {
    issues.push(...validatePolicyPackageOverrides(policy));
  }

  if (!existsSync(absPlanPath)) {
    return {
      valid: false,
      status: 'PLAN_TAMPERED',
      plan_id: null,
      plan_sha256: null,
      issues: [{ code: 'PLAN_MISSING', plugin_id: '*', message: `Missing release plan file at ${planPath}` }],
    };
  }

  let plan;
  try {
    plan = JSON.parse(readFileSync(absPlanPath, 'utf8'));
  } catch (err) {
    return {
      valid: false,
      status: 'PLAN_TAMPERED',
      plan_id: null,
      plan_sha256: null,
      issues: [{ code: 'PLAN_TAMPERED', plugin_id: '*', message: `Invalid release plan JSON: ${err.message}` }],
    };
  }

  if (plan.schema_version !== 1 || !Array.isArray(plan.items) || typeof plan.plan_sha256 !== 'string') {
    return {
      valid: false,
      status: 'PLAN_TAMPERED',
      plan_id: plan.plan_id ?? null,
      plan_sha256: plan.plan_sha256 ?? null,
      issues: [{ code: 'PLAN_TAMPERED', plugin_id: '*', message: 'Malformed release plan schema' }],
    };
  }

  // 1) Integrity check on plan_sha256 and status
  const recomputedSha = computePlanSha256(plan);
  if (recomputedSha !== plan.plan_sha256) {
    issues.push({
      code: 'PLAN_TAMPERED',
      plugin_id: '*',
      message: `Release plan SHA mismatch (recorded=${plan.plan_sha256}, computed=${recomputedSha})`,
    });
  }
  if (plan.status !== 'READY') {
    issues.push({
      code: 'PLAN_TAMPERED',
      plugin_id: '*',
      message: `Release plan status must be 'READY' (got '${String(plan.status)}')`,
    });
  }
  if (issues.length > 0) {
    return { valid: false, status: 'PLAN_TAMPERED', plan_id: plan.plan_id, plan_sha256: plan.plan_sha256, issues };
  }

  // 2) Zero unexpected unconsumed changesets remaining in merged tree
  // Explicitly deferred changesets (waiting for Client release) MUST remain intact on disk.
  const remainingChangesets = listRemainingChangesetFiles(root, changesetsDir);
  const deferredByFile = new Map((plan.deferred_changesets ?? []).map((c) => [c.file, c]));
  const unexpectedRemaining = remainingChangesets.filter((rel) => !deferredByFile.has(rel));
  if (unexpectedRemaining.length > 0) {
    issues.push({
      code: 'STALE_UNCONSUMED_CHANGESETS',
      plugin_id: '*',
      message: `Unconsumed changeset(s) present in merged tree: ${unexpectedRemaining.join(', ')}`,
    });
  }
  for (const [rel, cs] of deferredByFile.entries()) {
    const abs = path.resolve(root, rel);
    if (!existsSync(abs)) {
      issues.push({
        code: 'STALE_DEFERRED_CHANGESETS',
        plugin_id: '*',
        message: `Expected deferred changeset '${rel}' is missing from merged tree`,
      });
      continue;
    }
    const actualSha = createHash('sha256').update(readFileSync(abs, 'utf8')).digest('hex');
    if (actualSha !== cs.sha256) {
      issues.push({
        code: 'STALE_DEFERRED_CHANGESETS',
        plugin_id: '*',
        message: `Deferred changeset '${rel}' was modified since plan generation`,
      });
    }
  }

  // 3) Recompute inventory, graph, Cargo.lock versions, and check plugin set parity
  if (!liveBaseline || typeof liveBaseline !== 'object' || !liveBaseline.packages || typeof liveBaseline.packages !== 'object') {
    return {
      valid: false,
      status: 'BLOCKED',
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      issues: [{ code: 'BLOCK_MISSING_BASELINE', plugin_id: '*', message: 'Live published baseline is missing or invalid' }],
    };
  }
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const cargoLockVersions = loadLocalCargoLockVersions(root);
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const planItemsById = new Map(plan.items.map((item) => [item.plugin_id, item]));
  const livePackages = liveBaseline.packages;

  if (trustedKeyIds.size === 0) {
    issues.push({
      code: 'BLOCK_SIGNER_MISMATCH',
      plugin_id: '*',
      message: 'Current market/trusted-publishers.json allowlist is empty',
    });
  }

  for (const plugin of inventory.allPlugins) {
    if (!planItemsById.has(plugin.id)) {
      issues.push({
        code: 'STALE_PLUGIN_INVENTORY',
        plugin_id: plugin.id,
        message: `Workspace plugin '${plugin.id}' is missing from market/release-plan.json`,
      });
    }
  }

  const targetVersions = new Map();
  for (const item of plan.items) {
    const plugin = inventory.byId.get(item.plugin_id);
    if (!plugin) {
      issues.push({
        code: 'STALE_PLUGIN_INVENTORY',
        plugin_id: item.plugin_id,
        message: `Planned plugin '${item.plugin_id}' no longer exists in workspace`,
      });
      continue;
    }

    targetVersions.set(plugin.id, item.to_version);

    // 4) Version parity across agistack-plugin.toml, backend/Cargo.toml, ui/package.json, Cargo.lock
    const isDeferredUnpublishedInitial = item.action === 'deferred_waiting_for_client' && item.from_version === null;
    for (const err of plugin.versionParityErrors) {
      issues.push({ code: 'BLOCK_VERSION_PARITY_SKEW', plugin_id: plugin.id, message: err });
    }
    if (!isDeferredUnpublishedInitial) {
      const versionMatches = plugin.origin === 'curated'
        ? (plugin.exportedVersions ?? [plugin.version]).includes(item.to_version)
        : plugin.version === item.to_version;
      if (!versionMatches) {
        issues.push({
          code: 'BLOCK_VERSION_PARITY_SKEW',
          plugin_id: plugin.id,
          message: `Manifest version '${plugin.version}' does not match planned to_version '${item.to_version}'`,
        });
      }
      if (
        plugin.origin === 'official'
        && plugin.backendPackageName
        && cargoLockVersions?.has(plugin.backendPackageName)
        && cargoLockVersions.get(plugin.backendPackageName) !== item.to_version
      ) {
        issues.push({
          code: 'BLOCK_VERSION_PARITY_SKEW',
          plugin_id: plugin.id,
          message: `Cargo.lock version '${cargoLockVersions.get(plugin.backendPackageName)}' for ${plugin.backendPackageName} does not match '${item.to_version}'`,
        });
      }
    }

    // 5) Version-stripped content_digest must match the merged tree
    const node = graph.nodes.get(plugin.id);
    if (node.contentDigest !== item.content_digest) {
      issues.push({
        code: 'STALE_CONTENT_DIGEST',
        plugin_id: plugin.id,
        message: `Merged tree content_digest for ${plugin.id} drifted from release plan (replan required)`,
      });
    }

    // 5.5) Client-First contract requirements in plan must match effective workspace + policy requirements
    if (item.requires_client_first === true && plugin.origin === 'official') {
      const targetVersion = item.deferred_target_version ?? item.to_version ?? plugin.version;
      const effective = resolvePolicyPackageOverrides({
        pluginId: plugin.id,
        version: targetVersion,
        policy,
        baseServiceContracts: plugin.serviceContracts ?? {},
        baseCapabilities: plugin.requiredCapabilities ?? [],
        knownBaselineIds,
      });
      if (effective.error) {
        issues.push({
          code: effective.error.code,
          plugin_id: plugin.id,
          message: effective.error.message,
        });
      } else {
        const channel = targetVersion && isPrerelease(targetVersion) ? 'beta' : 'stable';
        const derivedMin = deriveMinVersionsForPolicy({
          hostApi: plugin.hostApiRange ?? null,
          schemaVersion: plugin.schemaVersion ?? null,
          requiredCapabilities: effective.requiredCapabilities,
          serviceContracts: effective.serviceContracts,
          minHostVersion: effective.minHostVersion,
          minClientVersion: effective.minClientVersion,
          serviceNames: plugin.serviceNames ?? [],
          verifiedBaselines: new Set(effective.verifiedBaselines),
        }, knownBaselines, channel);
        const expectedMinHost = effective.minHostVersion ?? derivedMin.minHostVersion ?? null;
        const expectedMinClient = effective.minClientVersion ?? derivedMin.minClientVersion ?? null;
        const planContracts = JSON.stringify(
          Object.fromEntries(Object.entries(item.required_service_contracts ?? {}).sort(([a], [b]) => a.localeCompare(b))),
        );
        const expectedContracts = JSON.stringify(
          Object.fromEntries(Object.entries(effective.serviceContracts ?? {}).sort(([a], [b]) => a.localeCompare(b))),
        );
        const planCaps = JSON.stringify([...(item.required_capabilities ?? [])].sort());
        const expectedCaps = JSON.stringify([...(effective.requiredCapabilities ?? [])].sort());
        if (
          planContracts !== expectedContracts
          || planCaps !== expectedCaps
          || (item.host_api_range ?? null) !== (plugin.hostApiRange ?? null)
          || (item.schema_version ?? null) !== (plugin.schemaVersion ?? null)
          || (item.min_host_version ?? null) !== expectedMinHost
          || (item.min_client_version ?? null) !== expectedMinClient
        ) {
          issues.push({
            code: 'PLAN_TAMPERED',
            plugin_id: plugin.id,
            message: `Client-First contract requirements for ${plugin.id} in release plan do not match current workspace manifest and compatibility policy`,
          });
        }
      }
    }

    // 6) Host API compatibility
    if (plugin.origin === 'official' && plugin.hostApiRange && inventory.toolchain.hostApiVersion) {
      const apiCheck = trySatisfiesRange(inventory.toolchain.hostApiVersion, plugin.hostApiRange);
      if (!apiCheck.ok) {
        issues.push({
          code: 'BLOCK_INVALID_SEMVER_RANGE',
          plugin_id: plugin.id,
          message: `${plugin.id} declares invalid host_api range '${plugin.hostApiRange}': ${apiCheck.error}`,
        });
      } else if (!apiCheck.matched) {
        issues.push({
          code: 'BLOCK_HOST_API_INCOMPATIBLE',
          plugin_id: plugin.id,
          message: `${plugin.id} host_api '${plugin.hostApiRange}' incompatible with workspace '${inventory.toolchain.hostApiVersion}'`,
        });
      }
    }

    // 7) Live published baseline verification (drift, trust, corruption)
    const livePkg = livePackages[plugin.id] ?? null;
    if (isDeferredUnpublishedInitial) {
      if (livePkg) {
        issues.push({
          code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
          plugin_id: plugin.id,
          message: `Deferred initial plugin ${plugin.id} now exists in live published baseline (replan required)`,
        });
      }
      continue;
    }
    if (item.action === 'reuse' || item.action === 'deferred_waiting_for_client') {
      if (!livePkg) {
        issues.push({
          code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
          plugin_id: plugin.id,
          message: `Reused plugin ${plugin.id}@${item.to_version} is missing from live published baseline`,
        });
        continue;
      }
      if (!validateBaselineEntry(plugin.id, livePkg, trustedKeyIds, issues)) continue;
      const liveFloor = maxSemver([
        livePkg.latest_stable_version,
        livePkg.latest_prerelease_version,
        ...(Array.isArray(livePkg.exported_versions) ? livePkg.exported_versions : []),
      ]);
      const liveReusable = (isPrerelease(plugin.version)
        ? (livePkg.latest_prerelease_version ?? livePkg.validated_version ?? livePkg.latest_stable_version)
        : (livePkg.latest_stable_version ?? livePkg.validated_version ?? livePkg.latest_prerelease_version))
        ?? liveFloor;
      if (liveReusable !== item.to_version) {
        issues.push({
          code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
          plugin_id: plugin.id,
          message: `Live published version for reused ${plugin.id} drifted (${String(liveReusable)} != ${item.to_version})`,
        });
      }
      if (
        item.expected_checksums_sha256
        && livePkg.checksums_sha256
        && item.expected_checksums_sha256 !== livePkg.checksums_sha256
      ) {
        issues.push({
          code: 'BLOCK_IMMUTABILITY_VIOLATION',
          plugin_id: plugin.id,
          message: `Live checksums_sha256 for reused ${plugin.id}@${item.to_version} differs from planned baseline`,
        });
      }
    } else if (item.action === 'publish') {
      if (!livePkg && item.bump_source !== 'initial' && item.from_version) {
        issues.push({
          code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
          plugin_id: plugin.id,
          message: `Expected live baseline entry for ${plugin.id}@${item.from_version} is missing`,
        });
      } else if (livePkg) {
        if (!validateBaselineEntry(plugin.id, livePkg, trustedKeyIds, issues)) continue;
        const liveFloor = maxSemver([
        livePkg.latest_stable_version,
        livePkg.latest_prerelease_version,
        ...(Array.isArray(livePkg.exported_versions) ? livePkg.exported_versions : []),
      ]);
        if (item.bump_source === 'initial' && liveFloor !== null) {
          const sameResume = allowAlreadyPublishedSameVersion && liveFloor === item.to_version;
          if (!sameResume) {
            issues.push({
              code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
              plugin_id: plugin.id,
              message: `Initial publish ${plugin.id}@${item.to_version} already has live version ${liveFloor}`,
            });
          }
        } else if (liveFloor !== null) {
          const cmpTo = compareSemver(liveFloor, item.to_version);
          if (cmpTo > 0) {
            issues.push({
              code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
              plugin_id: plugin.id,
              message: `Live published version ${liveFloor} exceeds planned to_version ${item.to_version} for ${plugin.id}`,
            });
          } else if (cmpTo === 0) {
            if (!allowAlreadyPublishedSameVersion) {
              issues.push({
                code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
                plugin_id: plugin.id,
                message: `Planned version ${plugin.id}@${item.to_version} is already published on live market`,
              });
            }
          } else if (item.from_version && compareSemver(liveFloor, item.from_version) > 0) {
            issues.push({
              code: 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED',
              plugin_id: plugin.id,
              message: `Live published floor for ${plugin.id} advanced past plan from_version (${item.from_version} -> ${liveFloor})`,
            });
          }
        }
      }
    } else {
      issues.push({
        code: 'BLOCK_INVALID_PLAN_ACTION',
        plugin_id: plugin.id,
        message: `Release plan contains non-executable action '${item.action}' for ${plugin.id}`,
      });
    }
  }

  // 8) Cross-plugin dependencies[*].version_range validation
  const deferredIds = new Set(
    plan.items.filter((item) => item.action === 'deferred_waiting_for_client').map((item) => item.plugin_id),
  );
  for (const plugin of inventory.officialPlugins) {
    if (deferredIds.has(plugin.id)) continue;
    for (const dep of plugin.dependencies) {
      if (!dep.version_range) continue;
      const depVer = targetVersions.get(dep.target);
      if (!depVer) continue;
      const depCheck = trySatisfiesRange(depVer, dep.version_range);
      if (!depCheck.ok) {
        issues.push({
          code: 'BLOCK_INVALID_SEMVER_RANGE',
          plugin_id: plugin.id,
          message: `${plugin.id} declares invalid dependency range '${dep.version_range}' for ${dep.target}: ${depCheck.error}`,
        });
      } else if (!depCheck.matched) {
        issues.push({
          code: 'BLOCK_DEPENDENCY_RANGE_INCOMPATIBLE',
          plugin_id: plugin.id,
          message: `${plugin.id} requires ${dep.target} '${dep.version_range}', incompatible with ${dep.target}@${depVer}`,
        });
      }
    }
  }

  const status = classifyIssuesStatus(issues);
  return {
    valid: status === 'VALID',
    status,
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    issues,
  };
}
