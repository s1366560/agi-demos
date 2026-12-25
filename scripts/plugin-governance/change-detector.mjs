// Dual-layer change detection implementing the 10-row governance decision matrix.
// Separates real artifact changes, comment/test no-ops, unresolved multi-platform
// MCP comparisons, rebuild noise, signer mismatches, and corrupted baselines.

export const VERDICT = Object.freeze({
  REUSE_PUBLISHED: 'REUSE_PUBLISHED',
  REUSE_NOOP_DIFF: 'REUSE_NOOP_DIFF',
  PENDING_MATRIX_VERIFY: 'PENDING_MATRIX_VERIFY',
  PLAN_BUMP: 'PLAN_BUMP',
  PLAN_TRANSITIVE_PATCH: 'PLAN_TRANSITIVE_PATCH',
  PLAN_INITIAL: 'PLAN_INITIAL',
  BLOCK_REBUILD_NOISE: 'BLOCK_REBUILD_NOISE',
  BLOCK_IMMUTABILITY_VIOLATION: 'BLOCK_IMMUTABILITY_VIOLATION',
  BLOCK_SIGNER_MISMATCH: 'BLOCK_SIGNER_MISMATCH',
  BLOCK_CORRUPTED_BASELINE: 'BLOCK_CORRUPTED_BASELINE',
  BLOCK_FROZEN_CURATED_DRIFT: 'BLOCK_FROZEN_CURATED_DRIFT',
  BLOCK_EMPTY_BUMP: 'BLOCK_EMPTY_BUMP',
  BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE: 'BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE',
});

const SHA256_RE = /^[a-f0-9]{64}$/;
const KEY_ID_RE = /^[a-f0-9]{32}$/;

function checkBaselineIntegrity(pluginId, basePkg, trustedKeyIds) {
  if (basePkg.corrupted === true) {
    return {
      verdict: VERDICT.BLOCK_CORRUPTED_BASELINE,
      reason: `Published baseline for ${pluginId} is corrupted or failed integrity checks`,
    };
  }
  if (basePkg.checksums_sha256 && !SHA256_RE.test(basePkg.checksums_sha256)) {
    return {
      verdict: VERDICT.BLOCK_CORRUPTED_BASELINE,
      reason: `Published baseline for ${pluginId} has invalid checksums_sha256 digest`,
    };
  }
  const signer = basePkg.signer_key_id;
  const trusted = basePkg.trusted !== false
    && typeof signer === 'string'
    && KEY_ID_RE.test(signer)
    && trustedKeyIds.size > 0
    && trustedKeyIds.has(signer);
  if (!trusted) {
    return {
      verdict: VERDICT.BLOCK_SIGNER_MISMATCH,
      reason: `Published baseline for ${pluginId} has untrusted or mismatched signer '${String(signer ?? 'missing')}'`,
    };
  }
  return null;
}

