// Stage 4B offline lifecycle tests for:
//   L1) Digestless bootstrap change-impact enforcement (shared-SDK changes must never silently reuse).
//   L2) Verified Post-Publication Ledger Refresh PR path (offline pr-gate + signed live-v2 dispatch)
//       and subsequent release planning with preserved unpublished source changes.
//   L3) Multi-version official stable + prerelease receipt binding (no false digest mismatch).
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { publishedOfficialPlugins } from '../check-market-publication.mjs';
import { VERDICT } from './change-detector.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { evaluatePrGovernanceGate } from './pr-gate.mjs';
import { DISPATCH_MODE, evaluatePublishDispatch } from './publish-dispatch.mjs';
import { buildReleaseStateFromLiveIndex, computeKeyId } from './release-state.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';

const REPO_ROOT = path.resolve(fileURLToPath(new URL('../..', import.meta.url)));
const CLI_PATH = path.join(REPO_ROOT, 'scripts/plugin-governance/cli.mjs');

function makeSigner() {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const spki = publicKey.export({ format: 'der', type: 'spki' });
  const rawPub = spki.subarray(spki.length - 32);
  const keyId = computeKeyId(rawPub);
  const pubB64 = rawPub.toString('base64');
  const signBytes = (payloadBytes) => Buffer.from(JSON.stringify({
    created_at_utc: '2026-12-25T07:00:00Z',
    key_id: keyId,
    public_key_ed25519: pubB64,
    signature: cryptoSign(null, payloadBytes, privateKey).toString('base64'),
  }));
  return { keyId, pubB64, rawPub, signBytes };
}

function makeLiveV2(fx, keyId, overrides = {}) {
  const inv = loadWorkspaceInventory(fx.root);
  return {
    version: 2,
    schema_version: 2,
    title: 'Synthetic Market',
    generated_at: '2026-12-25T07:00:00Z',
    host_releases: [],
    packages: inv.allPlugins.map((plugin) => {
      const ov = overrides[plugin.id] ?? {};
      const versions = ov.versions ?? (plugin.origin === 'curated' ? [...plugin.exportedVersions].reverse() : [plugin.version]);
      return {
        id: plugin.id,
        version: ov.topVersion ?? versions[0],
        versions: versions.map((ver, idx) => ({
          version: ver,
          sha256: ov.sha256ByVer?.[ver] ?? ov.sha256 ?? (idx === 0 ? 'a'.repeat(64) : 'b'.repeat(64)),
          signer_key_id: keyId,
          published_at: ov.publishedAt ?? '2026-12-25T06:00:00Z',
          download_url: `https://github.com/s1366560/agi-stack/releases/download/${encodeURIComponent(`${plugin.id}@${ver}`)}/${plugin.id}-${ver}.agipkg`,
          prerelease: ver.includes('-'),
          contracts: {
            host_api: plugin.hostApiRange ?? '^0.2.0',
            schema_version: plugin.schemaVersion ?? '2.1',
          },
        })),
      };
    }),
  };
}

function initGitRepo(root) {
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  git('init', '-q');
  git('config', 'user.email', 'test@example.com');
  git('config', 'user.name', 'Test');
  git('add', '.');
  git('commit', '-q', '-m', 'chore: initial bootstrap');
  return git;
}

