// Regression acceptance tests for PR-C4 Client-First multi-cycle recovery,
// shared multi-plugin changeset atomicity, deferred initial plugins, and plan-hash binding.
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
import { buildSnapshotBaseline, loadBaseline } from './baseline.mjs';
import { detectChanges } from './change-detector.mjs';
import { loadChangesets } from './changesets.mjs';
import { DESKTOP_REQUIRED_PLATFORMS, verifyClientReleaseReadiness } from './client-readiness.mjs';
import { auditPluginContractChange } from './contract-audit.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { createSyntheticWorkspace, TRUSTED_KEY_ID } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { buildReleasePlan } from './version-planner.mjs';

function makeSignedDesktopRelease({
  version = '0.3.0',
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
    assets[`${name}.sig`] = signPayloadEd25519(Buffer.from(yaml, 'utf8'), pkcs8Der, '2026-12-23T12:00:00Z');
    for (const installer of files) {
      assetNames.push(installer);
      sumLines.push(`${'a'.repeat(64)}  ${installer}`);
    }
  }
  assets['SHA256SUMS.txt'] = `${sumLines.join('\n')}\n`;
  const hostContractsRaw = JSON.stringify({
    host_version: version,
    host_api: '0.2.0',
    max_schema_version: '2.2',
    capabilities,
    service_contracts: Object.fromEntries(
      Object.entries(serviceContracts).map(([svc, versions]) => [
        svc,
        versions.map((v) => (typeof v === 'string' ? { service: svc, contract_version: v, parallel: true } : { service: svc, parallel: true, ...v })),
      ]),
    ),
  });
  assets['host-contracts.json'] = hostContractsRaw;
  assets['host-contracts.json.sig'] = signPayloadEd25519(
    Buffer.from(hostContractsRaw, 'utf8'),
    pkcs8Der,
    '2026-12-23T12:00:00Z',
  );
  return {
    trustedKeys,
    release: {
      source: 'github_release',
      tag: `v${version}`,
      version,
      channel: 'stable',
      prerelease: false,
      draft: false,
      platforms: [...DESKTOP_REQUIRED_PLATFORMS],
      asset_names: assetNames,
      assets,
    },
  };
}

