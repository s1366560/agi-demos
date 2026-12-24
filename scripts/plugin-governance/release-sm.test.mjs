import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';
import { createInMemoryPrClient, createMockMarketAdapter } from './mock-market.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import { orchestrateReleasePr } from './release-pr.mjs';

function git(cwd, args) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

function initGitWithBareRemote(t, repoDir) {
  const bareDir = mkdtempSync(path.join(tmpdir(), 'agistack-bare-origin-'));
  t.after(() => rmSync(bareDir, { recursive: true, force: true }));
  git(bareDir, ['init', '--bare', '--initial-branch=main']);
  git(repoDir, ['init', '--initial-branch=main']);
  git(repoDir, ['config', 'user.email', 'bot@agistack.test']);
  git(repoDir, ['config', 'user.name', 'AGI Stack Test Bot']);
  git(repoDir, ['add', '-A']);
  git(repoDir, ['commit', '-m', 'chore: initial baseline']);
  git(repoDir, ['remote', 'add', 'origin', bareDir]);
  git(repoDir, ['push', '-u', 'origin', 'main']);
  return bareDir;
}

test('orchestrateReleasePr creates monotonic non-force-push branches, is idempotent on rerun, and supersedes stale PRs', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  const bareDir = initGitWithBareRemote(t, fx.root);
  const prClient = createInMemoryPrClient();

  // 1) No changes -> NO_CHANGES, zero PRs
  const noOp = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(noOp.action, 'NO_CHANGES');
  assert.equal(prClient.listOpenReleasePrs().length, 0);

  // 2) Land a dev change + changeset on main -> dry-run creates nothing, real run creates seq=1 branch + PR
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 2 }\n');
  fx.writeChangeset('pr-1.json', {
    schema_version: 1,
    id: 'pr-1',
    summary: 'Fix agent loop',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat(agent): fix loop']);
  git(fx.root, ['push', 'origin', 'main']);

  const dry = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
    dryRun: true,
  });
  assert.equal(dry.action, 'DRY_RUN_CREATE_PR');
  assert.match(dry.branch, /^release\/plugins\/[0-9a-f]{8}-1$/);
  assert.equal(prClient.listOpenReleasePrs().length, 0);

  const created1 = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(created1.action, 'CREATED_PR');
  assert.match(created1.branch, /^release\/plugins\/[0-9a-f]{8}-1$/);
  assert.equal(created1.pr.number, 1);
  // Remote has the pushed release branch without any force-push
  assert.ok(git(bareDir, ['branch', '--list', created1.branch]).includes(created1.branch));

  // 3) Re-running on unchanged main + baseline -> NOOP_EXISTING_PR (idempotent, no duplicate PR!)
  const rerun = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(rerun.action, 'NOOP_EXISTING_PR');
  assert.equal(rerun.pr.number, 1);
  assert.equal(prClient.listOpenReleasePrs().length, 1);

  // 4) Second dev PR lands on main -> old PR #1 closed, new monotonic branch -2 opened as PR #2
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 2 }\n');
  fx.writeChangeset('pr-2.json', {
    schema_version: 1,
    id: 'pr-2',
    summary: 'Update bot reply',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat(bot): update reply']);
  git(fx.root, ['push', 'origin', 'main']);

  const created2 = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(created2.action, 'CREATED_PR');
  assert.match(created2.branch, /^release\/plugins\/[0-9a-f]{8}-2$/);
  assert.equal(created2.pr.number, 2);
  assert.deepEqual(created2.closed_prs, [1]);
  assert.equal(prClient.listOpenReleasePrs().length, 1);
  assert.equal(prClient.getPr(1).state, 'closed');
});

