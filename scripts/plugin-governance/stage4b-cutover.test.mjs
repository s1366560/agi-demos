// Stage 4B offline synthetic acceptance & workflow-contract verification suite.
// Exercises:
//   S1) Honest bootstrap release-state initialization, Ed25519 sig checks, anti-falsification guard.
//   S2) Full lifecycle with strict plan/state separation + all 3 resume states (A: uploaded-not-indexed,
//       B: partial live MCP + pending non-MCP, C: completed plan rerun) + Codex P1/P2 regressions.
//   S3) Legacy manual bumps (official + curated), curated frozen history, new plugin isolation.
//   S4) Premature release-state mutation, tampering, immutability collision, transient failure, drift.
//   S5) Real repo release-state provenance, workflow trust-chain alignment, clean-checkout ordering.
//   S6) CLI end-to-end signed publish-dispatch, plan, and anti-falsification init-release-state.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { evaluateMarketDrift, readPublishedReleasesFromState } from '../check-market-drift.mjs';
import { publishedOfficialPlugins } from '../check-market-publication.mjs';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { affectedPluginsForFiles, resolvePluginGraph } from './dependency-graph.mjs';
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
  const signBytes = (payloadBytes) => Buffer.from(JSON.stringify({
    created_at_utc: '2026-12-25T07:00:00Z',
    key_id: keyId,
    public_key_ed25519: pubB64,
    signature: cryptoSign(null, payloadBytes, privateKey).toString('base64'),
  }));
  return { keyId, pubB64, rawPub, signBytes };
}

