// TDD acceptance suite for PR-C4:
// - C1: Canonical authorization contract fingerprint (byte-identical to Rust)
// - C2: Undeclared service contract change hard-blocked; non-contract patch allowed
// - C3: PR CI green / draft release NEVER unlocks; deferred plugin keeps changeset while compatible plugin ships
// - C4: Partial Desktop release (5/6 platforms) blocked; beta Desktop unlocks prerelease ONLY, blocks stable
// - C5: Real Ed25519 signed 6-platform Desktop release unlocks deferred plugin; tampered signature blocked
// - C6: Transitive dependency deferral (plugin depending on deferred plugin waits too, then unlocks together)
// - C7: End-to-end publish state machine CHECK_CLIENT_READINESS + dual-index atomic abort
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  UNIFIED_MANIFEST_NAMES,
  computeEd25519KeyId,
  extractRawPublicKeyFromPkcs8,
  signPayloadEd25519,
} from '../desktop-update-manifest.mjs';
import { detectChanges } from './change-detector.mjs';
import { loadChangesets } from './changesets.mjs';
import {
  DESKTOP_REQUIRED_PLATFORMS,
  verifyClientReleaseReadiness,
} from './client-readiness.mjs';
import {
  auditPluginContractChange,
  computeAuthorizationContractFingerprint,
} from './contract-audit.mjs';
import { resolvePluginGraph } from './dependency-graph.mjs';
import { createSyntheticWorkspace } from './fixtures.mjs';
import { loadWorkspaceInventory } from './inventory.mjs';
import { createMockMarketAdapter } from './mock-market.mjs';
import { verifyReleasePlan } from './plan-validator.mjs';
import { PUBLISH_STATE, runPublishStateMachine } from './publish-state-machine.mjs';
import { applyReleasePlanTransaction } from './tx-sync.mjs';
import { buildReleasePlan } from './version-planner.mjs';

function makeSignedDesktopRelease({
  version = '0.3.0',
  prerelease = false,
  draft = false,
  source = 'github_release',
  platforms = [...DESKTOP_REQUIRED_PLATFORMS],
  hostApi = '0.2.0',
  maxSchemaVersion = '2.2',
  capabilities = ['execution:process'],
  serviceContracts = { bot: ['2.0.0', '2.1.0'] },
  tamperManifestSig = false,
  omitManifest = null,
  omitInstaller = null,
  omitChecksumFor = null,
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
    if (name === omitManifest) continue;
    const files = filesByManifest[name];
    const filesYaml = files.map((u) => `  - url: ${u}\n    sha512: abc123==`).join('\n');
    const yaml = `version: ${version}\nfiles:\n${filesYaml}\n`;
    const bytes = Buffer.from(yaml, 'utf8');
    assets[name] = yaml;
    let sig = signPayloadEd25519(bytes, pkcs8Der, '2026-12-23T12:00:00Z');
    if (tamperManifestSig && name === 'latest-mac.yml') {
      const parsed = JSON.parse(sig);
      parsed.signature = Buffer.alloc(64, 7).toString('base64');
      sig = JSON.stringify(parsed);
    }
    assets[`${name}.sig`] = sig;
    for (const installer of files) {
      if (installer !== omitInstaller) assetNames.push(installer);
      if (installer !== omitChecksumFor) sumLines.push(`${'a'.repeat(64)}  ${installer}`);
    }
  }
  assets['SHA256SUMS.txt'] = `${sumLines.join('\n')}\n`;

  const hostContractsDoc = {
    host_version: version,
    host_api: hostApi,
    max_schema_version: maxSchemaVersion,
    capabilities,
    service_contracts: Object.fromEntries(
      Object.entries(serviceContracts).map(([svc, versions]) => [
        svc,
        versions.map((v) => (typeof v === 'string' ? { service: svc, contract_version: v, parallel: true } : v)),
      ]),
    ),
  };
  const hostContractsRaw = JSON.stringify(hostContractsDoc);
  assets['host-contracts.json'] = hostContractsRaw;
  assets['host-contracts.json.sig'] = signPayloadEd25519(
    Buffer.from(hostContractsRaw, 'utf8'),
    pkcs8Der,
    '2026-12-23T12:00:00Z',
  );

  return {
    trustedKeys,
    release: {
      source,
      tag: `desktop-v${version}`,
      version,
      channel: prerelease ? 'beta' : 'stable',
      prerelease,
      draft,
      platforms,
      asset_names: assetNames,
      assets,
    },
  };
}

