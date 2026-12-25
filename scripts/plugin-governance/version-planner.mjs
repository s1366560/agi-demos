// Deterministic, content-addressed Release Planner and Markdown summary formatter.
import { createHash } from 'node:crypto';
import { VERDICT } from './change-detector.mjs';
import { evaluatePluginsClientReadiness } from './client-readiness.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import { validatePolicyPackageOverrides } from './contract-continuity.mjs';
import {
  PRERELEASE_TAGS,
  bumpVersion,
  compareSemver,
  isPrerelease,
  maxBumpLevel,
  maxSemver,
  trySatisfiesRange,
} from './semver.mjs';

const BLOCKING_VERDICTS = new Set([
  VERDICT.BLOCK_REBUILD_NOISE,
  VERDICT.BLOCK_IMMUTABILITY_VIOLATION,
  VERDICT.BLOCK_SIGNER_MISMATCH,
  VERDICT.BLOCK_CORRUPTED_BASELINE,
  VERDICT.BLOCK_FROZEN_CURATED_DRIFT,
  VERDICT.BLOCK_EMPTY_BUMP,
  VERDICT.BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE,
]);

function sha256(str) {
  return createHash('sha256').update(str).digest('hex');
}

export function computePlanSha256({
  consumed_changesets = [],
  deferred_changesets = [],
  items = [],
  blockers = [],
}) {
  const canonicalPayload = {
    schema_version: 1,
    consumed_changesets: [...consumed_changesets].map((c) => ({
      file: c.file,
      id: c.id,
      sha256: c.sha256,
      summary: c.summary,
    })),
    ...(deferred_changesets.length > 0
      ? {
        deferred_changesets: [...deferred_changesets].map((c) => ({
          file: c.file,
          id: c.id,
          sha256: c.sha256,
          summary: c.summary,
        })),
      }
      : {}),
    items: [...items]
      .sort((a, b) => a.plugin_id.localeCompare(b.plugin_id))
      .map((item) => ({
        plugin_id: item.plugin_id,
        origin: item.origin,
        action: item.action,
        verdict: item.verdict,
        from_version: item.from_version,
        to_version: item.to_version,
        bump_source: item.bump_source,
        prerelease: item.prerelease,
        content_digest: item.content_digest,
        missing_variants: item.missing_variants ?? [],
        ...(item.requires_client_first === true
          ? {
            requires_client_first: true,
            required_service_contracts: Object.fromEntries(
              Object.entries(item.required_service_contracts ?? {}).sort(([a], [b]) => a.localeCompare(b)),
            ),
            required_capabilities: [...(item.required_capabilities ?? [])].sort(),
            host_api_range: item.host_api_range ?? null,
            schema_version: item.schema_version ?? null,
            min_host_version: item.min_host_version ?? null,
            min_client_version: item.min_client_version ?? null,
          }
          : {}),
      })),
    blockers: [...blockers].map((b) => ({
      code: b.code,
      plugin_id: b.plugin_id,
      message: b.message,
    })),
  };
  return sha256(JSON.stringify(canonicalPayload));
}

function resolveAggregatedBump(pluginChanges) {
  const active = pluginChanges.filter((c) => c.bump !== 'none');
  const graduates = active.filter((c) => c.bump === 'graduate');
  const prereleases = active.filter((c) => c.bump === 'prerelease');
  const stables = active.filter((c) => c.bump === 'patch' || c.bump === 'minor' || c.bump === 'major');

  if (graduates.length > 0 && prereleases.length > 0) {
    return { error: 'Conflicting changesets: cannot combine prerelease and graduate in the same batch' };
  }
  if (graduates.length > 0 && stables.length > 0) {
    return { error: 'Conflicting changesets: cannot combine graduate with stable patch/minor/major bump in the same batch' };
  }
  if (graduates.length > 0) {
    return { level: 'graduate', prereleaseTag: null, targetLevel: 'patch', bumpSource: 'changeset' };
  }
  if (stables.length > 0) {
    return {
      level: maxBumpLevel(stables.map((c) => c.bump)),
      prereleaseTag: null,
      targetLevel: 'patch',
      bumpSource: active.some((c) => c.revert_of) ? 'revert' : 'changeset',
    };
  }
  if (prereleases.length > 0) {
    const highestTag = prereleases.reduce((best, c) => {
      if (!best) return c.prerelease_tag;
      return PRERELEASE_TAGS.indexOf(c.prerelease_tag) > PRERELEASE_TAGS.indexOf(best) ? c.prerelease_tag : best;
    }, null);
    const highestTarget = maxBumpLevel(prereleases.map((c) => c.target_level ?? 'patch'));
    return {
      level: 'prerelease',
      prereleaseTag: highestTag,
      targetLevel: highestTarget === 'none' ? 'patch' : highestTarget,
      bumpSource: 'changeset',
    };
  }
  return { level: 'patch', prereleaseTag: null, targetLevel: 'patch', bumpSource: 'transitive' };
}

