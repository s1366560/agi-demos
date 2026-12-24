// Synthetic defensive acceptance tests extending S4 recovery & refresh isolation:
//   - S4a: remote release write committed but receipt lost -> idempotent read-back
//          recovery (both in-run retry and cross-run resume) with zero overwrites
//   - S4b: partial draft release or missing assets/variants -> stays incomplete,
//          hard-blocks before INDEX_AND_VERIFY, never advances market index/Pages
//   - Refresh isolation: ordinary scheduled/unrelated refreshes never supersede
//          or replace a waiting formal Release PR plan
// All runs use isolated synthetic temp Git repos and offline mock market stores.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { TRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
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
  const bareDir = mkdtempSync(path.join(tmpdir(), 'agistack-rec-origin-'));
  t.after(() => rmSync(bareDir, { recursive: true, force: true }));
  git(bareDir, ['init', '--bare', '--initial-branch=main']);
  git(root, ['init', '--initial-branch=main']);
  git(root, ['config', 'user.email', 'recovery@agistack.test']);
  git(root, ['config', 'user.name', 'Recovery Bot']);
  git(root, ['add', '-A']);
  git(root, ['commit', '-m', 'chore: baseline']);
  git(root, ['remote', 'add', 'origin', bareDir]);
  git(root, ['push', '-u', 'origin', 'main']);
  return bareDir;
}

function prepareThreePluginRelease(t, fx, market, prClient) {
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 301 }\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 301 }\n');
  fx.write('crates/lsp/src/client.rs', 'pub fn connect() -> u32 { 301 }\n');
  fx.writeChangeset('three-recovery.json', {
    schema_version: 1,
    id: 'three-recovery',
    summary: 'Update agent-runtime, bot, and lsp for synthetic S4 recovery checks',
    changes: [
      { plugin_id: 'agistack.agent-runtime', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
      { plugin_id: 'agistack.lsp', bump: 'patch' },
    ],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: three plugin synthetic change']);
  git(fx.root, ['push', 'origin', 'main']);

  const prRes = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
    payloadProbe: (_plugin, node) => ({
      status: 'ok',
      verifiedVariants: node.targetVariants,
      changedVariants: node.targetVariants,
      checksumsSha256: '4'.repeat(64),
      signerKeyId: TRUSTED_KEY_ID,
    }),
  });
  assert.equal(prRes.action, 'CREATED_PR');
  git(fx.root, ['merge', '--ff-only', prRes.branch]);
  git(fx.root, ['push', 'origin', 'main']);
  return prRes;
}

