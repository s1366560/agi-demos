// Zero-dependency pnpm-lock.yaml (v9) parser extracting per-UI-plugin resolved
// non-external npm dependency graphs (nodes, integrity, and resolved edges) for
// deterministic Layer-1 input digests.
import path from 'node:path';

function unquoteYamlKey(raw) {
  const s = raw.trim();
  if ((s.startsWith("'") && s.endsWith("'")) || (s.startsWith('"') && s.endsWith('"'))) {
    return s.slice(1, -1);
  }
  return s;
}

function splitYamlPair(trimmed) {
  if (trimmed.startsWith("'") || trimmed.startsWith('"')) {
    const q = trimmed[0];
    const end = trimmed.indexOf(q, 1);
    if (end > 0) {
      const colon = trimmed.indexOf(':', end + 1);
      if (colon > 0) {
        return [trimmed.slice(1, end), trimmed.slice(colon + 1).trim()];
      }
    }
  }
  const colon = trimmed.indexOf(':');
  if (colon <= 0) return null;
  return [unquoteYamlKey(trimmed.slice(0, colon)), trimmed.slice(colon + 1).trim()];
}

function stripPeerSuffix(versionOrKey) {
  const idx = versionOrKey.indexOf('(');
  return idx >= 0 ? versionOrKey.slice(0, idx) : versionOrKey;
}

function splitPackageKey(basePkgKey) {
  const at = basePkgKey.lastIndexOf('@');
  if (at <= 0) return { name: basePkgKey, version: '' };
  return { name: basePkgKey.slice(0, at), version: basePkgKey.slice(at + 1) };
}

function isExternalModule(pkgName, externalSet) {
  if (externalSet.has(pkgName)) return true;
  for (const ext of externalSet) {
    if (pkgName.startsWith(`${ext}/`)) return true;
  }
  return false;
}

// Strip only externalized peer groups (e.g. `(react@19.3.1)`) while preserving
// non-external peer disambiguators so snapshot identities stay exact.
function canonicalizeSnapshotKey(snapKey, externalSet) {
  const firstParen = snapKey.indexOf('(');
  if (firstParen < 0) return snapKey;
  const base = snapKey.slice(0, firstParen);
  const rest = snapKey.slice(firstParen);
  const keptPeers = [];

  let depth = 0;
  let start = -1;
  for (let i = 0; i < rest.length; i += 1) {
    if (rest[i] === '(') {
      if (depth === 0) start = i + 1;
      depth += 1;
    } else if (rest[i] === ')') {
      depth -= 1;
      if (depth === 0 && start >= 0) {
        const inner = rest.slice(start, i);
        const peerBase = stripPeerSuffix(inner);
        const { name } = splitPackageKey(peerBase);
        if (!isExternalModule(name, externalSet)) {
          keptPeers.push(`(${canonicalizeSnapshotKey(inner, externalSet)})`);
        }
        start = -1;
      }
    }
  }

  return `${base}${keptPeers.sort().join('')}`;
}

