// Stage 4B pull-request version governance gate (zero credentials, zero network I/O).
// Enforces:
//   - Ordinary dev PRs: valid .changesets/*.json, no manual version edits on already-published
//     plugins, direct packaged plugin source edits must declare a changeset, no direct edits to
//     market/release-state.json outside Release PRs, and contract/continuity audit.
//   - Unified Release PRs (modifying market/release-plan.json): post-transaction verifyReleasePlan
//     against base-ref published state + release-state/release-plan consistency.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { buildDigestlessBaseline, loadBaseline, normalizeBaselineDocument } from './baseline.mjs';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import {
  loadReleaseState,
  validateReleaseStateAgainstPlan,
  validateReleaseStateIntegrity,
} from './release-state.mjs';
import { compareSemver } from './semver.mjs';
import { parseToml } from './toml.mjs';
import { buildReleasePlan, computePlanSha256 } from './version-planner.mjs';

const SHA256_RE = /^[a-f0-9]{64}$/;
const GIT_SHA_RE = /^[a-f0-9]{7,40}$/i;

function validatePostPublicationLedgerRefresh({
  nextState,
  baseState,
  basePlan,
  planDeleted,
  inventory,
  graph,
}) {
  const issues = [...validateReleaseStateIntegrity({ releaseState: nextState, inventory })];
  if (!SHA256_RE.test(String(nextState.live_index_sha256 ?? ''))) {
    issues.push({
      code: 'BLOCK_INVALID_LEDGER_REFRESH',
      plugin_id: '*',
      message: 'Post-publication ledger refresh requires valid 64-hex live_index_sha256 from signed live v2/index.json',
    });
  }
  if (typeof nextState.generated_from_index_at !== 'string' || Number.isNaN(Date.parse(nextState.generated_from_index_at))) {
    issues.push({
      code: 'BLOCK_INVALID_LEDGER_REFRESH',
      plugin_id: '*',
      message: 'Post-publication ledger refresh requires valid generated_from_index_at timestamp',
    });
  }

  let verifiedPlan = null;
  if (basePlan) {
    if (basePlan.schema_version !== 1 || !Array.isArray(basePlan.items) || computePlanSha256(basePlan) !== basePlan.plan_sha256) {
      issues.push({
        code: 'PLAN_TAMPERED',
        plugin_id: '*',
        message: 'Base market/release-plan.json failed integrity verification during ledger refresh',
      });
    } else {
      verifiedPlan = basePlan;
    }
  }
  const plannedPublishById = new Map(
    (verifiedPlan?.items ?? [])
      .filter((item) => item.action === 'publish')
      .map((item) => [item.plugin_id, item]),
  );

  // Never drop an already-published package from the ledger.
  for (const prevId of Object.keys(baseState.packages ?? {})) {
    if (!nextState.packages?.[prevId]) {
      issues.push({
        code: 'BLOCK_INVALID_LEDGER_REFRESH',
        plugin_id: prevId,
        message: `Ledger refresh removed previously published plugin '${prevId}'`,
      });
    }
  }

  // Verify every package carries real published archive provenance and authorized transitions only.
  for (const [id, nextPkg] of Object.entries(nextState.packages ?? {})) {
    const wsPlugin = inventory.byId.get(id);
    if (!wsPlugin) {
      issues.push({
        code: 'BLOCK_INVALID_LEDGER_REFRESH',
        plugin_id: id,
        message: `Ledger refresh references unknown workspace plugin '${id}'`,
      });
      continue;
    }
    if (!SHA256_RE.test(String(nextPkg.archive_sha256 ?? ''))) {
      issues.push({
        code: 'BLOCK_PREMATURE_RELEASE_STATE_MUTATION',
        plugin_id: id,
        message: `Ledger refresh for ${id} is missing a verified published archive_sha256`,
      });
    }
    if (typeof nextPkg.published_at !== 'string' || Number.isNaN(Date.parse(nextPkg.published_at))) {
      issues.push({
        code: 'BLOCK_INVALID_LEDGER_REFRESH',
        plugin_id: id,
        message: `Ledger refresh for ${id} is missing a valid published_at timestamp`,
      });
    }
    const exportsList = Array.isArray(nextPkg.exported_versions) ? nextPkg.exported_versions : [];
    if (nextPkg.kind === 'curated' || exportsList.length > 1) {
      for (const ver of exportsList) {
        if (!SHA256_RE.test(String(nextPkg.version_digests?.[ver] ?? ''))) {
          issues.push({
            code: 'BLOCK_INVALID_LEDGER_REFRESH',
            plugin_id: id,
            message: `Multi-version ledger refresh for ${id}@${ver} is missing verified version_digests.${ver}`,
          });
        }
      }
    }

    const basePkg = baseState.packages?.[id] ?? null;
    const planItem = plannedPublishById.get(id) ?? null;
    const nextActive = nextPkg.latest_stable_version ?? nextPkg.latest_prerelease_version;
    const baseActive = basePkg ? (basePkg.latest_stable_version ?? basePkg.latest_prerelease_version) : null;
    const nextReceiptVer = typeof nextPkg.release_tag === 'string' && nextPkg.release_tag.startsWith(`${id}@`)
      ? nextPkg.release_tag.slice(id.length + 1)
      : nextActive;

    if (planItem) {
      const matchesTarget = nextPkg.kind === 'curated'
        ? exportsList.includes(planItem.to_version)
        : (nextReceiptVer === planItem.to_version || exportsList.includes(planItem.to_version));
      const matchesBase = basePkg !== null && nextActive === baseActive && (nextPkg.latest_prerelease_version ?? null) === (basePkg.latest_prerelease_version ?? null);
      if (!matchesTarget && !matchesBase) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: id,
          message: `Ledger refresh version '${String(nextReceiptVer)}' for ${id} does not match planned release '${planItem.to_version}'`,
        });
      }
      if (matchesTarget && nextPkg.kind === 'official' && wsPlugin.version !== planItem.to_version) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: id,
          message: `Ledger refresh advances ${id} to '${planItem.to_version}' but workspace manifest is '${wsPlugin.version}'`,
        });
      }
      if (planDeleted && !matchesTarget) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_PLAN_MISMATCH',
          plugin_id: id,
          message: `Cannot delete market/release-plan.json before ledger refresh records planned ${id}@${planItem.to_version}`,
        });
      }
      // Preserve frozen historical exports and per-version digests when advancing a package.
      if (basePkg) {
        for (const oldVer of basePkg.exported_versions ?? []) {
          if (nextPkg.kind === 'curated' && !exportsList.includes(oldVer)) {
            issues.push({
              code: 'BLOCK_INVALID_LEDGER_REFRESH',
              plugin_id: id,
              message: `Curated ledger refresh dropped historical version ${id}@${oldVer}`,
            });
          }
          if (basePkg.version_digests?.[oldVer] && nextPkg.version_digests?.[oldVer] && nextPkg.version_digests[oldVer] !== basePkg.version_digests[oldVer]) {
            issues.push({
              code: 'BLOCK_INVALID_LEDGER_REFRESH',
              plugin_id: id,
              message: `Ledger refresh altered immutable historical digest for ${id}@${oldVer}`,
            });
          }
        }
      }
      // Provenance for newly published packages MUST come from the verified planItem.content_digest
      // (never blindly stamping post-release dev-PR workspace digests as published provenance).
      if (nextPkg.content_digest !== null && nextPkg.content_digest !== planItem.content_digest) {
        issues.push({
          code: 'BLOCK_INVALID_LEDGER_REFRESH',
          plugin_id: id,
          message: `Ledger refresh content_digest for published ${id}@${planItem.to_version} must match verified plan content_digest (prevents swallowing post-release unpublished edits)`,
        });
      }
      if (nextPkg.input_digest !== null) {
        const node = graph.nodes.get(id);
        if (!node || node.contentDigest !== planItem.content_digest || nextPkg.input_digest !== node.inputDigest) {
          issues.push({
            code: 'BLOCK_INVALID_LEDGER_REFRESH',
            plugin_id: id,
            message: `Ledger refresh input_digest for ${id} does not match verified published source tree`,
          });
        }
      }
      if (nextPkg.source_sha !== null && !GIT_SHA_RE.test(String(nextPkg.source_sha))) {
        issues.push({
          code: 'BLOCK_INVALID_LEDGER_REFRESH',
          plugin_id: id,
          message: `Ledger refresh recorded malformed source_sha '${String(nextPkg.source_sha)}' for ${id}`,
        });
      }
    } else {
      if (!basePkg) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_MANUAL_EDIT',
          plugin_id: id,
          message: `Ledger refresh introduced unplanned plugin '${id}' without a merged market/release-plan.json entry`,
        });
        continue;
      }
      if (
        nextActive !== baseActive
        || (baseActive && nextActive && compareSemver(nextActive, baseActive) !== 0)
        || (nextPkg.latest_prerelease_version ?? null) !== (basePkg.latest_prerelease_version ?? null)
        || (nextPkg.release_tag ?? null) !== (basePkg.release_tag ?? null)
      ) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_MANUAL_EDIT',
          plugin_id: id,
          message: `Ledger refresh changed unplanned plugin ${id} version (${String(baseActive)} -> ${String(nextActive)})`,
        });
      }
      if (basePkg.archive_sha256 && nextPkg.archive_sha256 !== basePkg.archive_sha256) {
        issues.push({
          code: 'BLOCK_INVALID_LEDGER_REFRESH',
          plugin_id: id,
          message: `Ledger refresh altered immutable archive_sha256 for unchanged plugin ${id}@${String(baseActive)}`,
        });
      }
      const baseExports = [...new Set(basePkg.exported_versions ?? [])].sort();
      const nextExports = [...new Set(exportsList)].sort();
      if (JSON.stringify(baseExports) !== JSON.stringify(nextExports)) {
        issues.push({
          code: 'BLOCK_RELEASE_STATE_MANUAL_EDIT',
          plugin_id: id,
          message: `Ledger refresh altered exported_versions for unplanned plugin ${id}`,
        });
      }
      for (const [oldVer, oldSha] of Object.entries(basePkg.version_digests ?? {})) {
        if (nextPkg.version_digests?.[oldVer] !== oldSha) {
          issues.push({
            code: 'BLOCK_INVALID_LEDGER_REFRESH',
            plugin_id: id,
            message: `Ledger refresh altered immutable digest for ${id}@${oldVer}`,
          });
        }
      }
      // Unchanged packages MUST preserve their previous published provenance verbatim (never
      // overwriting null or prior digests with current-HEAD unpublished workspace changes).
      if (
        (nextPkg.content_digest ?? null) !== (basePkg.content_digest ?? null)
        || (nextPkg.input_digest ?? null) !== (basePkg.input_digest ?? null)
        || (nextPkg.source_sha ?? null) !== (basePkg.source_sha ?? null)
      ) {
        issues.push({
          code: 'BLOCK_INVALID_LEDGER_REFRESH',
          plugin_id: id,
          message: `Ledger refresh altered published source/input/content digests for unchanged plugin ${id} (unpublished workspace changes must not overwrite prior provenance)`,
        });
      }
    }
  }

  return issues;
}

