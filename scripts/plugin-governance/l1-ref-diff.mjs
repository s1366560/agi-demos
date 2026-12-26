// Exact (baseRef, HEAD) Layer-1 ref-diff helpers for Cargo.lock, pnpm-lock.yaml,
// mixed Rust/TS contract directories, and strict fail-closed type-only TS contracts.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { parsePnpmLock } from './pnpm-lock.mjs';
import {
  isProvenUnreachableWasmBackendRsFile,
  resolveWasmModuleBackendReachabilityAtCommit,
} from './rust-wasm-reachability.mjs';
import { parseCargoLock } from './toml.mjs';
import {
  isStrictTypeOnlyContractPackage,
  isStrictTypeOnlyTsSource,
} from './ts-type-only.mjs';

const PLUGIN_CONTRACTS_DIR_RE = /^plugins\/[^/]+\/contracts$/;
const COMMIT_OID_RE = /^[a-f0-9]{40}$/i;

function matchesPrefixOrFile(filePosix, prefixOrFile) {
  return filePosix === prefixOrFile || filePosix.startsWith(`${prefixOrFile}/`);
}

export function buildCargoLockIndexFromText(text) {
  const lock = parseCargoLock(text);
  const byName = new Map();
  let allPackagesValid = true;
  for (const pkg of lock.packages) {
    if (typeof pkg.name !== 'string' || !pkg.name || typeof pkg.version !== 'string' || !pkg.version) {
      allPackagesValid = false;
      continue;
    }
    if (!byName.has(pkg.name)) byName.set(pkg.name, []);
    byName.get(pkg.name).push(pkg);
  }
  const valid = allPackagesValid && lock.version !== null && lock.version !== undefined && lock.packages.length > 0;
  return { byName, packageCount: lock.packages.length, version: lock.version, valid };
}

export function isPnpmLockCompleteHeader(parsed) {
  return Boolean(
    parsed
    && !parsed.hasParseError
    && parsed.lockfileVersion
    && parsed.importers.size > 0
    && parsed.packages.size > 0
    && parsed.snapshots.size > 0,
  );
}

export function resolveExternalLockSubgraphDetailed(
  lockIndex,
  workspaceCrateNames,
  externalRoots,
  activeWorkspaceCrates = [],
) {
  if (!lockIndex || !lockIndex.valid) {
    return { entries: [], complete: false, missingReasons: ['invalid_or_missing_cargo_lock'] };
  }
  const externalRootSet = new Set(externalRoots);
  const seen = new Set();
  const stack = [];
  const entries = [];
  const seededNames = new Set();
  const missingReasons = [];

  for (const wsName of [...new Set(activeWorkspaceCrates)].sort()) {
    const wsPkg = (lockIndex.byName.get(wsName) ?? []).find((p) => !p.source);
    if (!wsPkg) {
      missingReasons.push(`missing_workspace_crate:${wsName}`);
      continue;
    }
    const resolvedExtDeps = [];
    for (const depSpec of wsPkg.dependencies) {
      const depName = depSpec.split(/\s+/)[0];
      if (workspaceCrateNames.has(depName) || !externalRootSet.has(depName)) continue;
      resolvedExtDeps.push(depSpec);
      seededNames.add(depName);
      stack.push(depSpec);
    }
    if (resolvedExtDeps.length > 0) {
      entries.push({
        name: `workspace:${wsName}`,
        version: 'workspace',
        checksum: null,
        dependencies: [...new Set(resolvedExtDeps)].sort(),
      });
    }
  }

  for (const ext of externalRoots) {
    if (!seededNames.has(ext)) {
      if (!lockIndex.byName.has(ext)) {
        missingReasons.push(`missing_external_root:${ext}`);
      } else {
        stack.push(ext);
      }
    }
  }

  while (stack.length > 0) {
    const depSpec = stack.pop();
    const parts = depSpec.split(/\s+/);
    const name = parts[0];
    const verFilter = parts[1] ?? null;
    const rawSource = parts[2] ?? null;
    const sourceFilter = rawSource && rawSource.startsWith('(') && rawSource.endsWith(')')
      ? rawSource.slice(1, -1)
      : null;
    if (workspaceCrateNames.has(name)) continue;
    const candidates = (lockIndex.byName.get(name) ?? []).filter(
      (p) => (!verFilter || p.version === verFilter) && (!sourceFilter || p.source === sourceFilter),
    );
    if (candidates.length === 0) {
      missingReasons.push(`missing_package:${depSpec}`);
      continue;
    }
    for (const pkg of candidates) {
      const key = `${pkg.name}@${pkg.version}@${pkg.source ?? ''}@${pkg.checksum ?? ''}`;
      if (seen.has(key)) continue;
      seen.add(key);
      entries.push({
        name: pkg.name,
        version: pkg.version,
        source: pkg.source ?? null,
        checksum: pkg.checksum ?? null,
        dependencies: [...pkg.dependencies].sort(),
      });
      for (const child of pkg.dependencies) stack.push(child);
    }
  }
  entries.sort((a, b) => `${a.name}@${a.version}@${a.source ?? ''}`.localeCompare(`${b.name}@${b.version}@${b.source ?? ''}`));
  return {
    entries,
    complete: missingReasons.length === 0,
    missingReasons: [...new Set(missingReasons)].sort(),
  };
}

