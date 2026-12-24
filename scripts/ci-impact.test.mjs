import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  E2E_TEST_OWNER,
  PLUGIN_E2E_SUITES,
  SIGNED_SUITE_FILES,
  WASM_CORE_CRATES,
  WASM_GUEST_CRATES,
  affectedE2eSuitesForPlugins,
  findCrateDirForFile,
  forwardClosure,
  loadCargoWorkspaceGraph,
  reverseClosure,
} from './lib/ci-graph.mjs';
import {
  formatGithubOutputs,
  formatStepSummary,
  planCiImpact,
  resolveChangedFiles,
} from './ci-impact.mjs';
import { buildWasmCommands } from './ci-run-wasm.mjs';

const REPO_ROOT = fileURLToPath(new URL('..', import.meta.url));

function makeTempRepo(t) {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'agistack-ci-graph-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function writeFile(root, rel, content) {
  const abs = path.join(root, rel);
  mkdirSync(path.dirname(abs), { recursive: true });
  writeFileSync(abs, content);
}

function git(cwd, args) {
  return execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
}

test('loadCargoWorkspaceGraph resolves workspace-inherited, target-cfg, normal, and dev edges plus longest-prefix matching', (t) => {
  const root = makeTempRepo(t);
  writeFile(root, 'Cargo.toml', `
[workspace]
resolver = "2"
members = [
  "crates/core",
  "crates/api",
  "crates/helper",
  "apps/guest-adapters",
  "apps/host",
  "plugins/agistack.alpha/backend",
  "plugins/agistack.beta/backend",
  "tests/bench",
  "tests/bench/guest/backend",
]

[workspace.dependencies]
core-lib = { package = "demo-core", path = "crates/core" }
`);
  writeFile(root, 'crates/core/Cargo.toml', '[package]\nname = "demo-core"\nversion = "0.1.0"\nedition = "2021"\n');
  writeFile(root, 'crates/api/Cargo.toml', `
[package]
name = "demo-api"
version = "0.1.0"\nedition = "2021"
[dependencies]
core-lib.workspace = true
ts-rs = "10"
[dev-dependencies]
demo-helper = { path = "../helper" }
`);
  writeFile(root, 'crates/helper/Cargo.toml', '[package]\nname = "demo-helper"\nversion = "0.1.0"\nedition = "2021"\n');
  writeFile(root, 'plugins/agistack.alpha/backend/Cargo.toml', `
[package]
name = "demo-alpha"
version = "0.1.0"
edition = "2021"
[target.'cfg(unix)'.dependencies]
demo-core = { path = "../../../crates/core" }
`);
  writeFile(root, 'plugins/agistack.beta/backend/Cargo.toml', '[package]\nname = "demo-beta"\nversion = "0.1.0"\nedition = "2021"\n');
  writeFile(root, 'apps/guest-adapters/Cargo.toml', `
[package]
name = "demo-guest-adapters"
version = "0.1.0"
edition = "2021"
[dependencies]
demo-core = { path = "../../crates/core" }
demo-alpha = { path = "../../plugins/agistack.alpha/backend", optional = true }
demo-beta = { path = "../../plugins/agistack.beta/backend", optional = true }
`);
  writeFile(root, 'apps/host/Cargo.toml', `
[package]
name = "demo-host"
version = "0.1.0"
edition = "2021"
[dependencies]
demo-guest-adapters = { path = "../guest-adapters" }
demo-api = { path = "../../crates/api" }
`);
  writeFile(root, 'tests/bench/Cargo.toml', '[package]\nname = "demo-bench"\nversion = "0.1.0"\nedition = "2021"\n');
  writeFile(root, 'tests/bench/guest/backend/Cargo.toml', '[package]\nname = "demo-bench-guest"\nversion = "0.1.0"\nedition = "2021"\n');

  const graph = loadCargoWorkspaceGraph(root);
  assert.equal(graph.members.length, 9);
  assert.deepEqual([...graph.tsRsCrates].sort(), ['crates/api']);

  assert.equal(findCrateDirForFile(graph, 'tests/bench/guest/backend/src/lib.rs'), 'tests/bench/guest/backend');
  assert.equal(findCrateDirForFile(graph, 'tests/bench/src/main.rs'), 'tests/bench');
  assert.equal(findCrateDirForFile(graph, 'docs/readme.md'), null);

  assert.deepEqual([...reverseClosure(graph, ['crates/helper'])].sort(), [
    'apps/host',
    'crates/api',
    'crates/helper',
  ]);
  assert.ok(reverseClosure(graph, ['crates/core']).has('plugins/agistack.alpha/backend'));

  const isolatedHost = forwardClosure(graph, ['apps/host'], {
    includeDev: false,
    stopAtPluginBackends: true,
    allowPluginBackends: ['plugins/agistack.alpha/backend'],
  });
  assert.ok(isolatedHost.has('apps/host'));
  assert.ok(isolatedHost.has('apps/guest-adapters'));
  assert.ok(isolatedHost.has('crates/core'));
  assert.ok(isolatedHost.has('crates/api'));
  assert.ok(!isolatedHost.has('crates/helper'));
  assert.ok(isolatedHost.has('plugins/agistack.alpha/backend'));
  assert.ok(!isolatedHost.has('plugins/agistack.beta/backend'));
});

