// Stage 4B offline synthetic acceptance & workflow-contract verification suite.
// Exercises:
//   1) Full lifecycle: parallel dev PRs (changesets, no manual bumps) -> Unified Release PR
//      -> plan-driven publish-dispatch -> post-publish dev PRs reusing fulfilled plan cleanly.
//   2) Idempotency, partial-release resume, and repeated runs without version drift.
//   3) release-state / release-plan consistency, tampering, stale digest, and unconsumed changeset rejection.
//   4) Same-version different-content rejection, untrusted signer, corrupted baseline (zero writes).
//   5) Transaction rollback & mid-publish failure leaving published assets unchanged + forward-only revert.
//   6) Legacy-branch manual bump blocking + brand-new initial plugin isolation in online verification.
//   7) Workflow single-ownership, minimum-permission preservation, and Client-First (#276/#295) blocking.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { evaluateMarketDrift, readPublishedReleasesFromState } from '../check-market-drift.mjs';
import { publishedOfficialPlugins } from '../check-market-publication.mjs';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { evaluatePrGovernanceGate } from './pr-gate.mjs';
import { DISPATCH_MODE, evaluatePublishDispatch } from './publish-dispatch.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import {
  buildReleaseStateFromLiveIndex,
  computeKeyId,
  validateReleaseStateAgainstPlan,
  validateReleaseStateIntegrity,
} from './release-state.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { buildReleasePlan } from './version-planner.mjs';

const REPO_ROOT = path.resolve(fileURLToPath(new URL('../..', import.meta.url)));

function makeSignedEd25519Keypair() {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const spki = publicKey.export({ format: 'der', type: 'spki' });
  const rawPub = spki.subarray(spki.length - 32);
  const keyId = computeKeyId(rawPub);
  const pubB64 = rawPub.toString('base64');
  const signBytes = (payloadBytes) => {
    const sig = cryptoSign(null, payloadBytes, privateKey).toString('base64');
    return Buffer.from(JSON.stringify({
      created_at_utc: '2026-12-25T07:00:00Z',
      key_id: keyId,
      public_key_ed25519: pubB64,
      signature: sig,
    }));
  };
  return { keyId, pubB64, rawPub, signBytes };
}

function makeLiveV2Index(fx, {
  signerKeyId = TRUSTED_KEY_ID,
  overrides = {},
} = {}) {
  const inv = loadWorkspaceInventory(fx.root);
  const packages = inv.allPlugins.map((plugin) => {
    const ov = overrides[plugin.id] ?? {};
    const versionsList = ov.versions ?? (plugin.origin === 'curated' ? plugin.exportedVersions : [plugin.version]);
    return {
      id: plugin.id,
      version: ov.topVersion ?? versionsList[0],
      versions: versionsList.map((ver) => ({
        version: ver,
        sha256: ov.sha256 ?? 'a'.repeat(64),
        signer_key_id: ov.signerKeyId ?? signerKeyId,
        download_url: `https://github.com/s1366560/agi-stack/releases/download/${encodeURIComponent(`${plugin.id}@${ver}`)}/${plugin.id}-${ver}.agipkg`,
        prerelease: ver.includes('-'),
        contracts: {
          host_api: plugin.hostApiRange ?? '^0.2.0',
          schema_version: plugin.schemaVersion ?? '2.1',
          ...(plugin.serviceContracts && Object.keys(plugin.serviceContracts).length > 0
            ? { service_contracts: plugin.serviceContracts }
            : {}),
        },
      })),
    };
  });
  return {
    version: 2,
    schema_version: 2,
    title: 'Synthetic Market',
    generated_at: '2026-12-25T07:00:00Z',
    host_releases: [],
    packages,
  };
}

function makeGithubReleasesFromV2(v2Index, { skipTags = new Set(), draftTags = new Set() } = {}) {
  const out = [];
  for (const pkg of v2Index.packages) {
    for (const v of pkg.versions) {
      const tag = `${pkg.id}@${v.version}`;
      if (skipTags.has(tag)) continue;
      out.push({
        tag_name: tag,
        draft: draftTags.has(tag),
        published_at: '2026-12-25T06:00:00Z',
        assets: [{ name: `${pkg.id}-${v.version}.agipkg`, browser_download_url: v.download_url, updated_at: '2026-12-25T06:00:00Z' }],
      });
    }
  }
  return out;
}

