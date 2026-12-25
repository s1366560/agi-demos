// Atomic transactional version synchronizer for unified Release PR creation
// and post-publish market/release-state.json updates.
// Updates agistack-plugin.toml, backend/Cargo.toml, ui/package.json, Cargo.lock,
// optional consumer dependency version_range overrides, removes consumed changesets,
// and writes market/release-plan.json with full rollback on any I/O failure.
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { isPrerelease, satisfiesRange } from './semver.mjs';
import { computePlanSha256 } from './version-planner.mjs';

function replaceTopLevelTomlVersion(content, nextVersion, relPath) {
  const lines = content.split(/\r?\n/);
  let replaced = false;
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (trimmed.startsWith('[')) break;
    if (/^version\s*=\s*"[^"]*"/.test(trimmed)) {
      lines[i] = lines[i].replace(/^(\s*version\s*=\s*)"[^"]*"/, `$1"${nextVersion}"`);
      replaced = true;
      break;
    }
  }
  if (!replaced) throw new Error(`Could not locate top-level version field in ${relPath}`);
  return lines.join('\n');
}

function replaceCargoPackageVersion(content, nextVersion, relPath) {
  const lines = content.split(/\r?\n/);
  let inPackage = false;
  let replaced = false;
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (trimmed.startsWith('[')) {
      inPackage = trimmed === '[package]';
      continue;
    }
    if (inPackage && /^version\s*=\s*"[^"]*"/.test(trimmed)) {
      lines[i] = lines[i].replace(/^(\s*version\s*=\s*)"[^"]*"/, `$1"${nextVersion}"`);
      replaced = true;
      break;
    }
  }
  if (!replaced) throw new Error(`Could not locate [package].version in ${relPath}`);
  return lines.join('\n');
}

function replacePackageJsonVersion(content, nextVersion, relPath) {
  const parsed = JSON.parse(content);
  if (typeof parsed.version !== 'string') {
    throw new Error(`Missing string version field in ${relPath}`);
  }
  const re = /("version"\s*:\s*)"[^"]*"/;
  if (!re.test(content)) {
    throw new Error(`Could not locate version property in ${relPath}`);
  }
  return content.replace(re, `$1"${nextVersion}"`);
}

function updateCargoLockVersions(content, updatesByPkgName) {
  if (updatesByPkgName.size === 0) return content;
  const parts = content.split(/(?=^\[\[package\]\]\s*$)/m);
  const effectiveUpdates = new Map();
  for (const [pkgName, info] of updatesByPkgName.entries()) {
    effectiveUpdates.set(pkgName, {
      toVersion: info.toVersion,
      oldVersions: new Set(info.fromVersion ? [info.fromVersion] : []),
    });
  }
  for (const block of parts) {
    if (!block.startsWith('[[package]]')) continue;
    const nameMatch = /^name\s*=\s*"([^"]+)"/m.exec(block);
    if (!nameMatch || /^source\s*=/m.test(block)) continue;
    const entry = effectiveUpdates.get(nameMatch[1]);
    if (!entry) continue;
    const verMatch = /^version\s*=\s*"([^"]+)"/m.exec(block);
    if (verMatch) entry.oldVersions.add(verMatch[1]);
  }
  const nextParts = parts.map((block) => {
    if (!block.startsWith('[[package]]')) return block;
    const nameMatch = /^name\s*=\s*"([^"]+)"/m.exec(block);
    if (!nameMatch) return block;
    const pkgName = nameMatch[1];
    const hasSource = /^source\s*=/m.test(block);
    let out = block;
    if (!hasSource && effectiveUpdates.has(pkgName)) {
      const { toVersion } = effectiveUpdates.get(pkgName);
      out = out.replace(/^version\s*=\s*"[^"]*"/m, `version = "${toVersion}"`);
    }
    for (const [depPkg, { oldVersions, toVersion }] of effectiveUpdates.entries()) {
      for (const oldVer of oldVersions) {
        if (oldVer && oldVer !== toVersion) {
          const escaped = depPkg.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
          const re = new RegExp(`"${escaped}\\s+${oldVer.replace(/\./g, '\\.')}"`, 'g');
          out = out.replace(re, `"${depPkg} ${toVersion}"`);
        }
      }
    }
    return out;
  });
  return nextParts.join('');
}

