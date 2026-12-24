// TDD tests for C4 real publisher gate, independent audit fixes (2 P2 + 1 P3),
// manifest schema/runtime feature compatibility (#276 plugin-tools@0.2.8 on_tool),
// and desktop-0.3.0 baseline rollback coverage audit.
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import {
  UNIFIED_MANIFEST_NAMES,
  computeEd25519KeyId,
  extractRawPublicKeyFromPkcs8,
  signPayloadEd25519,
} from '../desktop-update-manifest.mjs';
import { detectChanges } from './change-detector.mjs';
import { loadChangesets } from './changesets.mjs';
import { runCli } from './cli.mjs';
import { DESKTOP_REQUIRED_PLATFORMS, verifyClientReleaseReadiness } from './client-readiness.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import {
  DEFAULT_DESKTOP_RELEASE_REPO,
  auditBaselineRollbackCoverage,
  evaluatePublisherGate,
  fetchGithubDesktopReleases,
  parseDesktopReleaseTag,
} from './publisher-gate.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { buildReleasePlan } from './version-planner.mjs';

function makeSignedDesktopRelease({
  version = '0.3.0',
  channel = 'stable',
  prerelease = false,
  hostApi = '0.2.0',
  maxSchemaVersion = '2.2',
  capabilities = ['execution:process'],
  serviceContracts = { bot: ['2.0.0', '2.1.0'] },
} = {}) {
  const pkcs8Der = crypto.generateKeyPairSync('ed25519').privateKey.export({ format: 'der', type: 'pkcs8' });
  const rawPub = extractRawPublicKeyFromPkcs8(pkcs8Der);
  const keyId = computeEd25519KeyId(rawPub);
  const trustedKeys = {
    [keyId]: { public_key_ed25519: rawPub.toString('base64'), label: 'official-desktop' },
  };
  const filesByManifest = {
    'latest-mac.yml': [`AGI-Stack-${version}-mac-arm64.zip`, `AGI-Stack-${version}-mac-x64.zip`],
    'latest.yml': [`AGI-Stack-Setup-${version}-x64.exe`],
    'latest-arm64.yml': [`AGI-Stack-Setup-${version}-arm64.exe`],
    'latest-linux.yml': [`AGI-Stack-${version}-linux-x64.AppImage`],
    'latest-linux-arm64.yml': [`AGI-Stack-${version}-linux-arm64.AppImage`],
  };
  const assets = {};
  const assetNames = [];
  const sumLines = [];
  for (const name of UNIFIED_MANIFEST_NAMES) {
    const files = filesByManifest[name];
    const filesYaml = files.map((u) => `  - url: ${u}\n    sha512: abc123==`).join('\n');
    const yaml = `version: ${version}\nfiles:\n${filesYaml}\n`;
    assets[name] = yaml;
    assets[`${name}.sig`] = signPayloadEd25519(Buffer.from(yaml, 'utf8'), pkcs8Der, '2026-12-24T04:00:00Z');
    for (const installer of files) {
      assetNames.push(installer);
      sumLines.push(`${'a'.repeat(64)}  ${installer}`);
    }
  }
  assets['SHA256SUMS.txt'] = `${sumLines.join('\n')}\n`;
  const hostContractsRaw = JSON.stringify({
    host_version: version,
    client_version: version,
    channel,
    host_api: hostApi,
    max_schema_version: maxSchemaVersion,
    capabilities,
    service_contracts: Object.fromEntries(
      Object.entries(serviceContracts).map(([svc, versions]) => [
        svc,
        versions.map((v) => ({ service: svc, contract_version: v, parallel: true })),
      ]),
    ),
  });
  assets['host-contracts.json'] = hostContractsRaw;
  assets['host-contracts.json.sig'] = signPayloadEd25519(
    Buffer.from(hostContractsRaw, 'utf8'),
    pkcs8Der,
    '2026-12-24T04:00:00Z',
  );
  return {
    trustedKeys,
    release: {
      source: 'github_release',
      tag: `v${version}`,
      version,
      channel,
      prerelease,
      draft: false,
      platforms: [...DESKTOP_REQUIRED_PLATFORMS],
      asset_names: assetNames,
      assets,
    },
  };
}

