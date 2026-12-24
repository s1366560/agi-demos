import assert from 'node:assert/strict';
import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { applyReleasePlanTransaction, buildUpdatedReleaseState } from './tx-sync.mjs';
import { buildReleasePlan } from './version-planner.mjs';

function planWorkspace(root, baseline, extra = {}) {
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const changesets = loadChangesets(root, { knownPluginIds: new Set(inventory.byId.keys()) });
  const detections = detectChanges({ inventory, graph, baseline, changesets, ...extra });
  const plan = buildReleasePlan({ inventory, graph, baseline, changesets, detections, ...extra });
  return { inventory, graph, changesets, detections, plan };
}

test('applyReleasePlanTransaction supports dry-run without touching files and atomic apply across manifests, Cargo.lock, changesets, and release-plan.json', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 42 }\n');
  fx.writeChangeset('feat-agent.json', {
    schema_version: 1,
    id: 'feat-agent',
    summary: 'Add runtime streaming mode',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });

  const { inventory, graph, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');

  // 1) Dry-run returns planned writes/deletes with zero disk mutation
  const dry = applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory, dryRun: true });
  assert.equal(dry.dry_run, true);
  assert.ok(dry.planned_writes.includes('plugins/agistack.agent-runtime/agistack-plugin.toml'));
  assert.ok(dry.planned_writes.includes('plugins/agistack.agent-runtime/backend/Cargo.toml'));
  assert.ok(dry.planned_writes.includes('plugins/agistack.agent-runtime/ui/package.json'));
  assert.ok(dry.planned_writes.includes('Cargo.lock'));
  assert.ok(dry.planned_writes.includes('market/release-plan.json'));
  assert.deepEqual(dry.planned_deletes, ['.changesets/feat-agent.json']);
  assert.equal(existsSync(path.join(fx.root, 'market/release-plan.json')), false);
  assert.equal(existsSync(path.join(fx.root, '.changesets/feat-agent.json')), true);

  // 2) Real apply updates all 4 version surfaces, removes consumed changeset, writes release-plan.json
  const applied = applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory, dryRun: false });
  assert.equal(applied.dry_run, false);
  assert.equal(existsSync(path.join(fx.root, '.changesets/feat-agent.json')), false);
  assert.equal(existsSync(path.join(fx.root, 'market/release-plan.json')), true);

  const invAfter = loadWorkspaceInventory(fx.root);
  assert.equal(invAfter.byId.get('agistack.agent-runtime').version, '0.4.0');
  assert.equal(invAfter.byId.get('agistack.agent-runtime').backendVersion, '0.4.0');
  assert.equal(invAfter.byId.get('agistack.agent-runtime').uiVersion, '0.4.0');
  assert.deepEqual(invAfter.byId.get('agistack.agent-runtime').versionParityErrors, []);
  // Unchanged plugins stay untouched
  assert.equal(invAfter.byId.get('agistack.bot').version, '0.3.6');
  assert.equal(invAfter.byId.get('agistack.lsp').version, '0.3.6');

  const lockAfter = readFileSync(path.join(fx.root, 'Cargo.lock'), 'utf8');
  assert.match(lockAfter, /name = "agistack-agent-runtime"\nversion = "0\.4\.0"/);
  assert.match(lockAfter, /name = "agistack-bot"\nversion = "0\.3\.6"/);

  // 3) Refuses non-READY plan
  assert.throws(
    () => applyReleasePlanTransaction({ repoRoot: fx.root, plan: { ...plan, status: 'NO_CHANGES' }, inventory }),
    /READY/,
  );

  // 4) buildUpdatedReleaseState records published versions & digests post-publish
  const nextState = buildUpdatedReleaseState({
    prevState: baseline,
    plan,
    inventory: invAfter,
    graph: resolvePluginGraph(fx.root, invAfter),
    publishedMap: new Map([
      ['agistack.agent-runtime', {
        version: '0.4.0',
        signer_key_id: TRUSTED_KEY_ID,
        checksums_sha256: 'f'.repeat(64),
        variant_digests: { portable: 'e'.repeat(64) },
      }],
    ]),
  });
  assert.equal(nextState.packages['agistack.agent-runtime'].latest_stable_version, '0.4.0');
  assert.equal(nextState.packages['agistack.agent-runtime'].checksums_sha256, 'f'.repeat(64));
  assert.equal(nextState.packages['agistack.bot'].latest_stable_version, '0.3.6');
});