function readGitFileAtRef(repoRoot, ref, relPath) {
  try {
    return execFileSync('git', ['show', `${ref}:${relPath}`], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
  } catch {
    return null;
  }
}

export function resolvePrChangedFiles(repoRoot, { baseRef = 'HEAD^1', prMerge = false } = {}) {
  const args = prMerge
    ? ['-c', 'core.quotepath=false', 'diff', '--name-only', 'HEAD^1', 'HEAD']
    : ['-c', 'core.quotepath=false', 'diff', '--name-only', baseRef];
  const out = execFileSync('git', args, {
    cwd: repoRoot,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const files = new Set(out.split(/\r?\n/).map((line) => line.trim()).filter(Boolean));
  if (!prMerge) {
    const untracked = execFileSync('git', ['ls-files', '--others', '--exclude-standard'], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
    for (const line of untracked.split(/\r?\n/)) {
      if (line.trim()) files.add(line.trim());
    }
  }
  return [...files].sort();
}

function readBaseManifestVersions(repoRoot, baseRef, officialPlugins) {
  const versions = {};
  for (const plugin of officialPlugins) {
    const raw = readGitFileAtRef(repoRoot, baseRef, `${plugin.dir}/agistack-plugin.toml`);
    if (!raw) continue;
    const parsed = parseToml(raw);
    if (typeof parsed.version === 'string' && parsed.version) {
      versions[plugin.id] = parsed.version;
    }
  }
  return versions;
}

function readBasePluginVersionSurfaces(repoRoot, baseRef, plugin) {
  const out = { manifest: null, backend: null, ui: null };
  const rawManifest = readGitFileAtRef(repoRoot, baseRef, `${plugin.dir}/agistack-plugin.toml`);
  if (rawManifest) {
    const parsed = parseToml(rawManifest);
    if (typeof parsed.version === 'string') out.manifest = parsed.version;
  }
  const rawCargo = readGitFileAtRef(repoRoot, baseRef, `${plugin.dir}/backend/Cargo.toml`);
  if (rawCargo) {
    const m = /\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m.exec(rawCargo);
    if (m) out.backend = m[1];
  }
  const rawUi = readGitFileAtRef(repoRoot, baseRef, `${plugin.dir}/ui/package.json`);
  if (rawUi) {
    try {
      const parsed = JSON.parse(rawUi);
      if (typeof parsed.version === 'string') out.ui = parsed.version;
    } catch { /* ignore malformed base */ }
  }
  return out;
}

function formatLegacyMigrationHint(pluginId, baseVersion) {
  return `Restore formal version of ${pluginId} to '${baseVersion}' (git checkout origin/main -- plugins/${pluginId}/agistack-plugin.toml plugins/${pluginId}/backend/Cargo.toml plugins/${pluginId}/ui/package.json Cargo.lock) and declare intent in .changesets/<id>.json instead.`;
}

export function evaluatePrGovernanceGate({
  repoRoot,
  baseRef = undefined,
  changedFiles = null,
  prMerge = false,
  mode = 'strict',
  releaseStatePath = 'market/release-state.json',
  planPath = 'market/release-plan.json',
  policyPath = 'market/host-compatibility.json',
  baseReleaseState = undefined,
  baseReleasePlan = undefined,
  baseVersionsOverride = null,
}) {
  const root = path.resolve(repoRoot);
  const effectiveBaseRef = baseRef ?? 'HEAD^1';
  const diffBaseRef = (changedFiles === null || baseRef !== undefined) ? effectiveBaseRef : null;
  const files = Array.isArray(changedFiles)
    ? [...new Set(changedFiles)].sort()
    : resolvePrChangedFiles(root, { baseRef: effectiveBaseRef, prMerge });
  const strict = mode !== 'warn';

  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const absStatePath = path.resolve(root, releaseStatePath);
  const absPlanPath = path.resolve(root, planPath);
  const absPolicyPath = path.resolve(root, policyPath);
  const hostCompatibilityPolicy = existsSync(absPolicyPath)
    ? JSON.parse(readFileSync(absPolicyPath, 'utf8'))
    : null;

  const baseStateRaw = baseReleaseState !== undefined
    ? baseReleaseState
    : (() => {
      const txt = readGitFileAtRef(root, effectiveBaseRef, releaseStatePath);
      return txt ? JSON.parse(txt) : null;
    })();
  const basePlanRaw = baseReleasePlan !== undefined
    ? baseReleasePlan
    : (() => {
      const txt = readGitFileAtRef(root, effectiveBaseRef, planPath);
      return txt ? JSON.parse(txt) : null;
    })();

  // 1) Unified Release PR path (PR creates or modifies market/release-plan.json on disk)
  const isReleasePlanWrite = files.includes(planPath) && existsSync(absPlanPath);
  if (isReleasePlanWrite) {
    const liveBaseline = baseStateRaw
      ? normalizeBaselineDocument(baseStateRaw, {
        trustedKeyIds: inventory.trustedPublisherKeyIds,
        sourceLabel: `${effectiveBaseRef}:${releaseStatePath}`,
      })
      : (existsSync(absStatePath)
        ? loadBaseline(absStatePath, { trustedKeyIds: inventory.trustedPublisherKeyIds })
        : null);

    const verify = verifyReleasePlan({
      repoRoot: root,
      planPath,
      liveBaseline,
      allowAlreadyPublishedSameVersion: false,
      hostCompatibilityPolicy,
    });

    const issues = [...verify.issues];
    if (files.includes(releaseStatePath) && baseStateRaw !== null) {
      // Release PRs must keep market/release-state.json strictly as the already-published ledger
      // (real archive_sha256 receipts only; never pre-mutate unpublished plan versions).
      if (existsSync(absStatePath) && existsSync(absPlanPath)) {
        try {
          const currentState = loadReleaseState(absStatePath);
          const currentPlan = JSON.parse(readFileSync(absPlanPath, 'utf8'));
          issues.push(...validateReleaseStateAgainstPlan({
            releaseState: currentState,
            plan: currentPlan,
            inventory,
          }));
        } catch (err) {
          issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: '*', message: err.message });
        }
      }
    } else if (existsSync(absStatePath) && existsSync(absPlanPath) && verify.valid) {
      try {
        const currentState = loadReleaseState(absStatePath);
        const currentPlan = JSON.parse(readFileSync(absPlanPath, 'utf8'));
        issues.push(...validateReleaseStateAgainstPlan({
          releaseState: currentState,
          plan: currentPlan,
          inventory,
        }));
      } catch (err) {
        issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: '*', message: err.message });
      }
    }

    return {
      schema_version: 1,
      pr_kind: 'release_pr',
      mode,
      status: issues.length === 0 ? 'RELEASE_PR_OK' : 'BLOCKED',
      plan_id: verify.plan_id,
      plan_sha256: verify.plan_sha256,
      blockers: issues,
      warnings: [],
    };
  }

  // 1b) Post-Publication Ledger Refresh PR path:
  //     PR touches ONLY market/release-state.json (and optionally deletes the fulfilled market/release-plan.json).
  //     Verified offline here against the merged plan & workspace, and cryptographically verified
  //     against live signed v2/index.json in Plugin Market Index PR preview (publish-dispatch).
  const isLedgerRefreshPr = !isReleasePlanWrite
    && files.includes(releaseStatePath)
    && baseStateRaw !== null
    && existsSync(absStatePath)
    && files.every((f) => f === releaseStatePath || f === planPath);
  if (isLedgerRefreshPr) {
    const issues = [];
    try {
      const nextState = loadReleaseState(absStatePath);
      issues.push(...validatePostPublicationLedgerRefresh({
        nextState,
        baseState: baseStateRaw,
        basePlan: basePlanRaw,
        planDeleted: files.includes(planPath) && !existsSync(absPlanPath),
        inventory,
        graph,
      }));
    } catch (err) {
      issues.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: '*', message: err.message });
    }
    return {
      schema_version: 1,
      pr_kind: 'ledger_refresh_pr',
      mode,
      status: issues.length === 0 ? 'LEDGER_REFRESH_PR_OK' : 'BLOCKED',
      blockers: issues,
      warnings: [],
    };
  }

  // 2) Ordinary Dev PR path
  const blockers = [];
  const warnings = [];

  // 2a) Guard market/release-state.json and unreflected market/release-plan.json deletion in ordinary PRs
  if (files.includes(planPath) && !existsSync(absPlanPath) && basePlanRaw !== null) {
    blockers.push({
      code: 'BLOCK_PLAN_DELETE_WITHOUT_LEDGER_REFRESH',
      plugin_id: '*',
      message: `Deleting ${planPath} requires a Post-Publication Ledger Refresh PR updating ${releaseStatePath} from signed live v2/index.json`,
    });
  }
  if (files.includes(releaseStatePath)) {
    if (baseStateRaw !== null) {
      blockers.push({
        code: 'BLOCK_RELEASE_STATE_MANUAL_EDIT',
        plugin_id: '*',
        message: `${releaseStatePath} may only be updated by a dedicated Post-Publication Ledger Refresh PR (touching only ${releaseStatePath} and optional fulfilled ${planPath} removal)`,
      });
    } else if (existsSync(absStatePath)) {
      // Initial Stage 4B bootstrap PR adding market/release-state.json for the first time
      try {
        const bootstrapState = loadReleaseState(absStatePath);
        blockers.push(...validateReleaseStateIntegrity({ releaseState: bootstrapState, inventory }));
      } catch (err) {
        blockers.push({ code: 'BLOCK_INVALID_RELEASE_STATE', plugin_id: '*', message: err.message });
      }
    }
  }

  // 2b) Validate all changesets on disk
  const changesets = loadChangesets(root, { knownPluginIds: new Set(inventory.byId.keys()) });
  for (const err of changesets.errors) {
    blockers.push({ code: 'BLOCK_INVALID_CHANGESET', plugin_id: '*', message: err });
  }

  // 2c) Check impact and decide fast-path vs full precheck
  const impact = affectedPluginsForFiles(graph, files, { baseRef: diffBaseRef });
  const touchedChangesets = files.filter((f) => f.startsWith('.changesets/'));
  const touchedPluginFiles = files.filter((f) => f.startsWith('plugins/agistack.'));

  const effectiveState = baseStateRaw
    ?? (existsSync(absStatePath) ? loadReleaseState(absStatePath) : null);
  const baseVersions = baseVersionsOverride
    ?? readBaseManifestVersions(root, effectiveBaseRef, inventory.officialPlugins);

  // 2d) Block manual version edits on already-published plugins (allow brand-new initial plugins)
  for (const plugin of inventory.officialPlugins) {
    const isPublishedInState = effectiveState
      ? Object.prototype.hasOwnProperty.call(effectiveState.packages ?? {}, plugin.id)
      : typeof baseVersions[plugin.id] === 'string';
    if (!isPublishedInState) continue;

    const baseVer = baseVersions[plugin.id]
      ?? effectiveState?.packages?.[plugin.id]?.latest_stable_version
      ?? effectiveState?.packages?.[plugin.id]?.latest_prerelease_version
      ?? null;
    const surfaces = baseVersionsOverride
      ? { manifest: baseVer, backend: baseVer, ui: baseVer }
      : readBasePluginVersionSurfaces(root, effectiveBaseRef, plugin);
    const changedSurface = (surfaces.manifest && surfaces.manifest !== plugin.version)
      || (surfaces.backend && plugin.backendVersion && surfaces.backend !== plugin.backendVersion)
      || (surfaces.ui && plugin.uiVersion && surfaces.ui !== plugin.uiVersion);
    if (changedSurface) {
      const entry = {
        code: strict ? 'BLOCK_MANUAL_VERSION_EDIT' : 'WARN_MANUAL_VERSION_EDIT',
        plugin_id: plugin.id,
        message: `Ordinary PR modified formal version of published plugin ${plugin.id} (${String(baseVer)} -> ${plugin.version}). ${formatLegacyMigrationHint(plugin.id, String(baseVer))}`,
      };
      if (strict) blockers.push(entry);
      else warnings.push(entry);
    }
  }

  // 2d-curated) Block manual version edits to frozen curated plugins in builtin_catalog.rs outside Release PRs
  if (effectiveState && files.includes('crates/plugins/src/builtin_catalog.rs')) {
    for (const curated of inventory.curatedPlugins) {
      const baseCurated = effectiveState.packages?.[curated.id];
      if (!baseCurated) continue;
      const baseExports = [...new Set(baseCurated.exported_versions ?? [])].sort();
      const curExports = [...new Set(curated.exportedVersions ?? [curated.version])].sort();
      if (JSON.stringify(baseExports) !== JSON.stringify(curExports)) {
        const entry = {
          code: strict ? 'BLOCK_MANUAL_VERSION_EDIT' : 'WARN_MANUAL_VERSION_EDIT',
          plugin_id: curated.id,
          message: `Ordinary PR modified formal curated version(s) of ${curated.id} (${JSON.stringify(baseExports)} -> ${JSON.stringify(curExports)}). Leave builtin_catalog.rs versions unchanged and declare intent in .changesets/<id>.json for the unified Release PR.`,
        };
        if (strict) blockers.push(entry);
        else warnings.push(entry);
      }
    }
  }

  // 2e) Direct packaged source edits to official plugins require an explicit changeset entry
  const directAffectedPlugins = [];
  for (const [pluginId, reasons] of impact.entries()) {
    const plugin = inventory.byId.get(pluginId);
    if (!plugin || plugin.origin !== 'official') continue;
    const hasDirectSourceChange = reasons.some((r) => r.startsWith('direct:'));
    if (!hasDirectSourceChange) continue;
    directAffectedPlugins.push(pluginId);
    const active = (changesets.byPlugin.get(pluginId) ?? []).filter((c) => c.bump !== 'none');
    if (active.length === 0) {
      const entry = {
        code: strict ? 'BLOCK_MISSING_CHANGESET' : 'WARN_MISSING_CHANGESET',
        plugin_id: pluginId,
        message: `PR directly modifies packaged sources of '${pluginId}' without a .changesets/<id>.json entry. Add a changeset declaring { "plugin_id": "${pluginId}", "bump": "patch" } and leave formal manifest versions unchanged.`,
      };
      if (strict) blockers.push(entry);
      else warnings.push(entry);
    }
  }

  // Fast exit when PR has zero plugin/changeset/manifest impact and zero blockers
  if (impact.size === 0 && touchedChangesets.length === 0 && touchedPluginFiles.length === 0) {
    return {
      schema_version: 1,
      pr_kind: 'dev_pr',
      mode,
      status: blockers.length === 0 ? 'PR_GOVERNANCE_OK' : 'BLOCKED',
      affected_plugins: [],
      direct_affected_plugins: [],
      changesets_checked: changesets.files.length,
      blockers,
      warnings,
    };
  }

  // 2f) Run full read-only precheck with contract continuity audit
  const baseline = effectiveState
    ? normalizeBaselineDocument(effectiveState, {
      trustedKeyIds: inventory.trustedPublisherKeyIds,
      sourceLabel: releaseStatePath,
    })
    : buildDigestlessBaseline(inventory, baseVersions);
  const detections = detectChanges({
    inventory,
    graph,
    baseline,
    changesets,
    baseVersions,
    changedFilesImpact: impact,
    mode: 'pr-precheck',
  });
  const plan = buildReleasePlan({
    inventory,
    graph,
    baseline,
    changesets,
    detections,
    mode: 'pr-precheck',
    strictNoManualVersionBump: strict,
    enforceContractAudit: true,
    hostCompatibilityPolicy,
  });

  // Deduplicate manual-bump blockers already recorded above
  const seen = new Set(blockers.map((b) => `${b.code}:${b.plugin_id}`));
  for (const b of plan.blockers ?? []) {
    const key = `${b.code}:${b.plugin_id}`;
    if (!seen.has(key)) {
      blockers.push(b);
      seen.add(key);
    }
  }
  for (const w of plan.warnings ?? []) {
    warnings.push(w);
  }

  return {
    schema_version: 1,
    pr_kind: 'dev_pr',
    mode,
    status: blockers.length === 0 ? 'PR_GOVERNANCE_OK' : 'BLOCKED',
    plan_id: plan.plan_id,
    affected_plugins: [...impact.keys()].sort(),
    direct_affected_plugins: directAffectedPlugins.sort(),
    changesets_checked: changesets.files.length,
    summary: plan.summary,
    blockers,
    warnings,
  };
}