const DESKTOP_020_POLICY = {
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
  legacy_v1_upgrade_notes: {},
  package_overrides: {
    'agistack.bot@0.3.6': {
      service_contracts: { bot: '^2.0.0' },
      verified_baselines: ['desktop-0.2.0'],
    },
    'agistack.bot@0.3.7': {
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

test('P2-1: passing clientReleases or --client-releases never silently skips contract audit', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const botManifestPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const botBaseRaw = fs.readFileSync(botManifestPath, 'utf8');
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n`,
    'utf8',
  );
  const inv0 = loadWorkspaceInventory(ws.root);
  const baseline = ws.buildBaseline({
    'agistack.bot': {
      contract_fingerprint: inv0.byId.get('agistack.bot').contractFingerprint,
      service_contracts: { bot: '^2.0.0' },
    },
  });

  // Case A: Undeclared breaking contract change + clientReleases WITHOUT enforceContractAudit -> MUST BLOCK!
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Add usage route',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', serviceContracts: { bot: ['2.0.0'] } });
  const invA = loadWorkspaceInventory(ws.root);
  const graphA = resolvePluginGraph(ws.root, invA);
  const csA = loadChangesets(ws.root);
  const detA = detectChanges({ inventory: invA, graph: graphA, baseline, changesets: csA });
  const planA = buildReleasePlan({
    inventory: invA,
    graph: graphA,
    baseline,
    changesets: csA,
    detections: detA,
    mode: 'plan',
    // Deliberately omit enforceContractAudit: true!
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  assert.equal(planA.status, 'BLOCKED');
  assert.ok(planA.blockers.some((b) => b.code === 'BLOCK_UNDECLARED_CONTRACT_CHANGE'));

  // Case B: Declared ^2.1.0 + CLI --client-releases WITHOUT --enforce-contract-audit -> MUST DEFER!
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  const baselinePath = path.join(ws.root, 'baseline.json');
  const releasesPath = path.join(ws.root, 'client-releases.json');
  const keysPath = path.join(ws.root, 'trusted-client-keys.json');
  fs.writeFileSync(baselinePath, JSON.stringify(baseline, null, 2));
  fs.writeFileSync(releasesPath, JSON.stringify([oldClient.release], null, 2));
  fs.writeFileSync(keysPath, JSON.stringify(oldClient.trustedKeys, null, 2));

  let stdout = '';
  const origWrite = process.stdout.write.bind(process.stdout);
  process.stdout.write = (chunk) => {
    stdout += String(chunk);
    return true;
  };
  try {
    const code = runCli([
      'plan',
      '--root', ws.root,
      '--baseline', baselinePath,
      '--client-releases', releasesPath,
      '--trusted-client-keys', keysPath,
    ]);
    assert.equal(code, 0);
  } finally {
    process.stdout.write = origWrite;
  }
  const cliPlan = JSON.parse(stdout);
  assert.equal(cliPlan.status, 'DEFERRED_WAITING_FOR_CLIENT');
  const botItem = cliPlan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(botItem.action, 'deferred_waiting_for_client');
  assert.equal(botItem.requires_client_first, true);
});

test('P2-2 & P3-1: verifyClientReleaseReadiness & planner enforce Rust prerelease semantics and emit structured invalid-range blockers', (t) => {
  // P2-2: prerelease contract 2.1.1-alpha.1 must NOT satisfy stable range ^2.1.0 even on beta channel!
  const betaWithPreContract = makeSignedDesktopRelease({
    version: '0.3.0-beta.1',
    channel: 'beta',
    prerelease: true,
    hostApi: '0.3.1-beta.1',
    serviceContracts: { bot: ['2.1.1-alpha.1'] },
  });
  const preApiCheck = verifyClientReleaseReadiness({
    release: betaWithPreContract.release,
    trustedKeys: betaWithPreContract.trustedKeys,
    requiredChannel: 'beta',
    requiredHostApi: '^0.3.0',
  });
  assert.equal(preApiCheck.ready, false);
  assert.equal(preApiCheck.code, 'BLOCK_CLIENT_CONTRACT_UNSATISFIED');

  const preSvcCheck = verifyClientReleaseReadiness({
    release: betaWithPreContract.release,
    trustedKeys: betaWithPreContract.trustedKeys,
    requiredChannel: 'beta',
    requiredContracts: { bot: '^2.1.0' },
  });
  assert.equal(preSvcCheck.ready, false);
  assert.equal(preSvcCheck.code, 'BLOCK_CLIENT_CONTRACT_UNSATISFIED');

  // P3-1: Invalid SemVer ranges emit structured BLOCK_INVALID_SEMVER_RANGE (never throw uncaught).
  const validClient = makeSignedDesktopRelease({ version: '0.3.0', serviceContracts: { bot: ['2.1.0'] } });
  const badApiCheck = verifyClientReleaseReadiness({
    release: validClient.release,
    trustedKeys: validClient.trustedKeys,
    requiredChannel: 'stable',
    requiredHostApi: 'not-a-range',
  });
  assert.equal(badApiCheck.ready, false);
  assert.equal(badApiCheck.code, 'BLOCK_INVALID_SEMVER_RANGE');

  const badSvcCheck = verifyClientReleaseReadiness({
    release: validClient.release,
    trustedKeys: validClient.trustedKeys,
    requiredChannel: 'stable',
    requiredContracts: { bot: '^2.1.0 || bogus' },
  });
  assert.equal(badSvcCheck.ready, false);
  assert.equal(badSvcCheck.code, 'BLOCK_INVALID_SEMVER_RANGE');

  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const agentPath = path.join(ws.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml');
  const raw = fs.readFileSync(agentPath, 'utf8');
  fs.writeFileSync(agentPath, raw.replace('host_api = "^0.2.0"', 'host_api = "==invalid"'));
  const inv = loadWorkspaceInventory(ws.root);
  const graph = resolvePluginGraph(ws.root, inv);
  const baseline = ws.buildBaseline();
  const cs = loadChangesets(ws.root);
  const det = detectChanges({ inventory: inv, graph, baseline, changesets: cs });
  const plan = buildReleasePlan({ inventory: inv, graph, baseline, changesets: cs, detections: det, mode: 'plan' });
  assert.equal(plan.status, 'BLOCKED');
  assert.ok(plan.blockers.some((b) => b.code === 'BLOCK_INVALID_SEMVER_RANGE' && b.plugin_id === 'agistack.agent-runtime'));
});

test('#276 regression: manifest schema/runtime feature activation=on_tool under ^0.2.0 is blocked until declared, v1-capped, and backed by a real supporting client', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const agentDir = path.join(ws.root, 'plugins/agistack.agent-runtime');
  const manifestPath = path.join(agentDir, 'agistack-plugin.toml');

  // Step 1: baseline published v0.3.13 uses schema 2.1 with standard activation.
  const inv0 = loadWorkspaceInventory(ws.root);
  const baseline0 = ws.buildBaseline();
  const v2Index0 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv0.officialPlugins.map((p) => ({
      id: p.id,
      version: p.version,
      versions: [{
        version: p.version,
        contracts: {
          schema_version: p.schemaVersion,
          host_api: p.hostApiRange,
          service_contracts: p.serviceContracts,
          service_fingerprints: p.serviceNames.length > 0
            ? Object.fromEntries(p.serviceNames.map((s) => [s, p.contractFingerprint]))
            : {},
          required_capabilities: p.requiredCapabilities,
        },
      }],
    })),
  };

  // Step 2: Replicate #276 (plugin-tools 0.2.8): bump to schema_version 2.2 + runtime.activation = "on_tool"
  // while keeping host_api = "^0.2.0", omitting required_capabilities, and without legacy_v1_caps.
  const updatedRaw = fs.readFileSync(manifestPath, 'utf8')
    .replace('schema_version = "2.1"', 'schema_version = "2.2"')
    .replace('version = "0.3.13"', 'version = "0.3.14"')
    .replace('[runtime]', '[runtime]\nactivation = "on_tool"');
  fs.writeFileSync(manifestPath, updatedRaw);
  fs.writeFileSync(
    path.join(agentDir, 'backend/Cargo.toml'),
    fs.readFileSync(path.join(agentDir, 'backend/Cargo.toml'), 'utf8').replace('version = "0.3.13"', 'version = "0.3.14"'),
  );
  fs.writeFileSync(
    path.join(agentDir, 'ui/package.json'),
    fs.readFileSync(path.join(agentDir, 'ui/package.json'), 'utf8').replace('"0.3.13"', '"0.3.14"'),
  );

  const inv276 = loadWorkspaceInventory(ws.root);
  const auditUndeclared = auditPluginContractChange({
    manifest: inv276.byId.get('agistack.agent-runtime').manifest,
    baselinePackage: baseline0.packages['agistack.agent-runtime'],
    hostCompatibilityPolicy: DESKTOP_020_POLICY,
  });
  assert.equal(auditUndeclared.blocked, true);
  assert.equal(auditUndeclared.code, 'BLOCK_UNDECLARED_RUNTIME_FEATURE');
  assert.ok(auditUndeclared.requiredCapabilities.includes('activation:on_tool'));

  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', capabilities: ['execution:process'] });
  const gateUndeclared = evaluatePublisherGate({
    inventory: inv276,
    v2Index: v2Index0,
    policy: DESKTOP_020_POLICY,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  assert.equal(gateUndeclared.status, 'BLOCKED');
  assert.ok(gateUndeclared.blockers.some((b) => b.code === 'BLOCK_UNDECLARED_RUNTIME_FEATURE'));

  // Step 3: Even after declaring required_capabilities = ["activation:on_tool"] AND adding legacy_v1_caps,
  // stable plugin is STILL BLOCKED until a real 6-platform stable Client advertising activation:on_tool exists!
  fs.writeFileSync(
    manifestPath,
    updatedRaw.replace(
      'host_api = "^0.2.0"',
      'host_api = "^0.2.0"\nrequired_capabilities = ["activation:on_tool"]',
    ),
  );
  const invDeclared = loadWorkspaceInventory(ws.root);
  const policyWithCap = {
    ...DESKTOP_020_POLICY,
    legacy_v1_caps: { ...DESKTOP_020_POLICY.legacy_v1_caps, 'agistack.agent-runtime': '0.3.13' },
  };
  const betaWithOnTool = makeSignedDesktopRelease({
    version: '0.3.0-beta.1',
    channel: 'beta',
    prerelease: true,
    capabilities: ['execution:process', 'activation:on_tool'],
  });
  const gateBetaOnly = evaluatePublisherGate({
    inventory: invDeclared,
    v2Index: v2Index0,
    policy: policyWithCap,
    clientReleases: [oldClient.release, betaWithOnTool.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...betaWithOnTool.trustedKeys },
  });
  assert.equal(gateBetaOnly.status, 'BLOCKED');
  assert.ok(
    gateBetaOnly.blockers.some(
      (b) => b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED' || b.code === 'BLOCK_CLIENT_CHANNEL_MISMATCH',
    ),
  );

  // Without legacy_v1_caps even with stable 0.3.0 released, Legacy v1 protection still blocks leaking to 0.2.0!
  const stableWithOnTool = makeSignedDesktopRelease({
    version: '0.3.0',
    channel: 'stable',
    prerelease: false,
    capabilities: ['execution:process', 'activation:on_tool'],
  });
  const gateNoV1Cap = evaluatePublisherGate({
    inventory: invDeclared,
    v2Index: v2Index0,
    policy: DESKTOP_020_POLICY,
    clientReleases: [stableWithOnTool.release],
    trustedClientKeys: stableWithOnTool.trustedKeys,
  });
  assert.equal(gateNoV1Cap.status, 'BLOCKED');
  assert.ok(gateNoV1Cap.blockers.some((b) => b.code === 'BLOCK_LEGACY_V1_UNPROTECTED'));

  // Step 4: With real signed 6-platform stable 0.3.0 advertising activation:on_tool AND legacy_v1_caps protection -> READY!
  const gateReady = evaluatePublisherGate({
    inventory: invDeclared,
    v2Index: v2Index0,
    policy: policyWithCap,
    clientReleases: [stableWithOnTool.release],
    trustedClientKeys: stableWithOnTool.trustedKeys,
  });
  assert.equal(gateReady.status, 'READY');
  assert.equal(gateReady.blockers.length, 0);
});

test('publish state machine fails closed when crafted plan omits requires_client_first on a runtime-feature upgrade', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const baseline = ws.buildBaseline();
  const agentPath = path.join(ws.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml');
  fs.writeFileSync(
    agentPath,
    fs.readFileSync(agentPath, 'utf8')
      .replace('schema_version = "2.1"', 'schema_version = "2.2"')
      .replace('host_api = "^0.2.0"', 'host_api = "^0.2.0"\nrequired_capabilities = ["activation:on_tool"]')
      .replace('[runtime]', '[runtime]\nactivation = "on_tool"'),
  );
  ws.writeChangeset('cs-ontool.json', {
    schema_version: 1,
    id: 'cs-ontool',
    summary: 'Adopt on_tool',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });
  const inv = loadWorkspaceInventory(ws.root);
  const graph = resolvePluginGraph(ws.root, inv);
  const cs = loadChangesets(ws.root);
  const det = detectChanges({ inventory: inv, graph, baseline, changesets: cs });
  // Craft a plan WITHOUT enforceContractAudit and WITHOUT clientReleases (so requires_client_first is omitted).
  const craftedPlan = buildReleasePlan({
    inventory: inv,
    graph,
    baseline,
    changesets: cs,
    detections: det,
    mode: 'plan',
  });
  applyReleasePlanTransaction({ repoRoot: ws.root, plan: craftedPlan, dryRun: false });
  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', capabilities: ['execution:process'] });
  const adapter = createMockMarketAdapter({
    initialBaseline: baseline,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const receipt = runPublishStateMachine({ repoRoot: ws.root, adapter });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(receipt.blockers.some((b) => b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));
});

test('baseline rollback audit blocks beta-as-stable forgery and flags missing desktop-0.3.0 verified_baselines for Bot 0.3.6/0.3.7', () => {
  // 1. Disguising 0.3.0-beta.1 as channel="stable" MUST fail closed.
  const forgedBeta = {
    ...DESKTOP_020_POLICY,
    host_releases: [
      ...DESKTOP_020_POLICY.host_releases,
      {
        id: 'desktop-0.3.0-beta.1',
        host_version: '0.3.0-beta.1',
        client_version: '0.3.0-beta.1',
        host_api: '0.2.0',
        max_schema_version: '2.2',
        channel: 'stable',
        capabilities: ['execution:process'],
        service_contracts: { bot: ['2.0.0', '2.1.0'] },
      },
    ],
  };
  const forgedAudit = auditBaselineRollbackCoverage(forgedBeta);
  assert.ok(forgedAudit.blockers.some((b) => b.code === 'BLOCK_FORGED_STABLE_BASELINE'));

  // 2. Registering stable desktop-0.3.0 WITHOUT updating Bot 0.3.6/0.3.7 verified_baselines
  //    explicitly reports that compat_resolver would block 0.4.0 -> 0.3.7/0.3.6 rollback.
  const with030MissingRollback = {
    ...DESKTOP_020_POLICY,
    host_releases: [
      ...DESKTOP_020_POLICY.host_releases,
      {
        id: 'desktop-0.3.0',
        host_version: '0.3.0',
        client_version: '0.3.0',
        host_api: '0.2.0',
        max_schema_version: '2.2',
        channel: 'stable',
        capabilities: ['execution:process'],
        service_contracts: { bot: ['2.0.0', '2.1.0'] },
      },
    ],
  };
  const gapAudit = auditBaselineRollbackCoverage(with030MissingRollback);
  assert.equal(gapAudit.blockers.length, 0);
  assert.deepEqual(
    gapAudit.unverified_rollback_entries.map((e) => `${e.package}@${e.missing_baseline}`).sort(),
    ['agistack.bot@0.3.6@desktop-0.3.0', 'agistack.bot@0.3.7@desktop-0.3.0'],
  );

  // 3. Once real verification evidence registers desktop-0.3.0 on Bot 0.3.6 & 0.3.7 -> 0 gaps!
  const with030Verified = {
    ...with030MissingRollback,
    package_overrides: {
      ...with030MissingRollback.package_overrides,
      'agistack.bot@0.3.6': {
        ...with030MissingRollback.package_overrides['agistack.bot@0.3.6'],
        verified_baselines: ['desktop-0.2.0', 'desktop-0.3.0'],
      },
      'agistack.bot@0.3.7': {
        ...with030MissingRollback.package_overrides['agistack.bot@0.3.7'],
        verified_baselines: ['desktop-0.2.0', 'desktop-0.3.0'],
      },
    },
  };
  const cleanAudit = auditBaselineRollbackCoverage(with030Verified);
  assert.equal(cleanAudit.blockers.length, 0);
  assert.equal(cleanAudit.unverified_rollback_entries.length, 0);
});

test('fetchGithubDesktopReleases targets s1366560/agi-stack-releases v<semver> tags, unlocks stable on qualified v0.3.0, and fails closed on beta/draft/missing-assets/bad-sig/unknown-tag', async (t) => {
  assert.equal(DEFAULT_DESKTOP_RELEASE_REPO, 's1366560/agi-stack-releases');
  assert.deepEqual(parseDesktopReleaseTag('v0.2.0'), { tag: 'v0.2.0', version: '0.2.0', prerelease: false });
  assert.deepEqual(parseDesktopReleaseTag('v0.2.0-beta.1'), { tag: 'v0.2.0-beta.1', version: '0.2.0-beta.1', prerelease: true });
  for (const badTag of ['desktop-v0.3.0', 'agistack.bot@0.4.0', '0.3.0', 'v0.3', 'vnot-semver', 'latest', '']) {
    assert.equal(parseDesktopReleaseTag(badTag), null, `expected null for non-canonical tag '${badTag}'`);
  }

  const stable030 = makeSignedDesktopRelease({
    version: '0.3.0',
    channel: 'stable',
    prerelease: false,
    capabilities: ['execution:process', 'activation:on_tool'],
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  const beta030 = makeSignedDesktopRelease({
    version: '0.3.0-beta.1',
    channel: 'beta',
    prerelease: true,
    capabilities: ['execution:process', 'activation:on_tool'],
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  // Realistic shipped v0.2.0 shape: all 5 manifests + .sig + SHA256SUMS.txt + 6 installers,
  // but NO host-contracts.json / host-contracts.json.sig (must be recognized as v0.2.0 and fail NOT_READY, never empty list).
  const realShape020 = makeSignedDesktopRelease({
    version: '0.2.0',
    channel: 'stable',
    prerelease: false,
    capabilities: ['execution:process'],
    serviceContracts: { bot: ['2.0.0'] },
  });
  delete realShape020.release.assets['host-contracts.json'];
  delete realShape020.release.assets['host-contracts.json.sig'];

  const toApiRelease = (rel, overrides = {}) => ({
    tag_name: rel.tag,
    draft: rel.draft === true,
    prerelease: rel.prerelease === true,
    assets: [
      ...Object.keys(rel.assets).map((name) => ({
        name,
        browser_download_url: `https://release-assets.test/${rel.tag}/${name}`,
      })),
      ...rel.asset_names.map((name) => ({
        name,
        browser_download_url: `https://release-assets.test/${rel.tag}/${name}`,
      })),
    ],
    ...overrides,
  });

  const assetPayloads = new Map();
  for (const rel of [stable030.release, beta030.release, realShape020.release]) {
    for (const [name, content] of Object.entries(rel.assets)) {
      assetPayloads.set(`https://release-assets.test/${rel.tag}/${name}`, content);
    }
  }

  // Simulate TWO repos:
  // - Source repo (s1366560/agi-stack): ONLY plugin tags (agistack.*@*), ZERO Desktop releases!
  // - Dedicated Desktop release repo (s1366560/agi-stack-releases): real v0.2.0, v0.3.0-beta.1, draft v0.3.0, unknown tags, and page-2 qualified v0.3.0.
  const makeFetch = (releaseRepoPages) => async (url) => {
    if (url.includes('/repos/s1366560/agi-stack/releases')) {
      return {
        ok: true,
        status: 200,
        headers: new Map(),
        json: async () => [
          { tag_name: 'agistack.subagent-team@0.3.10', draft: false, prerelease: false, assets: [] },
          { tag_name: 'agistack.bot@0.4.0', draft: false, prerelease: false, assets: [] },
        ],
      };
    }
    if (url.includes('/repos/s1366560/agi-stack-releases/releases')) {
      const pageMatch = /[?&]page=(\d+)/.exec(url);
      const pageIdx = pageMatch ? Number.parseInt(pageMatch[1], 10) - 1 : 0;
      const hasNext = pageIdx + 1 < releaseRepoPages.length;
      const headers = new Map();
      if (hasNext) {
        headers.set('link', `<https://api.github.com/repos/s1366560/agi-stack-releases/releases?per_page=100&page=${pageIdx + 2}>; rel="next"`);
      }
      return { ok: true, status: 200, headers, json: async () => releaseRepoPages[pageIdx] ?? [] };
    }
    if (assetPayloads.has(url)) {
      return { ok: true, status: 200, text: async () => assetPayloads.get(url) };
    }
    return { ok: false, status: 404, text: async () => 'not found' };
  };

  // Build synthetic workspace with a brand-new unpublished stable plugin requiring activation:on_tool (non-empty new_releases!).
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const inv0 = loadWorkspaceInventory(ws.root);
  const v2Index0 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv0.officialPlugins.map((p) => ({
      id: p.id,
      version: p.version,
      versions: [{ version: p.version, contracts: { schema_version: p.schemaVersion, host_api: p.hostApiRange, required_capabilities: p.requiredCapabilities } }],
    })),
  };
  const agentDir = path.join(ws.root, 'plugins/agistack.agent-runtime');
  fs.writeFileSync(
    path.join(agentDir, 'agistack-plugin.toml'),
    fs.readFileSync(path.join(agentDir, 'agistack-plugin.toml'), 'utf8')
      .replace('schema_version = "2.1"', 'schema_version = "2.2"')
      .replace('version = "0.3.13"', 'version = "0.3.14"')
      .replace('host_api = "^0.2.0"', 'host_api = "^0.2.0"\nrequired_capabilities = ["activation:on_tool"]')
      .replace('[runtime]', '[runtime]\nactivation = "on_tool"'),
  );
  fs.writeFileSync(
    path.join(agentDir, 'backend/Cargo.toml'),
    fs.readFileSync(path.join(agentDir, 'backend/Cargo.toml'), 'utf8').replace('version = "0.3.13"', 'version = "0.3.14"'),
  );
  fs.writeFileSync(
    path.join(agentDir, 'ui/package.json'),
    fs.readFileSync(path.join(agentDir, 'ui/package.json'), 'utf8').replace('"0.3.13"', '"0.3.14"'),
  );
  const invNew = loadWorkspaceInventory(ws.root);
  const policyWithCap = {
    ...DESKTOP_020_POLICY,
    legacy_v1_caps: { ...DESKTOP_020_POLICY.legacy_v1_caps, 'agistack.agent-runtime': '0.3.13' },
  };
  const allKeys = { ...stable030.trustedKeys, ...beta030.trustedKeys, ...realShape020.trustedKeys };

  // 1) Source repo has 0 Desktop releases -> BLOCK_CLIENT_NOT_RELEASED.
  const srcReleases = await fetchGithubDesktopReleases({
    repo: 's1366560/agi-stack',
    token: '',
    fetchImpl: makeFetch([]),
  });
  assert.equal(srcReleases.length, 0);
  const gateFromSrc = evaluatePublisherGate({
    inventory: invNew,
    v2Index: v2Index0,
    policy: policyWithCap,
    clientReleases: srcReleases,
    trustedClientKeys: allKeys,
  });
  assert.equal(gateFromSrc.status, 'BLOCKED');
  assert.deepEqual(gateFromSrc.new_releases, ['agistack.agent-runtime@0.3.14']);
  assert.equal(gateFromSrc.blockers[0].code, 'BLOCK_CLIENT_NOT_RELEASED');

  // 2) Release repo with ONLY real-shape v0.2.0 (missing host-contracts.json) + v0.3.0-beta.1 + draft v0.3.0 + unknown tag desktop-v0.3.0:
  //    v0.2.0 IS recognized (NOT empty list!) and fails BLOCK_CLIENT_ASSETS_INCOMPLETE;
  //    v0.3.0-beta.1 does NOT unlock stable (BLOCK_CLIENT_CHANNEL_MISMATCH);
  //    draft v0.3.0 fails BLOCK_CLIENT_DRAFT_RELEASE; unknown tag desktop-v0.3.0 is ignored.
  const preReleases = await fetchGithubDesktopReleases({
    repo: DEFAULT_DESKTOP_RELEASE_REPO,
    token: '',
    fetchImpl: makeFetch([[
      toApiRelease(stable030.release, { tag_name: 'desktop-v0.3.0' }), // unknown tag convention -> ignored
      toApiRelease(stable030.release, { draft: true }), // draft -> BLOCK_CLIENT_DRAFT_RELEASE
      toApiRelease(beta030.release), // beta -> BLOCK_CLIENT_CHANNEL_MISMATCH
      toApiRelease(realShape020.release), // real v0.2.0 shape -> BLOCK_CLIENT_ASSETS_INCOMPLETE
    ]]),
  });
  assert.deepEqual(preReleases.map((r) => r.tag), ['v0.3.0', 'v0.3.0-beta.1', 'v0.2.0']);
  const v020Check = verifyClientReleaseReadiness({
    release: preReleases.find((r) => r.tag === 'v0.2.0'),
    trustedKeys: allKeys,
    requiredChannel: 'stable',
  });
  assert.equal(v020Check.ready, false);
  assert.equal(v020Check.code, 'BLOCK_CLIENT_ASSETS_INCOMPLETE');
  assert.ok(v020Check.missing_assets.includes('host-contracts.json'));

  const gatePreStable = evaluatePublisherGate({
    inventory: invNew,
    v2Index: v2Index0,
    policy: policyWithCap,
    clientReleases: preReleases,
    trustedClientKeys: allKeys,
  });
  assert.equal(gatePreStable.status, 'BLOCKED');

  // 3) Release repo with qualified 6-platform stable v0.3.0 on page 2 -> POSITIVE READY unlocking agistack.agent-runtime@0.3.14!
  const readyReleases = await fetchGithubDesktopReleases({
    repo: DEFAULT_DESKTOP_RELEASE_REPO,
    token: '',
    fetchImpl: makeFetch([
      [toApiRelease(beta030.release), toApiRelease(realShape020.release)],
      [toApiRelease(stable030.release)],
    ]),
  });
  const gateReady = evaluatePublisherGate({
    inventory: invNew,
    v2Index: v2Index0,
    policy: policyWithCap,
    clientReleases: readyReleases,
    trustedClientKeys: allKeys,
  });
  assert.equal(gateReady.status, 'READY');
  assert.deepEqual(gateReady.new_releases, ['agistack.agent-runtime@0.3.14']);
  assert.equal(gateReady.blockers.length, 0);

  // 4) Direct verifyClientReleaseReadiness rejects unknown tag, tag/version mismatch, and untrusted signature.
  const unknownTagCheck = verifyClientReleaseReadiness({
    release: { ...stable030.release, tag: 'desktop-v0.3.0' },
    trustedKeys: allKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  });
  assert.equal(unknownTagCheck.ready, false);
  assert.equal(unknownTagCheck.code, 'BLOCK_CLIENT_TAG_INVALID');

  const mismatchedTagCheck = verifyClientReleaseReadiness({
    release: { ...stable030.release, tag: 'v0.3.1', version: '0.3.0' },
    trustedKeys: allKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  });
  assert.equal(mismatchedTagCheck.ready, false);
  assert.equal(mismatchedTagCheck.code, 'BLOCK_CLIENT_TAG_INVALID');

  const badSigCheck = verifyClientReleaseReadiness({
    release: stable030.release,
    trustedKeys: beta030.trustedKeys, // wrong publisher key!
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  });
  assert.equal(badSigCheck.ready, false);
  assert.equal(badSigCheck.code, 'BLOCK_CLIENT_SIGNATURE_INVALID');
});
