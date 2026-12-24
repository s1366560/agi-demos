import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { evaluatePublisherGate } from './publisher-gate.mjs';
import { checkDualIndexPublication, verifyDualIndexPublication } from '../check-market-publication.mjs';

const SHA_036 = 'be20cdb893be31779befeb4d0e853ea1cee8e7395c8e7218e013be6df5c5efd5';
const SHA_037 = '2a4eabf7e134401f3ff80898c4f19be7d660079aef7596554a48268c31c0676d';
const SHA_A = '6fcf8036bb1bf7f56a4e4678d275a0682c61d8ba4bc8cdcf8c1eb4df81a278a4';
const SHA_B = '9733edc6ec9b50ca807793079d958c0ca1e5fe4cd58c426b60e8ff2017163a11';

const BASE_POLICY = {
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
  legacy_v1_caps: { 'agistack.bot': '0.3.7' },
  legacy_v1_allowed_versions: { 'agistack.bot': ['0.3.7', '0.3.6'] },
  package_overrides: {
    'agistack.bot@0.3.6': {
      expected_sha256: SHA_036,
      service_contracts: { bot: '^2.0.0' },
      verified_baselines: ['desktop-0.2.0'],
    },
    'agistack.bot@0.3.7': {
      expected_sha256: SHA_037,
      service_contracts: { bot: '^2.0.0' },
      verified_baselines: ['desktop-0.2.0'],
    },
    'agistack.bot@0.4.0': {
      service_contracts: { bot: '^2.1.0' },
      min_host_version: '0.3.0',
      min_client_version: '0.3.0',
    },
  },
};

function makeBotWorkspace(t, { version = '0.4.1', declaredRange = null, includeUsageRoute = true } = {}) {
  const ws = createSyntheticWorkspace(t, { includeCurated: false, botVersion: version });
  const botToml = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const base = fs.readFileSync(botToml, 'utf8');
  const sc = declaredRange ? `\n[compatibility.service_contracts]\nbot = "${declaredRange}"\n` : '\n';
  const grants = includeUsageRoute
    ? '["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]'
    : '["event:request:host.service.bot", "route:register:/status"]';
  const routes = includeUsageRoute
    ? '\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n'
    : '\n[[routes]]\nmethod = "GET"\npath = "/status"\n';
  fs.writeFileSync(botToml, `${base}${sc}[permissions]\nrequired = ${grants}\n${routes}`, 'utf8');
  return ws;
}

function makeV2Index(inv, { botVersions = null } = {}) {
  return {
    schema_version: 2,
    version: 2,
    title: 'Test Market',
    generated_at: '2026-12-24T00:00:00Z',
    host_releases: BASE_POLICY.host_releases,
    packages: inv.officialPlugins.map((p) => {
      if (p.id === 'agistack.bot' && botVersions) {
        return { id: p.id, version: botVersions[0].version, versions: botVersions };
      }
      return {
        id: p.id,
        version: p.version,
        versions: [{
          version: p.version,
          sha256: SHA_A,
          signer_key_id: '59bd41e38fbcfd96a988853575e5a3e8',
          download_url: `https://example.org/${p.id}@${p.version}/${p.id}-${p.version}.agipkg`,
          contracts: {
            schema_version: p.schemaVersion,
            host_api: p.hostApiRange,
            service_contracts: p.serviceContracts,
            service_fingerprints: p.serviceFingerprints,
            required_capabilities: p.requiredCapabilities,
          },
        }],
      };
    }),
  };
}

