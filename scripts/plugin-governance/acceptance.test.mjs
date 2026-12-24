// Stage 4 Defensive Synthetic Acceptance Suite (Scenarios S1-S10).
// Proves end-to-end on real isolated Git repositories + offline mock market:
//   - Normal collaboration collisions are prevented cleanly (S1-S4, S9, S10)
//   - Real integrity, immutability, signer, and noise anomalies stay HARD BLOCKED (S5-S8)
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { VERDICT } from './change-detector.mjs';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
import { createInMemoryPrClient, createMockMarketAdapter, formatReleaseTag } from './mock-market.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import { orchestrateReleasePr } from './release-pr.mjs';

function git(cwd, args) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

function initRepo(t, root) {
  const bareDir = mkdtempSync(path.join(tmpdir(), 'agistack-acc-origin-'));
  t.after(() => rmSync(bareDir, { recursive: true, force: true }));
  git(bareDir, ['init', '--bare', '--initial-branch=main']);
  git(root, ['init', '--initial-branch=main']);
  git(root, ['config', 'user.email', 'acceptance@agistack.test']);
  git(root, ['config', 'user.name', 'Acceptance Bot']);
  git(root, ['add', '-A']);
  git(root, ['commit', '-m', 'chore: baseline']);
  git(root, ['remote', 'add', 'origin', bareDir]);
  git(root, ['push', '-u', 'origin', 'main']);
  return bareDir;
}

function mergeReleasePrAndPublish({ root, prBranch, market }) {
  git(root, ['merge', '--ff-only', prBranch]);
  git(root, ['push', 'origin', 'main']);
  return runPublishStateMachine({ repoRoot: root, adapter: market });
}

test('S1: two parallel PRs modifying the same plugin merge without conflict and receive one aggregated version bump', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  // Parallel PR A on its own branch (patch) - touches zero formal version files
  git(fx.root, ['checkout', '-b', 'feat/pr-a', 'main']);
  fx.write('plugins/agistack.agent-runtime/backend/src/feature_a.rs', 'pub fn a() -> u32 { 1 }\n');
  fx.writeChangeset('pr-a.json', {
    schema_version: 1,
    id: 'pr-a',
    summary: 'PR A patch fix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'fix(agent): pr-a']);

  // Parallel PR B branched from the SAME original main (minor) - also touches zero formal version files
  git(fx.root, ['checkout', '-b', 'feat/pr-b', 'main']);
  fx.write('plugins/agistack.agent-runtime/backend/src/feature_b.rs', 'pub fn b() -> u32 { 2 }\n');
  fx.writeChangeset('pr-b.json', {
    schema_version: 1,
    id: 'pr-b',
    summary: 'PR B minor feature',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat(agent): pr-b']);

  // Both parallel PRs merge cleanly to main with ZERO conflicts
  git(fx.root, ['checkout', 'main']);
  git(fx.root, ['merge', '--no-edit', 'feat/pr-a']);
  git(fx.root, ['merge', '--no-edit', 'feat/pr-b']);

  const prRes = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
  });
  assert.equal(prRes.action, 'CREATED_PR');
  const agent = prRes.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agent.from_version, '0.3.13');
  assert.equal(agent.to_version, '0.4.0');
  assert.equal(prRes.plan.summary.publish, 1);

  const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: prRes.branch, market });
  assert.equal(receipt.state, PUBLISH_STATE.COMPLETED);
  assert.equal(receipt.published.length, 1);
  assert.equal(receipt.published[0].tag, 'plugin-agistack.agent-runtime-v0.4.0');
  assert.equal(market.stats.builds.length, 1);
});