function updateCuratedCatalogVersion(content, pluginId, nextVersion, relPath) {
  const escapedId = pluginId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const entryRe = new RegExp(`(id:\\s*"${escapedId}"\\.into\\(\\)[\\s\\S]*?version:\\s*")([^"]+)("\\.into\\(\\))`);
  if (!entryRe.test(content)) {
    throw new Error(`Could not locate curated entry '${pluginId}' in ${relPath}`);
  }
  let out = content.replace(entryRe, `$1${nextVersion}$3`);
  const manifestRe = new RegExp(`("id"\\s*:\\s*"${escapedId}"[\\s\\S]{0,200}?"version"\\s*:\\s*")([^"]+)(")`);
  if (manifestRe.test(out)) {
    out = out.replace(manifestRe, `$1${nextVersion}$3`);
  }
  return out;
}

function stageTransaction({
  repoRoot,
  plan,
  inventory,
  planPath,
  syncReleaseState = false,
  releaseStatePath = 'market/release-state.json',
}) {
  const freshInventory = loadWorkspaceInventory(repoRoot);
  const currentGraph = resolvePluginGraph(repoRoot, freshInventory);
  const planItemIds = new Set(plan.items.map((item) => item.plugin_id));
  for (const plugin of freshInventory.allPlugins) {
    if (!planItemIds.has(plugin.id)) {
      throw new Error(`Stale plan: workspace plugin '${plugin.id}' is missing from release plan (replan required)`);
    }
  }
  for (const item of plan.items) {
    const node = currentGraph.nodes.get(item.plugin_id);
    if (!node) {
      throw new Error(`Stale plan: planned plugin '${item.plugin_id}' no longer exists in workspace (replan required)`);
    }
    if (node.contentDigest !== item.content_digest) {
      throw new Error(
        `Stale plan: workspace content_digest for '${item.plugin_id}' drifted since plan generation (replan required)`,
      );
    }
  }

  const writes = new Map();
  const deletes = new Set();
  const cargoLockUpdates = new Map();
  const plannedVersions = new Map(plan.items.map((item) => [item.plugin_id, item.to_version]));
  const activeInventory = freshInventory ?? inventory;

  const readCurrent = (rel) => {
    if (writes.has(rel)) return writes.get(rel);
    return readFileSync(path.join(repoRoot, rel), 'utf8');
  };

  for (const item of plan.items) {
    const isReconcilableDeferred = item.action === 'deferred_waiting_for_client'
      && item.from_version !== null
      && item.to_version !== null;
    if (item.action !== 'publish' && item.action !== 'reuse' && !isReconcilableDeferred) continue;
    const plugin = activeInventory.byId.get(item.plugin_id);
    if (!plugin) throw new Error(`Plan references unknown workspace plugin '${item.plugin_id}'`);

    if (plugin.origin === 'curated') {
      const catalogRel = 'crates/plugins/src/builtin_catalog.rs';
      const versionOk = (plugin.exportedVersions ?? [plugin.version]).includes(item.to_version);
      const parityOk = (plugin.versionParityErrors?.length ?? 0) === 0;
      if (item.action === 'publish' || !versionOk || !parityOk) {
        const targetVer = item.action === 'publish' || !versionOk ? item.to_version : plugin.version;
        const prevCatalog = readCurrent(catalogRel);
        const updated = updateCuratedCatalogVersion(prevCatalog, plugin.id, targetVer, catalogRel);
        if (item.action === 'publish' || updated !== prevCatalog) {
          writes.set(catalogRel, updated);
        }
      }
      continue;
    }

    const manifestRel = `${plugin.dir}/agistack-plugin.toml`;
    const prevManifest = readCurrent(manifestRel);
    const nextManifest = replaceTopLevelTomlVersion(prevManifest, item.to_version, manifestRel);
    if (item.action === 'publish' || nextManifest !== prevManifest) {
      writes.set(manifestRel, nextManifest);
    }

    const backendCargoRel = `${plugin.dir}/backend/Cargo.toml`;
    if (existsSync(path.join(repoRoot, backendCargoRel))) {
      const prevCargo = readCurrent(backendCargoRel);
      const nextCargo = replaceCargoPackageVersion(prevCargo, item.to_version, backendCargoRel);
      if (item.action === 'publish' || nextCargo !== prevCargo) {
        writes.set(backendCargoRel, nextCargo);
      }
      if (plugin.backendPackageName) {
        cargoLockUpdates.set(plugin.backendPackageName, {
          fromVersion: plugin.backendVersion ?? plugin.version,
          toVersion: item.to_version,
        });
      }
    }

    const uiPkgRel = `${plugin.dir}/ui/package.json`;
    if (existsSync(path.join(repoRoot, uiPkgRel))) {
      const prevUi = readCurrent(uiPkgRel);
      const nextUi = replacePackageJsonVersion(prevUi, item.to_version, uiPkgRel);
      if (item.action === 'publish' || nextUi !== prevUi) {
        writes.set(uiPkgRel, nextUi);
      }
    }
  }

  // Re-verify every cross-plugin dependency range against planned target versions before writing
  const deferredIds = new Set(
    plan.items.filter((item) => item.action === 'deferred_waiting_for_client').map((item) => item.plugin_id),
  );
  for (const plugin of activeInventory.officialPlugins) {
    if (deferredIds.has(plugin.id)) continue;
    for (const dep of plugin.dependencies) {
      const range = dep.version_range;
      if (!range) continue;
      const targetVer = plannedVersions.get(dep.target);
      if (targetVer && !satisfiesRange(targetVer, range)) {
        throw new Error(
          `Transaction rejected: ${plugin.id} requires ${dep.target} '${range}', incompatible with ${targetVer}`,
        );
      }
    }
  }

  const lockRel = 'Cargo.lock';
  if (cargoLockUpdates.size > 0 && existsSync(path.join(repoRoot, lockRel))) {
    const prevLock = readCurrent(lockRel);
    const nextLock = updateCargoLockVersions(prevLock, cargoLockUpdates);
    if (nextLock !== prevLock) writes.set(lockRel, nextLock);
  }

  const changesetsDir = '.changesets';
  const expectedChangesetFiles = new Set();
  for (const cs of plan.consumed_changesets ?? []) {
    if (typeof cs?.file !== 'string' || typeof cs?.sha256 !== 'string') {
      throw new Error('Stale or malformed plan: consumed_changesets entry missing file or sha256');
    }
    const abs = path.resolve(repoRoot, cs.file);
    const csRoot = path.resolve(repoRoot, changesetsDir);
    if (!abs.startsWith(`${csRoot}${path.sep}`)) {
      throw new Error(`Refusing to delete changeset path outside ${changesetsDir}: '${cs.file}'`);
    }
    if (!existsSync(abs)) {
      throw new Error(`Stale plan: consumed changeset '${cs.file}' is missing from workspace`);
    }
    const actualSha = createHash('sha256').update(readFileSync(abs, 'utf8')).digest('hex');
    if (actualSha !== cs.sha256) {
      throw new Error(
        `Stale plan: consumed changeset '${cs.file}' was modified since plan generation (sha256 mismatch)`,
      );
    }
    expectedChangesetFiles.add(cs.file);
    deletes.add(cs.file);
  }

  const deferredChangesetFiles = new Set();
  for (const cs of plan.deferred_changesets ?? []) {
    if (typeof cs?.file !== 'string' || typeof cs?.sha256 !== 'string') {
      throw new Error('Stale or malformed plan: deferred_changesets entry missing file or sha256');
    }
    const abs = path.resolve(repoRoot, cs.file);
    const csRoot = path.resolve(repoRoot, changesetsDir);
    if (!abs.startsWith(`${csRoot}${path.sep}`)) {
      throw new Error(`Invalid deferred changeset path outside ${changesetsDir}: '${cs.file}'`);
    }
    if (!existsSync(abs)) {
      throw new Error(`Stale plan: deferred changeset '${cs.file}' is missing from workspace`);
    }
    const actualSha = createHash('sha256').update(readFileSync(abs, 'utf8')).digest('hex');
    if (actualSha !== cs.sha256) {
      throw new Error(
        `Stale plan: deferred changeset '${cs.file}' was modified since plan generation (sha256 mismatch)`,
      );
    }
    deferredChangesetFiles.add(cs.file);
  }

  const csDirAbs = path.join(repoRoot, changesetsDir);
  if (existsSync(csDirAbs)) {
    const onDisk = readdirSync(csDirAbs, { withFileTypes: true })
      .filter((d) => d.isFile() && d.name.endsWith('.json'))
      .map((d) => `${changesetsDir}/${d.name}`)
      .sort();
    const unconsumed = onDisk.filter((rel) => !expectedChangesetFiles.has(rel) && !deferredChangesetFiles.has(rel));
    if (unconsumed.length > 0) {
      throw new Error(`Stale plan: unconsumed changeset(s) present on disk: ${unconsumed.join(', ')}`);
    }
  }

  const planDoc = {
    schema_version: 1,
    mode: 'plan',
    status: 'READY',
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    base_source_sha: plan.base_source_sha ?? null,
    consumed_changesets: plan.consumed_changesets ?? [],
    ...(Array.isArray(plan.deferred_changesets) && plan.deferred_changesets.length > 0
      ? { deferred_changesets: plan.deferred_changesets }
      : {}),
    summary: plan.summary,
    items: plan.items,
    blockers: [],
    warnings: plan.warnings ?? [],
  };
  writes.set(planPath, `${JSON.stringify(planDoc, null, 2)}\n`);

  if (syncReleaseState) {
    const absStatePath = path.join(repoRoot, releaseStatePath);
    const prevState = existsSync(absStatePath) ? JSON.parse(readCurrent(releaseStatePath)) : null;
    const trustedSigner = prevState?.trusted_publisher_key_id ?? activeInventory.trustedPublisherKeyIds[0] ?? null;
    const publishedMap = new Map();
    for (const item of plan.items) {
      if (item.action === 'publish') {
        publishedMap.set(item.plugin_id, {
          version: item.to_version,
          signer_key_id: trustedSigner,
          checksums_sha256: item.expected_checksums_sha256 ?? null,
          variant_digests: null,
        });
      }
    }
    const nextState = buildUpdatedReleaseState({
      prevState,
      plan: planDoc,
      inventory: activeInventory,
      graph: currentGraph,
      publishedMap,
    });
    writes.set(releaseStatePath, `${JSON.stringify(nextState, null, 2)}\n`);
  }

  return { writes, deletes };
}