test('real repository graph stays synced with Makefile wasm crates, E2E suite files, and official plugins', () => {
  const graph = loadCargoWorkspaceGraph(REPO_ROOT);
  assert.equal(graph.members.length >= 80, true);
  assert.equal(graph.tsRsCrates.size >= 15, true);

  const officialPlugins = readdirSync(path.join(REPO_ROOT, 'plugins'))
    .filter((d) => d.startsWith('agistack.') && existsSync(path.join(REPO_ROOT, 'plugins', d, 'agistack-plugin.toml')))
    .sort();
  assert.deepEqual(Object.keys(PLUGIN_E2E_SUITES).sort(), officialPlugins);

  const checkUnknown = affectedE2eSuitesForPlugins(['agistack.future-plugin']);
  assert.deepEqual(checkUnknown.unmappedPlugins, ['agistack.future-plugin']);

  const makefile = readFileSync(path.join(REPO_ROOT, 'Makefile'), 'utf8');
  for (const suite of ['catalog', 'tools-e2e', 'sessions', 'automation']) {
    const match = makefile.match(new RegExp(`^test-plugin-${suite}:[^\\n]*\\n((?:\\t[^\\n]*\\n)+)`, 'm'));
    assert.ok(match, `Missing Makefile recipe for test-plugin-${suite}`);
    const referenced = [...match[1].matchAll(/\btests\/e2e\/[^\s]+\.(?:mjs|test\.mjs)\b/g)]
      .map((m) => m[0])
      .sort();
    assert.deepEqual([...SIGNED_SUITE_FILES[suite]].sort(), referenced);
    for (const file of referenced) {
      assert.equal(E2E_TEST_OWNER.get(file), suite);
    }
  }

  const wasmMatch = makefile.match(/^wasm:\n((?:\t[^\n]*\n)+)/m);
  assert.ok(wasmMatch, 'Missing Makefile wasm target');
  const wasmLines = wasmMatch[1].split('\n');
  const coreLine = wasmLines.find((l) => l.includes('agistack-core') && l.includes('--target wasm32-unknown-unknown'));
  const guestLine = wasmLines.find((l) => l.includes('agistack-plugin-sdk') && l.includes('--no-default-features --target wasm32-unknown-unknown'));
  assert.ok(coreLine && guestLine);
  const extractPkgs = (line) => [...line.matchAll(/-p\s+([a-z0-9-]+)/g)].map((m) => m[1]).sort();
  assert.deepEqual([...WASM_CORE_CRATES].sort(), extractPkgs(coreLine));
  assert.deepEqual([...WASM_GUEST_CRATES].sort(), extractPkgs(guestLine));
});

test('planCiImpact skips heavy jobs for docs-only, pure-script, web-only, and desktop-only PRs', () => {
  const docs = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['docs/ci-performance.md', 'README.md'] });
  assert.equal(docs.mode, 'incremental');
  assert.equal(docs.run_rust, false);
  assert.equal(docs.run_bench, false);
  assert.equal(docs.run_tools_rust, false);
  assert.equal(docs.run_plugin_host, false);
  assert.equal(docs.run_signed_catalog, false);
  assert.equal(docs.run_signed_sessions, false);
  assert.equal(docs.run_signed_automation, false);
  assert.equal(docs.run_tools_e2e, false);
  assert.equal(docs.run_frontend, false);
  assert.equal(docs.run_script_tests, false);
  assert.equal(docs.run_market_programs, false);

  const pureScript = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['scripts/ci-timings.mjs'] });
  assert.equal(pureScript.mode, 'incremental');
  assert.equal(pureScript.run_script_tests, true);
  assert.equal(pureScript.run_rust, false);
  assert.equal(pureScript.run_frontend, false);
  assert.equal(pureScript.run_plugin_host, false);
  assert.equal(pureScript.run_market_programs, false);

  const marketScript = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['scripts/check-market-publication.mjs'] });
  assert.equal(marketScript.mode, 'incremental');
  assert.equal(marketScript.run_script_tests, true);
  assert.equal(marketScript.run_signed_catalog, true);
  assert.equal(marketScript.run_plugin_host, true);
  assert.equal(marketScript.run_signed_sessions, false);
  assert.equal(marketScript.run_market_programs, false);

  const web = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/web/src/App.tsx'] });
  assert.equal(web.mode, 'incremental');
  assert.equal(web.run_frontend, true);
  assert.equal(web.run_rust, false);
  assert.equal(web.run_bench, false);
  assert.equal(web.run_plugin_host, false);
  assert.equal(web.run_tools_rust, false);

  const desktop = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/desktop/package.json'] });
  assert.equal(desktop.mode, 'incremental');
  assert.equal(desktop.run_frontend, true);
  assert.equal(desktop.run_rust, false);
  assert.equal(desktop.run_plugin_host, false);
});