test('S4a: committed remote write with lost HTTP receipt recovers via idempotent read-back on both in-run retry and cross-run resume', (t) => {
  // 1) In-run retry: bot commits remotely then loses HTTP response -> retry reads back committed release instead of failing overwrite
  const fx1 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const base1 = fx1.buildBaseline();
  initRepo(t, fx1.root);
  const market1 = createMockMarketAdapter({
    initialBaseline: base1,
    loseReceiptForPluginId: 'agistack.bot',
  });
  prepareThreePluginRelease(t, fx1, market1, createInMemoryPrClient());

  const inRunReceipt = runPublishStateMachine({ repoRoot: fx1.root, adapter: market1, maxTransientRetries: 1 });
  assert.equal(inRunReceipt.state, PUBLISH_STATE.COMPLETED);
  assert.ok(inRunReceipt.skipped_idempotent.some(
    (s) => s.plugin_id === 'agistack.bot' && s.status === 'IDEMPOTENT_READBACK_AFTER_LOST_RECEIPT',
  ));
  assert.equal(inRunReceipt.published.length, 2);
  assert.equal(market1.stats.publishes.length, 3);
  assert.equal(market1.stats.indexGenerations, 1);
  assert.equal(market1.stats.pagesDeploys, 1);

  // 2) Cross-run resume (maxTransientRetries: 0): Run 1 exits FAILED_RETRYABLE without receipt for bot or index advance,
  //    Run 2 reads back both committed releases (agent-runtime & bot), publishes remaining lsp, and finishes cleanly
  const fx2 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const base2 = fx2.buildBaseline();
  initRepo(t, fx2.root);
  const market2 = createMockMarketAdapter({
    initialBaseline: base2,
    loseReceiptForPluginId: 'agistack.bot',
  });
  prepareThreePluginRelease(t, fx2, market2, createInMemoryPrClient());

  const run1 = runPublishStateMachine({ repoRoot: fx2.root, adapter: market2, maxTransientRetries: 0 });
  assert.equal(run1.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.equal(run1.published.length, 1);
  assert.equal(run1.published[0].plugin_id, 'agistack.agent-runtime');
  // Remote already committed bot despite lost receipt, while market index & Pages have NOT advanced
  assert.equal(market2.releases.has(formatReleaseTag('agistack.bot', '0.3.7')), true);
  assert.equal(market2.stats.indexGenerations, 0);
  assert.equal(market2.stats.pagesDeploys, 0);

  market2.clearFaults();
  const run2 = runPublishStateMachine({ repoRoot: fx2.root, adapter: market2 });
  assert.equal(run2.state, PUBLISH_STATE.COMPLETED);
  assert.deepEqual(
    run2.skipped_idempotent.map((s) => s.plugin_id).sort(),
    ['agistack.agent-runtime', 'agistack.bot'],
  );
  assert.equal(run2.published.length, 1);
  assert.equal(run2.published[0].plugin_id, 'agistack.lsp');
  assert.equal(market2.stats.publishes.length, 3);
  assert.equal(market2.stats.indexGenerations, 1);
  assert.equal(market2.stats.pagesDeploys, 1);
});

test('S4b: partial draft release or missing assets/platform variants stays incomplete and NEVER advances market index or Pages', (t) => {
  // Case 1: Existing remote release is an unpublished draft -> BLOCK_INCOMPLETE_RELEASE, zero publishes, zero index/Pages advance
  const fxDraft = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const baseDraft = fxDraft.buildBaseline();
  initRepo(t, fxDraft.root);
  const marketDraft = createMockMarketAdapter({ initialBaseline: baseDraft });
  prepareThreePluginRelease(t, fxDraft, marketDraft, createInMemoryPrClient());

  const planDraft = JSON.parse(readFileSync(path.join(fxDraft.root, 'market/release-plan.json'), 'utf8'));
  const agentItem = planDraft.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  const candidateAgent = marketDraft.buildAndSign(agentItem, ['portable']);
  marketDraft.stats.builds.length = 0;

  // Inject an unpublished draft matching checksums at target version -> MUST NOT skip as idempotent or advance index
  marketDraft.injectExternalRelease({
    plugin_id: 'agistack.agent-runtime',
    version: '0.3.14',
    checksums_sha256: candidateAgent.checksums_sha256,
    payload_digest: candidateAgent.payload_digest,
    draft: true,
  });

  const draftRun = runPublishStateMachine({ repoRoot: fxDraft.root, adapter: marketDraft });
  assert.equal(draftRun.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(draftRun.blockers.some((b) => b.code === 'BLOCK_INCOMPLETE_RELEASE' && b.plugin_id === 'agistack.agent-runtime'));
  assert.equal(marketDraft.stats.publishes.length, 0);
  assert.equal(marketDraft.stats.indexGenerations, 0);
  assert.equal(marketDraft.stats.pagesDeploys, 0);

  // Case 2: Existing remote multi-platform MCP release is missing required assets / platform variants -> BLOCK_INCOMPLETE_RELEASE
  const fxMissing = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const baseMissing = fxMissing.buildBaseline();
  initRepo(t, fxMissing.root);
  const marketMissing = createMockMarketAdapter({ initialBaseline: baseMissing });
  prepareThreePluginRelease(t, fxMissing, marketMissing, createInMemoryPrClient());

  const planMissing = JSON.parse(readFileSync(path.join(fxMissing.root, 'market/release-plan.json'), 'utf8'));
  const lspItem = planMissing.items.find((i) => i.plugin_id === 'agistack.lsp');
  const candidateLsp = marketMissing.buildAndSign(lspItem, fxMissing.MULTI_PLATFORM_TARGETS);
  marketMissing.stats.builds.length = 0;

  marketMissing.injectExternalRelease({
    plugin_id: 'agistack.lsp',
    version: '0.3.7',
    checksums_sha256: candidateLsp.checksums_sha256,
    payload_digest: candidateLsp.payload_digest,
    draft: false,
    missing_assets: ['CHECKSUMS.sha256', 'agistack-lsp-windows-aarch64.agipkg'],
    variant_digests: { 'linux-x86_64': candidateLsp.variant_digests['linux-x86_64'] },
  });

  const missingRun = runPublishStateMachine({ repoRoot: fxMissing.root, adapter: marketMissing });
  assert.equal(missingRun.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(missingRun.blockers.some((b) => b.code === 'BLOCK_INCOMPLETE_RELEASE' && b.plugin_id === 'agistack.lsp'));
  assert.equal(marketMissing.stats.publishes.length, 0);
  assert.equal(marketMissing.stats.indexGenerations, 0);
  assert.equal(marketMissing.stats.pagesDeploys, 0);

  // Case 3: In-run partial draft written before network drop -> read-back detects incomplete draft and halts before index advance
  const fxPartialWrite = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const basePartial = fxPartialWrite.buildBaseline();
  initRepo(t, fxPartialWrite.root);
  const marketPartial = createMockMarketAdapter({
    initialBaseline: basePartial,
    partialDraftForPluginId: 'agistack.bot',
  });
  prepareThreePluginRelease(t, fxPartialWrite, marketPartial, createInMemoryPrClient());

  const partialRun = runPublishStateMachine({ repoRoot: fxPartialWrite.root, adapter: marketPartial, maxTransientRetries: 1 });
  assert.equal(partialRun.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(partialRun.blockers.some((b) => b.code === 'BLOCK_INCOMPLETE_RELEASE' && b.plugin_id === 'agistack.bot'));
  assert.equal(marketPartial.stats.indexGenerations, 0);
  assert.equal(marketPartial.stats.pagesDeploys, 0);
});

test('ordinary refreshes (unrelated main commits, dry-run/scheduled reruns) never replace or close a waiting formal Release PR', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const initialBaseline = fx.buildBaseline();
  const bareDir = initRepo(t, fx.root);
  const prClient = createInMemoryPrClient();
  const market = createMockMarketAdapter({ initialBaseline });

  // Open formal Release PR #1 waiting for approval/merge
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 401 }\n');
  fx.writeChangeset('formal-plan.json', {
    schema_version: 1,
    id: 'formal-plan',
    summary: 'Formal agent-runtime patch waiting for merge',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat(agent): formal waiting change']);
  git(fx.root, ['push', 'origin', 'main']);

  const formalPr = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
  });
  assert.equal(formalPr.action, 'CREATED_PR');
  assert.equal(formalPr.pr.number, 1);

  // 1) Ordinary scheduled refresh with zero new changes -> preserves waiting formal PR #1 untouched
  const refresh1 = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
  });
  assert.equal(refresh1.action, 'NOOP_EXISTING_PR');
  assert.equal(refresh1.pr.number, 1);
  assert.equal(refresh1.pr.plan_sha256, formalPr.plan.plan_sha256);
  assert.equal(prClient.listOpenReleasePrs().length, 1);

  // 2) Unrelated non-plugin commit lands on main (docs / operator / ordinary housekeeping) + refresh reruns
  fx.write('README.md', '# Updated repo docs during ordinary refresh\n');
  fx.write('apps/operator/src/main.rs', 'fn main() { /* ordinary non-plugin commit */ }\n');
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'docs: ordinary non-plugin update']);
  git(fx.root, ['push', 'origin', 'main']);

  const refreshAfterUnrelated = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
  });
  assert.equal(refreshAfterUnrelated.action, 'NOOP_EXISTING_PR');
  assert.equal(refreshAfterUnrelated.pr.number, 1);
  assert.equal(refreshAfterUnrelated.pr.branch, formalPr.branch);
  assert.equal(prClient.getPr(1).state, 'open');
  assert.equal(prClient.listAllPrs().length, 1);
  assert.equal(existsSync(path.join(fx.root, '.changesets/formal-plan.json')), true);

  // 3) Read-only dry-run refresh while formal PR #1 is waiting -> still returns NOOP_EXISTING_PR, never closes or replaces PR #1
  const dryRefresh = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient,
    dryRun: true,
  });
  assert.equal(dryRefresh.action, 'NOOP_EXISTING_PR');
  assert.equal(dryRefresh.pr.number, 1);
  assert.equal(prClient.getPr(1).state, 'open');

  // 4) An ordinary publish refresh attempted directly on main while formal PR #1 is still unmerged MUST NOT preempt or publish
  const unmergedMainRefresh = runPublishStateMachine({ repoRoot: fx.root, adapter: market });
  assert.equal(unmergedMainRefresh.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.equal(market.stats.publishes.length, 0);
  assert.equal(market.stats.indexGenerations, 0);
  assert.equal(market.stats.pagesDeploys, 0);
  assert.equal(prClient.getPr(1).state, 'open');

  // 5) Waiting formal PR #1 still passes post-transaction verifyReleasePlan after merging unrelated main refresh
  const remoteBranches = git(bareDir, ['branch', '--list', 'release/plugins/*']).split(/\r?\n/).filter(Boolean);
  assert.equal(remoteBranches.length, 1);
  git(fx.root, ['checkout', formalPr.branch]);
  git(fx.root, ['merge', '--no-edit', 'main']);
  const verified = verifyReleasePlan({ repoRoot: fx.root, liveBaseline: market.fetchLiveBaseline() });
  assert.equal(verified.valid, true);
  assert.equal(verified.status, 'VALID');
  assert.equal(verified.plan_sha256, formalPr.plan.plan_sha256);
});

