import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { loadBaseline } from './baseline.mjs';
import { TRUSTED_KEY_ID, UNTRUSTED_KEY_ID, createSyntheticWorkspace } from './fixtures.mjs';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');
const CLI = path.join(REPO_ROOT, 'scripts/plugin-governance/cli.mjs');

function runCli(args, opts = {}) {
  return execFileSync(process.execPath, [CLI, ...args], {
    cwd: opts.cwd ?? REPO_ROOT,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, PLUGIN_SIGNING_KEY_B64: '', MARKET_SIGNING_KEY_B64: '' },
  });
}

test('loadBaseline normalizes both release-state.json and DSH v1 market index.json formats', (t) => {
  const fx = createSyntheticWorkspace(t);
  const statePath = path.join(fx.root, 'release-state.json');
  writeFileSync(statePath, JSON.stringify(fx.buildBaseline(), null, 2));
  const fromState = loadBaseline(statePath);
  assert.equal(fromState.trusted_publisher_key_id, TRUSTED_KEY_ID);
  assert.equal(fromState.packages['agistack.agent-runtime'].latest_stable_version, '0.3.13');

  // DSH v1 index.json format produced by `agistack-host plugin index-gen`
  const indexPath = path.join(fx.root, 'index.json');
  writeFileSync(indexPath, JSON.stringify({
    version: 1,
    title: 'AGI Stack Official Market',
    packages: [
      {
        id: 'agistack.agent-runtime',
        version: '0.3.13',
        versions: [
          {
            version: '0.4.0-rc.1',
            prerelease: true,
            signer_key_id: TRUSTED_KEY_ID,
            sha256: 'c'.repeat(64),
          },
          {
            version: '0.3.13',
            prerelease: false,
            signer_key_id: TRUSTED_KEY_ID,
            sha256: 'd'.repeat(64),
          },
        ],
      },
      {
        id: 'agistack.bot',
        version: '0.3.6',
        versions: [
          {
            version: '0.3.6',
            prerelease: false,
            signer_key_id: UNTRUSTED_KEY_ID,
            sha256: 'e'.repeat(64),
          },
        ],
      },
    ],
  }, null, 2));
  const fromIndex = loadBaseline(indexPath, { trustedKeyIds: [TRUSTED_KEY_ID] });
  assert.equal(fromIndex.packages['agistack.agent-runtime'].latest_stable_version, '0.3.13');
  assert.equal(fromIndex.packages['agistack.agent-runtime'].latest_prerelease_version, '0.4.0-rc.1');
  assert.equal(fromIndex.packages['agistack.agent-runtime'].trusted, true);
  assert.equal(fromIndex.packages['agistack.bot'].trusted, false);

  // Empty trust allowlist MUST fail closed in normalizeDshV1Index as well
  const fromIndexNoTrust = loadBaseline(indexPath, { trustedKeyIds: [] });
  assert.equal(fromIndexNoTrust.packages['agistack.agent-runtime'].trusted, false);

  // Trusted 0.3.13 + untrusted 0.4.0-rc.1 in DSH v1 index MUST NOT produce REUSE_PUBLISHED for 0.4.0-rc.1
  const mixedIndexPath = path.join(fx.root, 'mixed-index.json');
  writeFileSync(mixedIndexPath, JSON.stringify({
    version: 1,
    title: 'AGI Stack Official Market',
    packages: [
      {
        id: 'agistack.agent-runtime',
        version: '0.3.13',
        versions: [
          { version: '0.4.0-rc.1', prerelease: true, signer_key_id: UNTRUSTED_KEY_ID, sha256: 'a'.repeat(64) },
          { version: '0.3.13', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'b'.repeat(64) },
        ],
      },
      { id: 'agistack.bot', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'c'.repeat(64) }] },
      { id: 'agistack.lsp', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'd'.repeat(64) }] },
      { id: 'agistack-plugin-json-tools', version: '2.0.1', versions: [{ version: '2.0.1', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'e'.repeat(64) }] },
    ],
  }, null, 2));
  assert.throws(
    () => runCli(['plan', '--root', fx.root, '--baseline', mixedIndexPath, '--format', 'json']),
    (err) => err.status === 1 && String(err.stdout).includes('BLOCK_SIGNER_MISMATCH'),
  );

  // When both 0.3.13 and 0.4.0-rc.1 ARE trusted in DSH index, stable reuse selects validated 0.3.13 (not 0.4.0-rc.1)
  const validDualIndexPath = path.join(fx.root, 'dual-trusted-index.json');
  writeFileSync(validDualIndexPath, JSON.stringify({
    version: 1,
    title: 'AGI Stack Official Market',
    packages: [
      {
        id: 'agistack.agent-runtime',
        version: '0.3.13',
        versions: [
          { version: '0.4.0-rc.1', prerelease: true, signer_key_id: TRUSTED_KEY_ID, sha256: 'a'.repeat(64) },
          { version: '0.3.13', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'b'.repeat(64) },
        ],
      },
      { id: 'agistack.bot', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'c'.repeat(64) }] },
      { id: 'agistack.lsp', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'd'.repeat(64) }] },
      { id: 'agistack-plugin-json-tools', version: '2.0.1', versions: [{ version: '2.0.1', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'e'.repeat(64) }] },
    ],
  }, null, 2));
  const dualPlan = JSON.parse(runCli(['plan', '--root', fx.root, '--baseline', validDualIndexPath, '--changed-files=', '--format', 'json']));
  assert.equal(dualPlan.status, 'NO_CHANGES');
  const reusedAgent = dualPlan.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(reusedAgent.verdict, 'REUSE_PUBLISHED');
  assert.equal(reusedAgent.to_version, '0.3.13');
});