test('planCiImpact scopes low-blast Rust crates, K8s operator, and single plugins precisely', () => {
  const saas = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['crates/saas-governance/src/lib.rs'] });
  assert.equal(saas.mode, 'incremental');
  assert.equal(saas.run_rust, true);
  assert.equal(saas.rust_scope, 'scoped');
  assert.deepEqual(saas.rust_packages, ['agistack-host', 'agistack-saas-governance']);
  assert.equal(saas.wasm_plan.mode, 'none');
  assert.equal(saas.run_export_ts, false);
  assert.equal(saas.run_k8s, false);
  assert.equal(saas.run_bench, false);
  assert.equal(saas.run_tools_rust, true);
  assert.equal(saas.run_plugin_host, true);
  assert.equal(saas.run_frontend, false);
  assert.equal(saas.run_market_programs, false);

  const operator = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/operator/src/main.rs'] });
  assert.equal(operator.mode, 'incremental');
  assert.equal(operator.run_rust, true);
  assert.equal(operator.rust_scope, 'scoped');
  assert.deepEqual(operator.rust_packages, ['agistack-operator']);
  assert.equal(operator.run_k8s, true);
  assert.equal(operator.run_bench, false);
  assert.equal(operator.run_tools_rust, false);
  assert.equal(operator.run_plugin_host, false);
  assert.equal(operator.run_frontend, false);

  const botAcp = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['plugins/agistack.bot-acp/backend/src/lib.rs'] });
  assert.equal(botAcp.mode, 'incremental');
  assert.equal(botAcp.run_rust, true);
  assert.equal(botAcp.rust_scope, 'scoped');
  assert.ok(botAcp.rust_packages.includes('agistack-bot-acp'));
  assert.ok(botAcp.rust_packages.includes('agistack-host'));
  assert.ok(botAcp.rust_packages.length <= 5);
  assert.equal(botAcp.wasm_plan.mode, 'incremental');
  assert.deepEqual(botAcp.wasm_plan.guest_crates, ['agistack-bot-acp']);
  assert.equal(botAcp.wasm_plan.core, false);
  assert.equal(botAcp.run_bench, false);
  assert.equal(botAcp.run_tools_rust, false);
  assert.equal(botAcp.run_signed_catalog, true);
  assert.equal(botAcp.run_signed_automation, true);
  assert.equal(botAcp.run_signed_sessions, false);
  assert.equal(botAcp.run_tools_e2e, false);
  assert.equal(botAcp.run_plugin_host, true);
  assert.equal(botAcp.run_frontend, false);
  assert.equal(botAcp.run_market_programs, false);

  const cuaContract = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['plugins/agistack.cua/contracts/src/lib.rs'] });
  assert.equal(cuaContract.mode, 'incremental');
  assert.equal(cuaContract.run_export_ts, true);
  assert.equal(cuaContract.export_ts_scope, 'scoped');
  assert.deepEqual(cuaContract.export_ts_packages, ['agistack-cua-contracts']);
  assert.equal(cuaContract.run_frontend, true);
  assert.equal(cuaContract.run_signed_catalog, true);
  assert.equal(cuaContract.run_tools_e2e, true);
  assert.equal(cuaContract.run_signed_sessions, false);
  assert.equal(cuaContract.run_signed_automation, false);
  assert.equal(cuaContract.run_market_programs, false);

  const browserMcp = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/browser-mcp/src/main.rs'] });
  assert.equal(browserMcp.mode, 'incremental');
  assert.equal(browserMcp.run_market_programs, true);
  assert.equal(browserMcp.run_tools_e2e, true);
  assert.equal(browserMcp.run_plugin_host, true);
  assert.equal(browserMcp.run_signed_catalog, false);
  assert.equal(browserMcp.run_signed_sessions, false);
  assert.equal(browserMcp.run_signed_automation, false);
  assert.equal(browserMcp.run_bench, false);

  const pluginUi = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['plugins/agistack.memory-graph/ui/src/index.tsx'] });
  assert.equal(pluginUi.mode, 'incremental');
  assert.equal(pluginUi.run_rust, false);
  assert.equal(pluginUi.run_frontend, true);
  assert.equal(pluginUi.run_signed_catalog, true);
  assert.equal(pluginUi.run_signed_sessions, true);
  assert.equal(pluginUi.run_tools_e2e, true);
  assert.equal(pluginUi.run_signed_automation, false);
  assert.equal(pluginUi.run_plugin_host, true);
});

