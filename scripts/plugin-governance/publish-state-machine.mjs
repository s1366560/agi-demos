// Serial, recoverable, all-or-nothing publish state machine:
//   IDLE -> PREFLIGHT -> BUILD_PLANNED -> VERIFY_ALL -> PUBLISH_RELEASES
//        -> INDEX_AND_VERIFY -> DEPLOY_PAGES -> COMPLETED
//        (with terminal FAILED_BLOCKED and resumable FAILED_RETRYABLE states).
// Never overwrites existing releases, never skips --same-payload-as, and never
// weakens signature or trust-policy verification.
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { findReadyClientRelease } from './client-readiness.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { buildUpdatedReleaseState } from './tx-sync.mjs';

export const PUBLISH_STATE = Object.freeze({
  IDLE: 'IDLE',
  PREFLIGHT: 'PREFLIGHT',
  CHECK_CLIENT_READINESS: 'CHECK_CLIENT_READINESS',
  BUILD_PLANNED: 'BUILD_PLANNED',
  VERIFY_ALL: 'VERIFY_ALL',
  PUBLISH_RELEASES: 'PUBLISH_RELEASES',
  INDEX_AND_VERIFY: 'INDEX_AND_VERIFY',
  DEPLOY_PAGES: 'DEPLOY_PAGES',
  COMPLETED: 'COMPLETED',
  FAILED_BLOCKED: 'FAILED_BLOCKED',
  FAILED_RETRYABLE: 'FAILED_RETRYABLE',
});

function verifyExistingReleaseForIdempotentReuse(existing, built, trustedKeyIds) {
  if (existing.draft === true) {
    return {
      ok: false,
      code: 'BLOCK_INCOMPLETE_RELEASE',
      message: `Existing release '${built.tag}' is an unpublished draft; refusing to treat as published or advance market index`,
    };
  }
  if (Array.isArray(existing.missing_assets) && existing.missing_assets.length > 0) {
    return {
      ok: false,
      code: 'BLOCK_INCOMPLETE_RELEASE',
      message: `Existing release '${built.tag}' is missing required assets: ${existing.missing_assets.join(', ')}`,
    };
  }
  if (Array.isArray(built.variants) && built.variants.length > 0 && existing.variant_digests) {
    const missingVariants = built.variants.filter((v) => !existing.variant_digests[v]);
    if (missingVariants.length > 0) {
      return {
        ok: false,
        code: 'BLOCK_INCOMPLETE_RELEASE',
        message: `Existing release '${built.tag}' is missing platform variant(s): ${missingVariants.join(', ')}`,
      };
    }
  }
  if (existing.corrupted) {
    return {
      ok: false,
      code: 'BLOCK_CORRUPTED_BASELINE',
      message: `Existing release '${built.tag}' is corrupted or failed integrity checks`,
    };
  }
  if (!existing.signer_key_id || !trustedKeyIds.has(existing.signer_key_id)) {
    return {
      ok: false,
      code: 'BLOCK_SIGNER_MISMATCH',
      message: `Existing release '${built.tag}' signer '${String(existing.signer_key_id)}' is untrusted`,
    };
  }
  const samePayload = existing.payload_digest === built.payload_digest
    && existing.checksums_sha256 === built.checksums_sha256;
  if (!samePayload) {
    return {
      ok: false,
      code: 'BLOCK_IMMUTABILITY_VIOLATION',
      message: `Existing release '${built.tag}' has different payload than candidate build (--same-payload-as rejected)`,
    };
  }
  return { ok: true };
}