function makeBotManifest(version, withUsageRoute = false) {
  const routes = [
    {
      method: 'GET',
      path: '/status',
      auth: 'required',
      permission: 'agistack.bot:use',
      response_mode: 'unary',
      description: 'Get status',
      request_schema: null,
      response_schema: null,
    },
  ];
  const required = ['event:request:host.service.bot', 'route:register:/status'];
  if (withUsageRoute) {
    routes.push({
      method: 'GET',
      path: '/usage',
      auth: 'required',
      permission: 'agistack.bot:use',
      response_mode: 'unary',
      description: 'Get usage',
      request_schema: null,
      response_schema: null,
    });
    required.push('route:register:/usage');
  }
  return {
    schema_version: '2.1',
    id: 'agistack.bot',
    name: 'Bot',
    version,
    description: 'Bot plugin',
    multi_instance: false,
    compatibility: { host_api: '^0.2.0', platforms: ['*'] },
    runtime: {
      kind: 'wasm_module',
      parallel: true,
      entry: 'backend/plugin.wasm',
      tools: [],
      allowed_host_tools: [],
      mcp_servers: [],
    },
    dependencies: [],
    provides: [],
    permissions: { required, optional: [], declares: [] },
    events: { metadata_only_topics: [], publishes: [], subscribes: [], handles: [], intercepts: [] },
    routes,
    settings: { scope: 'tenant', schema: null, defaults: {}, secret_fields: [], ui_schema: {} },
  };
}

test('C1: canonical authorization fingerprint ignores cosmetic metadata and reacts to route/grant changes', () => {
  const m036 = makeBotManifest('0.3.6', false);
  const m037 = makeBotManifest('0.3.7', false);
  m037.name = 'Bot Renamed';
  m037.description = 'Updated marketing text';
  m037.routes[0].description = 'Updated route copy';
  m037.settings.defaults = { theme: 'dark' };
  m037.permissions.optional = ['ui:notify'];

  const fp036 = computeAuthorizationContractFingerprint(m036);
  const fp037 = computeAuthorizationContractFingerprint(m037);
  assert.match(fp036, /^sha256:[0-9a-f]{64}$/);
  // Exact cross-language golden vector verified against Rust
  // `crates/runtime/src/host_capabilities.rs::authorization_contract_fingerprint`.
  assert.equal(fp036, 'sha256:1268e295a9bdeae64d3d3a47632331d86c9f32bf7f980ddff4c9406308c24804');
  assert.equal(fp036, fp037);

  const m040 = makeBotManifest('0.4.0', true);
  const fp040 = computeAuthorizationContractFingerprint(m040);
  assert.notEqual(fp036, fp040);
});

test('C2: undeclared service contract change is hard-blocked while non-contract change needs no client-first', () => {
  const m036 = makeBotManifest('0.3.6', false);
  const fp036 = computeAuthorizationContractFingerprint(m036);
  const baselinePkg = {
    contract_fingerprint: fp036,
    service_contracts: { bot: '^2.0.0' },
  };

  // Non-contract patch (0.3.6 -> 0.3.7): identical fingerprint, no client-first required.
  const m037 = makeBotManifest('0.3.7', false);
  m037.compatibility.service_contracts = { bot: '^2.0.0' };
  const okRes = auditPluginContractChange({ manifest: m037, baselinePackage: baselinePkg });
  assert.equal(okRes.blocked, false);
  assert.equal(okRes.contractChanged, false);
  assert.equal(okRes.requiresClientFirst, false);

  // Adding routes/grants without bumping service_contracts.bot MUST fail closed.
  const m040MissingBump = makeBotManifest('0.4.0', true);
  m040MissingBump.compatibility.service_contracts = { bot: '^2.0.0' };
  const badRes = auditPluginContractChange({ manifest: m040MissingBump, baselinePackage: baselinePkg });
  assert.equal(badRes.blocked, true);
  assert.equal(badRes.code, 'BLOCK_UNDECLARED_CONTRACT_CHANGE');

  // Properly bumping service_contracts.bot to ^2.1.0 passes audit and marks requiresClientFirst=true.
  const m040Declared = makeBotManifest('0.4.0', true);
  m040Declared.compatibility.service_contracts = { bot: '^2.1.0' };
  const goodRes = auditPluginContractChange({ manifest: m040Declared, baselinePackage: baselinePkg });
  assert.equal(goodRes.blocked, false);
  assert.equal(goodRes.contractChanged, true);
  assert.equal(goodRes.requiresClientFirst, true);
});

