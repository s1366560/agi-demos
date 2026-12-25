// Stage 4B offline lifecycle tests for:
//   1) Digestless bootstrap change-impact enforcement (shared-SDK changes must never silently reuse).
//   2) Verified Post-Publication Ledger Refresh PR path (offline pr-gate + signed live-v2 publish-dispatch)
//      and subsequent release planning against refreshed verified workspace digests.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { publishedOfficialPlugins } from '../check-market-publication.mjs';
import { VERDICT } from './change-detector.mjs';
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
  //    while safely reusing unaffected LSP and curated plugins.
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

test('Stage 4B L2: post-publication ledger refresh PR unblocks online checks & verified-digest subsequent planning, and rejects premature/forged refreshes', (t) => {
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
  const plan1 = runCliJson(['plan', '--root', fx.root, '--base-ref', baseSha, '--format', 'json']);
  assert.equal(plan1.status, 'READY');
  applyReleasePlanTransaction({ repoRoot: fx.root, plan: plan1, inventory: loadWorkspaceInventory(fx.root) });
  git('add', '-A');
  git('commit', '-q', '-m', `chore(plugins): release bot 0.4.1 (${plan1.plan_id})`);
  const releasedMainSha = git('rev-parse', 'HEAD');
  const mergedPlan = JSON.parse(readFileSync(path.join(fx.root, 'market/release-plan.json'), 'utf8'));

  // 2) Simulate real post-publish signed live v2/index.json containing agistack.bot@0.4.1 with new archive_sha256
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
  const tmpV2 = path.join(fx.root, '.tmp-live-v2.json');
  const tmpV2Sig = path.join(fx.root, '.tmp-live-v2.json.sig');
  writeFileSync(tmpV2, liveAfterBytes);
  writeFileSync(tmpV2Sig, liveAfterSig);

  // 3) Run init-release-state --record-workspace-digests on clean released main HEAD -> Post-Publication Ledger Refresh PR
  //    (Remove temp files before init-release-state? Keep them outside repoRoot or verify on clean tree via tmpdir.)
  rmSync(tmpV2);
  rmSync(tmpV2Sig);
  const extV2 = path.join(path.dirname(fx.root), `${path.basename(fx.root)}-v2.json`);
  const extV2Sig = `${extV2}.sig`;
  t.after(() => {
    rmSync(extV2, { force: true });
    rmSync(extV2Sig, { force: true });
  });
  writeFileSync(extV2, liveAfterBytes);
  writeFileSync(extV2Sig, liveAfterSig);

  execFileSync('node', [
    CLI_PATH, 'init-release-state',
    '--root', fx.root,
    '--v2-index', extV2,
    '--v2-sig', extV2Sig,
    '--record-workspace-digests',
    '--source-sha', releasedMainSha,
    '--out', path.join(fx.root, 'market/release-state.json'),
  ], { encoding: 'utf8' });
  // Optional cleanup of fulfilled market/release-plan.json in the same ledger refresh PR
  rmSync(path.join(fx.root, 'market/release-plan.json'));

  const refreshedState = JSON.parse(readFileSync(path.join(fx.root, 'market/release-state.json'), 'utf8'));
  assert.equal(refreshedState.baseline_mode, 'verified_source_snapshot');
  assert.equal(refreshedState.last_release_source_sha, releasedMainSha);
  assert.equal(refreshedState.packages['agistack.bot'].latest_stable_version, '0.4.1');
  assert.equal(refreshedState.packages['agistack.bot'].archive_sha256, newBotSha);
  assert.match(refreshedState.packages['agistack.bot'].content_digest, /^[a-f0-9]{64}$/);

  // 4) Post-Publication Ledger Refresh PR passes BOTH offline pr-gate AND online signed publish-dispatch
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

  // 5) NEGATIVE 1: Premature ledger refresh BEFORE live signed v2 has 0.4.1 -> publish-dispatch BLOCKS
  const prematureDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: baseV2Bytes,
    v2SigBytes: baseV2Sig,
    requireV2Signature: true,
  });
  assert.equal(prematureDisp.status, 'BLOCKED');
  assert.ok(prematureDisp.blockers.some((b) => b.code === 'BLOCK_MISSING_PUBLISHED_RELEASE' && b.plugin_id === 'agistack.bot'));

  // 6) NEGATIVE 2: Forged archive_sha256 differing from live signed v2 -> publish-dispatch BLOCKS
  const forgedState = structuredClone(refreshedState);
  forgedState.packages['agistack.bot'].archive_sha256 = 'd'.repeat(64);
  fx.write('market/release-state.json', `${JSON.stringify(forgedState, null, 2)}\n`);
  const forgedDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: liveAfterBytes,
    v2SigBytes: liveAfterSig,
    requireV2Signature: true,
  });
  assert.equal(forgedDisp.status, 'BLOCKED');
  assert.ok(forgedDisp.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_LIVE_DIGEST_MISMATCH' && b.plugin_id === 'agistack.bot'));

  // 7) NEGATIVE 3: Unplanned version bump inside ledger refresh PR -> pr-gate BLOCKS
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

  // 8) NEGATIVE 4: Deleting market/release-plan.json without refreshing release-state.json -> pr-gate BLOCKS
  fx.write('market/release-state.json', `${JSON.stringify(refreshedState, null, 2)}\n`);
  const delOnlyGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-plan.json'],
    baseReleaseState: initState,
    baseReleasePlan: mergedPlan,
  });
  assert.equal(delOnlyGate.status, 'BLOCKED');
  assert.ok(delOnlyGate.blockers.some((b) => b.code === 'BLOCK_PLAN_DELETE_WITHOUT_LEDGER_REFRESH'));

  // 9) SUBSEQUENT PLANNING: after refreshed verified-digest ledger lands on main, plain `cli.mjs plan`
  //    (WITHOUT --base-ref/--changed-files) detects shared-SDK changes automatically via verified digests!
  git('add', '-A');
  git('commit', '-q', '-m', 'chore(market): refresh published release-state after bot 0.4.1');
  const noopPlan = runCliJson(['plan', '--root', fx.root, '--format', 'json']);
  assert.equal(noopPlan.status, 'NO_CHANGES');

  fx.write('crates/plugin-sdk/src/lib.rs', 'pub fn sdk_ver() -> u32 { 3 }\n');
  const nextPlan = runCliJson(['plan', '--root', fx.root, '--format', 'json']);
  assert.equal(nextPlan.status, 'READY', JSON.stringify(nextPlan.blockers));
  const nextById = new Map(nextPlan.items.map((i) => [i.plugin_id, i]));
  assert.equal(nextById.get('agistack.bot').action, 'publish');
  assert.equal(nextById.get('agistack.bot').from_version, '0.4.1');
  assert.equal(nextById.get('agistack.bot').to_version, '0.4.2');
  assert.equal(nextById.get('agistack.agent-runtime').action, 'publish');
  assert.equal(nextById.get('agistack.agent-runtime').from_version, '0.3.14');
  assert.equal(nextById.get('agistack.agent-runtime').to_version, '0.3.15');
  assert.equal(nextById.get('agistack.lsp').action, 'reuse');
});
