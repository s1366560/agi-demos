// Pure-Node Cargo workspace dependency graph and signed E2E / Wasm suite metadata
// for incremental CI impact analysis without invoking cargo metadata.
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { parseToml } from '../plugin-governance/toml.mjs';

export const WASM_CORE_CRATES = Object.freeze([
  'agistack-core',
  'agistack-runtime',
  'agistack-plugin-abi',
  'agistack-skill-core',
]);

export const WASM_GUEST_CRATES = Object.freeze([
  'agistack-plugin-sdk',
  'agistack-observability',
  'agistack-rightbar',
  'agistack-plugin-tools',
  'agistack-subagent-team-plugin',
  'agistack-deliverables',
  'agistack-plan-todo',
  'agistack-ptc-wasm-plugin',
  'agistack-cua-plugin',
  'agistack-cloud-edge',
  'agistack-cloud-sandbox',
  'agistack-memory-graph-plugin',
  'agistack-orchestration-plugin',
  'agistack-skills-rules-plugin',
  'agistack-workflows-plugin',
  'agistack-bot-agent-bridge',
  'agistack-bot',
  'agistack-bot-acp',
  'agistack-tools-workspace',
  'agistack-mcp-plugin',
  'agistack-dev-workspace',
  'agistack-llm-router',
  'agistack-agent-runtime',
]);

export const SIGNED_SUITE_NAMES = Object.freeze([
  'catalog',
  'tools-e2e',
  'sessions',
  'automation',
]);

export const SIGNED_SUITE_FILES = Object.freeze({
  catalog: Object.freeze([
    'tests/e2e/plugin_market.mjs',
    'tests/e2e/plugin_local_market.mjs',
    'tests/e2e/plugin_first_boot.mjs',
    'tests/e2e/plugin_profiles.mjs',
    'tests/e2e/tiers/tier2_core_store.test.mjs',
  ]),
  'tools-e2e': Object.freeze([
    'tests/e2e/plugin_workspace.mjs',
    'tests/e2e/plugin_process_upgrade.mjs',
    'tests/e2e/plugin_mcp_upgrade.mjs',
    'tests/e2e/plugin_workspace_upgrade.mjs',
    'tests/e2e/plugin_bot_workspace.mjs',
  ]),
  sessions: Object.freeze([
    'tests/e2e/plugin_stream_upgrade.mjs',
    'tests/e2e/plugin_plan_upgrade.mjs',
    'tests/e2e/plugin_workflow_upgrade.mjs',
    'tests/e2e/plugin_cloud_state.mjs',
    'tests/e2e/plugin_cloud_edge.mjs',
    'tests/e2e/plugin_memory_upgrade.mjs',
    'tests/e2e/plugin_deliverables.mjs',
  ]),
  automation: Object.freeze([
    'tests/e2e/plugin_bot_upgrade.mjs',
    'tests/e2e/plugin_bot_autonomy.mjs',
    'tests/e2e/plugin_bot_agent_upgrade.mjs',
    'tests/e2e/plugin_bot_acp_upgrade.mjs',
    'tests/e2e/plugin_subagents.mjs',
    'tests/e2e/plugin_tasks.mjs',
    'tests/e2e/plugin_schedule_upgrade.mjs',
  ]),
});

export const E2E_TEST_OWNER = new Map(
  Object.entries(SIGNED_SUITE_FILES).flatMap(([suite, files]) => files.map((file) => [file, suite])),
);