function classifyChangedInput({
  plugin,
  node,
  basePkg,
  activeChanges,
  hasActiveChangeset,
  hasGraduate,
  probe,
  trustedKeyIds,
}) {
  if (probe) {
    if (probe.status === 'corrupted') {
      return {
        verdict: VERDICT.BLOCK_CORRUPTED_BASELINE,
        reasons: [probe.reason || `Artifact verification detected corrupted payload for ${plugin.id}`],
        verifiedVariants: probe.verifiedVariants ?? [],
        missingVariants: [],
        changedVariants: probe.changedVariants ?? [],
        checksumsSha256: probe.checksumsSha256 ?? null,
      };
    }
    const probeSignerBad = probe.status === 'signer_mismatch'
      || (probe.signerKeyId && (trustedKeyIds.size === 0 || !trustedKeyIds.has(probe.signerKeyId)));
    if (probeSignerBad) {
      return {
        verdict: VERDICT.BLOCK_SIGNER_MISMATCH,
        reasons: [probe.reason || `Signer mismatch for ${plugin.id} (${String(probe.signerKeyId ?? 'unknown')})`],
        verifiedVariants: probe.verifiedVariants ?? [],
        missingVariants: [],
        changedVariants: probe.changedVariants ?? [],
        checksumsSha256: probe.checksumsSha256 ?? null,
      };
    }
    if (probe.status === 'immutability_violation') {
      return {
        verdict: VERDICT.BLOCK_IMMUTABILITY_VIOLATION,
        reasons: [probe.reason || `Published payload differs at immutable version ${plugin.id}@${plugin.version}`],
        verifiedVariants: probe.verifiedVariants ?? [],
        missingVariants: [],
        changedVariants: probe.changedVariants ?? [],
        checksumsSha256: probe.checksumsSha256 ?? null,
      };
    }

    const verifiedVariants = [...new Set(probe.verifiedVariants ?? [])].sort();
    const changedVariants = [...new Set(probe.changedVariants ?? [])].sort();
    const missingVariants = node.targetVariants.filter((t) => !verifiedVariants.includes(t));

    if (changedVariants.length === 0) {
      if (missingVariants.length > 0) {
        return {
          verdict: VERDICT.PENDING_MATRIX_VERIFY,
          reasons: [
            `Input changed for multi-platform ${plugin.id}; host variant matched but ${missingVariants.length} target(s) still require matrix verification`,
          ],
          verifiedVariants,
          missingVariants,
          changedVariants,
          checksumsSha256: probe.checksumsSha256 ?? basePkg.checksums_sha256 ?? null,
        };
      }
      if (hasGraduate) {
        return {
          verdict: VERDICT.PLAN_BUMP,
          reasons: ['Graduate prerelease to stable'],
          verifiedVariants,
          missingVariants: [],
          changedVariants: [],
          checksumsSha256: probe.checksumsSha256 ?? basePkg.checksums_sha256 ?? null,
        };
      }
      if (hasActiveChangeset) {
        return {
          verdict: VERDICT.BLOCK_EMPTY_BUMP,
          reasons: [`Changeset requests bump for ${plugin.id}, but all verified target payloads are byte-identical to published baseline`],
          verifiedVariants,
          missingVariants: [],
          changedVariants: [],
          checksumsSha256: probe.checksumsSha256 ?? basePkg.checksums_sha256 ?? null,
        };
      }
      return {
        verdict: VERDICT.REUSE_NOOP_DIFF,
        reasons: ['Layer-1 inputs touched, but all target payloads match published baseline'],
        verifiedVariants,
        missingVariants: [],
        changedVariants: [],
        checksumsSha256: probe.checksumsSha256 ?? basePkg.checksums_sha256 ?? null,
      };
    }

    if (plugin.origin === 'curated' && !hasActiveChangeset) {
      return {
        verdict: VERDICT.BLOCK_FROZEN_CURATED_DRIFT,
        reasons: [`Frozen curated package ${plugin.id} payload changed without explicit curated changeset`],
        verifiedVariants,
        missingVariants,
        changedVariants,
        checksumsSha256: probe.checksumsSha256 ?? null,
      };
    }

    return {
      verdict: hasActiveChangeset ? VERDICT.PLAN_BUMP : VERDICT.PLAN_TRANSITIVE_PATCH,
      reasons: hasActiveChangeset
        ? activeChanges.map((c) => `changeset:${c.changeset_id}(${c.bump})`)
        : [`transitive_payload_diff:${changedVariants.join(',')}`],
      verifiedVariants,
      missingVariants,
      changedVariants,
      checksumsSha256: probe.checksumsSha256 ?? null,
    };
  }

  // Static-only mode (no Layer-2 payloadProbe supplied):
  if (plugin.origin === 'curated' && !hasActiveChangeset) {
    return {
      verdict: VERDICT.BLOCK_FROZEN_CURATED_DRIFT,
      reasons: [`Frozen curated package ${plugin.id} inputs changed without explicit curated changeset`],
      verifiedVariants: [],
      missingVariants: [],
      changedVariants: [],
      checksumsSha256: null,
    };
  }
  if (!hasActiveChangeset && node.targetVariants.length > 1) {
    return {
      verdict: VERDICT.PENDING_MATRIX_VERIFY,
      reasons: [`Multi-platform MCP inputs changed for ${plugin.id}; requires 6-platform matrix verification before finalizing reuse or bump`],
      verifiedVariants: [],
      missingVariants: [...node.targetVariants],
      changedVariants: [],
      checksumsSha256: null,
    };
  }
  return {
    verdict: hasActiveChangeset ? VERDICT.PLAN_BUMP : VERDICT.PLAN_TRANSITIVE_PATCH,
    reasons: hasActiveChangeset
      ? activeChanges.map((c) => `changeset:${c.changeset_id}(${c.bump})`)
      : ['input_digest_changed'],
    verifiedVariants: [],
    missingVariants: node.targetVariants.length > 1 ? [...node.targetVariants] : [],
    changedVariants: [],
    checksumsSha256: null,
  };
}

