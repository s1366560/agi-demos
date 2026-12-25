import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { SIGNED_SUITE_FILES } from './lib/ci-graph.mjs';
import { planCiImpact } from './ci-impact.mjs';

const REPO_ROOT = fileURLToPath(new URL('..', import.meta.url));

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
  assert.equal(tomlTest.run_rust_lint_wasm, false);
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

  const desktopTests = readdirSync(path.join(REPO_ROOT, 'apps/desktop/tests'))
    .filter((f) => f.endsWith('.test.mjs'))
    .map((f) => `apps/desktop/tests/${f}`)
    .sort();
  assert.ok(desktopTests.length > 0);

  const suiteGuards = [
    ['PURE_NODE_SCRIPT_TESTS', [...expandPureNodeTests(), 'scripts/plugin-governance/cli.mjs'], (p) => p.run_script_tests],
    ['RUN_SCRIPT_RUST_TESTS', ['scripts/plugin-workspace.test.mjs', 'scripts/export-ts.test.mjs', 'scripts/plugin-governance.test.mjs', 'scripts/plugin-governance/cli.mjs'], (p) => p.run_rust && p.run_script_rust_tests],
    ['K8S_SCRIPTS', ['scripts/check-k8s-chart.mjs', 'scripts/check-k8s-chart.test.mjs'], (p) => p.run_rust_lint_wasm && p.run_k8s],
    ['DESKTOP_RELEASE_SCRIPTS', desktopSeeds, (p) => p.run_frontend],
    ['DESKTOP_SHELL_TESTS', desktopTests, (p) => p.run_frontend],
    ['SIGNED_CATALOG', [...SIGNED_SUITE_FILES.catalog, 'scripts/plugin-governance/policy-parity.test.mjs'], (p) => p.run_signed_catalog && p.run_plugin_host],
    ['SIGNED_TOOLS_E2E', [...SIGNED_SUITE_FILES['tools-e2e']], (p) => p.run_tools_e2e && p.run_plugin_host],
    ['SIGNED_SESSIONS', [...SIGNED_SUITE_FILES.sessions], (p) => p.run_signed_sessions && p.run_plugin_host],
    ['SIGNED_AUTOMATION', [...SIGNED_SUITE_FILES.automation], (p) => p.run_signed_automation && p.run_plugin_host],
    ['MARKET_PROGRAMS', ['scripts/plugin-programs.mjs', 'scripts/lib/plugin-programs.test.mjs'], (p) => p.run_market_programs],
    ['PLANNER_SELF', ['scripts/ci-impact.mjs', 'scripts/lib/ci-graph.mjs', 'scripts/ci-run-wasm.mjs'], (p) => p.mode === 'full'],
    ['EXPORT_TS_SELF', ['scripts/export-ts.mjs'], (p) => p.run_rust && p.run_export_ts && p.export_ts_scope === 'full'],
    ['WASM_OBS_JS', ['plugins/agistack.observability/tests/guest.mjs'], (p) => p.run_rust_lint_wasm && p.wasm_plan.observability_js],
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

test('workflow contracts preserve fail-closed rust-lint-wasm gating, desktop_only scope, and Market schedule drift preflight', () => {
  const ciWorkflow = readFileSync(path.join(REPO_ROOT, '.github/workflows/ci.yml'), 'utf8');
  assert.match(ciWorkflow, /needs:\s*\[plan,\s*rust,\s*rust-lint-wasm,\s*bench\]/);
  assert.match(ciWorkflow, /needs\.plan\.outputs\.run_rust_lint_wasm/);
  assert.match(ciWorkflow, /cargo nextest run --workspace --locked/);
  assert.match(ciWorkflow, /cargo test --workspace --locked --doc --quiet/);
  assert.match(ciWorkflow, /FRONTEND_SCOPE.*desktop_only/);
  assert.match(ciWorkflow, /shared-key:\s*signed-guests-staged/);
  assert.match(ciWorkflow, /AGISTACK_PLUGIN_WASM_TARGET_DIR:/);

  const marketWorkflow = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-market-index.yml'), 'utf8');
  assert.match(marketWorkflow, /cron:\s*"15 3 \* \* \*"/);
  assert.match(marketWorkflow, /schedule-preflight:/);
  assert.match(marketWorkflow, /node scripts\/check-market-drift\.mjs/);
  assert.match(marketWorkflow, /needs\.schedule-preflight\.result != 'success' \|\| needs\.schedule-preflight\.outputs\.needs_publish != 'false'/);
  assert.match(marketWorkflow, /scripts\/check-market-drift\.test\.mjs/);
  // Regression guard: schedule-preflight is skipped on push/repository_dispatch/workflow_dispatch.
  // GitHub Actions evaluates implicit success() transitively, so deploy must explicitly use
  // !cancelled() && needs.build-and-verify.result == 'success' instead of relying on implicit success().
  assert.match(
    marketWorkflow,
    /deploy:\s*\n\s*if:\s*\$\{\{\s*!cancelled\(\)\s*&&\s*needs\.build-and-verify\.result == 'success'\s*&&\s*github\.event_name != 'pull_request'\s*&&\s*github\.ref == 'refs\/heads\/main'\s*&&\s*!inputs\.read_only\s*\}\}/,
  );

  // Desktop Release workflow contract: build-web overlaps preflight while package still requires both;
  // desktop host builds disable cross-crate LTO strictly via step-scoped Cargo env overrides so root
  // Cargo.toml and [profile.release] stay untouched (zero Stage 4B plugin/MCP inputDigest drift).
  const desktopWorkflow = readFileSync(path.join(REPO_ROOT, '.github/workflows/desktop-release.yml'), 'utf8');
  assert.match(desktopWorkflow, /package:\s*\n\s*name:.*\n\s*needs:\s*\[preflight,\s*build-web\]/);
  assert.match(desktopWorkflow, /key:\s*desktop-host-fast-\$\{\{\s*matrix\.target\s*\}\}/);
  assert.match(desktopWorkflow, /-v "\$CARGO_DIR\/bin:\/opt\/cargo-bin:ro"/);
  assert.match(desktopWorkflow, /-v "\$RUSTUP_DIR:\/opt\/rustup:ro"/);
  assert.match(desktopWorkflow, /-e CARGO_PROFILE_RELEASE_LTO=false\b/);
  assert.match(desktopWorkflow, /-e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16\b/);
  assert.equal((desktopWorkflow.match(/CARGO_PROFILE_RELEASE_LTO:\s*"false"/g) ?? []).length, 2);
  assert.equal((desktopWorkflow.match(/CARGO_PROFILE_RELEASE_CODEGEN_UNITS:\s*"16"/g) ?? []).length, 2);
  assert.equal(
    (desktopWorkflow.match(/cargo build --locked --release -p agistack-host -p agistack-plugin-host --target "\$TARGET"/g) ?? []).length,
    3,
  );
  assert.match(desktopWorkflow, /--binary "target\/\$TARGET\/release\/agistack-host"/);
  assert.match(desktopWorkflow, /--binary "target\/\$TARGET\/release\/agistack-plugin-host"/);
  assert.match(desktopWorkflow, /--host-bin "target\/\$TARGET\/release\/agistack-host\$EXE_EXT"/);
  assert.match(desktopWorkflow, /--plugin-host-bin "target\/\$TARGET\/release\/agistack-plugin-host\$EXE_EXT"/);
  assert.match(desktopWorkflow, /--max 2\.35/);
  assert.match(desktopWorkflow, /Verify Windows ConPTY terminal and vault ACL semantics/);
  assert.match(desktopWorkflow, /RUSTFLAGS:\s*"-C link-arg=\/Brepro"/);
  assert.match(desktopWorkflow, /desktop-mac-notarize-dmg\.mjs/);
  assert.match(desktopWorkflow, /desktop-verify-os-signature\.mjs/);
  assert.match(desktopWorkflow, /export-contracts/);

  const rootCargo = readFileSync(path.join(REPO_ROOT, 'Cargo.toml'), 'utf8');
  assert.match(rootCargo, /\[profile\.release\]\nopt-level = "z"\nlto = true\ncodegen-units = 1\nstrip = true/);
  assert.doesNotMatch(rootCargo, /\[profile\.release-desktop\]/);
});