// plugin_market.mjs in catalog packs, signs, indexes, and installs every official plugin,
// so every official plugin always exercises catalog plus its functional E2E suites.
export const PLUGIN_E2E_SUITES = Object.freeze({
  'agistack.agent-runtime': Object.freeze(['catalog', 'tools-e2e', 'sessions', 'automation']),
  'agistack.bot': Object.freeze(['catalog', 'tools-e2e', 'sessions', 'automation']),
  'agistack.bot-acp': Object.freeze(['catalog', 'automation']),
  'agistack.bot-agent-bridge': Object.freeze(['catalog', 'automation']),
  'agistack.browser': Object.freeze(['catalog', 'tools-e2e']),
  'agistack.cloud-edge': Object.freeze(['catalog', 'sessions']),
  'agistack.cloud-sandbox': Object.freeze(['catalog']),
  'agistack.cua': Object.freeze(['catalog', 'tools-e2e']),
  'agistack.deliverables': Object.freeze(['catalog', 'tools-e2e', 'sessions']),
  'agistack.dev-workspace': Object.freeze(['catalog', 'tools-e2e', 'sessions']),
  'agistack.llm-router': Object.freeze(['catalog', 'tools-e2e', 'sessions', 'automation']),
  'agistack.lsp': Object.freeze(['catalog', 'tools-e2e']),
  'agistack.mcp': Object.freeze(['catalog', 'tools-e2e']),
  'agistack.memory-graph': Object.freeze(['catalog', 'tools-e2e', 'sessions']),
  'agistack.observability': Object.freeze(['catalog']),
  'agistack.orchestration': Object.freeze(['catalog', 'sessions', 'automation']),
  'agistack.plan-todo': Object.freeze(['catalog', 'tools-e2e', 'sessions', 'automation']),
  'agistack.plugin-tools': Object.freeze(['catalog']),
  'agistack.ptc-wasm': Object.freeze(['catalog', 'tools-e2e', 'sessions']),
  'agistack.rightbar': Object.freeze(['catalog', 'sessions']),
  'agistack.skills-rules': Object.freeze(['catalog', 'tools-e2e']),
  'agistack.subagent-team': Object.freeze(['catalog', 'automation']),
  'agistack.tools-workspace': Object.freeze(['catalog', 'tools-e2e', 'sessions', 'automation']),
  'agistack.workflows': Object.freeze(['catalog', 'sessions', 'automation']),
});

function toPosix(rel) {
  return rel.split(path.sep).join('/');
}

function walkRustFiles(dir, out = []) {
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walkRustFiles(full, out);
    else if (entry.isFile() && entry.name.endsWith('.rs')) out.push(full);
  }
  return out;
}

function normalizeDir(p) {
  return toPosix(path.posix.normalize(p)).replace(/\/+$/, '');
}

function resolveDepSpec(crateDir, depKey, spec, workspaceDeps) {
  let effective = spec;
  if (spec && typeof spec === 'object' && spec.workspace === true) {
    const inherited = workspaceDeps[depKey];
    if (inherited && typeof inherited === 'object') {
      effective = { ...inherited, ...spec };
      if (inherited.path) {
        return {
          packageName: inherited.package ?? depKey,
          pathDir: normalizeDir(inherited.path),
        };
      }
    } else if (typeof inherited === 'string') {
      return { packageName: depKey, pathDir: null };
    }
  }
  if (!effective || typeof effective !== 'object') {
    return { packageName: depKey, pathDir: null };
  }
  const packageName = effective.package ?? depKey;
  const pathDir = typeof effective.path === 'string'
    ? normalizeDir(path.posix.join(crateDir, effective.path))
    : null;
  return { packageName, pathDir };
}

function collectTables(toml, section) {
  const tables = [];
  if (toml[section] && typeof toml[section] === 'object') {
    tables.push(toml[section]);
  }
  if (toml.target && typeof toml.target === 'object') {
    for (const targetTable of Object.values(toml.target)) {
      if (targetTable && typeof targetTable === 'object' && targetTable[section] && typeof targetTable[section] === 'object') {
        tables.push(targetTable[section]);
      }
    }
  }
  return tables;
}

export function tsOutputGroupForCrateDir(crateDir) {
  const pluginMatch = crateDir.match(/^plugins\/([^/]+)\/contracts$/);
  if (pluginMatch) return `plugins/${pluginMatch[1]}/contracts/src/generated`;
  if (crateDir === 'crates/admin-contracts') return 'packages/admin-contracts/src/generated';
  return 'packages/plugin-contracts/src/generated';
}

export function tsOutputDirsForCrate(repoRoot, crateDir) {
  const dirs = new Set();
  if (repoRoot) {
    const srcDir = path.join(repoRoot, crateDir, 'src');
    for (const file of walkRustFiles(srcDir)) {
      const src = readFileSync(file, 'utf8');
      for (const match of src.matchAll(/\bexport_to\s*=\s*"([^"]+)"/g)) {
        const rawTarget = match[1];
        const target = rawTarget.endsWith('.ts') ? path.posix.dirname(rawTarget) : rawTarget;
        const resolved = normalizeDir(path.posix.join(crateDir, 'bindings', target));
        if (resolved && !resolved.startsWith('..')) dirs.add(resolved);
      }
    }
  }
  if (dirs.size === 0) {
    dirs.add(tsOutputGroupForCrateDir(crateDir));
  }
  return [...dirs].sort();
}

