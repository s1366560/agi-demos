// Feature-aware Cargo, UI, curated, toolchain, and lockfile dependency graph
// computing canonical reproducible Layer-1 input digests per plugin.
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import {
  NATIVE_TARGET_PROFILES,
  WASM32_TARGET_PROFILE,
  collectApplicableCargoDepsByKind,
} from './cargo-cfg.mjs';
import {
  buildCargoLockIndexFromText,
  collectUiContractDepFiles,
  createBaseRefDiffContext,
  isPluginContractTsOnlyFile,
  isPnpmLockCompleteHeader,
  isRustOnlyContractFile,
  resolveExternalLockSubgraphDetailed,
} from './l1-ref-diff.mjs';
import { parsePnpmLock, resolveUiLockSubgraphDetailed } from './pnpm-lock.mjs';
import { resolveWasmModuleBackendReachability } from './rust-wasm-reachability.mjs';
import { parseToml } from './toml.mjs';

export const MULTI_PLATFORM_TARGETS = Object.freeze([
  'linux-x86_64',
  'linux-aarch64',
  'macos-x86_64',
  'macos-aarch64',
  'windows-x86_64',
  'windows-aarch64',
]);

export const SHARED_UI_EXTERNAL_MODULES = Object.freeze([
  'react',
  'react-dom',
  'react/jsx-runtime',
  'zustand',
  'zustand/react/shallow',
  '@agistack/plugin-ui-sdk',
  '@agistack/ui-primitives',
]);

const EXCLUDED_DIRS = new Set(['node_modules', 'target', 'dist', '.git', '__tests__']);
const ASSET_EXCLUDED_DIRS = new Set(['node_modules', 'target', 'dist']);
const PACKAGED_ASSET_DIRS = ['locale', 'docs', 'skills', 'workflows', 'rules'];
const PACKAGED_ROOT_FILES = ['agistack-plugin.toml', 'README.md', 'LICENSE', 'icon.svg'];
const PACKAGER_FILES = [
  'crates/plugins/src/agipkg/mod.rs',
  'crates/plugins/src/agipkg/codec.rs',
  'crates/plugins/src/program.rs',
  'crates/plugins/src/manifest.rs',
  'crates/plugin-abi/src/manifest.rs',
  'crates/plugin-abi/src/scope.rs',
  'apps/host/src/plugin_cli.rs',
  'apps/host/src/plugin_cli/project.rs',
  'apps/host/src/plugin_cli/project/check.rs',
  'apps/host/src/plugin_cli/project/toolchain.rs',
];
const PACKAGER_DIRS = [
  'crates/plugin-abi/src/manifest',
  'crates/plugins/src/manifest',
];
const CURATED_FILES = [
  'crates/plugins/src/builtin_catalog.rs',
  'crates/plugins/examples/export_curated.rs',
  'crates/plugins/src/execution/wasm_host.rs',
  'crates/plugins/src/execution/wasm_host/plugin_host.js',
  'crates/plugins/src/execution/wasm_host/plugin_driver.js',
  'crates/ptc-wasm',
];

function toPosix(rel) {
  return rel.split(path.sep).join('/');
}

function sha256Text(text) {
  return createHash('sha256').update(text).digest('hex');
}

function sha256File(absPath) {
  return createHash('sha256').update(readFileSync(absPath)).digest('hex');
}

function isTestOnlyFile(relPosix) {
  const base = path.posix.basename(relPosix);
  return /(?:^|\/)(?:tests|__tests__)\//.test(relPosix)
    || /\.(?:test|spec)\.(?:[cm]?[jt]sx?)$/.test(base)
    || /^(?:tests|.+_tests?)\.rs$/.test(base);
}

function hasExcludedAssetSegment(relPosix) {
  return relPosix.split('/').some((seg) => seg.startsWith('.') || ASSET_EXCLUDED_DIRS.has(seg));
}