test('S2: shared SDK, lockfile, noop comment, and non-host MCP cfg(unix) changes resolve with exact blast radius', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();

  // S2a: Comment-only edit in crates/plugin-abi with identical Layer-2 payload + unrelated operator/Cargo.lock edit -> NO_CHANGES
  fx.write('crates/plugin-abi/src/lib.rs', '// doc comment only\npub const ABI_VER: u32 = 1;\n');
  fx.write('apps/operator/src/main.rs', 'fn main() { /* unrelated */ }\n');
  const noopRes = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: baseline,
    prClient,
    dryRun: true,
    payloadProbe: (_plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: [],
      checksumsSha256: base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(noopRes.action, 'NO_CHANGES');
  assert.equal(noopRes.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').verdict, VERDICT.REUSE_NOOP_DIFF);

  // S2b: Non-host #[cfg(unix)] edit in crates/lsp checked only on Windows host -> MUST stay PENDING_MATRIX_VERIFY (BLOCKED for final plan!)
  fx.write('crates/lsp/src/client.rs', 'pub fn connect() -> u32 { 1 }\n#[cfg(unix)]\npub fn unix_fd() -> u32 { 77 }\n');
  const singleHostRes = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: baseline,
    prClient,
    dryRun: true,
    payloadProbe: (plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: plugin.id === 'agistack.lsp' ? ['windows-x86_64'] : node.targetVariants,
      changedVariants: [],
      checksumsSha256: base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(singleHostRes.action, 'BLOCKED');
  assert.ok(singleHostRes.plan.blockers.some((b) => b.code === VERDICT.PENDING_MATRIX_VERIFY && b.plugin_id === 'agistack.lsp'));

  // S2c: Full 6-platform matrix check finds Linux/macOS diff -> accurately bumps lsp 0.3.6 -> 0.3.7 and publishes all 6 variants
  const fullMatrixRes = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: baseline,
    prClient,
    dryRun: true,
    payloadProbe: (plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: plugin.id === 'agistack.lsp' ? ['linux-x86_64', 'linux-aarch64', 'macos-x86_64', 'macos-aarch64'] : [],
      checksumsSha256: plugin.id === 'agistack.lsp' ? '1'.repeat(64) : base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(fullMatrixRes.action, 'DRY_RUN_CREATE_PR');
  assert.equal(fullMatrixRes.plan.summary.publish, 1);
  assert.equal(fullMatrixRes.plan.items.find((i) => i.plugin_id === 'agistack.lsp').to_version, '0.3.7');
});

test('S3: no-change retry and repeated Release PR planning on identical state never double-bump', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 10 }\n');
  fx.writeChangeset('bot-once.json', {
    schema_version: 1,
    id: 'bot-once',
    summary: 'Bot patch',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'fix(bot): patch']);

  const first = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  const second = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  assert.equal(first.action, 'CREATED_PR');
  assert.equal(second.action, 'NOOP_EXISTING_PR');
  assert.equal(first.plan.plan_sha256, second.plan.plan_sha256);

  const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: first.branch, market });
  assert.equal(receipt.state, PUBLISH_STATE.COMPLETED);

  // Re-running planner post-publish with updated release-state -> NO_CHANGES, zero bumps
  const postPublish = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: receipt.updated_release_state,
    prClient,
  });
  assert.equal(postPublish.action, 'NO_CHANGES');
});