export function buildReleasePlan({
  inventory,
  graph,
  baseline,
  changesets,
  detections,
  mode = 'plan',
  sourceSha = null,
  strictNoManualVersionBump = false,
  enforceContractAudit = false,
  hostCompatibilityPolicy = null,
  clientReleases = null,
  trustedClientKeys = null,
}) {
  const blockers = [];
  const warnings = [];
  const items = [];
  const baselinePackages = baseline?.packages ?? {};
  const plannedVersions = new Map();
  const reusableVersionByPlugin = new Map();
  const runContractAudit = enforceContractAudit === true || Array.isArray(clientReleases);

  if (clientReleases !== null && clientReleases !== undefined && !Array.isArray(clientReleases)) {
    blockers.push({
      code: 'BLOCK_INVALID_CLIENT_RELEASES',
      plugin_id: '*',
      message: 'clientReleases must be an array when supplied',
    });
  }
  if (runContractAudit && hostCompatibilityPolicy) {
    blockers.push(...validatePolicyPackageOverrides(hostCompatibilityPolicy));
  }

  for (const plugin of inventory.allPlugins) {
    const node = graph.nodes.get(plugin.id);
    const det = detections.get(plugin.id);
    const basePkg = baselinePackages[plugin.id] ?? null;
    const pluginChanges = changesets?.byPlugin?.get(plugin.id) ?? [];

    for (const w of det.warnings ?? []) {
      if (strictNoManualVersionBump && w.code === 'WARN_MANUAL_VERSION_EDIT') {
        blockers.push({ code: 'BLOCK_MANUAL_VERSION_EDIT', plugin_id: plugin.id, message: w.message });
      } else {
        warnings.push(w);
      }
    }

    for (const err of plugin.versionParityErrors ?? []) {
      blockers.push({ code: 'BLOCK_VERSION_PARITY_SKEW', plugin_id: plugin.id, message: err });
    }

    if (plugin.hostApiRange && inventory.toolchain.hostApiVersion) {
      const apiCheck = trySatisfiesRange(inventory.toolchain.hostApiVersion, plugin.hostApiRange);
      if (!apiCheck.ok) {
        blockers.push({
          code: 'BLOCK_INVALID_SEMVER_RANGE',
          plugin_id: plugin.id,
          message: `${plugin.id} declares invalid host_api range '${plugin.hostApiRange}': ${apiCheck.error}`,
        });
      } else if (!apiCheck.matched && plugin.origin === 'official') {
        blockers.push({
          code: 'BLOCK_HOST_API_INCOMPATIBLE',
          plugin_id: plugin.id,
          message: `${plugin.id} requires host_api '${plugin.hostApiRange}' incompatible with workspace '${inventory.toolchain.hostApiVersion}'`,
        });
      }
    }

    const publishedFloor = basePkg
      ? maxSemver([
        basePkg.latest_stable_version,
        basePkg.latest_prerelease_version,
        ...(Array.isArray(basePkg.exported_versions) ? basePkg.exported_versions : []),
      ])
      : null;
    const reusableVersion = (isPrerelease(plugin.version)
      ? (basePkg?.latest_prerelease_version ?? basePkg?.validated_version ?? basePkg?.latest_stable_version)
      : (basePkg?.latest_stable_version ?? basePkg?.validated_version ?? basePkg?.latest_prerelease_version))
      ?? publishedFloor
      ?? plugin.version;
    reusableVersionByPlugin.set(plugin.id, basePkg ? reusableVersion : null);
    const fromVersion = publishedFloor ?? plugin.version;

    if (BLOCKING_VERDICTS.has(det.verdict)) {
      blockers.push({
        code: det.verdict,
        plugin_id: plugin.id,
        message: det.reasons.join('; '),
      });
      items.push({
        plugin_id: plugin.id,
        origin: plugin.origin,
        action: 'blocked',
        verdict: det.verdict,
        from_version: fromVersion,
        to_version: fromVersion,
        bump_source: 'none',
        prerelease: isPrerelease(fromVersion),
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        expected_checksums_sha256: det.checksumsSha256 ?? null,
        missing_variants: det.missingVariants ?? [],
        trigger_reasons: det.reasons,
      });
      plannedVersions.set(plugin.id, fromVersion);
      continue;
    }

    if (det.verdict === VERDICT.PENDING_MATRIX_VERIFY) {
      if (mode !== 'pr-precheck') {
        blockers.push({
          code: VERDICT.PENDING_MATRIX_VERIFY,
          plugin_id: plugin.id,
          message: det.reasons.join('; '),
        });
      } else {
        warnings.push({
          code: VERDICT.PENDING_MATRIX_VERIFY,
          plugin_id: plugin.id,
          message: det.reasons.join('; '),
        });
      }
      items.push({
        plugin_id: plugin.id,
        origin: plugin.origin,
        action: 'pending_matrix_verify',
        verdict: det.verdict,
        from_version: fromVersion,
        to_version: fromVersion,
        bump_source: 'none',
        prerelease: isPrerelease(fromVersion),
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        expected_checksums_sha256: det.checksumsSha256 ?? null,
        missing_variants: det.missingVariants ?? [],
        trigger_reasons: det.reasons,
      });
      plannedVersions.set(plugin.id, fromVersion);
      continue;
    }

    if (det.verdict === VERDICT.REUSE_PUBLISHED || det.verdict === VERDICT.REUSE_NOOP_DIFF) {
      items.push({
        plugin_id: plugin.id,
        origin: plugin.origin,
        action: 'reuse',
        verdict: det.verdict,
        from_version: reusableVersion,
        to_version: reusableVersion,
        bump_source: 'none',
        prerelease: isPrerelease(reusableVersion),
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        expected_checksums_sha256: det.checksumsSha256 ?? basePkg?.checksums_sha256 ?? null,
        missing_variants: [],
        trigger_reasons: det.reasons,
      });
      plannedVersions.set(plugin.id, reusableVersion);
      continue;
    }

    if (det.verdict === VERDICT.PLAN_INITIAL) {
      let contractMeta = {};
      if (runContractAudit && plugin.origin === 'official' && plugin.manifest) {
        const audit = auditPluginContractChange({
          manifest: plugin.manifest,
          baselinePackage: null,
          hostCompatibilityPolicy,
        });
        if (audit.blocked) {
          blockers.push({ code: audit.code, plugin_id: plugin.id, message: audit.message });
          items.push({
            plugin_id: plugin.id,
            origin: plugin.origin,
            action: 'blocked',
            verdict: audit.code,
            from_version: null,
            to_version: plugin.version,
            bump_source: 'none',
            prerelease: isPrerelease(plugin.version),
            input_digest: node.inputDigest,
            content_digest: node.contentDigest,
            expected_checksums_sha256: det.checksumsSha256 ?? null,
            missing_variants: det.missingVariants ?? [],
            trigger_reasons: [audit.message],
            contract_fingerprint: audit.fingerprint,
          });
          plannedVersions.set(plugin.id, plugin.version);
          continue;
        }
        contractMeta = {
          requires_client_first: audit.requiresClientFirst,
          contract_fingerprint: audit.fingerprint,
          required_service_contracts: audit.requiredContracts,
          required_capabilities: audit.requiredCapabilities,
          host_api_range: audit.hostApi,
          schema_version: audit.schemaVersion,
          ...(audit.minHostVersion ? { min_host_version: audit.minHostVersion } : {}),
          ...(audit.minClientVersion ? { min_client_version: audit.minClientVersion } : {}),
        };
      }
      items.push({
        plugin_id: plugin.id,
        origin: plugin.origin,
        action: 'publish',
        verdict: det.verdict,
        from_version: null,
        to_version: plugin.version,
        bump_source: 'initial',
        prerelease: isPrerelease(plugin.version),
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        expected_checksums_sha256: det.checksumsSha256 ?? null,
        missing_variants: det.missingVariants ?? [],
        trigger_reasons: det.reasons,
        ...contractMeta,
      });
      plannedVersions.set(plugin.id, plugin.version);
      continue;
    }

    const agg = resolveAggregatedBump(pluginChanges);
    if (agg.error) {
      blockers.push({ code: 'BLOCK_CONFLICTING_CHANGESETS', plugin_id: plugin.id, message: agg.error });
      items.push({
        plugin_id: plugin.id,
        origin: plugin.origin,
        action: 'blocked',
        verdict: 'BLOCK_CONFLICTING_CHANGESETS',
        from_version: fromVersion,
        to_version: fromVersion,
        bump_source: 'none',
        prerelease: isPrerelease(fromVersion),
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        expected_checksums_sha256: det.checksumsSha256 ?? null,
        missing_variants: det.missingVariants ?? [],
        trigger_reasons: [agg.error],
      });
      plannedVersions.set(plugin.id, fromVersion);
      continue;
    }

    // Schema version upgrade (e.g. 2.1 -> 2.2) requires at least a minor bump (including prerelease targets)
    if (basePkg?.schema_version && basePkg.schema_version !== plugin.schemaVersion) {
      if (agg.level === 'patch') {
        agg.level = 'minor';
      } else if (agg.level === 'prerelease' && agg.targetLevel === 'patch') {
        agg.targetLevel = 'minor';
      }
    }

    let toVersion;
    try {
      toVersion = bumpVersion({
        current: plugin.version,
        publishedFloor,
        level: agg.level,
        prereleaseTag: agg.prereleaseTag,
        targetLevel: agg.targetLevel,
      });
    } catch (err) {
      blockers.push({
        code: 'BLOCK_VERSION_CALCULATION',
        plugin_id: plugin.id,
        message: err instanceof Error ? err.message : String(err),
      });
      plannedVersions.set(plugin.id, fromVersion);
      continue;
    }

    let contractMeta = {};
    if (runContractAudit && plugin.origin === 'official' && plugin.manifest) {
      const audit = auditPluginContractChange({
        manifest: plugin.manifest,
        baselinePackage: basePkg,
        hostCompatibilityPolicy,
        targetVersion: toVersion,
      });
      if (audit.blocked) {
        blockers.push({ code: audit.code, plugin_id: plugin.id, message: audit.message });
        items.push({
          plugin_id: plugin.id,
          origin: plugin.origin,
          action: 'blocked',
          verdict: audit.code,
          from_version: fromVersion,
          to_version: fromVersion,
          bump_source: 'none',
          prerelease: isPrerelease(fromVersion),
          input_digest: node.inputDigest,
          content_digest: node.contentDigest,
          expected_checksums_sha256: det.checksumsSha256 ?? null,
          missing_variants: det.missingVariants ?? [],
          trigger_reasons: [audit.message],
          contract_fingerprint: audit.fingerprint,
        });
        plannedVersions.set(plugin.id, fromVersion);
        continue;
      }
      contractMeta = {
        requires_client_first: audit.requiresClientFirst,
        contract_fingerprint: audit.fingerprint,
        required_service_contracts: audit.requiredContracts,
        required_capabilities: audit.requiredCapabilities,
        host_api_range: audit.hostApi,
        schema_version: audit.schemaVersion,
        ...(audit.minHostVersion ? { min_host_version: audit.minHostVersion } : {}),
        ...(audit.minClientVersion ? { min_client_version: audit.minClientVersion } : {}),
      };
    }

    if (publishedFloor && compareSemver(toVersion, publishedFloor) <= 0) {
      blockers.push({
        code: 'BLOCK_NON_MONOTONIC_VERSION',
        plugin_id: plugin.id,
        message: `Planned version ${toVersion} is not strictly greater than published floor ${publishedFloor}`,
      });
    }

    items.push({
      plugin_id: plugin.id,
      origin: plugin.origin,
      action: 'publish',
      verdict: det.verdict,
      from_version: fromVersion,
      to_version: toVersion,
      bump_source: agg.bumpSource,
      prerelease: isPrerelease(toVersion),
      input_digest: node.inputDigest,
      content_digest: node.contentDigest,
      expected_checksums_sha256: det.checksumsSha256 ?? null,
      missing_variants: det.missingVariants ?? [],
      trigger_reasons: det.reasons,
      ...contractMeta,
    });
    plannedVersions.set(plugin.id, toVersion);
  }

  let deferredPluginIds = new Set();
  if (Array.isArray(clientReleases)) {
    const readiness = evaluatePluginsClientReadiness({
      items,
      inventory,
      changesets,
      reusableVersionByPlugin,
      clientReleases,
      trustedKeys: trustedClientKeys ?? {},
    });
    deferredPluginIds = readiness.deferredPluginIds;
    for (const item of items) {
      if (deferredPluginIds.has(item.plugin_id)) {
        plannedVersions.set(item.plugin_id, item.to_version);
      }
    }
  }

  // Cross-plugin dependencies[*].version_range compatibility check
  // Deferred plugins hold their prior published version; only active plugins must satisfy
  // dependencies against the versions actually shipping in this release batch.
  for (const plugin of inventory.officialPlugins) {
    if (deferredPluginIds.has(plugin.id)) continue;
    for (const dep of plugin.dependencies) {
      if (!dep.version_range) continue;
      const targetVer = plannedVersions.get(dep.target);
      if (!targetVer) continue;
      const depCheck = trySatisfiesRange(targetVer, dep.version_range);
      if (!depCheck.ok) {
        blockers.push({
          code: 'BLOCK_INVALID_SEMVER_RANGE',
          plugin_id: plugin.id,
          message: `${plugin.id} declares invalid dependency range '${dep.version_range}' for ${dep.target}: ${depCheck.error}`,
        });
      } else if (!depCheck.matched) {
        blockers.push({
          code: 'BLOCK_DEPENDENCY_RANGE_INCOMPATIBLE',
          plugin_id: plugin.id,
          message: `${plugin.id} requires ${dep.target} '${dep.version_range}', incompatible with planned ${dep.target}@${targetVer}`,
        });
      }
    }
  }

  items.sort((a, b) => a.plugin_id.localeCompare(b.plugin_id));
  const consumedChangesets = [];
  const deferredChangesets = [];
  for (const f of changesets?.files ?? []) {
    const entry = {
      file: f.file,
      id: f.id,
      sha256: f.sha256,
      summary: f.summary,
    };
    const touchesDeferred = Array.isArray(f.changes)
      && f.changes.some((c) => deferredPluginIds.has(c.plugin_id));
    if (touchesDeferred) deferredChangesets.push(entry);
    else consumedChangesets.push(entry);
  }

  // Content-addressed hash excludes sourceSha and timestamps (AGENTS.md L12 compliant)
  const planSha256 = computePlanSha256({
    consumed_changesets: consumedChangesets,
    deferred_changesets: deferredChangesets,
    items,
    blockers,
  });
  const publishCount = items.filter((i) => i.action === 'publish').length;
  const reuseCount = items.filter((i) => i.action === 'reuse').length;
  const pendingCount = items.filter((i) => i.action === 'pending_matrix_verify').length;
  const deferredCount = items.filter((i) => i.action === 'deferred_waiting_for_client').length;

  let status;
  if (blockers.length > 0) status = 'BLOCKED';
  else if (mode === 'pr-precheck') status = 'PR_PRECHECK_OK';
  else if (publishCount === 0 && deferredCount > 0) status = 'DEFERRED_WAITING_FOR_CLIENT';
  else if (publishCount === 0) status = 'NO_CHANGES';
  else status = 'READY';

  return {
    schema_version: 1,
    mode,
    status,
    plan_id: `plan-${planSha256.slice(0, 12)}`,
    plan_sha256: planSha256,
    base_source_sha: sourceSha,
    consumed_changesets: consumedChangesets,
    ...(deferredChangesets.length > 0 ? { deferred_changesets: deferredChangesets } : {}),
    summary: {
      total: items.length,
      publish: publishCount,
      reuse: reuseCount,
      ...(deferredCount > 0 ? { deferred_waiting_for_client: deferredCount } : {}),
      pending_matrix_verify: pendingCount,
      blocked: blockers.length,
      warnings: warnings.length,
    },
    items,
    blockers,
    warnings,
  };
}

