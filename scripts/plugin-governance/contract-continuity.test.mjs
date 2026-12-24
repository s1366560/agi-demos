import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import {
  computeEd25519KeyId,
  extractRawPublicKeyFromPkcs8,
  serializeManifestYaml,
  signPayloadEd25519,
} from '../desktop-update-manifest.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { loadChangesets } from './changesets.mjs';
import { detectChanges } from './change-detector.mjs';
import { buildReleasePlan } from './version-planner.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import { DESKTOP_REQUIRED_PLATFORMS } from './client-readiness.mjs';
import {
  evaluatePublisherGate,
  fetchGithubDesktopReleases,
} from './publisher-gate.mjs';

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
  package_overrides: {
    'agistack.bot@0.3.6': { service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0'] },
    'agistack.bot@0.3.7': { service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0'] },
    'agistack.bot@0.4.0': {
      service_contracts: { bot: '^2.1.0' },
      min_host_version: '0.3.0',
      min_client_version: '0.3.0',
    },
  },
};

function makeSignedDesktopRelease({
  version,
  channel = 'stable',
  prerelease = false,
  hostApi = '0.2.0',
  maxSchemaVersion = '2.2',
  capabilities = ['execution:process'],
  serviceContracts = { bot: ['2.0.0'] },
  includeHostContracts = true,
  tag = null,
}) {
  const pkcs8Der = crypto.generateKeyPairSync('ed25519').privateKey.export({ format: 'der', type: 'pkcs8' });
  const rawPub = extractRawPublicKeyFromPkcs8(pkcs8Der);
  const keyId = computeEd25519KeyId(rawPub);
  const trustedKeys = { [keyId]: { public_key_ed25519: rawPub.toString('base64'), label: `Key ${version}` } };
  const releaseDate = '2026-12-24T00:00:00.000Z';
  const sha512 = 'a'.repeat(88);
  const sha256 = 'b'.repeat(64);
  const manifestSpecs = {
    'latest-mac.yml': [
      { url: `AGI-Stack-${version}-mac-x64.zip`, sha512, size: 100 },
      { url: `AGI-Stack-${version}-mac-arm64.zip`, sha512, size: 100 },
    ],
    'latest.yml': [{ url: `AGI-Stack-Setup-${version}-x64.exe`, sha512, size: 100 }],
    'latest-arm64.yml': [{ url: `AGI-Stack-Setup-${version}-arm64.exe`, sha512, size: 100 }],
    'latest-linux.yml': [{ url: `AGI-Stack-${version}-linux-x64.AppImage`, sha512, size: 100 }],
    'latest-linux-arm64.yml': [{ url: `AGI-Stack-${version}-linux-arm64.AppImage`, sha512, size: 100 }],
  };
  const assets = {};
  const assetNames = [];
  const sumLines = [];
  for (const [name, files] of Object.entries(manifestSpecs)) {
    const yaml = serializeManifestYaml({ version, files, path: files[0].url, sha512, releaseDate });
    assets[name] = yaml;
    assets[`${name}.sig`] = signPayloadEd25519(Buffer.from(yaml, 'utf8'), pkcs8Der, releaseDate);
    assetNames.push(name, `${name}.sig`);
    for (const f of files) {
      assetNames.push(f.url);
      sumLines.push(`${sha256}  ${f.url}`);
    }
  }
  assets['SHA256SUMS.txt'] = `${sumLines.join('\n')}\n`;
  assetNames.push('SHA256SUMS.txt');

  if (includeHostContracts) {
    const hostContracts = JSON.stringify({
      schema_version: '1.0',
      host_version: version,
      client_version: version,
      channel,
      host_api: hostApi,
      max_schema_version: maxSchemaVersion,
      capabilities,
      service_contracts: Object.fromEntries(
        Object.entries(serviceContracts).map(([svc, entries]) => [
          svc,
          entries.map((entry) => (
            typeof entry === 'string'
              ? { service: svc, contract_version: entry, parallel: true }
              : { service: svc, parallel: true, ...entry }
          )),
        ]),
      ),
      platforms: DESKTOP_REQUIRED_PLATFORMS,
    }, null, 2);
    assets['host-contracts.json'] = hostContracts;
    assets['host-contracts.json.sig'] = signPayloadEd25519(Buffer.from(hostContracts, 'utf8'), pkcs8Der, releaseDate);
    assetNames.push('host-contracts.json', 'host-contracts.json.sig');
  }

  return {
    trustedKeys,
    release: {
      source: 'github_release',
      tag: tag ?? `v${version}`,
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

function writeBot040Workspace(t, { version = '0.4.1', declaredBotRange = null, includeUsageRoute = true } = {}) {
  const ws = createSyntheticWorkspace(t, { includeCurated: false, botVersion: version });
  const botManifestPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const baseToml = fs.readFileSync(botManifestPath, 'utf8');
  const serviceSection = declaredBotRange
    ? `\n[compatibility.service_contracts]\nbot = "${declaredBotRange}"\n`
    : '\n';
  const grants = includeUsageRoute
    ? '["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]'
    : '["event:request:host.service.bot", "route:register:/status"]';
  const routes = includeUsageRoute
    ? '\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n'
    : '\n[[routes]]\nmethod = "GET"\npath = "/status"\n';
  fs.writeFileSync(botManifestPath, `${baseToml}${serviceSection}[permissions]\nrequired = ${grants}\n${routes}`, 'utf8');
  return ws;
}

function makePublishedV2WithBot040(inv, bot040Fp) {
  return {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv.officialPlugins.map((p) => {
      if (p.id === 'agistack.bot') {
        return {
          id: 'agistack.bot',
          version: '0.4.0',
          versions: [
            {
              version: '0.4.0',
              contracts: {
                schema_version: '2.1',
                host_api: '^0.2.0',
                service_contracts: { bot: '^2.1.0' },
                service_fingerprints: { bot: bot040Fp },
                required_capabilities: [],
                min_host_version: '0.3.0',
                min_client_version: '0.3.0',
              },
            },
            {
              version: '0.3.7',
              contracts: {
                schema_version: '2.1',
                host_api: '^0.2.0',
                service_contracts: { bot: '^2.0.0' },
                service_fingerprints: { bot: `sha256:${'a'.repeat(64)}` },
                required_capabilities: [],
                verified_baselines: ['desktop-0.2.0'],
              },
            },
          ],
        };
      }
      return {
        id: p.id,
        version: p.version,
        versions: [{
          version: p.version,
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

test('P1 continuity: bumping agistack.bot 0.4.0 -> 0.4.1 without [compatibility.service_contracts] MUST fail closed', (t) => {
  const ws = writeBot040Workspace(t, { version: '0.4.1', declaredBotRange: null, includeUsageRoute: true });
  const inv = loadWorkspaceInventory(ws.root);
  const bot040Fp = inv.byId.get('agistack.bot').contractFingerprint;
  const v2 = makePublishedV2WithBot040(inv, bot040Fp);

  const realShape020 = makeSignedDesktopRelease({
    version: '0.2.0',
    includeHostContracts: false,
  });
  const qualified030 = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: ['2.0.0', { contract_version: '2.1.0', fingerprint: bot040Fp }] },
  });

  // Even against real v0.2.0 OR qualified v0.3.0, omitting inherited service_contracts.bot MUST block!
  const gateVs020 = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [realShape020.release],
    trustedClientKeys: realShape020.trustedKeys,
  });
  assert.equal(gateVs020.status, 'BLOCKED');
  assert.ok(
    gateVs020.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_DROPPED_SERVICE_CONTRACT'),
    `Expected BLOCK_DROPPED_SERVICE_CONTRACT, got ${JSON.stringify(gateVs020.blockers)}`,
  );

  const gateVs030 = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [qualified030.release],
    trustedClientKeys: qualified030.trustedKeys,
  });
  assert.equal(gateVs030.status, 'BLOCKED');
  assert.ok(
    gateVs030.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_DROPPED_SERVICE_CONTRACT'),
    `Expected BLOCK_DROPPED_SERVICE_CONTRACT even with v0.3.0 present, got ${JSON.stringify(gateVs030.blockers)}`,
  );

  // Already-published 0.4.0 (protected by policy.package_overrides["agistack.bot@0.4.0"]) MUST stay READY.
  const ws040 = writeBot040Workspace(t, { version: '0.4.0', declaredBotRange: null, includeUsageRoute: true });
  const inv040 = loadWorkspaceInventory(ws040.root);
  const gatePublished040 = evaluatePublisherGate({
    inventory: inv040,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gatePublished040.status, 'READY');
  assert.deepEqual(gatePublished040.new_releases, []);
});

test('P1 continuity: inherited min_host_version/min_client_version must remain complete or derivable at >= floor', (t) => {
  const ws = writeBot040Workspace(t, { version: '0.4.1', declaredBotRange: '^2.1.0', includeUsageRoute: true });
  const inv = loadWorkspaceInventory(ws.root);
  const bot040Fp = inv.byId.get('agistack.bot').contractFingerprint;
  const v2 = makePublishedV2WithBot040(inv, bot040Fp);
  const qualified030 = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: ['2.0.0', { contract_version: '2.1.0', fingerprint: bot040Fp }] },
  });

  // 1) Declaring bot=^2.1.0 without min_host_version/min_client_version override AND without desktop-0.3.0 in host_releases
  //    leaves min_host/min_client missing/unknown in v2/index.json -> MUST BLOCK!
  const gateMissingMin = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [qualified030.release],
    trustedClientKeys: qualified030.trustedKeys,
  });
  assert.equal(gateMissingMin.status, 'BLOCKED');
  assert.ok(
    gateMissingMin.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_DROPPED_MIN_VERSION'),
    `Expected BLOCK_DROPPED_MIN_VERSION, got ${JSON.stringify(gateMissingMin.blockers)}`,
  );

  // 2) Explicitly lowering min_client_version to 0.2.5 without trusted compatibility evidence -> MUST BLOCK!
  const loweredMinPolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.2.5' },
    },
  };
  const gateLoweredMin = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: loweredMinPolicy,
    clientReleases: [qualified030.release],
    trustedClientKeys: qualified030.trustedKeys,
  });
  assert.equal(gateLoweredMin.status, 'BLOCKED');
  assert.ok(
    gateLoweredMin.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_RELAXED_MIN_VERSION'),
    `Expected BLOCK_RELAXED_MIN_VERSION, got ${JSON.stringify(gateLoweredMin.blockers)}`,
  );

  // 3) Explicitly preserving min_host_version/min_client_version >= 0.3.0 in policy unlocks ONLY on qualified 0.3.0 (not 0.2.5).
  const preservedPolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.3.0' },
    },
  };
  const client025 = makeSignedDesktopRelease({
    version: '0.2.5',
    serviceContracts: { bot: ['2.0.0', { contract_version: '2.1.0', fingerprint: bot040Fp }] },
  });
  const gate025 = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: preservedPolicy,
    clientReleases: [client025.release],
    trustedClientKeys: client025.trustedKeys,
  });
  assert.equal(gate025.status, 'BLOCKED');
  assert.equal(gate025.blockers[0].code, 'BLOCK_CLIENT_CONTRACT_UNSATISFIED');

  const gate030Override = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: preservedPolicy,
    clientReleases: [qualified030.release],
    trustedClientKeys: qualified030.trustedKeys,
  });
  assert.equal(gate030Override.status, 'READY');
  assert.deepEqual(gate030Override.new_releases, ['agistack.bot@0.4.1']);

  // 4) Once desktop-0.3.0 is registered in policy.host_releases, deriveMinVersions deterministically yields 0.3.0
  //    without requiring a per-version 0.4.1 override -> READY when backed by signed v0.3.0!
  const policyWithDesktop030 = {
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
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.3.6': { service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0', 'desktop-0.3.0'] },
      'agistack.bot@0.3.7': { service_contracts: { bot: '^2.0.0' }, verified_baselines: ['desktop-0.2.0', 'desktop-0.3.0'] },
    },
  };
  const gateDerived030 = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2,
    policy: policyWithDesktop030,
    clientReleases: [qualified030.release],
    trustedClientKeys: qualified030.trustedKeys,
  });
  assert.equal(gateDerived030.status, 'READY');
  assert.deepEqual(gateDerived030.new_releases, ['agistack.bot@0.4.1']);
});