test('applyReleasePlanTransaction rolls back every modified and deleted file if an I/O write fails mid-transaction', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13' });
  const baseline = fx.buildBaseline();
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 99 }\n');
  fx.writeChangeset('patch-agent.json', {
    schema_version: 1,
    id: 'patch-agent',
    summary: 'Patch runtime',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  const origManifest = readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml'), 'utf8');
  const origCargo = readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/backend/Cargo.toml'), 'utf8');
  const origLock = readFileSync(path.join(fx.root, 'Cargo.lock'), 'utf8');
  const origChangeset = readFileSync(path.join(fx.root, '.changesets/patch-agent.json'), 'utf8');

  let renameCount = 0;
  assert.throws(() => {
    applyReleasePlanTransaction({
      repoRoot: fx.root,
      plan,
      inventory,
      fsOps: {
        renameSync(src, dst) {
          renameCount += 1;
          if (renameCount === 3) throw new Error('Simulated disk full during atomic rename');
          return renameSync(src, dst);
        },
      },
    });
  }, /Simulated disk full/);

  // Every single file must be restored verbatim and release-plan.json must NOT exist
  assert.equal(readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml'), 'utf8'), origManifest);
  assert.equal(readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/backend/Cargo.toml'), 'utf8'), origCargo);
  assert.equal(readFileSync(path.join(fx.root, 'Cargo.lock'), 'utf8'), origLock);
  assert.equal(readFileSync(path.join(fx.root, '.changesets/patch-agent.json'), 'utf8'), origChangeset);
  assert.equal(existsSync(path.join(fx.root, 'market/release-plan.json')), false);
});

test('verifyReleasePlan performs post-transaction validation without re-allocating versions and catches tampering, stale drift, and published drift', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 2 }\n');
  fx.writeChangeset('fix-agent.json', {
    schema_version: 1,
    id: 'fix-agent',
    summary: 'Fix agent runtime',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });

  // 1) Immediately valid after transaction (does NOT allocate 0.3.15!)
  const ok1 = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(ok1.valid, true);
  assert.equal(ok1.status, 'VALID');
  assert.deepEqual(ok1.issues, []);

  // 2) Unrelated repo file edit (docs / operator) keeps plan VALID (executable content validation)
  fx.write('apps/operator/src/main.rs', 'fn main() { println!("unrelated"); }\n');
  fx.write('README.md', '# Unrelated doc update\n');
  const ok2 = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(ok2.valid, true);
  assert.equal(ok2.status, 'VALID');

  // 3) Live published drift: external hotfix published 0.3.14 -> PR gate rejects
  const driftedLive = structuredClone(baseline);
  driftedLive.packages['agistack.agent-runtime'].latest_stable_version = '0.3.14';
  const driftPrGate = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: driftedLive });
  assert.equal(driftPrGate.valid, false);
  assert.equal(driftPrGate.status, 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED');

  // 3b) Same-version live publish IS allowed ONLY in publish-resume preflight (allowAlreadyPublishedSameVersion: true)
  // while live version > to_version (0.3.15) is STILL rejected!
  const resumeOk = verifyReleasePlan({
    repoRoot: fx.root,
    liveBaseline: driftedLive,
    allowAlreadyPublishedSameVersion: true,
  });
  assert.equal(resumeOk.valid, true);
  assert.equal(resumeOk.status, 'VALID');

  const higherDrift = structuredClone(baseline);
  higherDrift.packages['agistack.agent-runtime'].latest_stable_version = '0.3.15';
  const resumeRejectHigher = verifyReleasePlan({
    repoRoot: fx.root,
    liveBaseline: higherDrift,
    allowAlreadyPublishedSameVersion: true,
  });
  assert.equal(resumeRejectHigher.valid, false);
  assert.equal(resumeRejectHigher.status, 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED');

  // 4) Untrusted live baseline signer -> BLOCKED with BLOCK_SIGNER_MISMATCH
  const badSignerLive = structuredClone(baseline);
  badSignerLive.packages['agistack.bot'].signer_key_id = UNTRUSTED_KEY_ID;
  const badSignerRes = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: badSignerLive });
  assert.equal(badSignerRes.valid, false);
  assert.ok(badSignerRes.issues.some((i) => i.code === 'BLOCK_SIGNER_MISMATCH'));

  // 5) Concurrent main commit adds an unconsumed changeset -> STALE_PLAN_REPLAN_REQUIRED
  fx.writeChangeset('concurrent-pr.json', {
    schema_version: 1,
    id: 'concurrent-pr',
    summary: 'Concurrent bot tweak',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const staleCs = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(staleCs.valid, false);
  assert.equal(staleCs.status, 'STALE_PLAN_REPLAN_REQUIRED');
  // Remove concurrent changeset and instead mutate plugin source -> content_digest drift
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 999 }\n');
  const staleCode = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(staleCode.valid, false);
  assert.equal(staleCode.status, 'STALE_PLAN_REPLAN_REQUIRED');
  assert.ok(staleCode.issues.some((i) => i.code === 'STALE_CONTENT_DIGEST' && i.plugin_id === 'agistack.bot'));

  // 6) Tampering with market/release-plan.json -> PLAN_TAMPERED
  const planPath = path.join(fx.root, 'market/release-plan.json');
  const tampered = JSON.parse(readFileSync(planPath, 'utf8'));
  tampered.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version = '9.9.9';
  writeFileSync(planPath, JSON.stringify(tampered, null, 2));
  const tamperRes = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(tamperRes.valid, false);
  assert.equal(tamperRes.status, 'PLAN_TAMPERED');
});