test('adapter read failures during VERIFY_ALL or lost-receipt read-back return structured FAILED_RETRYABLE receipts without uncaught throws', (t) => {
  // 1) Retryable timeout during VERIFY_ALL getExistingRelease -> FAILED_RETRYABLE receipt, zero publishes
  const fx1 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const base1 = fx1.buildBaseline();
  initRepo(t, fx1.root);
  const market1 = createMockMarketAdapter({ initialBaseline: base1 });
  prepareThreePluginRelease(t, fx1, market1, createInMemoryPrClient());

  const timeoutVerifyAdapter = {
    ...market1,
    getExistingRelease() {
      const err = new Error('GitHub API read timeout during VERIFY_ALL');
      err.retryable = true;
      throw err;
    },
  };
  const verifyTimeoutReceipt = runPublishStateMachine({ repoRoot: fx1.root, adapter: timeoutVerifyAdapter });
  assert.equal(verifyTimeoutReceipt.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.match(verifyTimeoutReceipt.error, /timeout/i);
  assert.equal(market1.stats.publishes.length, 0);

  // 2) Retryable timeout during lost-receipt read-back after agent-runtime succeeded -> FAILED_RETRYABLE receipt preserving published=[agent-runtime]
  const fx2 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const base2 = fx2.buildBaseline();
  initRepo(t, fx2.root);
  const market2 = createMockMarketAdapter({
    initialBaseline: base2,
    loseReceiptForPluginId: 'agistack.bot',
  });
  prepareThreePluginRelease(t, fx2, market2, createInMemoryPrClient());

  let getCalls = 0;
  const timeoutReadbackAdapter = {
    ...market2,
    getExistingRelease(tag) {
      getCalls += 1;
      // First 3 calls are during VERIFY_ALL (3 publish items); 4th call is retry read-back for agistack.bot
      if (getCalls > 3 && tag === formatReleaseTag('agistack.bot', '0.3.7')) {
        const err = new Error('GitHub API read timeout during lost-receipt read-back');
        err.retryable = true;
        throw err;
      }
      return market2.getExistingRelease(tag);
    },
  };
  const readbackTimeoutReceipt = runPublishStateMachine({
    repoRoot: fx2.root,
    adapter: timeoutReadbackAdapter,
    maxTransientRetries: 1,
  });
  assert.equal(readbackTimeoutReceipt.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.match(readbackTimeoutReceipt.error, /read-back/i);
  assert.equal(readbackTimeoutReceipt.published.length, 1);
  assert.equal(readbackTimeoutReceipt.published[0].plugin_id, 'agistack.agent-runtime');
  assert.equal(market2.stats.indexGenerations, 0);
  assert.equal(market2.stats.pagesDeploys, 0);
});

test('idempotent reuse and lost-receipt read-back preserve actual remote publisher metadata across trusted key rotation', (t) => {
  const ROTATED_TRUSTED_KEY_ID = '11111111111111111111111111111111';
  const dualTrustPolicy = JSON.stringify({
    [TRUSTED_KEY_ID]: { public_key_ed25519: 'AAAA', label: 'Key A' },
    [ROTATED_TRUSTED_KEY_ID]: { public_key_ed25519: 'BBBB', label: 'Key B' },
  }, null, 2);

  // Case 1: Pre-existing immutable remote release signed by Key A, resumed publish signs candidates with rotated trusted Key B
  const fx1 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  fx1.write('market/trusted-publishers.json', dualTrustPolicy);
  const base1 = fx1.buildBaseline();
  initRepo(t, fx1.root);
  const marketA = createMockMarketAdapter({ initialBaseline: base1, overrideBuildSignerKeyId: TRUSTED_KEY_ID });
  prepareThreePluginRelease(t, fx1, marketA, createInMemoryPrClient());

  // First run signed by Key A succeeds for agent-runtime, then fails on agistack.bot
  const failMidA = createMockMarketAdapter({
    initialBaseline: base1,
    overrideBuildSignerKeyId: TRUSTED_KEY_ID,
    failPublishAfterN: 1,
    failPublishReason: { message: 'Interrupted after 1/3 publishes', retryable: true },
  });
  const firstRun = runPublishStateMachine({ repoRoot: fx1.root, adapter: failMidA });
  assert.equal(firstRun.state, PUBLISH_STATE.FAILED_RETRYABLE);
  const committedAgentRelease = failMidA.getExistingRelease(formatReleaseTag('agistack.agent-runtime', '0.3.14'));
  assert.equal(committedAgentRelease.signer_key_id, TRUSTED_KEY_ID);

  // Resume with rotated trusted Key B while sharing the same remote release store (agent-runtime still signed by Key A!)
  const resumedB = createMockMarketAdapter({ initialBaseline: base1, overrideBuildSignerKeyId: ROTATED_TRUSTED_KEY_ID });
  resumedB.releases.set(committedAgentRelease.tag, committedAgentRelease);
  const secondRun = runPublishStateMachine({ repoRoot: fx1.root, adapter: resumedB });
  assert.equal(secondRun.state, PUBLISH_STATE.COMPLETED);
  assert.equal(secondRun.updated_release_state.packages['agistack.agent-runtime'].signer_key_id, TRUSTED_KEY_ID);
  assert.equal(secondRun.updated_release_state.packages['agistack.bot'].signer_key_id, ROTATED_TRUSTED_KEY_ID);

  // Case 2: Lost-receipt read-back sees remote release committed by Key A while candidate used Key B
  const fx2 = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  fx2.write('market/trusted-publishers.json', dualTrustPolicy);
  const base2 = fx2.buildBaseline();
  initRepo(t, fx2.root);
  const marketReadback = createMockMarketAdapter({
    initialBaseline: base2,
    overrideBuildSignerKeyId: ROTATED_TRUSTED_KEY_ID,
    loseReceiptForPluginId: 'agistack.bot',
  });
  prepareThreePluginRelease(t, fx2, marketReadback, createInMemoryPrClient());

  const rotatedReadbackAdapter = {
    ...marketReadback,
    publishRelease(built) {
      if (built.plugin_id === 'agistack.bot') {
        // Simulate remote commit carrying Key A before HTTP receipt drops
        marketReadback.publishRelease({ ...built, signer_key_id: TRUSTED_KEY_ID });
        return;
      }
      return marketReadback.publishRelease(built);
    },
  };
  const readbackRun = runPublishStateMachine({
    repoRoot: fx2.root,
    adapter: rotatedReadbackAdapter,
    maxTransientRetries: 1,
  });
  assert.equal(readbackRun.state, PUBLISH_STATE.COMPLETED);
  assert.equal(readbackRun.skipped_idempotent.length, 1);
  assert.equal(readbackRun.skipped_idempotent[0].status, 'IDEMPOTENT_READBACK_AFTER_LOST_RECEIPT');
  assert.equal(readbackRun.updated_release_state.packages['agistack.bot'].signer_key_id, TRUSTED_KEY_ID);
  assert.equal(readbackRun.updated_release_state.packages['agistack.agent-runtime'].signer_key_id, ROTATED_TRUSTED_KEY_ID);
});

test('S4c: two-package publish writes ZERO releases for package #1 when package #2 collides with immutable release', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const base = fx.buildBaseline();
  initRepo(t, fx.root);
  const market = createMockMarketAdapter({ initialBaseline: base });

  // Prepare a 2-package release plan (package #1: agistack.agent-runtime@0.3.14, package #2: agistack.bot@0.3.7).
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', '// pkg1 valid change\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', '// pkg2 change\n');
  fx.writeChangeset('two-pkg.json', {
    schema_version: 1,
    id: 'two-pkg',
    summary: 'Two-package batch where second package hits immutable collision',
    changes: [
      { plugin_id: 'agistack.agent-runtime', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
    ],
  });
  git(fx.root, ['add', '.']);
  git(fx.root, ['commit', '-m', 'feat: edit agent-runtime and bot']);

  const pr = orchestrateReleasePr({
    repoRoot: fx.root,
    remote: 'origin',
    liveBaseline: market.fetchLiveBaseline(),
    prClient: createInMemoryPrClient(),
  });
  assert.equal(pr.action, 'CREATED_PR');
  git(fx.root, ['checkout', 'main']);
  git(fx.root, ['merge', '--no-ff', pr.pr.branch, '-m', 'chore(release): merge 2-pkg plan']);

  // Seed a conflicting immutable remote release for package #2 (agistack.bot@0.3.7) with different payload.
  const botTag = formatReleaseTag('agistack.bot', '0.3.7');
  market.releases.set(botTag, {
    tag: botTag,
    plugin_id: 'agistack.bot',
    version: '0.3.7',
    draft: false,
    archive_sha256: 'd'.repeat(64),
    checksums_sha256: 'e'.repeat(64),
    signer_key_id: TRUSTED_KEY_ID,
    variants: {},
    assets: ['agistack.bot-0.3.7.agipkg'],
  });

  const receipt = runPublishStateMachine({ repoRoot: fx.root, adapter: market });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(
    receipt.blockers.some((b) => b.plugin_id === 'agistack.bot' && /IMMUTABILITY|immutability|differs|PAYLOAD/i.test(`${b.code} ${b.message}`)),
    `Expected immutability blocker for agistack.bot, got ${JSON.stringify(receipt.blockers)}`,
  );
  assert.equal(market.stats.publishes.length, 0);
  assert.equal(market.getExistingRelease(formatReleaseTag('agistack.agent-runtime', '0.3.14')), null);
  assert.equal(market.stats.indexGenerations, 0);
  assert.equal(market.stats.pagesDeploys, 0);
});