test('F1: wildcard <id>@* verified_baselines or expected_sha256 fails closed in publisher-gate and checkDualIndexPublication', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false, agentVersion: '0.3.14' });
  const inv = loadWorkspaceInventory(ws.root);
  const v2 = makeV2Index(inv);

  const wcVerifiedPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@*': { verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateWcVerified = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: wcVerifiedPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateWcVerified.status, 'BLOCKED');
  assert.ok(
    gateWcVerified.blockers.some((b) => b.code === 'BLOCK_WILDCARD_VERIFIED_BASELINES'),
    `Expected BLOCK_WILDCARD_VERIFIED_BASELINES, got ${JSON.stringify(gateWcVerified.blockers)}`,
  );

  const wcShaPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@*': { expected_sha256: SHA_A },
    },
  };
  const gateWcSha = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: wcShaPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateWcSha.status, 'BLOCKED');
  assert.ok(
    gateWcSha.blockers.some((b) => b.code === 'BLOCK_WILDCARD_EXPECTED_SHA256'),
    `Expected BLOCK_WILDCARD_EXPECTED_SHA256, got ${JSON.stringify(gateWcSha.blockers)}`,
  );

  // checkDualIndexPublication must also reject wildcard verified_baselines / expected_sha256.
  const v1 = {
    version: 1,
    title: 'Test Market',
    generated_at: v2.generated_at,
    packages: v2.packages.map((p) => ({
      id: p.id,
      version: p.version,
      versions: p.versions.map((v) => ({
        version: v.version,
        sha256: v.sha256,
        signer_key_id: v.signer_key_id,
        download_url: v.download_url,
      })),
    })),
  };
  const dualPolicyWc = {
    schema_version: 1,
    host_releases: BASE_POLICY.host_releases,
    legacy_v1_caps: {},
    legacy_v1_allowed_versions: {},
    legacy_v1_upgrade_notes: {},
    package_overrides: { 'agistack.agent-runtime@*': { verified_baselines: ['desktop-0.2.0'] } },
  };
  assert.throws(
    () => checkDualIndexPublication({ v1, v2, policy: dualPolicyWc }),
    /wildcard.*verified_baselines/i,
  );
});

test('F2: verified_baselines requires exact expected_sha256, unpublished receipts fail pre-publish, and digest mismatch blocks', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false, agentVersion: '0.3.14' });
  const inv = loadWorkspaceInventory(ws.root);
  const v2At0313 = makeV2Index(inv);
  const agentPkg = v2At0313.packages.find((p) => p.id === 'agistack.agent-runtime');
  agentPkg.version = '0.3.13';
  agentPkg.versions[0].version = '0.3.13';
  agentPkg.versions[0].download_url = agentPkg.versions[0].download_url.replaceAll('0.3.14', '0.3.13');

  // W2a: expected_sha256 pre-set on UNPUBLISHED 0.3.14 -> MUST BLOCK before publish!
  const prePinnedUnpub = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@0.3.14': { expected_sha256: SHA_A },
    },
  };
  const gatePrePin = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At0313,
    policy: prePinnedUnpub,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gatePrePin.status, 'BLOCKED');
  assert.ok(
    gatePrePin.blockers.some((b) => b.code === 'BLOCK_UNPUBLISHED_VERIFICATION_RECEIPT'),
    `Expected BLOCK_UNPUBLISHED_VERIFICATION_RECEIPT, got ${JSON.stringify(gatePrePin.blockers)}`,
  );

  // W2b: unpinned verified_baselines without expected_sha256 -> MUST BLOCK!
  const unpinnedPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@0.3.13': { verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateUnpinned = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At0313,
    policy: unpinnedPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateUnpinned.status, 'BLOCKED');
  assert.ok(
    gateUnpinned.blockers.some((b) => b.code === 'BLOCK_UNPINNED_VERIFIED_BASELINES'),
    `Expected BLOCK_UNPINNED_VERIFIED_BASELINES, got ${JSON.stringify(gateUnpinned.blockers)}`,
  );

  // Published 0.3.13 with mismatched expected_sha256 (SHA_B vs published SHA_A) -> MUST BLOCK!
  const mismatchPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@0.3.13': { expected_sha256: SHA_B, verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateMismatch = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At0313,
    policy: mismatchPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateMismatch.status, 'BLOCKED');
  assert.ok(
    gateMismatch.blockers.some((b) => b.code === 'BLOCK_EXPECTED_SHA256_MISMATCH'),
    `Expected BLOCK_EXPECTED_SHA256_MISMATCH, got ${JSON.stringify(gateMismatch.blockers)}`,
  );

  // Published 0.3.13 with EXACT matching expected_sha256 (SHA_A) -> passes receipt check (agent-runtime@0.3.14 compatible bump is READY)!
  const matchedPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      'agistack.agent-runtime@0.3.13': { expected_sha256: SHA_A, verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateMatched = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At0313,
    policy: matchedPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateMatched.status, 'READY', `Expected READY, got ${JSON.stringify(gateMatched.blockers)}`);
});