export function applyReleasePlanTransaction({
  repoRoot,
  plan,
  inventory,
  planPath = 'market/release-plan.json',
  syncReleaseState = false,
  releaseStatePath = 'market/release-state.json',
  dryRun = false,
  fsOps = null,
}) {
  if (!plan || plan.status !== 'READY') {
    throw new Error(`Cannot apply release transaction: plan status must be 'READY' (got '${String(plan?.status)}')`);
  }
  const expectedSha = computePlanSha256(plan);
  if (expectedSha !== plan.plan_sha256) {
    throw new Error('Cannot apply release transaction: plan_sha256 does not match canonical plan payload');
  }

  const root = path.resolve(repoRoot);
  const { writes, deletes } = stageTransaction({
    repoRoot: root,
    plan,
    inventory,
    planPath,
    syncReleaseState,
    releaseStatePath,
  });
  const plannedWrites = [...writes.keys()].sort();
  const plannedDeletes = [...deletes].sort();

  if (dryRun) {
    return {
      dry_run: true,
      plan_id: plan.plan_id,
      plan_sha256: plan.plan_sha256,
      planned_writes: plannedWrites,
      planned_deletes: plannedDeletes,
    };
  }

  const ops = {
    writeFileSync: fsOps?.writeFileSync ?? writeFileSync,
    renameSync: fsOps?.renameSync ?? renameSync,
    unlinkSync: fsOps?.unlinkSync ?? unlinkSync,
    mkdirSync: fsOps?.mkdirSync ?? mkdirSync,
  };

  // Snapshot original files before mutating anything so rollback restores exact byte state
  const backup = new Map();
  for (const rel of new Set([...plannedWrites, ...plannedDeletes])) {
    const abs = path.join(root, rel);
    backup.set(rel, existsSync(abs) ? readFileSync(abs) : null);
  }

  const nonce = `${process.pid}.${randomBytes(4).toString('hex')}`;
  const createdTempFiles = [];

  try {
    for (const rel of plannedWrites) {
      const abs = path.join(root, rel);
      ops.mkdirSync(path.dirname(abs), { recursive: true });
      const tmp = `${abs}.tx.${nonce}.tmp`;
      createdTempFiles.push(tmp);
      ops.writeFileSync(tmp, writes.get(rel), 'utf8');
      ops.renameSync(tmp, abs);
    }
    for (const rel of plannedDeletes) {
      const abs = path.join(root, rel);
      if (existsSync(abs)) ops.unlinkSync(abs);
    }
  } catch (err) {
    for (const tmp of createdTempFiles) {
      if (existsSync(tmp)) {
        try { unlinkSync(tmp); } catch { /* best-effort cleanup */ }
      }
    }
    for (const [rel, orig] of backup.entries()) {
      const abs = path.join(root, rel);
      if (orig === null) {
        if (existsSync(abs)) {
          try { unlinkSync(abs); } catch { /* best-effort cleanup */ }
        }
      } else {
        mkdirSync(path.dirname(abs), { recursive: true });
        writeFileSync(abs, orig);
      }
    }
    throw err;
  }

  return {
    dry_run: false,
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    planned_writes: plannedWrites,
    planned_deletes: plannedDeletes,
  };
}