function runCliJson(args) {
  const out = execFileSync('node', [CLI_PATH, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  return JSON.parse(out);
}

test('Stage 4B L1: digestless bootstrap ledger blocks plan without impact evidence and catches shared-SDK changes with --base-ref', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0', lspVersion: '0.3.6' });
  const kp = makeSigner();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));
  const baseV2 = makeLiveV2(fx, kp.keyId);
  const baseV2Bytes = Buffer.from(JSON.stringify(baseV2));
  const initState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: baseV2Bytes,
    v2SigBytes: kp.signBytes(baseV2Bytes),
    requireSignature: true,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initState, null, 2)}\n`);
  const git = initGitRepo(fx.root);
  const baseSha = git('rev-parse', 'HEAD');

  // 1) Shared SDK change only (zero changesets): plan WITHOUT --base-ref/--changed-files MUST BLOCK (never NO_CHANGES)
  fx.write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk_ver() -> u32 { 2 }\n');
  assert.throws(
    () => runCliJson(['plan', '--root', fx.root, '--format', 'json']),
    (err) => {
      assert.equal(err.status, 1);
      const doc = JSON.parse(err.stdout);
      assert.equal(doc.status, 'BLOCKED');
      assert.ok(doc.blockers.some((b) => b.code === VERDICT.BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE && b.plugin_id === 'agistack.agent-runtime'));
      return true;
    },
  );

  // 2) Shared SDK change + Bot changeset: plan WITHOUT --base-ref MUST STILL BLOCK (never silently reuse agent-runtime)
  fx.writeChangeset('bot-only.json', {
    schema_version: 1,
    id: 'bot-only',
    summary: 'Bot patch alongside shared SDK change',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  assert.throws(
    () => runCliJson(['plan', '--root', fx.root, '--format', 'json']),
    (err) => {
      assert.equal(err.status, 1);
      const doc = JSON.parse(err.stdout);
      assert.equal(doc.status, 'BLOCKED');
      assert.ok(doc.blockers.some((b) => b.code === VERDICT.BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE && b.plugin_id === 'agistack.agent-runtime'));
      return true;
    },
  );

  // 3) Same workspace WITH --base-ref <baseSha>: detects BOTH Bot (PLAN_BUMP) and Agent Runtime (PLAN_TRANSITIVE_PATCH)
  const planDoc = runCliJson(['plan', '--root', fx.root, '--base-ref', baseSha, '--format', 'json']);
  assert.equal(planDoc.status, 'READY', JSON.stringify(planDoc.blockers));
  const byId = new Map(planDoc.items.map((i) => [i.plugin_id, i]));
  assert.equal(byId.get('agistack.bot').action, 'publish');
  assert.equal(byId.get('agistack.bot').to_version, '0.4.1');
  assert.equal(byId.get('agistack.agent-runtime').action, 'publish');
  assert.equal(byId.get('agistack.agent-runtime').verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(byId.get('agistack.agent-runtime').to_version, '0.3.15');
  assert.equal(byId.get('agistack.lsp').action, 'reuse');
  assert.equal(byId.get('agistack-plugin-json-tools').action, 'reuse');
});

test('Stage 4B L2: post-publication ledger refresh preserves unpublished post-release dev edits and rejects forged/premature refreshes', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0', lspVersion: '0.3.6' });
  const kp = makeSigner();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  const baseV2 = makeLiveV2(fx, kp.keyId);
  const baseV2Bytes = Buffer.from(JSON.stringify(baseV2));
  const baseV2Sig = kp.signBytes(baseV2Bytes);
  const initState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: baseV2Bytes,
    v2SigBytes: baseV2Sig,
    requireSignature: true,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initState, null, 2)}\n`);
  const git = initGitRepo(fx.root);
  const baseSha = git('rev-parse', 'HEAD');

  // 1) Dev PR + Unified Release PR for agistack.bot 0.4.0 -> 0.4.1 (release-state.json stays at 0.4.0)
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 401 }\n');
  fx.writeChangeset('bot-fix.json', {
    schema_version: 1,
    id: 'bot-fix',
    summary: 'Fix bot runtime',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const plan1 = runCliJson(['plan', '--root', fx.root, '--base-ref', baseSha, '--source-sha', baseSha, '--format', 'json']);
  assert.equal(plan1.status, 'READY');
  applyReleasePlanTransaction({ repoRoot: fx.root, plan: plan1, inventory: loadWorkspaceInventory(fx.root) });
  git('add', '-A');
  git('commit', '-q', '-m', `chore(plugins): release bot 0.4.1 (${plan1.plan_id})`);
  const releasedMainSha = git('rev-parse', 'HEAD');
  const mergedPlan = JSON.parse(readFileSync(path.join(fx.root, 'market/release-plan.json'), 'utf8'));
  const botPublishedContentDigest = mergedPlan.items.find((i) => i.plugin_id === 'agistack.bot').content_digest;

  // 2) Simulate an ordinary Dev PR landing on main BETWEEN publication of bot@0.4.1 and the ledger refresh PR!
  //    It edits Bot's unpublished source + adds a changeset AND touches shared crates/plugin-sdk.
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 402 }\n');
  fx.write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk_ver() -> u32 { 2 }\n');
  fx.writeChangeset('post-release-dev.json', {
    schema_version: 1,
    id: 'post-release-dev',
    summary: 'Follow-up Bot change landed before ledger refresh',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  git('add', '-A');
  git('commit', '-q', '-m', 'feat(bot,sdk): follow-up unpublished dev PR before ledger refresh');
  const postDevMainSha = git('rev-parse', 'HEAD');

  // 3) Simulate real post-publish signed live v2/index.json containing agistack.bot@0.4.1 (built from releasedMainSha)
  const newBotSha = 'c'.repeat(64);
  const liveAfterV2 = makeLiveV2(fx, kp.keyId, {
    'agistack.bot': {
      topVersion: '0.4.1',
      versions: ['0.4.1', '0.4.0'],
      sha256ByVer: { '0.4.1': newBotSha, '0.4.0': 'a'.repeat(64) },
      publishedAt: '2026-12-25T07:30:00Z',
    },
  });
  const liveAfterBytes = Buffer.from(JSON.stringify(liveAfterV2));
  const liveAfterSig = kp.signBytes(liveAfterBytes);
  const extV2 = path.join(path.dirname(fx.root), `${path.basename(fx.root)}-v2.json`);
  const extV2Sig = `${extV2}.sig`;
  t.after(() => {
    rmSync(extV2, { force: true });
    rmSync(extV2Sig, { force: true });
  });
  writeFileSync(extV2, liveAfterBytes);
  writeFileSync(extV2Sig, liveAfterSig);

  // 4) Run init-release-state (even with --record-workspace-digests!) AFTER post-release dev PR landed:
  //    MUST stamp bot's verified plan1 content_digest (NOT postDevMainSha!) and keep unchanged plugins null.
  execFileSync('node', [
    CLI_PATH, 'init-release-state',
    '--root', fx.root,
    '--v2-index', extV2,
    '--v2-sig', extV2Sig,
    '--record-workspace-digests',
    '--source-sha', postDevMainSha,
    '--out', path.join(fx.root, 'market/release-state.json'),
  ], { encoding: 'utf8' });
  rmSync(path.join(fx.root, 'market/release-plan.json'));

  const refreshedState = JSON.parse(readFileSync(path.join(fx.root, 'market/release-state.json'), 'utf8'));
  const postDevGraph = resolvePluginGraph(fx.root, loadWorkspaceInventory(fx.root));
  assert.equal(refreshedState.baseline_mode, 'stage4b_hybrid');
  assert.equal(refreshedState.packages['agistack.bot'].latest_stable_version, '0.4.1');
  assert.equal(refreshedState.packages['agistack.bot'].archive_sha256, newBotSha);
  // Crucially: bot's recorded content_digest is the PUBLISHED 0.4.1 digest, NOT postDevMainSha's unpublished digest!
  assert.equal(refreshedState.packages['agistack.bot'].content_digest, botPublishedContentDigest);
  assert.notEqual(refreshedState.packages['agistack.bot'].content_digest, postDevGraph.nodes.get('agistack.bot').contentDigest);
  assert.equal(refreshedState.packages['agistack.bot'].input_digest, null);
  // Unchanged plugins preserve their previous honest null provenance (NOT overwritten with postDevMainSha!)
  assert.equal(refreshedState.packages['agistack.agent-runtime'].content_digest, null);
  assert.equal(refreshedState.packages['agistack.agent-runtime'].input_digest, null);
  assert.equal(refreshedState.packages['agistack.agent-runtime'].source_sha, null);

  // 5) Post-Publication Ledger Refresh PR passes BOTH offline pr-gate AND online signed publish-dispatch
  const refreshGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json', 'market/release-state.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(refreshGate.pr_kind, 'ledger_refresh_pr');
  assert.equal(refreshGate.status, 'LEDGER_REFRESH_PR_OK', JSON.stringify(refreshGate.blockers));

  const refreshDispatch = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: liveAfterBytes,
    v2SigBytes: liveAfterSig,
    requireV2Signature: true,
  });
  assert.equal(refreshDispatch.status, 'READY', JSON.stringify(refreshDispatch.blockers));
  assert.equal(refreshDispatch.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(refreshDispatch.publish_targets.length, 0);

  // Online package checks using release-state.json now see agistack.bot@0.4.1
  const pubAfter = publishedOfficialPlugins(path.join(fx.root, 'plugins'), path.join(fx.root, 'market/release-state.json'));
  assert.equal(pubAfter.find((p) => p.id === 'agistack.bot').version, '0.4.1');

  // 6) NEGATIVE: Swallowing postDevMainSha's unpublished digest into bot OR unchanged agent-runtime -> pr-gate BLOCKS!
  const swallowedBot = structuredClone(refreshedState);
  swallowedBot.packages['agistack.bot'].content_digest = postDevGraph.nodes.get('agistack.bot').contentDigest;
  fx.write('market/release-state.json', `${JSON.stringify(swallowedBot, null, 2)}\n`);
  const swallowedBotGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json', 'market/release-state.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(swallowedBotGate.status, 'BLOCKED');
  assert.ok(swallowedBotGate.blockers.some((b) => b.code === 'BLOCK_INVALID_LEDGER_REFRESH' && b.plugin_id === 'agistack.bot'));

  const swallowedAgent = structuredClone(refreshedState);
  swallowedAgent.packages['agistack.agent-runtime'].content_digest = postDevGraph.nodes.get('agistack.agent-runtime').contentDigest;
  fx.write('market/release-state.json', `${JSON.stringify(swallowedAgent, null, 2)}\n`);
  const swallowedAgentGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json', 'market/release-state.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(swallowedAgentGate.status, 'BLOCKED');
  assert.ok(swallowedAgentGate.blockers.some((b) => b.code === 'BLOCK_INVALID_LEDGER_REFRESH' && b.plugin_id === 'agistack.agent-runtime'));

  // 7) NEGATIVE: Premature refresh (live v2 lacks 0.4.1), forged archive_sha256, unplanned bump, plan-only delete -> ALL BLOCKED
  fx.write('market/release-state.json', `${JSON.stringify(refreshedState, null, 2)}\n`);
  const prematureDisp = evaluatePublishDispatch({ repoRoot: fx.root, v2Bytes: baseV2Bytes, v2SigBytes: baseV2Sig, requireV2Signature: true });
  assert.equal(prematureDisp.status, 'BLOCKED');
  assert.ok(prematureDisp.blockers.some((b) => b.code === 'BLOCK_MISSING_PUBLISHED_RELEASE' && b.plugin_id === 'agistack.bot'));

  const forgedState = structuredClone(refreshedState);
  forgedState.packages['agistack.bot'].archive_sha256 = 'd'.repeat(64);
  fx.write('market/release-state.json', `${JSON.stringify(forgedState, null, 2)}\n`);
  const forgedDisp = evaluatePublishDispatch({ repoRoot: fx.root, v2Bytes: liveAfterBytes, v2SigBytes: liveAfterSig, requireV2Signature: true });
  assert.equal(forgedDisp.status, 'BLOCKED');
  assert.ok(forgedDisp.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_LIVE_DIGEST_MISMATCH' && b.plugin_id === 'agistack.bot'));

  const unplannedState = structuredClone(refreshedState);
  unplannedState.packages['agistack.agent-runtime'].latest_stable_version = '0.3.15';
  fx.write('market/release-state.json', `${JSON.stringify(unplannedState, null, 2)}\n`);
  const unplannedGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json', 'market/release-state.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(unplannedGate.status, 'BLOCKED');
  assert.ok(unplannedGate.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_MANUAL_EDIT' && b.plugin_id === 'agistack.agent-runtime'));

  fx.write('market/release-state.json', `${JSON.stringify(refreshedState, null, 2)}\n`);
  const delOnlyGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(delOnlyGate.status, 'BLOCKED');
  assert.ok(delOnlyGate.blockers.some((b) => b.code === 'BLOCK_PLAN_DELETE_WITHOUT_LEDGER_REFRESH'));

  // 8) SUBSEQUENT PLANNING after ledger refresh: post-release unpublished Bot edit + shared SDK edit are BOTH detected
  //    (zero silent REUSE_PUBLISHED, zero false BLOCK_EMPTY_BUMP)!
  git('add', '-A');
  git('commit', '-q', '-m', 'chore(market): refresh published release-state after bot 0.4.1');
  const nextPlan = runCliJson(['plan', '--root', fx.root, '--base-ref', releasedMainSha, '--format', 'json']);
  assert.equal(nextPlan.status, 'READY', JSON.stringify(nextPlan.blockers));
  const nextById = new Map(nextPlan.items.map((i) => [i.plugin_id, i]));
  assert.equal(nextById.get('agistack.bot').action, 'publish');
  assert.equal(nextById.get('agistack.bot').verdict, VERDICT.PLAN_BUMP);
  assert.equal(nextById.get('agistack.bot').from_version, '0.4.1');
  assert.equal(nextById.get('agistack.bot').to_version, '0.4.2');
  assert.equal(nextById.get('agistack.agent-runtime').action, 'publish');
  assert.equal(nextById.get('agistack.agent-runtime').verdict, VERDICT.PLAN_TRANSITIVE_PATCH);
  assert.equal(nextById.get('agistack.agent-runtime').from_version, '0.3.14');
  assert.equal(nextById.get('agistack.agent-runtime').to_version, '0.3.15');
  assert.equal(nextById.get('agistack.lsp').action, 'reuse');
});

test('Stage 4B L3: official stable + newer prerelease binds archive receipts to their exact release versions', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0-rc.1', lspVersion: '0.3.6' });
  const kp = makeSigner();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  const stableSha = '1'.repeat(64);
  const preSha = '2'.repeat(64);
  const dualV2 = makeLiveV2(fx, kp.keyId, {
    'agistack.bot': {
      topVersion: '0.3.6',
      versions: ['0.4.0-rc.1', '0.3.6'],
      sha256ByVer: { '0.4.0-rc.1': preSha, '0.3.6': stableSha },
    },
  });
  const dualV2Bytes = Buffer.from(JSON.stringify(dualV2));
  const dualV2Sig = kp.signBytes(dualV2Bytes);

  const state = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: dualV2Bytes,
    v2SigBytes: dualV2Sig,
    requireSignature: true,
  });
  const botEntry = state.packages['agistack.bot'];
  assert.equal(botEntry.latest_stable_version, '0.3.6');
  assert.equal(botEntry.latest_prerelease_version, '0.4.0-rc.1');
  assert.equal(botEntry.release_tag, 'agistack.bot@0.4.0-rc.1');
  assert.equal(botEntry.archive_sha256, preSha);
  assert.deepEqual(botEntry.version_digests, { '0.4.0-rc.1': preSha, '0.3.6': stableSha });

  // 1) Dispatch with per-version version_digests verifies BOTH 0.3.6 and 0.4.0-rc.1 cleanly (ZERO false mismatch)
  fx.write('market/release-state.json', `${JSON.stringify(state, null, 2)}\n`);
  const d1 = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: dualV2Bytes,
    v2SigBytes: dualV2Sig,
    requireV2Signature: true,
  });
  assert.equal(d1.status, 'READY', JSON.stringify(d1.blockers));
  assert.equal(d1.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.ok(d1.reuse_targets.some((r) => r.tag === 'agistack.bot@0.3.6'));
  assert.ok(d1.reuse_targets.some((r) => r.tag === 'agistack.bot@0.4.0-rc.1'));

  // 2) Legacy ledger without version_digests still binds archive_sha256 to release_tag (0.4.0-rc.1, NOT 0.3.6)
  const legacyState = structuredClone(state);
  delete legacyState.packages['agistack.bot'].version_digests;
  fx.write('market/release-state.json', `${JSON.stringify(legacyState, null, 2)}\n`);
  const d2 = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: dualV2Bytes,
    v2SigBytes: dualV2Sig,
    requireV2Signature: true,
  });
  assert.equal(d2.status, 'READY', JSON.stringify(d2.blockers));

  // 3) Tampering 0.4.0-rc.1's archive_sha256 STILL fails closed with BLOCK_RELEASE_STATE_LIVE_DIGEST_MISMATCH
  const badPreState = structuredClone(legacyState);
  badPreState.packages['agistack.bot'].archive_sha256 = '9'.repeat(64);
  fx.write('market/release-state.json', `${JSON.stringify(badPreState, null, 2)}\n`);
  const d3 = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: dualV2Bytes,
    v2SigBytes: dualV2Sig,
    requireV2Signature: true,
  });
  assert.equal(d3.status, 'BLOCKED');
  assert.ok(d3.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_LIVE_DIGEST_MISMATCH' && b.plugin_id === 'agistack.bot'));

  // 4) Unrelated release (agistack.agent-runtime 0.3.14 -> 0.3.15) while unchanged agistack.bot stays
  //    at published prerelease 0.4.0-rc.1 (alongside stable 0.3.6): plan & dispatch validate bot on its
  //    prerelease channel cleanly instead of failing with PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED.
  fx.write('market/release-state.json', `${JSON.stringify(state, null, 2)}\n`);
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 315 }\n');
  fx.writeChangeset('agent-patch.json', {
    schema_version: 1,
    id: 'agent-patch',
    summary: 'Patch agent runtime while bot stays at 0.4.0-rc.1',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const agentPlan = runCliJson([
    'plan', '--root', fx.root,
    '--changed-files', 'plugins/agistack.agent-runtime/backend/src/lib.rs,.changesets/agent-patch.json',
    '--format', 'json',
  ]);
  assert.equal(agentPlan.status, 'READY', JSON.stringify(agentPlan.blockers));
  assert.equal(agentPlan.items.find((i) => i.plugin_id === 'agistack.bot').action, 'reuse');
  assert.equal(agentPlan.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.4.0-rc.1');
  applyReleasePlanTransaction({ repoRoot: fx.root, plan: agentPlan, inventory: loadWorkspaceInventory(fx.root) });
  const dAgent = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: dualV2Bytes,
    v2SigBytes: dualV2Sig,
    requireV2Signature: true,
  });
  assert.equal(dAgent.status, 'READY', JSON.stringify(dAgent.blockers));
  assert.equal(dAgent.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.deepEqual(dAgent.publish_targets.map((p) => p.tag), ['agistack.agent-runtime@0.3.15']);
  assert.ok(dAgent.reuse_targets.some((r) => r.tag === 'agistack.bot@0.4.0-rc.1'));
});