function walkFiles(root, relDir, out = [], filter = () => true, excludedDirs = EXCLUDED_DIRS) {
  const absDir = path.join(root, relDir);
  if (!existsSync(absDir)) return out;
  const st = statSync(absDir);
  if (st.isFile()) {
    const p = toPosix(relDir);
    if (filter(p)) out.push(p);
    return out;
  }
  for (const entry of readdirSync(absDir, { withFileTypes: true })) {
    if (entry.name.startsWith('.') || excludedDirs.has(entry.name)) continue;
    const nextRel = relDir ? `${relDir}/${entry.name}` : entry.name;
    if (entry.isDirectory()) {
      walkFiles(root, nextRel, out, filter, excludedDirs);
    } else if (entry.isFile()) {
      const p = toPosix(nextRel);
      if (filter(p)) out.push(p);
    }
  }
  return out;
}

function loadWorkspaceCrates(repoRoot, workspaceMembers) {
  const byDir = new Map();
  const byName = new Map();
  for (const member of workspaceMembers) {
    const manifestPath = path.join(repoRoot, member, 'Cargo.toml');
    if (!existsSync(manifestPath)) continue;
    const toml = parseToml(readFileSync(manifestPath, 'utf8'));
    const name = toml?.package?.name;
    if (!name) continue;
    const info = { dir: toPosix(member), name, toml };
    byDir.set(info.dir, info);
    byName.set(name, info);
  }
  const rootCargoPath = path.join(repoRoot, 'Cargo.toml');
  const rootCargo = existsSync(rootCargoPath) ? parseToml(readFileSync(rootCargoPath, 'utf8')) : {};
  const workspaceDeps = rootCargo?.workspace?.dependencies ?? {};
  return { byDir, byName, workspaceDeps };
}

