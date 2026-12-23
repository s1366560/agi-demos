// Atomic transactional version synchronizer for unified Release PR creation
// and post-publish market/release-state.json updates.
// Updates agistack-plugin.toml, backend/Cargo.toml, ui/package.json, Cargo.lock,
// optional consumer dependency version_range overrides, removes consumed changesets,
// and writes market/release-plan.json with full rollback on any I/O failure.
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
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

function updateDependencyRangeInManifest(content, targetId, nextRange, relPath) {
  const lines = content.split(/\r?\n/);
  let inDep = false;
  let matchedBlock = false;
  let updated = false;
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (trimmed.startsWith('[')) {
      inDep = trimmed === '[[dependencies]]';
      matchedBlock = false;
      continue;
    }
    if (!inDep) continue;
    const targetMatch = /^(?:target|id)\s*=\s*"([^"]*)"/.exec(trimmed);
    if (targetMatch) {
      matchedBlock = targetMatch[1] === targetId;
      continue;
    }
    if (matchedBlock && /^version_range\s*=\s*"[^"]*"/.test(trimmed)) {
      lines[i] = lines[i].replace(/^(\s*version_range\s*=\s*)"[^"]*"/, `$1"${nextRange}"`);
      updated = true;
      break;
    }
  }
  if (!updated) {
    throw new Error(`Could not update version_range for dependency '${targetId}' in ${relPath}`);
  }
  return lines.join('\n');
}

function updateCargoLockVersions(content, updatesByPkgName) {
  if (updatesByPkgName.size === 0) return content;
  const parts = content.split(/(?=^\[\[package\]\]\s*$)/m);
  const nextParts = parts.map((block) => {
    if (!block.startsWith('[[package]]')) return block;
    const nameMatch = /^name\s*=\s*"([^"]+)"/m.exec(block);
    if (!nameMatch) return block;
    const pkgName = nameMatch[1];
    const hasSource = /^source\s*=/m.test(block);
    let out = block;
    if (!hasSource && updatesByPkgName.has(pkgName)) {
      const { toVersion } = updatesByPkgName.get(pkgName);
      out = out.replace(/^version\s*=\s*"[^"]*"/m, `version = "${toVersion}"`);
    }
    for (const [depPkg, { fromVersion, toVersion }] of updatesByPkgName.entries()) {
      if (fromVersion && fromVersion !== toVersion) {
        const escaped = depPkg.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        const re = new RegExp(`"${escaped}\\s+${fromVersion.replace(/\./g, '\\.')}"`, 'g');
        out = out.replace(re, `"${depPkg} ${toVersion}"`);
      }
    }
    return out;
  });
  return nextParts.join('');
}

function updateCuratedCatalogVersion(content, pluginId, nextVersion, relPath) {
  const escapedId = pluginId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`(id:\\s*"${escapedId}"\\.into\\(\\)[\\s\\S]*?version:\\s*")([^"]+)("\\.into\\(\\))`);
  if (!re.test(content)) {
    throw new Error(`Could not locate curated entry '${pluginId}' in ${relPath}`);
  }
  return content.replace(re, `$1${nextVersion}$3`);
}

function stageTransaction({ repoRoot, plan, inventory, planPath, dependencyRangeUpdates }) {
  const writes = new Map();
  const deletes = new Set();
  const cargoLockUpdates = new Map();
  const plannedVersions = new Map(plan.items.map((item) => [item.plugin_id, item.to_version]));

  const readCurrent = (rel) => {
    if (writes.has(rel)) return writes.get(rel);
    return readFileSync(path.join(repoRoot, rel), 'utf8');
  };

  for (const item of plan.items) {
    if (item.action !== 'publish') continue;
    const plugin = inventory.byId.get(item.plugin_id);
    if (!plugin) throw new Error(`Plan references unknown workspace plugin '${item.plugin_id}'`);

    if (plugin.origin === 'curated') {
      const catalogRel = 'crates/plugins/src/builtin_catalog.rs';
      const updated = updateCuratedCatalogVersion(readCurrent(catalogRel), plugin.id, item.to_version, catalogRel);
      writes.set(catalogRel, updated);
      continue;
    }

    const manifestRel = `${plugin.dir}/agistack-plugin.toml`;
    writes.set(manifestRel, replaceTopLevelTomlVersion(readCurrent(manifestRel), item.to_version, manifestRel));

    const backendCargoRel = `${plugin.dir}/backend/Cargo.toml`;
    if (existsSync(path.join(repoRoot, backendCargoRel))) {
      writes.set(backendCargoRel, replaceCargoPackageVersion(readCurrent(backendCargoRel), item.to_version, backendCargoRel));
      if (plugin.backendPackageName) {
        cargoLockUpdates.set(plugin.backendPackageName, {
          fromVersion: plugin.backendVersion ?? plugin.version,
          toVersion: item.to_version,
        });
      }
    }

    const uiPkgRel = `${plugin.dir}/ui/package.json`;
    if (existsSync(path.join(repoRoot, uiPkgRel))) {
      writes.set(uiPkgRel, replacePackageJsonVersion(readCurrent(uiPkgRel), item.to_version, uiPkgRel));
    }
  }

  // Optional consumer dependency version_range sync inside the same transaction
  const effectiveRanges = new Map();
  for (const upd of dependencyRangeUpdates ?? []) {
    const plugin = inventory.byId.get(upd.plugin_id);
    if (!plugin || plugin.origin !== 'official') {
      throw new Error(`Invalid dependencyRangeUpdates plugin '${upd.plugin_id}'`);
    }
    const manifestRel = `${plugin.dir}/agistack-plugin.toml`;
    writes.set(
      manifestRel,
      updateDependencyRangeInManifest(readCurrent(manifestRel), upd.target, upd.version_range, manifestRel),
    );
    effectiveRanges.set(`${upd.plugin_id}->${upd.target}`, upd.version_range);
  }

  // Re-verify every cross-plugin dependency range against planned target versions before writing
  for (const plugin of inventory.officialPlugins) {
    for (const dep of plugin.dependencies) {
      const range = effectiveRanges.get(`${plugin.id}->${dep.target}`) ?? dep.version_range;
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

  for (const cs of plan.consumed_changesets ?? []) {
    if (existsSync(path.join(repoRoot, cs.file))) deletes.add(cs.file);
  }

  const planDoc = {
    schema_version: 1,
    mode: 'plan',
    status: 'READY',
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    base_source_sha: plan.base_source_sha ?? null,
    consumed_changesets: plan.consumed_changesets ?? [],
    summary: plan.summary,
    items: plan.items,
    blockers: [],
    warnings: plan.warnings ?? [],
  };
  writes.set(planPath, `${JSON.stringify(planDoc, null, 2)}\n`);

  return { writes, deletes };
}

export function applyReleasePlanTransaction({
  repoRoot,
  plan,
  inventory,
  planPath = 'market/release-plan.json',
  dependencyRangeUpdates = null,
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
    dependencyRangeUpdates,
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
  const trustedSigner = inventory.trustedPublisherKeyIds[0] ?? prevState?.trusted_publisher_key_id ?? null;

  for (const plugin of inventory.allPlugins) {
    const node = graph.nodes.get(plugin.id);
    const prev = prevPackages[plugin.id] ?? null;
    const pub = publishedMap.get(plugin.id) ?? null;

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
      };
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
    plan_id: plan.plan_id,
    plan_sha256: plan.plan_sha256,
    trusted_publisher_key_id: trustedSigner,
    packages,
  };
}
