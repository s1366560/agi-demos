import assert from 'node:assert/strict';
import test from 'node:test';
import { buildDigestlessBaseline, buildSnapshotBaseline } from './baseline.mjs';
import { loadChangesets } from './changesets.mjs';
import { VERDICT, detectChanges } from './change-detector.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { buildReleasePlan, formatPlanMarkdown } from './version-planner.mjs';

function runPlan(root, baseline, extra = {}) {
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const changesets = loadChangesets(root, { knownPluginIds: new Set(inventory.byId.keys()) });
  const detections = detectChanges({
    inventory,
    graph,
    baseline,
    changesets,
    ...extra,
  });
  const plan = buildReleasePlan({
    inventory,
    graph,
    baseline,
    changesets,
    detections,
    ...extra,
  });
  return { inventory, graph, changesets, detections, plan };
}

test('two parallel PRs editing the same plugin via changesets produce zero conflict and one aggregated bump', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();

  // PR #A and PR #B both change agistack.agent-runtime without touching formal versions
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 42 }\n');
  fx.writeChangeset('pr-a.json', {
    schema_version: 1,
    id: 'pr-a',
    summary: 'PR A patch fix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch', reason: 'fix edge case' }],
  });
  fx.writeChangeset('pr-b.json', {
    schema_version: 1,
    id: 'pr-b',
    summary: 'PR B minor feature',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor', reason: 'add streaming option' }],
  });

  const { plan } = runPlan(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  assert.deepEqual(plan.blockers, []);
  const agent = plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  const bot = plan.items.find((i) => i.plugin_id === 'agistack.bot');
  const lsp = plan.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.equal(agent.action, 'publish');
  assert.equal(agent.verdict, VERDICT.PLAN_BUMP);
  assert.equal(agent.from_version, '0.3.13');
  assert.equal(agent.to_version, '0.4.0');
  assert.equal(bot.action, 'reuse');
  assert.equal(bot.verdict, VERDICT.REUSE_PUBLISHED);
  assert.equal(lsp.action, 'reuse');
  assert.equal(lsp.verdict, VERDICT.REUSE_PUBLISHED);
});