function checkUnchangedInputProbe(plugin, node, basePkg, probe, trustedKeyIds, warnings) {
  if (probe.status === 'corrupted') {
    return {
      plugin_id: plugin.id,
      origin: plugin.origin,
      verdict: VERDICT.BLOCK_CORRUPTED_BASELINE,
      inputChanged: false,
      reasons: [probe.reason || `Corrupted artifact detected for ${plugin.id}`],
      verifiedVariants: probe.verifiedVariants ?? [],
      missingVariants: [],
      changedVariants: probe.changedVariants ?? [],
      checksumsSha256: probe.checksumsSha256 ?? null,
      warnings,
    };
  }
  if (probe.status === 'signer_mismatch' || (probe.signerKeyId && (trustedKeyIds.size === 0 || !trustedKeyIds.has(probe.signerKeyId)))) {
    return {
      plugin_id: plugin.id,
      origin: plugin.origin,
      verdict: VERDICT.BLOCK_SIGNER_MISMATCH,
      inputChanged: false,
      reasons: [probe.reason || `Signer mismatch on unchanged package ${plugin.id}`],
      verifiedVariants: probe.verifiedVariants ?? [],
      missingVariants: [],
      changedVariants: probe.changedVariants ?? [],
      checksumsSha256: probe.checksumsSha256 ?? null,
      warnings,
    };
  }
  if (probe.status === 'immutability_violation') {
    return {
      plugin_id: plugin.id,
      origin: plugin.origin,
      verdict: VERDICT.BLOCK_IMMUTABILITY_VIOLATION,
      inputChanged: false,
      reasons: [probe.reason || `Published payload differs at immutable version ${plugin.id}@${plugin.version}`],
      verifiedVariants: probe.verifiedVariants ?? [],
      missingVariants: [],
      changedVariants: probe.changedVariants ?? [],
      checksumsSha256: probe.checksumsSha256 ?? null,
      warnings,
    };
  }
  if ((probe.changedVariants ?? []).length > 0 || (probe.checksumsSha256 && basePkg.checksums_sha256 && probe.checksumsSha256 !== basePkg.checksums_sha256)) {
    return {
      plugin_id: plugin.id,
      origin: plugin.origin,
      verdict: VERDICT.BLOCK_REBUILD_NOISE,
      inputChanged: false,
      reasons: [
        `Inputs for ${plugin.id} are unchanged, yet forced rebuild produced a different payload; investigate build determinism instead of bumping version`,
      ],
      verifiedVariants: probe.verifiedVariants ?? [],
      missingVariants: [],
      changedVariants: probe.changedVariants ?? ['portable'],
      checksumsSha256: probe.checksumsSha256 ?? null,
      warnings,
    };
  }
  return null;
}