function resolveCargoClosureForTarget(
  repoRoot,
  crates,
  startDir,
  { defaultFeatures, initialFeatures = [], targetProfile, hostTargetProfiles = NATIVE_TARGET_PROFILES },
) {
  const crateStates = new Map();
  const externalRoots = new Set();

  function activateCrate(profile, crateDir, useDefaults, extraFeatures) {
    const crate = crates.byDir.get(crateDir);
    if (!crate) return false;
    const stateKey = `${profile.triple}|${crateDir}`;
    let mutated = false;
    let state = crateStates.get(stateKey);
    if (!state) {
      state = {
        profile,
        crateDir,
        useDefaults: false,
        pending: [],
        processedTokens: new Set(),
        activeFeats: new Set(),
        activeOptionalDeps: new Set(),
        depExtraFeats: new Map(),
      };
      crateStates.set(stateKey, state);
      mutated = true;
    }
    const featsTable = crate.toml.features ?? {};
    if (useDefaults && !state.useDefaults) {
      state.useDefaults = true;
      if (Array.isArray(featsTable.default)) {
        for (const item of featsTable.default) {
          if (typeof item === 'string' && item && !state.processedTokens.has(item)) {
            state.pending.push(item);
            mutated = true;
          }
        }
      }
    }
    for (const item of extraFeatures) {
      if (typeof item === 'string' && item && !state.processedTokens.has(item)) {
        state.pending.push(item);
        mutated = true;
      }
    }
    return mutated;
  }

  const addDepFeat = (state, depKey, featName) => {
    let feats = state.depExtraFeats.get(depKey);
    if (!feats) {
      feats = new Set();
      state.depExtraFeats.set(depKey, feats);
    }
    if (feats.has(featName)) return false;
    feats.add(featName);
    return true;
  };

  let changed = activateCrate(targetProfile, startDir, defaultFeatures, initialFeatures);
  while (changed) {
    changed = false;
    for (const state of [...crateStates.values()]) {
      const { profile, crateDir } = state;
      const crate = crates.byDir.get(crateDir);
      if (!crate) continue;
      const featsTable = crate.toml.features ?? {};
      const { normalDeps, buildDeps } = collectApplicableCargoDepsByKind(crate.toml, profile, {
        workspaceDeps: crates.workspaceDeps,
        repoRoot,
        crateDir,
      });
      const isOptionalDep = (depKey) => normalDeps[depKey]?.optional === true || buildDeps[depKey]?.optional === true;

      while (state.pending.length > 0) {
        const item = state.pending.pop();
        if (typeof item !== 'string' || !item || state.processedTokens.has(item)) continue;
        state.processedTokens.add(item);

        if (item.startsWith('dep:')) {
          const depKey = item.slice(4);
          if (!state.activeOptionalDeps.has(depKey)) {
            state.activeOptionalDeps.add(depKey);
            changed = true;
          }
          continue;
        }
        const slash = item.indexOf('/');
        if (slash > 0) {
          const rawDep = item.slice(0, slash);
          const feat = item.slice(slash + 1);
          const weak = rawDep.endsWith('?');
          const depKey = weak ? rawDep.slice(0, -1) : rawDep;
          if (!weak) {
            if (Array.isArray(featsTable[depKey]) && !state.processedTokens.has(depKey)) {
              state.pending.push(depKey);
              changed = true;
            }
            if (isOptionalDep(depKey) && !state.activeOptionalDeps.has(depKey)) {
              state.activeOptionalDeps.add(depKey);
              changed = true;
            }
          }
          if (addDepFeat(state, depKey, feat)) changed = true;
          continue;
        }
        if (!state.activeFeats.has(item)) {
          state.activeFeats.add(item);
          changed = true;
        }
        if (Array.isArray(featsTable[item])) {
          for (const sub of featsTable[item]) {
            if (typeof sub === 'string' && sub && !state.processedTokens.has(sub)) {
              state.pending.push(sub);
              changed = true;
            }
          }
        } else if (isOptionalDep(item) && !state.activeOptionalDeps.has(item)) {
          state.activeOptionalDeps.add(item);
          changed = true;
        }
      }

      const propagateDeps = (depsTable, forceHostContext) => {
        for (const [depKey, spec] of Object.entries(depsTable)) {
          const isObj = spec && typeof spec === 'object';
          if (isObj && spec.optional === true && !state.activeOptionalDeps.has(depKey)) continue;
          const pkgName = (isObj && typeof spec.package === 'string') ? spec.package : depKey;
          const resolved = isObj && typeof spec.resolvedPath === 'string'
            ? spec.resolvedPath
            : (isObj && typeof spec.path === 'string'
              ? toPosix(path.relative(repoRoot, path.resolve(repoRoot, crateDir, spec.path)))
              : null);
          if (resolved !== null) {
            const childCrate = crates.byDir.get(resolved);
            const isProcMacro = childCrate?.toml?.lib?.['proc-macro'] === true;
            const childDefaults = spec['default-features'] !== false;
            const childFeats = [
              ...(Array.isArray(spec.features) ? spec.features : []),
              ...(state.depExtraFeats.get(depKey) ?? []),
            ];
            if (forceHostContext || isProcMacro) {
              for (const hostProfile of hostTargetProfiles) {
                if (activateCrate(hostProfile, resolved, childDefaults, childFeats)) changed = true;
              }
            } else if (activateCrate(profile, resolved, childDefaults, childFeats)) {
              changed = true;
            }
          } else {
            externalRoots.add(pkgName);
          }
        }
      };

      propagateDeps(normalDeps, false);
      propagateDeps(buildDeps, true);
    }
  }

  const wsDirs = new Set();
  for (const state of crateStates.values()) {
    if (state.crateDir !== startDir) wsDirs.add(state.crateDir);
  }
  return {
    workspaceCrateDirs: [...wsDirs].sort(),
    externalRoots: [...externalRoots].sort(),
  };
}

function resolveCargoClosure(
  repoRoot,
  crates,
  startDir,
  { defaultFeatures, initialFeatures = [], targetProfiles = [WASM32_TARGET_PROFILE] },
) {
  const wsSet = new Set();
  const extSet = new Set();
  for (const targetProfile of targetProfiles) {
    const sub = resolveCargoClosureForTarget(repoRoot, crates, startDir, {
      defaultFeatures,
      initialFeatures,
      targetProfile,
    });
    for (const dir of sub.workspaceCrateDirs) wsSet.add(dir);
    for (const ext of sub.externalRoots) extSet.add(ext);
  }
  return {
    workspaceCrateDirs: [...wsSet].sort(),
    externalRoots: [...extSet].sort(),
  };
}