test('applyReleasePlanTransaction rejects stale plans if consumed changesets were modified, removed, or joined by new changesets', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 77 }\n');
  fx.writeChangeset('req.json', {
    schema_version: 1,
    id: 'req',
    summary: 'Patch agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  const origManifest = readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml'), 'utf8');

  // 1) Mutating the planned changeset from patch -> major MUST reject the transaction without writing or deleting
  fx.writeChangeset('req.json', {
    schema_version: 1,
    id: 'req',
    summary: 'Major breaking change',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'major' }],
  });
  assert.throws(
    () => applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory }),
    /sha256|modified|stale/i,
  );
  assert.equal(existsSync(path.join(fx.root, '.changesets/req.json')), true);
  assert.equal(existsSync(path.join(fx.root, 'market/release-plan.json')), false);
  assert.equal(readFileSync(path.join(fx.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml'), 'utf8'), origManifest);

  // 2) Restoring req.json but adding an extra unconsumed changeset MUST also reject
  fx.writeChangeset('req.json', {
    schema_version: 1,
    id: 'req',
    summary: 'Patch agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  fx.writeChangeset('extra.json', {
    schema_version: 1,
    id: 'extra',
    summary: 'Unplanned bot bump',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  assert.throws(
    () => applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory }),
    /unconsumed|stale/i,
  );
  assert.equal(existsSync(path.join(fx.root, 'market/release-plan.json')), false);

  // 3) Removing extra.json, then mutating plugin source after plan generation MUST reject with stale content_digest
  //    without deleting req.json or mutating manifests
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 888 }\n');
  const fxDrift = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseDrift = fxDrift.buildBaseline();
  fxDrift.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 10 }\n');
  fxDrift.writeChangeset('req-drift.json', {
    schema_version: 1,
    id: 'req-drift',
    summary: 'Patch agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const { inventory: invDrift, plan: planDrift } = planWorkspace(fxDrift.root, baseDrift);
  fxDrift.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 999 }\n');
  assert.throws(
    () => applyReleasePlanTransaction({ repoRoot: fxDrift.root, plan: planDrift, inventory: invDrift }),
    /content_digest|drifted|stale/i,
  );
  assert.equal(existsSync(path.join(fxDrift.root, '.changesets/req-drift.json')), true);
  assert.equal(existsSync(path.join(fxDrift.root, 'market/release-plan.json')), false);
});