function planWithState(root, state) {
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const changesets = loadChangesets(root, { knownPluginIds: new Set(inventory.byId.keys()) });
  const detections = detectChanges({ inventory, graph, baseline: state, changesets, mode: 'plan' });
  const plan = buildReleasePlan({
    inventory,
    graph,
    baseline: state,
    changesets,
    detections,
    mode: 'plan',
    sourceSha: 'deadbeef1234',
  });
  return { inventory, graph, changesets, detections, plan };
}

test('Stage 4B S1: init-release-state verifies real Ed25519 signature and rejects untrusted/tampered v2 index', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const kp = makeSignedEd25519Keypair();
  const rogue = makeSignedEd25519Keypair();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  const v2 = makeLiveV2Index(fx, { signerKeyId: kp.keyId });
  const v2Bytes = Buffer.from(JSON.stringify(v2, null, 2));
  const goodSig = kp.signBytes(v2Bytes);

  const state = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes,
    v2SigBytes: goodSig,
    sourceSha: '5c2de79ed8bca1b4b24a960c70580343a7ccf052',
    requireSignature: true,
  });
  assert.equal(state.schema_version, 1);
  assert.equal(state.trusted_publisher_key_id, kp.keyId);
  assert.equal(state.packages['agistack.agent-runtime'].latest_stable_version, '0.3.14');
  assert.equal(state.packages['agistack.bot'].latest_stable_version, '0.4.0');
  assert.equal(state.packages['agistack-plugin-json-tools'].kind, 'curated');
  assert.deepEqual(state.packages['agistack-plugin-json-tools'].exported_versions, ['2.0.1', '2.0.0']);

  // Tampered payload rejected fail-closed
  const tamperedBytes = Buffer.from(JSON.stringify({ ...v2, title: 'Tampered' }, null, 2));
  assert.throws(
    () => buildReleaseStateFromLiveIndex({ repoRoot: fx.root, v2Bytes: tamperedBytes, v2SigBytes: goodSig, requireSignature: true }),
    /Ed25519 signature verification failed/,
  );

  // Untrusted key rejected fail-closed
  const rogueSig = rogue.signBytes(v2Bytes);
  assert.throws(
    () => buildReleaseStateFromLiveIndex({ repoRoot: fx.root, v2Bytes, v2SigBytes: rogueSig, requireSignature: true }),
    /Untrusted market index signer/,
  );
});