function buildLockIndex(repoRoot) {
  const lockPath = path.join(repoRoot, 'Cargo.lock');
  if (!existsSync(lockPath)) {
    return { byName: new Map(), packageCount: 0, version: null, valid: false, status: 'missing', rawHash: null };
  }
  const raw = readFileSync(lockPath, 'utf8');
  const rawHash = sha256Text(raw);
  try {
    const idx = buildCargoLockIndexFromText(raw);
    return idx.valid
      ? { ...idx, status: 'valid', rawHash }
      : { ...idx, status: 'invalid', rawHash };
  } catch {
    return { byName: new Map(), packageCount: 0, version: null, valid: false, status: 'unparseable', rawHash };
  }
}

function isVersionStrippableManifest(relPath) {
  return relPath.endsWith('/agistack-plugin.toml')
    || relPath.endsWith('/backend/Cargo.toml')
    || relPath.endsWith('/ui/package.json')
    || relPath === 'crates/plugins/src/builtin_catalog.rs';
}

function stripSelfVersion(relPath, content) {
  if (relPath.endsWith('/agistack-plugin.toml') || relPath.endsWith('/backend/Cargo.toml')) {
    return content.replace(/^version\s*=\s*"[^"]*"/m, 'version = "<SELF_VERSION>"');
  }
  if (relPath.endsWith('/ui/package.json')) {
    return content.replace(/"version"\s*:\s*"[^"]*"/, '"version": "<SELF_VERSION>"');
  }
  if (relPath === 'crates/plugins/src/builtin_catalog.rs') {
    return content
      .replace(
        /(CuratedPluginEntry\s*\{[\s\S]*?\bversion:\s*)"[^"]*"(\.into\(\))/g,
        '$1"<CURATED_VERSION>"$2',
      )
      .replace(
        /("schema_version"\s*:\s*"[^"]*"\s*,\s*"id"\s*:\s*"[^"]*"[\s\S]{0,200}?"version"\s*:\s*)"[^"]*"/g,
        '$1"<CURATED_VERSION>"',
      );
  }
  return content;
}

function hashFileList(repoRoot, relPaths, { stripVersion = false } = {}) {
  const unique = [...new Set(relPaths)].sort();
  const h = createHash('sha256');
  for (const rel of unique) {
    const abs = path.join(repoRoot, rel);
    if (!existsSync(abs)) continue;
    h.update(rel);
    h.update('\0');
    if (stripVersion && isVersionStrippableManifest(rel)) {
      const text = readFileSync(abs, 'utf8');
      h.update(sha256Text(stripSelfVersion(rel, text)));
    } else {
      h.update(sha256File(abs));
    }
    h.update('\n');
  }
  return h.digest('hex');
}

function collectOwnPackagedFiles(repoRoot, plugin, wasmBackendReachability = null) {
  if (plugin.origin === 'curated') return [];
  const files = [];
  for (const name of PACKAGED_ROOT_FILES) {
    const rel = `${plugin.dir}/${name}`;
    if (existsSync(path.join(repoRoot, rel))) files.push(rel);
  }
  for (const dirName of PACKAGED_ASSET_DIRS) {
    walkFiles(repoRoot, `${plugin.dir}/${dirName}`, files, () => true, ASSET_EXCLUDED_DIRS);
  }
  if (plugin.kind === 'wasm_module' && wasmBackendReachability?.complete) {
    walkFiles(
      repoRoot,
      `${plugin.dir}/backend`,
      files,
      (p) => wasmBackendReachability.reachableRsFiles.has(p)
        || (!isTestOnlyFile(p) && !wasmBackendReachability.excludedRsFiles.has(p)),
    );
  } else if (plugin.kind === 'wasm_module' || plugin.kind === 'wasm_js') {
    walkFiles(repoRoot, `${plugin.dir}/backend`, files, (p) => !isTestOnlyFile(p));
  }
  if (plugin.kind === 'mcp') {
    walkFiles(repoRoot, `${plugin.dir}/programs`, files, () => true, ASSET_EXCLUDED_DIRS);
  }
  if (plugin.hasUi) {
    walkFiles(repoRoot, `${plugin.dir}/ui`, files, (p) => !isTestOnlyFile(p));
  }
  return [...new Set(files)].sort();
}

