import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import {
  checkDualIndexPublication,
  checkSigningKeys,
  checkVersions,
  loadCompatibilityPolicy,
  officialPlugins,
  verifyDualIndexPublication,
  verifyPreviewPublication,
  verifyPublication,
} from '../check-market-publication.mjs';
import { candidates } from '../../tests/e2e/lib/public_upgrade_catalog.mjs';

test('public upgrades cover both cloud plugins and retain all prior targets', () => {
  const { sources, targets, cloud } = candidates();
  assert.equal(targets.length, 20);
  assert.deepEqual(cloud.map(row => row.id).sort(), ['agistack.cloud-edge', 'agistack.cloud-sandbox']);
  assert.equal(sources.length, targets.length + cloud.length + 2);
});

test('main publishing needs both keys before any release and read-only checks need neither', () => {
  assert.doesNotThrow(() => checkSigningKeys({ PUBLISH: 'false' }));
  assert.throws(() => checkSigningKeys({}), /PUBLISH/);
  assert.throws(() => checkSigningKeys({ PUBLISH: 'true', HAS_INDEX_KEY: 'true' }), /PLUGIN_SIGNING_KEY_B64/);
  assert.throws(() => checkSigningKeys({ PUBLISH: 'true', HAS_PACKAGE_KEY: 'true' }), /MARKET_SIGNING_KEY_B64/);
  assert.doesNotThrow(() => checkSigningKeys({ PUBLISH: 'true', HAS_PACKAGE_KEY: 'true', HAS_INDEX_KEY: 'true' }));
});

test('all current official manifests require an unambiguous signed download at the current version', () => {
  const releases = officialPlugins(resolve('plugins'));
  assert.ok(releases.some(({ id }) => id === 'agistack.agent-runtime'));
  const packages = releases.map(({ id, version }) => ({
    id, version, versions: [{ version, signer_key_id: 'a'.repeat(32), sha256: 'b'.repeat(64),
      download_url: `https://example.org/${id}-${version}.agipkg` }],
  }));
  checkVersions({ packages }, releases);
  const [first, ...others] = packages;
  for (const broken of [[], [first, first], [{ ...first, version: '0.0.0' }],
    [{ ...first, versions: [] }], [{ ...first, versions: [{ ...first.versions[0], signer_key_id: '' }] }],
    [{ ...first, versions: [{ ...first.versions[0], download_url: 'https://example.org/old.agipkg' }] }]]) {
    assert.throws(() => checkVersions({ packages: [...others, ...broken] }, releases),
      err => err.message.includes(first.id));
  }
});

test('real CLI rejects unsigned, tampered and stale indexes before Pages upload', (t) => {
  const stage = mkdtempSync(join(tmpdir(), 'market-publication-'));
  t.after(() => rmSync(stage, { recursive: true, force: true }));
  const host = resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug', 'agistack-host');
  const cli = (...args) => execFileSync(host, ['plugin', ...args], { cwd: stage, stdio: 'pipe' });
  const plugins = join(stage, 'plugins');
  const keys = join(stage, 'trusted.json');
  const index = join(stage, 'index.json');
  const options = { host, plugins, keys, index };
  mkdirSync(plugins);
  cli('init', 'plugins/agistack.probe', '--template', 'declarative');
  cli('keygen', '--out', 'publisher.key');
  writeFileSync(keys, JSON.stringify([readFileSync(join(stage, 'publisher.pub'), 'utf8').trim()]));
  cli('pack', 'plugins/agistack.probe', '--out-dir', 'dist');
  const [file] = readdirSync(join(stage, 'dist')).filter(name => name.endsWith('.agipkg'));
  cli('sign', join('dist', file), '--key', 'publisher.key');
  writeFileSync(join(stage, 'sources.yaml'), 'trusted_keys: trusted.json\nsources:\n  - kind: directory\n    path: dist\n    base_url: https://example.org/releases\n');
  const generate = (...flags) => cli('index-gen', '--input', 'sources.yaml', '--output', index, ...flags);
  generate();
  assert.throws(() => verifyPublication(options), /signature|trusted/);
  generate('--sign-key', 'publisher.key');
  verifyPublication(options);
  const untrusted = join(stage, 'empty.json');
  writeFileSync(untrusted, '[]');
  assert.throws(() => verifyPublication({ ...options, keys: untrusted }), /trusted/);
  const valid = readFileSync(index);
  writeFileSync(index, valid + '\n');
  assert.throws(() => verifyPublication(options), /signature/);
  writeFileSync(index, valid);
  const manifest = join(plugins, 'agistack.probe', 'agistack-plugin.toml');
  writeFileSync(manifest, readFileSync(manifest, 'utf8').replace(/^version = .*$/m, 'version = "9.9.9"'));
  assert.throws(() => verifyPublication(options), /agistack.probe@9.9.9/);
});