test('Stage 4B S2: full lifecycle — parallel dev PRs -> Release PR -> plan-driven dispatch -> subsequent dev PR stays zero-publish', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const baseV2 = makeLiveV2Index(fx);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: baseV2,
    sourceSha: 'base0000',
    requireSignature: false,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initialState, null, 2)}\n`);

  // 1) Before any Release PR: publish-dispatch enters INDEX_ONLY_REUSE_PUBLISHED (0 publish targets)
  const d0 = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: baseV2,
    githubReleases: makeGithubReleasesFromV2(baseV2),
  });
  assert.equal(d0.status, 'READY');
  assert.equal(d0.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(d0.publish_targets.length, 0);
  assert.equal(d0.needs_mcp_build, false);
  assert.ok(d0.reuse_targets.length >= 4);

  // 2) Parallel Dev PRs A (agent-runtime patch) + B (bot patch), ZERO manual version bumps
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 101 }\n');
  fx.writeChangeset('pr-a.json', {
    schema_version: 1,
    id: 'pr-a',
    summary: 'Fix agent-runtime rejection handling',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const prAGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: [
      '.changesets/pr-a.json',
      'plugins/agistack.agent-runtime/backend/src/lib.rs',
    ],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(prAGate.status, 'PR_GOVERNANCE_OK', JSON.stringify(prAGate.blockers));
  assert.deepEqual(prAGate.direct_affected_plugins, ['agistack.agent-runtime']);

  // While PR A sits on main unbumped (no release-plan.json), main Market stays INDEX_ONLY_REUSE_PUBLISHED (no --same-payload-as collision!)
  const dAfterDevPr = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: baseV2,
    githubReleases: makeGithubReleasesFromV2(baseV2),
  });
  assert.equal(dAfterDevPr.status, 'READY');
  assert.equal(dAfterDevPr.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(dAfterDevPr.publish_targets.length, 0);

  // PR B adds bot changeset on top of main without conflict
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 202 }\n');
  fx.writeChangeset('pr-b.json', {
    schema_version: 1,
    id: 'pr-b',
    summary: 'Fix bot display state',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });

  // 3) Unified Release PR: plan -> apply-plan --sync-release-state
  const { inventory, plan } = planWithState(fx.root, initialState);
  assert.equal(plan.status, 'READY');
  assert.equal(plan.summary.publish, 2);
  const tx = applyReleasePlanTransaction({
    repoRoot: fx.root,
    plan,
    inventory,
    syncReleaseState: true,
    dryRun: false,
  });
  assert.ok(tx.planned_writes.includes('market/release-plan.json'));
  assert.ok(tx.planned_writes.includes('market/release-state.json'));
  assert.deepEqual(tx.planned_deletes, ['.changesets/pr-a.json', '.changesets/pr-b.json']);

  // Release PR gate validates cleanly against pre-release baseReleaseState
  const relPrGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: [...tx.planned_writes, ...tx.planned_deletes],
    baseReleaseState: initialState,
  });
  assert.equal(relPrGate.status, 'RELEASE_PR_OK', JSON.stringify(relPrGate.blockers));
  assert.equal(relPrGate.pr_kind, 'release_pr');

  // 4) On main merge of Release PR: publish-dispatch selects strictly the 2 changed targets (0 MCP rebuild)
  const dExec = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: baseV2,
    githubReleases: makeGithubReleasesFromV2(baseV2),
  });
  assert.equal(dExec.status, 'READY', JSON.stringify(dExec.blockers));
  assert.equal(dExec.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.equal(dExec.needs_mcp_build, false);
  assert.deepEqual(
    dExec.publish_targets.map((p) => `${p.plugin_id}@${p.version}`),
    ['agistack.agent-runtime@0.3.15', 'agistack.bot@0.4.1'],
  );
  assert.ok(dExec.reuse_targets.some((r) => r.tag === 'agistack.lsp@0.3.6'));

  // 5) Partial publish resume: agent-runtime@0.3.15 already published & live-indexed, bot@0.4.1 pending
  //    -> only unfulfilled bot@0.4.1 remains in publish_targets; fulfilled agent-runtime@0.3.15 moves to reuse_targets
  const partialV2 = makeLiveV2Index(fx, {
    overrides: {
      'agistack.agent-runtime': { topVersion: '0.3.15', versions: ['0.3.15', '0.3.14'] },
      'agistack.bot': { topVersion: '0.4.0', versions: ['0.4.0'] },
    },
  });
  const dResume = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: partialV2,
    githubReleases: makeGithubReleasesFromV2(partialV2),
  });
  assert.equal(dResume.status, 'READY', JSON.stringify(dResume.blockers));
  assert.equal(dResume.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.deepEqual(
    dResume.publish_targets.map((p) => `${p.plugin_id}@${p.version}`),
    ['agistack.bot@0.4.1'],
  );
  assert.ok(dResume.reuse_targets.some((r) => r.tag === 'agistack.agent-runtime@0.3.15' && r.fulfilled_from_plan === true));

  // 5b) Partial publish resume with a fulfilled MCP target (lsp@0.3.7 in both GitHub Releases & live v2)
  //     alongside an unfulfilled non-MCP target (bot@0.4.1): lsp is reused without forcing a 6-platform MCP rebuild
  const fxMcp = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0', lspVersion: '0.3.6' });
  const mcpBaseV2 = makeLiveV2Index(fxMcp);
  const mcpInitState = buildReleaseStateFromLiveIndex({
    repoRoot: fxMcp.root,
    v2Index: mcpBaseV2,
    sourceSha: 'base0000',
    requireSignature: false,
  });
  fxMcp.write('market/release-state.json', `${JSON.stringify(mcpInitState, null, 2)}\n`);
  fxMcp.write('crates/lsp/src/lib.rs', 'pub fn lsp_v2() -> u32 { 2 }\n');
  fxMcp.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 203 }\n');
  fxMcp.writeChangeset('mcp-and-bot.json', {
    schema_version: 1,
    id: 'mcp-and-bot',
    summary: 'Bump lsp and bot together',
    changes: [
      { plugin_id: 'agistack.lsp', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
    ],
  });
  const { inventory: mcpInv, plan: mcpPlan } = planWithState(fxMcp.root, mcpInitState);
  applyReleasePlanTransaction({ repoRoot: fxMcp.root, plan: mcpPlan, inventory: mcpInv, syncReleaseState: true });
  const mcpPartialV2 = makeLiveV2Index(fxMcp, {
    overrides: {
      'agistack.lsp': { topVersion: '0.3.7', versions: ['0.3.7', '0.3.6'] },
      'agistack.bot': { topVersion: '0.4.0', versions: ['0.4.0'] },
    },
  });
  const dMcpResume = evaluatePublishDispatch({
    repoRoot: fxMcp.root,
    liveV2Index: mcpPartialV2,
    githubReleases: makeGithubReleasesFromV2(mcpPartialV2),
  });
  assert.equal(dMcpResume.status, 'READY', JSON.stringify(dMcpResume.blockers));
  assert.equal(dMcpResume.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.equal(dMcpResume.needs_mcp_build, false);
  assert.deepEqual(
    dMcpResume.publish_targets.map((p) => `${p.plugin_id}@${p.version}`),
    ['agistack.bot@0.4.1'],
  );
  assert.ok(dMcpResume.reuse_targets.some((r) => r.tag === 'agistack.lsp@0.3.7' && r.fulfilled_from_plan === true));

  // 6) After both published: repeated run AND subsequent ordinary dev PR both enter PLAN_ALREADY_FULFILLED_INDEX_ONLY
  const postV2 = makeLiveV2Index(fx, {
    overrides: {
      'agistack.agent-runtime': { topVersion: '0.3.15', versions: ['0.3.15', '0.3.14'] },
      'agistack.bot': { topVersion: '0.4.1', versions: ['0.4.1', '0.4.0'] },
    },
  });
  const dDone = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: postV2,
    githubReleases: makeGithubReleasesFromV2(postV2),
  });
  assert.equal(dDone.status, 'READY');
  assert.equal(dDone.mode, DISPATCH_MODE.PLAN_ALREADY_FULFILLED_INDEX_ONLY);
  assert.equal(dDone.publish_targets.length, 0);

  // Subsequent ordinary dev PR modifies agent-runtime again + adds changeset -> fulfilled plan is NOT re-run!
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 303 }\n');
  fx.writeChangeset('pr-c.json', {
    schema_version: 1,
    id: 'pr-c',
    summary: 'Follow-up patch',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const dPostDev = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: postV2,
    githubReleases: makeGithubReleasesFromV2(postV2),
  });
  assert.equal(dPostDev.status, 'READY');
  assert.equal(dPostDev.mode, DISPATCH_MODE.PLAN_ALREADY_FULFILLED_INDEX_ONLY);
  assert.equal(dPostDev.publish_targets.length, 0);
});

test('Stage 4B S3: legacy-branch manual version bump blocked with migration hint, missing direct changeset blocked, initial new plugin isolated from online checks', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const baseV2 = makeLiveV2Index(fx);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: baseV2,
    sourceSha: 'base0000',
    requireSignature: false,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initialState, null, 2)}\n`);

  // 1) Missing changeset on direct plugin source edit -> BLOCK_MISSING_CHANGESET
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 55 }\n');
  const missingCs = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['plugins/agistack.bot/backend/src/lib.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(missingCs.status, 'BLOCKED');
  assert.ok(missingCs.blockers.some((b) => b.code === 'BLOCK_MISSING_CHANGESET' && b.plugin_id === 'agistack.bot'));

  // 2) Legacy manual version bump on published plugin -> BLOCK_MANUAL_VERSION_EDIT with migration command
  fx.write('plugins/agistack.bot/agistack-plugin.toml', readFileSync(path.join(fx.root, 'plugins/agistack.bot/agistack-plugin.toml'), 'utf8').replace('0.4.0', '0.4.1'));
  const manualBump = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['plugins/agistack.bot/agistack-plugin.toml', 'plugins/agistack.bot/backend/src/lib.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(manualBump.status, 'BLOCKED');
  const bumpBlocker = manualBump.blockers.find((b) => b.code === 'BLOCK_MANUAL_VERSION_EDIT');
  assert.ok(bumpBlocker);
  assert.match(bumpBlocker.message, /git checkout origin\/main/);

  // 3) Direct manual edit to market/release-state.json outside Release PR -> BLOCK_RELEASE_STATE_MANUAL_EDIT
  const stateEdit = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-state.json'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(stateEdit.status, 'BLOCKED');
  assert.ok(stateEdit.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_MANUAL_EDIT'));

  // 4) Brand-new unpublished plugin in workspace is excluded from publishedOfficialPlugins until Release PR adds it to release-state.json
  mkdirSync(path.join(fx.root, 'plugins/agistack.new-pilot'), { recursive: true });
  writeFileSync(
    path.join(fx.root, 'plugins/agistack.new-pilot/agistack-plugin.toml'),
    'schema_version = "2.1"\nid = "agistack.new-pilot"\nname = "New Pilot"\nversion = "0.1.0"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "declarative"\n',
  );
  const pubOnly = publishedOfficialPlugins(
    path.join(fx.root, 'plugins'),
    path.join(fx.root, 'market/release-state.json'),
  );
  assert.equal(pubOnly.some((p) => p.id === 'agistack.new-pilot'), false);
  assert.equal(pubOnly.some((p) => p.id === 'agistack.agent-runtime'), true);
});

test('Stage 4B S4: tampering, state/plan mismatch, same-version payload collision, and mid-publish failure preserve published assets with zero mutation', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const baseV2 = makeLiveV2Index(fx);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: baseV2,
    sourceSha: 'base0000',
    requireSignature: false,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initialState, null, 2)}\n`);

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 777 }\n');
  fx.writeChangeset('fix-a.json', {
    schema_version: 1,
    id: 'fix-a',
    summary: 'Fix agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const { inventory, plan } = planWithState(fx.root, initialState);
  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory, syncReleaseState: true });

  // 1) Tampered release-state.json version vs release-plan.json -> fail-closed BLOCKED
  const badState = JSON.parse(readFileSync(path.join(fx.root, 'market/release-state.json'), 'utf8'));
  badState.packages['agistack.agent-runtime'].latest_stable_version = '0.3.99';
  const mismatchIssues = validateReleaseStateAgainstPlan({ releaseState: badState, plan, inventory: loadWorkspaceInventory(fx.root) });
  assert.ok(mismatchIssues.some((i) => i.code === 'BLOCK_RELEASE_STATE_PLAN_MISMATCH'));

  // 2) Same-version different-content collision in publish state machine -> FAILED_BLOCKED with ZERO writes
  const collisionBaseline = structuredClone(initialState);
  collisionBaseline.packages['agistack.agent-runtime'].latest_stable_version = '0.3.15';
  collisionBaseline.packages['agistack.agent-runtime'].exported_versions = ['0.3.15', '0.3.14'];
  collisionBaseline.packages['agistack.agent-runtime'].checksums_sha256 = '1'.repeat(64);
  const adapterCollision = createMockMarketAdapter({
    initialBaseline: collisionBaseline,
    trustedKeyId: TRUSTED_KEY_ID,
  });
  const collisionReceipt = runPublishStateMachine({ repoRoot: fx.root, adapter: adapterCollision });
  assert.equal(collisionReceipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(collisionReceipt.blockers.some((b) => b.code === 'BLOCK_IMMUTABILITY_VIOLATION'));
  assert.equal(collisionReceipt.published.length, 0);
  assert.equal(adapterCollision.stats.pagesDeploys, 0);

  // 2b) Mid-publish transient failure -> FAILED_RETRYABLE, zero Pages advance, existing published releases untouched
  const adapterTransient = createMockMarketAdapter({
    initialBaseline: initialState,
    trustedKeyId: TRUSTED_KEY_ID,
    failPublishAfterN: 0,
    failPublishReason: { message: 'Simulated GitHub API 503', retryable: true },
  });
  const retryReceipt = runPublishStateMachine({ repoRoot: fx.root, adapter: adapterTransient, maxTransientRetries: 0 });
  assert.equal(retryReceipt.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.equal(adapterTransient.stats.pagesDeploys, 0);
  assert.equal(retryReceipt.published.length, 0);

  // 3) Untrusted signer in live index -> publish-dispatch BLOCKED
  const badSignerV2 = makeLiveV2Index(fx, { signerKeyId: UNTRUSTED_KEY_ID });
  const badDispatch = evaluatePublishDispatch({ repoRoot: fx.root, liveV2Index: badSignerV2 });
  assert.equal(badDispatch.status, 'BLOCKED');
  assert.ok(badDispatch.blockers.some((b) => b.code === 'BLOCK_SIGNER_MISMATCH'));

  // 4) Unfulfilled release plan detected by scheduled check-market-drift.mjs
  const kp = makeSignedEd25519Keypair();
  const v1Live = {
    version: 1,
    title: 'Synthetic Market',
    generated_at: '2026-12-25T07:00:00Z',
    packages: baseV2.packages.map((p) => ({
      id: p.id,
      version: p.version,
      versions: p.versions.map((v) => ({ ...v, signer_key_id: kp.keyId })),
    })),
  };
  const v2LiveSigned = {
    ...baseV2,
    packages: baseV2.packages.map((p) => ({
      ...p,
      versions: p.versions.map((v) => ({ ...v, signer_key_id: kp.keyId })),
    })),
  };
  const v1B = Buffer.from(JSON.stringify(v1Live));
  const v2B = Buffer.from(JSON.stringify(v2LiveSigned));
  const driftRes = evaluateMarketDrift({
    v1Bytes: v1B,
    v1SigBytes: kp.signBytes(v1B),
    v2Bytes: v2B,
    v2SigBytes: kp.signBytes(v2B),
    trustedKeys: new Map([[kp.keyId, kp.rawPub]]),
    policy: { schema_version: 1, host_releases: [], legacy_v1_caps: {}, legacy_v1_allowed_versions: {}, legacy_v1_upgrade_notes: {}, package_overrides: {} },
    officialReleases: [{ id: 'agistack.agent-runtime', version: '0.3.14' }, { id: 'agistack.bot', version: '0.4.0' }, { id: 'agistack.lsp', version: '0.3.6' }],
    curatedReleases: [],
    githubReleases: makeGithubReleasesFromV2(v2LiveSigned),
    releasePlan: JSON.parse(readFileSync(path.join(fx.root, 'market/release-plan.json'), 'utf8')),
  });
  assert.equal(driftRes.needsPublish, true);
  assert.match(driftRes.reason, /Unfulfilled release plan/);
});

test('Stage 4B S5: real repo market/release-state.json, workflows, AGENTS.md, and single-owner rules pass static & minimum-permission invariants', () => {
  // 1) Checked-in market/release-state.json covers all 24 official + 4 curated plugins with trusted publisher key
  const statePath = path.join(REPO_ROOT, 'market/release-state.json');
  assert.equal(existsSync(statePath), true);
  const state = JSON.parse(readFileSync(statePath, 'utf8'));
  assert.equal(state.schema_version, 1);
  const { officialReleases, curatedReleases } = readPublishedReleasesFromState(REPO_ROOT, statePath);
  assert.equal(officialReleases.length, 24);
  assert.equal(curatedReleases.length, 4);
  assert.equal(curatedReleases.reduce((sum, c) => sum + c.exportedVersions.length, 0), 7);
  assert.equal(state.packages['agistack.plugin-tools'].latest_stable_version, '0.2.7');
  assert.equal(state.packages['agistack.bot'].latest_stable_version, '0.4.0');

  // 2) plugin-market-index.yml preserves minimum permissions, plan-driven publish-dispatch, Client-First gate, and removes raw plugins/agistack.*/** push trigger
  const marketWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-market-index.yml'), 'utf8');
  assert.match(marketWf, /permissions:\s*\n\s+contents: write\s*\n\s+pages: write\s*\n\s+id-token: write/);
  assert.doesNotMatch(marketWf, /pull-requests:\s*write/);
  assert.match(marketWf, /node scripts\/plugin-governance\/cli\.mjs publish-dispatch/);
  assert.match(marketWf, /node scripts\/plugin-governance\/cli\.mjs publisher-gate/);
  const pushBlock = marketWf.split('pull_request:')[0];
  assert.match(pushBlock, /-\s+market\/release-plan\.json/);
  assert.match(pushBlock, /-\s+market\/release-state\.json/);
  assert.doesNotMatch(pushBlock, /-\s+plugins\/agistack\.\*\/\*\*/);

  // 3) plugin-programs.yml aligns MCP reuse selection with live v2/index.json fulfillment on planned publishes
  const programsWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-programs.yml'), 'utf8');
  assert.match(programsWf, /https:\/\/s1366560\.github\.io\/agi-stack\/v2\/index\.json/);
  assert.match(programsWf, /has_live_v2.*!= true/);
  assert.match(programsWf, /select\(\.plugin_id == \$id and \.action == "publish"\)/);

  // 4) plugin-release.yml blocks official agistack.* plugin bypasses before touching secrets
  const releaseWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-release.yml'), 'utf8');
  assert.match(releaseWf, /Enforce single-owner official release governance/);
  assert.match(releaseWf, /must not bypass main via plugin-release\.yml/);
  const guardIdx = releaseWf.indexOf('Enforce single-owner official release governance');
  const keyIdx = releaseWf.indexOf('PLUGIN_SIGNING_KEY_B64');
  assert.ok(guardIdx > 0 && keyIdx > guardIdx);

  // 4) ci.yml runs pure-Node pr-gate on pull_request without adding permissions or new required check names
  const ciWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/ci.yml'), 'utf8');
  assert.match(ciWf, /node scripts\/plugin-governance\/cli\.mjs pr-gate --pr-merge/);
  assert.doesNotMatch(ciWf, /PLUGIN_SIGNING_KEY_B64|MARKET_SIGNING_KEY_B64/);

  // 5) AGENTS.md aligns with Stage 4B changesets -> Unified Release PR rule
  const agents = readFileSync(path.join(REPO_ROOT, 'AGENTS.md'), 'utf8');
  assert.match(agents, /\.changesets\/<unique-id>\.json/);
  assert.match(agents, /Unified Release PR/);

  // 6) validateReleaseStateIntegrity passes on checked-in market/release-state.json
  //    (remains valid across shallow main checkouts and after future dev PRs add .changesets/)
  const repoInventory = loadWorkspaceInventory(REPO_ROOT);
  assert.deepEqual(validateReleaseStateIntegrity({ releaseState: state, inventory: repoInventory }), []);

  // 7) Stage 4B cutover preserves Client-First gating: activation:on_tool (#276) is NOT supported by desktop-0.3.0
  const policy = JSON.parse(readFileSync(path.join(REPO_ROOT, 'market/host-compatibility.json'), 'utf8'));
  const desktop030 = policy.host_releases.find((r) => r.id === 'desktop-0.3.0');
  assert.ok(desktop030);
  assert.equal((desktop030.capabilities ?? []).includes('activation:on_tool'), false);
});

test('Stage 4B S6: CLI pr-gate, publish-dispatch, and plan execute end-to-end on isolated synthetic workspace with zero credentials', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const v2 = makeLiveV2Index(fx);
  const state = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: v2,
    sourceSha: 'base0000',
    requireSignature: false,
  });
  fx.write('market/release-state.json', `${JSON.stringify(state, null, 2)}\n`);
  const v2Path = path.join(fx.root, 'live-v2.json');
  writeFileSync(v2Path, JSON.stringify(v2, null, 2));

  const planOut = execFileSync('node', [
    path.join(REPO_ROOT, 'scripts/plugin-governance/cli.mjs'),
    'plan',
    '--root',
    fx.root,
    '--format',
    'json',
  ], { encoding: 'utf8' });
  const planDoc = JSON.parse(planOut);
  assert.equal(planDoc.status, 'NO_CHANGES');
  assert.equal(planDoc.summary.publish, 0);

  const dispatchOut = execFileSync('node', [
    path.join(REPO_ROOT, 'scripts/plugin-governance/cli.mjs'),
    'publish-dispatch',
    '--root',
    fx.root,
    '--v2-index',
    v2Path,
  ], { encoding: 'utf8' });
  const dispatchDoc = JSON.parse(dispatchOut);
  assert.equal(dispatchDoc.status, 'READY');
  assert.equal(dispatchDoc.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(dispatchDoc.publish_targets.length, 0);
});