export function loadCargoWorkspaceGraph(repoRoot) {
  const rootTomlPath = path.join(repoRoot, 'Cargo.toml');
  const rootToml = parseToml(readFileSync(rootTomlPath, 'utf8'));
  const rawMembers = Array.isArray(rootToml?.workspace?.members) ? rootToml.workspace.members : [];
  const members = rawMembers.map((m) => normalizeDir(m));
  const workspaceDeps = rootToml?.workspace?.dependencies ?? {};

  const byDir = new Map();
  const byName = new Map();
  const normalDeps = new Map();
  const allDeps = new Map();
  const revAll = new Map();
  const tsRsCrates = new Set();
  const tsRsOutputDirsByCrate = new Map();

  for (const dir of members) {
    const manifestPath = path.join(repoRoot, dir, 'Cargo.toml');
    if (!existsSync(manifestPath)) continue;
    const toml = parseToml(readFileSync(manifestPath, 'utf8'));
    const name = toml?.package?.name;
    if (!name) continue;
    byDir.set(dir, { dir, name, toml });
    byName.set(name, dir);
    normalDeps.set(dir, new Set());
    allDeps.set(dir, new Set());
    revAll.set(dir, new Set());
  }

  for (const [dir, info] of byDir) {
    const normalSet = normalDeps.get(dir);
    const allSet = allDeps.get(dir);
    let usesTsRs = false;

    for (const section of ['dependencies', 'build-dependencies', 'dev-dependencies']) {
      const isDev = section === 'dev-dependencies';
      for (const table of collectTables(info.toml, section)) {
        for (const [depKey, spec] of Object.entries(table)) {
          const { packageName, pathDir } = resolveDepSpec(dir, depKey, spec, workspaceDeps);
          if (packageName === 'ts-rs') usesTsRs = true;
          const targetDir = pathDir && byDir.has(pathDir) ? pathDir : null;
          if (!targetDir) continue;
          allSet.add(targetDir);
          if (!isDev) normalSet.add(targetDir);
        }
      }
    }

    if (usesTsRs) {
      tsRsCrates.add(dir);
      tsRsOutputDirsByCrate.set(dir, new Set(tsOutputDirsForCrate(repoRoot, dir)));
    }
  }

  for (const [dir, deps] of allDeps) {
    for (const depDir of deps) {
      revAll.get(depDir)?.add(dir);
    }
  }

  const dirsByLongestPrefix = [...byDir.keys()].sort((a, b) => b.length - a.length || a.localeCompare(b));

  return {
    members: [...byDir.keys()],
    dirsByLongestPrefix,
    byDir,
    byName,
    normalDeps,
    allDeps,
    revAll,
    tsRsCrates,
    tsRsOutputDirsByCrate,
  };
}

export function findCrateDirForFile(graph, relPath) {
  const norm = toPosix(relPath);
  for (const dir of graph.dirsByLongestPrefix) {
    if (norm === dir || norm.startsWith(`${dir}/`)) {
      return dir;
    }
  }
  return null;
}

export function forwardClosure(
  graph,
  startDirs,
  { includeDev = false, stopAtPluginBackends = false, allowPluginBackends = [] } = {},
) {
  const allowed = new Set(allowPluginBackends);
  const visited = new Set();
  const queue = [];

  for (const dir of startDirs) {
    if (graph.byDir.has(dir) && !visited.has(dir)) {
      visited.add(dir);
      queue.push(dir);
    }
  }

  while (queue.length > 0) {
    const cur = queue.shift();
    const deps = includeDev ? graph.allDeps.get(cur) : graph.normalDeps.get(cur);
    if (!deps) continue;
    for (const next of deps) {
      if (
        stopAtPluginBackends
        && cur === 'apps/guest-adapters'
        && /^plugins\/[^/]+\/backend$/.test(next)
        && !allowed.has(next)
      ) {
        continue;
      }
      if (!visited.has(next)) {
        visited.add(next);
        queue.push(next);
      }
    }
  }

  return visited;
}

export function reverseClosure(graph, startDirs) {
  const visited = new Set();
  const queue = [];

  for (const dir of startDirs) {
    if (graph.byDir.has(dir) && !visited.has(dir)) {
      visited.add(dir);
      queue.push(dir);
    }
  }

  while (queue.length > 0) {
    const cur = queue.shift();
    for (const rev of graph.revAll.get(cur) ?? []) {
      if (!visited.has(rev)) {
        visited.add(rev);
        queue.push(rev);
      }
    }
  }

  return visited;
}

export function affectedE2eSuitesForPlugins(pluginIds) {
  const suites = new Set();
  const unmappedPlugins = [];
  for (const id of pluginIds) {
    const mapped = PLUGIN_E2E_SUITES[id];
    if (!mapped) {
      unmappedPlugins.push(id);
      continue;
    }
    for (const suite of mapped) suites.add(suite);
  }
  return { suites, unmappedPlugins };
}