function makeLiveV2Index(fx, { signerKeyId = TRUSTED_KEY_ID, overrides = {}, omitIds = new Set() } = {}) {
  const inv = loadWorkspaceInventory(fx.root);
  const packages = inv.allPlugins.filter((p) => !omitIds.has(p.id)).map((plugin) => {
    const ov = overrides[plugin.id] ?? {};
    const versionsList = ov.versions ?? (plugin.origin === 'curated' ? [...plugin.exportedVersions].reverse() : [plugin.version]);
    return {
      id: plugin.id,
      version: ov.topVersion ?? versionsList[0],
      versions: versionsList.map((ver, idx) => ({
        version: ver,
        sha256: ov.sha256ByVer?.[ver] ?? ov.sha256 ?? (idx === 0 ? 'a'.repeat(64) : 'b'.repeat(64)),
        signer_key_id: ov.signerKeyId ?? signerKeyId,
        published_at: '2026-12-25T06:00:00Z',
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

function makeGithubReleasesFromV2(v2Index, { extraTags = [], skipTags = new Set(), draftTags = new Set() } = {}) {
  const out = [];
  const seen = new Set();
  for (const pkg of v2Index.packages) {
    for (const v of pkg.versions) {
      const tag = `${pkg.id}@${v.version}`;
      if (skipTags.has(tag)) continue;
      seen.add(tag);
      out.push({
        tag_name: tag,
        draft: draftTags.has(tag),
        published_at: '2026-12-25T06:00:00Z',
        assets: [{ name: `${pkg.id}-${v.version}.agipkg`, browser_download_url: v.download_url, updated_at: '2026-12-25T06:00:00Z' }],
      });
    }
  }
  for (const { id, version } of extraTags) {
    const tag = `${id}@${version}`;
    if (seen.has(tag)) continue;
    out.push({
      tag_name: tag,
      draft: false,
      published_at: '2026-12-25T06:30:00Z',
      assets: [{
        name: `${id}-${version}.agipkg`,
        browser_download_url: `https://github.com/s1366560/agi-stack/releases/download/${encodeURIComponent(tag)}/${id}-${version}.agipkg`,
        updated_at: '2026-12-25T06:30:00Z',
      }],
    });
  }
  return out;
}

function withOfficialCuratedCatalogFn(fx) {
  const rel = 'crates/plugins/src/builtin_catalog.rs';
  const prev = readFileSync(path.join(fx.root, rel), 'utf8');
  if (prev.includes('pub fn official_curated_plugins')) return;
  fx.write(rel, `pub fn official_curated_plugins() -> Vec<CuratedPluginEntry> {\n  vec![json_tools()]\n}\n${prev}`);
}

function planWithState(root, state, changedFiles = []) {
  const inventory = loadWorkspaceInventory(root);
  const graph = resolvePluginGraph(root, inventory);
  const changesets = loadChangesets(root, { knownPluginIds: new Set(inventory.byId.keys()) });
  const changedFilesImpact = affectedPluginsForFiles(graph, changedFiles);
  const detections = detectChanges({
    inventory,
    graph,
    baseline: state,
    changesets,
    changedFilesImpact,
    mode: 'plan',
  });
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

test('Stage 4B S1: init-release-state enforces honest bootstrap provenance, Ed25519 signature, and anti-falsification guard', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const kp = makeSignedEd25519Keypair();
  const rogue = makeSignedEd25519Keypair();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  const v2 = makeLiveV2Index(fx, { signerKeyId: kp.keyId });
  const v2Bytes = Buffer.from(JSON.stringify(v2, null, 2));
  const goodSig = kp.signBytes(v2Bytes);
  const expectedIndexSha = createHash('sha256').update(v2Bytes).digest('hex');

  // Default bootstrap mode leaves historical source_sha/input_digest/content_digest null (never falsified)
  const state = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes,
    v2SigBytes: goodSig,
    requireSignature: true,
  });
  assert.equal(state.schema_version, 1);
  assert.equal(state.baseline_mode, 'stage4b_bootstrap');
  assert.equal(state.last_release_source_sha, null);
  assert.equal(state.live_index_sha256, expectedIndexSha);
  assert.equal(state.trusted_publisher_key_id, kp.keyId);
  assert.equal(state.packages['agistack.agent-runtime'].source_sha, null);
  assert.equal(state.packages['agistack.agent-runtime'].input_digest, null);
  assert.equal(state.packages['agistack.agent-runtime'].content_digest, null);
  assert.equal(state.packages['agistack.agent-runtime'].archive_sha256, 'a'.repeat(64));
  assert.equal(state.packages['agistack.agent-runtime'].published_at, '2026-12-25T06:00:00Z');
  assert.deepEqual(state.packages['agistack-plugin-json-tools'].exported_versions, ['2.0.1', '2.0.0']);
  assert.deepEqual(state.packages['agistack-plugin-json-tools'].version_digests, {
    '2.0.1': 'a'.repeat(64),
    '2.0.0': 'b'.repeat(64),
  });

  // Tampered payload and untrusted signer rejected fail-closed
  const tamperedBytes = Buffer.from(JSON.stringify({ ...v2, title: 'Tampered' }, null, 2));
  assert.throws(
    () => buildReleaseStateFromLiveIndex({ repoRoot: fx.root, v2Bytes: tamperedBytes, v2SigBytes: goodSig, requireSignature: true }),
    /Ed25519 signature verification failed/,
  );
  assert.throws(
    () => buildReleaseStateFromLiveIndex({ repoRoot: fx.root, v2Bytes, v2SigBytes: rogue.signBytes(v2Bytes), requireSignature: true }),
    /Untrusted market index signer/,
  );

  // Recording workspace digests without matching clean git HEAD fails closed
  execFileSync('git', ['init', '-q'], { cwd: fx.root });
  execFileSync('git', ['config', 'user.email', 'test@example.com'], { cwd: fx.root });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: fx.root });
  execFileSync('git', ['add', '.'], { cwd: fx.root });
  execFileSync('git', ['commit', '-q', '-m', 'init'], { cwd: fx.root });
  const headSha = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: fx.root, encoding: 'utf8' }).trim();
  assert.throws(
    () => buildReleaseStateFromLiveIndex({
      repoRoot: fx.root,
      v2Bytes,
      v2SigBytes: goodSig,
      sourceSha: '0000000000000000',
      includeWorkspaceDigests: true,
      requireSignature: true,
    }),
    /Refusing to stamp workspace digests/,
  );
  // Dirty worktree also refused even when --source-sha equals HEAD
  fx.write('README.md', 'dirty\n');
  assert.throws(
    () => buildReleaseStateFromLiveIndex({
      repoRoot: fx.root,
      v2Bytes,
      v2SigBytes: goodSig,
      sourceSha: headSha,
      includeWorkspaceDigests: true,
      requireSignature: true,
    }),
    /dirty worktree/,
  );
});

test('Stage 4B S2: plan/state separation, 3 normal resume states (A/B/C), signed dispatch, and Codex P1/P2 repairs', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0', lspVersion: '0.3.6' });
  withOfficialCuratedCatalogFn(fx);
  const kp = makeSignedEd25519Keypair();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));

  const baseV2 = makeLiveV2Index(fx, { signerKeyId: kp.keyId });
  const baseV2Bytes = Buffer.from(JSON.stringify(baseV2));
  const baseV2Sig = kp.signBytes(baseV2Bytes);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Bytes: baseV2Bytes,
    v2SigBytes: baseV2Sig,
    requireSignature: true,
  });
  fx.write('market/release-state.json', `${JSON.stringify(initialState, null, 2)}\n`);

  // 0) Signed dispatch enforces Ed25519 signature verification (rejects tampered/missing sig)
  const badSigDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: Buffer.from(`${baseV2Bytes.toString('utf8')} `),
    v2SigBytes: baseV2Sig,
    requireV2Signature: true,
  });
  assert.equal(badSigDisp.status, 'BLOCKED');
  assert.ok(badSigDisp.blockers.some((b) => b.code === 'BLOCK_INVALID_INDEX_SIGNATURE'));

  // 0b) Codex P2: index-only repair allowed when live signed v2 omits agistack.bot yet GitHub Release asset exists
  const omittedV2 = makeLiveV2Index(fx, { signerKeyId: kp.keyId, omitIds: new Set(['agistack.bot']) });
  const omittedBytes = Buffer.from(JSON.stringify(omittedV2));
  const repairDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: omittedBytes,
    v2SigBytes: kp.signBytes(omittedBytes),
    requireV2Signature: true,
    githubReleases: makeGithubReleasesFromV2(baseV2),
  });
  assert.equal(repairDisp.status, 'READY', JSON.stringify(repairDisp.blockers));
  assert.equal(repairDisp.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(repairDisp.publish_targets.length, 0);
  assert.deepEqual(repairDisp.index_repair_targets, ['agistack.bot@0.4.0']);

  // Missing from GitHub Releases STILL fails closed
  const missingGhDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: omittedBytes,
    v2SigBytes: kp.signBytes(omittedBytes),
    requireV2Signature: true,
    githubReleases: makeGithubReleasesFromV2(baseV2, { skipTags: new Set(['agistack.bot@0.4.0']) }),
  });
  assert.equal(missingGhDisp.status, 'BLOCKED');
  assert.ok(missingGhDisp.blockers.some((b) => b.code === 'BLOCK_MISSING_PUBLISHED_RELEASE' && b.plugin_id === 'agistack.bot'));

  // 1) Parallel dev PRs (lsp + bot) without manual version bumps -> Unified Release PR writes ONLY release-plan.json
  fx.write('crates/lsp/src/lib.rs', 'pub fn lsp_v2() -> u32 { 2 }\n');
  fx.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 202 }\n');
  fx.writeChangeset('pr-lsp.json', {
    schema_version: 1,
    id: 'pr-lsp',
    summary: 'Bump lsp',
    changes: [{ plugin_id: 'agistack.lsp', bump: 'patch' }],
  });
  fx.writeChangeset('pr-bot.json', {
    schema_version: 1,
    id: 'pr-bot',
    summary: 'Bump bot',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const prGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['.changesets/pr-bot.json', 'plugins/agistack.bot/backend/src/lib.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(prGate.status, 'PR_GOVERNANCE_OK', JSON.stringify(prGate.blockers));

  const { inventory, plan } = planWithState(fx.root, initialState);
  assert.equal(plan.status, 'READY');
  assert.equal(plan.summary.publish, 2);
  const tx = applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory, dryRun: false });
  assert.ok(tx.planned_writes.includes('market/release-plan.json'));
  // Plan/state separation: release-state.json MUST NOT be pre-mutated before publication
  assert.equal(tx.planned_writes.includes('market/release-state.json'), false);
  const untouchedState = JSON.parse(readFileSync(path.join(fx.root, 'market/release-state.json'), 'utf8'));
  assert.equal(untouchedState.packages['agistack.bot'].latest_stable_version, '0.4.0');
  assert.equal(untouchedState.packages['agistack.bot'].archive_sha256, 'a'.repeat(64));

  // Unmerged Release PR: online check (state only) sees 0.4.0; post-publish verify (state+plan) sees 0.4.1
  const pubStateOnly = publishedOfficialPlugins(path.join(fx.root, 'plugins'), path.join(fx.root, 'market/release-state.json'));
  assert.equal(pubStateOnly.find((p) => p.id === 'agistack.bot').version, '0.4.0');
  const pubWithPlan = publishedOfficialPlugins(
    path.join(fx.root, 'plugins'),
    path.join(fx.root, 'market/release-state.json'),
    path.join(fx.root, 'market/release-plan.json'),
  );
  assert.equal(pubWithPlan.find((p) => p.id === 'agistack.bot').version, '0.4.1');
  assert.equal(pubWithPlan.find((p) => p.id === 'agistack.lsp').version, '0.3.7');

  const relPrGate = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: [...tx.planned_writes, ...tx.planned_deletes],
    baseReleaseState: initialState,
  });
  assert.equal(relPrGate.status, 'RELEASE_PR_OK', JSON.stringify(relPrGate.blockers));

  // STATE A (uploaded to GitHub Releases, NOT yet in live signed v2/index.json):
  // lsp@0.3.7 & bot@0.4.1 uploaded to Releases, live v2 still at 0.3.6 & 0.4.0
  const ghStateA = makeGithubReleasesFromV2(baseV2, {
    extraTags: [{ id: 'agistack.lsp', version: '0.3.7' }, { id: 'agistack.bot', version: '0.4.1' }],
  });
  const dispA = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: baseV2Bytes,
    v2SigBytes: baseV2Sig,
    requireV2Signature: true,
    githubReleases: ghStateA,
  });
  assert.equal(dispA.status, 'READY', JSON.stringify(dispA.blockers));
  assert.equal(dispA.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.equal(dispA.needs_mcp_build, true);
  assert.deepEqual(
    dispA.publish_targets.map((p) => ({ tag: p.tag, inGh: p.already_in_github_releases, inV2: p.already_in_live_v2 })),
    [
      { tag: 'agistack.bot@0.4.1', inGh: true, inV2: false },
      { tag: 'agistack.lsp@0.3.7', inGh: true, inV2: false },
    ],
  );

  // STATE B (partial: lsp@0.3.7 is live in BOTH GitHub Releases + signed v2/index.json; bot@0.4.1 pending):
  const partialV2 = makeLiveV2Index(fx, {
    signerKeyId: kp.keyId,
    overrides: {
      'agistack.lsp': {
        topVersion: '0.3.7',
        versions: ['0.3.7', '0.3.6'],
        sha256ByVer: { '0.3.7': 'c'.repeat(64), '0.3.6': 'a'.repeat(64) },
      },
      'agistack.bot': { topVersion: '0.4.0', versions: ['0.4.0'] },
    },
  });
  const partialBytes = Buffer.from(JSON.stringify(partialV2));
  const dispB = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: partialBytes,
    v2SigBytes: kp.signBytes(partialBytes),
    requireV2Signature: true,
    githubReleases: makeGithubReleasesFromV2(partialV2),
  });
  assert.equal(dispB.status, 'READY', JSON.stringify(dispB.blockers));
  assert.equal(dispB.mode, DISPATCH_MODE.EXECUTE_RELEASE_PLAN);
  assert.equal(dispB.needs_mcp_build, false);
  assert.deepEqual(dispB.publish_targets.map((p) => p.tag), ['agistack.bot@0.4.1']);
  assert.ok(dispB.reuse_targets.some((r) => r.tag === 'agistack.lsp@0.3.7' && r.fulfilled_from_plan === true));

  // Codex P1 verification: assembling MCP binaries into plugins/agistack.lsp/programs mutates content_digest,
  // proving publish-dispatch MUST run on the clean checkout prior to MCP program assembly.
  fx.write('plugins/agistack.lsp/programs/linux-x86_64/agistack-lsp-mcp', 'synthetic-elf');
  const postAssembleDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: partialBytes,
    v2SigBytes: kp.signBytes(partialBytes),
    requireV2Signature: true,
    githubReleases: makeGithubReleasesFromV2(partialV2),
  });
  assert.equal(postAssembleDisp.status, 'BLOCKED');
  assert.ok(postAssembleDisp.blockers.some((b) => b.code === 'STALE_CONTENT_DIGEST' && b.plugin_id === 'agistack.lsp'));

  // STATE C (both lsp@0.3.7 & bot@0.4.1 live in BOTH GitHub Releases + signed v2/index.json):
  // Re-running the same plan produces zero builds, zero writes, zero version bumps, and zero drift.
  const doneV2 = makeLiveV2Index(fx, {
    signerKeyId: kp.keyId,
    overrides: {
      'agistack.lsp': {
        topVersion: '0.3.7',
        versions: ['0.3.7', '0.3.6'],
        sha256ByVer: { '0.3.7': 'c'.repeat(64), '0.3.6': 'a'.repeat(64) },
      },
      'agistack.bot': {
        topVersion: '0.4.1',
        versions: ['0.4.1', '0.4.0'],
        sha256ByVer: { '0.4.1': 'd'.repeat(64), '0.4.0': 'a'.repeat(64) },
      },
    },
  });
  const doneBytes = Buffer.from(JSON.stringify(doneV2));
  const doneSig = kp.signBytes(doneBytes);
  const doneGh = makeGithubReleasesFromV2(doneV2);
  const dispC = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: doneBytes,
    v2SigBytes: doneSig,
    requireV2Signature: true,
    githubReleases: doneGh,
  });
  assert.equal(dispC.status, 'READY', JSON.stringify(dispC.blockers));
  assert.equal(dispC.mode, DISPATCH_MODE.PLAN_ALREADY_FULFILLED_INDEX_ONLY);
  assert.equal(dispC.publish_targets.length, 0);
  assert.equal(dispC.needs_mcp_build, false);
  assert.ok(dispC.reuse_targets.some((r) => r.tag === 'agistack.bot@0.4.1' && r.fulfilled_from_plan === true));
  assert.ok(dispC.reuse_targets.some((r) => r.tag === 'agistack.lsp@0.3.7' && r.fulfilled_from_plan === true));

  // Scheduled drift patrol with plan overlay sees zero drift after State C completion
  const planDoc = JSON.parse(readFileSync(path.join(fx.root, 'market/release-plan.json'), 'utf8'));
  const { officialReleases, curatedReleases } = readPublishedReleasesFromState(
    fx.root,
    path.join(fx.root, 'market/release-state.json'),
    planDoc,
  );
  const doneV1Bytes = Buffer.from(JSON.stringify({
    version: 1,
    title: doneV2.title,
    generated_at: doneV2.generated_at,
    packages: doneV2.packages,
  }));
  const driftAfterDone = evaluateMarketDrift({
    v1Bytes: doneV1Bytes,
    v1SigBytes: kp.signBytes(doneV1Bytes),
    v2Bytes: doneBytes,
    v2SigBytes: doneSig,
    trustedKeys: new Map([[kp.keyId, kp.rawPub]]),
    policy: { schema_version: 1, host_releases: [], legacy_v1_caps: {}, legacy_v1_allowed_versions: {}, legacy_v1_upgrade_notes: {}, package_overrides: {} },
    officialReleases,
    curatedReleases,
    githubReleases: doneGh,
    releasePlan: planDoc,
  });
  assert.equal(driftAfterDone.needsPublish, false, driftAfterDone.reason);

  // Subsequent dev PR after State C keeps PLAN_ALREADY_FULFILLED_INDEX_ONLY (zero builds/writes)
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 303 }\n');
  fx.writeChangeset('pr-followup.json', {
    schema_version: 1,
    id: 'pr-followup',
    summary: 'Follow-up patch',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const dispPostDev = evaluatePublishDispatch({
    repoRoot: fx.root,
    v2Bytes: doneBytes,
    v2SigBytes: doneSig,
    requireV2Signature: true,
    githubReleases: doneGh,
  });
  assert.equal(dispPostDev.status, 'READY');
  assert.equal(dispPostDev.mode, DISPATCH_MODE.PLAN_ALREADY_FULFILLED_INDEX_ONLY);
  assert.equal(dispPostDev.publish_targets.length, 0);
});