test('P1 continuity: unverified compatibility relaxation is blocked while verified compatibility revert with evidence succeeds', (t) => {
  const wsBase = writeBot040Workspace(t, { version: '0.4.1', declaredBotRange: '^2.0.0', includeUsageRoute: true });
  const invSameFp = loadWorkspaceInventory(wsBase.root);
  const bot040Fp = invSameFp.byId.get('agistack.bot').contractFingerprint;
  const v2 = makePublishedV2WithBot040(invSameFp, bot040Fp);

  // 1) Same bot@2.1.0 fingerprint claiming bot=^2.0.0 without evidence -> BLOCKED.
  const gateUnverified = evaluatePublisherGate({
    inventory: invSameFp,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateUnverified.status, 'BLOCKED');
  assert.ok(
    gateUnverified.blockers.some((b) => b.plugin_id === 'agistack.bot' && (
      b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION' || b.code === 'BLOCK_RELAXED_MIN_VERSION'
    )),
    `Expected relaxation blocker, got ${JSON.stringify(gateUnverified.blockers)}`,
  );

  // 1b) Even keeping min_host_version/min_client_version=0.3.0 cannot mask a ^2.1.0 -> ^2.0.0 downgrade on unchanged fingerprint!
  const maskedDowngradePolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.3.0' },
    },
  };
  const gateMasked = evaluatePublisherGate({
    inventory: invSameFp,
    v2Index: v2,
    policy: maskedDowngradePolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateMasked.status, 'BLOCKED');
  assert.ok(gateMasked.blockers.some((b) => b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION'));

  // 2) Same bot@2.1.0 fingerprint trying to forge verified_baselines=["desktop-0.2.0"] -> STILL BLOCKED!
  const forgedEvidencePolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateForgedEvidence = evaluatePublisherGate({
    inventory: invSameFp,
    v2Index: v2,
    policy: forgedEvidencePolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateForgedEvidence.status, 'BLOCKED');
  assert.ok(
    gateForgedEvidence.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION'),
    `Expected BLOCK_UNVERIFIED_CONTRACT_RELAXATION on unchanged incompatible fingerprint, got ${JSON.stringify(gateForgedEvidence.blockers)}`,
  );

  // 3) Unknown or contradictory verified_baselines -> BLOCKED fail-closed.
  const ws21 = writeBot040Workspace(t, { version: '0.4.1', declaredBotRange: '^2.1.0', includeUsageRoute: true });
  const inv21 = loadWorkspaceInventory(ws21.root);
  const badBaselinePolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.3.0', verified_baselines: ['desktop-9.9.9'] },
    },
  };
  const gateUnknownBaseline = evaluatePublisherGate({
    inventory: inv21,
    v2Index: v2,
    policy: badBaselinePolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateUnknownBaseline.status, 'BLOCKED');
  assert.ok(gateUnknownBaseline.blockers.some((b) => b.code === 'BLOCK_UNKNOWN_VERIFIED_BASELINE'));

  const inconsistentBaselinePolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.3.0', verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateInconsistent = evaluatePublisherGate({
    inventory: inv21,
    v2Index: v2,
    policy: inconsistentBaselinePolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateInconsistent.status, 'BLOCKED');
  assert.ok(gateInconsistent.blockers.some((b) => b.code === 'BLOCK_INCONSISTENT_VERIFIED_BASELINE'));

  // 4) Genuine backward-compatibility revert (routes/grants reverted so fingerprintChanged=true, declaring bot=^2.0.0):
  //    - WITHOUT verified_baselines evidence -> BLOCKED
  //    - WITH verified_baselines=["desktop-0.2.0"] trusted evidence -> READY!
  const wsRevert = writeBot040Workspace(t, { version: '0.4.2', declaredBotRange: '^2.0.0', includeUsageRoute: false });
  const invRevert = loadWorkspaceInventory(wsRevert.root);
  assert.notEqual(invRevert.byId.get('agistack.bot').contractFingerprint, bot040Fp);

  const gateRevertNoEvidence = evaluatePublisherGate({
    inventory: invRevert,
    v2Index: v2,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateRevertNoEvidence.status, 'BLOCKED');

  const verifiedRevertPolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.2': { verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateRevertVerified = evaluatePublisherGate({
    inventory: invRevert,
    v2Index: v2,
    policy: verifiedRevertPolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateRevertVerified.status, 'READY');
  assert.deepEqual(gateRevertVerified.new_releases, ['agistack.bot@0.4.2']);

  // 5) Dropping host_api or declared required_capabilities without verified_baselines MUST fail closed.
  const wsDropApi = createSyntheticWorkspace(t, { includeCurated: false, agentVersion: '0.3.14' });
  const agentTomlPath = path.join(wsDropApi.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml');
  fs.writeFileSync(agentTomlPath, fs.readFileSync(agentTomlPath, 'utf8').replace('host_api = "^0.2.0"\n', ''), 'utf8');
  const invDropApi = loadWorkspaceInventory(wsDropApi.root);
  const v2Agent0313 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: invDropApi.officialPlugins.map((p) => ({
      id: p.id,
      version: p.id === 'agistack.agent-runtime' ? '0.3.13' : p.version,
      versions: [{
        version: p.id === 'agistack.agent-runtime' ? '0.3.13' : p.version,
        contracts: {
          schema_version: p.schemaVersion,
          host_api: '^0.2.0',
          required_capabilities: p.id === 'agistack.agent-runtime' ? ['desktop:gpu'] : p.requiredCapabilities,
        },
      }],
    })),
  };
  const gateDropApi = evaluatePublisherGate({
    inventory: invDropApi,
    v2Index: v2Agent0313,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateDropApi.status, 'BLOCKED');
  assert.ok(gateDropApi.blockers.some((b) => b.plugin_id === 'agistack.agent-runtime' && b.code === 'BLOCK_DROPPED_HOST_API'));

  // Restoring host_api while silently dropping desktop:gpu without verified_baselines -> BLOCK_UNVERIFIED_CONTRACT_RELAXATION.
  const wsDropCap = createSyntheticWorkspace(t, { includeCurated: false, agentVersion: '0.3.14' });
  const invDropCap = loadWorkspaceInventory(wsDropCap.root);
  const gateDropCap = evaluatePublisherGate({
    inventory: invDropCap,
    v2Index: v2Agent0313,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateDropCap.status, 'BLOCKED');
  assert.ok(gateDropCap.blockers.some((b) => b.plugin_id === 'agistack.agent-runtime' && b.code === 'BLOCK_UNVERIFIED_CONTRACT_RELAXATION'));

  // Providing trusted verified_baselines=["desktop-0.2.0"] for the capability removal -> READY.
  const capEvidencePolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.agent-runtime@0.3.14': { verified_baselines: ['desktop-0.2.0'] },
    },
  };
  const gateDropCapVerified = evaluatePublisherGate({
    inventory: invDropCap,
    v2Index: v2Agent0313,
    policy: capEvidencePolicy,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateDropCapVerified.status, 'READY');
});

test('P1 continuity: version planner and publish state machine block dropped contracts and defer inherited unsatisfied contracts', (t) => {
  // 1) Planner blocks dropped service_contracts on 0.4.0 -> next patch when manifest omits service_contracts.
  const wsDrop = writeBot040Workspace(t, { version: '0.4.0', declaredBotRange: null, includeUsageRoute: true });
  const baselineDrop = wsDrop.buildBaseline();
  baselineDrop.packages['agistack.bot'].service_contracts = { bot: '^2.1.0' };
  baselineDrop.packages['agistack.bot'].min_host_version = '0.3.0';
  baselineDrop.packages['agistack.bot'].min_client_version = '0.3.0';
  wsDrop.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 2 }\n');
  wsDrop.writeChangeset('bot-patch.json', {
    schema_version: 1,
    id: 'bot-patch-drop',
    summary: 'patch without manifest service_contracts',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const invDrop = loadWorkspaceInventory(wsDrop.root);
  const planDrop = buildReleasePlan({
    inventory: invDrop,
    graph: resolvePluginGraph(wsDrop.root, invDrop),
    detections: detectChanges({
      inventory: invDrop,
      graph: resolvePluginGraph(wsDrop.root, invDrop),
      baseline: baselineDrop,
      changesets: loadChangesets(wsDrop.root),
    }),
    baseline: baselineDrop,
    changesets: loadChangesets(wsDrop.root),
    enforceContractAudit: true,
    hostCompatibilityPolicy: DESKTOP_020_POLICY,
  });
  assert.equal(planDrop.status, 'BLOCKED');
  assert.ok(planDrop.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_DROPPED_SERVICE_CONTRACT'));

  // 2) Planner marks requires_client_first=true and defers 0.4.1 when manifest preserves bot=^2.1.0
  //    but no Desktop 0.3.0 release exists yet (even though prevContracts === declaredContracts).
  const wsKeep = writeBot040Workspace(t, { version: '0.4.0', declaredBotRange: '^2.1.0', includeUsageRoute: true });
  const baselineKeep = wsKeep.buildBaseline();
  baselineKeep.packages['agistack.bot'].service_contracts = { bot: '^2.1.0' };
  baselineKeep.packages['agistack.bot'].min_host_version = '0.3.0';
  baselineKeep.packages['agistack.bot'].min_client_version = '0.3.0';
  wsKeep.write('plugins/agistack.bot/backend/src/lib.rs', 'pub fn run_bot() -> u32 { 2 }\n');
  wsKeep.writeChangeset('bot-patch.json', {
    schema_version: 1,
    id: 'bot-patch-keep',
    summary: 'patch preserving bot ^2.1.0',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  const invKeep = loadWorkspaceInventory(wsKeep.root);
  const keepPolicy = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@0.4.1': { min_host_version: '0.3.0', min_client_version: '0.3.0' },
    },
  };
  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', serviceContracts: { bot: ['2.0.0'] } });
  const planKeep = buildReleasePlan({
    inventory: invKeep,
    graph: resolvePluginGraph(wsKeep.root, invKeep),
    detections: detectChanges({
      inventory: invKeep,
      graph: resolvePluginGraph(wsKeep.root, invKeep),
      baseline: baselineKeep,
      changesets: loadChangesets(wsKeep.root),
    }),
    baseline: baselineKeep,
    changesets: loadChangesets(wsKeep.root),
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
    hostCompatibilityPolicy: keepPolicy,
  });
  assert.equal(planKeep.status, 'DEFERRED_WAITING_FOR_CLIENT');
  const botItem = planKeep.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(botItem.action, 'deferred_waiting_for_client');
  assert.equal(botItem.requires_client_first, true);

  // 3) State machine also fails closed if crafted plan omits requires_client_first on inherited bot ^2.1.0!
  const planCrafted = buildReleasePlan({
    inventory: invKeep,
    graph: resolvePluginGraph(wsKeep.root, invKeep),
    detections: detectChanges({
      inventory: invKeep,
      graph: resolvePluginGraph(wsKeep.root, invKeep),
      baseline: baselineKeep,
      changesets: loadChangesets(wsKeep.root),
    }),
    baseline: baselineKeep,
    changesets: loadChangesets(wsKeep.root),
    enforceContractAudit: false,
  });
  assert.equal(planCrafted.status, 'READY');
  applyReleasePlanTransaction({ repoRoot: wsKeep.root, plan: planCrafted, dryRun: false });
  fs.mkdirSync(path.join(wsKeep.root, 'market'), { recursive: true });
  fs.writeFileSync(path.join(wsKeep.root, 'market/host-compatibility.json'), JSON.stringify(keepPolicy, null, 2));
  const adapter = createMockMarketAdapter({
    initialBaseline: baselineKeep,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const receipt = runPublishStateMachine({ repoRoot: wsKeep.root, adapter });
  assert.equal(receipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(receipt.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));
});

test('P3 stability: fetchGithubDesktopReleases retries transient network/5xx errors with strict bounds and never retries 4xx or relaxes validation', async () => {
  const qualified030 = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  const apiRelease = {
    tag_name: 'v0.3.0',
    draft: false,
    prerelease: false,
    assets: qualified030.release.asset_names.map((name) => ({
      name,
      browser_download_url: `https://release-assets.test/v0.3.0/${name}`,
    })),
  };

  // 1) Transient UND_ERR_CONNECT_TIMEOUT on list API attempt 1 AND HTTP 503 on host-contracts.json attempt 1 -> recovers cleanly!
  let listCalls = 0;
  let contractCalls = 0;
  const delays = [];
  const flakyFetch = async (url) => {
    if (url.includes('/releases')) {
      listCalls += 1;
      if (listCalls === 1) {
        const err = new TypeError('fetch failed');
        err.cause = { code: 'UND_ERR_CONNECT_TIMEOUT' };
        throw err;
      }
      return { ok: true, status: 200, headers: new Map(), json: async () => [apiRelease] };
    }
    if (url.endsWith('/host-contracts.json')) {
      contractCalls += 1;
      if (contractCalls === 1) {
        return { ok: false, status: 503, text: async () => 'service unavailable' };
      }
    }
    const name = url.split('/').pop();
    if (Object.prototype.hasOwnProperty.call(qualified030.release.assets, name)) {
      return { ok: true, status: 200, text: async () => qualified030.release.assets[name] };
    }
    return { ok: false, status: 404, text: async () => 'not found' };
  };
  const recovered = await fetchGithubDesktopReleases({
    repo: 's1366560/agi-stack-releases',
    token: '',
    fetchImpl: flakyFetch,
    maxAttempts: 3,
    baseDelayMs: 5,
    sleepImpl: async (ms) => { delays.push(ms); },
  });
  assert.equal(listCalls, 2);
  assert.equal(contractCalls, 2);
  assert.deepEqual(delays, [5, 5]);
  assert.equal(recovered.length, 1);
  assert.ok(recovered[0].assets['host-contracts.json']);
  assert.ok(recovered[0].assets['host-contracts.json.sig']);

  // 2) Persistent transport timeout exhausts bounded maxAttempts=3 and fails closed (throws).
  let persistentCalls = 0;
  await assert.rejects(
    () => fetchGithubDesktopReleases({
      repo: 's1366560/agi-stack-releases',
      token: '',
      maxAttempts: 3,
      baseDelayMs: 1,
      sleepImpl: async () => {},
      fetchImpl: async () => {
        persistentCalls += 1;
        const err = new TypeError('fetch failed');
        err.cause = { code: 'UND_ERR_CONNECT_TIMEOUT' };
        throw err;
      },
    }),
    /fetch failed|UND_ERR_CONNECT_TIMEOUT/i,
  );
  assert.equal(persistentCalls, 3);

  // 3) Deterministic HTTP 403 / 404 MUST NOT retry (fails immediately on attempt 1).
  let forbiddenCalls = 0;
  await assert.rejects(
    () => fetchGithubDesktopReleases({
      repo: 's1366560/agi-stack-releases',
      token: '',
      maxAttempts: 3,
      baseDelayMs: 1,
      sleepImpl: async () => {},
      fetchImpl: async () => {
        forbiddenCalls += 1;
        return { ok: false, status: 403, headers: new Map(), json: async () => ({}) };
      },
    }),
    /HTTP 403/,
  );
  assert.equal(forbiddenCalls, 1);

  // 4) Persistent transport failure on a required asset download also fails closed (throws after exact bound).
  let assetTimeoutCalls = 0;
  await assert.rejects(
    () => fetchGithubDesktopReleases({
      repo: 's1366560/agi-stack-releases',
      token: '',
      maxAttempts: 3,
      baseDelayMs: 1,
      sleepImpl: async () => {},
      fetchImpl: async (url) => {
        if (url.includes('/releases')) {
          return { ok: true, status: 200, headers: new Map(), json: async () => [apiRelease] };
        }
        if (url.endsWith('/host-contracts.json')) {
          assetTimeoutCalls += 1;
          const err = new TypeError('fetch failed');
          err.cause = { code: 'UND_ERR_CONNECT_TIMEOUT' };
          throw err;
        }
        const name = url.split('/').pop();
        return { ok: true, status: 200, text: async () => qualified030.release.assets[name] ?? '' };
      },
    }),
    /fetch failed|UND_ERR_CONNECT_TIMEOUT/i,
  );
  assert.equal(assetTimeoutCalls, 3);
});
