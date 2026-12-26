// TDD unit, fail-closed boundary, and real-workspace regression tests for
// pure-Node Rust wasm32 (--no-default-features --lib) module reachability.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, rmSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { evaluatePrGovernanceGate } from './pr-gate.mjs';
import {
  evalRustCfgExpr,
  isProvenUnreachableWasmBackendRsFile,
  resolveWasmModuleBackendReachability,
  resolveWasmModuleBackendReachabilityAtCommit,
} from './rust-wasm-reachability.mjs';

const REPO_ROOT = fileURLToPath(new URL('../..', import.meta.url));
const STAGE4B_CUTOVER_SHA = '87be59676eb6f48c049c7b2412b795f37438519f';

function git(cwd, args) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

function writeFiles(dir, files) {
  for (const [rel, content] of Object.entries(files)) {
    const abs = path.join(dir, rel);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
}

function makeTempBackend(t, files) {
  const dir = mkdtempSync(path.join(tmpdir(), 'agistack-wasm-reach-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const baseCargo = {
    'plugins/agistack.demo/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-demo"',
      'version = "0.3.0"',
      'edition = "2021"',
      '[lib]',
      'crate-type = ["rlib", "cdylib"]',
      '[features]',
      'default = ["in-host"]',
      'in-host = []',
      '',
    ].join('\n'),
  };
  writeFiles(dir, { ...baseCargo, ...files });
  return dir;
}

function makeSyntheticGitWorkspace(t, extraFiles = {}) {
  const dir = mkdtempSync(path.join(tmpdir(), 'agistack-wasm-reach-git-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFiles(dir, {
    'rust-toolchain.toml': '[toolchain]\nchannel = "1.100.1"\n',
    '.node-version': '26.15.1\n',
    'Cargo.toml': [
      '[workspace]',
      'members = ["crates/plugin-sdk", "plugins/agistack.demo/backend"]',
      '[workspace.package]',
      'version = "0.2.0"',
      '[profile.release]',
      'opt-level = "z"',
      '',
    ].join('\n'),
    'Cargo.lock': [
      'version = 4',
      '[[package]]',
      'name = "agistack-demo"',
      'version = "0.3.0"',
      'dependencies = ["agistack-plugin-sdk"]',
      '[[package]]',
      'name = "agistack-plugin-sdk"',
      'version = "0.2.0"',
      '',
    ].join('\n'),
    'crates/plugin-sdk/Cargo.toml': '[package]\nname = "agistack-plugin-sdk"\nversion = "0.2.0"\n',
    'crates/plugin-sdk/src/lib.rs': 'pub fn sdk() {}\n',
    'market/trusted-publishers.json': JSON.stringify({
      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa: { public_key_ed25519: 'AAAA', label: 'Test' },
    }),
    'market/release-state.json': JSON.stringify({
      schema_version: 1,
      baseline_mode: 'stage4b_bootstrap',
      last_release_source_sha: null,
      generated_from_index_at: '2026-12-25T13:48:24Z',
      live_index_sha256: 'a'.repeat(64),
      trusted_publisher_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      packages: {
        'agistack.demo': {
          kind: 'official',
          latest_stable_version: '0.3.0',
          latest_prerelease_version: null,
          exported_versions: ['0.3.0'],
          source_sha: null,
          published_at: '2026-12-25T00:00:00Z',
          schema_version: '2.1',
          input_digest: null,
          content_digest: null,
          checksums_sha256: null,
          archive_sha256: 'b'.repeat(64),
          signer_key_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
          trusted: true,
          corrupted: false,
          release_tag: 'agistack.demo@0.3.0',
          host_api: '^0.2.0',
        },
      },
    }),
    'plugins/agistack.demo/agistack-plugin.toml': [
      'schema_version = "2.1"',
      'id = "agistack.demo"',
      'name = "Demo"',
      'version = "0.3.0"',
      '[compatibility]',
      'host_api = "^0.2.0"',
      '[runtime]',
      'kind = "wasm_module"',
      '',
    ].join('\n'),
    'plugins/agistack.demo/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-demo"',
      'version = "0.3.0"',
      'edition = "2021"',
      '[lib]',
      'crate-type = ["rlib", "cdylib"]',
      '[features]',
      'default = ["in-host"]',
      'in-host = []',
      '[dependencies]',
      'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk" }',
      '',
    ].join('\n'),
    'plugins/agistack.demo/backend/src/lib.rs': [
      '#[cfg(feature = "in-host")]',
      'mod plugin;',
      '#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]',
      'mod guest;',
      '#[cfg(any(feature = "in-host", target_arch = "wasm32", test))]',
      'mod policy;',
      '',
    ].join('\n'),
    'plugins/agistack.demo/backend/src/plugin.rs': 'mod acp;\npub fn host_only() {}\n',
    'plugins/agistack.demo/backend/src/plugin/acp.rs': 'pub mod cursor;\npub mod host_detail;\n',
    'plugins/agistack.demo/backend/src/plugin/acp/cursor.rs': 'pub fn shared_cursor() -> u32 { 1 }\n',
    'plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs': 'pub fn host_detail() -> u32 { 2 }\n',
    'plugins/agistack.demo/backend/src/guest.rs': 'agistack_plugin_sdk::stream_service!(DemoGuest, "demo");\n',
    'plugins/agistack.demo/backend/src/policy.rs': [
      '#[path = "plugin/acp/cursor.rs"]',
      'pub(crate) mod cursor;',
      'pub fn run() -> u32 { cursor::shared_cursor() }',
      '',
    ].join('\n'),
    ...extraFiles,
  });
  git(dir, ['init', '-q']);
  git(dir, ['config', 'user.email', 'test@agistack.invalid']);
  git(dir, ['config', 'user.name', 'Test User']);
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'base']);
  return { dir, baseSha: git(dir, ['rev-parse', 'HEAD']) };
}