test('F3 & F5: exact override beats wildcard for service_contracts and manifest-vs-exact conflict fails closed pre-publish', (t) => {
  // W3 (F3): wildcard sets bot=^2.0.0 while exact @0.4.1 sets bot=^2.1.0; manifest omits service_contracts.
  // Exact @0.4.1 MUST win so publisher-gate requires Desktop 0.3.0 (BLOCKED with zero clients, NEVER READY!).
  const wsNoSc = makeBotWorkspace(t, { version: '0.4.1', declaredRange: null, includeUsageRoute: true });
  const invNoSc = loadWorkspaceInventory(wsNoSc.root);
  const fp21 = invNoSc.byId.get('agistack.bot').contractFingerprint;
  const v2At037 = makeV2Index(invNoSc, {
    botVersions: [
      {
        version: '0.3.7',
        sha256: SHA_037,
        signer_key_id: '59bd41e38fbcfd96a988853575e5a3e8',
        download_url: 'https://example.org/agistack.bot@0.3.7/agistack.bot-0.3.7.agipkg',
        contracts: {
          schema_version: '2.1',
          host_api: '^0.2.0',
          service_contracts: { bot: '^2.0.0' },
          service_fingerprints: { bot: fp21 },
          verified_baselines: ['desktop-0.2.0'],
        },
      },
      {
        version: '0.3.6',
        sha256: SHA_036,
        signer_key_id: '59bd41e38fbcfd96a988853575e5a3e8',
        download_url: 'https://example.org/agistack.bot@0.3.6/agistack.bot-0.3.6.agipkg',
        contracts: {
          schema_version: '2.1',
          host_api: '^0.2.0',
          service_contracts: { bot: '^2.0.0' },
          service_fingerprints: { bot: fp21 },
          verified_baselines: ['desktop-0.2.0'],
        },
      },
    ],
  });
  const precPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      ...BASE_POLICY.package_overrides,
      'agistack.bot@*': { service_contracts: { bot: '^2.0.0' } },
      'agistack.bot@0.4.1': { service_contracts: { bot: '^2.1.0' } },
    },
  };
  const gatePrec = evaluatePublisherGate({
    inventory: invNoSc,
    v2Index: v2At037,
    policy: precPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gatePrec.status, 'BLOCKED');
  assert.ok(
    gatePrec.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_NOT_RELEASED'),
    `Expected exact ^2.1.0 to win over wildcard ^2.0.0 and require Client-First, got ${JSON.stringify(gatePrec.blockers)}`,
  );

  // W5 (F5): manifest explicitly declares bot=^2.1.0 while exact @0.4.1 declares bot=^2.0.0 -> BLOCK_CONTRACT_OVERRIDE_CONFLICT!
  const wsConflict = makeBotWorkspace(t, { version: '0.4.1', declaredRange: '^2.1.0', includeUsageRoute: true });
  const invConflict = loadWorkspaceInventory(wsConflict.root);
  const conflictPolicy = {
    ...BASE_POLICY,
    package_overrides: {
      ...BASE_POLICY.package_overrides,
      'agistack.bot@0.4.1': { service_contracts: { bot: '^2.0.0' } },
    },
  };
  const gateConflict = evaluatePublisherGate({
    inventory: invConflict,
    v2Index: v2At037,
    policy: conflictPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateConflict.status, 'BLOCKED');
  assert.ok(
    gateConflict.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CONTRACT_OVERRIDE_CONFLICT'),
    `Expected BLOCK_CONTRACT_OVERRIDE_CONFLICT, got ${JSON.stringify(gateConflict.blockers)}`,
  );
});