test('planCiImpact fails closed to full mode on main push, overrides, global files, high fanout, or unknown/empty inputs', () => {
  const mainPush = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['docs/ci-performance.md'], eventName: 'push', ref: 'refs/heads/main' });
  assert.equal(mainPush.mode, 'full');
  assert.equal(mainPush.run_rust, true);
  assert.equal(mainPush.rust_scope, 'full');
  assert.equal(mainPush.run_bench, true);
  assert.equal(mainPush.run_tools_rust, true);
  assert.equal(mainPush.run_signed_catalog, true);
  assert.equal(mainPush.run_signed_sessions, true);
  assert.equal(mainPush.run_signed_automation, true);
  assert.equal(mainPush.run_tools_e2e, true);
  assert.equal(mainPush.run_frontend, true);
  assert.equal(mainPush.run_market_programs, true);

  for (const input of [
    { changedFiles: ['docs/a.md'], labels: ['ci:full'] },
    { changedFiles: ['docs/a.md'], commitMessage: 'docs: tweak [ci full]' },
    { changedFiles: ['docs/a.md'], forceFull: true },
    { changedFiles: [], diffOk: true },
    { changedFiles: ['docs/a.md'], diffOk: false },
    { changedFiles: ['Cargo.lock'] },
    { changedFiles: ['Makefile'] },
    { changedFiles: ['.github/workflows/ci.yml'] },
    { changedFiles: ['scripts/ci-impact.mjs'] },
    { changedFiles: ['brand-new-top-level/foo.rs'] },
    { changedFiles: ['plugins/agistack.unmapped-new/backend/src/lib.rs'] },
  ]) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, ...input });
    assert.equal(plan.mode, 'full', `Expected full mode for ${JSON.stringify(input)}`);
  }

  // High fanout core crate escalates Rust scope to full workspace.
  const core = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['crates/core/src/lib.rs'] });
  assert.equal(core.rust_scope, 'full');
  assert.equal(core.run_bench, true);
  assert.equal(core.run_tools_rust, true);
  assert.equal(core.run_market_programs, true);

  // Outputs & step summary format cleanly without emojis.
  const outputs = formatGithubOutputs(core);
  assert.match(outputs, /^rust_scope=full$/m);
  const summary = formatStepSummary(core);
  assert.match(summary, /CI Impact Plan/);
});

test('resolveChangedFiles captures renames (both paths), deletions, and non-ASCII paths from PR merge commit and fails closed without HEAD^2', (t) => {
  const root = makeTempRepo(t);
  git(root, ['init', '--initial-branch=main']);
  git(root, ['config', 'user.email', 'test@agistack.test']);
  git(root, ['config', 'user.name', 'Test']);
  writeFile(root, 'crates/old.rs', 'pub fn old() {}\n');
  writeFile(root, 'crates/remove.rs', 'pub fn del() {}\n');
  git(root, ['add', '-A']);
  git(root, ['commit', '-m', 'base']);

  // Single-parent commit cannot use prMerge mode -> fails closed.
  const noMerge = resolveChangedFiles(root, { prMerge: true });
  assert.equal(noMerge.ok, false);

  // Create a synthetic PR merge commit with rename, deletion, and non-ASCII file.
  git(root, ['checkout', '-b', 'pr-branch']);
  git(root, ['mv', 'crates/old.rs', 'crates/renamed.rs']);
  git(root, ['rm', 'crates/remove.rs']);
  writeFile(root, 'docs/中文 笔记.md', '# note\n');
  git(root, ['add', '-A']);
  git(root, ['commit', '-m', 'pr changes']);
  git(root, ['checkout', 'main']);
  git(root, ['merge', '--no-ff', 'pr-branch', '-m', 'Merge PR']);

  const merged = resolveChangedFiles(root, { prMerge: true });
  assert.equal(merged.ok, true);
  assert.ok(merged.files.includes('crates/old.rs'));
  assert.ok(merged.files.includes('crates/renamed.rs'));
  assert.ok(merged.files.includes('crates/remove.rs'));
  assert.ok(merged.files.includes('docs/中文 笔记.md'));
});