test('explicit curated plugin bump passes verifyReleasePlan immediately after applyReleasePlanTransaction', (t) => {
  const fx = createSyntheticWorkspace(t);
  fx.write('crates/plugins/src/builtin_catalog.rs', [
    'fn json_tools_plugin() -> CuratedPluginEntry {',
    '    let manifest_json = json!({',
    '        "schema_version": "2.0",',
    '        "id": "agistack-plugin-json-tools",',
    '        "name": "JSON Tools",',
    '        "version": "2.0.0",',
    '    });',
    '    CuratedPluginEntry {',
    '        id: "agistack-plugin-json-tools".into(),',
    '        name: "JSON Tools".into(),',
    '        version: "2.0.0".into(),',
    '        kind: PluginRuntimeKind::WasmJs,',
    '        engine_range: "^0.2.0".into(),',
    '        manifest_json,',
    '    }',
    '}',
  ].join('\n'));
  fx.write('crates/ptc-wasm/src/lib.rs', 'pub fn engine() -> u32 { 1 }\n');
  const baseline = fx.buildBaseline();

  // Change curated runtime input and submit explicit curated patch changeset -> 2.0.1 -> 2.0.2
  fx.write('crates/ptc-wasm/src/lib.rs', 'pub fn engine() -> u32 { 2 }\n');
  fx.writeChangeset('curated-bump.json', {
    schema_version: 1,
    id: 'curated-bump',
    summary: 'Bump curated json-tools for ptc-wasm update',
    changes: [{ plugin_id: 'agistack-plugin-json-tools', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack-plugin-json-tools').to_version, '2.0.2');

  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });
  const catalogAfter = readFileSync(path.join(fx.root, 'crates/plugins/src/builtin_catalog.rs'), 'utf8');
  assert.match(catalogAfter, /"version": "2\.0\.2"/);
  assert.match(catalogAfter, /version: "2\.0\.2"\.into\(\)/);
  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(verified.valid, true, `Expected curated transaction to verify cleanly, got: ${JSON.stringify(verified.issues)}`);
  assert.equal(verified.status, 'VALID');
});

test('verifyReleasePlan validates reused plugin against selected reusable track even when a higher prerelease exists', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline({
    'agistack.agent-runtime': {
      latest_stable_version: '0.3.13',
      latest_prerelease_version: '0.4.0-rc.1',
      exported_versions: ['0.3.13', '0.4.0-rc.1'],
    },
  });

  // Unrelated bot-only patch while agent-runtime has stable 0.3.13 + prerelease 0.4.0-rc.1
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 44 }\n');
  fx.writeChangeset('bot-only.json', {
    schema_version: 1,
    id: 'bot-only',
    summary: 'Bot patch only',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.13');

  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });
  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(verified.valid, true, `Expected VALID, got: ${JSON.stringify(verified.issues)}`);
  assert.equal(verified.status, 'VALID');
});

test('applyReleasePlanTransaction synchronizes version-only drifted reused official plugins back to planned to_version', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();

  // Manual version-only edit on unchanged agistack.agent-runtime (0.3.13 -> 0.3.14) across all version files
  for (const rel of [
    'plugins/agistack.agent-runtime/agistack-plugin.toml',
    'plugins/agistack.agent-runtime/backend/Cargo.toml',
    'plugins/agistack.agent-runtime/ui/package.json',
    'Cargo.lock',
  ]) {
    const raw = readFileSync(path.join(fx.root, rel), 'utf8');
    fx.write(rel, raw.replaceAll('0.3.13', '0.3.14'));
  }

  // Real change + patch changeset on agistack.bot
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 77 }\n');
  fx.writeChangeset('bot-patch.json', {
    schema_version: 1,
    id: 'bot-patch',
    summary: 'Bot patch alongside manual version-only edit on agent-runtime',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  const agentItem = plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agentItem.action, 'reuse');
  assert.equal(agentItem.to_version, '0.3.13');

  const applied = applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });
  assert.equal(applied.dry_run, false);
  assert.ok(applied.planned_writes.includes('plugins/agistack.agent-runtime/agistack-plugin.toml'));
  assert.ok(applied.planned_writes.includes('plugins/agistack.agent-runtime/backend/Cargo.toml'));
  assert.ok(applied.planned_writes.includes('plugins/agistack.agent-runtime/ui/package.json'));
  assert.ok(applied.planned_writes.includes('Cargo.lock'));

  const invAfter = loadWorkspaceInventory(fx.root);
  assert.equal(invAfter.byId.get('agistack.agent-runtime').version, '0.3.13');
  assert.equal(invAfter.byId.get('agistack.agent-runtime').backendVersion, '0.3.13');
  assert.equal(invAfter.byId.get('agistack.agent-runtime').uiVersion, '0.3.13');

  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(verified.valid, true, `Expected VALID after synchronizing reused official plugin, got: ${JSON.stringify(verified.issues)}`);
  assert.equal(verified.status, 'VALID');
});