test('S4: mid-publish cancellation after 2/3 releases recovers idempotently via --same-payload-as without overwrites', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({
    initialBaseline,
    failPublishAfterN: 2,
    failPublishReason: { message: 'Workflow run cancelled mid-publish', cancelled: true },
  });

  // All 3 official plugins change in one batch
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 20 }\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 20 }\n');
  fx.write('crates/lsp/src/client.rs', 'pub fn connect() -> u32 { 20 }\n');
  fx.writeChangeset('three-pack.json', {
    schema_version: 1,
    id: 'three-pack',
    summary: 'Update all three official plugins',
    changes: [
      { plugin_id: 'agistack.agent-runtime', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
      { plugin_id: 'agistack.lsp', bump: 'patch' },
    ],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: update three plugins']);

  const prRes = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
    payloadProbe: (_plugin, node) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: node.targetVariants,
      checksumsSha256: '2'.repeat(64),
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(prRes.action, 'CREATED_PR');
  assert.equal(prRes.plan.summary.publish, 3);

  // Run 1: publishes 2/3 then gets cancelled -> FAILED_RETRYABLE, Pages NOT deployed
  const run1 = mergeReleasePrAndPublish({ root: fx.root, prBranch: prRes.branch, market });
  assert.equal(run1.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.equal(run1.published.length, 2);
  assert.equal(market.stats.pagesDeploys, 0);

  // Run 2: resume on the EXACT same main Release commit -> skips 2 via --same-payload-as, publishes 3rd, deploys Pages!
  market.clearFaults();
  const run2 = runPublishStateMachine({ repoRoot: fx.root, adapter: market });
  assert.equal(run2.state, PUBLISH_STATE.COMPLETED);
  assert.equal(run2.skipped_idempotent.length, 2);
  assert.equal(run2.published.length, 1);
  assert.equal(run2.published[0].plugin_id, 'agistack.lsp');
  assert.equal(market.stats.publishes.length, 3);
  assert.equal(market.stats.pagesDeploys, 1);
});

test('S5: same version with different payload is HARD BLOCKED in VERIFY_ALL with zero external release writes', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 31 }\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 31 }\n');
  fx.writeChangeset('s5.json', {
    schema_version: 1,
    id: 's5',
    summary: 'Update agent and bot',
    changes: [
      { plugin_id: 'agistack.agent-runtime', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
    ],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: s5']);

  const prRes = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  assert.equal(prRes.action, 'CREATED_PR');

  // Inject an existing immutable release at agistack.agent-runtime@0.3.14 with DIFFERENT payload bytes!
  market.injectExternalRelease({
    plugin_id: 'agistack.agent-runtime',
    version: '0.3.14',
    checksums_sha256: '9'.repeat(64),
    payload_digest: '8'.repeat(64),
  });

  const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: prRes.branch, market });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(receipt.blockers.some((b) => b.code === 'BLOCK_IMMUTABILITY_VIOLATION' && b.plugin_id === 'agistack.agent-runtime'));
  // All-or-nothing gate: ZERO releases published (not even agistack.bot@0.3.7!), ZERO Pages deploy!
  assert.equal(market.stats.publishes.length, 0);
  assert.equal(market.stats.pagesDeploys, 0);
  assert.equal(market.releases.get('plugin-agistack.agent-runtime-v0.3.14').checksums_sha256, '9'.repeat(64));
});

test('S6: signer mismatch or revoked publisher is HARD BLOCKED and never triggers a version bump', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 60 }\n');
  fx.writeChangeset('s6.json', {
    schema_version: 1,
    id: 's6',
    summary: 'Update agent runtime',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: s6']);

  const prRes = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: initialBaseline, prClient });
  assert.equal(prRes.action, 'CREATED_PR');

  // S6a: Candidate built with untrusted signer key -> hard-blocked in VERIFY_ALL, zero publishes
  const badSignerMarket = createMockMarketAdapter({
    initialBaseline,
    overrideBuildSignerKeyId: UNTRUSTED_KEY_ID,
  });
  const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: prRes.branch, market: badSignerMarket });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(receipt.blockers.some((b) => b.code === 'BLOCK_SIGNER_MISMATCH'));
  assert.equal(badSignerMarket.stats.publishes.length, 0);

  // S6b: Publisher removed from trusted-publishers.json -> planner blocks immediately without proposing any bump
  fx.write('market/trusted-publishers.json', '[]');
  const revokedPlan = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: initialBaseline,
    prClient,
    dryRun: true,
  });
  assert.equal(revokedPlan.action, 'BLOCKED');
  assert.ok(revokedPlan.plan.blockers.some((b) => b.code === VERDICT.BLOCK_SIGNER_MISMATCH));
});

test('S7: corrupted historical artifact is HARD BLOCKED in both planner and publish state machine', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 70 }\n');
  fx.writeChangeset('s7.json', {
    schema_version: 1,
    id: 's7',
    summary: 'Update agent runtime',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: s7']);

  const prRes = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  assert.equal(prRes.action, 'CREATED_PR');

  // Corrupt reused historical release plugin-agistack.lsp-v0.3.6
  market.corruptRelease(formatReleaseTag('agistack.lsp', '0.3.6'));

  // Planner blocks on corrupted baseline (never bumps lsp to mask corruption)
  const blockedPlan = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
    dryRun: true,
  });
  assert.equal(blockedPlan.action, 'BLOCKED');
  assert.ok(blockedPlan.plan.blockers.some((b) => b.code === VERDICT.BLOCK_CORRUPTED_BASELINE && b.plugin_id === 'agistack.lsp'));

  // Publish state machine also blocks with zero external writes
  const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: prRes.branch, market });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(receipt.blockers.some((b) => b.code === 'BLOCK_CORRUPTED_BASELINE' && b.plugin_id === 'agistack.lsp'));
  assert.equal(market.stats.publishes.length, 0);
});