test('evalRustCfgExpr implements exact Kleene 3-valued logic for wasm32 --no-default-features', () => {
  assert.deepEqual(evalRustCfgExpr('feature = "in-host"'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('not(feature = "in-host")'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('target_arch = "wasm32"'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('not(target_arch = "wasm32")'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('test'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('unix'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('windows'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('target_family = "wasm"'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('all(target_arch = "wasm32", not(feature = "in-host"),)'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('any(feature = "in-host", target_arch = "wasm32", test)'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('all(test, feature = "in-host")'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('any(test, all(target_arch = "wasm32", not(feature = "in-host")))'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('true'), { ok: true, value: true });
  assert.deepEqual(evalRustCfgExpr('false'), { ok: true, value: false });

  // Unknown predicates (including bare `wasm`, which rustc does not emit) stay unknown!
  assert.deepEqual(evalRustCfgExpr('wasm'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('not(wasm)'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('custom_flag'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('debug_assertions'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('target_feature = "simd128"'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('not(custom_flag)'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('any(feature = "in-host", custom_flag)'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('all(target_arch = "wasm32", custom_flag)'), { ok: true, value: 'unknown' });
  assert.deepEqual(evalRustCfgExpr('all(feature = "in-host", custom_flag)'), { ok: true, value: false });
  assert.deepEqual(evalRustCfgExpr('any(target_arch = "wasm32", custom_flag)'), { ok: true, value: true });

  // Malformed cfg expressions must fail closed (ok: false)
  for (const bad of ['', 'feature = 123', 'all(a', 'not(a, b)', 'feature = "in-host" trailing', 'feature = "unterminated']) {
    assert.equal(evalRustCfgExpr(bad).ok, false, `Expected syntax error for cfg(${bad})`);
  }
});

test('real workspace: all 22 wasm_module plugins resolve complete=true with exact reachable and excluded sets', () => {
  const inv = loadWorkspaceInventory(REPO_ROOT);
  const wasmPlugins = inv.officialPlugins.filter((p) => p.kind === 'wasm_module');
  assert.equal(wasmPlugins.length, 22);

  const byId = new Map();
  for (const plugin of wasmPlugins) {
    const reach = resolveWasmModuleBackendReachability(REPO_ROOT, `${plugin.dir}/backend`);
    assert.equal(reach.complete, true, `${plugin.id} failed reachability: ${reach.reason}`);
    assert.ok(reach.reachableRsFiles.has(`${plugin.dir}/backend/src/lib.rs`));
    byId.set(plugin.id, reach);
  }

  // #311 plugins: 6 Host-only files must be excluded; all wasm32 files must remain reachable.
  const mem = byId.get('agistack.memory-graph');
  assert.deepEqual([...mem.reachableRsFiles].sort(), [
    'plugins/agistack.memory-graph/backend/src/guest.rs',
    'plugins/agistack.memory-graph/backend/src/lib.rs',
    'plugins/agistack.memory-graph/backend/src/policy.rs',
  ]);
  assert.equal(mem.excludedRsFiles.has('plugins/agistack.memory-graph/backend/src/plugin.rs'), true);

  const orch = byId.get('agistack.orchestration');
  assert.deepEqual([...orch.reachableRsFiles].sort(), [
    'plugins/agistack.orchestration/backend/src/guest.rs',
    'plugins/agistack.orchestration/backend/src/lib.rs',
    'plugins/agistack.orchestration/backend/src/policy.rs',
  ]);
  assert.equal(orch.excludedRsFiles.has('plugins/agistack.orchestration/backend/src/plugin.rs'), true);
  assert.equal(orch.excludedRsFiles.has('plugins/agistack.orchestration/backend/src/service.rs'), true);

  const plan = byId.get('agistack.plan-todo');
  assert.deepEqual([...plan.reachableRsFiles].sort(), [
    'plugins/agistack.plan-todo/backend/src/catalog.rs',
    'plugins/agistack.plan-todo/backend/src/guest.rs',
    'plugins/agistack.plan-todo/backend/src/guest/adapter.rs',
    'plugins/agistack.plan-todo/backend/src/guest/approval.rs',
    'plugins/agistack.plan-todo/backend/src/guest/documents.rs',
    'plugins/agistack.plan-todo/backend/src/guest/events.rs',
    'plugins/agistack.plan-todo/backend/src/lib.rs',
  ]);
  assert.equal(plan.excludedRsFiles.has('plugins/agistack.plan-todo/backend/src/handlers.rs'), true);
  assert.equal(plan.excludedRsFiles.has('plugins/agistack.plan-todo/backend/src/tools.rs'), true);
  assert.equal(plan.excludedRsFiles.has('plugins/agistack.plan-todo/backend/src/service/scoped.rs'), true);

  const wsTools = byId.get('agistack.tools-workspace');
  assert.deepEqual([...wsTools.reachableRsFiles].sort(), [
    'plugins/agistack.tools-workspace/backend/src/guest.rs',
    'plugins/agistack.tools-workspace/backend/src/lib.rs',
    'plugins/agistack.tools-workspace/backend/src/policy.rs',
  ]);
  assert.equal(wsTools.excludedRsFiles.has('plugins/agistack.tools-workspace/backend/src/plugin.rs'), true);

  // Real-repo #[path] trap: agistack.bot-acp/policy.rs pulls plugin/acp/cursor.rs into wasm32!
  const botAcp = byId.get('agistack.bot-acp');
  assert.equal(botAcp.reachableRsFiles.has('plugins/agistack.bot-acp/backend/src/plugin/acp/cursor.rs'), true);
  assert.equal(botAcp.excludedRsFiles.has('plugins/agistack.bot-acp/backend/src/plugin/acp/cursor.rs'), false);
  assert.equal(botAcp.excludedRsFiles.has('plugins/agistack.bot-acp/backend/src/plugin/acp/agi.rs'), true);

  // Real-repo nested submodule in guest.rs: agistack.deliverables -> guest/records.rs
  const deliv = byId.get('agistack.deliverables');
  assert.deepEqual([...deliv.reachableRsFiles].sort(), [
    'plugins/agistack.deliverables/backend/src/guest.rs',
    'plugins/agistack.deliverables/backend/src/guest/records.rs',
    'plugins/agistack.deliverables/backend/src/lib.rs',
  ]);

  // Real-repo unconditional wasm32 plugins must retain all runtime modules
  const team = byId.get('agistack.subagent-team');
  assert.deepEqual([...team.reachableRsFiles].sort(), [
    'plugins/agistack.subagent-team/backend/src/lib.rs',
    'plugins/agistack.subagent-team/backend/src/plugin.rs',
    'plugins/agistack.subagent-team/backend/src/team_tasks.rs',
  ]);
  assert.equal(team.excludedRsFiles.size, 0);

  const ptools = byId.get('agistack.plugin-tools');
  assert.deepEqual([...ptools.reachableRsFiles].sort(), [
    'plugins/agistack.plugin-tools/backend/src/lib.rs',
    'plugins/agistack.plugin-tools/backend/src/plugin.rs',
  ]);
  assert.equal(ptools.excludedRsFiles.size, 0);

  assert.equal(byId.get('agistack.rightbar').excludedRsFiles.size, 0);
  assert.equal(byId.get('agistack.observability').excludedRsFiles.size, 0);

  // Real-repo #[path] inside disabled in-host module (cua desktop.rs, skills-rules legacy.rs)
  assert.equal(byId.get('agistack.cua').excludedRsFiles.has('plugins/agistack.cua/backend/src/desktop.rs'), true);
  assert.equal(byId.get('agistack.skills-rules').excludedRsFiles.has('plugins/agistack.skills-rules/backend/src/legacy.rs'), true);
});

test('real workspace: affectedPluginsForFiles excludes #311 Host-only edits while preserving wasm32 paths and fail-closed defaults', () => {
  const inv = loadWorkspaceInventory(REPO_ROOT);
  const graph = resolvePluginGraph(REPO_ROOT, inv);

  const b1HostOnlyFiles = [
    'plugins/agistack.memory-graph/backend/src/plugin.rs',
    'plugins/agistack.orchestration/backend/src/plugin.rs',
    'plugins/agistack.orchestration/backend/src/service.rs',
    'plugins/agistack.plan-todo/backend/src/handlers.rs',
    'plugins/agistack.plan-todo/backend/src/tools.rs',
    'plugins/agistack.tools-workspace/backend/src/plugin.rs',
  ];
  const b1Impact = affectedPluginsForFiles(graph, b1HostOnlyFiles, { baseRef: 'HEAD' });
  assert.equal(b1Impact.size, 0);

  // When full history is available (deep local checkout), also verify against Stage 4B cutover commit.
  let hasCutoverCommit = false;
  try {
    git(REPO_ROOT, ['cat-file', '-e', `${STAGE4B_CUTOVER_SHA}^{commit}`]);
    hasCutoverCommit = true;
  } catch { /* shallow CI clone */ }
  if (hasCutoverCommit) {
    assert.equal(affectedPluginsForFiles(graph, b1HostOnlyFiles, { baseRef: STAGE4B_CUTOVER_SHA }).size, 0);
  }

  // Without baseRef (or with an unreachable commit), MUST fail closed and flag all 4 plugins.
  const noBaseImpact = affectedPluginsForFiles(graph, b1HostOnlyFiles);
  assert.deepEqual([...noBaseImpact.keys()].sort(), [
    'agistack.memory-graph',
    'agistack.orchestration',
    'agistack.plan-todo',
    'agistack.tools-workspace',
  ]);
  assert.equal(
    affectedPluginsForFiles(graph, b1HostOnlyFiles, { baseRef: '0000000000000000000000000000000000000000' }).size,
    4,
  );

  // Real wasm32-reachable files (including bot-acp #[path] cursor.rs, plan-todo guest/approval.rs, non-.rs json) MUST trigger impact.
  const reachableEdits = [
    'plugins/agistack.bot-acp/backend/src/plugin/acp/cursor.rs',
    'plugins/agistack.plan-todo/backend/src/guest/approval.rs',
    'plugins/agistack.plan-todo/backend/src/legacy_service_v02.json',
    'plugins/agistack.deliverables/backend/src/guest/records.rs',
    'plugins/agistack.subagent-team/backend/src/plugin.rs',
  ];
  const reachableImpact = affectedPluginsForFiles(graph, reachableEdits, { baseRef: 'HEAD' });
  assert.deepEqual([...reachableImpact.keys()].sort(), [
    'agistack.bot-acp',
    'agistack.deliverables',
    'agistack.plan-todo',
    'agistack.subagent-team',
  ]);
});

test('fail-closed boundaries: unknown cfg predicates keep modules reachable; syntax/macro/cfg_attr/attr/build.rs/path ambiguities fail closed', (t) => {
  // 1. Unknown cfg predicates stay reachable (never excluded)
  {
    const dir = makeTempBackend(t, {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        '#[cfg(custom_flag)] mod custom;',
        '#[cfg(debug_assertions)] mod dbg;',
        '#[cfg(target_feature = "simd128")] mod simd;',
        '#[cfg(not(custom_flag))] mod not_custom;',
        '#[cfg(not(wasm))] mod not_wasm;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': 'pub fn h() {}\n',
      'plugins/agistack.demo/backend/src/custom.rs': 'pub fn c() {}\n',
      'plugins/agistack.demo/backend/src/dbg.rs': 'pub fn d() {}\n',
      'plugins/agistack.demo/backend/src/simd.rs': 'pub fn s() {}\n',
      'plugins/agistack.demo/backend/src/not_custom.rs': 'pub fn nc() {}\n',
      'plugins/agistack.demo/backend/src/not_wasm.rs': 'pub fn nw() {}\n',
    });
    const r = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(r.complete, true);
    for (const f of ['lib.rs', 'custom.rs', 'dbg.rs', 'simd.rs', 'not_custom.rs', 'not_wasm.rs']) {
      assert.equal(r.reachableRsFiles.has(`plugins/agistack.demo/backend/src/${f}`), true, `Expected ${f} reachable`);
    }
    assert.deepEqual([...r.excludedRsFiles], ['plugins/agistack.demo/backend/src/host.rs']);
  }

  // 2. Every blocking syntactic / macro / manifest hazard must fail closed with complete=false and excludedRsFiles empty
  const failClosedCases = [
    ['malformed cfg expression', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = 123)]\nmod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['cfg_attr with path', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg_attr(not(feature = "in-host"), path = "host.rs")]\nmod m;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['cfg_attr with cfg', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg_attr(feature = "in-host", cfg(test))]\nmod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unknown outer proc-macro attribute before cfg', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[custom_attr]\n#[cfg(feature = "in-host")]\nmod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unknown derive proc-macro in active file', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n#[derive(CustomProcDerive)]\nstruct S;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unclosed nested block comment', {
      'plugins/agistack.demo/backend/src/lib.rs': '/* outer /* inner */\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unclosed raw string', {
      'plugins/agistack.demo/backend/src/lib.rs': 'const S: &str = r#"unterminated;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unbalanced braces', {
      'plugins/agistack.demo/backend/src/lib.rs': 'fn f() {\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unknown item-position macro (cfg_if!)', {
      'plugins/agistack.demo/backend/src/lib.rs': 'cfg_if! { if #[cfg(target_arch = "wasm32")] { mod host; } }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['active macro_rules! definition', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nmacro_rules! m { () => {}; }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['active include! macro', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { include!("host.rs"); }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['raw-identifier r#include! macro', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { r#include!("host.rs"); }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['raw-identifier r#if! macro call', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { r#if!(true); }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['raw-identifier r#unknown_macro! call', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { r#unknown_macro!(); }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['external qualified evil::include_str! macro', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nconst S: &str = evil::include_str!("decoy.txt");\n',
      'plugins/agistack.demo/backend/src/decoy.txt': 'ok\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['shadowed bare include_str import at module scope', {
      'plugins/agistack.demo/backend/src/lib.rs': 'use evil::include_str;\n#[cfg(feature = "in-host")] mod host;\nconst S: &str = include_str!("decoy.txt");\n',
      'plugins/agistack.demo/backend/src/decoy.txt': 'ok\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['shadowed bare include_str import inside fn body', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() -> &\'static str { use evil::include_str; include_str!("decoy.txt") }\n',
      'plugins/agistack.demo/backend/src/decoy.txt': 'ok\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['procedural attribute on method inside active impl body', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nstruct S;\nimpl S { #[evilattr::embed] pub fn embedded() -> &\'static str { "" } }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['custom derive on nested struct inside active fn body', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { #[derive(EvilDerive)] struct Local; }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['macro_use extern crate prelude shadowing', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[macro_use] extern crate evil;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unknown attribute wrapped in Rust 2024 unsafe(...)', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n#[unsafe(evilattr::embed)]\npub fn f() {}\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['dynamic include_str!(concat!(...))', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nconst S: &str = include_str!(concat!("host", ".rs"));\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['include_str! escaping backend/', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nconst S: &str = include_str!("../../outside.txt");\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['#[path] escaping backend/', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[path = "../../escape.rs"]\nmod esc;\n',
    }],
    ['missing active module target file', {
      'plugins/agistack.demo/backend/src/lib.rs': 'mod missing;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['ambiguous foo.rs and foo/mod.rs', {
      'plugins/agistack.demo/backend/src/lib.rs': 'mod dup;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/dup.rs': '',
      'plugins/agistack.demo/backend/src/dup/mod.rs': '',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['mod keyword inside active function body', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { #[path = "host.rs"] mod inner; }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['backend/build.rs present', {
      'plugins/agistack.demo/backend/build.rs': 'fn main() {}\n',
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['custom package build script in Cargo.toml', {
      'plugins/agistack.demo/backend/Cargo.toml': '[package]\nname="agistack-demo"\nversion="0.3.0"\nbuild="custom_build.rs"\n',
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['proc-macro crate', {
      'plugins/agistack.demo/backend/Cargo.toml': '[package]\nname="agistack-demo"\nversion="0.3.0"\n[lib]\nproc-macro = true\n',
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['shadowed agistack_plugin_sdk alias', {
      'plugins/agistack.demo/backend/src/lib.rs': 'use fake_sdk as agistack_plugin_sdk;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['untrusted bare symbol import', {
      'plugins/agistack.demo/backend/src/lib.rs': 'use evil_crate::agistack_plugin;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['external wildcard use import', {
      'plugins/agistack.demo/backend/src/lib.rs': 'use evil_crate::*;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['grouped root use import', {
      'plugins/agistack.demo/backend/src/lib.rs': 'use {evil_crate::agistack_plugin};\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['malformed secondary cfg on disabled mod', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")]\n#[cfg(broken = 123)]\nmod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['unknown expression macro inside active fn', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { mystery_macro!(); }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['nested external mod inside #[path]-loaded active file', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[path = "alt/entry.rs"] mod entry;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/alt/entry.rs': 'mod nested;\n',
      'plugins/agistack.demo/backend/src/alt/nested.rs': '',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
  ];

  for (const [label, files] of failClosedCases) {
    const dir = makeTempBackend(t, files);
    const res = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(res.complete, false, `Case '${label}' must fail closed (complete=false)`);
    assert.equal(res.excludedRsFiles.size, 0, `Case '${label}' must have empty excludedRsFiles`);
  }
});

test('edge cases: include_str! on .rs file, inline modules, orphan .rs files, active *_tests.rs, and outer attr ordering', (t) => {
  // 1. Active include_str!("host.rs") and raw-ident r#include_str!("host.rs") must pull host.rs into reachableRsFiles!
  {
    const dir = makeTempBackend(t, {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        '#[cfg(feature = "in-host")] mod host2;',
        '#[doc = include_str!("host.rs")]',
        'const EMBED: &str = include_str!("host.rs",);',
        'const RAW_EMBED: &str = r#include_str!("host2.rs");',
        'pub fn negate(a: bool, b: bool) -> bool { if !(a || b) { return !(a); } while !(b) { break; } true }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': 'pub fn h() {}\n',
      'plugins/agistack.demo/backend/src/host2.rs': 'pub fn h2() {}\n',
    });
    const r = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(r.complete, true);
    assert.equal(r.reachableRsFiles.has('plugins/agistack.demo/backend/src/host.rs'), true);
    assert.equal(r.excludedRsFiles.has('plugins/agistack.demo/backend/src/host.rs'), false);
    assert.equal(r.reachableRsFiles.has('plugins/agistack.demo/backend/src/host2.rs'), true);
    assert.equal(r.excludedRsFiles.has('plugins/agistack.demo/backend/src/host2.rs'), false);
  }

  // 2. Inline modules (with and without #[path]) + raw ident r#mod + nested block comments + disabled host macro
  {
    const dir = makeTempBackend(t, {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '/* nested /* comment */ ok */',
        '#[cfg(feature = "in-host")] #[host_only_macro] mod host;',
        'mod inline_box { mod leaf; }',
        '#[path = "alt_dir"] mod custom_box { mod sub; }',
        'fn r#mod() -> &\'static str { r#"mod fake; include!("x.rs");"# }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': 'pub fn h() {}\n',
      'plugins/agistack.demo/backend/src/inline_box/leaf.rs': 'pub fn l() {}\n',
      'plugins/agistack.demo/backend/src/alt_dir/sub.rs': 'pub fn s() {}\n',
      'plugins/agistack.demo/backend/src/orphan.rs': 'pub fn orphan() {}\n',
    });
    const r = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(r.complete, true, `Expected complete=true, got reason=${r.reason}`);
    assert.equal(r.reachableRsFiles.has('plugins/agistack.demo/backend/src/inline_box/leaf.rs'), true);
    assert.equal(r.reachableRsFiles.has('plugins/agistack.demo/backend/src/alt_dir/sub.rs'), true);
    assert.equal(r.excludedRsFiles.has('plugins/agistack.demo/backend/src/host.rs'), true);
    // Undeclared orphan.rs MUST NOT be excluded (fail-closed!)
    assert.equal(r.excludedRsFiles.has('plugins/agistack.demo/backend/src/orphan.rs'), false);
  }

  // 3. Unconditionally compiled *_tests.rs MUST stay in reachableRsFiles (not silently dropped as test-only!)
  {
    const dir = makeTempBackend(t, {
      'plugins/agistack.demo/backend/src/lib.rs': 'mod runtime_tests;\n#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/runtime_tests.rs': 'pub fn actually_compiled() -> u32 { 1 }\n',
      'plugins/agistack.demo/backend/src/host.rs': 'pub fn h() {}\n',
    });
    const r = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(r.complete, true);
    assert.equal(r.reachableRsFiles.has('plugins/agistack.demo/backend/src/runtime_tests.rs'), true);
  }
});

test('two-sided git-ref safety: host-only edits, new/deleted host submodules, transitions, corruption on either side, and pr-gate', (t) => {
  const { dir, baseSha } = makeSyntheticGitWorkspace(t);

  // A. Modify Host-only plugin/acp/host_detail.rs -> 0 impact, unchanged contentDigest, pr-gate OK without changeset!
  const baseGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  const baseDigest = baseGraph.nodes.get('agistack.demo').contentDigest;
  writeFileSync(path.join(dir, 'plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'), 'pub fn host_detail() -> u32 { 99 }\n');
  const hostEditGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.equal(hostEditGraph.nodes.get('agistack.demo').contentDigest, baseDigest);
  assert.equal(
    affectedPluginsForFiles(hostEditGraph, ['plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'], { baseRef: baseSha }).size,
    0,
  );
  const hostGate = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha, mode: 'strict' });
  assert.equal(hostGate.status, 'PR_GOVERNANCE_OK');

  // B. Add a brand-new Host-only submodule declared by plugin/acp.rs -> still 0 impact!
  writeFileSync(
    path.join(dir, 'plugins/agistack.demo/backend/src/plugin/acp.rs'),
    'pub mod cursor;\npub mod host_detail;\npub mod extra_host;\n',
  );
  writeFileSync(path.join(dir, 'plugins/agistack.demo/backend/src/plugin/acp/extra_host.rs'), 'pub fn extra() {}\n');
  const addHostGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.equal(
    affectedPluginsForFiles(
      addHostGraph,
      [
        'plugins/agistack.demo/backend/src/plugin/acp.rs',
        'plugins/agistack.demo/backend/src/plugin/acp/extra_host.rs',
      ],
      { baseRef: baseSha },
    ).size,
    0,
  );
  // Clean up B
  unlinkSync(path.join(dir, 'plugins/agistack.demo/backend/src/plugin/acp/extra_host.rs'));
  git(dir, ['checkout', '--', 'plugins/agistack.demo/backend/src/plugin/acp.rs', 'plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs']);

  // C. Modify #[path]-included plugin/acp/cursor.rs -> MUST trigger impact & BLOCK_MISSING_CHANGESET in pr-gate!
  writeFileSync(path.join(dir, 'plugins/agistack.demo/backend/src/plugin/acp/cursor.rs'), 'pub fn shared_cursor() -> u32 { 42 }\n');
  const cursorGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.notEqual(cursorGraph.nodes.get('agistack.demo').contentDigest, baseDigest);
  assert.deepEqual(
    [...affectedPluginsForFiles(cursorGraph, ['plugins/agistack.demo/backend/src/plugin/acp/cursor.rs'], { baseRef: baseSha }).keys()],
    ['agistack.demo'],
  );
  const cursorGate = evaluatePrGovernanceGate({ repoRoot: dir, baseRef: baseSha, mode: 'strict' });
  assert.equal(cursorGate.status, 'BLOCKED');
  assert.ok(cursorGate.blockers.some((b) => b.code === 'BLOCK_MISSING_CHANGESET' && b.plugin_id === 'agistack.demo'));
  git(dir, ['checkout', '--', 'plugins/agistack.demo/backend/src/plugin/acp/cursor.rs']);

  // D. Move host_detail.rs into wasm32 reachability on HEAD -> MUST affect even if checking host_detail.rs alone!
  writeFileSync(
    path.join(dir, 'plugins/agistack.demo/backend/src/policy.rs'),
    '#[path = "plugin/acp/cursor.rs"]\npub(crate) mod cursor;\n#[path = "plugin/acp/host_detail.rs"]\npub(crate) mod hd;\n',
  );
  const promotedGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(promotedGraph, ['plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'], { baseRef: baseSha }).keys()],
    ['agistack.demo'],
  );
  git(dir, ['checkout', '--', 'plugins/agistack.demo/backend/src/policy.rs']);

  // E. Corrupt HEAD lib.rs -> MUST fail closed (host_detail.rs flagged affected!)
  writeFileSync(path.join(dir, 'plugins/agistack.demo/backend/src/lib.rs'), '/* unclosed comment\n#[cfg(feature = "in-host")] mod plugin;\n');
  const badHeadGraph = resolvePluginGraph(dir, loadWorkspaceInventory(dir));
  assert.deepEqual(
    [...affectedPluginsForFiles(badHeadGraph, ['plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'], { baseRef: baseSha }).keys()],
    ['agistack.demo'],
  );
  git(dir, ['checkout', '--', 'plugins/agistack.demo/backend/src/lib.rs']);

  // F. Corrupt BASE lib.rs (HEAD is clean) -> MUST fail closed!
  const { dir: badBaseDir, baseSha: badBaseSha } = makeSyntheticGitWorkspace(t, {
    'plugins/agistack.demo/backend/src/lib.rs': 'cfg_if! { if #[cfg(feature = "in-host")] { mod plugin; } }\n',
  });
  writeFileSync(
    path.join(badBaseDir, 'plugins/agistack.demo/backend/src/lib.rs'),
    '#[cfg(feature = "in-host")] mod plugin;\n#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))] mod guest;\n#[cfg(any(feature = "in-host", target_arch = "wasm32", test))] mod policy;\n',
  );
  const badBaseGraph = resolvePluginGraph(badBaseDir, loadWorkspaceInventory(badBaseDir));
  assert.equal(resolveWasmModuleBackendReachabilityAtCommit(badBaseDir, badBaseSha, 'plugins/agistack.demo/backend').complete, false);
  assert.deepEqual(
    [...affectedPluginsForFiles(badBaseGraph, ['plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'], { baseRef: badBaseSha }).keys()],
    ['agistack.demo'],
  );

  // G. Invalid/nonexistent baseRef -> MUST fail closed!
  assert.deepEqual(
    [...affectedPluginsForFiles(baseGraph, ['plugins/agistack.demo/backend/src/plugin/acp/host_detail.rs'], { baseRef: 'nonexistent-ref-deadbeef' }).keys()],
    ['agistack.demo'],
  );

  // H. Pure predicate guard on both-missing / non-.rs
  assert.equal(isProvenUnreachableWasmBackendRsFile({
    relFile: 'plugins/agistack.demo/backend/Cargo.toml',
    headReachability: { complete: true, excludedRsFiles: new Set(['plugins/agistack.demo/backend/Cargo.toml']) },
    baseReachability: { complete: true, excludedRsFiles: new Set(['plugins/agistack.demo/backend/Cargo.toml']) },
    headExists: true,
    baseExists: true,
  }), false);
  assert.equal(isProvenUnreachableWasmBackendRsFile({
    relFile: 'plugins/agistack.demo/backend/src/ghost.rs',
    headReachability: { complete: true, excludedRsFiles: new Set() },
    baseReachability: { complete: true, excludedRsFiles: new Set() },
    headExists: false,
    baseExists: false,
  }), false);
});