export function detectChanges({
  inventory,
  graph,
  baseline,
  changesets,
  payloadProbe = null,
  forceVerifyUnchanged = false,
  baseVersions = null,
  changedFilesImpact = null,
  mode = 'plan',
}) {
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);
  const baselinePackages = baseline?.packages ?? {};
  const results = new Map();

  for (const plugin of inventory.allPlugins) {
    const node = graph.nodes.get(plugin.id);
    const basePkg = baselinePackages[plugin.id] ?? null;
    const pluginChanges = changesets?.byPlugin?.get(plugin.id) ?? [];
    const activeChanges = pluginChanges.filter((c) => c.bump !== 'none');
    const hasActiveChangeset = activeChanges.length > 0;
    const hasGraduate = activeChanges.some((c) => c.bump === 'graduate');
    const warnings = [];

    if (
      mode === 'pr-precheck'
      && baseVersions
      && basePkg
      && typeof baseVersions[plugin.id] === 'string'
      && baseVersions[plugin.id] !== plugin.version
    ) {
      warnings.push({
        code: 'WARN_MANUAL_VERSION_EDIT',
        plugin_id: plugin.id,
        message: `PR edited formal version of ${plugin.id} (${baseVersions[plugin.id]} -> ${plugin.version}); formal versions are assigned by the unified Release PR`,
      });
    }

    if (!basePkg) {
      const hasInitial = activeChanges.some((c) => c.initial) || plugin.origin === 'official';
      results.set(plugin.id, {
        plugin_id: plugin.id,
        origin: plugin.origin,
        verdict: VERDICT.PLAN_INITIAL,
        inputChanged: true,
        reasons: hasInitial ? ['new_unreleased_plugin'] : ['untracked_plugin_initial'],
        verifiedVariants: [],
        missingVariants: node.targetVariants.length > 1 ? [...node.targetVariants] : [],
        changedVariants: [],
        checksumsSha256: null,
        warnings,
      });
      continue;
    }

    const integrityBlock = checkBaselineIntegrity(plugin.id, basePkg, trustedKeyIds);
    if (integrityBlock) {
      results.set(plugin.id, {
        plugin_id: plugin.id,
        origin: plugin.origin,
        verdict: integrityBlock.verdict,
        inputChanged: false,
        reasons: [integrityBlock.reason],
        verifiedVariants: [],
        missingVariants: [],
        changedVariants: [],
        checksumsSha256: basePkg.checksums_sha256 ?? null,
        warnings,
      });
      continue;
    }

    const hasStoredDigest = Boolean(basePkg.content_digest || basePkg.input_digest);
    const inputChanged = hasStoredDigest
      ? (basePkg.content_digest
        ? node.contentDigest !== basePkg.content_digest
        : node.inputDigest !== basePkg.input_digest)
      : Boolean(changedFilesImpact?.has(plugin.id));
    const missingChangeImpactEvidence = !hasStoredDigest && !changedFilesImpact && !payloadProbe;
    if (missingChangeImpactEvidence && !hasActiveChangeset) {
      if (mode === 'plan') {
        results.set(plugin.id, {
          plugin_id: plugin.id,
          origin: plugin.origin,
          verdict: VERDICT.BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE,
          inputChanged: false,
          reasons: [
            `Baseline for ${plugin.id} lacks historical input_digest/content_digest; formal release planning requires --base-ref <ref>, --changed-files <list>, or Layer-2 payload verification before reusing ${plugin.id}`,
          ],
          verifiedVariants: [],
          missingVariants: [],
          changedVariants: [],
          checksumsSha256: basePkg.checksums_sha256 ?? null,
          warnings,
        });
        continue;
      }
      warnings.push({
        code: 'WARN_BASELINE_MISSING_INPUT_DIGEST',
        plugin_id: plugin.id,
        message: `Baseline for ${plugin.id} lacks input_digest (DSH v1 index only); supply release-state.json, --changed-files, or payload probe for transitive detection`,
      });
    }

    const digestUnknownWithProbe = !hasStoredDigest && !changedFilesImpact && Boolean(payloadProbe);

    if (!inputChanged && !hasActiveChangeset && !digestUnknownWithProbe) {
      if (forceVerifyUnchanged && payloadProbe) {
        const probeBlock = checkUnchangedInputProbe(
          plugin,
          node,
          basePkg,
          payloadProbe(plugin, node, basePkg),
          trustedKeyIds,
          warnings,
        );
        if (probeBlock) {
          results.set(plugin.id, probeBlock);
          continue;
        }
      }

      results.set(plugin.id, {
        plugin_id: plugin.id,
        origin: plugin.origin,
        verdict: VERDICT.REUSE_PUBLISHED,
        inputChanged: false,
        reasons: ['unchanged_inputs_reuse_published'],
        verifiedVariants: [...node.targetVariants],
        missingVariants: [],
        changedVariants: [],
        checksumsSha256: basePkg.checksums_sha256 ?? null,
        warnings,
      });
      continue;
    }

    if (hasStoredDigest && !inputChanged && hasActiveChangeset && !hasGraduate) {
      if (payloadProbe) {
        const probeBlock = checkUnchangedInputProbe(
          plugin,
          node,
          basePkg,
          payloadProbe(plugin, node, basePkg),
          trustedKeyIds,
          warnings,
        );
        if (probeBlock) {
          results.set(plugin.id, probeBlock);
          continue;
        }
      }
      results.set(plugin.id, {
        plugin_id: plugin.id,
        origin: plugin.origin,
        verdict: VERDICT.BLOCK_EMPTY_BUMP,
        inputChanged: false,
        reasons: [`Changeset requests bump for ${plugin.id}, but stored packaged inputs are unchanged from published baseline`],
        verifiedVariants: [...node.targetVariants],
        missingVariants: [],
        changedVariants: [],
        checksumsSha256: basePkg.checksums_sha256 ?? null,
        warnings,
      });
      continue;
    }

    const probe = payloadProbe ? payloadProbe(plugin, node, basePkg) : null;
    const classified = classifyChangedInput({
      plugin,
      node,
      basePkg,
      activeChanges,
      hasActiveChangeset,
      hasGraduate,
      probe,
      trustedKeyIds,
    });
    results.set(plugin.id, {
      plugin_id: plugin.id,
      origin: plugin.origin,
      inputChanged,
      ...classified,
      warnings,
    });
  }

  return results;
}