test('buildWasmCommands emits minimal targeted commands for incremental plans and full commands for full plans', () => {
  assert.deepEqual(
    buildWasmCommands({ mode: 'none', core: false, guest_crates: [], observability_js: false, wasm_module_guest: false, parallel_records: false }, '/repo/target'),
    [],
  );

  const singleGuest = buildWasmCommands({
    mode: 'incremental',
    core: false,
    guest_crates: ['agistack-bot-acp'],
    observability_js: false,
    wasm_module_guest: false,
    parallel_records: false,
  }, '/repo/target');
  assert.equal(singleGuest.length, 1);
  assert.equal(singleGuest[0].cmd, 'cargo');
  assert.deepEqual(singleGuest[0].args, ['build', '--locked', '-p', 'agistack-bot-acp', '--no-default-features', '--target', 'wasm32-unknown-unknown']);

  const recordsOnly = buildWasmCommands({
    mode: 'incremental',
    core: false,
    guest_crates: [],
    observability_js: false,
    wasm_module_guest: false,
    parallel_records: true,
  }, '/repo/target');
  assert.equal(recordsOnly.length, 2);
  assert.ok(recordsOnly[0].args.includes('agistack-deliverables'));
  assert.equal(recordsOnly[1].env.AGISTACK_TEST_RECORDS, '/repo/target/wasm32-unknown-unknown/debug/agistack_deliverables.wasm');

  const full = buildWasmCommands({
    mode: 'full',
    core: true,
    guest_crates: [...WASM_GUEST_CRATES],
    observability_js: true,
    wasm_module_guest: true,
    parallel_records: true,
  }, '/repo/target');
  assert.ok(full.some((c) => c.cmd === 'node' && c.args.includes('plugins/agistack.observability/tests/guest.mjs')));
  assert.ok(full.some((c) => c.args.includes('wasm_module_guest') && c.env.AGISTACK_TEST_RIGHTBAR.endsWith('agistack_rightbar.wasm')));
  assert.ok(full.some((c) => c.args.includes('parallel_records') && c.env.AGISTACK_TEST_RECORDS.endsWith('agistack_deliverables.wasm')));

  assert.throws(() => buildWasmCommands({ mode: 'bogus' }, '/repo/target'), /Unsupported wasm_plan mode/);
});

test('planCiImpact covers extra-Cargo include_str! deps, ignored integration tests, and fail-closed loopholes', () => {
  // Finding #2: cargo-tree governance test and its deps trigger rust script tests, not pure-Node plan.
  const invTest = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['scripts/plugin-governance/inventory-deps.test.mjs'] });
  assert.equal(invTest.run_rust, true);
  assert.equal(invTest.run_script_rust_tests, true);

  // Finding #3: extra-Cargo compile-time / test-time files.
  const obsManifest = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['plugins/agistack.observability/agistack-plugin.toml'] });
  assert.equal(obsManifest.run_rust, true);
  assert.equal(obsManifest.wasm_plan.wasm_module_guest, true);
  assert.equal(obsManifest.run_bench, true);

  const prof = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['profiles/cloud.yaml'] });
  assert.equal(prof.run_rust, true);
  assert.ok(prof.rust_packages.includes('agistack-harness'));
  assert.ok(prof.rust_packages.includes('agistack-host'));

  const schema = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['schemas/agistack-plugin.schema.json'] });
  assert.equal(schema.run_rust, true);
  assert.ok(schema.rust_packages.includes('agistack-host'));

  const mkt = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['market/sources.yaml'] });
  assert.equal(mkt.run_rust, true);
  assert.ok(mkt.rust_packages.includes('agistack-plugins'));

  const pgMig = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['crates/storage-pg/migrations/0015_admin.sql'] });
  assert.ok(pgMig.rust_packages.includes('agistack-saas-governance'));

  const cuaRepl = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['packages/cua-repl/index.mjs'] });
  assert.equal(cuaRepl.run_rust, true);
  assert.ok(cuaRepl.rust_packages.includes('agistack-adapters-cua'));

  const execd = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/execd/src/main.rs'] });
  assert.ok(execd.rust_packages.includes('agistack-snapshots'));

  // Finding #4: quickjs_sdk and parallel_records closures.
  const quickjsTest = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['crates/plugins/tests/quickjs_sdk.rs'] });
  assert.equal(quickjsTest.run_quickjs, true);
  const pkgContracts = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['packages/plugin-contracts/src/index.ts'] });
  assert.equal(pkgContracts.run_quickjs, true);
  const ptc = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['crates/ptc-wasm/src/lib.rs'] });
  assert.equal(ptc.wasm_plan.parallel_records, true);
  assert.equal(ptc.wasm_plan.wasm_module_guest, true);

  // Finding #6: generated dir & unregistered Cargo.toml fail-closed rules.
  const webGen = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['apps/web/src/generated/Rogue.ts'] });
  assert.equal(webGen.run_rust, true);
  assert.equal(webGen.run_export_ts, true);
  assert.equal(webGen.export_ts_scope, 'full');

  const unownedPluginGen = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['plugins/agistack.rightbar/contracts/src/generated/Rogue.ts'],
  });
  assert.equal(unownedPluginGen.run_export_ts, true);
  assert.equal(unownedPluginGen.export_ts_scope, 'full');

  const unregManifest = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['plugins/agistack.rightbar/contracts/Cargo.toml'],
  });
  assert.equal(unregManifest.mode, 'full');

  // Finding #7: transitive catalog imports, plugin package.json/JS frontend trigger, unknown packages/*.
  const govGate = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['scripts/plugin-governance/publisher-gate.mjs'] });
  assert.equal(govGate.run_signed_catalog, true);
  assert.equal(govGate.run_plugin_host, true);

  const pluginContractPkg = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['plugins/agistack.bot/contracts/package.json'] });
  assert.equal(pluginContractPkg.run_frontend, true);

  const unknownPkg = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['packages/brand-new-pkg/src/index.ts'] });
  assert.equal(unknownPkg.run_signed_catalog, true);
  assert.equal(unknownPkg.run_signed_sessions, true);
  assert.equal(unknownPkg.run_signed_automation, true);
  assert.equal(unknownPkg.run_tools_e2e, true);

  // Finding #8: market-programs covers plugin_cli, program.rs, and plugin-market-index.yml.
  for (const file of [
    'apps/host/src/plugin_cli/project.rs',
    'crates/plugins/src/program.rs',
    'scripts/lib/plugin-programs.test.mjs',
    '.github/workflows/plugin-market-index.yml',
  ]) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.run_market_programs, true, `Expected run_market_programs=true for ${file}`);
  }

  // PR #281 two-end parity test requires real compiled agistack-host + pnpm -> runs in signed-catalog.
  const policyParity = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['scripts/plugin-governance/policy-parity.test.mjs'],
  });
  assert.equal(policyParity.run_signed_catalog, true);
  assert.equal(policyParity.run_plugin_host, true);

  // PR #283 workspace Dockerfiles and dockerfile-workspace helper trigger K8s static checks & script tests.
  for (const file of ['Dockerfile', 'Dockerfile.operator', 'Dockerfile.backup', 'scripts/lib/dockerfile-workspace.mjs']) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.run_k8s, true, `Expected run_k8s=true for ${file}`);
    assert.equal(plan.run_rust, true, `Expected run_rust=true (for make test-k8s) for ${file}`);
    assert.equal(plan.run_script_tests, true, `Expected run_script_tests=true for ${file}`);
  }
});

