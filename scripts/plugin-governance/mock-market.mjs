// Offline in-memory mock GitHub Releases, signed DSH v1 market index,
// Pages deployment, and Release PR store for dry-run and acceptance tests.
// Strictly enforces release immutability (never overwrites existing tags).
import { createHash } from 'node:crypto';
import { isPrerelease } from './semver.mjs';

function sha256(str) {
  return createHash('sha256').update(str).digest('hex');
}

export function formatReleaseTag(pluginId, version) {
  return `plugin-${pluginId}-v${version}`;
}

export function createInMemoryPrClient() {
  let nextNumber = 1;
  const prs = new Map();

  return {
    listAllPrs() {
      return [...prs.values()].sort((a, b) => a.number - b.number);
    },
    listOpenReleasePrs() {
      return [...prs.values()].filter((p) => p.state === 'open').sort((a, b) => a.number - b.number);
    },
    getPr(number) {
      return prs.get(number) ?? null;
    },
    createPr({ branch, base, title, body, plan_id, plan_sha256 }) {
      const pr = {
        number: nextNumber,
        branch,
        base,
        title,
        body,
        plan_id,
        plan_sha256,
        state: 'open',
        comments: [],
      };
      nextNumber += 1;
      prs.set(pr.number, pr);
      return pr;
    },
    closePr(number, comment) {
      const pr = prs.get(number);
      if (!pr) return;
      pr.state = 'closed';
      if (comment) pr.comments.push(comment);
    },
    commentPr(number, comment) {
      const pr = prs.get(number);
      if (pr && comment) pr.comments.push(comment);
    },
  };
}