function buildPnpmLockIndex(repoRoot) {
  const lockPath = path.join(repoRoot, 'pnpm-lock.yaml');
  if (!existsSync(lockPath)) {
    return { parsed: null, valid: false, status: 'missing', rawHash: null };
  }
  const raw = readFileSync(lockPath, 'utf8');
  const rawHash = sha256Text(raw);
  try {
    const parsed = parsePnpmLock(raw);
    const valid = isPnpmLockCompleteHeader(parsed);
    return { parsed, valid, status: valid ? 'valid' : 'invalid', rawHash };
  } catch {
    return { parsed: null, valid: false, status: 'unparseable', rawHash };
  }
}

function resolveUiContractDirs(repoRoot, plugin, allOfficialPlugins) {
  if (!plugin.hasUi) return [];
  const dirs = [];
  const byPkgName = new Map();
  for (const other of allOfficialPlugins) {
    const pkgPath = path.join(repoRoot, other.dir, 'contracts/package.json');
    if (!existsSync(pkgPath)) continue;
    const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
    if (pkg.name) byPkgName.set(pkg.name, `${other.dir}/contracts`);
  }
  const sharedContractsPkg = path.join(repoRoot, 'packages/plugin-contracts/package.json');
  if (existsSync(sharedContractsPkg)) {
    const pkg = JSON.parse(readFileSync(sharedContractsPkg, 'utf8'));
    if (pkg.name) byPkgName.set(pkg.name, 'packages/plugin-contracts');
  }
  for (const dep of plugin.uiDependencies) {
    if (SHARED_UI_EXTERNAL_MODULES.includes(dep)) continue;
    if (byPkgName.has(dep)) dirs.push(byPkgName.get(dep));
  }
  return [...new Set(dirs)].sort();
}