test('C3/C4/C5: Client-First readiness rejects PR CI, draft, partial platforms, beta-for-stable, and bad sigs, and unlocks on real signed 6-platform release', () => {
  const req = {
    requiredChannel: 'stable',
    requiredContracts: { bot: '^2.1.0' },
    requiredHostApi: '^0.2.0',
    requiredSchemaVersion: '2.1',
    requiredCapabilities: ['execution:process'],
  };

  // PR CI green is NEVER release readiness.
  const prCi = makeSignedDesktopRelease({ source: 'pr_ci' });
  assert.equal(verifyClientReleaseReadiness({ ...req, release: prCi.release, trustedKeys: prCi.trustedKeys }).code, 'BLOCK_CLIENT_NOT_RELEASED');

  // Draft release is rejected.
  const draft = makeSignedDesktopRelease({ draft: true });
  assert.equal(verifyClientReleaseReadiness({ ...req, release: draft.release, trustedKeys: draft.trustedKeys }).code, 'BLOCK_CLIENT_DRAFT_RELEASE');

  // Partial 5/6 platforms (missing windows-aarch64) is rejected.
  const partial = makeSignedDesktopRelease({
    platforms: DESKTOP_REQUIRED_PLATFORMS.filter((p) => p !== 'windows-aarch64'),
  });
  const partialRes = verifyClientReleaseReadiness({ ...req, release: partial.release, trustedKeys: partial.trustedKeys });
  assert.equal(partialRes.ready, false);
  assert.equal(partialRes.code, 'BLOCK_CLIENT_PARTIAL_PLATFORMS');

  // Beta Desktop release unlocks beta/prerelease plugin ONLY, never stable plugin.
  const beta = makeSignedDesktopRelease({ version: '0.3.0-beta.1', prerelease: true });
  assert.equal(verifyClientReleaseReadiness({ ...req, requiredChannel: 'stable', release: beta.release, trustedKeys: beta.trustedKeys }).code, 'BLOCK_CLIENT_CHANNEL_MISMATCH');
  assert.equal(verifyClientReleaseReadiness({ ...req, requiredChannel: 'beta', release: beta.release, trustedKeys: beta.trustedKeys }).ready, true);

  // Tampered Ed25519 manifest signature is rejected.
  const tampered = makeSignedDesktopRelease({ tamperManifestSig: true });
  assert.equal(verifyClientReleaseReadiness({ ...req, release: tampered.release, trustedKeys: tampered.trustedKeys }).code, 'BLOCK_CLIENT_SIGNATURE_INVALID');

  // Missing one of the 5 update manifests is rejected.
  const missingManifest = makeSignedDesktopRelease({ omitManifest: 'latest-linux-arm64.yml' });
  assert.equal(verifyClientReleaseReadiness({ ...req, release: missingManifest.release, trustedKeys: missingManifest.trustedKeys }).code, 'BLOCK_CLIENT_ASSETS_INCOMPLETE');

  // Genuine signed 6-platform stable Desktop 0.3.0 release with bot@2.1.0 passes.
  const valid = makeSignedDesktopRelease({ version: '0.3.0', prerelease: false });
  const ok = verifyClientReleaseReadiness({ ...req, release: valid.release, trustedKeys: valid.trustedKeys });
  assert.equal(ok.ready, true);
  assert.equal(ok.client_version, '0.3.0');

  // Even when release.platforms claims all 6 platforms, omitting a real installer or checksum MUST fail closed.
  const missingWinArmBinary = makeSignedDesktopRelease({
    version: '0.3.0',
    omitInstaller: 'AGI-Stack-Setup-0.3.0-arm64.exe',
  });
  assert.equal(
    verifyClientReleaseReadiness({ ...req, release: missingWinArmBinary.release, trustedKeys: missingWinArmBinary.trustedKeys }).code,
    'BLOCK_CLIENT_PARTIAL_PLATFORMS',
  );
  const missingLinuxSum = makeSignedDesktopRelease({
    version: '0.3.0',
    omitChecksumFor: 'AGI-Stack-0.3.0-linux-arm64.AppImage',
  });
  assert.equal(
    verifyClientReleaseReadiness({ ...req, release: missingLinuxSum.release, trustedKeys: missingLinuxSum.trustedKeys }).code,
    'BLOCK_CLIENT_PARTIAL_PLATFORMS',
  );
});