export function createMockMarketAdapter({
  initialBaseline,
  hasCredentials = true,
  trustedKeyId = initialBaseline?.trusted_publisher_key_id ?? null,
  clientReleases = null,
  trustedClientKeys = null,
  overrideBuildSignerKeyId = null,
  corruptBuiltPluginId = null,
  failPublishAfterN = null,
  failPublishReason = null,
  loseReceiptForPluginId = null,
  partialDraftForPluginId = null,
  failIndexReason = null,
  failDeployReason = null,
  dryRun = false,
} = {}) {
  const liveBaseline = structuredClone(initialBaseline ?? { schema_version: 1, trusted_publisher_key_id: trustedKeyId, packages: {} });
  const releases = new Map();
  const simulatedDryRunReleases = new Map();
  let publishedInCurrentRun = 0;

  // Seed initial immutable releases from initialBaseline
  for (const [pluginId, pkg] of Object.entries(liveBaseline.packages ?? {})) {
    const versions = new Set([
      ...(Array.isArray(pkg.exported_versions) ? pkg.exported_versions : []),
      ...(pkg.latest_stable_version ? [pkg.latest_stable_version] : []),
      ...(pkg.latest_prerelease_version ? [pkg.latest_prerelease_version] : []),
    ]);
    for (const ver of versions) {
      const tag = formatReleaseTag(pluginId, ver);
      const variantDigests = pkg.variant_digests ?? { portable: sha256(`${pluginId}:portable:${pkg.content_digest ?? ver}`) };
      const checksumsSha256 = pkg.checksums_sha256 ?? sha256(JSON.stringify(variantDigests));
      const payloadDigest = sha256(JSON.stringify({ plugin_id: pluginId, version: ver, checksums_sha256: checksumsSha256 }));
      releases.set(tag, {
        tag,
        plugin_id: pluginId,
        version: ver,
        prerelease: isPrerelease(ver),
        signer_key_id: pkg.signer_key_id ?? trustedKeyId,
        checksums_sha256: checksumsSha256,
        variant_digests: variantDigests,
        payload_digest: payloadDigest,
        draft: false,
        missing_assets: [],
        corrupted: pkg.corrupted === true,
      });
    }
  }

  const faults = {
    overrideBuildSignerKeyId,
    corruptBuiltPluginId,
    failPublishAfterN,
    failPublishReason,
    loseReceiptForPluginId,
    partialDraftForPluginId,
    failIndexReason,
    failDeployReason,
  };

  const stats = {
    builds: [],
    publishes: [],
    indexGenerations: 0,
    pagesDeploys: 0,
    lastIndex: null,
  };

  return {
    dryRun,
    trustedKeyId,
    releases,
    stats,
    clearFaults() {
      faults.overrideBuildSignerKeyId = null;
      faults.corruptBuiltPluginId = null;
      faults.failPublishAfterN = null;
      faults.failPublishReason = null;
      faults.loseReceiptForPluginId = null;
      faults.partialDraftForPluginId = null;
      faults.failIndexReason = null;
      faults.failDeployReason = null;
      publishedInCurrentRun = 0;
    },
    setFaults(patch) {
      Object.assign(faults, patch);
      publishedInCurrentRun = 0;
    },
    injectExternalRelease({
      plugin_id,
      version,
      signer_key_id = trustedKeyId,
      checksums_sha256,
      payload_digest,
      variant_digests = null,
      draft = false,
      missing_assets = [],
      corrupted = false,
      content_digest = null,
    }) {
      const tag = formatReleaseTag(plugin_id, version);
      const cs = checksums_sha256 ?? sha256(`external:${plugin_id}:${version}`);
      const pd = payload_digest ?? sha256(JSON.stringify({ plugin_id, version, checksums_sha256: cs }));
      const entry = {
        tag,
        plugin_id,
        version,
        prerelease: isPrerelease(version),
        signer_key_id,
        checksums_sha256: cs,
        variant_digests: variant_digests ?? { portable: cs },
        payload_digest: pd,
        draft: draft === true,
        missing_assets: Array.isArray(missing_assets) ? [...missing_assets] : [],
        corrupted,
      };
      releases.set(tag, entry);
      const prev = liveBaseline.packages[plugin_id] ?? { kind: plugin_id.startsWith('agistack.') ? 'official' : 'curated', exported_versions: [] };
      const pre = isPrerelease(version);
      liveBaseline.packages[plugin_id] = {
        ...prev,
        latest_stable_version: pre ? (prev.latest_stable_version ?? null) : version,
        latest_prerelease_version: pre ? version : (prev.latest_prerelease_version ?? null),
        exported_versions: [...new Set([...(prev.exported_versions ?? []), version])],
        checksums_sha256: cs,
        content_digest: content_digest ?? prev.content_digest ?? null,
        signer_key_id,
        trusted: true,
        corrupted,
      };
      return entry;
    },
    corruptRelease(tag) {
      const rel = releases.get(tag);
      if (rel) {
        rel.corrupted = true;
        const pkg = liveBaseline.packages[rel.plugin_id];
        if (pkg) pkg.corrupted = true;
      }
    },
    hasSigningCredentials() {
      return hasCredentials;
    },
    fetchLiveBaseline() {
      return structuredClone(liveBaseline);
    },
    ...(clientReleases !== null
      ? {
        fetchClientReleases() {
          return {
            releases: structuredClone(clientReleases),
            trustedKeys: structuredClone(trustedClientKeys ?? {}),
          };
        },
      }
      : {}),
    buildAndSign(item, targetVariants) {
      const variantDigests = {};
      for (const target of targetVariants) {
        variantDigests[target] = sha256(`${item.plugin_id}:${item.to_version}:${target}:${item.content_digest}`);
      }
      const checksumsSha256 = sha256(JSON.stringify(variantDigests));
      const payloadDigest = sha256(JSON.stringify({
        plugin_id: item.plugin_id,
        version: item.to_version,
        checksums_sha256: checksumsSha256,
      }));
      const built = {
        plugin_id: item.plugin_id,
        version: item.to_version,
        tag: formatReleaseTag(item.plugin_id, item.to_version),
        prerelease: item.prerelease === true,
        signer_key_id: faults.overrideBuildSignerKeyId ?? trustedKeyId,
        checksums_sha256: checksumsSha256,
        variant_digests: variantDigests,
        payload_digest: payloadDigest,
        corrupted: faults.corruptBuiltPluginId === item.plugin_id,
        variants: [...targetVariants],
      };
      stats.builds.push({ plugin_id: item.plugin_id, version: item.to_version, variants: [...targetVariants] });
      return built;
    },
    verifySignedArtifact(built, trustedKeyIds) {
      if (built.corrupted) {
        return { ok: false, code: 'BLOCK_CORRUPTED_ARTIFACT', message: `Built archive for ${built.plugin_id}@${built.version} failed integrity verification` };
      }
      if (!built.signer_key_id || trustedKeyIds.size === 0 || !trustedKeyIds.has(built.signer_key_id)) {
        return { ok: false, code: 'BLOCK_SIGNER_MISMATCH', message: `Built archive signer '${String(built.signer_key_id)}' is untrusted` };
      }
      return { ok: true };
    },
    getExistingRelease(tag) {
      const found = releases.get(tag);
      return found ? structuredClone(found) : null;
    },
    verifyReusedRelease(item, _livePkg, trustedKeyIds) {
      const tag = formatReleaseTag(item.plugin_id, item.to_version);
      const existing = releases.get(tag);
      if (!existing) {
        return { ok: false, code: 'BLOCK_MISSING_REUSED_RELEASE', message: `Reused release '${tag}' does not exist in market` };
      }
      if (existing.draft === true || (Array.isArray(existing.missing_assets) && existing.missing_assets.length > 0)) {
        return { ok: false, code: 'BLOCK_INCOMPLETE_RELEASE', message: `Reused release '${tag}' is an incomplete draft or missing assets` };
      }
      if (existing.corrupted) {
        return { ok: false, code: 'BLOCK_CORRUPTED_BASELINE', message: `Reused release '${tag}' failed archive checksum verification` };
      }
      if (!existing.signer_key_id || trustedKeyIds.size === 0 || !trustedKeyIds.has(existing.signer_key_id)) {
        return { ok: false, code: 'BLOCK_SIGNER_MISMATCH', message: `Reused release '${tag}' signer '${String(existing.signer_key_id)}' is untrusted` };
      }
      return { ok: true, release: structuredClone(existing) };
    },
    publishRelease(built) {
      if (faults.failPublishAfterN !== null && publishedInCurrentRun >= faults.failPublishAfterN) {
        const reason = faults.failPublishReason ?? { message: 'Simulated transient network error', retryable: true };
        const err = new Error(reason.message);
        err.retryable = reason.retryable === true;
        err.cancelled = reason.cancelled === true;
        throw err;
      }
      if (releases.has(built.tag) || (dryRun && simulatedDryRunReleases.has(built.tag))) {
        const err = new Error(`Refusing to overwrite immutable release '${built.tag}'`);
        err.code = 'BLOCK_IMMUTABILITY_VIOLATION';
        throw err;
      }
      if (faults.partialDraftForPluginId === built.plugin_id) {
        const draftRecord = {
          tag: built.tag,
          plugin_id: built.plugin_id,
          version: built.version,
          prerelease: built.prerelease,
          signer_key_id: built.signer_key_id,
          checksums_sha256: built.checksums_sha256,
          variant_digests: built.variant_digests,
          payload_digest: built.payload_digest,
          draft: true,
          missing_assets: ['CHECKSUMS.sha256'],
          corrupted: false,
        };
        if (dryRun) simulatedDryRunReleases.set(built.tag, draftRecord);
        else releases.set(built.tag, draftRecord);
        faults.partialDraftForPluginId = null;
        const err = new Error(`Network reset mid-upload leaving partial draft for ${built.tag}`);
        err.retryable = true;
        throw err;
      }

      publishedInCurrentRun += 1;
      stats.publishes.push({ tag: built.tag, plugin_id: built.plugin_id, version: built.version, dryRun });
      const record = {
        tag: built.tag,
        plugin_id: built.plugin_id,
        version: built.version,
        prerelease: built.prerelease,
        signer_key_id: built.signer_key_id,
        checksums_sha256: built.checksums_sha256,
        variant_digests: built.variant_digests,
        payload_digest: built.payload_digest,
        draft: false,
        missing_assets: [],
        corrupted: false,
      };
      if (dryRun) {
        simulatedDryRunReleases.set(built.tag, record);
        return { tag: built.tag, dry_run: true };
      }

      releases.set(built.tag, record);

      const prev = liveBaseline.packages[built.plugin_id] ?? { kind: built.plugin_id.startsWith('agistack.') ? 'official' : 'curated', exported_versions: [] };
      const pre = isPrerelease(built.version);
      liveBaseline.packages[built.plugin_id] = {
        ...prev,
        latest_stable_version: pre ? (prev.latest_stable_version ?? null) : built.version,
        latest_prerelease_version: pre ? built.version : (prev.latest_prerelease_version ?? null),
        exported_versions: [...new Set([...(prev.exported_versions ?? []), built.version])],
        checksums_sha256: built.checksums_sha256,
        variant_digests: built.variant_digests,
        signer_key_id: built.signer_key_id,
        trusted: true,
        corrupted: false,
      };

      if (faults.loseReceiptForPluginId === built.plugin_id) {
        faults.loseReceiptForPluginId = null;
        const err = new Error(`ECONNRESET after remote commit for ${built.tag} (receipt lost)`);
        err.retryable = true;
        throw err;
      }

      return { tag: built.tag, dry_run: false };
    },
    generateAndVerifyIndex({ plan, trustedKeyIds }) {
      if (faults.failIndexReason) {
        const msg = typeof faults.failIndexReason === 'string'
          ? faults.failIndexReason
          : faults.failIndexReason.message;
        const err = new Error(msg);
        err.retryable = typeof faults.failIndexReason === 'object' && faults.failIndexReason.retryable === true;
        err.code = (typeof faults.failIndexReason === 'object' && faults.failIndexReason.code) || 'BLOCK_INDEX_VERIFY_FAILED';
        throw err;
      }
      if (!trustedKeyId || !trustedKeyIds.has(trustedKeyId)) {
        const err = new Error('Market index signing key is not in current trusted-publishers.json');
        err.code = 'BLOCK_SIGNER_MISMATCH';
        throw err;
      }
      const effectiveReleases = dryRun
        ? new Map([...releases.entries(), ...simulatedDryRunReleases.entries()])
        : releases;
      const packagesById = new Map();
      for (const rel of effectiveReleases.values()) {
        if (rel.draft === true || (Array.isArray(rel.missing_assets) && rel.missing_assets.length > 0)) {
          const err = new Error(`Incomplete draft or partial-asset release '${rel.tag}' cannot be indexed`);
          err.code = 'BLOCK_INCOMPLETE_RELEASE';
          throw err;
        }
        if (rel.corrupted) {
          const err = new Error(`Corrupted release '${rel.tag}' cannot be indexed`);
          err.code = 'BLOCK_CORRUPTED_BASELINE';
          throw err;
        }
        if (!packagesById.has(rel.plugin_id)) packagesById.set(rel.plugin_id, []);
        packagesById.get(rel.plugin_id).push({
          version: rel.version,
          prerelease: rel.prerelease,
          signer_key_id: rel.signer_key_id,
          sha256: rel.checksums_sha256,
        });
      }
      for (const item of plan.items ?? []) {
        if (item.action !== 'publish' && item.action !== 'reuse') continue;
        const versions = packagesById.get(item.plugin_id) ?? [];
        if (!versions.some((v) => v.version === item.to_version)) {
          const err = new Error(`Generated market index is missing expected ${item.plugin_id}@${item.to_version}`);
          err.code = 'BLOCK_INDEX_VERIFY_FAILED';
          throw err;
        }
      }
      const indexDoc = {
        version: 1,
        title: 'AGI Stack Official Market',
        plan_id: plan.plan_id,
        packages: [...packagesById.entries()]
          .sort(([a], [b]) => a.localeCompare(b))
          .map(([id, versions]) => ({ id, versions })),
      };
      const indexSha256 = sha256(JSON.stringify(indexDoc));
      stats.indexGenerations += 1;
      stats.lastIndex = indexDoc;
      return { index: indexDoc, index_sha256: indexSha256 };
    },
    deployPages({ index }) {
      if (faults.failDeployReason) {
        const err = new Error(faults.failDeployReason.message);
        err.retryable = faults.failDeployReason.retryable === true;
        throw err;
      }
      stats.pagesDeploys += 1;
      return { deployed: !dryRun, dry_run: dryRun, index_sha256: index.index_sha256 };
    },
  };
}