export function formatPlanMarkdown(plan) {
  const lines = [
    `## Plugin Release Plan (${plan.mode})`,
    '',
    `- **Status**: \`${plan.status}\``,
    `- **Plan ID**: \`${plan.plan_id}\` (\`${plan.plan_sha256.slice(0, 16)}\`)`,
    `- **Counts**: publish=${plan.summary.publish}, reuse=${plan.summary.reuse}, pending_matrix=${plan.summary.pending_matrix_verify}, blocked=${plan.summary.blocked}, warnings=${plan.summary.warnings}`,
    '',
    '| Plugin | Action | Verdict | Version | Reasons |',
    '| :--- | :--- | :--- | :--- | :--- |',
  ];
  for (const item of plan.items) {
    const ver = item.action === 'publish'
      ? `${item.from_version ?? '(new)'} -> ${item.to_version}`
      : item.to_version;
    lines.push(`| \`${item.plugin_id}\` | \`${item.action}\` | \`${item.verdict}\` | \`${ver}\` | ${item.trigger_reasons.join('; ')} |`);
  }
  if (plan.blockers.length > 0) {
    lines.push('', '### Blockers');
    for (const b of plan.blockers) lines.push(`- \`${b.code}\` (\`${b.plugin_id}\`): ${b.message}`);
  }
  if (plan.warnings.length > 0) {
    lines.push('', '### Warnings');
    for (const w of plan.warnings) lines.push(`- \`${w.code}\` (\`${w.plugin_id}\`): ${w.message}`);
  }
  return `${lines.join('\n')}\n`;
}