test('policy-aware dual-index gate verifies capped Legacy v1, complete v2, atomic parity, and fails closed', (t) => {
  const stage = mkdtempSync(join(tmpdir(), 'market-dual-pub-'));
  t.after(() => rmSync(stage, { recursive: true, force: true }));
  const host = resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug', 'agistack-host');
  const repoPolicyPath = resolve('market/host-compatibility.json');
  const cli = (...args) => execFileSync(host, ['plugin', ...args], { cwd: stage, stdio: 'pipe' });

  const plugins = join(stage, 'plugins');
  const dist = join(stage, 'dist');
  const keys = join(stage, 'trusted.json');
  const v1Index = join(stage, 'site/index.json');
  const v2Index = join(stage, 'site/v2/index.json');
  mkdirSync(plugins, { recursive: true });
  mkdirSync(dist, { recursive: true });

  cli('keygen', '--out', 'publisher.key');
  writeFileSync(keys, JSON.stringify([readFileSync(join(stage, 'publisher.pub'), 'utf8').trim()]));

  // Pack synthetic agistack.bot@0.3.5, 0.3.6, 0.3.7, 0.4.0 plus an uncapped official plugin.
  for (const ver of ['0.3.5', '0.3.6', '0.3.7', '0.4.0']) {
    const dir = join(stage, `src-bot-${ver}`);
    mkdirSync(join(dir, 'locale'), { recursive: true });
    writeFileSync(join(dir, 'agistack-plugin.toml'), [
      'schema_version = "2.1"',
      'id = "agistack.bot"',
      'name = "Bot"',
      `version = "${ver}"`,
      `description = "Manage Bot conversations (${ver})."`,
      'category = "automation"',
      '',
      '[compatibility]',
      'host_api = "^0.2.0"',
      'platforms = ["*"]',
      '',
      '[runtime]',
      'kind = "declarative"',
    ].join('\n'));
    writeFileSync(join(dir, 'locale/en.json'), JSON.stringify({
      meta: { title: 'Bot', description: `Manage Bot conversations (${ver}).` },
      ui: {},
    }));
    writeFileSync(join(dir, 'locale/zh-CN.json'), JSON.stringify({
      meta: { title: 'Bot 助手', description: `管理 Bot 对话（${ver}）。` },
      ui: {},
    }));
    cli('pack', dir, '--out-dir', dist);
    cli('sign', join(dist, `agistack.bot-${ver}.agipkg`), '--key', 'publisher.key');
  }

  // Workspace plugins dir holds latest versions: agistack.bot@0.4.0 and agistack.probe@0.1.0.
  mkdirSync(join(plugins, 'agistack.bot'), { recursive: true });
  writeFileSync(join(plugins, 'agistack.bot/agistack-plugin.toml'), readFileSync(join(stage, 'src-bot-0.4.0/agistack-plugin.toml')));
  cli('init', 'plugins/agistack.probe', '--template', 'declarative');
  cli('pack', 'plugins/agistack.probe', '--out-dir', dist);
  cli('sign', join(dist, 'agistack.probe-0.1.0.agipkg'), '--key', 'publisher.key');

  writeFileSync(
    join(stage, 'sources.yaml'),
    'trusted_keys: trusted.json\nsources:\n  - kind: directory\n    path: dist\n    base_url: https://example.org/releases\n',
  );

  // Checked-in repo policy pins official immutable 0.3.6/0.3.7 SHA-256s, so synthetic rebuilt archives MUST fail closed!
  assert.throws(
    () => cli('index-gen', '--input', 'sources.yaml', '--output', v1Index, '--v2-output', v2Index, '--compat-policy', repoPolicyPath),
    /sha256 mismatch/i,
  );

  // Stage synthetic policy pinning the synthetic packed 0.3.6/0.3.7 archive digests.
  const sha256Of = (file) => createHash('sha256').update(readFileSync(file)).digest('hex');
  const stagePolicyObj = JSON.parse(readFileSync(repoPolicyPath, 'utf8'));
  stagePolicyObj.package_overrides['agistack.bot@0.3.6'].expected_sha256 = sha256Of(join(dist, 'agistack.bot-0.3.6.agipkg'));
  stagePolicyObj.package_overrides['agistack.bot@0.3.7'].expected_sha256 = sha256Of(join(dist, 'agistack.bot-0.3.7.agipkg'));
  const policyPath = join(stage, 'host-compatibility.json');
  writeFileSync(policyPath, JSON.stringify(stagePolicyObj, null, 2));
  const policy = loadCompatibilityPolicy(policyPath);

  // Unsigned preview generation passes verifyPreviewPublication but fails signed verifyDualIndexPublication.
  cli('index-gen', '--input', 'sources.yaml', '--output', v1Index, '--v2-output', v2Index, '--compat-policy', policyPath);
  const dualOpts = { host, index: v1Index, v2Index, policy: policyPath, keys, plugins };
  verifyPreviewPublication(dualOpts);
  assert.throws(() => verifyDualIndexPublication(dualOpts), /signature|trusted/);

  // Signed dual-index generation passes both verifyDualIndexPublication and verifyPublication.
  cli(
    'index-gen', '--input', 'sources.yaml',
    '--output', v1Index, '--v2-output', v2Index,
    '--compat-policy', policyPath, '--sign-key', 'publisher.key',
  );
  verifyDualIndexPublication(dualOpts);
  verifyPublication(dualOpts);

  const v1 = JSON.parse(readFileSync(v1Index, 'utf8'));
  const v2 = JSON.parse(readFileSync(v2Index, 'utf8'));
  const releases = officialPlugins(plugins);
  assert.equal(v1.generated_at, v2.generated_at);
  assert.equal(v1.packages.find(p => p.id === 'agistack.bot').version, '0.3.7');
  assert.deepEqual(v1.packages.find(p => p.id === 'agistack.bot').versions.map(v => v.version), ['0.3.7', '0.3.6']);
  assert.equal(v2.packages.find(p => p.id === 'agistack.bot').version, '0.4.0');
  assert.deepEqual(v2.packages.find(p => p.id === 'agistack.bot').versions.map(v => v.version), ['0.4.0', '0.3.7', '0.3.6', '0.3.5']);

  // Negative 1: Legacy v1 leaking 0.4.0 in versions[] must fail closed.
  const v1Leak040 = structuredClone(v1);
  const botV2040 = v2.packages.find(p => p.id === 'agistack.bot').versions.find(v => v.version === '0.4.0');
  v1Leak040.packages.find(p => p.id === 'agistack.bot').versions.unshift(structuredClone(botV2040));
  assert.throws(() => checkDualIndexPublication({ v1: v1Leak040, v2, policy, releases }), /agistack\.bot/);

  // Negative 2: Legacy v1 leaking unverified 0.3.5 must fail closed.
  const v1Leak035 = structuredClone(v1);
  const botV2035 = v2.packages.find(p => p.id === 'agistack.bot').versions.find(v => v.version === '0.3.5');
  v1Leak035.packages.find(p => p.id === 'agistack.bot').versions.push(structuredClone(botV2035));
  assert.throws(() => checkDualIndexPublication({ v1: v1Leak035, v2, policy, releases }), /allowlist|agistack\.bot/i);

  // Negative 3: Legacy v1 missing upgrade note must fail closed.
  const v1NoNote = structuredClone(v1);
  v1NoNote.packages.find(p => p.id === 'agistack.bot').description = 'Plain description without note';
  assert.throws(() => checkDualIndexPublication({ v1: v1NoNote, v2, policy, releases }), /upgrade note/i);

  // Negative 4: v2 accidentally containing Legacy v1 upgrade note must fail closed.
  const v2Polluted = structuredClone(v2);
  v2Polluted.packages.find(p => p.id === 'agistack.bot').description += ` ${policy.legacy_v1_upgrade_notes['agistack.bot'].en}`;
  assert.throws(() => checkDualIndexPublication({ v1, v2: v2Polluted, policy, releases }), /legacy v1 upgrade note/i);

  // Negative 5: Atomic generated_at skew between v1 and v2 must fail closed.
  const v2Skew = structuredClone(v2);
  v2Skew.generated_at = '2099-01-01T00:00:00Z';
  assert.throws(() => checkDualIndexPublication({ v1, v2: v2Skew, policy, releases }), /generated_at/);

  // Negative 6: Smuggling an unreleased 0.4.0 client into v2.host_releases must fail closed.
  const v2FakeClient = structuredClone(v2);
  v2FakeClient.host_releases.push({ ...v2.host_releases[0], id: 'desktop-0.4.0', host_version: '0.4.0', client_version: '0.4.0' });
  assert.throws(() => checkDualIndexPublication({ v1, v2: v2FakeClient, policy, releases }), /host_releases/);

  // Negative 6b: Disguising a beta client version as channel="stable" in policy/v2 must fail closed.
  const betaPolicy = structuredClone(policy);
  betaPolicy.host_releases.push({
    ...policy.host_releases[0],
    id: 'desktop-0.3.0-beta.1',
    host_version: '0.3.0-beta.1',
    client_version: '0.3.0-beta.1',
    channel: 'stable',
  });
  const v2BetaAsStable = structuredClone(v2);
  v2BetaAsStable.host_releases = structuredClone(betaPolicy.host_releases);
  assert.throws(
    () => checkDualIndexPublication({ v1, v2: v2BetaAsStable, policy: betaPolicy, releases }),
    /prerelease|stable/i,
  );

  // Negative 6c: Uncapped Legacy v1 package matching desktop-0.2.0 host_api (^0.2.0) while requiring
  // activation:on_tool (unsupported by desktop-0.2.0) must fail closed; explicit host_api >=9.0.0
  // preview packages (already rejected natively by 0.2.0 CompatibilityStore) remain allowed.
  const v1OnToolLeak = structuredClone(v1);
  const v2OnToolLeak = structuredClone(v2);
  const probeV1 = v1OnToolLeak.packages.find(p => p.id === 'agistack.probe');
  const probeV2 = v2OnToolLeak.packages.find(p => p.id === 'agistack.probe');
  probeV1.versions[0].contracts = { schema_version: '2.2', host_api: '^0.2.0', required_capabilities: ['activation:on_tool'] };
  probeV2.versions[0].contracts = { schema_version: '2.2', host_api: '^0.2.0', required_capabilities: ['activation:on_tool'] };
  assert.throws(
    () => checkDualIndexPublication({ v1: v1OnToolLeak, v2: v2OnToolLeak, policy, releases }),
    /activation:on_tool|desktop-0\.2\.0|Legacy v1/i,
  );
  probeV1.versions[0].contracts = { schema_version: '2.0', host_api: '>=9.0.0' };
  probeV2.versions[0].contracts = { schema_version: '2.0', host_api: '>=9.0.0' };
  assert.doesNotThrow(() => checkDualIndexPublication({ v1: v1OnToolLeak, v2: v2OnToolLeak, policy, releases }));

  // Negative 7: Missing v2 contract metadata on agistack.bot@0.4.0 must fail closed.
  const v2NoContracts = structuredClone(v2);
  delete v2NoContracts.packages.find(p => p.id === 'agistack.bot').versions.find(v => v.version === '0.4.0').contracts;
  assert.throws(() => checkDualIndexPublication({ v1, v2: v2NoContracts, policy, releases }), /contracts/i);

  // Negative 7b: Newer v2 version silently dropping inherited service_contracts or min_client/host version must fail closed.
  const releases041 = releases.map(r => (r.id === 'agistack.bot' ? { ...r, version: '0.4.1' } : r));
  const v2DroppedSc = structuredClone(v2);
  const botPkgDropped = v2DroppedSc.packages.find(p => p.id === 'agistack.bot');
  const bot040Asset = botPkgDropped.versions.find(v => v.version === '0.4.0');
  const bot041Dropped = structuredClone(bot040Asset);
  bot041Dropped.version = '0.4.1';
  bot041Dropped.download_url = bot040Asset.download_url.replaceAll('0.4.0', '0.4.1');
  bot041Dropped.contracts = {
    schema_version: bot040Asset.contracts.schema_version,
    host_api: bot040Asset.contracts.host_api,
    service_fingerprints: bot040Asset.contracts.service_fingerprints,
    service_contracts: {},
  };
  botPkgDropped.version = '0.4.1';
  botPkgDropped.versions.unshift(bot041Dropped);
  assert.throws(
    () => checkDualIndexPublication({ v1, v2: v2DroppedSc, policy, releases: releases041 }),
    /dropped.*service_contracts|continuity/i,
  );

  // Dropping explicit min versions on an unregistered future contract (^2.9.0) leaves min_host/min_client missing -> fail closed.
  const v2DroppedMin = structuredClone(v2);
  const botPkgDroppedMin = v2DroppedMin.packages.find(p => p.id === 'agistack.bot');
  const bot041DroppedMin = structuredClone(botPkgDroppedMin.versions.find(v => v.version === '0.4.0'));
  bot041DroppedMin.version = '0.4.1';
  bot041DroppedMin.download_url = bot041DroppedMin.download_url.replaceAll('0.4.0', '0.4.1');
  bot041DroppedMin.contracts.service_contracts = { bot: '^2.9.0' };
  delete bot041DroppedMin.contracts.min_host_version;
  delete bot041DroppedMin.contracts.min_client_version;
  botPkgDroppedMin.version = '0.4.1';
  botPkgDroppedMin.versions.unshift(bot041DroppedMin);
  assert.throws(
    () => checkDualIndexPublication({ v1, v2: v2DroppedMin, policy, releases: releases041 }),
    /min_host_version|min_client_version|continuity/i,
  );

  // Lowering min_host_version/min_client_version below inherited 0.3.0 without a digest-pinned verified_baselines receipt -> fail closed.
  const v2LoweredMin = structuredClone(v2);
  const botPkgLoweredMin = v2LoweredMin.packages.find(p => p.id === 'agistack.bot');
  const bot041LoweredMin = structuredClone(botPkgLoweredMin.versions.find(v => v.version === '0.4.0'));
  bot041LoweredMin.version = '0.4.1';
  bot041LoweredMin.download_url = bot041LoweredMin.download_url.replaceAll('0.4.0', '0.4.1');
  bot041LoweredMin.contracts.min_host_version = '0.2.0';
  bot041LoweredMin.contracts.min_client_version = '0.2.0';
  botPkgLoweredMin.version = '0.4.1';
  botPkgLoweredMin.versions.unshift(bot041LoweredMin);
  assert.throws(
    () => checkDualIndexPublication({ v1, v2: v2LoweredMin, policy, releases: releases041 }),
    /lowered.*min_host_version|min_client_version|continuity/i,
  );

  // Negative 7c: Tampered v2 verified_baselines (unapproved baseline or unpinned receipt) must fail closed.
  const v2ExtraBaseline = structuredClone(v2);
  v2ExtraBaseline.packages.find(p => p.id === 'agistack.probe').versions[0].contracts.verified_baselines = ['desktop-0.2.0'];
  assert.throws(
    () => checkDualIndexPublication({ v1, v2: v2ExtraBaseline, policy, releases }),
    /digest-pinned exact policy override/i,
  );

  // Negative 8: Tampering v2 signature must fail closed before Pages upload.
  const validV2 = readFileSync(v2Index);
  writeFileSync(v2Index, `${validV2}\n`);
  assert.throws(() => verifyDualIndexPublication(dualOpts), /signature/);
  writeFileSync(v2Index, validV2);

  // Negative 9: Mismatched signer key_id between v1.sig and v2.sig must fail closed.
  cli('keygen', '--out', 'other.key');
  const bothKeys = [
    readFileSync(join(stage, 'publisher.pub'), 'utf8').trim(),
    readFileSync(join(stage, 'other.pub'), 'utf8').trim(),
  ];
  writeFileSync(keys, JSON.stringify(bothKeys));
  const v2SigPath = `${v2Index}.sig`;
  const origV2Sig = readFileSync(v2SigPath, 'utf8');
  const v2Alt = join(stage, 'alt-v2/index.json');
  cli('index-gen', '--input', 'sources.yaml', '--output', join(stage, 'alt-v1/index.json'), '--v2-output', v2Alt, '--compat-policy', policyPath, '--sign-key', 'other.key');
  const altSig = JSON.parse(readFileSync(`${v2Alt}.sig`, 'utf8'));
  const validSigObj = JSON.parse(origV2Sig);
  assert.notEqual(altSig.key_id, validSigObj.key_id);
  writeFileSync(v2Index, readFileSync(v2Alt));
  writeFileSync(v2SigPath, readFileSync(`${v2Alt}.sig`));
  assert.throws(() => verifyDualIndexPublication(dualOpts), /Dual-index signer mismatch/);
});
