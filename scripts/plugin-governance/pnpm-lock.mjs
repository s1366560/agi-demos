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
      section = pair ? pair[0] : null;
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
      } else if (indent === 8 && curImporter && curImporterGroup && curImporterDep) {
        const pair = splitYamlPair(trimmed);
        if (pair && pair[0] === 'version') {
          const groupMap = importers.get(curImporter)[curImporterGroup];
          if (groupMap) groupMap.set(curImporterDep, unquoteYamlKey(pair[1]));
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

  return { importers, packages, snapshots };
}

function resolveSnapshotKey(snapshots, depName, depVer) {
  if (snapshots.has(depVer)) return depVer;
  const combined = `${depName}@${depVer}`;
  if (snapshots.has(combined)) return combined;
  if (/^(?:@[a-z0-9._-]+\/)?[a-z0-9._-]+@/.test(depVer)) return depVer;
  return combined;
}

export function resolveUiLockSubgraph(
  pnpmLock,
  pluginUiDir,
  { externalModules = [], bundlerDir = 'packages/plugin-bundler' } = {},
) {
  if (!pnpmLock) return [];
  const externalSet = new Set(externalModules);
  const visitedImporters = new Set();
  const visitedSnapshots = new Set();
  const collected = new Map();
  const snapQueue = [];

  const enqueueDep = (fromImporterDir, depName, depVer, rootEdges) => {
    if (isExternalModule(depName, externalSet)) return;
    if (depVer.startsWith('link:')) {
      const targetDir = path.posix.normalize(path.posix.join(fromImporterDir, depVer.slice(5)));
      rootEdges.push(`${depName}->link:${targetDir}`);
      walkImporter(targetDir, { includeBundlerDev: false });
      return;
    }
    const childSnap = resolveSnapshotKey(pnpmLock.snapshots, depName, depVer);
    rootEdges.push(`${depName}->${canonicalizeSnapshotKey(childSnap, externalSet)}`);
    snapQueue.push(childSnap);
  };

  function walkImporter(importerDir, { includeBundlerDev }) {
    const norm = path.posix.normalize(importerDir);
    if (visitedImporters.has(norm)) return;
    visitedImporters.add(norm);
    const imp = pnpmLock.importers.get(norm);
    if (!imp) return;
    const rootEdges = [];
    for (const [depName, depVer] of imp.dependencies.entries()) {
      enqueueDep(norm, depName, depVer, rootEdges);
    }
    for (const [depName, depVer] of imp.optionalDependencies.entries()) {
      enqueueDep(norm, depName, depVer, rootEdges);
    }
    if (includeBundlerDev && imp.devDependencies.has('vite')) {
      enqueueDep(norm, 'vite', imp.devDependencies.get('vite'), rootEdges);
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

  walkImporter(pluginUiDir, { includeBundlerDev: false });
  if (bundlerDir && pnpmLock.importers.has(bundlerDir)) {
    walkImporter(bundlerDir, { includeBundlerDev: true });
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
    const snap = pnpmLock.snapshots.get(snapKey) ?? pnpmLock.snapshots.get(baseKey);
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

  return [...collected.values()].sort((a, b) => a.id.localeCompare(b.id));
}