test('S8: rebuild noise on unchanged inputs is HARD BLOCKED and never triggers a version bump', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();

  const res = orchestrateReleasePr({
    repoRoot: fx.root,
    liveBaseline: initialBaseline,
    prClient,
    forceVerifyUnchanged: true,
    payloadProbe: (plugin, node, base) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: plugin.id === 'agistack.bot' ? ['portable'] : [],
      checksumsSha256: plugin.id === 'agistack.bot' ? '7'.repeat(64) : base.checksums_sha256,
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(res.action, 'BLOCKED');
  assert.ok(res.plan.blockers.some((b) => b.code === VERDICT.BLOCK_REBUILD_NOISE && b.plugin_id === 'agistack.bot'));
  assert.equal(prClient.listOpenReleasePrs().length, 0);
});

test('S9: concurrent main drift and external published drift block stale Release PR and replan cleanly without force-push', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  const bareDir = initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 90 }\n');
  fx.writeChangeset('s9-first.json', {
    schema_version: 1,
    id: 's9-first',
    summary: 'Initial agent patch',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: s9-first']);
  git(fx.root, ['push', 'origin', 'main']);

  const pr1 = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  assert.equal(pr1.action, 'CREATED_PR');
  assert.match(pr1.branch, /-1$/);

  // S9a: External out-of-band hotfix publishes 0.3.14 -> checking PR #1 branch fails PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED
  market.injectExternalRelease({ plugin_id: 'agistack.agent-runtime', version: '0.3.14' });
  git(fx.root, ['checkout', pr1.branch]);
  const driftCheck = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: market.fetchLiveBaseline() });
  assert.equal(driftCheck.valid, false);
  assert.equal(driftCheck.status, 'PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED');

  // S9b: Concurrent main commit also changes bot -> replan closes PR #1 and creates monotonic non-force-push branch -2 at 0.3.15
  git(fx.root, ['checkout', 'main']);
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 91 }\n');
  fx.writeChangeset('s9-second.json', {
    schema_version: 1,
    id: 's9-second',
    summary: 'Concurrent bot patch',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: s9-second']);
  git(fx.root, ['push', 'origin', 'main']);

  // Merge main into PR #1 to simulate PR merge-queue validation on stale PR #1 -> STALE_PLAN_REPLAN_REQUIRED
  git(fx.root, ['checkout', pr1.branch]);
  git(fx.root, ['merge', '--no-edit', 'main']);
  const staleCheck = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: initialBaseline });
  assert.equal(staleCheck.valid, false);
  assert.equal(staleCheck.status, 'STALE_PLAN_REPLAN_REQUIRED');

  // Replan from main -> closes PR #1, creates branch -2 allocating 0.3.15 (above external 0.3.14) and bot 0.3.7
  git(fx.root, ['checkout', 'main']);
  const pr2 = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: market.fetchLiveBaseline(), prClient });
  assert.equal(pr2.action, 'CREATED_PR');
  assert.match(pr2.branch, /-2$/);
  assert.deepEqual(pr2.closed_prs, [pr1.pr.number]);
  assert.equal(pr2.plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.15');
  assert.equal(pr2.plan.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.3.7');
  // Both immutable branches exist on remote (proving zero force-push / branch rewrite)
  const remoteBranches = git(bareDir, ['branch', '--list', 'release/plugins/*']);
  assert.ok(remoteBranches.includes(pr1.branch));
  assert.ok(remoteBranches.includes(pr2.branch));
});