test('C7 regression: deferred baselines survive sibling publish, contract metadata persists across releases, and tampering plan contracts fails closed', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });

  const botManifestPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const botBaseRaw = fs.readFileSync(botManifestPath, 'utf8');
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n`,
    'utf8',
  );
  const inv0 = loadWorkspaceInventory(ws.root);
  const baseline0 = ws.buildBaseline({
    'agistack.bot': {
      contract_fingerprint: inv0.byId.get('agistack.bot').contractFingerprint,
      service_contracts: { bot: '^2.0.0' },
    },
  });

  // Batch 1: upgrade bot contract (^2.1.0) while shipping compatible agent-runtime fix on Desktop 0.2.0.
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  fs.appendFileSync(path.join(ws.root, 'plugins/agistack.agent-runtime/backend/src/lib.rs'), '\n// sibling fix\n');
  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Upgrade bot contract',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  ws.writeChangeset('cs-agent.json', {
    schema_version: 1,
    id: 'cs-agent',
    summary: 'Compatible sibling fix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', serviceContracts: { bot: ['2.0.0'] } });
  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline: baseline0, changesets: cs1 });
  const plan1 = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline: baseline0,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  applyReleasePlanTransaction({ repoRoot: ws.root, plan: plan1, dryRun: false });
  const adapter1 = createMockMarketAdapter({
    initialBaseline: baseline0,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const receipt1 = runPublishStateMachine({ repoRoot: ws.root, adapter: adapter1 });
  assert.equal(receipt1.state, PUBLISH_STATE.COMPLETED);

  // Deferred bot MUST retain its prior published content_digest so it does NOT turn into BLOCK_EMPTY_BUMP!
  const baseline1 = receipt1.updated_release_state;
  assert.equal(baseline1.packages['agistack.bot'].content_digest, baseline0.packages['agistack.bot'].content_digest);

  // Batch 2: Desktop 0.3.0 ships -> deferred bot MUST now plan & publish 0.4.0 cleanly!
  const inv2 = loadWorkspaceInventory(ws.root);
  const newClient = makeSignedDesktopRelease({ version: '0.3.0', serviceContracts: { bot: ['2.0.0', { contract_version: '2.1.0', fingerprint: inv2.byId.get('agistack.bot').contractFingerprint }] } });
  const graph2 = resolvePluginGraph(ws.root, inv2);
  const cs2 = loadChangesets(ws.root);
  const det2 = detectChanges({ inventory: inv2, graph: graph2, baseline: baseline1, changesets: cs2 });
  const plan2 = buildReleasePlan({
    inventory: inv2,
    graph: graph2,
    baseline: baseline1,
    changesets: cs2,
    detections: det2,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
  });
  assert.equal(plan2.status, 'READY');
  assert.equal(plan2.items.find((i) => i.plugin_id === 'agistack.bot').to_version, '0.4.0');

  applyReleasePlanTransaction({ repoRoot: ws.root, plan: plan2, dryRun: false });

  // Tampering required_service_contracts inside market/release-plan.json MUST fail verifyReleasePlan as PLAN_TAMPERED!
  const planFile = path.join(ws.root, 'market/release-plan.json');
  const origPlanRaw = fs.readFileSync(planFile, 'utf8');
  const tamperedPlan = JSON.parse(origPlanRaw);
  tamperedPlan.items.find((i) => i.plugin_id === 'agistack.bot').required_service_contracts = { bot: '^2.0.0' };
  fs.writeFileSync(planFile, JSON.stringify(tamperedPlan, null, 2));
  assert.equal(verifyReleasePlan({ repoRoot: ws.root, liveBaseline: baseline1 }).status, 'PLAN_TAMPERED');
  fs.writeFileSync(planFile, origPlanRaw);

  // Publish bot 0.4.0 cleanly and verify contract metadata persists into updated_release_state!
  const adapter2 = createMockMarketAdapter({
    initialBaseline: baseline1,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
  });
  const receipt2 = runPublishStateMachine({ repoRoot: ws.root, adapter: adapter2 });
  assert.equal(receipt2.state, PUBLISH_STATE.COMPLETED);
  const baseline2 = receipt2.updated_release_state;
  assert.equal(baseline2.packages['agistack.bot'].service_contracts.bot, '^2.1.0');
  assert.match(baseline2.packages['agistack.bot'].contract_fingerprint, /^sha256:[0-9a-f]{64}$/);

  // Batch 3: adding a new route without bumping bot contract MUST still be caught as BLOCK_UNDECLARED_CONTRACT_CHANGE!
  fs.writeFileSync(
    botManifestPath,
    fs.readFileSync(botManifestPath, 'utf8')
      .replace('"route:register:/usage"]', '"route:register:/usage", "route:register:/admin"]')
      + '\n[[routes]]\nmethod = "POST"\npath = "/admin"\n',
    'utf8',
  );
  const inv3 = loadWorkspaceInventory(ws.root);
  const audit3 = auditPluginContractChange({
    manifest: inv3.byId.get('agistack.bot').manifest,
    baselinePackage: baseline2.packages['agistack.bot'],
  });
  assert.equal(audit3.blocked, true);
  assert.equal(audit3.code, 'BLOCK_UNDECLARED_CONTRACT_CHANGE');
});

test('C6/C7 regression: shared multi-plugin changesets defer atomically and deferred initial plugins do not block compatible siblings', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });

  const botManifestPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const botBaseRaw = fs.readFileSync(botManifestPath, 'utf8');
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n`,
    'utf8',
  );
  const inv0 = loadWorkspaceInventory(ws.root);
  const baseline0 = ws.buildBaseline({
    'agistack.bot': {
      contract_fingerprint: inv0.byId.get('agistack.bot').contractFingerprint,
      service_contracts: { bot: '^2.0.0' },
    },
  });

  // 1) Shared multi-plugin changeset combining deferred bot + lsp defers BOTH atomically.
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  fs.appendFileSync(path.join(ws.root, 'apps/lsp-mcp/src/main.rs'), '\n// shared cs LSP change\n');
  ws.writeChangeset('cs-shared.json', {
    schema_version: 1,
    id: 'cs-shared',
    summary: 'Coordinated bot + lsp release',
    changes: [
      { plugin_id: 'agistack.bot', bump: 'minor' },
      { plugin_id: 'agistack.lsp', bump: 'patch' },
    ],
  });

  // 2) Brand-new initial plugin requiring a future capability (desktop:gpu) -> deferred with from_version=null.
  ws.write('plugins/agistack.gpu-demo/agistack-plugin.toml', [
    'schema_version = "2.1"',
    'id = "agistack.gpu-demo"',
    'name = "GPU Demo"',
    'version = "0.1.0"',
    '[compatibility]',
    'host_api = "^0.2.0"',
    'required_capabilities = ["desktop:gpu"]',
    '[runtime]',
    'kind = "declarative"',
  ].join('\n'));
  ws.writeChangeset('cs-gpu.json', {
    schema_version: 1,
    id: 'cs-gpu',
    summary: 'Initial GPU demo plugin',
    changes: [{ plugin_id: 'agistack.gpu-demo', bump: 'minor', initial: true }],
  });

  // 3) Independent compatible sibling agent-runtime in its own changeset MUST still publish cleanly!
  fs.appendFileSync(path.join(ws.root, 'plugins/agistack.agent-runtime/backend/src/lib.rs'), '\n// independent fix\n');
  ws.writeChangeset('cs-agent.json', {
    schema_version: 1,
    id: 'cs-agent',
    summary: 'Independent agent-runtime fix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  const oldClient = makeSignedDesktopRelease({
    version: '0.2.0',
    capabilities: ['execution:process'],
    serviceContracts: { bot: ['2.0.0'] },
  });
  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline: baseline0, changesets: cs1 });
  const plan1 = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline: baseline0,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });

  assert.equal(plan1.status, 'READY', JSON.stringify(plan1.blockers));
  assert.equal(plan1.items.find((i) => i.plugin_id === 'agistack.bot').action, 'deferred_waiting_for_client');
  const lspItem = plan1.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.equal(lspItem.action, 'deferred_waiting_for_client');
  assert.equal(lspItem.blocked_by_shared_changeset, 'cs-shared');
  const gpuItem = plan1.items.find((i) => i.plugin_id === 'agistack.gpu-demo');
  assert.equal(gpuItem.action, 'deferred_waiting_for_client');
  assert.equal(gpuItem.from_version, null);
  assert.equal(gpuItem.to_version, null);
  assert.equal(plan1.items.find((i) => i.plugin_id === 'agistack.agent-runtime').action, 'publish');

  applyReleasePlanTransaction({ repoRoot: ws.root, plan: plan1, dryRun: false });
  const verified1 = verifyReleasePlan({ repoRoot: ws.root, liveBaseline: baseline0 });
  assert.equal(verified1.valid, true, JSON.stringify(verified1.issues));

  const adapter1 = createMockMarketAdapter({
    initialBaseline: baseline0,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const receipt1 = runPublishStateMachine({ repoRoot: ws.root, adapter: adapter1 });
  assert.equal(receipt1.state, PUBLISH_STATE.COMPLETED);
  assert.equal(receipt1.published.length, 1);
  assert.equal(receipt1.published[0].plugin_id, 'agistack.agent-runtime');
  assert.equal(receipt1.updated_release_state.packages['agistack.gpu-demo'], undefined);

  // Now Desktop 0.3.0 with bot@2.1.0 + desktop:gpu ships -> bot, lsp, AND gpu-demo ALL resume with zero BLOCK_EMPTY_BUMP!
  const baseline1 = receipt1.updated_release_state;
  const inv2 = loadWorkspaceInventory(ws.root);
  const newClient = makeSignedDesktopRelease({
    version: '0.3.0',
    capabilities: ['execution:process', 'desktop:gpu'],
    serviceContracts: { bot: ['2.0.0', { contract_version: '2.1.0', fingerprint: inv2.byId.get('agistack.bot').contractFingerprint }] },
  });
  const graph2 = resolvePluginGraph(ws.root, inv2);
  const cs2 = loadChangesets(ws.root);
  const det2 = detectChanges({ inventory: inv2, graph: graph2, baseline: baseline1, changesets: cs2 });
  const plan2 = buildReleasePlan({
    inventory: inv2,
    graph: graph2,
    baseline: baseline1,
    changesets: cs2,
    detections: det2,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
  });
  assert.equal(plan2.status, 'READY', JSON.stringify(plan2.blockers));
  assert.equal(plan2.items.find((i) => i.plugin_id === 'agistack.bot').action, 'publish');
  assert.equal(plan2.items.find((i) => i.plugin_id === 'agistack.lsp').action, 'publish');
  assert.equal(plan2.items.find((i) => i.plugin_id === 'agistack.gpu-demo').action, 'publish');

  // Initial Schema 2.2 plugin with no service contracts or capabilities MUST still require Client readiness.
  const schema22Audit = auditPluginContractChange({
    manifest: {
      schema_version: '2.2',
      id: 'agistack.schema22-demo',
      name: 'Schema 2.2 Demo',
      version: '0.1.0',
      compatibility: { host_api: '^0.3.0', platforms: ['*'] },
      runtime: { kind: 'declarative' },
    },
    baselinePackage: null,
  });
  assert.equal(schema22Audit.requiresClientFirst, true);

  // Snapshot baseline MUST persist host_api so host_api upgrades trigger Client-First readiness.
  const snap = buildSnapshotBaseline(inv0, resolvePluginGraph(ws.root, inv0));
  assert.equal(snap.packages['agistack.bot'].host_api, '^0.2.0');

  // Deferring a stable workspace plugin when a higher prerelease exists MUST retain the stable track (0.3.6).
  const dualTrackWs = createSyntheticWorkspace(t, { includeCurated: false });
  const dualBotPath = path.join(dualTrackWs.root, 'plugins/agistack.bot/agistack-plugin.toml');
  const dualBotBase = fs.readFileSync(dualBotPath, 'utf8');
  fs.writeFileSync(
    dualBotPath,
    `${dualBotBase}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n`,
    'utf8',
  );
  const dualInv0 = loadWorkspaceInventory(dualTrackWs.root);
  const dualBaseline = dualTrackWs.buildBaseline({
    'agistack.bot': {
      latest_stable_version: '0.3.6',
      latest_prerelease_version: '0.4.0-beta.1',
      exported_versions: ['0.3.6', '0.4.0-beta.1'],
      contract_fingerprint: dualInv0.byId.get('agistack.bot').contractFingerprint,
      service_contracts: { bot: '^2.0.0' },
    },
  });
  fs.writeFileSync(
    dualBotPath,
    `${dualBotBase}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  fs.appendFileSync(path.join(dualTrackWs.root, 'plugins/agistack.agent-runtime/backend/src/lib.rs'), '\n// dual track sibling\n');
  dualTrackWs.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Bot 0.4.0',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  dualTrackWs.writeChangeset('cs-agent.json', {
    schema_version: 1,
    id: 'cs-agent',
    summary: 'Sibling fix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const dualInv1 = loadWorkspaceInventory(dualTrackWs.root);
  const dualGraph1 = resolvePluginGraph(dualTrackWs.root, dualInv1);
  const dualCs1 = loadChangesets(dualTrackWs.root);
  const dualDet1 = detectChanges({ inventory: dualInv1, graph: dualGraph1, baseline: dualBaseline, changesets: dualCs1 });
  const dualPlan = buildReleasePlan({
    inventory: dualInv1,
    graph: dualGraph1,
    baseline: dualBaseline,
    changesets: dualCs1,
    detections: dualDet1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const dualBotItem = dualPlan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(dualBotItem.action, 'deferred_waiting_for_client');
  assert.equal(dualBotItem.to_version, '0.3.6');
  applyReleasePlanTransaction({ repoRoot: dualTrackWs.root, plan: dualPlan, dryRun: false });
  const dualVerified = verifyReleasePlan({ repoRoot: dualTrackWs.root, liveBaseline: dualBaseline });
  assert.equal(dualVerified.valid, true, JSON.stringify(dualVerified.issues));

  // Published deferred plugin whose workspace version was manually bumped (strictNoManualVersionBump=false)
  // MUST have its version metadata reconciled back to the retained published version so an
  // independently publishing sibling passes verifyReleasePlan cleanly.
  const driftWs = createSyntheticWorkspace(t, { includeCurated: false });
  const driftInv0 = loadWorkspaceInventory(driftWs.root);
  const driftBaseline = driftWs.buildBaseline({
    'agistack.bot': {
      latest_stable_version: '0.3.6',
      exported_versions: ['0.3.6'],
      contract_fingerprint: driftInv0.byId.get('agistack.bot').contractFingerprint,
    },
  });
  const bumpBotFiles = [
    'plugins/agistack.bot/agistack-plugin.toml',
    'plugins/agistack.bot/backend/Cargo.toml',
    'plugins/agistack.bot/ui/package.json',
  ];
  for (const rel of bumpBotFiles) {
    const abs = path.join(driftWs.root, rel);
    if (!fs.existsSync(abs)) continue;
    fs.writeFileSync(abs, fs.readFileSync(abs, 'utf8').replaceAll('0.3.6', '0.3.7'), 'utf8');
  }
  const driftLockPath = path.join(driftWs.root, 'Cargo.lock');
  if (fs.existsSync(driftLockPath)) {
    fs.writeFileSync(
      driftLockPath,
      fs.readFileSync(driftLockPath, 'utf8').replace(
        /(\[\[package\]\]\s*\nname = "agistack-bot"\s*\nversion = ")0\.3\.6(")/,
        '$10.3.7$2',
      ),
      'utf8',
    );
  }
  const driftBotManifest = path.join(driftWs.root, 'plugins/agistack.bot/agistack-plugin.toml');
  fs.writeFileSync(
    driftBotManifest,
    fs.readFileSync(driftBotManifest, 'utf8').replace(
      'host_api = "^0.2.0"',
      'host_api = "^0.2.0"\nrequired_capabilities = ["desktop:gpu-accel"]',
    ),
    'utf8',
  );
  fs.appendFileSync(path.join(driftWs.root, 'plugins/agistack.agent-runtime/backend/src/lib.rs'), '\n// sibling ok\n');
  driftWs.writeChangeset('cs-bot-cap.json', {
    schema_version: 1,
    id: 'cs-bot-cap',
    summary: 'Bot needs unavailable GPU capability',
    changes: [{ plugin_id: 'agistack.bot', bump: 'patch' }],
  });
  driftWs.writeChangeset('cs-agent-ok.json', {
    schema_version: 1,
    id: 'cs-agent-ok',
    summary: 'Compatible sibling patch',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });
  const driftInv1 = loadWorkspaceInventory(driftWs.root);
  const driftGraph1 = resolvePluginGraph(driftWs.root, driftInv1);
  const driftCs1 = loadChangesets(driftWs.root);
  const driftDet1 = detectChanges({ inventory: driftInv1, graph: driftGraph1, baseline: driftBaseline, changesets: driftCs1 });
  const driftPlan = buildReleasePlan({
    inventory: driftInv1,
    graph: driftGraph1,
    baseline: driftBaseline,
    changesets: driftCs1,
    detections: driftDet1,
    mode: 'plan',
    enforceContractAudit: true,
    strictNoManualVersionBump: false,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  assert.equal(driftPlan.status, 'READY', JSON.stringify(driftPlan.blockers));
  const driftBotItem = driftPlan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(driftBotItem.action, 'deferred_waiting_for_client');
  assert.equal(driftBotItem.to_version, '0.3.6');
  applyReleasePlanTransaction({ repoRoot: driftWs.root, plan: driftPlan, dryRun: false });
  const driftVerified = verifyReleasePlan({ repoRoot: driftWs.root, liveBaseline: driftBaseline });
  assert.equal(driftVerified.valid, true, JSON.stringify(driftVerified.issues));
  assert.equal(loadWorkspaceInventory(driftWs.root).byId.get('agistack.bot').version, '0.3.6');

  // Generated DSH v1 and v2 index baselines MUST extract compatibility.host_api and
  // v2 contracts metadata so host_api / schema / fingerprint upgrades trigger Client-First gating.
  const idxV1Path = path.join(driftWs.root, 'index.v1.json');
  fs.writeFileSync(idxV1Path, JSON.stringify({
    version: 1,
    packages: [{
      id: 'agistack.bot',
      engine_range: '^0.2.0',
      versions: [{
        version: '0.3.6',
        compatibility: { host_api: '^0.2.0', platforms: ['*'] },
        sha256: 'a'.repeat(64),
        signer_key_id: TRUSTED_KEY_ID,
        prerelease: false,
      }],
    }],
  }, null, 2));
  const v1Base = loadBaseline(idxV1Path, { trustedKeyIds: [TRUSTED_KEY_ID] });
  assert.equal(v1Base.packages['agistack.bot'].host_api, '^0.2.0');
  const hostUpgradeAudit = auditPluginContractChange({
    manifest: {
      id: 'agistack.bot',
      schema_version: '2.1',
      compatibility: { host_api: '^0.3.0' },
      runtime: { kind: 'wasm_module', parallel: true },
      permissions: { required: [] },
      routes: [],
    },
    baselinePackage: v1Base.packages['agistack.bot'],
  });
  assert.equal(hostUpgradeAudit.requiresClientFirst, true);

  const idxV2Path = path.join(driftWs.root, 'index.v2.json');
  fs.writeFileSync(idxV2Path, JSON.stringify({
    version: 2,
    packages: [{
      id: 'agistack.bot',
      versions: [{
        version: '0.3.7',
        compatibility: { host_api: '^0.2.0', platforms: ['*'] },
        contracts: {
          schema_version: '2.1',
          host_api: '^0.2.0',
          service_contracts: { bot: '^2.0.0' },
          service_fingerprints: { bot: `sha256:${'b'.repeat(64)}` },
          required_capabilities: ['execution:process'],
        },
        sha256: 'c'.repeat(64),
        signer_key_id: TRUSTED_KEY_ID,
        prerelease: false,
      }],
    }],
  }, null, 2));
  const v2Base = loadBaseline(idxV2Path, { trustedKeyIds: [TRUSTED_KEY_ID] });
  assert.equal(v2Base.packages['agistack.bot'].host_api, '^0.2.0');
  assert.equal(v2Base.packages['agistack.bot'].schema_version, '2.1');
  assert.deepEqual(v2Base.packages['agistack.bot'].service_contracts, { bot: '^2.0.0' });
  assert.equal(v2Base.packages['agistack.bot'].contract_fingerprint, `sha256:${'b'.repeat(64)}`);
  assert.deepEqual(v2Base.packages['agistack.bot'].required_capabilities, ['execution:process']);

  // Mix-and-match attack: transplanting a validly signed 0.3.0 host-contracts.json + .sig
  // onto a 0.2.0 Client release MUST fail closed with BLOCK_CLIENT_SIGNATURE_INVALID.
  const gpuClient = makeSignedDesktopRelease({
    version: '0.3.0',
    botContracts: ['2.1.0', '2.0.0'],
    capabilities: ['execution:process', 'desktop:gpu-accel'],
  });
  const sharedKeys = { ...oldClient.trustedKeys, ...gpuClient.trustedKeys };
  const mixedRelease = {
    ...oldClient.release,
    assets: {
      ...oldClient.release.assets,
      'host-contracts.json': gpuClient.release.assets['host-contracts.json'],
      'host-contracts.json.sig': gpuClient.release.assets['host-contracts.json.sig'],
    },
  };
  const mixedCheck = verifyClientReleaseReadiness({
    release: mixedRelease,
    trustedKeys: sharedKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['desktop:gpu-accel'],
  });
  assert.equal(mixedCheck.ready, false);
  assert.equal(mixedCheck.code, 'BLOCK_CLIENT_SIGNATURE_INVALID');

  // Even when release.version is omitted, manifests and host-contracts.json must agree on version.
  const versionlessMixed = { ...mixedRelease, version: undefined };
  const versionlessCheck = verifyClientReleaseReadiness({
    release: versionlessMixed,
    trustedKeys: sharedKeys,
    requiredChannel: 'stable',
    requiredCapabilities: ['desktop:gpu-accel'],
  });
  assert.equal(versionlessCheck.ready, false);
  assert.equal(versionlessCheck.code, 'BLOCK_CLIENT_SIGNATURE_INVALID');

  // Published plugin previously omitting optional compatibility.host_api that adds
  // a nonempty host_api requirement MUST trigger Client-First gating (not bypass it).
  const addHostApiWs = createSyntheticWorkspace(t, { includeCurated: false });
  const addBotManifestPath = path.join(addHostApiWs.root, 'plugins/agistack.bot/agistack-plugin.toml');
  fs.writeFileSync(
    addBotManifestPath,
    fs.readFileSync(addBotManifestPath, 'utf8').replace('host_api = "^0.2.0"\n', ''),
    'utf8',
  );
  const addInv0 = loadWorkspaceInventory(addHostApiWs.root);
  const addSnapBase = buildSnapshotBaseline(addInv0, resolvePluginGraph(addHostApiWs.root, addInv0));
  assert.equal(addSnapBase.packages['agistack.bot'].host_api, undefined);

  fs.writeFileSync(
    addBotManifestPath,
    fs.readFileSync(addBotManifestPath, 'utf8').replace('[compatibility]\n', '[compatibility]\nhost_api = "^0.2.0"\n'),
    'utf8',
  );
  addHostApiWs.writeChangeset('cs-add-host-api.json', {
    schema_version: 1,
    id: 'cs-add-host-api',
    summary: 'Add host_api requirement',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  const addInv1 = loadWorkspaceInventory(addHostApiWs.root);
  const addGraph1 = resolvePluginGraph(addHostApiWs.root, addInv1);
  const addCs1 = loadChangesets(addHostApiWs.root);
  const addDet1 = detectChanges({ inventory: addInv1, graph: addGraph1, baseline: addSnapBase, changesets: addCs1 });
  const addPlan = buildReleasePlan({
    inventory: addInv1,
    graph: addGraph1,
    baseline: addSnapBase,
    changesets: addCs1,
    detections: addDet1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [],
    trustedClientKeys: {},
  });
  const addBotItem = addPlan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(addBotItem.requires_client_first, true);
  assert.equal(addBotItem.action, 'deferred_waiting_for_client');
});

test('implicit execution:process capability adoption triggers client-first gating', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const lspManifestPath = path.join(ws.root, 'plugins/agistack.lsp/agistack-plugin.toml');
  // Start on Schema 2.2 in-process (no explicit required_capabilities, no service_contracts).
  fs.writeFileSync(
    lspManifestPath,
    fs.readFileSync(lspManifestPath, 'utf8').replace('schema_version = "2.1"', 'schema_version = "2.2"'),
    'utf8',
  );
  const inv0 = loadWorkspaceInventory(ws.root);
  const base0 = buildSnapshotBaseline(inv0, resolvePluginGraph(ws.root, inv0));
  assert.equal(base0.packages['agistack.lsp'].required_capabilities, undefined);

  // Switch to execution = "process" + activation = "on_request" without explicitly
  // listing required_capabilities = ["execution:process"].
  fs.writeFileSync(
    lspManifestPath,
    fs.readFileSync(lspManifestPath, 'utf8').replace(
      '[runtime]\nkind = "mcp"\nparallel = true',
      '[runtime]\nkind = "mcp"\nparallel = true\nexecution = "process"\nactivation = "on_request"',
    ),
    'utf8',
  );
  ws.writeChangeset('cs-process-exec.json', {
    schema_version: 1,
    id: 'cs-process-exec',
    summary: 'Adopt process execution mode',
    changes: [{ plugin_id: 'agistack.lsp', bump: 'minor' }],
  });

  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline: base0, changesets: cs1 });

  const planNoClient = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline: base0,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [],
    trustedClientKeys: {},
  });
  const lspDeferred = planNoClient.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.deepEqual(lspDeferred.required_capabilities, ['execution:process']);
  assert.equal(lspDeferred.requires_client_first, true);
  assert.equal(lspDeferred.action, 'deferred_waiting_for_client');

  // Once a signed Client release advertising execution:process is ready, it publishes.
  const readyClient = makeSignedDesktopRelease({
    version: '0.3.0',
    botContracts: ['2.1.0', '2.0.0'],
    capabilities: ['execution:process'],
  });
  const planReady = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline: base0,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [readyClient.release],
    trustedClientKeys: readyClient.trustedKeys,
  });
  const lspReady = planReady.items.find((i) => i.plugin_id === 'agistack.lsp');
  assert.equal(lspReady.action, 'publish');
  assert.equal(lspReady.satisfied_by_client_version, '0.3.0');
});

test('constrained optional dependency on a deferred plugin defers dependent without blocking independent siblings', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });
  const inv0 = loadWorkspaceInventory(ws.root);
  const base0 = buildSnapshotBaseline(inv0, resolvePluginGraph(ws.root, inv0));

  // agent-runtime upgrades schema_version 2.1 -> 2.2 (requires client-first, deferred at 0.3.13).
  const arPath = path.join(ws.root, 'plugins/agistack.agent-runtime/agistack-plugin.toml');
  fs.writeFileSync(
    arPath,
    fs.readFileSync(arPath, 'utf8').replace('schema_version = "2.1"', 'schema_version = "2.2"'),
    'utf8',
  );
  // bot declares a constrained optional dependency >=0.4.0 on agent-runtime (not satisfied by 0.3.13).
  const botPath = path.join(ws.root, 'plugins/agistack.bot/agistack-plugin.toml');
  fs.writeFileSync(
    botPath,
    `${fs.readFileSync(botPath, 'utf8')}\n[[dependencies]]\ntarget = "agistack.agent-runtime"\noptional = true\nversion_range = ">=0.4.0"\n`,
    'utf8',
  );
  // lsp is an independent compatible patch (plus an unconstrained optional dep on agent-runtime).
  const lspPath = path.join(ws.root, 'plugins/agistack.lsp/agistack-plugin.toml');
  fs.writeFileSync(
    lspPath,
    `${fs.readFileSync(lspPath, 'utf8')}\n[[dependencies]]\ntarget = "agistack.agent-runtime"\noptional = true\n`,
    'utf8',
  );
  ws.writeChangeset('cs-ar.json', {
    schema_version: 1,
    id: 'cs-ar',
    summary: 'Agent runtime schema 2.2 upgrade',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'minor' }],
  });
  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Bot optional >=0.4.0 dep on agent-runtime',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  ws.writeChangeset('cs-lsp.json', {
    schema_version: 1,
    id: 'cs-lsp',
    summary: 'Independent LSP compatible patch',
    changes: [{ plugin_id: 'agistack.lsp', bump: 'patch' }],
  });

  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline: base0, changesets: cs1 });
  const plan = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline: base0,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    enforceContractAudit: true,
    clientReleases: [],
    trustedClientKeys: {},
  });

  assert.deepEqual(plan.blockers, []);
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.agent-runtime').action, 'deferred_waiting_for_client');
  const botItem = plan.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(botItem.action, 'deferred_waiting_for_client');
  assert.equal(botItem.blocked_by_dependency, 'agistack.agent-runtime');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.lsp').action, 'publish');
});