test('Stage 4B S3: manual bumps blocked (official + curated), curated frozen history preserved, new plugin isolated', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  withOfficialCuratedCatalogFn(fx);
  const baseV2 = makeLiveV2Index(fx);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: baseV2,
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

  // 2) Legacy manual official version bump -> BLOCK_MANUAL_VERSION_EDIT with migration hint
  const origBotToml = readFileSync(path.join(fx.root, 'plugins/agistack.bot/agistack-plugin.toml'), 'utf8');
  fx.write('plugins/agistack.bot/agistack-plugin.toml', origBotToml.replace('0.4.0', '0.4.1'));
  const manualBump = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['plugins/agistack.bot/agistack-plugin.toml', 'plugins/agistack.bot/backend/src/lib.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(manualBump.status, 'BLOCKED');
  assert.match(manualBump.blockers.find((b) => b.code === 'BLOCK_MANUAL_VERSION_EDIT')?.message ?? '', /git checkout origin\/main/);
  fx.write('plugins/agistack.bot/agistack-plugin.toml', origBotToml);

  // 3) Manual curated version edit in builtin_catalog.rs outside Release PR -> BLOCK_MANUAL_VERSION_EDIT
  const origCatalog = readFileSync(path.join(fx.root, 'crates/plugins/src/builtin_catalog.rs'), 'utf8');
  fx.write('crates/plugins/src/builtin_catalog.rs', origCatalog.replaceAll('"2.0.0"', '"2.0.2"'));
  const manualCurated = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['crates/plugins/src/builtin_catalog.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(manualCurated.status, 'BLOCKED');
  assert.ok(manualCurated.blockers.some((b) => b.code === 'BLOCK_MANUAL_VERSION_EDIT' && b.plugin_id === 'agistack-plugin-json-tools'));
  fx.write('crates/plugins/src/builtin_catalog.rs', origCatalog);

  // 4) Planned curated publish preserves frozen historical curated exports (2.0.1 & 2.0.0) in reuse_targets & drift overlay
  fx.writeChangeset('curated-bump.json', {
    schema_version: 1,
    id: 'curated-bump',
    summary: 'Update curated json-tools',
    changes: [{ plugin_id: 'agistack-plugin-json-tools', bump: 'patch' }],
  });
  const { inventory: curInv, plan: curPlan } = planWithState(fx.root, initialState);
  assert.equal(curPlan.status, 'READY');
  applyReleasePlanTransaction({ repoRoot: fx.root, plan: curPlan, inventory: curInv, dryRun: false });
  const curDisp = evaluatePublishDispatch({
    repoRoot: fx.root,
    liveV2Index: baseV2,
    githubReleases: makeGithubReleasesFromV2(baseV2),
  });
  assert.equal(curDisp.status, 'READY', JSON.stringify(curDisp.blockers));
  assert.deepEqual(curDisp.publish_targets.map((p) => p.tag), ['agistack-plugin-json-tools@2.0.2']);
  assert.ok(curDisp.reuse_targets.some((r) => r.tag === 'agistack-plugin-json-tools@2.0.1' && r.curated_frozen_history === true));
  assert.ok(curDisp.reuse_targets.some((r) => r.tag === 'agistack-plugin-json-tools@2.0.0' && r.curated_frozen_history === true));
  const curOverlay = readPublishedReleasesFromState(
    fx.root,
    path.join(fx.root, 'market/release-state.json'),
    JSON.parse(readFileSync(path.join(fx.root, 'market/release-plan.json'), 'utf8')),
  );
  assert.deepEqual(
    curOverlay.curatedReleases.find((c) => c.id === 'agistack-plugin-json-tools').exportedVersions,
    ['2.0.0', '2.0.1', '2.0.2'],
  );

  // 5) Direct manual edit to market/release-state.json mixed into a dev PR -> BLOCK_RELEASE_STATE_MANUAL_EDIT
  const stateEdit = evaluatePrGovernanceGate({
    repoRoot: fx.root,
    changedFiles: ['market/release-state.json', 'plugins/agistack.bot/backend/src/lib.rs'],
    baseReleaseState: initialState,
    baseVersionsOverride: { 'agistack.agent-runtime': '0.3.14', 'agistack.bot': '0.4.0', 'agistack.lsp': '0.3.6' },
  });
  assert.equal(stateEdit.status, 'BLOCKED');
  assert.ok(stateEdit.blockers.some((b) => b.code === 'BLOCK_RELEASE_STATE_MANUAL_EDIT'));

  // 6) Brand-new unpublished plugin is excluded from publishedOfficialPlugins until Release PR
  mkdirSync(path.join(fx.root, 'plugins/agistack.new-pilot'), { recursive: true });
  writeFileSync(
    path.join(fx.root, 'plugins/agistack.new-pilot/agistack-plugin.toml'),
    'schema_version = "2.1"\nid = "agistack.new-pilot"\nname = "New Pilot"\nversion = "0.1.0"\n[compatibility]\nhost_api = "^0.2.0"\n[runtime]\nkind = "declarative"\n',
  );
  const pubOnly = publishedOfficialPlugins(path.join(fx.root, 'plugins'), path.join(fx.root, 'market/release-state.json'));
  assert.equal(pubOnly.some((p) => p.id === 'agistack.new-pilot'), false);
  assert.equal(pubOnly.some((p) => p.id === 'agistack.agent-runtime'), true);
});

test('Stage 4B S4: premature release-state mutation, tampering, immutability collision, and transient failure fail closed', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const baseV2 = makeLiveV2Index(fx);
  const initialState = buildReleaseStateFromLiveIndex({
    repoRoot: fx.root,
    v2Index: baseV2,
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
  applyReleasePlanTransaction({ repoRoot: fx.root, plan, inventory });

  // 1) Pre-mutating release-state.json to plan_id with archive_sha256=null -> BLOCK_PREMATURE_RELEASE_STATE_MUTATION
  const premState = structuredClone(initialState);
  premState.plan_id = plan.plan_id;
  premState.plan_sha256 = plan.plan_sha256;
  premState.packages['agistack.agent-runtime'].latest_stable_version = '0.3.15';
  premState.packages['agistack.agent-runtime'].archive_sha256 = null;
  const premIssues = validateReleaseStateAgainstPlan({
    releaseState: premState,
    plan,
    inventory: loadWorkspaceInventory(fx.root),
  });
  assert.ok(premIssues.some((i) => i.code === 'BLOCK_PREMATURE_RELEASE_STATE_MUTATION'));

  // 2) Tampered release-state.json version vs plan -> BLOCK_RELEASE_STATE_PLAN_MISMATCH
  const badState = structuredClone(initialState);
  badState.packages['agistack.agent-runtime'].latest_stable_version = '0.3.99';
  const mismatchIssues = validateReleaseStateAgainstPlan({
    releaseState: badState,
    plan,
    inventory: loadWorkspaceInventory(fx.root),
  });
  assert.ok(mismatchIssues.some((i) => i.code === 'BLOCK_RELEASE_STATE_PLAN_MISMATCH'));

  // 3) Same-version different-content collision -> FAILED_BLOCKED with ZERO writes
  const collisionBaseline = structuredClone(initialState);
  collisionBaseline.packages['agistack.agent-runtime'].latest_stable_version = '0.3.15';
  collisionBaseline.packages['agistack.agent-runtime'].exported_versions = ['0.3.15', '0.3.14'];
  collisionBaseline.packages['agistack.agent-runtime'].checksums_sha256 = '1'.repeat(64);
  const adapterCollision = createMockMarketAdapter({ initialBaseline: collisionBaseline, trustedKeyId: TRUSTED_KEY_ID });
  const collisionReceipt = runPublishStateMachine({ repoRoot: fx.root, adapter: adapterCollision });
  assert.equal(collisionReceipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(collisionReceipt.blockers.some((b) => b.code === 'BLOCK_IMMUTABILITY_VIOLATION'));
  assert.equal(collisionReceipt.published.length, 0);
  assert.equal(adapterCollision.stats.pagesDeploys, 0);

  // 4) Mid-publish transient failure -> FAILED_RETRYABLE, zero Pages advance, published assets untouched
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

  // 5) Untrusted signer in live index -> publish-dispatch BLOCKED
  const badSignerV2 = makeLiveV2Index(fx, { signerKeyId: UNTRUSTED_KEY_ID });
  const badDispatch = evaluatePublishDispatch({ repoRoot: fx.root, liveV2Index: badSignerV2 });
  assert.equal(badDispatch.status, 'BLOCKED');
  assert.ok(badDispatch.blockers.some((b) => b.code === 'BLOCK_SIGNER_MISMATCH'));

  // 6) Unfulfilled release plan detected by scheduled check-market-drift.mjs
  const kp = makeSignedEd25519Keypair();
  const v1Live = {
    version: 1,
    title: 'Synthetic Market',
    generated_at: '2026-12-25T07:00:00Z',
    packages: baseV2.packages.map((p) => ({ id: p.id, version: p.version, versions: p.versions.map((v) => ({ ...v, signer_key_id: kp.keyId })) })),
  };
  const v2LiveSigned = {
    ...baseV2,
    packages: baseV2.packages.map((p) => ({ ...p, versions: p.versions.map((v) => ({ ...v, signer_key_id: kp.keyId })) })),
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

test('Stage 4B S5: real repo bootstrap release-state, signed trust-chain alignment, clean-checkout ordering, and Client-First invariants', () => {
  const statePath = path.join(REPO_ROOT, 'market/release-state.json');
  assert.equal(existsSync(statePath), true);
  const state = JSON.parse(readFileSync(statePath, 'utf8'));
  assert.equal(state.schema_version, 1);
  assert.equal(state.baseline_mode, 'stage4b_bootstrap');
  assert.equal(state.last_release_source_sha, null);
  assert.match(state.live_index_sha256, /^[a-f0-9]{64}$/);
  for (const [id, pkg] of Object.entries(state.packages)) {
    assert.equal(pkg.source_sha, null, `${id} bootstrap source_sha must be null`);
    assert.equal(pkg.input_digest, null, `${id} bootstrap input_digest must be null`);
    assert.equal(pkg.content_digest, null, `${id} bootstrap content_digest must be null`);
    assert.match(pkg.archive_sha256, /^[a-f0-9]{64}$/, `${id} missing real archive_sha256`);
    if (pkg.kind === 'curated') {
      assert.ok(pkg.version_digests && Object.keys(pkg.version_digests).length === pkg.exported_versions.length);
    }
  }
  const { officialReleases, curatedReleases } = readPublishedReleasesFromState(REPO_ROOT, statePath);
  assert.equal(officialReleases.length, 24);
  assert.equal(curatedReleases.length, 4);
  assert.equal(curatedReleases.reduce((sum, c) => sum + c.exportedVersions.length, 0), 7);
  assert.equal(state.packages['agistack.plugin-tools'].latest_stable_version, '0.2.7');
  assert.equal(state.packages['agistack.bot'].latest_stable_version, '0.4.0');

  // plugin-market-index.yml: minimum permissions, signed dispatch BEFORE MCP program assembly (Codex P1), no raw plugins/** push trigger
  const marketWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-market-index.yml'), 'utf8');
  assert.match(marketWf, /permissions:\s*\n\s+contents: write\s*\n\s+pages: write\s*\n\s+id-token: write/);
  assert.doesNotMatch(marketWf, /pull-requests:\s*write/);
  assert.match(marketWf, /node scripts\/plugin-governance\/cli\.mjs publish-dispatch[\s\S]*--require-v2-sig/);
  const dispatchIdx = marketWf.indexOf('Verify release plan and compute Stage 4B publish dispatch');
  const assembleIdx = marketWf.indexOf('Assemble and check all native variants before signing');
  assert.ok(dispatchIdx > 0 && assembleIdx > dispatchIdx, 'publish-dispatch must run on clean checkout BEFORE MCP assembly');
  const pushBlock = marketWf.split('pull_request:')[0];
  assert.match(pushBlock, /-\s+market\/release-plan\.json/);
  assert.match(pushBlock, /-\s+market\/release-state\.json/);
  assert.doesNotMatch(pushBlock, /-\s+plugins\/agistack\.\*\/\*\*/);

  // plugin-programs.yml: delegates REUSE selection directly to signed cli.mjs publish-dispatch --require-v2-sig (1:1 trust-chain alignment)
  const programsWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-programs.yml'), 'utf8');
  assert.match(programsWf, /if:\s*\$\{\{\s*inputs\.changed_only \|\| inputs\.reuse_published\s*\}\}/);
  assert.match(programsWf, /v2\/index\.json\.sig/);
  assert.match(programsWf, /node scripts\/plugin-governance\/cli\.mjs publish-dispatch/);
  assert.match(programsWf, /--require-v2-sig/);

  // plugin-release.yml, ci.yml, AGENTS.md, integrity, and Client-First (#276 activation:on_tool still blocked)
  const releaseWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/plugin-release.yml'), 'utf8');
  const guardIdx = releaseWf.indexOf('Enforce single-owner official release governance');
  assert.ok(guardIdx > 0 && releaseWf.indexOf('PLUGIN_SIGNING_KEY_B64') > guardIdx);
  const ciWf = readFileSync(path.join(REPO_ROOT, '.github/workflows/ci.yml'), 'utf8');
  assert.match(ciWf, /node scripts\/plugin-governance\/cli\.mjs pr-gate --pr-merge/);
  assert.doesNotMatch(ciWf, /PLUGIN_SIGNING_KEY_B64|MARKET_SIGNING_KEY_B64/);
  assert.match(readFileSync(path.join(REPO_ROOT, 'AGENTS.md'), 'utf8'), /\.changesets\/<unique-id>\.json/);
  assert.deepEqual(validateReleaseStateIntegrity({ releaseState: state, inventory: loadWorkspaceInventory(REPO_ROOT) }), []);
  const policy = JSON.parse(readFileSync(path.join(REPO_ROOT, 'market/host-compatibility.json'), 'utf8'));
  const desktop030 = policy.host_releases.find((r) => r.id === 'desktop-0.3.0');
  assert.equal((desktop030?.capabilities ?? []).includes('activation:on_tool'), false);
});

test('Stage 4B S6: CLI signed publish-dispatch, plan, and anti-falsification init-release-state work end-to-end with zero credentials', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.14', botVersion: '0.4.0' });
  const kp = makeSignedEd25519Keypair();
  fx.write('market/trusted-publishers.json', JSON.stringify({ [kp.keyId]: kp.pubB64 }, null, 2));
  const v2 = makeLiveV2Index(fx, { signerKeyId: kp.keyId });
  const v2Path = path.join(fx.root, 'live-v2.json');
  const v2SigPath = path.join(fx.root, 'live-v2.json.sig');
  const v2Bytes = Buffer.from(JSON.stringify(v2, null, 2));
  writeFileSync(v2Path, v2Bytes);
  writeFileSync(v2SigPath, kp.signBytes(v2Bytes));

  const cliPath = path.join(REPO_ROOT, 'scripts/plugin-governance/cli.mjs');
  execFileSync('node', [
    cliPath, 'init-release-state', '--root', fx.root,
    '--v2-index', v2Path, '--v2-sig', v2SigPath,
    '--out', path.join(fx.root, 'market/release-state.json'),
  ], { encoding: 'utf8' });

  // Bootstrap ledger without --base-ref/--changed-files fails closed on formal plan
  assert.throws(
    () => execFileSync('node', [cliPath, 'plan', '--root', fx.root, '--format', 'json'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }),
    (err) => err.status === 1 && String(err.stdout).includes('BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE'),
  );
  // With explicit --changed-files= (empty change set), bootstrap ledger plans cleanly as NO_CHANGES
  const planDoc = JSON.parse(execFileSync('node', [cliPath, 'plan', '--root', fx.root, '--changed-files=', '--format', 'json'], { encoding: 'utf8' }));
  assert.equal(planDoc.status, 'NO_CHANGES');
  assert.equal(planDoc.summary.publish, 0);

  const dispatchDoc = JSON.parse(execFileSync('node', [
    cliPath, 'publish-dispatch', '--root', fx.root,
    '--v2-index', v2Path, '--v2-sig', v2SigPath, '--require-v2-sig',
  ], { encoding: 'utf8' }));
  assert.equal(dispatchDoc.status, 'READY');
  assert.equal(dispatchDoc.mode, DISPATCH_MODE.INDEX_ONLY_REUSE_PUBLISHED);
  assert.equal(dispatchDoc.publish_targets.length, 0);

  // Tampering live-v2.json causes CLI --require-v2-sig to exit non-zero
  writeFileSync(v2Path, `${v2Bytes.toString('utf8')}\n`);
  assert.throws(() => execFileSync('node', [
    cliPath, 'publish-dispatch', '--root', fx.root,
    '--v2-index', v2Path, '--v2-sig', v2SigPath, '--require-v2-sig',
  ], { stdio: 'pipe' }));
});