test('C3/C6: deferred contract-upgrading plugin + transitive dependent wait while compatible sibling ships independently', (t) => {
  const ws = createSyntheticWorkspace(t, { includeCurated: false });

  // Seed agistack.bot with initial bot@2.0.0 authorization contract.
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

  // 1) Upgrade agistack.bot contract to bot ^2.1.0 (+/usage route -> 0.4.0).
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  // 2) Make agistack.lsp depend on agistack.bot >= 0.4.0 (C6 transitive dependent!).
  const lspManifestPath = path.join(ws.root, 'plugins/agistack.lsp/agistack-plugin.toml');
  const lspBaseRaw = fs.readFileSync(lspManifestPath, 'utf8');
  fs.writeFileSync(
    lspManifestPath,
    `${lspBaseRaw}\n[[dependencies]]\ntarget = "agistack.bot"\noptional = false\nversion_range = ">=0.4.0"\n`,
    'utf8',
  );
  // 3) Edit agistack.agent-runtime (compatible sibling with no contract upgrade).
  fs.appendFileSync(path.join(ws.root, 'plugins/agistack.agent-runtime/backend/src/lib.rs'), '\n// compatible fix\n');

  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Upgrade bot contract to ^2.1.0',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  ws.writeChangeset('cs-lsp.json', {
    schema_version: 1,
    id: 'cs-lsp',
    summary: 'Adopt bot 0.4.0 features in lsp',
    changes: [{ plugin_id: 'agistack.lsp', bump: 'minor' }],
  });
  ws.writeChangeset('cs-agent.json', {
    schema_version: 1,
    id: 'cs-agent',
    summary: 'Compatible agent-runtime bugfix',
    changes: [{ plugin_id: 'agistack.agent-runtime', bump: 'patch' }],
  });

  // Only Desktop 0.2.0 (bot@2.0.0) is currently published!
  const oldClient = makeSignedDesktopRelease({
    version: '0.2.0',
    serviceContracts: { bot: ['2.0.0'] },
  });

  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline, changesets: cs1 });
  const planWaiting = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    sourceSha: 'sha-before-client',
    enforceContractAudit: true,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });

  assert.equal(planWaiting.status, 'READY');
  const botWaiting = planWaiting.items.find((i) => i.plugin_id === 'agistack.bot');
  const lspWaiting = planWaiting.items.find((i) => i.plugin_id === 'agistack.lsp');
  const agentReady = planWaiting.items.find((i) => i.plugin_id === 'agistack.agent-runtime');

  assert.equal(botWaiting.action, 'deferred_waiting_for_client');
  assert.equal(botWaiting.verdict, 'DEFERRED_WAITING_FOR_CLIENT');
  assert.equal(botWaiting.to_version, '0.3.6');

  // C6: dependent agistack.lsp MUST ALSO be deferred transitively!
  assert.equal(lspWaiting.action, 'deferred_waiting_for_client');
  assert.equal(lspWaiting.verdict, 'DEFERRED_WAITING_FOR_CLIENT');
  assert.equal(lspWaiting.blocked_by_dependency, 'agistack.bot');
  assert.equal(lspWaiting.to_version, '0.3.6');

  // Compatible sibling agistack.agent-runtime STILL proceeds independently!
  assert.equal(agentReady.action, 'publish');
  assert.equal(agentReady.to_version, '0.3.14');

  // Only cs-agent is consumed; cs-bot and cs-lsp stay pending on disk!
  assert.deepEqual(planWaiting.consumed_changesets.map((c) => c.id), ['cs-agent']);
  assert.deepEqual(planWaiting.deferred_changesets.map((c) => c.id), ['cs-bot', 'cs-lsp']);

  // Applying and verifying the waiting plan MUST succeed while keeping deferred changesets on disk!
  applyReleasePlanTransaction({ repoRoot: ws.root, plan: planWaiting, dryRun: false });
  assert.equal(fs.existsSync(path.join(ws.root, '.changesets/cs-agent.json')), false);
  assert.equal(fs.existsSync(path.join(ws.root, '.changesets/cs-bot.json')), true);
  assert.equal(fs.existsSync(path.join(ws.root, '.changesets/cs-lsp.json')), true);

  const verifyWaiting = verifyReleasePlan({ repoRoot: ws.root, liveBaseline: baseline });
  assert.equal(verifyWaiting.valid, true, JSON.stringify(verifyWaiting.issues));
});