test('runPublishStateMachine enforces all-or-nothing VERIFY_ALL barrier, selective build, and idempotent resume after mid-publish failure', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6', lspVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  initGitWithBareRemote(t, fx.root);
  const prClient = createInMemoryPrClient();

  // Modify both agent-runtime and bot; leave lsp untouched (reused!)
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 5 }\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 5 }\n');
  fx.writeChangeset('batch.json', {
    schema_version: 1,
    id: 'batch',
    summary: 'Release agent-runtime and bot',
    changes: [
      { plugin_id: 'agistack.agent-runtime', bump: 'patch' },
      { plugin_id: 'agistack.bot', bump: 'patch' },
    ],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: update agent and bot']);

  const prRes = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(prRes.action, 'CREATED_PR');

  // Merge Release PR into main (fast-forward)
  git(fx.root, ['merge', '--ff-only', prRes.branch]);

  // 1) Missing credentials -> FAILED_BLOCKED in PREFLIGHT, zero builds, zero releases
  const noCredAdapter = createMockMarketAdapter({ initialBaseline: baseline, hasCredentials: false });
  const blockedCred = runPublishStateMachine({ repoRoot: fx.root, adapter: noCredAdapter });
  assert.equal(blockedCred.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.deepEqual(blockedCred.transitions, [PUBLISH_STATE.IDLE, PUBLISH_STATE.PREFLIGHT, PUBLISH_STATE.FAILED_BLOCKED]);
  assert.equal(noCredAdapter.stats.builds.length, 0);
  assert.equal(noCredAdapter.stats.publishes.length, 0);

  // 2) Mid-publish transient failure after 1/2 releases -> FAILED_RETRYABLE, then safe resume completes!
  const market = createMockMarketAdapter({
    initialBaseline: baseline,
    failPublishAfterN: 1,
    failPublishReason: { message: '502 Bad Gateway', retryable: true },
  });
  const run1 = runPublishStateMachine({ repoRoot: fx.root, adapter: market, maxTransientRetries: 0 });
  assert.equal(run1.state, PUBLISH_STATE.FAILED_RETRYABLE);
  assert.equal(run1.published.length, 1);
  assert.equal(run1.published[0].plugin_id, 'agistack.agent-runtime');
  // Unchanged agistack.lsp was NEVER built!
  assert.equal(market.stats.builds.some((b) => b.plugin_id === 'agistack.lsp'), false);

  // Resume exact same Release commit after clearing fault
  market.clearFaults();
  const run2 = runPublishStateMachine({ repoRoot: fx.root, adapter: market });
  assert.equal(run2.state, PUBLISH_STATE.COMPLETED);
  assert.deepEqual(run2.transitions, [
    PUBLISH_STATE.IDLE,
    PUBLISH_STATE.PREFLIGHT,
    PUBLISH_STATE.BUILD_PLANNED,
    PUBLISH_STATE.VERIFY_ALL,
    PUBLISH_STATE.PUBLISH_RELEASES,
    PUBLISH_STATE.INDEX_AND_VERIFY,
    PUBLISH_STATE.DEPLOY_PAGES,
    PUBLISH_STATE.COMPLETED,
  ]);
  assert.equal(run2.skipped_idempotent.length, 1);
  assert.equal(run2.skipped_idempotent[0].plugin_id, 'agistack.agent-runtime');
  assert.equal(run2.published.length, 1);
  assert.equal(run2.published[0].plugin_id, 'agistack.bot');
  assert.ok(run2.reused.some((r) => r.plugin_id === 'agistack.lsp'));
  assert.equal(market.stats.pagesDeploys, 1);
  assert.equal(run2.updated_release_state.packages['agistack.agent-runtime'].latest_stable_version, '0.3.14');
  assert.equal(run2.updated_release_state.packages['agistack.bot'].latest_stable_version, '0.3.7');
  assert.equal(run2.updated_release_state.packages['agistack.lsp'].latest_stable_version, '0.3.6');

  // 3) VERIFY_ALL all-or-nothing: untrusted candidate signature blocks BEFORE any publishRelease call
  const badSignMarket = createMockMarketAdapter({
    initialBaseline: baseline,
    overrideBuildSignerKeyId: UNTRUSTED_KEY_ID,
  });
  const badSignRun = runPublishStateMachine({ repoRoot: fx.root, adapter: badSignMarket });
  assert.equal(badSignRun.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(badSignRun.blockers.some((b) => b.code === 'BLOCK_SIGNER_MISMATCH'));
  assert.equal(badSignMarket.stats.publishes.length, 0);
  assert.equal(badSignMarket.stats.pagesDeploys, 0);

  // Sanity check trusted key ID reference
  assert.equal(market.trustedKeyId, TRUSTED_KEY_ID);
});

test('orchestrateReleasePr rejects dirty worktrees before mutating git state so caller edits are never discarded', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13' });
  const baseline = fx.buildBaseline();
  fx.write('README.md', '# Original\n');
  initGitWithBareRemote(t, fx.root);

  // Land a releasable change on main
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 88 }\n');
  fx.writeChangeset('dirty-test.json', {
    schema_version: 1,
    id: 'dirty-test',
    summary: 'Patch agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: releasable change']);

  // Leave an unrelated uncommitted edit in README.md
  fx.write('README.md', '# Caller uncommitted draft\n');

  assert.throws(
    () => orchestrateReleasePr({
      repoRoot: fx.root,
      baseBranch: 'main',
      remote: 'origin',
      liveBaseline: baseline,
      prClient: createInMemoryPrClient(),
    }),
    /dirty|uncommitted/i,
  );
  assert.equal(readFileSync(path.join(fx.root, 'README.md'), 'utf8'), '# Caller uncommitted draft\n');
});