test('S10: prerelease lifecycle, stable graduation, forward-revert, and dependency version_range incompatibility', (t) => {
  // 1) Prerelease -> rc.1 -> rc.2 -> graduate 0.4.0 -> publish 0.4.1 -> git revert -> forward-roll 0.4.2
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botDepRange: '>=0.3.0 <1.0.0 || >=0.4.0-rc.1 <1.0.0' });
  let currentState = fx.buildBaseline();
  initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline: currentState });

  const stepRelease = (label, editFn, changeset) => {
    editFn();
    fx.writeChangeset(`${label}.json`, changeset);
    git(fx.root, ['add', '-A']);
    git(fx.root, ['commit', '-m', `feat: ${label}`]);
    const pr = orchestrateReleasePr({ repoRoot: fx.root, remote: 'origin', liveBaseline: currentState, prClient });
    assert.equal(pr.action, 'CREATED_PR', `Expected CREATED_PR for ${label}`);
    const receipt = mergeReleasePrAndPublish({ root: fx.root, prBranch: pr.branch, market });
    assert.equal(receipt.state, PUBLISH_STATE.COMPLETED, `Expected COMPLETED for ${label}`);
    currentState = receipt.updated_release_state;
    return { pr, receipt };
  };

  const rc1 = stepRelease(
    'rc1',
    () => fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 401 }\n'),
    {
      schema_version: 1,
      id: 'rc1',
      summary: '0.4.0-rc.1',
      changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'prerelease', prerelease_tag: 'rc', target_level: 'minor' }],
    },
  );
  assert.equal(rc1.receipt.published[0].version, '0.4.0-rc.1');
  assert.equal(rc1.receipt.published[0].prerelease, true);

  const rc2 = stepRelease(
    'rc2',
    () => fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 402 }\n'),
    {
      schema_version: 1,
      id: 'rc2',
      summary: '0.4.0-rc.2',
      changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'prerelease', prerelease_tag: 'rc', target_level: 'minor' }],
    },
  );
  assert.equal(rc2.receipt.published[0].version, '0.4.0-rc.2');
  assert.equal(rc2.receipt.published[0].prerelease, true);

  const stable040 = stepRelease(
    'grad',
    () => {},
    {
      schema_version: 1,
      id: 'grad',
      summary: 'Graduate 0.4.0',
      changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'graduate' }],
    },
  );
  assert.equal(stable040.receipt.published[0].version, '0.4.0');
  assert.equal(stable040.receipt.published[0].prerelease, false);

  const bad041 = stepRelease(
    'bad-041',
    () => fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 9999 }\n'),
    {
      schema_version: 1,
      id: 'bad-041',
      summary: 'Regression in 0.4.1',
      changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
    },
  );
  assert.equal(bad041.receipt.published[0].version, '0.4.1');

  // Forward-revert: restore code back to 0.4.0 behavior + patch changeset with revert_of -> publishes 0.4.2 (0.4.1 stays immutable!)
  const rev042 = stepRelease(
    'revert-041',
    () => fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 402 }\n'),
    {
      schema_version: 1,
      id: 'revert-041',
      summary: 'Revert regression from 0.4.1',
      changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch', revert_of: '0.4.1' }],
    },
  );
  assert.equal(rev042.receipt.published[0].version, '0.4.2');
  assert.ok(market.releases.has('plugin-agistack.agent-runtime-v0.4.1'));
  assert.ok(market.releases.has('plugin-agistack.agent-runtime-v0.4.2'));

  // 2) Cross-plugin dependencies[*].version_range incompatibility blocks incompatible bump
  const fxCompat = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botDepRange: '^0.3.0' });
  const compatBase = fxCompat.buildBaseline();
  fxCompat.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 500 }\n');
  fxCompat.writeChangeset('break-bot.json', {
    schema_version: 1,
    id: 'break-bot',
    summary: 'Minor bump to 0.4.0 breaking bot ^0.3.0',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });
  const blockedCompat = orchestrateReleasePr({
    repoRoot: fxCompat.root,
    liveBaseline: compatBase,
    prClient: createInMemoryPrClient(),
    dryRun: true,
  });
  assert.equal(blockedCompat.action, 'BLOCKED');
  assert.ok(blockedCompat.plan.blockers.some((b) => b.code === 'BLOCK_DEPENDENCY_RANGE_INCOMPATIBLE' && b.plugin_id === 'agistack.bot'));
});