test('C5/C7: signed Desktop 0.3.0 unlocks bot + lsp; state machine enforces CHECK_CLIENT_READINESS and dual-index atomic abort', (t) => {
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

  // Upgrade bot contract to ^2.1.0 (+/usage route).
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Upgrade bot contract to ^2.1.0',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });

  const oldClient = makeSignedDesktopRelease({
    version: '0.2.0',
    serviceContracts: { bot: ['2.0.0'] },
  });
  const newClient = makeSignedDesktopRelease({
    version: '0.3.0',
    serviceContracts: { bot: ['2.0.0', '2.1.0'] },
  });

  const inv1 = loadWorkspaceInventory(ws.root);
  const graph1 = resolvePluginGraph(ws.root, inv1);
  const cs1 = loadChangesets(ws.root);
  const det1 = detectChanges({ inventory: inv1, graph: graph1, baseline, changesets: cs1 });
  const planUnlocked = buildReleasePlan({
    inventory: inv1,
    graph: graph1,
    baseline,
    changesets: cs1,
    detections: det1,
    mode: 'plan',
    sourceSha: 'sha-after-client',
    enforceContractAudit: true,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
  });
  assert.equal(planUnlocked.status, 'READY');
  const botUnlocked = planUnlocked.items.find((i) => i.plugin_id === 'agistack.bot');
  assert.equal(botUnlocked.action, 'publish');
  assert.equal(botUnlocked.requires_client_first, true);
  assert.equal(botUnlocked.to_version, '0.4.0');

  applyReleasePlanTransaction({ repoRoot: ws.root, plan: planUnlocked, dryRun: false });

  // 1) If live Client release is only 0.2.0 at publish time, state machine MUST block BEFORE BUILD_PLANNED!
  const blockedAdapter = createMockMarketAdapter({
    initialBaseline: baseline,
    clientReleases: [oldClient.release],
    trustedClientKeys: oldClient.trustedKeys,
  });
  const blockedReceipt = runPublishStateMachine({
    repoRoot: ws.root,
    adapter: blockedAdapter,
  });
  assert.equal(blockedReceipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.ok(blockedReceipt.transitions.includes(PUBLISH_STATE.CHECK_CLIENT_READINESS));
  assert.equal(blockedAdapter.stats.builds.length, 0);
  assert.equal(blockedAdapter.stats.publishes.length, 0);

  // 2) If Legacy v1 cap validation fails during dual-index generation, abort BEFORE DEPLOY_PAGES!
  const capFailAdapter = createMockMarketAdapter({
    initialBaseline: baseline,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
    failIndexReason: 'legacy_v1_caps missing verified 0.3.6 baseline',
  });
  const capFailReceipt = runPublishStateMachine({
    repoRoot: ws.root,
    adapter: capFailAdapter,
  });
  assert.equal(capFailReceipt.state, PUBLISH_STATE.FAILED_BLOCKED);
  assert.equal(capFailAdapter.stats.pagesDeploys, 0);

  // 3) With verified signed Desktop 0.3.0 + healthy dual index, publish completes end-to-end!
  const okAdapter = createMockMarketAdapter({
    initialBaseline: baseline,
    clientReleases: [oldClient.release, newClient.release],
    trustedClientKeys: { ...oldClient.trustedKeys, ...newClient.trustedKeys },
  });
  const okReceipt = runPublishStateMachine({
    repoRoot: ws.root,
    adapter: okAdapter,
  });
  assert.equal(okReceipt.state, PUBLISH_STATE.COMPLETED);
  assert.ok(okReceipt.transitions.includes(PUBLISH_STATE.CHECK_CLIENT_READINESS));
  assert.equal(okAdapter.stats.pagesDeploys, 1);
});

test('C1/C2 CLI entrypoint: contract-audit and plan --enforce-contract-audit --client-releases work end-to-end', (t) => {
  const cliPath = fileURLToPath(new URL('./cli.mjs', import.meta.url));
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
  const baselineFile = path.join(ws.root, 'baseline.json');
  fs.writeFileSync(baselineFile, JSON.stringify(baseline, null, 2));

  // Add /usage route WITHOUT bumping service_contracts.bot -> contract-audit CLI must exit non-zero with BLOCK_UNDECLARED_CONTRACT_CHANGE.
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.0.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  let blockedOut = '';
  let exitCode = 0;
  try {
    blockedOut = execFileSync(process.execPath, [cliPath, 'contract-audit', '--root', ws.root, '--baseline', baselineFile], {
      encoding: 'utf8',
    });
  } catch (err) {
    exitCode = err.status ?? 1;
    blockedOut = err.stdout?.toString('utf8') ?? '';
  }
  assert.equal(exitCode, 1);
  const auditReport = JSON.parse(blockedOut);
  assert.equal(auditReport.blocked, 1);
  assert.equal(auditReport.results.find((r) => r.plugin_id === 'agistack.bot').code, 'BLOCK_UNDECLARED_CONTRACT_CHANGE');

  // Now bump service_contracts.bot to ^2.1.0 and pass Desktop 0.2.0 only -> plan CLI defers agistack.bot.
  fs.writeFileSync(
    botManifestPath,
    `${botBaseRaw}\n[compatibility.service_contracts]\nbot = "^2.1.0"\n\n[permissions]\nrequired = ["event:request:host.service.bot", "route:register:/status", "route:register:/usage"]\n\n[[routes]]\nmethod = "GET"\npath = "/status"\n\n[[routes]]\nmethod = "GET"\npath = "/usage"\n`,
    'utf8',
  );
  ws.writeChangeset('cs-bot.json', {
    schema_version: 1,
    id: 'cs-bot',
    summary: 'Bot 0.4.0 contract bump',
    changes: [{ plugin_id: 'agistack.bot', bump: 'minor' }],
  });
  const oldClient = makeSignedDesktopRelease({ version: '0.2.0', serviceContracts: { bot: ['2.0.0'] } });
  const releasesFile = path.join(ws.root, 'client-releases.json');
  const keysFile = path.join(ws.root, 'client-keys.json');
  fs.writeFileSync(releasesFile, JSON.stringify([oldClient.release], null, 2));
  fs.writeFileSync(keysFile, JSON.stringify(oldClient.trustedKeys, null, 2));

  const planOut = execFileSync(process.execPath, [
    cliPath,
    'plan',
    '--root',
    ws.root,
    '--baseline',
    baselineFile,
    '--enforce-contract-audit',
    '--client-releases',
    releasesFile,
    '--trusted-client-keys',
    keysFile,
  ], { encoding: 'utf8' });
  const plan = JSON.parse(planOut);
  assert.equal(plan.status, 'DEFERRED_WAITING_FOR_CLIENT');
  assert.equal(plan.items.find((i) => i.plugin_id === 'agistack.bot').verdict, 'DEFERRED_WAITING_FOR_CLIENT');
});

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
  const newClient = makeSignedDesktopRelease({ version: '0.3.0', serviceContracts: { bot: ['2.0.0', '2.1.0'] } });
  const inv2 = loadWorkspaceInventory(ws.root);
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