export function parsePnpmLock(text) {
  const importers = new Map();
  const packages = new Map();
  const snapshots = new Map();
  let lockfileVersion = null;
  let hasParseError = false;

  let section = null;
  let curImporter = null;
  let curImporterGroup = null;
  let curImporterDep = null;
  let curPackageKey = null;
  let inPkgResolution = false;
  let curSnapKey = null;
  let curSnapGroup = null;

  for (const rawLine of text.split(/\r?\n/)) {
    if (!rawLine || rawLine.trim() === '' || rawLine.trimStart().startsWith('#')) continue;
    const indent = rawLine.length - rawLine.trimStart().length;
    const trimmed = rawLine.trim();

    if (indent === 0) {
      const pair = splitYamlPair(trimmed);
      if (!pair) {
        hasParseError = true;
        section = null;
        continue;
      }
      section = pair[0];
      if (section === 'lockfileVersion' && pair[1]) {
        lockfileVersion = unquoteYamlKey(pair[1]);
      }
      curImporter = null;
      curImporterGroup = null;
      curImporterDep = null;
      curPackageKey = null;
      inPkgResolution = false;
      curSnapKey = null;
      curSnapGroup = null;
      continue;
    }

    if (section === 'importers') {
      if (indent === 2) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curImporter = pair[0];
        curImporterGroup = null;
        curImporterDep = null;
        if (!importers.has(curImporter)) {
          importers.set(curImporter, {
            dependencies: new Map(),
            devDependencies: new Map(),
            optionalDependencies: new Map(),
            declaredDependencies: new Set(),
            declaredDevDependencies: new Set(),
            declaredOptionalDependencies: new Set(),
          });
        }
      } else if (indent === 4 && curImporter) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curImporterGroup = pair[0];
        curImporterDep = null;
      } else if (indent === 6 && curImporter && curImporterGroup) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curImporterDep = pair[0];
        const impEntry = importers.get(curImporter);
        if (curImporterGroup === 'dependencies') impEntry.declaredDependencies.add(curImporterDep);
        else if (curImporterGroup === 'devDependencies') impEntry.declaredDevDependencies.add(curImporterDep);
        else if (curImporterGroup === 'optionalDependencies') impEntry.declaredOptionalDependencies.add(curImporterDep);
      } else if (indent === 8 && curImporter && curImporterGroup && curImporterDep) {
        const pair = splitYamlPair(trimmed);
        if (pair && pair[0] === 'version') {
          const resolvedVer = unquoteYamlKey(pair[1]);
          const groupMap = importers.get(curImporter)[curImporterGroup];
          if (groupMap && resolvedVer) groupMap.set(curImporterDep, resolvedVer);
        }
      }
      continue;
    }

    if (section === 'packages') {
      if (indent === 2) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curPackageKey = pair[0];
        inPkgResolution = false;
        if (!packages.has(curPackageKey)) packages.set(curPackageKey, { resolution: '' });
      } else if (indent === 4 && curPackageKey) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        if (pair[0] === 'resolution') {
          if (pair[1]) {
            packages.get(curPackageKey).resolution = pair[1];
            inPkgResolution = false;
          } else {
            inPkgResolution = true;
          }
        } else {
          inPkgResolution = false;
        }
      } else if (indent >= 6 && curPackageKey && inPkgResolution) {
        const entry = packages.get(curPackageKey);
        entry.resolution = entry.resolution ? `${entry.resolution};${trimmed}` : trimmed;
      }
      continue;
    }

    if (section === 'snapshots') {
      if (indent === 2) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curSnapKey = pair[0];
        curSnapGroup = null;
        if (!snapshots.has(curSnapKey)) {
          snapshots.set(curSnapKey, { dependencies: new Map(), optionalDependencies: new Map() });
        }
      } else if (indent === 4 && curSnapKey) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        curSnapGroup = pair[0];
      } else if (indent === 6 && curSnapKey && (curSnapGroup === 'dependencies' || curSnapGroup === 'optionalDependencies')) {
        const pair = splitYamlPair(trimmed);
        if (!pair) continue;
        snapshots.get(curSnapKey)[curSnapGroup].set(pair[0], unquoteYamlKey(pair[1]));
      }
    }
  }

  return { lockfileVersion, hasParseError, importers, packages, snapshots };
}

function resolveSnapshotKey(snapshots, depName, depVer) {
  if (snapshots.has(depVer)) return depVer;
  const combined = `${depName}@${depVer}`;
  if (snapshots.has(combined)) return combined;
  if (/^(?:@[a-z0-9._-]+\/)?[a-z0-9._-]+@/.test(depVer)) return depVer;
  return combined;
}

