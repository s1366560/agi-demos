// Read-only workspace inventory for official first-party plugins, built-in
// curated packages, toolchain pins, and trusted publisher identities.
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { extractManifestContractSummary } from './contract-audit.mjs';
import { parseToml } from './toml.mjs';

function readJsonIfExists(filePath) {
  if (!existsSync(filePath)) return null;
  return JSON.parse(readFileSync(filePath, 'utf8'));
}

function readTomlIfExists(filePath) {
  if (!existsSync(filePath)) return null;
  return parseToml(readFileSync(filePath, 'utf8'));
}

function parseCuratedExportClones(exportSrc) {
  const clones = new Map();
  if (!exportSrc) return clones;
  const ifBlockRe = /if\s+entry\.version\s*==\s*"([^"]+)"\s*\{([\s\S]*?)\}/g;
  for (const match of exportSrc.matchAll(ifBlockRe)) {
    const sourceVer = match[1];
    const body = match[2];
    const targetVer = /patch\.version\s*=\s*"([^"]+)"/.exec(body)?.[1]
      ?? /"(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)"/.exec(body)?.[1];
    if (!targetVer || targetVer === sourceVer) continue;
    if (!clones.has(sourceVer)) clones.set(sourceVer, []);
    const list = clones.get(sourceVer);
    if (!list.includes(targetVer)) list.push(targetVer);
  }
  return clones;
}

export function extractCuratedPlugins(repoRoot) {
  const catalogPath = path.join(repoRoot, 'crates/plugins/src/builtin_catalog.rs');
  if (!existsSync(catalogPath)) return [];
  const src = readFileSync(catalogPath, 'utf8');
  const exportPath = path.join(repoRoot, 'crates/plugins/examples/export_curated.rs');
  const exportSrc = existsSync(exportPath) ? readFileSync(exportPath, 'utf8') : '';
  const cloneTargetsBySource = parseCuratedExportClones(exportSrc);

  const entries = [];
  const startRe = /CuratedPluginEntry\s*\{/g;
  for (const startMatch of src.matchAll(startRe)) {
    const prefix = src.slice(Math.max(0, startMatch.index - 20), startMatch.index);
    if (/(?:struct|->)\s*$/.test(prefix)) continue;
    const rest = src.slice(startMatch.index + startMatch[0].length);
    const endMatch = /\n\s*\}/.exec(rest);
    if (!endMatch) continue;
    const body = rest.slice(0, endMatch.index);
    const id = /\bid:\s*"([^"]+)"\.into\(\)/.exec(body)?.[1];
    const version = /\bversion:\s*"([^"]+)"\.into\(\)/.exec(body)?.[1];
    const name = /\bname:\s*"([^"]+)"\.into\(\)/.exec(body)?.[1] ?? id;
    const kindRaw = /\bkind:\s*PluginRuntimeKind::(\w+)/.exec(body)?.[1] ?? 'Declarative';
    if (!id || !version) continue;
    const kindMap = { WasmJs: 'wasm_js', WasmModule: 'wasm_module', Declarative: 'declarative', Mcp: 'mcp' };
    const clonedTargets = cloneTargetsBySource.get(version) ?? [];
    const exportedVersions = [version, ...clonedTargets];
    const escapedId = id.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const manifestVerMatch = new RegExp(`"id"\\s*:\\s*"${escapedId}"[\\s\\S]{0,200}?"version"\\s*:\\s*"([^"]+)"`).exec(src);
    const versionParityErrors = [];
    if (manifestVerMatch && manifestVerMatch[1] !== version) {
      versionParityErrors.push(
        `crates/plugins/src/builtin_catalog.rs manifest_json version '${manifestVerMatch[1]}' mismatches CuratedPluginEntry version '${version}' for ${id}`,
      );
    }
    entries.push({
      id,
      name,
      origin: 'curated',
      version,
      exportedVersions,
      schemaVersion: '2.0',
      kind: kindMap[kindRaw] ?? kindRaw.toLowerCase(),
      parallel: false,
      execution: null,
      activation: null,
      hostApiRange: /\bengine_range:\s*"([^"]+)"/.exec(body)?.[1] ?? null,
      dependencies: [],
      mcpPrograms: [],
      hasUi: body.includes('ui/index.html'),
      dir: 'crates/plugins/src/builtin_catalog.rs',
      backendPackageName: null,
      backendVersion: null,
      uiVersion: null,
      uiDependencies: [],
      contractsCargoVersion: null,
      contractsPkgVersion: null,
      versionParityErrors,
    });
  }
  entries.sort((a, b) => a.id.localeCompare(b.id));
  return entries;
}

function loadTrustedPublisherKeyIds(repoRoot) {
  const filePath = path.join(repoRoot, 'market/trusted-publishers.json');
  const doc = readJsonIfExists(filePath);
  if (!doc) return [];
  if (Array.isArray(doc)) return doc.map((item) => (typeof item === 'string' ? item : item?.key_id)).filter(Boolean);
  if (typeof doc === 'object') return Object.keys(doc).sort();
  return [];
}