test('Stage 4B L4: post-publication ledger refresh skips brand-new unpublished plugins while failing closed on missing published plugins', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0', lspVersion: '0.3.6' });
  const kp = makeSigner();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  // Initial published market does NOT yet contain agistack.lsp (brand-new unpublished plugin in workspace)
  const baseV2 = makeLiveV2(fx, kp.keyId);
  const v2WithoutLsp = { ...baseV2, packages: baseV2.packages.filter((p) => p.id !== 'agistack.lsp') };
  const v2WithoutLspBytes = Buffer.from(JSON.stringify(v2WithoutLsp));
  const v2WithoutLspSig = kp.signBytes(v2WithoutLspBytes);

  const prevState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: Buffer.from(JSON.stringify(baseV2)),
    v2SigBytes: kp.signBytes(Buffer.from(JSON.stringify(baseV2))),
    requireSignature: true,
  });
  delete prevState.packages['agistack.lsp'];
  fx.write('market/release-state.json', `${JSON.stringify(prevState, null, 2)}\n`);

  // Plan & publish ONLY agistack.bot 0.4.0 -> 0.4.1 while agistack.lsp remains unpublished on main
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 401 }\n');
  fx.writeChangeset('bot-only.json', {
    schema_version: 1,
    id: 'bot-only',
    summary: 'Patch bot while lsp awaits initial release',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const plan = runCliJson([
    'plan', '--root', fx.root,
    '--changed-files', 'plugins/agistack.bot/backend/src/lib.rs,.changesets/bot-only.json',
    '--format', 'json',
  ]);
  // Force lsp to stay out of the fulfilled plan (simulating deferred/unreleased new plugin landing after plan)
  const botOnlyPlan = structuredClone(plan);
  botOnlyPlan.items = botOnlyPlan.items.map((item) => (
    item.plugin_id === 'agistack.lsp'
      ? { ...item, action: 'deferred_waiting_for_client', from_version: null, to_version: null }
      : item
  ));
  // Recompute plan_sha256 by rebuilding via live v2 after bot@0.4.1 publishes (no lsp in live v2)
  const newBotSha = 'e'.repeat(64);
  const afterV2 = {
    ...makeLiveV2(fx, kp.keyId, {
      'agistack.bot': {
        topVersion: '0.4.1',
        versions: ['0.4.1', '0.4.0'],
        sha256ByVer: { '0.4.1': newBotSha, '0.4.0': 'a'.repeat(64) },
      },
    }),
  };
  afterV2.packages = afterV2.packages.filter((p) => p.id !== 'agistack.lsp');
  const afterV2Bytes = Buffer.from(JSON.stringify(afterV2));
  const afterV2Sig = kp.signBytes(afterV2Bytes);

  // Refreshing release-state from live v2 (with prevState omitting unpublished lsp) succeeds cleanly!
  // Simulate bot@0.4.1 manifest in workspace and refresh without lsp in live v2:
  fx.write(
    'plugins/agistack.bot/agistack-plugin.toml',
    readFileSync(path.join(fx.root, 'plugins/agistack.bot/agistack-plugin.toml'), 'utf8').replace('0.4.0', '0.4.1'),
  );
  const refreshed = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: afterV2Bytes,
    v2SigBytes: afterV2Sig,
    prevState,
    requireSignature: true,
  });
  assert.equal(refreshed.packages['agistack.bot'].latest_stable_version, '0.4.1');
  assert.equal(refreshed.packages['agistack.bot'].archive_sha256, newBotSha);
  assert.equal(refreshed.packages['agistack.lsp'], undefined);

  // Dispatch & publishedOfficialPlugins remain READY and exclude unpublished lsp
  fx.write('market/release-state.json', `${JSON.stringify(refreshed, null, 2)}\n`);
  const disp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: afterV2Bytes,
    v2SigBytes: afterV2Sig,
    requireV2Signature: true,
  });
  assert.equal(disp.status, 'READY', JSON.stringify(disp.blockers));
  assert.equal(disp.reuse_targets.some((r) => r.plugin_id === 'agistack.lsp'), false);
  const pub = publishedOfficialPlugins(path.join(fx.root, 'plugins'), path.join(fx.root, 'market/release-state.json'));
  assert.equal(pub.some((p) => p.id === 'agistack.lsp'), false);

  // NEGATIVE 1: A PREVIOUSLY PUBLISHED plugin (agistack.agent-runtime) missing from live v2 STILL fails closed!
  const missingPublishedV2 = { ...afterV2, packages: afterV2.packages.filter((p) => p.id !== 'agistack.agent-runtime') };
  const missingPubBytes = Buffer.from(JSON.stringify(missingPublishedV2));
  assert.throws(
    () => buildReleaseStateFromLiveIndex({
      repoRoot: fx.root,
      v2Bytes: missingPubBytes,
      v2SigBytes: kp.signBytes(missingPubBytes),
      prevState,
      requireSignature: true,
    }),
    /agistack\.agent-runtime.*absent from live v2 index/,
  );

  // NEGATIVE 2: A brand-new plugin THAT WAS in fulfilledPlan (action=publish) yet absent from live v2 STILL fails closed!
  assert.throws(
    () => buildReleaseStateFromLiveIndex({
      repoRoot: fx.root,
      v2Bytes: afterV2Bytes,
      v2SigBytes: afterV2Sig,
      prevState,
      fulfilledPlan: plan,
      requireSignature: true,
    }),
    /agistack\.lsp.*absent from live v2 index/,
  );
});