test('Two-end parity: real Rust agistack-host index-gen, JS publisher-gate, and verifyDualIndexPublication agree on W1/W2/W3/W5 and immutable revert', (t) => {
  const host = path.resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug', 'agistack-host');
  const stage = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-two-end-parity-'));
  t.after(() => fs.rmSync(stage, { recursive: true, force: true }));
  const cli = (...args) => execFileSync(host, ['plugin', ...args], { cwd: stage, stdio: 'pipe' });
  const sha256Of = (file) => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

  const dist = path.join(stage, 'dist');
  const plugins = path.join(stage, 'plugins');
  const keys = path.join(stage, 'trusted.json');
  fs.mkdirSync(dist, { recursive: true });
  fs.mkdirSync(plugins, { recursive: true });
  cli('keygen', '--out', 'publisher.key');
  fs.writeFileSync(keys, JSON.stringify([fs.readFileSync(path.join(stage, 'publisher.pub'), 'utf8').trim()]));
  fs.writeFileSync(
    path.join(stage, 'sources.yaml'),
    'trusted_keys: trusted.json\nsources:\n  - kind: directory\n    path: dist\n    base_url: https://example.org/releases\n',
  );

  const packBot = (ver, { declaredRange = null, includeUsage = false } = {}) => {
    const dir = path.join(stage, `src-bot-${ver}`);
    fs.mkdirSync(path.join(dir, 'locale'), { recursive: true });
    const sc = declaredRange ? `\n[compatibility.service_contracts]\nbot = "${declaredRange}"\n` : '';
    const grants = includeUsage
      ? '["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]'
      : '["event:request:host.service.bot", "route:register:/status"]';
    const routes = includeUsage
      ? '\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n'
      : '\n[[routes]]\nmethod = "GET"\npath = "/status"\n';
    fs.writeFileSync(path.join(dir, 'agistack-plugin.toml'), [
      'schema_version = "2.1"',
      'id = "agistack.bot"',
      'name = "Bot"',
      `version = "${ver}"`,
      `description = "Bot ${ver}"`,
      'category = "automation"',
      '',
      '[compatibility]',
      'host_api = "^0.2.0"',
      'platforms = ["*"]',
      sc,
      '[runtime]',
      'kind = "declarative"',
      '',
      '[permissions]',
      `required = ${grants}`,
      routes,
    ].join('\n'));
    fs.writeFileSync(path.join(dir, 'locale/en.json'), JSON.stringify({ meta: { title: 'Bot', description: `Bot ${ver}` }, ui: {} }));
    fs.writeFileSync(path.join(dir, 'locale/zh-CN.json'), JSON.stringify({ meta: { title: 'Bot 助手', description: `Bot ${ver}` }, ui: {} }));
    cli('pack', dir, '--out-dir', dist);
    const pkg = path.join(dist, `agistack.bot-${ver}.agipkg`);
    cli('sign', pkg, '--key', 'publisher.key');
    return { dir, pkg, sha256: sha256Of(pkg) };
  };

  const b036 = packBot('0.3.6', { declaredRange: null, includeUsage: false });
  const b037 = packBot('0.3.7', { declaredRange: null, includeUsage: false });
  const b040 = packBot('0.4.0', { declaredRange: null, includeUsage: true });
  const b042 = packBot('0.4.2', { declaredRange: '^2.0.0', includeUsage: false });
  fs.mkdirSync(path.join(plugins, 'agistack.bot'), { recursive: true });
  fs.copyFileSync(path.join(b042.dir, 'agistack-plugin.toml'), path.join(plugins, 'agistack.bot/agistack-plugin.toml'));

  const runRustIndexGen = (policyObj, tag) => {
    const pPath = path.join(stage, `policy-${tag}.json`);
    const v1Out = path.join(stage, `site-${tag}/index.json`);
    const v2Out = path.join(stage, `site-${tag}/v2/index.json`);
    fs.writeFileSync(pPath, JSON.stringify(policyObj, null, 2));
    cli('index-gen', '--input', 'sources.yaml', '--output', v1Out, '--v2-output', v2Out, '--compat-policy', pPath, '--sign-key', 'publisher.key');
    return { pPath, v1Out, v2Out, v2: JSON.parse(fs.readFileSync(v2Out, 'utf8')) };
  };

  const baseTwoEndPolicy = {
    schema_version: 1,
    host_releases: BASE_POLICY.host_releases,
    legacy_v1_caps: { 'agistack.bot': '0.3.7' },
    legacy_v1_allowed_versions: { 'agistack.bot': ['0.3.7', '0.3.6'] },
    legacy_v1_upgrade_notes: { 'agistack.bot': { en: 'Update AGI Stack Desktop to install Bot 0.4.0+.' } },
    package_overrides: {
      'agistack.bot@0.3.6': { expected_sha256: b036.sha256, service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0'] },
      'agistack.bot@0.3.7': { expected_sha256: b037.sha256, service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0'] },
      'agistack.bot@0.4.0': { service_contracts: { bot: '^2.1.0' }, min_host_version: '0.3.0', min_client_version: '0.3.0' },
      'agistack.bot@0.4.2': { min_host_version: '0.3.0', min_client_version: '0.3.0' },
    },
  };

  // Positive Step 1: 0.4.2 published under min_host/client=0.3.0 -> Rust index-gen & verifyDualIndexPublication PASS.
  const step1 = runRustIndexGen(baseTwoEndPolicy, 'step1');
  verifyDualIndexPublication({ host, index: step1.v1Out, v2Index: step1.v2Out, policy: step1.pPath, keys, plugins });

  // Positive Step 2: 0.4.2 digest-pinned with real b042.sha256 + verified_baselines=["desktop-0.2.0"] -> ALL THREE GATES PASS!
  const step2Policy = structuredClone(baseTwoEndPolicy);
  step2Policy.package_overrides['agistack.bot@0.4.2'] = { expected_sha256: b042.sha256, verified_baselines: ['desktop-0.2.0'] };
  const step2 = runRustIndexGen(step2Policy, 'step2');
  verifyDualIndexPublication({ host, index: step2.v1Out, v2Index: step2.v2Out, policy: step2.pPath, keys, plugins });
  const ws042 = makeBotWorkspace(t, { version: '0.4.2', declaredRange: '^2.0.0', includeUsageRoute: false });
  const inv042 = loadWorkspaceInventory(ws042.root);
  const v2Step1ForJs = makeV2Index(inv042, { botVersions: step1.v2.packages[0].versions });
  const gateStep2 = evaluatePublisherGate({
    inventory: inv042,
    v2Index: v2Step1ForJs,
    policy: step2Policy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateStep2.status, 'READY', `Expected Step 2 READY, got ${JSON.stringify(gateStep2.blockers)}`);

  // Parity W1 (wildcard verified_baselines): Rust index-gen MUST reject!
  const w1Policy = structuredClone(baseTwoEndPolicy);
  w1Policy.package_overrides['agistack.bot@*'] = { verified_baselines: ['desktop-0.2.0'] };
  assert.throws(() => runRustIndexGen(w1Policy, 'w1'), /wildcard.*verified_baselines/i);

  // Parity W2 (unpinned verified_baselines & sha256 mismatch): Rust index-gen MUST reject!
  const w2Unpinned = structuredClone(baseTwoEndPolicy);
  w2Unpinned.package_overrides['agistack.bot@0.4.2'] = { verified_baselines: ['desktop-0.2.0'] };
  assert.throws(() => runRustIndexGen(w2Unpinned, 'w2-unpinned'), /expected_sha256/i);
  const w2Mismatch = structuredClone(baseTwoEndPolicy);
  w2Mismatch.package_overrides['agistack.bot@0.4.2'] = { expected_sha256: 'f'.repeat(64), verified_baselines: ['desktop-0.2.0'] };
  assert.throws(() => runRustIndexGen(w2Mismatch, 'w2-mismatch'), /sha256 mismatch/i);

  // Parity W3 (exact beats wildcard on service_contracts): wildcard sets ^2.0.0, exact 0.4.0 sets ^2.1.0 -> 0.4.0 MUST emit ^2.1.0!
  const w3Policy = structuredClone(baseTwoEndPolicy);
  w3Policy.package_overrides['agistack.bot@*'] = { service_contracts: { bot: '^2.0.0' } };
  const w3 = runRustIndexGen(w3Policy, 'w3');
  const v2Bot040 = w3.v2.packages[0].versions.find((v) => v.version === '0.4.0');
  assert.equal(v2Bot040.contracts.service_contracts.bot, '^2.1.0');
  verifyDualIndexPublication({ host, index: w3.v1Out, v2Index: w3.v2Out, policy: w3.pPath, keys, plugins });

  // Parity W5 (manifest vs exact service_contracts conflict): 0.4.2 manifest says ^2.0.0, exact override says ^2.1.0 -> Rust MUST reject!
  const w5Policy = structuredClone(baseTwoEndPolicy);
  w5Policy.package_overrides['agistack.bot@0.4.2'] = { service_contracts: { bot: '^2.1.0' }, min_host_version: '0.3.0', min_client_version: '0.3.0' };
  assert.throws(() => runRustIndexGen(w5Policy, 'w5'), /conflict/i);

  // Adversarial check 1: mutating published 0.4.0 override from ^2.1.0 to ^2.0.0 with b040.sha256 MUST fail closed
  // against both historical 0.3.7 continuity (BLOCK_UNDECLARED_CONTRACT_CHANGE) and self-immutability (BLOCK_UNVERIFIED_CONTRACT_RELAXATION).
  const ws040 = makeBotWorkspace(t, { version: '0.4.0', declaredRange: null, includeUsageRoute: true });
  const inv040 = loadWorkspaceInventory(ws040.root);
  const adv040Policy = structuredClone(baseTwoEndPolicy);
  adv040Policy.package_overrides['agistack.bot@0.4.0'] = {
    expected_sha256: b040.sha256,
    service_contracts: { bot: '^2.0.0' },
    verified_baselines: ['desktop-0.2.0'],
  };
  const gateAdv040 = evaluatePublisherGate({
    inventory: inv040,
    v2Index: v2Step1ForJs,
    policy: adv040Policy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateAdv040.status, 'BLOCKED');
  assert.ok(
    gateAdv040.blockers.some((b) => b.plugin_id === 'agistack.bot' && (
      b.code === 'BLOCK_UNDECLARED_CONTRACT_CHANGE' || b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION'
    )),
    `Expected continuity/immutability blocker on mutating published 0.4.0, got ${JSON.stringify(gateAdv040.blockers)}`,
  );

  // Adversarial check 2: even if 0.4.0 were the only published version (no 0.3.7 predecessor), self-immutability still blocks!
  const v2Only040 = makeV2Index(inv040, {
    botVersions: [step1.v2.packages[0].versions.find((v) => v.version === '0.4.0')],
  });
  const advOnly040Policy = {
    schema_version: 1,
    host_releases: BASE_POLICY.host_releases,
    legacy_v1_caps: {},
    legacy_v1_allowed_versions: {},
    legacy_v1_upgrade_notes: {},
    package_overrides: {
      'agistack.bot@0.4.0': {
        expected_sha256: b040.sha256,
        service_contracts: { bot: '^2.0.0' },
        verified_baselines: ['desktop-0.2.0'],
      },
    },
  };
  const gateAdvOnly040 = evaluatePublisherGate({
    inventory: inv040,
    v2Index: v2Only040,
    policy: advOnly040Policy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateAdvOnly040.status, 'BLOCKED');
  assert.ok(
    gateAdvOnly040.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION'),
    `Expected BLOCK_UNVERIFIED_CONTRACT_RELAXATION via self-immutability, got ${JSON.stringify(gateAdvOnly040.blockers)}`,
  );
});