export function isRustOnlyContractFile(relPosix, contractDir) {
  if (!matchesPrefixOrFile(relPosix, contractDir)) return false;
  const sub = relPosix.slice(contractDir.length + 1);
  return sub === 'Cargo.toml' || sub === 'build.rs' || sub.endsWith('.rs');
}

export function isPluginContractTsOnlyFile(relPosix, crateDir) {
  if (!PLUGIN_CONTRACTS_DIR_RE.test(crateDir)) return false;
  if (!matchesPrefixOrFile(relPosix, crateDir)) return false;
  const sub = relPosix.slice(crateDir.length + 1);
  return sub === 'package.json'
    || /^tsconfig(?:\.[^/]+)?\.json$/.test(sub)
    || /^src\/generated\/.+\.(?:d\.)?ts$/.test(sub);
}

export function isTsSourcePath(relPosix) {
  return relPosix.endsWith('.ts') || relPosix.endsWith('.d.ts');
}

export function collectUiContractDepFiles(repoRoot, contractDir, walkFilesFn, isTestOnlyFn, out) {
  const pkgRel = `${contractDir}/package.json`;
  const pkgAbs = path.join(repoRoot, pkgRel);
  const pkgText = existsSync(pkgAbs) ? readFileSync(pkgAbs, 'utf8') : null;
  const pkgIsTypeOnly = pkgText !== null && isStrictTypeOnlyContractPackage(pkgText);
  if (pkgText !== null) out.push(pkgRel);

  const candidates = [];
  walkFilesFn(repoRoot, contractDir, candidates, (p) => !isTestOnlyFn(p));
  for (const rel of candidates) {
    if (rel === pkgRel) continue;
    if (isRustOnlyContractFile(rel, contractDir)) continue;
    if (pkgIsTypeOnly && isTsSourcePath(rel)) {
      const content = readFileSync(path.join(repoRoot, rel), 'utf8');
      if (isStrictTypeOnlyTsSource(content)) continue;
    }
    out.push(rel);
  }
}