test('orchestrateReleasePr resolves existing Release PR branches in fresh clones without local release branch', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13' });
  const baseline = fx.buildBaseline();
  const bareDir = initGitWithBareRemote(t, fx.root);
  const prClient = createInMemoryPrClient();

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 55 }\n');
  fx.writeChangeset('fresh-clone.json', {
    schema_version: 1,
    id: 'fresh-clone',
    summary: 'Patch agent',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: patch agent']);
  git(fx.root, ['push', 'origin', 'main']);

  const first = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(first.action, 'CREATED_PR');
  assert.equal(first.pr.number, 1);

  // Simulate a fresh CI runner clone containing ONLY local `main` (no local release/plugins/* branch)
  const freshDir = mkdtempSync(path.join(tmpdir(), 'agistack-fresh-clone-'));
  t.after(() => rmSync(freshDir, { recursive: true, force: true }));
  git(freshDir, ['clone', '--single-branch', '--branch', 'main', bareDir, '.']);

  const rerun = orchestrateReleasePr({
    repoRoot: freshDir,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(rerun.action, 'NOOP_EXISTING_PR');
  assert.equal(rerun.pr.number, 1);
  assert.equal(prClient.listOpenReleasePrs().length, 1);
});

test('publish state machine dryRun validates newly simulated releases in generated index without mutating baseline store', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  initGitWithBareRemote(t, fx.root);
  const prClient = createInMemoryPrClient();

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 66 }\n');
  fx.writeChangeset('dry-index.json', {
    schema_version: 1,
    id: 'dry-index',
    summary: 'Patch agent for dry-run index verification',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat: patch agent']);

  const prRes = orchestrateReleasePr({ repoRoot: fx.root, baseBranch: 'main', remote: 'origin', liveBaseline: baseline, prClient });
  assert.equal(prRes.action, 'CREATED_PR');
  git(fx.root, ['merge', '--ff-only', prRes.branch]);

  const dryMarket = createMockMarketAdapter({ initialBaseline: baseline, dryRun: true });
  const receipt = runPublishStateMachine({ repoRoot: fx.root, adapter: dryMarket });
  assert.equal(receipt.state, PUBLISH_STATE.COMPLETED);
  assert.equal(receipt.dry_run, true);
  // Real store remains untouched (dry-run), while generated dry-run index MUST include simulated 0.3.14
  assert.equal(dryMarket.releases.has('plugin-agistack.agent-runtime-v0.3.14'), false);
  const idxAgent = dryMarket.stats.lastIndex.packages.find((p) => p.id === 'agistack.agent-runtime');
  assert.ok(idxAgent.versions.some((v) => v.version === '0.3.14'));
});

test('orchestrateReleasePr refuses mismatched HEAD checkout before planning or closing waiting Release PRs', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baseline = fx.buildBaseline();
  initGitWithBareRemote(t, fx.root);
  const prClient = createInMemoryPrClient();

  // Save an older branch before landing a bot release on main
  git(fx.root, ['branch', 'feat/older-branch', 'main']);

  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 77 }\n');
  fx.writeChangeset('bot-waiting.json', {
    schema_version: 1,
    id: 'bot-waiting',
    summary: 'Waiting bot release',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  git(fx.root, ['add', '-A']);
  git(fx.root, ['commit', '-m', 'feat(bot): waiting change']);
  git(fx.root, ['push', 'origin', 'main']);

  const pr1 = orchestrateReleasePr({
    repoRoot: fx.root,
    baseBranch: 'main',
    remote: 'origin',
    liveBaseline: baseline,
    prClient,
  });
  assert.equal(pr1.action, 'CREATED_PR');
  assert.equal(pr1.pr.number, 1);

  // Switch to older feature branch while passing baseBranch: 'main' -> MUST reject and keep PR #1 open
  git(fx.root, ['checkout', 'feat/older-branch']);
  assert.throws(
    () => orchestrateReleasePr({
      repoRoot: fx.root,
      baseBranch: 'main',
      remote: 'origin',
      liveBaseline: baseline,
      prClient,
    }),
    /HEAD|baseBranch|mismatch/i,
  );
  assert.equal(prClient.getPr(1).state, 'open');
  assert.equal(prClient.listOpenReleasePrs().length, 1);
});
