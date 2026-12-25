#!/usr/bin/env node
// Incremental CI impact planner computing affected jobs, Cargo crates, Wasm targets,
// ts-rs contract groups, and signed E2E suites. Fails closed to full mode on any ambiguity.
import { execFileSync } from 'node:child_process';
import { appendFileSync, existsSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import {
  E2E_TEST_OWNER,
  SIGNED_SUITE_NAMES,
  WASM_CORE_CRATES,
  WASM_GUEST_CRATES,
  affectedE2eSuitesForPlugins,
  findCrateDirForFile,
  forwardClosure,
  loadCargoWorkspaceGraph,
  reverseClosure,
} from './lib/ci-graph.mjs';

const HIGH_FANOUT_CRATE_THRESHOLD = 60;

const GLOBAL_FULL_FILES = new Set([
  'Cargo.toml',
  'Cargo.lock',
  'rust-toolchain.toml',
  '.node-version',
  'Makefile',
  '.github/workflows/ci.yml',
  'scripts/ci-impact.mjs',
  'scripts/lib/ci-graph.mjs',
  'scripts/plugin-governance/toml.mjs',
  'scripts/ci-run-wasm.mjs',
  'scripts/export-ts.mjs',
]);

const DOC_OR_META_PATTERNS = [
  /^docs\//,
  /^[^/]+\.md$/,
  /^LICENSE(?:\.[^/]+)?$/,
  /^\.(?:editorconfig|gitignore|gitattributes|env\.example|dockerignore|stitch\.json)$/,
  /^\.githooks\//,
  /^docker-compose\.yml$/,
  /^packages\/README\.md$/,
  /^\.github\/(?!workflows\/ci\.yml$)/,
];

const RUST_METADATA_SCRIPT_PATTERNS = [
  /^scripts\/plugin-workspace(?:\.test)?\.mjs$/,
  /^scripts\/export-ts(?:\.test)?\.mjs$/,
  /^scripts\/plugin-governance\.test\.mjs$/,
  /^scripts\/plugin-governance\/(?!policy-parity\.test\.mjs$|client-first(?:-regression)?\.test\.mjs$|contract-continuity\.test\.mjs$|publisher-gate(?:-releases)?\.test\.mjs$).+\.mjs$/,
  /^scripts\/desktop-update-manifest\.mjs$/,
  /^tests\/e2e\/lib\/(?:static_audit|source_parsers)\.mjs$/,
];

const SHARED_E2E_INFRA_PATTERNS = [
  /^tests\/e2e\/lib\//,
  /^profiles\//,
  /^schemas\//,
  /^market\//,
  /^apps\/guest-adapters\/(?:src\/|Cargo\.toml$)/,
];

function toPosix(rel) {
  return rel.replace(/\\/g, '/').replace(/^\.\//, '');
}

function parseNullDelimitedNameStatus(buffer) {
  const tokens = buffer.toString('utf8').split('\0').filter((t) => t.length > 0);
  const files = new Set();
  for (let i = 0; i < tokens.length; i += 1) {
    const status = tokens[i];
    if (/^[RC]\d*$/.test(status)) {
      if (i + 2 < tokens.length) {
        files.add(toPosix(tokens[i + 1]));
        files.add(toPosix(tokens[i + 2]));
      }
      i += 2;
    } else if (i + 1 < tokens.length) {
      files.add(toPosix(tokens[i + 1]));
      i += 1;
    }
  }
  return [...files].sort();
}

export function resolveChangedFiles(repoRoot, { baseRef = '', headRef = 'HEAD', prMerge = false } = {}) {
  try {
    let rangeArgs;
    if (prMerge) {
      execFileSync('git', ['rev-parse', '--verify', '--quiet', 'HEAD^2'], {
        cwd: repoRoot,
        stdio: ['ignore', 'ignore', 'ignore'],
      });
      rangeArgs = ['HEAD^1', 'HEAD'];
    } else if (baseRef) {
      rangeArgs = [`${baseRef}...${headRef}`];
    } else {
      return { files: [], ok: false, reason: 'No git diff range specified' };
    }
    const raw = execFileSync(
      'git',
      ['-c', 'core.quotepath=false', 'diff', '--no-renames', '--name-status', '-z', ...rangeArgs],
      { cwd: repoRoot, maxBuffer: 16 * 1024 * 1024, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    return { files: parseNullDelimitedNameStatus(raw), ok: true, reason: 'git diff ok' };
  } catch (error) {
    return { files: [], ok: false, reason: error.message || 'git diff failed' };
  }
}

function buildFullPlan(reasons, changedFiles) {
  return {
    mode: 'full',
    reasons,
    changed_files_count: changedFiles.length,
    rust_scope: 'full',
    run_rust: true,
    run_rust_lint_wasm: true,
    rust_packages: [],
    run_script_rust_tests: true,
    run_export_ts: true,
    export_ts_scope: 'full',
    export_ts_packages: [],
    wasm_plan: {
      mode: 'full',
      core: true,
      guest_crates: [...WASM_GUEST_CRATES],
      observability_js: true,
      wasm_module_guest: true,
      parallel_records: true,
    },
    run_k8s: true,
    run_quickjs: true,
    run_bench: true,
    run_tools_rust: true,
    run_signed_catalog: true,
    run_signed_sessions: true,
    run_signed_automation: true,
    run_tools_e2e: true,
    run_plugin_host: true,
    run_frontend: true,
    frontend_scope: 'full',
    run_script_tests: true,
    run_market_programs: true,
  };
}

function anyInSet(iterable, targetSet) {
  for (const item of iterable) {
    if (targetSet.has(item)) return true;
  }
  return false;
}

export function planCiImpact({
  repoRoot,
  changedFiles = [],
  diffOk = true,
  eventName = 'pull_request',
  ref = '',
  labels = [],
  commitMessage = '',
  forceFull = false,
}) {
  const files = [...new Set(changedFiles.map(toPosix).filter(Boolean))].sort();
  const fullReasons = [];

  if (eventName !== 'pull_request') fullReasons.push(`event=${eventName}${ref ? ` (${ref})` : ''}`);
  if (forceFull) fullReasons.push('force_full flag enabled');
  if (labels.includes('ci:full')) fullReasons.push('PR label ci:full');
  if (/\[ci\s+full\]/i.test(commitMessage)) fullReasons.push('commit message [ci full]');
  if (!diffOk) fullReasons.push('git diff failed (fail-closed)');
  if (diffOk && files.length === 0) fullReasons.push('empty changed file list (fail-closed)');

  for (const file of files) {
    if (GLOBAL_FULL_FILES.has(file)) {
      fullReasons.push(`global build/workflow file changed: ${file}`);
    } else if (file.endsWith('/Cargo.toml') && !existsSync(path.join(repoRoot, file))) {
      fullReasons.push(`workspace crate manifest deleted: ${file}`);
    }
  }

  if (fullReasons.length > 0) {
    return buildFullPlan(fullReasons, files);
  }

  const graph = loadCargoWorkspaceGraph(repoRoot);
  for (const file of files) {
    if (file.endsWith('/Cargo.toml')) {
      const manifestDir = file.slice(0, -'/Cargo.toml'.length);
      if (!graph.byDir.has(manifestDir)) {
        return buildFullPlan([`unregistered crate manifest (fail-closed): ${file}`], files);
      }
    }
  }

  const reasons = [];
  const directCrates = new Set();
  const directPlugins = new Set();
  const signedSuites = new Set();

  let runScriptTests = false;
  let runScriptRustTests = false;
  let runWebFrontend = false;
  let runDesktopFrontend = false;
  let runK8s = false;
  let runQuickjs = false;
  let runExportTsFull = false;
  let runMarketPrograms = false;
  let runAllSigned = false;
  let runObsJsTest = false;
  const generatedDirsTouched = new Set();

  for (const file of files) {
    let classified = false;

    const crateDir = findCrateDirForFile(graph, file);
    if (crateDir) {
      directCrates.add(crateDir);
      classified = true;
    }

    if (file === 'crates/adapters-browser/assets/snapshot.js') {
      runDesktopFrontend = true;
      classified = true;
    }

    const pluginMatch = file.match(/^plugins\/(agistack\.[^/]+)\//);
    if (pluginMatch) {
      const pluginId = pluginMatch[1];
      directPlugins.add(pluginId);
      classified = true;
      if (file === `plugins/${pluginId}/agistack-plugin.toml`) {
        const backendDir = `plugins/${pluginId}/backend`;
        if (graph.byDir.has(backendDir)) directCrates.add(backendDir);
        runScriptRustTests = true;
        runScriptTests = true;
      }
      if (
        file === `plugins/${pluginId}/ui/package.json`
        || file === `plugins/${pluginId}/contracts/package.json`
        || file === `plugins/${pluginId}/backend/package.json`
      ) {
        runScriptRustTests = true;
        runScriptTests = true;
      }
      if (file === 'plugins/agistack.observability/tests/guest.mjs') {
        runObsJsTest = true;
      }
      if (
        /^plugins\/agistack\.[^/]+\/ui\//.test(file)
        || /(?:^|\/)(?:package\.json|tsconfig\.json)$/.test(file)
        || /\.(?:[cm]?[jt]sx?|css)$/.test(file)
      ) {
        runWebFrontend = true;
      }
      if (/^plugins\/agistack\.[^/]+\/contracts\/src\/generated\//.test(file)) {
        runWebFrontend = true;
        generatedDirsTouched.add(`plugins/${pluginId}/contracts/src/generated`);
      }
      if (pluginId === 'agistack.browser' || pluginId === 'agistack.lsp') {
        runMarketPrograms = true;
      }
    }

    if (file.startsWith('apps/desktop/')) {
      runDesktopFrontend = true;
      classified = true;
      if (file === 'apps/desktop/update-trusted-keys.json') {
        signedSuites.add('catalog');
        runScriptTests = true;
      }
    }

    if (/^(?:apps\/web\/|pnpm-lock\.yaml$|pnpm-workspace\.yaml$)/.test(file)) {
      runWebFrontend = true;
      classified = true;
      if (file.startsWith('apps/web/src/generated/')) {
        runExportTsFull = true;
      }
      if (file === 'pnpm-lock.yaml' || file === 'pnpm-workspace.yaml') {
        runQuickjs = true;
        runAllSigned = true;
        runScriptRustTests = true;
        runScriptTests = true;
      }
    }

    if (/^packages\/([^/]+)\//.test(file)) {
      const pkgDir = file.split('/')[1];
      runWebFrontend = true;
      classified = true;
      if (file.startsWith('packages/plugin-contracts/src/generated/')) {
        generatedDirsTouched.add('packages/plugin-contracts/src/generated');
      } else if (file.startsWith('packages/admin-contracts/src/generated/')) {
        generatedDirsTouched.add('packages/admin-contracts/src/generated');
      }
      if (pkgDir === 'plugin-sdk') {
        runQuickjs = true;
        runAllSigned = true;
        if (file === 'packages/plugin-sdk/package.json') {
          runScriptTests = true;
        }
      } else if (pkgDir === 'plugin-contracts') {
        runQuickjs = true;
        runAllSigned = true;
        if (file === 'packages/plugin-contracts/package.json') {
          runScriptRustTests = true;
          runScriptTests = true;
        }
      } else if (pkgDir === 'cua-repl') {
        directPlugins.add('agistack.cua');
        if (graph.byDir.has('crates/adapters-cua')) directCrates.add('crates/adapters-cua');
      } else if (!['admin-contracts', 'plugin-testkit'].includes(pkgDir)) {
        // Shared UI/bundler packages and any new unknown package fail closed on signed suites.
        runAllSigned = true;
      }
    }

    if (/^(?:charts\/|deploy\/)/.test(file)) {
      runK8s = true;
      classified = true;
    }

    if (/^Dockerfile(?:\.[^/]+)?$/.test(file)) {
      runK8s = true;
      runScriptTests = true;
      classified = true;
    }

    if (/^scripts\//.test(file)) {
      runScriptTests = true;
      classified = true;
      if (file.startsWith('scripts/lib/css-hygiene')) {
        runWebFrontend = true;
      }
      if (
        file.startsWith('scripts/desktop-')
        || file === 'scripts/lib/rfc2253-dn.mjs'
        || file === 'scripts/plugin-governance/client-readiness.mjs'
        || file === 'scripts/plugin-governance/semver.mjs'
      ) {
        runDesktopFrontend = true;
      }
      if (file.startsWith('scripts/check-k8s-chart') || file === 'scripts/lib/dockerfile-workspace.mjs') {
        runK8s = true;
      }
      if (
        file === 'scripts/check-market-publication.mjs'
        || file === 'scripts/plugin-local.mjs'
        || file === 'scripts/desktop-update-manifest.mjs'
        || file === 'scripts/plugin-governance/policy-parity.test.mjs'
        || (/^scripts\/plugin-governance\/[^/]+\.mjs$/.test(file) && !file.endsWith('.test.mjs'))
      ) {
        signedSuites.add('catalog');
      }
      if (file === 'scripts/plugin-programs.mjs' || file === 'scripts/lib/plugin-programs.test.mjs') {
        runMarketPrograms = true;
      }
      if (file === 'scripts/plugin-workspace.mjs') {
        runExportTsFull = true;
      }
      if (RUST_METADATA_SCRIPT_PATTERNS.some((re) => re.test(file))) {
        runScriptRustTests = true;
      }
    }

    if (file === '.github/workflows/plugin-programs.yml' || file === '.github/workflows/plugin-market-index.yml') {
      runMarketPrograms = true;
      classified = true;
    }

    if (
      file === 'apps/host/src/plugin_cli.rs'
      || file.startsWith('apps/host/src/plugin_cli/')
      || file === 'crates/plugins/src/program.rs'
    ) {
      runMarketPrograms = true;
    }

    if (SHARED_E2E_INFRA_PATTERNS.some((re) => re.test(file))) {
      runAllSigned = true;
      classified = true;
      if (file.startsWith('tests/e2e/lib/')) {
        runScriptTests = true;
      } else if (file.startsWith('profiles/')) {
        if (graph.byDir.has('crates/harness')) directCrates.add('crates/harness');
        if (graph.byDir.has('apps/host')) directCrates.add('apps/host');
      } else if (file.startsWith('schemas/')) {
        if (graph.byDir.has('apps/host')) directCrates.add('apps/host');
      } else if (file.startsWith('market/')) {
        if (graph.byDir.has('crates/plugins')) directCrates.add('crates/plugins');
      }
      if (RUST_METADATA_SCRIPT_PATTERNS.some((re) => re.test(file))) {
        runScriptRustTests = true;
        runExportTsFull = true;
      }
    }

    if (file === 'tests/e2e/cua/window_filter.test.mjs' || file === 'tests/e2e/cua/window_filter.mjs') {
      runScriptTests = true;
      classified = true;
    } else if (/^tests\/e2e\//.test(file) && !classified) {
      const owner = E2E_TEST_OWNER.get(file);
      if (owner) {
        signedSuites.add(owner);
      } else {
        // Non-CI or newly added E2E test: fail-closed on signed suites if under tests/e2e/.
        runAllSigned = true;
      }
      classified = true;
    }

    if (/^apps\/cua-helper\//.test(file)) {
      classified = true;
    }

    if (!classified && DOC_OR_META_PATTERNS.some((re) => re.test(file))) {
      classified = true;
    }

    if (!classified) {
      return buildFullPlan([`unclassified path (fail-closed): ${file}`], files);
    }
  }

  // Extra-Cargo test dependencies that read files or spawn binaries outside Cargo.toml edges.
  if (directCrates.has('crates/storage-pg') && graph.byDir.has('crates/saas-governance')) {
    directCrates.add('crates/saas-governance');
  }
  if (directCrates.has('apps/execd') && graph.byDir.has('tests/snapshots')) {
    directCrates.add('tests/snapshots');
  }

  const affectedRustDirs = reverseClosure(graph, directCrates);
  const affectedRustPackages = [...affectedRustDirs]
    .map((dir) => graph.byDir.get(dir)?.name)
    .filter(Boolean)
    .sort();

  // Propagate downstream plugin impacts from affected Rust plugin crates (e.g. plugin contracts).
  for (const dir of affectedRustDirs) {
    const match = dir.match(/^plugins\/(agistack\.[^/]+)\//);
    if (match) directPlugins.add(match[1]);
  }

  const { suites: pluginSuites, unmappedPlugins } = affectedE2eSuitesForPlugins(directPlugins);
  if (unmappedPlugins.length > 0) {
    return buildFullPlan([`unmapped plugin(s) (fail-closed): ${unmappedPlugins.join(', ')}`], files);
  }
  for (const suite of pluginSuites) signedSuites.add(suite);

  // Forward closures for specialized jobs.
  const benchClosure = forwardClosure(
    graph,
    ['tests/bench', 'apps/plugin-host', 'plugins/agistack.observability/backend', 'tests/bench/guest/backend'],
    { includeDev: true },
  );
  const toolsRustClosure = forwardClosure(
    graph,
    ['crates/plugins', 'plugins/agistack.plugin-tools/backend', 'plugins/agistack.llm-router/backend', 'apps/host'],
    {
      includeDev: false,
      stopAtPluginBackends: true,
      allowPluginBackends: ['plugins/agistack.plugin-tools/backend', 'plugins/agistack.llm-router/backend'],
    },
  );
  const hostPlatformClosure = forwardClosure(
    graph,
    ['apps/host', 'apps/plugin-host'],
    { includeDev: false, stopAtPluginBackends: true, allowPluginBackends: [] },
  );
  const browserMcpClosure = forwardClosure(graph, ['apps/browser-mcp'], { includeDev: false });
  const cuaMcpClosure = forwardClosure(graph, ['apps/cua-mcp'], { includeDev: false });
  const lspMcpClosure = forwardClosure(graph, ['apps/lsp-mcp'], { includeDev: false });
  const marketProgramsClosure = forwardClosure(graph, ['apps/browser-mcp', 'apps/lsp-mcp'], { includeDev: false });
  const operatorClosure = forwardClosure(graph, ['apps/operator'], { includeDev: true });
  const wasmCoreDirs = WASM_CORE_CRATES.map((n) => graph.byName.get(n)).filter(Boolean);
  const wasmCoreClosure = forwardClosure(graph, wasmCoreDirs, { includeDev: false });
  const wasmObsClosure = forwardClosure(graph, ['plugins/agistack.observability/backend'], { includeDev: false });
  const wasmModuleGuestClosure = forwardClosure(
    graph,
    ['crates/plugins', 'crates/ptc-wasm', 'apps/plugin-host', 'plugins/agistack.observability/backend', 'plugins/agistack.rightbar/backend'],
    {
      includeDev: false,
      stopAtPluginBackends: true,
      allowPluginBackends: ['plugins/agistack.observability/backend', 'plugins/agistack.rightbar/backend'],
    },
  );
  const wasmParallelRecordsClosure = forwardClosure(
    graph,
    ['crates/plugins', 'crates/ptc-wasm', 'plugins/agistack.deliverables/backend'],
    {
      includeDev: false,
      stopAtPluginBackends: true,
      allowPluginBackends: ['plugins/agistack.deliverables/backend'],
    },
  );
  const quickjsRustClosure = forwardClosure(
    graph,
    ['crates/plugins', 'crates/ptc-wasm'],
    { includeDev: false, stopAtPluginBackends: true, allowPluginBackends: [] },
  );

  if (anyInSet(directCrates, operatorClosure)) runK8s = true;
  if (anyInSet(directCrates, quickjsRustClosure)) {
    runQuickjs = true;
  }
  if (anyInSet(directCrates, marketProgramsClosure)) runMarketPrograms = true;

  const runBench = anyInSet(directCrates, benchClosure) || files.some((f) => f.startsWith('tests/bench/'));
  const runToolsRust = anyInSet(directCrates, toolsRustClosure);

  if (anyInSet(directCrates, hostPlatformClosure)) runAllSigned = true;
  if (anyInSet(directCrates, browserMcpClosure) || anyInSet(directCrates, cuaMcpClosure)) {
    signedSuites.add('tools-e2e');
  }
  if (anyInSet(directCrates, lspMcpClosure)) {
    signedSuites.add('catalog');
    signedSuites.add('tools-e2e');
  }
  if (runAllSigned) {
    for (const suite of SIGNED_SUITE_NAMES) signedSuites.add(suite);
  }

  // Export-TS incremental crate list.
  const exportTsCrates = new Set();
  for (const dir of affectedRustDirs) {
    if (graph.tsRsCrates.has(dir)) exportTsCrates.add(graph.byDir.get(dir).name);
  }
  if (generatedDirsTouched.size > 0) {
    for (const outDir of generatedDirsTouched) {
      let matchedAny = false;
      for (const [dir, outDirs] of graph.tsRsOutputDirsByCrate) {
        if (outDirs.has(outDir)) {
          exportTsCrates.add(graph.byDir.get(dir).name);
          matchedAny = true;
        }
      }
      if (!matchedAny) runExportTsFull = true;
    }
  }
  const runExportTs = runExportTsFull || exportTsCrates.size > 0;
  const exportTsScope = runExportTsFull ? 'full' : exportTsCrates.size > 0 ? 'scoped' : 'none';
  if (runExportTs) runWebFrontend = true;

  const runFrontend = runWebFrontend || runDesktopFrontend;
  const frontendScope = runWebFrontend ? 'full' : runDesktopFrontend ? 'desktop_only' : 'none';

  // Wasm incremental plan.
  const affectedRustPkgSet = new Set(affectedRustPackages);
  const wasmGuestCrates = WASM_GUEST_CRATES.filter((pkg) => affectedRustPkgSet.has(pkg));
  const wasmCore = anyInSet(directCrates, wasmCoreClosure);
  const wasmObsJs = runObsJsTest || anyInSet(directCrates, wasmObsClosure);
  const wasmModuleGuest = anyInSet(directCrates, wasmModuleGuestClosure);
  const wasmParallelRecords = anyInSet(directCrates, wasmParallelRecordsClosure);
  const hasAnyWasm = wasmCore || wasmGuestCrates.length > 0 || wasmObsJs || wasmModuleGuest || wasmParallelRecords;

  const escalateRustFull = affectedRustPackages.length >= HIGH_FANOUT_CRATE_THRESHOLD;
  const rustScope = escalateRustFull
    ? 'full'
    : affectedRustPackages.length > 0
      ? 'scoped'
      : 'none';
  const runRust = rustScope !== 'none' || runExportTs || runScriptRustTests;
  const runRustLintWasm = rustScope !== 'none' || hasAnyWasm || runK8s || runQuickjs;

  const wasmPlan = escalateRustFull
    ? {
      mode: 'full',
      core: true,
      guest_crates: [...WASM_GUEST_CRATES],
      observability_js: true,
      wasm_module_guest: true,
      parallel_records: true,
    }
    : {
      mode: hasAnyWasm ? 'incremental' : 'none',
      core: wasmCore,
      guest_crates: wasmGuestCrates,
      observability_js: wasmObsJs,
      wasm_module_guest: wasmModuleGuest,
      parallel_records: wasmParallelRecords,
    };

  if (directCrates.size > 0) reasons.push(`changed Rust crates (${directCrates.size}) -> affected (${affectedRustPackages.length})`);
  if (directPlugins.size > 0) reasons.push(`affected plugins: ${[...directPlugins].sort().join(', ')}`);
  if (frontendScope === 'desktop_only') reasons.push('desktop shell/release scripts impacted');
  else if (runFrontend) reasons.push('frontend/UI/contracts impacted');
  if (runK8s) reasons.push('k8s/operator impacted');
  if (runScriptTests) reasons.push('scripts changed');
  if (reasons.length === 0) reasons.push('docs/metadata-only change');

  const runSignedCatalog = signedSuites.has('catalog');
  const runSignedSessions = signedSuites.has('sessions');
  const runSignedAutomation = signedSuites.has('automation');
  const runToolsE2e = signedSuites.has('tools-e2e');

  return {
    mode: 'incremental',
    reasons,
    changed_files_count: files.length,
    rust_scope: rustScope,
    run_rust: runRust,
    run_rust_lint_wasm: runRustLintWasm,
    rust_packages: rustScope === 'scoped' ? affectedRustPackages : [],
    run_script_rust_tests: runScriptRustTests || rustScope !== 'none',
    run_export_ts: runExportTs,
    export_ts_scope: exportTsScope,
    export_ts_packages: exportTsScope === 'scoped' ? [...exportTsCrates].sort() : [],
    wasm_plan: wasmPlan,
    run_k8s: runK8s,
    run_quickjs: runQuickjs,
    run_bench: runBench,
    run_tools_rust: runToolsRust,
    run_signed_catalog: runSignedCatalog,
    run_signed_sessions: runSignedSessions,
    run_signed_automation: runSignedAutomation,
    run_tools_e2e: runToolsE2e,
    run_plugin_host: runSignedCatalog || runSignedSessions || runSignedAutomation || runToolsE2e,
    run_frontend: runFrontend,
    frontend_scope: frontendScope,
    run_script_tests: runScriptTests,
    run_market_programs: runMarketPrograms,
  };
}

export function formatGithubOutputs(plan) {
  const entries = {
    mode: plan.mode,
    rust_scope: plan.rust_scope,
    run_rust: String(plan.run_rust),
    run_rust_lint_wasm: String(plan.run_rust_lint_wasm),
    rust_packages: plan.rust_packages.join(','),
    run_script_rust_tests: String(plan.run_script_rust_tests),
    run_export_ts: String(plan.run_export_ts),
    export_ts_scope: plan.export_ts_scope,
    export_ts_packages: plan.export_ts_packages.join(','),
    wasm_plan_json: JSON.stringify(plan.wasm_plan),
    run_k8s: String(plan.run_k8s),
    run_quickjs: String(plan.run_quickjs),
    run_bench: String(plan.run_bench),
    run_tools_rust: String(plan.run_tools_rust),
    run_signed_catalog: String(plan.run_signed_catalog),
    run_signed_sessions: String(plan.run_signed_sessions),
    run_signed_automation: String(plan.run_signed_automation),
    run_tools_e2e: String(plan.run_tools_e2e),
    run_plugin_host: String(plan.run_plugin_host),
    run_frontend: String(plan.run_frontend),
    frontend_scope: plan.frontend_scope,
    run_script_tests: String(plan.run_script_tests),
    run_market_programs: String(plan.run_market_programs),
  };
  return `${Object.entries(entries).map(([k, v]) => `${k}=${v}`).join('\n')}\n`;
}

export function formatStepSummary(plan) {
  const rows = [
    ['rust', plan.run_rust ? (plan.rust_scope === 'scoped' ? `run (${plan.rust_packages.length} crates)` : `run (${plan.rust_scope})`) : 'skip'],
    ['rust-lint-wasm', plan.run_rust_lint_wasm ? (plan.rust_scope === 'scoped' ? `run (${plan.rust_packages.length} crates)` : `run (${plan.rust_scope})`) : 'skip'],
    ['wasm', plan.wasm_plan.mode === 'none' ? 'skip' : `${plan.wasm_plan.mode} (guests: ${plan.wasm_plan.guest_crates.length})`],
    ['export-ts', plan.run_export_ts ? `${plan.export_ts_scope}${plan.export_ts_packages.length ? ` (${plan.export_ts_packages.length} crates)` : ''}` : 'skip'],
    ['k8s', plan.run_k8s ? 'run' : 'skip'],
    ['quickjs', plan.run_quickjs ? 'run' : 'skip'],
    ['bench', plan.run_bench ? 'run' : 'skip'],
    ['tools-rust', plan.run_tools_rust ? 'run' : 'skip'],
    ['plugin-host', plan.run_plugin_host ? 'run' : 'skip'],
    ['signed-catalog', plan.run_signed_catalog ? 'run' : 'skip'],
    ['signed-sessions', plan.run_signed_sessions ? 'run' : 'skip'],
    ['signed-automation', plan.run_signed_automation ? 'run' : 'skip'],
    ['tools-e2e', plan.run_tools_e2e ? 'run' : 'skip'],
    ['frontend', plan.run_frontend ? `run (${plan.frontend_scope})` : 'skip'],
    ['script-tests', plan.run_script_tests ? 'run' : 'skip'],
    ['market-programs', plan.run_market_programs ? 'build' : 'skip'],
  ];
  const lines = [
    '### CI Impact Plan',
    '',
    `- Mode: \`${plan.mode}\` (changed files: ${plan.changed_files_count})`,
    `- Reasons: ${plan.reasons.join('; ')}`,
    '',
    '| Target | Action |',
    '| --- | --- |',
    ...rows.map(([name, action]) => `| \`${name}\` | ${action} |`),
    '',
  ];
  return `${lines.join('\n')}\n`;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      root: { type: 'string' },
      event: { type: 'string', default: process.env.GITHUB_EVENT_NAME ?? 'pull_request' },
      ref: { type: 'string', default: process.env.GITHUB_REF ?? '' },
      base: { type: 'string', default: '' },
      'pr-merge': { type: 'boolean', default: false },
      'changed-files': { type: 'string' },
      labels: { type: 'string', default: '' },
      'commit-message': { type: 'string', default: '' },
      'force-full': { type: 'boolean', default: false },
      'github-output': { type: 'string' },
      'step-summary': { type: 'string' },
      'json-out': { type: 'string' },
      'market-programs': { type: 'boolean', default: false },
    },
  });

  const repoRoot = values.root ? path.resolve(values.root) : process.cwd();
  let changedFiles = [];
  let diffOk = true;
  if (values['changed-files'] !== undefined) {
    changedFiles = values['changed-files'].split(',').map((s) => s.trim()).filter(Boolean);
  } else if (values.event === 'pull_request' || values.base || values['pr-merge']) {
    const resolved = resolveChangedFiles(repoRoot, {
      baseRef: values.base,
      prMerge: values['pr-merge'] || (!values.base && values.event === 'pull_request'),
    });
    changedFiles = resolved.files;
    diffOk = resolved.ok;
  }

  const plan = planCiImpact({
    repoRoot,
    changedFiles,
    diffOk,
    eventName: values.event,
    ref: values.ref,
    labels: values.labels.split(',').map((s) => s.trim()).filter(Boolean),
    commitMessage: values['commit-message'],
    forceFull: values['force-full'],
  });

  if (values['github-output']) {
    appendFileSync(values['github-output'], formatGithubOutputs(plan));
  }
  if (values['step-summary']) {
    appendFileSync(values['step-summary'], formatStepSummary(plan));
  }
  if (values['json-out']) {
    writeFileSync(values['json-out'], `${JSON.stringify(plan, null, 2)}\n`);
  }

  if (values['market-programs']) {
    process.stdout.write(`${plan.run_market_programs ? 'build' : 'skip'}\n`);
  } else {
    process.stdout.write(`${JSON.stringify(plan, null, 2)}\n`);
  }
}