export function runPublishStateMachine({
  repoRoot,
  planPath = 'market/release-plan.json',
  adapter,
  maxTransientRetries = 1,
}) {
  if (!adapter) throw new Error('runPublishStateMachine requires a market/release adapter');
  const root = path.resolve(repoRoot);
  const transitions = [PUBLISH_STATE.IDLE];
  const published = [];
  const skippedIdempotent = [];
  const reused = [];
  const blockers = [];
  let plan = null;
  let state = PUBLISH_STATE.IDLE;
  let errorMessage = null;

  const transition = (next) => {
    state = next;
    transitions.push(next);
  };

  const makeReceipt = (extra = {}) => ({
    schema_version: 1,
    state,
    dry_run: adapter.dryRun === true,
    plan_id: plan?.plan_id ?? null,
    plan_sha256: plan?.plan_sha256 ?? null,
    transitions,
    published,
    skipped_idempotent: skippedIdempotent,
    reused,
    blockers,
    error: errorMessage,
    ...extra,
  });

  const handleAdapterError = (err, pluginId, fallbackCode) => {
    errorMessage = err instanceof Error ? err.message : String(err);
    if (err?.retryable || err?.cancelled) {
      transition(PUBLISH_STATE.FAILED_RETRYABLE);
    } else {
      blockers.push({ code: err?.code ?? fallbackCode, plugin_id: pluginId, message: errorMessage });
      transition(PUBLISH_STATE.FAILED_BLOCKED);
    }
    return makeReceipt();
  };

  // 1) PREFLIGHT
  transition(PUBLISH_STATE.PREFLIGHT);
  if (!adapter.hasSigningCredentials()) {
    blockers.push({
      code: 'BLOCK_MISSING_SIGNING_CREDENTIALS',
      plugin_id: '*',
      message: 'Signing credentials are unavailable; publish workflow refuses to proceed',
    });
    transition(PUBLISH_STATE.FAILED_BLOCKED);
    return makeReceipt();
  }

  let liveBaseline;
  try {
    liveBaseline = adapter.fetchLiveBaseline();
  } catch (err) {
    errorMessage = err instanceof Error ? err.message : String(err);
    transition(err?.retryable ? PUBLISH_STATE.FAILED_RETRYABLE : PUBLISH_STATE.FAILED_BLOCKED);
    return makeReceipt();
  }

  const verify = verifyReleasePlan({
    repoRoot: root,
    planPath,
    liveBaseline,
    allowAlreadyPublishedSameVersion: true,
  });
  if (!verify.valid) {
    blockers.push(...verify.issues);
    transition(PUBLISH_STATE.FAILED_BLOCKED);
    return makeReceipt();
  }

  plan = JSON.parse(readFileSync(path.resolve(root, planPath), 'utf8'));
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const trustedKeyIds = new Set(inventory.trustedPublisherKeyIds ?? []);

  const publishItems = plan.items
    .filter((item) => item.action === 'publish')
    .sort((a, b) => a.plugin_id.localeCompare(b.plugin_id));
  const reuseItems = plan.items
    .filter((item) => item.action === 'reuse' || (item.action === 'deferred_waiting_for_client' && item.from_version !== null))
    .sort((a, b) => a.plugin_id.localeCompare(b.plugin_id));

  // 1.5) Authoritative contract & runtime-feature audit + CHECK_CLIENT_READINESS
  // Re-audit every official publish item against liveBaseline so a crafted plan
  // omitting requires_client_first cannot bypass Client-First readiness checks.
  const policyPath = path.join(repoRoot, 'market/host-compatibility.json');
  const hostCompatibilityPolicy = existsSync(policyPath)
    ? JSON.parse(readFileSync(policyPath, 'utf8'))
    : null;
  const auditedClientFirstIds = new Set();
  const auditByPlugin = new Map();
  for (const item of publishItems) {
    const plugin = inventory.byId.get(item.plugin_id);
    if (!plugin || plugin.origin !== 'official' || !plugin.manifest) continue;
    const livePkg = liveBaseline?.packages?.[item.plugin_id] ?? null;
    const audit = auditPluginContractChange({
      manifest: plugin.manifest,
      baselinePackage: livePkg,
      hostCompatibilityPolicy,
      targetVersion: item.to_version ?? plugin.version,
    });
    auditByPlugin.set(item.plugin_id, audit);
    if (audit.blocked) {
      blockers.push({ code: audit.code, plugin_id: item.plugin_id, message: audit.message });
      continue;
    }
    if (audit.requiresClientFirst) {
      auditedClientFirstIds.add(item.plugin_id);
    }
  }
  if (blockers.length > 0) {
    transition(PUBLISH_STATE.FAILED_BLOCKED);
    return makeReceipt();
  }

  const clientFirstItems = publishItems.filter(
    (item) => item.requires_client_first === true || auditedClientFirstIds.has(item.plugin_id),
  );
  if (clientFirstItems.length > 0) {
    transition(PUBLISH_STATE.CHECK_CLIENT_READINESS);
    if (typeof adapter.fetchClientReleases !== 'function') {
      blockers.push({
        code: 'BLOCK_CLIENT_NOT_RELEASED',
        plugin_id: '*',
        message: 'Plan requires Client-First readiness verification, but adapter provides no live client release feed',
      });
      transition(PUBLISH_STATE.FAILED_BLOCKED);
      return makeReceipt();
    }
    let clientFeed;
    try {
      clientFeed = adapter.fetchClientReleases();
    } catch (err) {
      return handleAdapterError(err, '*', 'BLOCK_CLIENT_NOT_RELEASED');
    }
    const releases = Array.isArray(clientFeed?.releases) ? clientFeed.releases : [];
    const trustedClientKeys = clientFeed?.trustedKeys ?? {};
    for (const item of clientFirstItems) {
      const plugin = inventory.byId.get(item.plugin_id);
      const audit = auditByPlugin.get(item.plugin_id) ?? null;
      // Derive authoritative readiness requirements directly from verified workspace inventory + policy.
      const check = findReadyClientRelease({
        clientReleases: releases,
        trustedKeys: trustedClientKeys,
        requiredChannel: item.prerelease ? 'beta' : 'stable',
        requiredContracts: audit?.requiredContracts ?? plugin?.serviceContracts ?? item.required_service_contracts ?? {},
        requiredServiceFingerprints: audit?.serviceFingerprints ?? plugin?.serviceFingerprints ?? {},
        requiredHostApi: audit?.hostApi ?? plugin?.hostApiRange ?? item.host_api_range ?? null,
        requiredSchemaVersion: audit?.schemaVersion ?? plugin?.schemaVersion ?? item.schema_version ?? null,
        requiredCapabilities: audit?.requiredCapabilities ?? plugin?.requiredCapabilities ?? item.required_capabilities ?? [],
        minHostVersion: audit?.minHostVersion ?? item.min_host_version ?? null,
        minClientVersion: audit?.minClientVersion ?? item.min_client_version ?? null,
      });
      if (!check.ready) {
        blockers.push({
          code: check.failures[0].code,
          plugin_id: item.plugin_id,
          message: check.failures[0].message,
        });
      }
    }
    if (blockers.length > 0) {
      transition(PUBLISH_STATE.FAILED_BLOCKED);
      return makeReceipt();
    }
  }

  // 2) BUILD_PLANNED — strictly build only `action === 'publish'` items
  transition(PUBLISH_STATE.BUILD_PLANNED);

  const builtEntries = [];
  for (const item of publishItems) {
    const node = graph.nodes.get(item.plugin_id);
    try {
      const built = adapter.buildAndSign(item, node.targetVariants);
      builtEntries.push({ item, built, alreadyPublishedIdempotent: false });
    } catch (err) {
      errorMessage = err instanceof Error ? err.message : String(err);
      if (err?.retryable || err?.cancelled) {
        transition(PUBLISH_STATE.FAILED_RETRYABLE);
      } else {
        blockers.push({ code: err?.code ?? 'BLOCK_BUILD_FAILED', plugin_id: item.plugin_id, message: errorMessage });
        transition(PUBLISH_STATE.FAILED_BLOCKED);
      }
      return makeReceipt();
    }
  }

  // 3) VERIFY_ALL — All-or-Nothing barrier BEFORE any external publishRelease write
  transition(PUBLISH_STATE.VERIFY_ALL);
  for (const entry of builtEntries) {
    let sigCheck;
    try {
      sigCheck = adapter.verifySignedArtifact(entry.built, trustedKeyIds);
    } catch (err) {
      return handleAdapterError(err, entry.item.plugin_id, 'BLOCK_VERIFY_FAILED');
    }
    if (!sigCheck.ok) {
      blockers.push({
        code: sigCheck.code ?? 'BLOCK_SIGNER_MISMATCH',
        plugin_id: entry.item.plugin_id,
        message: sigCheck.message,
      });
      continue;
    }

    let existing;
    try {
      existing = adapter.getExistingRelease(entry.built.tag);
    } catch (err) {
      return handleAdapterError(err, entry.item.plugin_id, 'BLOCK_VERIFY_FAILED');
    }
    if (existing) {
      const check = verifyExistingReleaseForIdempotentReuse(existing, entry.built, trustedKeyIds);
      if (check.ok) {
        entry.alreadyPublishedIdempotent = true;
        entry.existingRelease = existing;
      } else {
        blockers.push({
          code: check.code,
          plugin_id: entry.item.plugin_id,
          message: check.message,
        });
      }
    }
  }

  for (const item of reuseItems) {
    const livePkg = liveBaseline?.packages?.[item.plugin_id] ?? null;
    let reuseCheck;
    try {
      reuseCheck = adapter.verifyReusedRelease(item, livePkg, trustedKeyIds);
    } catch (err) {
      return handleAdapterError(err, item.plugin_id, 'BLOCK_VERIFY_FAILED');
    }
    if (!reuseCheck.ok) {
      blockers.push({
        code: reuseCheck.code ?? 'BLOCK_CORRUPTED_BASELINE',
        plugin_id: item.plugin_id,
        message: reuseCheck.message,
      });
    } else {
      reused.push({
        plugin_id: item.plugin_id,
        version: item.to_version,
        signer_key_id: reuseCheck.release?.signer_key_id ?? livePkg?.signer_key_id ?? null,
        checksums_sha256: reuseCheck.release?.checksums_sha256 ?? livePkg?.checksums_sha256 ?? null,
      });
    }
  }

  if (blockers.length > 0) {
    transition(PUBLISH_STATE.FAILED_BLOCKED);
    return makeReceipt();
  }

  // 4) PUBLISH_RELEASES — idempotent per-package publish with safe resume
  transition(PUBLISH_STATE.PUBLISH_RELEASES);
  const publishedMap = new Map();

  for (const entry of builtEntries) {
    const { built } = entry;
    if (entry.alreadyPublishedIdempotent) {
      const actual = entry.existingRelease;
      skippedIdempotent.push({
        plugin_id: built.plugin_id,
        version: built.version,
        tag: built.tag,
        signer_key_id: actual?.signer_key_id ?? built.signer_key_id,
        status: 'IDEMPOTENT_ALREADY_PUBLISHED',
      });
      publishedMap.set(built.plugin_id, {
        version: built.version,
        signer_key_id: actual?.signer_key_id ?? built.signer_key_id,
        checksums_sha256: actual?.checksums_sha256 ?? built.checksums_sha256,
        variant_digests: actual?.variant_digests ?? built.variant_digests,
      });
      continue;
    }

    let attempt = 0;
    let done = false;
    while (!done) {
      if (attempt > 0) {
        // Idempotent read-back before retrying in case previous write committed remotely before losing receipt
        let readBack;
        try {
          readBack = adapter.getExistingRelease(built.tag);
        } catch (err) {
          return handleAdapterError(err, built.plugin_id, 'BLOCK_VERIFY_FAILED');
        }
        if (readBack) {
          const check = verifyExistingReleaseForIdempotentReuse(readBack, built, trustedKeyIds);
          if (check.ok) {
            skippedIdempotent.push({
              plugin_id: built.plugin_id,
              version: built.version,
              tag: built.tag,
              signer_key_id: readBack.signer_key_id ?? built.signer_key_id,
              status: 'IDEMPOTENT_READBACK_AFTER_LOST_RECEIPT',
            });
            publishedMap.set(built.plugin_id, {
              version: built.version,
              signer_key_id: readBack.signer_key_id ?? built.signer_key_id,
              checksums_sha256: readBack.checksums_sha256 ?? built.checksums_sha256,
              variant_digests: readBack.variant_digests ?? built.variant_digests,
            });
            done = true;
            break;
          }
          blockers.push({
            code: check.code,
            plugin_id: built.plugin_id,
            message: check.message,
          });
          transition(PUBLISH_STATE.FAILED_BLOCKED);
          return makeReceipt();
        }
      }
      try {
        adapter.publishRelease(built);
        published.push({
          plugin_id: built.plugin_id,
          version: built.version,
          tag: built.tag,
          prerelease: built.prerelease,
          checksums_sha256: built.checksums_sha256,
          variants: built.variants,
        });
        publishedMap.set(built.plugin_id, {
          version: built.version,
          signer_key_id: built.signer_key_id,
          checksums_sha256: built.checksums_sha256,
          variant_digests: built.variant_digests,
        });
        done = true;
      } catch (err) {
        const retryable = err?.retryable === true && err?.cancelled !== true;
        if (retryable && attempt < maxTransientRetries) {
          attempt += 1;
          continue;
        }
        errorMessage = err instanceof Error ? err.message : String(err);
        if (err?.retryable || err?.cancelled) {
          transition(PUBLISH_STATE.FAILED_RETRYABLE);
        } else {
          blockers.push({
            code: err?.code ?? 'BLOCK_PUBLISH_FAILED',
            plugin_id: built.plugin_id,
            message: errorMessage,
          });
          transition(PUBLISH_STATE.FAILED_BLOCKED);
        }
        return makeReceipt();
      }
    }
  }

  // 5) INDEX_AND_VERIFY
  transition(PUBLISH_STATE.INDEX_AND_VERIFY);
  let indexResult;
  try {
    indexResult = adapter.generateAndVerifyIndex({ plan, trustedKeyIds });
  } catch (err) {
    errorMessage = err instanceof Error ? err.message : String(err);
    if (err?.retryable || err?.cancelled) {
      transition(PUBLISH_STATE.FAILED_RETRYABLE);
    } else {
      blockers.push({ code: err?.code ?? 'BLOCK_INDEX_VERIFY_FAILED', plugin_id: '*', message: errorMessage });
      transition(PUBLISH_STATE.FAILED_BLOCKED);
    }
    return makeReceipt();
  }

  // 6) DEPLOY_PAGES
  transition(PUBLISH_STATE.DEPLOY_PAGES);
  let deployResult;
  try {
    deployResult = adapter.deployPages({ plan, index: indexResult });
  } catch (err) {
    errorMessage = err instanceof Error ? err.message : String(err);
    if (err?.retryable || err?.cancelled) {
      transition(PUBLISH_STATE.FAILED_RETRYABLE);
    } else {
      blockers.push({ code: err?.code ?? 'BLOCK_PAGES_DEPLOY_FAILED', plugin_id: '*', message: errorMessage });
      transition(PUBLISH_STATE.FAILED_BLOCKED);
    }
    return makeReceipt();
  }

  // 7) COMPLETED
  transition(PUBLISH_STATE.COMPLETED);
  const updatedReleaseState = buildUpdatedReleaseState({
    prevState: liveBaseline,
    plan,
    inventory,
    graph,
    publishedMap,
  });

  return makeReceipt({
    index_sha256: indexResult.index_sha256,
    deploy: deployResult,
    updated_release_state: updatedReleaseState,
  });
}
