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
import { parseToml } from './toml.mjs';
import { buildReleasePlan } from './version-planner.mjs';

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
  baseRef = 'HEAD^1',
  changedFiles = null,
  prMerge = false,
  mode = 'strict',
  releaseStatePath = 'market/release-state.json',
  planPath = 'market/release-plan.json',
  policyPath = 'market/host-compatibility.json',
  baseReleaseState = undefined,
  baseVersionsOverride = null,
}) {
  const root = path.resolve(repoRoot);
  const files = Array.isArray(changedFiles)
    ? [...new Set(changedFiles)].sort()
    : resolvePrChangedFiles(root, { baseRef, prMerge });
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
      const txt = readGitFileAtRef(root, baseRef, releaseStatePath);
      return txt ? JSON.parse(txt) : null;
    })();

  // 1) Unified Release PR path (PR creates or modifies market/release-plan.json)
  if (files.includes(planPath)) {
    const liveBaseline = baseStateRaw
      ? normalizeBaselineDocument(baseStateRaw, {
        trustedKeyIds: inventory.trustedPublisherKeyIds,
        sourceLabel: `${baseRef}:${releaseStatePath}`,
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

  // 2) Ordinary Dev PR path
  const blockers = [];
  const warnings = [];

  // 2a) Guard market/release-state.json against direct edits outside a Release PR
  if (files.includes(releaseStatePath)) {
    if (baseStateRaw !== null) {
      blockers.push({
        code: 'BLOCK_RELEASE_STATE_MANUAL_EDIT',
        plugin_id: '*',
        message: `${releaseStatePath} may only be updated by the unified Release PR (must accompany ${planPath})`,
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
  const impact = affectedPluginsForFiles(graph, files);
  const touchedChangesets = files.filter((f) => f.startsWith('.changesets/'));
  const touchedPluginFiles = files.filter((f) => f.startsWith('plugins/agistack.'));

  const effectiveState = baseStateRaw
    ?? (existsSync(absStatePath) ? loadReleaseState(absStatePath) : null);
  const baseVersions = baseVersionsOverride
    ?? readBaseManifestVersions(root, baseRef, inventory.officialPlugins);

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
      : readBasePluginVersionSurfaces(root, baseRef, plugin);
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