test('ci-impact CLI handles dash-prefixed commit messages and labels without parseArgs error', () => {
  const out = execFileSync(
    process.execPath,
    [
      'scripts/ci-impact.mjs',
      '--changed-files=docs/ci-performance.md',
      '--labels=-custom-label,ci:full',
      '--commit-message=- fix typo',
    ],
    { cwd: REPO_ROOT, encoding: 'utf8' },
  );
  const parsed = JSON.parse(out);
  assert.equal(parsed.mode, 'full');
  assert.ok(parsed.reasons.some((r) => r.includes('ci:full')));
});

function collectLocalScriptClosure(startFiles) {
  const visited = new Set();
  const queue = [...startFiles];
  const importRes = [
    /(?:import|export)\s+(?:[^'"]*?\s+from\s+)?['"](\.[^'"]+)['"]/g,
    /\b(?:import|require)\s*\(\s*['"](\.[^'"]+)['"]\s*\)/g,
    /new\s+URL\(\s*['"](\.[^'"]+)['"]\s*,\s*import\.meta\.url\s*\)/g,
  ];
  while (queue.length > 0) {
    const rel = queue.shift();
    if (visited.has(rel)) continue;
    const abs = path.join(REPO_ROOT, rel);
    if (!existsSync(abs) || !statSync(abs).isFile()) continue;
    visited.add(rel);
    const src = readFileSync(abs, 'utf8');
    for (const re of importRes) {
      for (const match of src.matchAll(re)) {
        const target = path.posix.normalize(path.posix.join(path.posix.dirname(rel), match[1]));
        const targetAbs = path.join(REPO_ROOT, target);
        if (!visited.has(target) && existsSync(targetAbs) && statSync(targetAbs).isFile()) queue.push(target);
      }
    }
  }
  return [...visited].sort();
}

test('P2-1: planner direct and transitive local dependencies (including ci-graph TOML parser) fail closed to full mode', () => {
  const plannerClosure = collectLocalScriptClosure(['scripts/ci-impact.mjs', 'scripts/lib/ci-graph.mjs']);
  assert.ok(plannerClosure.includes('scripts/plugin-governance/toml.mjs'));
  for (const file of plannerClosure) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.mode, 'full', `Expected mode=full for planner dependency ${file}`);
  }

  // Negative example: the TOML parser unit test stays incremental while running both Node and Rust-backed governance tests.
  const tomlTest = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['scripts/plugin-governance/toml.test.mjs'] });
  assert.equal(tomlTest.mode, 'incremental');
  assert.equal(tomlTest.run_script_tests, true);
  assert.equal(tomlTest.run_script_rust_tests, true);
  assert.equal(tomlTest.run_rust, true);
  assert.equal(tomlTest.rust_scope, 'none');
});