test('shared SDK change bumps affected wasm_module plugins automatically while comment-only noop reuses', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();

  // Real change in crates/plugin-abi -> affects agent-runtime and bot, NOT lsp
  fx.write('crates/plugin-abi/src/lib.rs', 'pub const ABI_VER: u32 = 2;\n');
  const realRes = runPlan(fx.root, baseline, {
    payloadProbe: (plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: plugin.id === 'agistack.lsp' ? [] : ['portable'],
      checksumsSha256: `changed-${plugin.id}`,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(realRes.plan.status, 'READY');
  assert.equal(realRes.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(realRes.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.14');
  assert.equal(realRes.plan.items.find((i) => i.plugin_id === 'agistack.bot').verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(realRes.plan.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.3.7');
  assert.equal(realRes.plan.items.find((i) => i.plugin_id === 'agistack.lsp').verdict, VERDICT.REUSE_PUBLISHED);

  // Comment-only edit where Layer 2 confirms all payloads are byte-identical -> REUSE_NOOP_DIFF
  const noopRes = runPlan(fx.root, baseline, {
    payloadProbe: (_plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: [],
      checksumsSha256: base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(noopRes.plan.status, 'NO_CHANGES');
  assert.equal(noopRes.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').verdict, VERDICT.REUSE_NOOP_DIFF);
  assert.equal(noopRes.plan.items.find((i) => i.plugin_id === 'agistack.bot').verdict, VERDICT.REUSE_NOOP_DIFF);
});

test('pnpm-lock.yaml bundled UI dependency update triggers PLAN_TRANSITIVE_PATCH even with stored baseline digests', (t) => {
  const fx = createSyntheticWorkspace(t);
  fx.write('plugins/agistack.agent-runtime/ui/package.json', JSON.stringify({
    name: '@agistack/agent-runtime-ui',
    version: '0.3.13',
    dependencies: { '@agistack/plugin-ui-sdk': 'workspace:*', 'lucide-react': '^0.511.0' },
  }, null, 2));
  const writePnpmLock = (lucideVer, integrity) => fx.write('pnpm-lock.yaml', [
    "lockfileVersion: '9.0'",
    'importers:',
    '  plugins/agistack.agent-runtime/ui:',
    '    dependencies:',
    "      '@agistack/plugin-ui-sdk':",
    '        specifier: workspace:*',
    '        version: link:../../../packages/plugin-ui-sdk',
    '      lucide-react:',
    '        specifier: ^0.511.0',
    `        version: ${lucideVer}(react@19.3.1)`,
    'packages:',
    `  lucide-react@${lucideVer}:`,
    `    resolution: {integrity: ${integrity}}`,
    'snapshots:',
    `  lucide-react@${lucideVer}(react@19.3.1):`,
    '    dependencies:',
    '      react: 19.3.1',
  ].join('\n'));

  writePnpmLock('0.511.0', 'sha512-v1==');
  const baseline = fx.buildBaseline();

  // Only pnpm-lock.yaml updates lucide-react -> agent-runtime must plan a patch bump, bot/lsp reuse
  writePnpmLock('0.511.1', 'sha512-v2==');
  const { plan } = runPlan(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  const agent = plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agent.verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(agent.to_version, '0.3.14');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.bot').verdict, VERDICT.REUSE_PUBLISHED);
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.lsp').verdict, VERDICT.REUSE_PUBLISHED);
});

test('multi-platform MCP change with unchanged single-host probe stays PENDING_MATRIX_VERIFY and never collapses to REUSE_NOOP_DIFF', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();

  // Unix-only change in crates/lsp/src/client.rs checked on windows-x86_64 host only
  fx.write('crates/lsp/src/client.rs', 'pub fn connect() -> u32 { 1 }\n#[cfg(unix)]\npub fn unix_fd() -> u32 { 99 }\n');
  const partialProbe = (_plugin, _node, base) => ({
    status: 'ok',
    verifiedVariants: ['windows-x86_64'],
    changedVariants: [],
    checksumsSha256: base.checksums_sha256,
    signerKeyId: TRUSTED_KEY_ID,
  });

  const prRes = runPlan(fx.root, baseline, { mode: 'pr-precheck', payloadProbe: partialProbe });
  const lspPr = prRes.plan.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.equal(lspPr.verdict, VERDICT.PENDING_MATRIX_VERIFY);
  assert.equal(lspPr.missing_variants.length, 5);
  assert.equal(prRes.plan.status, 'PR_PRECHECK_OK');

  // In full plan mode, unresolved pending matrix blocks finalizing reuse/version allocation
  const planRes = runPlan(fx.root, baseline, { mode: 'plan', payloadProbe: partialProbe });
  assert.equal(planRes.plan.status, 'BLOCKED');
  assert.ok(planRes.plan.blockers.some((b) => b.code === VERDICT.PENDING_MATRIX_VERIFY && b.plugin_id === 'agistack.lsp'));

  // Once all 6 variants are compared and linux/macos show diff -> PLAN_TRANSITIVE_PATCH
  const fullRes = runPlan(fx.root, baseline, {
    mode: 'plan',
    payloadProbe: (_plugin, node) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: ['linux-x86_64', 'linux-aarch64', 'macos-x86_64', 'macos-aarch64'],
      checksumsSha256: 'new-lsp-checksums',
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(fullRes.plan.status, 'READY');
  assert.equal(fullRes.plan.items.find((i) => i.plugin_id === 'agistack.lsp').to_version, '0.3.7');
});

test('repeated planning on same source tree is idempotent and plan_sha256 is content-addressed independent of sourceSha', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();

  // No changes -> NO_CHANGES on repeated runs (never bumps)
  const r1 = runPlan(fx.root, baseline, { sourceSha: 'aaa111' });
  const r2 = runPlan(fx.root, baseline, { sourceSha: 'bbb222' });
  assert.equal(r1.plan.status, 'NO_CHANGES');
  assert.equal(r1.plan.plan_sha256, r2.plan.plan_sha256);

  // With a change -> same plan_sha256 and exact same to_version regardless of sourceSha metadata
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 2 }\n');
  fx.writeChangeset('bot-fix.json', {
    schema_version: 1,
    id: 'bot-fix',
    summary: 'Fix bot reply',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const p1 = runPlan(fx.root, baseline, { sourceSha: 'aaa111' }).plan;
  const p2 = runPlan(fx.root, baseline, { sourceSha: 'ccc333' }).plan;
  assert.equal(p1.plan_sha256, p2.plan_sha256);
  assert.equal(p1.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.3.7');
  assert.equal(p2.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.3.7');
});

test('prerelease lifecycle, graduate, forward-revert, and dependency version_range incompatibility', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botDepRange: '^0.3.0' });
  const baseline = fx.buildBaseline();

  // 1) Enter prerelease 0.4.0-rc.1 (still satisfies? No! 0.4.0-rc.1 violates bot's ^0.3.0!)
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 2 }\n');
  fx.writeChangeset('rc1.json', {
    schema_version: 1,
    id: 'rc1',
    summary: 'Start 0.4.0-rc.1',
    changes: [{
      plugin_id: 'agistack.agent-runtime', bump: 'prerelease', prerelease_tag: 'rc', target_level: 'minor',
    }],
  });
  const incompat = runPlan(fx.root, baseline);
  assert.equal(incompat.plan.status, 'BLOCKED');
  assert.ok(incompat.plan.blockers.some((b) => b.code === 'BLOCK_DEPENDENCY_RANGE_INCOMPATIBLE'));

  // 2) Stable range >=0.3.0 <1.0.0 still rejects unrequested prerelease 0.4.0-rc.1 (Rust parity);
  //    explicitly opting into 0.4.0-rc.1 via OR clause allows rc.1 while remaining valid for 0.3.x & 0.4.x.
  const fx2 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botDepRange: '>=0.3.0 <1.0.0 || >=0.4.0-rc.1 <1.0.0' });
  const base2 = fx2.buildBaseline();
  fx2.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 2 }\n');
  fx2.writeChangeset('rc1.json', {
    schema_version: 1,
    id: 'rc1',
    summary: 'Start 0.4.0-rc.1',
    changes: [{
      plugin_id: 'agistack.agent-runtime', bump: 'prerelease', prerelease_tag: 'rc', target_level: 'minor',
    }],
  });
  const rc1 = runPlan(fx2.root, base2).plan;
  assert.equal(rc1.status, 'READY');
  const rcItem = rc1.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(rcItem.to_version, '0.4.0-rc.1');
  assert.equal(rcItem.prerelease, true);

  // 3) Graduate 0.4.0-rc.2 -> 0.4.0 even with no extra code edit beyond promotion
  const fx3 = createSyntheticWorkspace(t, { agentVersion: '0.4.0-rc.2' });
  const base3 = fx3.buildBaseline();
  fx3.writeChangeset('grad.json', {
    schema_version: 1,
    id: 'grad',
    summary: 'Promote RC2 to stable 0.4.0',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'graduate' }],
  });
  const grad = runPlan(fx3.root, base3).plan;
  assert.equal(grad.status, 'READY');
  const gradItem = grad.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(gradItem.to_version, '0.4.0');
  assert.equal(gradItem.prerelease, false);

  // 4) Forward-revert: published floor is 0.3.14 while reverted code is on 0.3.13 -> allocates 0.3.15
  const fx4 = createSyntheticWorkspace(t, { agentVersion: '0.3.13' });
  const base4 = fx4.buildBaseline({
    'agistack.agent-runtime': { latest_stable_version: '0.3.14', input_digest: 'different-0314-digest', content_digest: 'different-0314-content' },
  });
  fx4.writeChangeset('revert.json', {
    schema_version: 1,
    id: 'revert-256',
    summary: 'Revert regression in 0.3.14',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch', revert_of: '0.3.14' }],
  });
  const rev = runPlan(fx4.root, base4).plan;
  assert.equal(rev.status, 'READY');
  assert.equal(rev.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.15');
});

test('rebuild noise, signer mismatch, corrupted baseline, and frozen curated drift are HARD BLOCKED and never trigger version bumps', (t) => {
  // 1) Rebuild noise on unchanged input
  const fx1 = createSyntheticWorkspace(t);
  const base1 = fx1.buildBaseline();
  const noiseRes = runPlan(fx1.root, base1, {
    forceVerifyUnchanged: true,
    payloadProbe: (plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: plugin.id === 'agistack.bot' ? ['portable'] : [],
      checksumsSha256: plugin.id === 'agistack.bot' ? 'noisy-rebuild-hash' : base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(noiseRes.plan.status, 'BLOCKED');
  assert.ok(noiseRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_REBUILD_NOISE && b.plugin_id === 'agistack.bot'));
  assert.equal(noiseRes.plan.items.find((i) => i.plugin_id === 'agistack.bot').action, 'blocked');

  // 2) Signer mismatch in baseline
  const fx2 = createSyntheticWorkspace(t);
  const base2 = fx2.buildBaseline({
    'agistack.agent-runtime': { signer_key_id: UNTRUSTED_KEY_ID, trusted: false },
  });
  const signerRes = runPlan(fx2.root, base2);
  assert.equal(signerRes.plan.status, 'BLOCKED');
  assert.ok(signerRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_SIGNER_MISMATCH && b.plugin_id === 'agistack.agent-runtime'));

  // 2b) Removing a publisher from trusted-publishers.json MUST fail closed even if baseline still carries old trusted_publisher_key_id
  const fxEmptyTrust = createSyntheticWorkspace(t);
  const baseEmptyTrust = fxEmptyTrust.buildBaseline();
  fxEmptyTrust.write('market/trusted-publishers.json', '[]');
  const emptyTrustRes = runPlan(fxEmptyTrust.root, baseEmptyTrust);
  assert.equal(emptyTrustRes.plan.status, 'BLOCKED');
  assert.ok(emptyTrustRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_SIGNER_MISMATCH));

  // 2c) Rotating trusted-publishers.json to a different key MUST reject old baseline key even when baseline.trusted_publisher_key_id is set
  const fxRotatedTrust = createSyntheticWorkspace(t);
  const baseRotatedTrust = fxRotatedTrust.buildBaseline();
  const NEW_TRUSTED_KEY_ID = '11111111111111111111111111111111';
  fxRotatedTrust.write('market/trusted-publishers.json', JSON.stringify({
    [NEW_TRUSTED_KEY_ID]: { public_key_ed25519: 'AAAA', label: 'Rotated Publisher' },
  }, null, 2));
  const rotatedRes = runPlan(fxRotatedTrust.root, baseRotatedTrust);
  assert.equal(rotatedRes.plan.status, 'BLOCKED');
  assert.ok(rotatedRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_SIGNER_MISMATCH && b.plugin_id === 'agistack.agent-runtime'));

  // 3) Corrupted historical artifact in baseline
  const fx3 = createSyntheticWorkspace(t);
  const base3 = fx3.buildBaseline({
    'agistack.lsp': { corrupted: true },
  });
  const corruptRes = runPlan(fx3.root, base3);
  assert.equal(corruptRes.plan.status, 'BLOCKED');
  assert.ok(corruptRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_CORRUPTED_BASELINE && b.plugin_id === 'agistack.lsp'));

  // 4) Accidental mutation of frozen curated builtin_catalog.rs without curated changeset
  const fx4 = createSyntheticWorkspace(t);
  const base4 = fx4.buildBaseline();
  fx4.write('crates/plugins/src/builtin_catalog.rs', [
    'fn demo() -> CuratedPluginEntry {',
    '    CuratedPluginEntry {',
    '        id: "agistack-plugin-json-tools".into(),',
    '        name: "JSON Tools Renamed".into(),',
    '        version: "2.0.0".into(),',
    '        kind: PluginRuntimeKind::WasmJs,',
    '        engine_range: "^0.2.0".into(),',
    '    }',
    '}',
  ].join('\n'));
  const curatedRes = runPlan(fx4.root, base4);
  assert.equal(curatedRes.plan.status, 'BLOCKED');
  assert.ok(curatedRes.plan.blockers.some((b) => b.code === VERDICT.BLOCK_FROZEN_CURATED_DRIFT && b.plugin_id === 'agistack-plugin-json-tools'));
});

test('PR precheck needs zero signing keys, outputs markdown report, and passes when dev PR does not bump formal versions', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 99 }\n');
  fx.writeChangeset('dev-feature.json', {
    schema_version: 1,
    id: 'dev-feature',
    summary: 'Improve agent loop',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });

  const { plan } = runPlan(fx.root, baseline, {
    mode: 'pr-precheck',
    baseVersions: { 'agistack.agent-runtime': '0.3.13', 'agistack.bot': '0.3.6', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(plan.status, 'PR_PRECHECK_OK');
  assert.deepEqual(plan.blockers, []);
  const md = formatPlanMarkdown(plan);
  assert.match(md, /agistack\.agent-runtime/);
  assert.match(md, /0\.3\.13 -> 0\.4\.0/);
  assert.match(md, /REUSE_PUBLISHED/);
});

test('snapshot and digestless baselines derive published floor from all exportedVersions so curated bumps never collide with 2.0.1', (t) => {
  const fx = createSyntheticWorkspace(t);
  const inv0 = loadWorkspaceInventory(fx.root);
  const graph0 = resolvePluginGraph(fx.root, inv0);
  const snap = buildSnapshotBaseline(inv0, graph0);
  const digestless = buildDigestlessBaseline(inv0);

  assert.equal(snap.packages['agistack-plugin-json-tools'].latest_stable_version, '2.0.1');
  assert.equal(digestless.packages['agistack-plugin-json-tools'].latest_stable_version, '2.0.1');

  // Explicit curated patch changeset after modifying builtin_catalog.rs must allocate 2.0.2, not collide with 2.0.1
  fx.write('crates/plugins/src/builtin_catalog.rs', [
    'fn demo() -> CuratedPluginEntry {',
    '    CuratedPluginEntry {',
    '        id: "agistack-plugin-json-tools".into(),',
    '        name: "JSON Tools Updated".into(),',
    '        version: "2.0.0".into(),',
    '        kind: PluginRuntimeKind::WasmJs,',
    '        engine_range: "^0.2.0".into(),',
    '    }',
    '}',
  ].join('\n'));
  fx.writeChangeset('curated-patch.json', {
    schema_version: 1,
    id: 'curated-patch',
    summary: 'Explicitly patch curated json-tools',
    changes: [{ plugin_id: 'agistack-plugin-json-tools', bump: 'patch' }],
  });

  const { plan } = runPlan(fx.root, snap);
  assert.equal(plan.status, 'READY');
  const curated = plan.items.find((i) => i.plugin_id === 'agistack-plugin-json-tools');
  assert.equal(curated.from_version, '2.0.1');
  assert.equal(curated.to_version, '2.0.2');
});

test('forced verification on unchanged inputs honors explicit immutability_violation status even with empty changedVariants', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();
  const { plan } = runPlan(fx.root, baseline, {
    forceVerifyUnchanged: true,
    payloadProbe: (plugin, node, base) => (plugin.id === 'agistack.agent-runtime'
      ? {
        status: 'immutability_violation',
        reason: 'Published release payload mismatch at 0.3.13',
        verifiedVariants: node.targetVariants,
        changedVariants: [],
        signerKeyId: TRUSTED_KEY_ID,
      }
      : {
        status: 'ok',
        verifiedVariants: node.targetVariants,
        changedVariants: [],
        checksumsSha256: base.checksums_sha256,
        signerKeyId: TRUSTED_KEY_ID,
      }),
  });
  assert.equal(plan.status, 'BLOCKED');
  assert.ok(plan.blockers.some((b) => b.code === VERDICT.BLOCK_IMMUTABILITY_VIOLATION && b.plugin_id === 'agistack.agent-runtime'));
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').verdict, VERDICT.BLOCK_IMMUTABILITY_VIOLATION);
});

test('digestless DSH baseline with payloadProbe and no changedFilesImpact invokes probe before choosing reuse', (t) => {
  const fx = createSyntheticWorkspace(t);
  const inv0 = loadWorkspaceInventory(fx.root);
  const digestless = buildDigestlessBaseline(inv0);
  let probeCalls = 0;

  const { plan } = runPlan(fx.root, digestless, {
    payloadProbe: (plugin, node, base) => {
      probeCalls += 1;
      return {
        status: 'ok',
        verifiedVariants: node.targetVariants,
        changedVariants: plugin.id === 'agistack.agent-runtime' ? ['portable'] : [],
        checksumsSha256: plugin.id === 'agistack.agent-runtime' ? 'a'.repeat(64) : base.checksums_sha256,
        signerKeyId: TRUSTED_KEY_ID,
      };
    },
  });

  assert.equal(probeCalls, inv0.allPlugins.length);
  assert.equal(plan.status, 'READY');
  const agent = plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agent.verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(agent.to_version, '0.3.14');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.bot').action, 'reuse');
});

test('schema version upgrade (2.1 -> 2.2) elevates both patch and prerelease target_level to at least minor', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13' });
  const baseline = fx.buildBaseline();

  // Upgrade schema_version from 2.1 -> 2.2 and request prerelease with default target_level ('patch')
  fx.write('plugins/agistack.agent-runtime/agistack-plugin.toml', [
    'schema_version = "2.2"',
    'id = "agistack.agent-runtime"',
    'name = "Agent Runtime"',
    'version = "0.3.13"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    '[runtime]',
    'kind = "wasm_module"',
    'parallel = true',
    'entry = "backend/plugin.wasm"',
    '[assets]',
    'ui_dir = "ui"',
  ].join('\n'));
  fx.writeChangeset('schema-pre.json', {
    schema_version: 1,
    id: 'schema-pre',
    summary: 'Schema 2.2 prerelease',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'prerelease', prerelease_tag: 'rc', target_level: 'patch' }],
  });

  const { plan } = runPlan(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  const agent = plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agent.to_version, '0.4.0-rc.1');
  assert.equal(agent.prerelease, true);
});

test('static mode rejects non-graduate empty changeset bumps when stored packaged inputs are unchanged', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baseline = fx.buildBaseline();

  // Add a patch changeset without changing any packaged input
  fx.writeChangeset('empty-bump.json', {
    schema_version: 1,
    id: 'empty-bump',
    summary: 'Accidental empty bump',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const { detections, plan } = runPlan(fx.root, baseline);
  assert.equal(detections.get('agistack.agent-runtime').inputChanged, false);
  assert.equal(detections.get('agistack.agent-runtime').verdict, VERDICT.BLOCK_EMPTY_BUMP);
  assert.equal(plan.status, 'BLOCKED');
  assert.ok(plan.blockers.some((b) => b.code === VERDICT.BLOCK_EMPTY_BUMP && b.plugin_id === 'agistack.agent-runtime'));
});