export function resolvePluginGraph(repoRoot, inventory) {
  const root = path.resolve(repoRoot);
  const crates = loadWorkspaceCrates(root, inventory.workspaceMembers);
  const workspaceCrateNames = new Set(crates.byName.keys());
  const lockIndex = buildLockIndex(root);
  const pnpmLockState = buildPnpmLockIndex(root);
  const requireBundlerImporter = existsSync(path.join(root, 'packages/plugin-bundler/package.json'));
  const nodes = new Map();

  for (const plugin of inventory.allPlugins) {
    const wasmBackendReachability = plugin.origin === 'official' && plugin.kind === 'wasm_module'
      ? resolveWasmModuleBackendReachability(root, `${plugin.dir}/backend`)
      : null;
    const ownFiles = collectOwnPackagedFiles(root, plugin, wasmBackendReachability);
    let workspaceCrateDirs = [];
    let externalRoots = [];
    const extraDirs = [];
    const watchedExactFiles = [];

    if (plugin.origin === 'curated') {
      for (const rel of CURATED_FILES) {
        if (existsSync(path.join(root, rel))) extraDirs.push(rel);
      }
      watchedExactFiles.push('Cargo.toml');
    } else if (plugin.kind === 'wasm_module') {
      const backendDir = `${plugin.dir}/backend`;
      const closure = resolveCargoClosure(root, crates, backendDir, {
        defaultFeatures: false,
        targetProfiles: [WASM32_TARGET_PROFILE],
      });
      workspaceCrateDirs = closure.workspaceCrateDirs;
      externalRoots = closure.externalRoots;
      watchedExactFiles.push('rust-toolchain.toml', 'Cargo.toml');
    } else if (plugin.kind === 'mcp') {
      const wsSet = new Set();
      const extSet = new Set();
      for (const prog of plugin.mcpPrograms) {
        const progCrate = crates.byName.get(prog);
        if (!progCrate) continue;
        wsSet.add(progCrate.dir);
        const closure = resolveCargoClosure(root, crates, progCrate.dir, {
          defaultFeatures: true,
          targetProfiles: NATIVE_TARGET_PROFILES,
        });
        for (const d of closure.workspaceCrateDirs) wsSet.add(d);
        for (const e of closure.externalRoots) extSet.add(e);
      }
      workspaceCrateDirs = [...wsSet].sort();
      externalRoots = [...extSet].sort();
      watchedExactFiles.push(
        'rust-toolchain.toml',
        'Cargo.toml',
        'scripts/plugin-programs.mjs',
        '.github/workflows/plugin-programs.yml',
      );
    }

    const usesUiBundler = plugin.origin === 'official' && plugin.hasUi;
    const uiContractDirs = usesUiBundler ? resolveUiContractDirs(root, plugin, inventory.officialPlugins) : [];
    const uiBundlerDirs = usesUiBundler
      ? ['packages/plugin-bundler', 'apps/host/src/plugin_cli/project/build.mjs']
      : [];
    if (usesUiBundler) watchedExactFiles.push('.node-version');

    const activeWorkspaceCrates = [];
    if (plugin.backendPackageName) activeWorkspaceCrates.push(plugin.backendPackageName);
    for (const dir of workspaceCrateDirs) {
      const info = crates.byDir.get(dir);
      if (info?.name) activeWorkspaceCrates.push(info.name);
    }
    const usesCargoLock = plugin.origin === 'official'
      && (plugin.kind === 'wasm_module' || plugin.kind === 'mcp')
      && (activeWorkspaceCrates.length > 0 || externalRoots.length > 0);
    const lockRes = usesCargoLock
      ? resolveExternalLockSubgraphDetailed(lockIndex, workspaceCrateNames, externalRoots, activeWorkspaceCrates)
      : { entries: [], complete: true, missingReasons: [] };
    const lockSubgraph = lockRes.entries;
    const uiLockRes = usesUiBundler
      ? resolveUiLockSubgraphDetailed(pnpmLockState.parsed, `${plugin.dir}/ui`, {
        externalModules: SHARED_UI_EXTERNAL_MODULES,
        requireBundlerImporter,
      })
      : { entries: [], complete: true, missingReasons: [] };
    const uiLockSubgraph = uiLockRes.entries;
    const depFiles = [];
    for (const dir of workspaceCrateDirs) {
      walkFiles(
        root,
        dir,
        depFiles,
        (p) => !isTestOnlyFile(p) && !isPluginContractTsOnlyFile(p, dir),
      );
    }
    for (const dir of uiContractDirs) {
      collectUiContractDepFiles(root, dir, walkFiles, isTestOnlyFile, depFiles);
    }
    for (const dir of [...uiBundlerDirs, ...extraDirs, ...PACKAGER_DIRS]) {
      walkFiles(root, dir, depFiles, (p) => !isTestOnlyFile(p));
    }
    for (const rel of [...PACKAGER_FILES, ...watchedExactFiles]) {
      if (existsSync(path.join(root, rel))) depFiles.push(rel);
    }

    const dependenciesHash = hashFileList(root, depFiles);
    const dependenciesWithoutVersion = plugin.origin === 'curated'
      ? hashFileList(root, depFiles, { stripVersion: true })
      : dependenciesHash;

    const lockSubgraphHash = !usesCargoLock
      ? sha256Text('[]')
      : (!lockIndex.valid
        ? sha256Text(JSON.stringify({ invalid_cargo_lock: lockIndex.status, rawHash: lockIndex.rawHash }))
        : (!lockRes.complete
          ? sha256Text(JSON.stringify({ incomplete_cargo_lock: lockRes.missingReasons, entries: lockSubgraph }))
          : sha256Text(JSON.stringify(lockSubgraph))));
    const uiLockSubgraphHash = !usesUiBundler
      ? sha256Text('[]')
      : (!pnpmLockState.valid
        ? sha256Text(JSON.stringify({ invalid_pnpm_lock: pnpmLockState.status, rawHash: pnpmLockState.rawHash }))
        : (!uiLockRes.complete
          ? sha256Text(JSON.stringify({ incomplete_pnpm_lock: uiLockRes.missingReasons, entries: uiLockSubgraph }))
          : sha256Text(JSON.stringify(uiLockSubgraph))));

    const components = {
      own: hashFileList(root, ownFiles, { stripVersion: false }),
      ownWithoutVersion: hashFileList(root, ownFiles, { stripVersion: true }),
      dependencies: dependenciesHash,
      dependenciesWithoutVersion,
      lockSubgraph: lockSubgraphHash,
      uiLockSubgraph: uiLockSubgraphHash,
      toolchain: sha256Text(JSON.stringify(inventory.toolchain)),
    };
    const inputDigest = sha256Text(JSON.stringify({
      own: components.own,
      dependencies: components.dependencies,
      lockSubgraph: components.lockSubgraph,
      uiLockSubgraph: components.uiLockSubgraph,
      toolchain: components.toolchain,
    }));
    const contentDigest = sha256Text(JSON.stringify({
      own: components.ownWithoutVersion,
      dependencies: components.dependenciesWithoutVersion,
      lockSubgraph: components.lockSubgraph,
      uiLockSubgraph: components.uiLockSubgraph,
      toolchain: components.toolchain,
    }));

    const targetVariants = plugin.kind === 'mcp' && plugin.mcpPrograms.length > 0
      ? [...MULTI_PLATFORM_TARGETS]
      : ['portable'];

    nodes.set(plugin.id, {
      id: plugin.id,
      origin: plugin.origin,
      kind: plugin.kind,
      dir: plugin.dir,
      targetVariants,
      workspaceCrateDirs,
      usesCargoLock,
      lockSubgraphComplete: lockRes.complete,
      uiLockSubgraphComplete: uiLockRes.complete,
      wasmBackendReachability,
      externalRoots: [...externalRoots].sort(),
      activeWorkspaceCrates: [...new Set(activeWorkspaceCrates)].sort(),
      uiContractDirs,
      uiBundlerDirs,
      extraDirs,
      watchedExactFiles: [...new Set([...PACKAGER_FILES, ...watchedExactFiles])].sort(),
      lockSubgraph,
      uiLockSubgraph,
      components,
      inputDigest,
      contentDigest,
    });
  }

  return {
    repoRoot: root,
    workspaceCrateNames,
    hasCargoLock: lockIndex.valid,
    hasPnpmLock: pnpmLockState.valid,
    requireBundlerImporter,
    nodes,
  };
}

