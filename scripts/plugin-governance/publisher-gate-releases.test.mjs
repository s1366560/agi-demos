// Offline release-repo, canonical v<semver> tag, and policy.package_overrides
// Client-First readiness regression tests for publisher-gate.mjs.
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
import { DESKTOP_REQUIRED_PLATFORMS, verifyClientReleaseReadiness } from './client-readiness.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import {
  DEFAULT_DESKTOP_RELEASE_REPO,
  evaluatePublisherGate,
  fetchGithubDesktopReleases,
  parseDesktopReleaseTag,
} from './publisher-gate.mjs';

function makeSignedDesktopRelease({
  version = '0.3.0',
  channel = 'stable',
  prerelease = false,
  hostApi = '0.2.0',
  maxSchemaVersion = '2.2',
  capabilities = ['execution:process'],
  serviceContracts = { bot: ['2.0.0', '2.1.0'] },
  serviceFingerprints = {},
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
        versions.map((v) => (
          typeof v === 'string'
            ? {
              service: svc,
              contract_version: v,
              ...(serviceFingerprints[svc] ? { fingerprint: serviceFingerprints[svc] } : {}),
              parallel: true,
            }
            : { service: svc, parallel: true, ...v }
        )),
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
      expected_sha256: 'be20cdb893be31779befeb4d0e853ea1cee8e7395c8e7218e013be6df5c5efd5',
      service_contracts: { bot: '^2.0.0' },
      verified_baselines: ['desktop-0.2.0'],
    },
    'agistack.bot@0.3.7': {
      expected_sha256: '2a4eabf7e134401f3ff80898c4f19be7d660079aef7596554a48268c31c0676d',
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

  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const inv0 = loadWorkspaceInventory(ws.root);
  const v2Index0 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv0.officialPlugins.map((p) => (
      p.id === 'agistack.bot'
        ? {
          id: p.id,
          version: '0.3.7',
          versions: [
            { version: '0.3.7', sha256: '2a4eabf7e134401f3ff80898c4f19be7d660079aef7596554a48268c31c0676d', contracts: { schema_version: p.schemaVersion, host_api: p.hostApiRange, service_contracts: { bot: '^2.0.0' } } },
            { version: '0.3.6', sha256: 'be20cdb893be31779befeb4d0e853ea1cee8e7395c8e7218e013be6df5c5efd5', contracts: { schema_version: p.schemaVersion, host_api: p.hostApiRange, service_contracts: { bot: '^2.0.0' } } },
          ],
        }
        : {
          id: p.id,
          version: p.version,
          versions: [{ version: p.version, contracts: { schema_version: p.schemaVersion, host_api: p.hostApiRange, required_capabilities: p.requiredCapabilities } }],
        }
    )),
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

  // 2) Release repo with real-shape v0.2.0 (missing host-contracts) + v0.3.0-beta.1 + draft v0.3.0 + unknown tag desktop-v0.3.0.
  const preReleases = await fetchGithubDesktopReleases({
    repo: DEFAULT_DESKTOP_RELEASE_REPO,
    token: '',
    fetchImpl: makeFetch([[
      toApiRelease(stable030.release, { tag_name: 'desktop-v0.3.0' }),
      toApiRelease(stable030.release, { draft: true }),
      toApiRelease(beta030.release),
      toApiRelease(realShape020.release),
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

  // 3) Release repo with qualified 6-platform stable v0.3.0 on page 2 -> POSITIVE READY!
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
  assert.equal(verifyClientReleaseReadiness({
    release: { ...stable030.release, tag: 'desktop-v0.3.0' },
    trustedKeys: allKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  }).code, 'BLOCK_CLIENT_TAG_INVALID');
  assert.equal(verifyClientReleaseReadiness({
    release: { ...stable030.release, tag: 'v0.3.1', version: '0.3.0' },
    trustedKeys: allKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  }).code, 'BLOCK_CLIENT_TAG_INVALID');
  assert.equal(verifyClientReleaseReadiness({
    release: stable030.release,
    trustedKeys: beta030.trustedKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['activation:on_tool'],
  }).code, 'BLOCK_CLIENT_SIGNATURE_INVALID');
});

test('P1 regression: evaluatePublisherGate merges wildcard and exact policy.package_overrides before Client-First readiness checks', (t) => {
  // Bot 0.4.0 manifest has NO compatibility.service_contracts (mirroring real repo agistack.bot@0.4.0);
  // its requirements (bot@^2.1.0, min_host_version=0.3.0, min_client_version=0.3.0) come from policy.package_overrides.
  const ws = createSyntheticWorkspace(t, { includeCurated: false, botVersion: '0.4.0' });
  const inv = loadWorkspaceInventory(ws.root);
  const v2WithOnly037 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv.officialPlugins.map((p) => {
      if (p.id === 'agistack.bot') {
        return {
          id: p.id,
          version: '0.3.7',
          versions: [
            {
              version: '0.3.7',
              sha256: '2a4eabf7e134401f3ff80898c4f19be7d660079aef7596554a48268c31c0676d',
              contracts: {
                schema_version: p.schemaVersion,
                host_api: p.hostApiRange,
                service_contracts: { bot: '^2.0.0' },
                required_capabilities: p.requiredCapabilities,
                verified_baselines: ['desktop-0.2.0'],
              },
            },
            {
              version: '0.3.6',
              sha256: 'be20cdb893be31779befeb4d0e853ea1cee8e7395c8e7218e013be6df5c5efd5',
              contracts: {
                schema_version: p.schemaVersion,
                host_api: p.hostApiRange,
                service_contracts: { bot: '^2.0.0' },
                required_capabilities: p.requiredCapabilities,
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
            required_capabilities: p.requiredCapabilities,
          },
        }],
      };
    }),
  };

  // 1) clientReleases=[] MUST BLOCK (never return READY) due to policy.package_overrides['agistack.bot@0.4.0']!
  const gateEmpty = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2WithOnly037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [],
    trustedClientKeys: {},
  });
  assert.equal(gateEmpty.status, 'BLOCKED');
  assert.deepEqual(gateEmpty.new_releases, ['agistack.bot@0.4.0']);
  assert.ok(gateEmpty.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_NOT_RELEASED'));

  // 2) Stable 0.2.5 client with bot@2.1.0 STILL fails min_client_version=0.3.0 from policy override!
  const client025 = makeSignedDesktopRelease({
    version: '0.2.5',
    channel: 'stable',
    prerelease: false,
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  const gateTooOldClient = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2WithOnly037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [client025.release],
    trustedClientKeys: client025.trustedKeys,
  });
  assert.equal(gateTooOldClient.status, 'BLOCKED');
  assert.ok(gateTooOldClient.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));

  // 3) Wildcard override (agistack.bot@*) adding required_capabilities is enforced!
  const policyWithWildcardCap = {
    ...DESKTOP_020_POLICY,
    package_overrides: {
      ...DESKTOP_020_POLICY.package_overrides,
      'agistack.bot@*': { required_capabilities: ['bot:bridge_v2'] },
    },
  };
  const client030NoCap = makeSignedDesktopRelease({
    version: '0.3.0',
    channel: 'stable',
    prerelease: false,
    capabilities: ['execution:process'],
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  const gateMissingWildcardCap = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2WithOnly037,
    policy: policyWithWildcardCap,
    clientReleases: [client030NoCap.release],
    trustedClientKeys: client030NoCap.trustedKeys,
  });
  assert.equal(gateMissingWildcardCap.status, 'BLOCKED');
  assert.ok(gateMissingWildcardCap.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));

  // 4) Qualified stable 0.3.0 satisfying bot@^2.1.0, min_client_version 0.3.0, and wildcard capability -> READY!
  const client030Ready = makeSignedDesktopRelease({
    version: '0.3.0',
    channel: 'stable',
    prerelease: false,
    capabilities: ['execution:process', 'bot:bridge_v2'],
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });
  const gateReady = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2WithOnly037,
    policy: policyWithWildcardCap,
    clientReleases: [client030Ready.release],
    trustedClientKeys: client030Ready.trustedKeys,
  });
  assert.equal(gateReady.status, 'READY');
  assert.equal(gateReady.blockers.length, 0);
});