test('CLI inventory and deps commands work read-only against the real repository with zero secrets', () => {
  const invOut = JSON.parse(runCli(['inventory', '--root', REPO_ROOT, '--json']));
  assert.equal(invOut.official_count, 24);
  assert.equal(invOut.curated_count, 4);
  assert.equal(invOut.toolchain.rustChannel, '1.100.1');

  const depsSdkOut = JSON.parse(runCli([
    'deps', '--root', REPO_ROOT, '--changed-files', 'crates/plugin-sdk/src/lib.rs', '--json',
  ]));
  assert.equal(depsSdkOut.affected_count, 22);
  assert.ok(depsSdkOut.affected['agistack.agent-runtime']);
  assert.equal(depsSdkOut.affected['agistack.browser'], undefined);

  const depsManifestOut = JSON.parse(runCli([
    'deps', '--root', REPO_ROOT, '--changed-files', 'crates/plugin-abi/src/manifest.rs', '--json',
  ]));
  assert.equal(depsManifestOut.affected_count, 28);
  assert.ok(depsManifestOut.affected['agistack.browser']);
  assert.ok(depsManifestOut.affected['agistack.lsp']);
});

test('CLI precheck and plan succeed on clean dev PR and exit non-zero on real signer/corruption blockers', (t) => {
  const fx = createSyntheticWorkspace(t);
  const baselinePath = path.join(fx.root, 'baseline.json');
  writeFileSync(baselinePath, JSON.stringify(fx.buildBaseline(), null, 2));

  // Dev PR changes agistack.agent-runtime without claiming a formal version
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 55 }\n');
  fx.writeChangeset('dev-pr.json', {
    schema_version: 1,
    id: 'dev-pr',
    summary: 'Update agent runtime',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const precheckJson = JSON.parse(runCli([
    'precheck', '--root', fx.root, '--baseline', baselinePath, '--format', 'json',
  ]));
  assert.equal(precheckJson.status, 'PR_PRECHECK_OK');
  assert.equal(precheckJson.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.14');

  const planMd = runCli(['plan', '--root', fx.root, '--baseline', baselinePath, '--format', 'markdown']);
  assert.match(planMd, /0\.3\.13 -> 0\.3\.14/);

  // Inject untrusted signer into baseline -> CLI MUST exit non-zero (hard block)
  const badBaselinePath = path.join(fx.root, 'bad-baseline.json');
  writeFileSync(badBaselinePath, JSON.stringify(fx.buildBaseline({
    'agistack.bot': { signer_key_id: UNTRUSTED_KEY_ID, trusted: false },
  }), null, 2));
  assert.throws(
    () => runCli(['plan', '--root', fx.root, '--baseline', badBaselinePath, '--format', 'json']),
    (err) => err.status === 1 && String(err.stdout).includes('BLOCK_SIGNER_MISMATCH'),
  );

  // DSH v1 index.json baseline (without stored input_digest) must NOT false-trigger BLOCK_FROZEN_CURATED_DRIFT
  const indexBaselinePath = path.join(fx.root, 'dsh-index.json');
  writeFileSync(indexBaselinePath, JSON.stringify({
    version: 1,
    title: 'Test Market',
    packages: [
      { id: 'agistack.agent-runtime', version: '0.3.13', versions: [{ version: '0.3.13', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'a'.repeat(64) }] },
      { id: 'agistack.bot', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'b'.repeat(64) }] },
      { id: 'agistack.lsp', version: '0.3.6', versions: [{ version: '0.3.6', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'c'.repeat(64) }] },
      { id: 'agistack-plugin-json-tools', version: '2.0.0', versions: [{ version: '2.0.0', prerelease: false, signer_key_id: TRUSTED_KEY_ID, sha256: 'd'.repeat(64) }] },
    ],
  }, null, 2));
  const fromIdxPlan = JSON.parse(runCli([
    'precheck', '--root', fx.root, '--baseline', indexBaselinePath, '--format', 'json',
  ]));
  assert.equal(fromIdxPlan.status, 'PR_PRECHECK_OK');
  assert.equal(fromIdxPlan.items.find((i) => i.plugin_id === 'agistack-plugin-json-tools').verdict, 'REUSE_PUBLISHED');
  assert.equal(fromIdxPlan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').to_version, '0.3.14');
});

test('CLI plan and precheck never compare working tree against itself when --baseline is omitted', (t) => {
  const fx = createSyntheticWorkspace(t);
  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 77 }\n');

  // 1) Without --baseline, market/release-state.json, --base-ref, or --changed-files -> fail fast
  assert.throws(
    () => runCli(['plan', '--root', fx.root, '--format', 'json']),
    (err) => err.status === 1 && /--baseline|release-state\.json/.test(String(err.stderr)),
  );
  assert.throws(
    () => runCli(['precheck', '--root', fx.root, '--format', 'json']),
    (err) => err.status === 1 && /--baseline|release-state\.json/.test(String(err.stderr)),
  );

  // 2) With --changed-files and no --baseline -> uses digest-less baseline so explicit changed-file impact takes effect
  const planFromChanged = JSON.parse(runCli([
    'plan', '--root', fx.root, '--changed-files', 'plugins/agistack.agent-runtime/backend/src/lib.rs', '--format', 'json',
  ]));
  assert.equal(planFromChanged.status, 'READY');
  const agentItem = planFromChanged.items.find((i) => i.plugin_id === 'agistack.agent-runtime');
  assert.equal(agentItem.verdict, 'PLAN_TRANSITIVE_PATCH');
  assert.equal(agentItem.to_version, '0.3.14');
  assert.equal(planFromChanged.items.find((i) => i.plugin_id === 'agistack.bot').verdict, 'REUSE_PUBLISHED');

  // 3) When market/release-state.json exists in root -> plan auto-loads it without needing --baseline
  const fxWithState = createSyntheticWorkspace(t);
  fxWithState.write('market/release-state.json', JSON.stringify(fxWithState.buildBaseline(), null, 2));
  fxWithState.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 88 }\n');
  const autoPlan = JSON.parse(runCli(['plan', '--root', fxWithState.root, '--format', 'json']));
  assert.equal(autoPlan.status, 'READY');
  assert.equal(autoPlan.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.3.7');
  assert.equal(autoPlan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').verdict, 'REUSE_PUBLISHED');
});

test('CLI apply-plan, verify-plan, and publish-dry-run run full offline Stage 3 flow with zero real secrets', (t) => {
  const fx = createSyntheticWorkspace(t, { agentVersion: '0.3.13', botVersion: '0.3.6' });
  const baselinePath = path.join(fx.root, 'market/release-state.json');
  fx.write('market/release-state.json', JSON.stringify(fx.buildBaseline(), null, 2));

  fx.write('plugins/agistack.agent-runtime/backend/src/lib.rs', 'pub fn run_agent() -> u32 { 101 }\n');
  fx.writeChangeset('cli-stage3.json', {
    schema_version: 1,
    id: 'cli-stage3',
    summary: 'Stage 3 CLI dry-run flow',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  // 1) Generate plan
  const planOut = runCli(['plan', '--root', fx.root, '--format', 'json']);
  const planFile = path.join(fx.root, 'candidate-plan.json');
  writeFileSync(planFile, planOut);

  // 2) apply-plan defaults to dry-run (does not mutate manifests)
  const dryApply = JSON.parse(runCli(['apply-plan', '--root', fx.root, '--plan', planFile]));
  assert.equal(dryApply.dry_run, true);
  assert.ok(dryApply.planned_writes.includes('market/release-plan.json'));

  // 3) apply-plan --write executes atomic transaction inside synthetic fixture
  const realApply = JSON.parse(runCli(['apply-plan', '--root', fx.root, '--plan', planFile, '--write']));
  assert.equal(realApply.dry_run, false);

  // 4) verify-plan passes post-transaction against baseline without re-bumping
  const verified = JSON.parse(runCli(['verify-plan', '--root', fx.root, '--baseline', baselinePath]));
  assert.equal(verified.valid, true);
  assert.equal(verified.status, 'VALID');

  // 5) publish-dry-run executes the full serial state machine offline without touching GitHub or signing keys
  const receipt = JSON.parse(runCli(['publish-dry-run', '--root', fx.root, '--baseline', baselinePath]));
  assert.equal(receipt.state, 'COMPLETED');
  assert.equal(receipt.dry_run, true);
  assert.equal(receipt.published.length, 1);
  assert.equal(receipt.published[0].plugin_id, 'agistack.agent-runtime');
  assert.equal(receipt.published[0].version, '0.3.14');
  assert.ok(receipt.reused.some((r) => r.plugin_id === 'agistack.bot'));
});