function loadOfficialPlugin(repoRoot, pluginDirName) {
  const relDir = `plugins/${pluginDirName}`;
  const absDir = path.join(repoRoot, relDir);
  const manifestPath = path.join(absDir, 'agistack-plugin.toml');
  const manifest = readTomlIfExists(manifestPath);
  if (!manifest || typeof manifest.id !== 'string' || typeof manifest.version !== 'string') {
    throw new Error(`Invalid or missing manifest at ${relDir}/agistack-plugin.toml`);
  }
  if (manifest.id !== pluginDirName) {
    throw new Error(`Plugin directory '${pluginDirName}' mismatches manifest id '${manifest.id}'`);
  }

  const backendCargo = readTomlIfExists(path.join(absDir, 'backend/Cargo.toml'));
  const uiPkg = readJsonIfExists(path.join(absDir, 'ui/package.json'));
  const contractsCargo = readTomlIfExists(path.join(absDir, 'contracts/Cargo.toml'));
  const contractsPkg = readJsonIfExists(path.join(absDir, 'contracts/package.json'));

  const backendVersion = typeof backendCargo?.package?.version === 'string' ? backendCargo.package.version : null;
  const uiVersion = typeof uiPkg?.version === 'string' ? uiPkg.version : null;
  const versionParityErrors = [];
  if (backendVersion && backendVersion.trim() !== manifest.version.trim()) {
    versionParityErrors.push(
      `${relDir}/backend/Cargo.toml version '${backendVersion}' mismatches manifest '${manifest.version}'`,
    );
  }
  if (uiVersion && uiVersion.trim() !== manifest.version.trim()) {
    versionParityErrors.push(
      `${relDir}/ui/package.json version '${uiVersion}' mismatches manifest '${manifest.version}'`,
    );
  }

  const runtime = manifest.runtime ?? {};
  const mcpServers = Array.isArray(runtime.mcp_servers) ? runtime.mcp_servers : [];
  const mcpPrograms = mcpServers
    .map((srv) => srv?.program)
    .filter((p) => typeof p === 'string' && p.length > 0);
  const rawDeps = Array.isArray(manifest.dependencies) ? manifest.dependencies : [];
  const dependencies = rawDeps.map((dep) => (typeof dep === 'string'
    ? { target: dep, optional: false, version_range: null }
    : {
      target: dep.target ?? dep.id ?? '',
      optional: dep.optional === true,
      version_range: typeof dep.version_range === 'string' ? dep.version_range : null,
    }));

  const uiDepNames = uiPkg
    ? [...new Set([
      ...Object.keys(uiPkg.dependencies ?? {}),
      ...Object.keys(uiPkg.peerDependencies ?? {}),
    ])].sort()
    : [];
  const contractSummary = extractManifestContractSummary(manifest);

  return {
    id: manifest.id,
    name: manifest.name ?? manifest.id,
    origin: 'official',
    version: manifest.version,
    exportedVersions: [manifest.version],
    schemaVersion: String(manifest.schema_version ?? '2.1'),
    kind: runtime.kind ?? 'declarative',
    parallel: runtime.parallel === true,
    execution: runtime.execution ?? null,
    activation: runtime.activation ?? null,
    hostApiRange: manifest.compatibility?.host_api ?? null,
    manifest,
    serviceNames: contractSummary.serviceNames,
    contractFingerprint: contractSummary.contractFingerprint,
    serviceFingerprints: contractSummary.serviceFingerprints,
    serviceContracts: contractSummary.serviceContracts,
    profiles: contractSummary.profiles,
    requiredCapabilities: contractSummary.requiredCapabilities,
    dependencies,
    mcpPrograms,
    hasUi: manifest.assets?.ui_dir === 'ui',
    dir: relDir,
    backendPackageName: backendCargo?.package?.name ?? null,
    backendVersion,
    uiVersion,
    uiDependencies: uiDepNames,
    contractsCargoVersion: typeof contractsCargo?.package?.version === 'string' ? contractsCargo.package.version : null,
    contractsPkgVersion: typeof contractsPkg?.version === 'string' ? contractsPkg.version : null,
    versionParityErrors,
  };
}

export function loadWorkspaceInventory(repoRoot) {
  const root = path.resolve(repoRoot);
  const rootCargo = readTomlIfExists(path.join(root, 'Cargo.toml')) ?? {};
  const toolchainToml = readTomlIfExists(path.join(root, 'rust-toolchain.toml')) ?? {};
  const nodeVersionPath = path.join(root, '.node-version');
  const nodeVersion = existsSync(nodeVersionPath) ? readFileSync(nodeVersionPath, 'utf8').trim() : null;

  const pluginsRoot = path.join(root, 'plugins');
  const officialPlugins = [];
  if (existsSync(pluginsRoot)) {
    for (const entry of readdirSync(pluginsRoot, { withFileTypes: true })) {
      if (!entry.isDirectory() || !entry.name.startsWith('agistack.')) continue;
      if (!existsSync(path.join(pluginsRoot, entry.name, 'agistack-plugin.toml'))) continue;
      officialPlugins.push(loadOfficialPlugin(root, entry.name));
    }
  }
  officialPlugins.sort((a, b) => a.id.localeCompare(b.id));

  const curatedPlugins = extractCuratedPlugins(root);
  const allPlugins = [...officialPlugins, ...curatedPlugins];
  const byId = new Map(allPlugins.map((p) => [p.id, p]));

  return {
    repoRoot: root,
    toolchain: {
      rustChannel: toolchainToml?.toolchain?.channel ?? null,
      nodeVersion,
      hostApiVersion: rootCargo?.workspace?.package?.version ?? null,
      releaseProfile: rootCargo?.profile?.release ?? {},
    },
    workspaceMembers: Array.isArray(rootCargo?.workspace?.members) ? [...rootCargo.workspace.members] : [],
    trustedPublisherKeyIds: loadTrustedPublisherKeyIds(root),
    officialPlugins,
    curatedPlugins,
    allPlugins,
    byId,
  };
}