test('P2 regression: verifyClientReleaseReadiness and evaluatePublisherGate require matching service fingerprint on the same contract entry', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false, botVersion: '0.4.0' });
  const botManifestPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  fs.writeFileSync(
    botManifestPath,
    `${fs.readFileSync(botManifestPath, 'utf8')}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  const inv = loadWorkspaceInventory(ws.root);
  const botPlugin = inv.byId.get('agistack.bot');
  const expectedFp = botPlugin.contractFingerprint;
  const wrongFp = `sha256:${'f'.repeat(64)}`;

  const v2At037 = {
    schema_version: 2,
    version: 2,
    host_releases: DESKTOP_020_POLICY.host_releases,
    packages: inv.officialPlugins.map((p) => {
      if (p.id === 'agistack.bot') {
        return {
          id: p.id,
          version: '0.3.7',
          versions: [
            {
              version: '0.3.7',
              sha256: '2a4eabf7e134401f3ff80898c4f19be7d660079aef7596554a48268c31c0676d',
              contracts: {
                schema_version: p.schemaVersion,
                host_api: p.hostApiRange,
                service_contracts: { bot: '^2.0.0' },
                required_capabilities: p.requiredCapabilities,
                verified_baselines: ['desktop-0.2.0'],
              },
            },
            {
              version: '0.3.6',
              sha256: 'be20cdb893be31779befeb4d0e853ea1cee8e7395c8e7218e013be6df5c5efd5',
              contracts: {
                schema_version: p.schemaVersion,
                host_api: p.hostApiRange,
                service_contracts: { bot: '^2.0.0' },
                required_capabilities: p.requiredCapabilities,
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
            required_capabilities: p.requiredCapabilities,
          },
        }],
      };
    }),
  };

  // 1) Desktop 0.3.0 advertises bot@2.1.0 with a DIFFERENT fingerprint -> MUST BLOCK!
  const wrongFpClient = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: [{ contract_version: '2.1.0', fingerprint: wrongFp }] },
  });
  const gateWrongFp = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [wrongFpClient.release],
    trustedClientKeys: wrongFpClient.trustedKeys,
  });
  assert.equal(gateWrongFp.status, 'BLOCKED');
  assert.ok(gateWrongFp.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));

  // 2) Desktop 0.3.0 advertises bot@2.0.0 with expectedFp AND bot@2.1.0 with wrongFp (split across entries) -> MUST BLOCK!
  const splitClient = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: {
      bot: [
        { contract_version: '2.0.0', fingerprint: expectedFp },
        { contract_version: '2.1.0', fingerprint: wrongFp },
      ],
    },
  });
  const gateSplit = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [splitClient.release],
    trustedClientKeys: splitClient.trustedKeys,
  });
  assert.equal(gateSplit.status, 'BLOCKED');
  assert.ok(gateSplit.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));

  // 3) Desktop 0.3.0 advertises bot@2.1.0 with missing fingerprint -> MUST BLOCK fail-closed!
  const missingFpClient = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: ['2.1.0'] },
  });
  const gateMissingFp = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [missingFpClient.release],
    trustedClientKeys: missingFpClient.trustedKeys,
  });
  assert.equal(gateMissingFp.status, 'BLOCKED');
  assert.ok(gateMissingFp.blockers.some((b) => b.plugin_id === 'agistack.bot' && b.code === 'BLOCK_CLIENT_CONTRACT_UNSATISFIED'));

  // 4) Desktop 0.3.0 advertises bot@2.1.0 with EXACT matching fingerprint -> READY!
  const exactClient = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: {
      bot: [
        { contract_version: '2.0.0', fingerprint: wrongFp },
        { contract_version: '2.1.0', fingerprint: expectedFp },
      ],
    },
  });
  const gateExact = evaluatePublisherGate({
    inventory: inv,
    v2Index: v2At037,
    policy: DESKTOP_020_POLICY,
    clientReleases: [exactClient.release],
    trustedClientKeys: exactClient.trustedKeys,
  });
  assert.equal(gateExact.status, 'READY');
  assert.equal(gateExact.blockers.length, 0);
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
    assets: [...qualified030.release.asset_names, ...Object.keys(qualified030.release.assets)].map((name) => ({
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