test('applyReleasePlanTransaction reconciles version-only drifted reused curated plugins in builtin_catalog.rs', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const catalogRel = 'crates/plugins/src/builtin_catalog.rs';
  const baseCatalog = [
    'fn json_tools_plugin() -> CuratedPluginEntry {',
    '    let manifest_json = json!({',
    '        "schema_version": "2.0",',
    '        "id": "agistack-plugin-json-tools",',
    '        "name": "JSON Tools",',
    '        "version": "2.0.0",',
    '    });',
    '    CuratedPluginEntry {',
    '        id: "agistack-plugin-json-tools".into(),',
    '        name: "JSON Tools".into(),',
    '        version: "2.0.0".into(),',
    '        kind: PluginRuntimeKind::WasmJs,',
    '        engine_range: "^0.2.0".into(),',
    '        manifest_json,',
    '    }',
    '}',
  ].join('\n');
  fx.write(catalogRel, baseCatalog);
  const baseline = fx.buildBaseline();

  // Manual version-only edit on curated entry + manifest_json (2.0.0 -> 2.0.2) while payload is unchanged
  fx.write(catalogRel, baseCatalog.replaceAll('2.0.0', '2.0.2'));

  // Unrelated bot patch
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 81 }\n');
  fx.writeChangeset('bot-patch-curated-drift.json', {
    schema_version: 1,
    id: 'bot-patch-curated-drift',
    summary: 'Bot patch alongside curated version-only edit',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });

  const { inventory, plan } = planWorkspace(fx.root, baseline);
  assert.equal(plan.status, 'READY');
  const curatedItem = plan.items.find((i) => i.plugin_id === 'agistack-plugin-json-tools');
  assert.equal(curatedItem.action, 'reuse');
  assert.equal(curatedItem.to_version, '2.0.1');

  const applied = applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });
  assert.ok(applied.planned_writes.includes(catalogRel));

  const catalogAfter = readFileSync(path.join(fx.root, catalogRel), 'utf8');
  assert.match(catalogAfter, /version:\s*"2\.0\.1"\.into\(\)/);
  assert.match(catalogAfter, /"version":\s*"2\.0\.1"/);

  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(verified.valid, true, `Expected VALID after reconciling reused curated plugin, got: ${JSON.stringify(verified.issues)}`);
  assert.equal(verified.status, 'VALID');
});

test('P2 regression: verifyReleasePlan validates Client-First plan fields against effective policy overrides and catches min_version tampering', (t) => {
  const fx = createSyntheticWorkspace(t, { includeCurated: false, botVersion: '0.3.6' });
  const botTomlPath = path.join(fx.root, 'plugins/agistack.bot/agistack-plugin.toml');
  fx.write(
    'plugins/agistack.bot/agistack-plugin.toml',
    `${readFileSync(botTomlPath, 'utf8')}\n[permissions]\nrequired = ["event:request:host.service.bot"]\n`,
  );
  const baseline = fx.buildBaseline();
  const policy = {
    schema_version: 1,
    host_releases: [
      {
        id: 'desktop-0.2.0',
        host_version: '0.2.0',
        client_version: '0.2.0',
        host_api: '0.2.0',
        max_schema_version: '2.2',
        channel: 'stable',
        capabilities: ['execution:process'],
        service_contracts: { bot: ['2.0.0'] },
      },
    ],
    package_overrides: {
      'agistack.bot@0.3.7': {
        service_contracts: { bot: '^2.0.0' },
        required_capabilities: ['execution:process'],
        min_host_version: '0.2.0',
        min_client_version: '0.2.0',
      },
    },
  };
  fx.write('market/host-compatibility.json', JSON.stringify(policy, null, 2));
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 99 }\n');
  fx.writeChangeset('bot-policy-override.json', {
    schema_version: 1,
    id: 'bot-policy-override',
    summary: 'Bot patch whose contract requirement comes from exact-version policy override',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });

  const inventory = loadWorkspaceInventory(fx.root);
  const graph = resolvePluginGraph(fx.root, inventory);
  const changesets = loadChangesets(fx.root);
  const detections = detectChanges({ inventory, graph, baseline, changesets });
  const plan = buildReleasePlan({
    inventory,
    graph,
    baseline,
    changesets,
    detections,
    enforceContractAudit: true,
    hostCompatibilityPolicy: policy,
  });
  assert.equal(plan.status, 'READY');
  const botItem = plan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(botItem.to_version, '0.3.7');
  assert.equal(botItem.requires_client_first, true);
  assert.deepEqual(botItem.required_service_contracts, { bot: '^2.0.0' });
  assert.deepEqual(botItem.required_capabilities, ['execution:process']);

  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });

  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(verified.valid, true, `Expected VALID with policy overrides, got: ${JSON.stringify(verified.issues)}`);
  assert.equal(verified.status, 'VALID');

  // Tampering min_client_version in release-plan.json MUST fail as PLAN_TAMPERED.
  const planFile = path.join(fx.root, 'market/release-plan.json');
  const tampered = JSON.parse(readFileSync(planFile, 'utf8'));
  tampered.items.find((i) => i.plugin_id === 'agistack.bot').min_client_version = '0.1.0';
  writeFileSync(planFile, JSON.stringify(tampered, null, 2));
  const tamperedRes = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: baseline });
  assert.equal(tamperedRes.valid, false);
  assert.equal(tamperedRes.status, 'PLAN_TAMPERED');
});