export function resolveUiLockSubgraphDetailed(
  pnpmLock,
  pluginUiDir,
  { externalModules = [], bundlerDir = 'packages/plugin-bundler', requireBundlerImporter = false } = {},
) {
  if (
    !pnpmLock
    || pnpmLock.hasParseError
    || !pnpmLock.lockfileVersion
    || pnpmLock.importers.size === 0
    || pnpmLock.packages.size === 0
    || pnpmLock.snapshots.size === 0
  ) {
    return { entries: [], complete: false, missingReasons: ['invalid_or_incomplete_pnpm_lock'] };
  }

  const externalSet = new Set(externalModules);
  const visitedImporters = new Set();
  const visitedSnapshots = new Set();
  const collected = new Map();
  const snapQueue = [];
  const missingReasons = [];

  const enqueueDep = (fromImporterDir, depName, depVer, rootEdges) => {
    if (isExternalModule(depName, externalSet)) return;
    if (depVer.startsWith('link:')) {
      const targetDir = path.posix.normalize(path.posix.join(fromImporterDir, depVer.slice(5)));
      rootEdges.push(`${depName}->link:${targetDir}`);
      walkImporter(targetDir, { includeBundlerDev: false, required: true });
      return;
    }
    const childSnap = resolveSnapshotKey(pnpmLock.snapshots, depName, depVer);
    rootEdges.push(`${depName}->${canonicalizeSnapshotKey(childSnap, externalSet)}`);
    snapQueue.push(childSnap);
  };

  function walkImporter(importerDir, { includeBundlerDev, required = false }) {
    const norm = path.posix.normalize(importerDir);
    if (visitedImporters.has(norm)) return;
    visitedImporters.add(norm);
    const imp = pnpmLock.importers.get(norm);
    if (!imp) {
      if (required) missingReasons.push(`missing_importer:${norm}`);
      return;
    }
    const rootEdges = [];
    for (const depName of imp.declaredDependencies ?? []) {
      if (!isExternalModule(depName, externalSet) && !imp.dependencies.has(depName)) {
        missingReasons.push(`missing_importer_dep_version:${norm}:${depName}`);
      }
    }
    for (const depName of imp.declaredOptionalDependencies ?? []) {
      if (!isExternalModule(depName, externalSet) && !imp.optionalDependencies.has(depName)) {
        missingReasons.push(`missing_importer_opt_dep_version:${norm}:${depName}`);
      }
    }
    for (const [depName, depVer] of imp.dependencies.entries()) {
      enqueueDep(norm, depName, depVer, rootEdges);
    }
    for (const [depName, depVer] of imp.optionalDependencies.entries()) {
      enqueueDep(norm, depName, depVer, rootEdges);
    }
    if (includeBundlerDev) {
      if (imp.devDependencies.has('vite')) {
        enqueueDep(norm, 'vite', imp.devDependencies.get('vite'), rootEdges);
      } else if (required || imp.declaredDevDependencies?.has('vite')) {
        missingReasons.push(`missing_bundler_vite:${norm}`);
      }
    }
    if (rootEdges.length > 0) {
      const importerKey = `importer:${norm}`;
      collected.set(importerKey, {
        id: importerKey,
        name: importerKey,
        version: 'workspace',
        resolution: null,
        dependencies: [...new Set(rootEdges)].sort(),
      });
    }
  }

  walkImporter(pluginUiDir, { includeBundlerDev: false, required: true });
  if (bundlerDir && (requireBundlerImporter || pnpmLock.importers.has(bundlerDir))) {
    walkImporter(bundlerDir, { includeBundlerDev: true, required: requireBundlerImporter });
  }

  while (snapQueue.length > 0) {
    const snapKey = snapQueue.pop();
    if (!snapKey || visitedSnapshots.has(snapKey)) continue;
    visitedSnapshots.add(snapKey);

    const baseKey = stripPeerSuffix(snapKey);
    const { name, version } = splitPackageKey(baseKey);
    if (isExternalModule(name, externalSet)) continue;

    const canonicalId = canonicalizeSnapshotKey(snapKey, externalSet);
    const pkgMeta = pnpmLock.packages.get(baseKey);
    const resolution = pkgMeta?.resolution ?? null;
    if (!pkgMeta || !resolution) {
      missingReasons.push(`missing_package_resolution:${baseKey}`);
    }
    const snap = pnpmLock.snapshots.get(snapKey) ?? pnpmLock.snapshots.get(baseKey);
    if (!snap) {
      missingReasons.push(`missing_snapshot:${snapKey}`);
    }
    const edges = [];

    if (snap) {
      for (const [childName, childVer] of snap.dependencies.entries()) {
        if (isExternalModule(childName, externalSet)) continue;
        const childSnap = resolveSnapshotKey(pnpmLock.snapshots, childName, childVer);
        edges.push(`${childName}->${canonicalizeSnapshotKey(childSnap, externalSet)}`);
        snapQueue.push(childSnap);
      }
      for (const [childName, childVer] of snap.optionalDependencies.entries()) {
        if (isExternalModule(childName, externalSet)) continue;
        const childSnap = resolveSnapshotKey(pnpmLock.snapshots, childName, childVer);
        edges.push(`opt:${childName}->${canonicalizeSnapshotKey(childSnap, externalSet)}`);
        snapQueue.push(childSnap);
      }
    }

    const sortedEdges = [...new Set(edges)].sort();
    const existing = collected.get(canonicalId);
    if (!existing) {
      collected.set(canonicalId, {
        id: canonicalId,
        name,
        version,
        resolution,
        dependencies: sortedEdges,
      });
    } else if (sortedEdges.length > 0) {
      existing.dependencies = [...new Set([...existing.dependencies, ...sortedEdges])].sort();
    }
  }

  const entries = [...collected.values()].sort((a, b) => a.id.localeCompare(b.id));
  return {
    entries,
    complete: missingReasons.length === 0,
    missingReasons: [...new Set(missingReasons)].sort(),
  };
}

export function resolveUiLockSubgraph(pnpmLock, pluginUiDir, options = {}) {
  return resolveUiLockSubgraphDetailed(pnpmLock, pluginUiDir, options).entries;
}