function matchesPrefixOrFile(filePosix, prefixOrFile) {
  return filePosix === prefixOrFile || filePosix.startsWith(`${prefixOrFile}/`);
}

export function affectedPluginsForFiles(graph, changedFiles, options = {}) {
  const impacts = new Map();
  const add = (id, reason) => {
    if (!impacts.has(id)) impacts.set(id, new Set());
    impacts.get(id).add(reason);
  };
  const refCtx = createBaseRefDiffContext(graph, options?.baseRef ?? null);

  for (const rawFile of changedFiles) {
    const file = toPosix(rawFile).replace(/^\.\//, '');
    if (!file) continue;

    let matchedPackagedAsset = false;
    for (const node of graph.nodes.values()) {
      if (node.origin === 'official' && matchesPrefixOrFile(file, node.dir)) {
        const sub = file.slice(node.dir.length + 1);
        if (
          (PACKAGED_ASSET_DIRS.some((d) => matchesPrefixOrFile(sub, d))
            || (node.kind === 'mcp' && matchesPrefixOrFile(sub, 'programs')))
          && !hasExcludedAssetSegment(sub)
        ) {
          add(node.id, `direct:${file}`);
          matchedPackagedAsset = true;
        }
      }
    }
    if (matchedPackagedAsset) continue;
    let isActiveWasmRs = false;
    for (const node of graph.nodes.values()) {
      if (node.origin === 'official' && node.kind === 'wasm_module' && matchesPrefixOrFile(file, `${node.dir}/backend`)) {
        if (node.wasmBackendReachability?.reachableRsFiles?.has(file) || refCtx.isBaseActiveWasmBackendRsFile(node, file)) {
          isActiveWasmRs = true;
          break;
        }
      }
    }
    if (!isActiveWasmRs && isTestOnlyFile(file)) continue;

    for (const node of graph.nodes.values()) {
      if (node.origin === 'official' && matchesPrefixOrFile(file, node.dir)) {
        const sub = file.slice(node.dir.length + 1);
        const isBackendChange = (node.kind === 'wasm_module' || node.kind === 'wasm_js')
          && matchesPrefixOrFile(sub, 'backend')
          && !(node.kind === 'wasm_module' && refCtx.isUnreachableWasmBackendRsFile(node, file));
        if (
          PACKAGED_ROOT_FILES.includes(sub)
          || isBackendChange
          || (node.uiBundlerDirs.length > 0 && matchesPrefixOrFile(sub, 'ui'))
        ) {
          add(node.id, `direct:${file}`);
        }
      }
      for (const crateDir of node.workspaceCrateDirs) {
        if (matchesPrefixOrFile(file, crateDir) && !isPluginContractTsOnlyFile(file, crateDir)) {
          add(node.id, `shared_crate:${crateDir}`);
        }
      }
      for (const contractDir of node.uiContractDirs) {
        if (
          matchesPrefixOrFile(file, contractDir)
          && !isRustOnlyContractFile(file, contractDir)
          && !refCtx.isTypeOnlyContractEdit(contractDir, file)
        ) {
          add(node.id, `ui_contract:${contractDir}`);
        }
      }
      for (const bundlerDir of node.uiBundlerDirs) {
        if (matchesPrefixOrFile(file, bundlerDir)) add(node.id, `ui_bundler:${bundlerDir}`);
      }
      for (const extra of node.extraDirs) {
        if (matchesPrefixOrFile(file, extra)) add(node.id, `curated_input:${extra}`);
      }
      if (
        node.watchedExactFiles.includes(file)
        || PACKAGER_DIRS.some((d) => matchesPrefixOrFile(file, d))
      ) {
        add(node.id, `global_input:${file}`);
      }
      if (file === 'Cargo.lock' && node.usesCargoLock) {
        const baseLock = refCtx.getBaseCargoLock();
        if (!graph.hasCargoLock) {
          add(node.id, 'lockfile:Cargo.lock(missing_or_invalid_head)');
        } else if (!node.lockSubgraphComplete) {
          add(node.id, 'lockfile:Cargo.lock(incomplete_head)');
        } else if (!baseLock) {
          add(node.id, 'lockfile:Cargo.lock');
        } else {
          const baseRes = resolveExternalLockSubgraphDetailed(
            baseLock,
            graph.workspaceCrateNames,
            node.externalRoots,
            node.activeWorkspaceCrates,
          );
          if (!baseRes.complete) {
            add(node.id, 'lockfile:Cargo.lock(incomplete_base)');
          } else if (sha256Text(JSON.stringify(baseRes.entries)) !== node.components.lockSubgraph) {
            add(node.id, 'lockfile:Cargo.lock(subgraph_changed)');
          }
        }
      }
      if (file === 'pnpm-lock.yaml' && node.uiBundlerDirs.length > 0) {
        const basePnpm = refCtx.getBasePnpmLock();
        if (!graph.hasPnpmLock) {
          add(node.id, 'lockfile:pnpm-lock.yaml(missing_or_invalid_head)');
        } else if (!node.uiLockSubgraphComplete) {
          add(node.id, 'lockfile:pnpm-lock.yaml(incomplete_head)');
        } else if (!basePnpm) {
          add(node.id, 'lockfile:pnpm-lock.yaml');
        } else {
          const baseUiRes = resolveUiLockSubgraphDetailed(basePnpm, `${node.dir}/ui`, {
            externalModules: SHARED_UI_EXTERNAL_MODULES,
            requireBundlerImporter: graph.requireBundlerImporter,
          });
          if (!baseUiRes.complete) {
            add(node.id, 'lockfile:pnpm-lock.yaml(incomplete_base)');
          } else if (sha256Text(JSON.stringify(baseUiRes.entries)) !== node.components.uiLockSubgraph) {
            add(node.id, 'lockfile:pnpm-lock.yaml(subgraph_changed)');
          }
        }
      }
    }
  }

  return new Map([...impacts.entries()].map(([id, set]) => [id, [...set].sort()]));
}