test('P2-2: plugin-governance aggregator script and its full dependency closure run in incremental PR CI', () => {
  const ciWorkflow = readFileSync(path.join(REPO_ROOT, '.github/workflows/ci.yml'), 'utf8');
  assert.match(ciWorkflow, /node --test scripts\/plugin-workspace\.test\.mjs scripts\/export-ts\.test\.mjs scripts\/plugin-governance\.test\.mjs/);

  // cli.test.mjs spawns cli.mjs via path.join rather than static import, so seed both entrypoints.
  const aggClosure = collectLocalScriptClosure([
    'scripts/plugin-governance.test.mjs',
    'scripts/plugin-governance/cli.mjs',
  ]);
  assert.ok(aggClosure.includes('scripts/plugin-governance.test.mjs'));
  assert.ok(aggClosure.includes('scripts/plugin-governance/contract-audit.mjs'));
  assert.ok(aggClosure.includes('scripts/desktop-update-manifest.mjs'));

  for (const file of aggClosure) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.run_rust, true, `Expected run_rust=true for aggregator dependency ${file}`);
    assert.equal(plan.run_script_rust_tests, true, `Expected run_script_rust_tests=true for aggregator dependency ${file}`);
  }

  // Negative examples: standalone governance tests not imported by plugin-governance.test.mjs avoid spinning up rust.
  const continuity = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['scripts/plugin-governance/contract-continuity.test.mjs'],
  });
  assert.equal(continuity.mode, 'incremental');
  assert.equal(continuity.run_script_tests, true);
  assert.equal(continuity.run_script_rust_tests, false);
  assert.equal(continuity.run_rust, false);

  const policyParity = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['scripts/plugin-governance/policy-parity.test.mjs'],
  });
  assert.equal(policyParity.run_signed_catalog, true);
  assert.equal(policyParity.run_script_rust_tests, false);
  assert.equal(policyParity.run_rust, false);
});

test('P2-3 & P3: lockfiles, pnpm-workspace symmetry, plugin manifests/UI package.json parity, and market publication entrypoint', () => {
  // P2-3 positive: lockfiles and plugin manifest/package metadata run real-repo inventory & version-parity governance tests.
  for (const file of [
    'pnpm-lock.yaml',
    'pnpm-workspace.yaml',
    'plugins/agistack.agent-runtime/ui/package.json',
    'plugins/agistack.dev-workspace/ui/package.json',
    'plugins/agistack.bot/contracts/package.json',
    'plugins/agistack.browser/agistack-plugin.toml',
    'packages/plugin-contracts/package.json',
  ]) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.run_rust, true, `Expected run_rust=true for ${file}`);
    assert.equal(plan.run_script_rust_tests, true, `Expected run_script_rust_tests=true for ${file}`);
    assert.equal(plan.run_script_tests, true, `Expected run_script_tests=true for ${file}`);
  }

  // P2-3 negative: ordinary plugin UI source and desktop version-only bump do not run Rust governance job.
  for (const file of ['plugins/agistack.memory-graph/ui/src/index.tsx', 'apps/desktop/package.json']) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
    assert.equal(plan.run_frontend, true, `Expected run_frontend=true for ${file}`);
    assert.equal(plan.run_rust, false, `Expected run_rust=false for ${file}`);
    assert.equal(plan.run_script_rust_tests, false, `Expected run_script_rust_tests=false for ${file}`);
  }

  // P3 symmetry: pnpm-workspace.yaml and pnpm-lock.yaml trigger identical job coverage.
  const lockPlan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['pnpm-lock.yaml'] });
  const wsPlan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['pnpm-workspace.yaml'] });
  assert.deepEqual(wsPlan, lockPlan);
  assert.equal(wsPlan.run_frontend, true);
  assert.equal(wsPlan.run_quickjs, true);
  assert.equal(wsPlan.run_signed_catalog, true);
  assert.equal(wsPlan.run_signed_sessions, true);
  assert.equal(wsPlan.run_signed_automation, true);
  assert.equal(wsPlan.run_tools_e2e, true);
  assert.equal(wsPlan.run_script_rust_tests, true);

  // P3 market publication test entrypoint: covered directly by plugin-market-index.yml without duplicate CI signed-catalog.
  const marketWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-market-index.yml'), 'utf8');
  assert.match(marketWf, /-\s+scripts\/lib\/check-market-publication\.test\.mjs/);
  assert.match(marketWf, /node --test scripts\/lib\/check-market-publication\.test\.mjs/);

  const marketPubTest = planCiImpact({
    repoRoot: REPO_ROOT,
    changedFiles: ['scripts/lib/check-market-publication.test.mjs'],
  });
  assert.equal(marketPubTest.mode, 'incremental');
  assert.equal(marketPubTest.run_signed_catalog, false);
  assert.equal(marketPubTest.run_plugin_host, false);
  assert.equal(marketPubTest.run_market_programs, false);
});