export function resolveGitCommitOid(repoRoot, ref) {
  if (typeof ref !== 'string') return null;
  const trimmed = ref.trim();
  if (!trimmed || trimmed.startsWith('-')) return null;
  try {
    const oid = execFileSync('git', ['rev-parse', '--verify', `${trimmed}^{commit}`], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
    return COMMIT_OID_RE.test(oid) ? oid : null;
  } catch {
    return null;
  }
}

export function readGitBlobAtCommit(repoRoot, commitOid, relPath) {
  if (!commitOid || !COMMIT_OID_RE.test(commitOid)) return null;
  try {
    return execFileSync('git', ['show', `${commitOid}:${relPath}`], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
  } catch {
    return null;
  }
}

export function resolveBaseCargoLockIndex(repoRoot, baseOid) {
  const text = readGitBlobAtCommit(repoRoot, baseOid, 'Cargo.lock');
  if (!text) return null;
  try {
    const idx = buildCargoLockIndexFromText(text);
    return idx.valid ? idx : null;
  } catch {
    return null;
  }
}

export function resolveBasePnpmLockIndex(repoRoot, baseOid) {
  const text = readGitBlobAtCommit(repoRoot, baseOid, 'pnpm-lock.yaml');
  if (!text) return null;
  try {
    const parsed = parsePnpmLock(text);
    return isPnpmLockCompleteHeader(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function isVerifiedTypeOnlyContractEdit(repoRoot, contractDir, relFile, baseOid, pkgTypeOnlyCache) {
  // Fail closed whenever exact base commit cannot be audited or file is not a .ts/.d.ts source.
  if (!baseOid || !isTsSourcePath(relFile)) return false;

  let pkgStrictBothSides = pkgTypeOnlyCache.get(contractDir);
  if (pkgStrictBothSides === undefined) {
    const pkgRel = `${contractDir}/package.json`;
    const headPkgAbs = path.join(repoRoot, pkgRel);
    const headPkgText = existsSync(headPkgAbs) ? readFileSync(headPkgAbs, 'utf8') : null;
    const basePkgText = readGitBlobAtCommit(repoRoot, baseOid, pkgRel);
    pkgStrictBothSides = headPkgText !== null
      && basePkgText !== null
      && isStrictTypeOnlyContractPackage(headPkgText)
      && isStrictTypeOnlyContractPackage(basePkgText);
    pkgTypeOnlyCache.set(contractDir, pkgStrictBothSides);
  }
  if (!pkgStrictBothSides) return false;

  const baseText = readGitBlobAtCommit(repoRoot, baseOid, relFile);
  const headAbs = path.join(repoRoot, relFile);
  const headText = existsSync(headAbs) ? readFileSync(headAbs, 'utf8') : null;
  if (baseText === null && headText === null) return false;
  if (baseText !== null && !isStrictTypeOnlyTsSource(baseText)) return false;
  if (headText !== null && !isStrictTypeOnlyTsSource(headText)) return false;
  return true;
}

export function createBaseRefDiffContext(graph, baseRef) {
  const ref = typeof baseRef === 'string' && baseRef.trim() ? baseRef.trim() : null;
  let baseOidResolved = false;
  let baseOid = null;
  const getBaseOid = () => {
    if (!baseOidResolved) {
      baseOidResolved = true;
      baseOid = ref ? resolveGitCommitOid(graph.repoRoot, ref) : null;
    }
    return baseOid;
  };

  let cargoLoaded = false;
  let baseCargoLock = null;
  const getBaseCargoLock = () => {
    if (!cargoLoaded) {
      cargoLoaded = true;
      const oid = getBaseOid();
      baseCargoLock = (oid && graph.hasCargoLock)
        ? resolveBaseCargoLockIndex(graph.repoRoot, oid)
        : null;
    }
    return baseCargoLock;
  };

  let pnpmLoaded = false;
  let basePnpmLock = null;
  const getBasePnpmLock = () => {
    if (!pnpmLoaded) {
      pnpmLoaded = true;
      const oid = getBaseOid();
      basePnpmLock = (oid && graph.hasPnpmLock)
        ? resolveBasePnpmLockIndex(graph.repoRoot, oid)
        : null;
    }
    return basePnpmLock;
  };

  const pkgTypeOnlyCache = new Map();
  const baseWasmReachCache = new Map();
  const getBaseWasmReach = (backendDir) => {
    if (baseWasmReachCache.has(backendDir)) return baseWasmReachCache.get(backendDir);
    const oid = getBaseOid();
    const res = oid
      ? resolveWasmModuleBackendReachabilityAtCommit(graph.repoRoot, oid, backendDir)
      : null;
    baseWasmReachCache.set(backendDir, res);
    return res;
  };
  return {
    getBaseCargoLock,
    getBasePnpmLock,
    isTypeOnlyContractEdit(contractDir, relFile) {
      return isVerifiedTypeOnlyContractEdit(
        graph.repoRoot,
        contractDir,
        relFile,
        getBaseOid(),
        pkgTypeOnlyCache,
      );
    },
    isUnreachableWasmBackendRsFile(node, relFile) {
      if (node.kind !== 'wasm_module' || !relFile.endsWith('.rs')) return false;
      const headReach = node.wasmBackendReachability;
      if (!headReach?.complete) return false;
      const baseReach = getBaseWasmReach(`${node.dir}/backend`);
      if (!baseReach?.complete || !baseReach.reader) return false;
      const headExists = existsSync(path.join(graph.repoRoot, relFile));
      const baseExists = baseReach.reader.exists(relFile);
      return isProvenUnreachableWasmBackendRsFile({
        relFile,
        headReachability: headReach,
        baseReachability: baseReach,
        headExists,
        baseExists,
      });
    },
    isBaseActiveWasmBackendRsFile(node, relFile) {
      if (node.kind !== 'wasm_module' || !relFile.endsWith('.rs')) return false;
      const baseReach = getBaseWasmReach(`${node.dir}/backend`);
      return Boolean(baseReach?.complete && baseReach.reachableRsFiles.has(relFile));
    },
  };
}