export function buildUpdatedReleaseState({
  prevState,
  plan,
  inventory,
  graph,
  publishedMap,
}) {
  const packages = {};
  const prevPackages = prevState?.packages ?? {};
  const planItemsById = new Map((plan?.items ?? []).map((item) => [item.plugin_id, item]));
  const trustedSigner = inventory.trustedPublisherKeyIds[0] ?? prevState?.trusted_publisher_key_id ?? null;

  for (const plugin of inventory.allPlugins) {
    const node = graph.nodes.get(plugin.id);
    const prev = prevPackages[plugin.id] ?? null;
    const pub = publishedMap.get(plugin.id) ?? null;
    const planItem = planItemsById.get(plugin.id) ?? null;

    if (pub) {
      const pre = isPrerelease(pub.version);
      const prevExported = Array.isArray(prev?.exported_versions) ? prev.exported_versions : [];
      const exported = [...new Set([...prevExported, pub.version])];
      packages[plugin.id] = {
        kind: plugin.origin,
        latest_stable_version: pre ? (prev?.latest_stable_version ?? null) : pub.version,
        latest_prerelease_version: pre ? pub.version : (prev?.latest_prerelease_version ?? null),
        exported_versions: exported,
        schema_version: plugin.schemaVersion,
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
        checksums_sha256: pub.checksums_sha256 ?? null,
        variant_digests: pub.variant_digests ?? null,
        signer_key_id: pub.signer_key_id ?? trustedSigner,
        trusted: true,
        corrupted: false,
        release_tag: `${plugin.id}@${pub.version}`,
        ...(plugin.contractFingerprint ? { contract_fingerprint: plugin.contractFingerprint } : {}),
        ...(plugin.serviceContracts && Object.keys(plugin.serviceContracts).length > 0
          ? { service_contracts: { ...plugin.serviceContracts } }
          : {}),
        ...(plugin.hostApiRange ? { host_api: plugin.hostApiRange } : {}),
        ...(Array.isArray(plugin.requiredCapabilities) && plugin.requiredCapabilities.length > 0
          ? { required_capabilities: [...plugin.requiredCapabilities] }
          : {}),
      };
    } else if (prev && planItem?.action === 'deferred_waiting_for_client') {
      // Preserve the previously published baseline verbatim for deferred plugins so
      // their unpublished workspace changes are never recorded as published.
      packages[plugin.id] = structuredClone(prev);
    } else if (prev) {
      packages[plugin.id] = {
        ...prev,
        input_digest: node.inputDigest,
        content_digest: node.contentDigest,
      };
    }
  }

  return {
    schema_version: 1,
    last_release_source_sha: plan.base_source_sha ?? prevState?.last_release_source_sha ?? null,
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    trusted_publisher_key_id: trustedSigner,
    packages,
  };
}