test('all CI test suites cover 100% of their transitive local script/helper imports (Codex P1 + universal closure guard)', () => {
  const makefile = readFileSync(path.join(REPO_ROOT, 'Makefile'), 'utf8');
  const pureLine = makefile.match(/^PURE_NODE_SCRIPT_TESTS\s*:=\s*(.+)$/m)?.[1] ?? '';
  assert.ok(pureLine.length > 0, 'Missing PURE_NODE_SCRIPT_TESTS in Makefile');
  const expandPureNodeTests = () => {
    const out = new Set();
    const listTests = (dir) => readdirSync(path.join(REPO_ROOT, dir))
      .filter((f) => f.endsWith('.test.mjs'))
      .map((f) => `${dir}/${f}`);
    const expanded = pureLine.replace(/\$\(filter-out\s+([^,]+),\$\(wildcard\s+([^)]+)\)\)/g, (_, excl, glob) => {
      const drop = new Set(excl.trim().split(/\s+/));
      const dir = path.posix.dirname(glob.trim());
      return listTests(dir).filter((f) => !drop.has(f)).join(' ');
    });
    for (const token of expanded.trim().split(/\s+/)) if (token) out.add(token);
    return [...out].sort();
  };
  const desktopLine = makefile.match(/^test-desktop:\n\t(.+)$/m)?.[1] ?? '';
  const desktopSeeds = [...desktopLine.matchAll(/scripts\/[^\s]+\.mjs/g)].map((m) => m[0]);
  assert.ok(desktopSeeds.length >= 6);

  const suiteGuards = [
    ['PURE_NODE_SCRIPT_TESTS', [...expandPureNodeTests(), 'scripts/plugin-governance/cli.mjs'], (p) => p.run_script_tests],
    ['RUN_SCRIPT_RUST_TESTS', ['scripts/plugin-workspace.test.mjs', 'scripts/export-ts.test.mjs', 'scripts/plugin-governance.test.mjs', 'scripts/plugin-governance/cli.mjs'], (p) => p.run_rust && p.run_script_rust_tests],
    ['K8S_SCRIPTS', ['scripts/check-k8s-chart.mjs', 'scripts/check-k8s-chart.test.mjs'], (p) => p.run_rust && p.run_k8s],
    ['DESKTOP_RELEASE_SCRIPTS', desktopSeeds, (p) => p.run_frontend],
    ['SIGNED_CATALOG', [...SIGNED_SUITE_FILES.catalog, 'scripts/plugin-governance/policy-parity.test.mjs'], (p) => p.run_signed_catalog && p.run_plugin_host],
    ['SIGNED_TOOLS_E2E', [...SIGNED_SUITE_FILES['tools-e2e']], (p) => p.run_tools_e2e && p.run_plugin_host],
    ['SIGNED_SESSIONS', [...SIGNED_SUITE_FILES.sessions], (p) => p.run_signed_sessions && p.run_plugin_host],
    ['SIGNED_AUTOMATION', [...SIGNED_SUITE_FILES.automation], (p) => p.run_signed_automation && p.run_plugin_host],
    ['MARKET_PROGRAMS', ['scripts/plugin-programs.mjs', 'scripts/lib/plugin-programs.test.mjs'], (p) => p.run_market_programs],
    ['PLANNER_SELF', ['scripts/ci-impact.mjs', 'scripts/lib/ci-graph.mjs', 'scripts/ci-run-wasm.mjs'], (p) => p.mode === 'full'],
    ['EXPORT_TS_SELF', ['scripts/export-ts.mjs'], (p) => p.run_rust && p.run_export_ts && p.export_ts_scope === 'full'],
    ['WASM_OBS_JS', ['plugins/agistack.observability/tests/guest.mjs'], (p) => p.run_rust && p.wasm_plan.observability_js],
  ];
  for (const [name, seeds, check] of suiteGuards) {
    const closure = collectLocalScriptClosure(seeds);
    assert.ok(closure.length > 0, `Empty closure for ${name}`);
    for (const file of closure) {
      const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [file] });
      assert.equal(Boolean(check(plan)), true, `[${name}] uncovered transitive dependency: ${file}`);
    }
  }

  // Explicit positive checks (Codex P1 + adjacent CUA/desktop/export-ts helpers) and negative non-overtrigger checks.
  for (const helper of [
    'tests/e2e/lib/public_upgrade_host.mjs',
    'tests/e2e/lib/public_upgrade_catalog.mjs',
    'tests/e2e/lib/public_upgrade_probes.mjs',
    'tests/e2e/lib/signed_packages.mjs',
  ]) {
    const plan = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: [helper] });
    assert.equal(plan.run_script_tests, true, `Expected run_script_tests=true for ${helper}`);
    assert.equal(plan.run_signed_catalog, true, `Expected signed suites for ${helper}`);
    assert.equal(plan.run_rust, false, `Expected run_rust=false for ${helper}`);
  }
  const cuaFilter = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['tests/e2e/cua/window_filter.mjs'] });
  assert.equal(cuaFilter.run_script_tests, true);
  assert.equal(cuaFilter.run_plugin_host, false);
  assert.equal(cuaFilter.run_rust, false);

  const botE2eOnly = planCiImpact({ repoRoot: REPO_ROOT, changedFiles: ['tests/e2e/plugin_bot_upgrade.mjs'] });
  assert.equal(botE2eOnly.run_signed_automation, true);
  assert.equal(botE2eOnly.run_script_tests, false);
  assert.equal(botE2eOnly.run_rust, false);
});
