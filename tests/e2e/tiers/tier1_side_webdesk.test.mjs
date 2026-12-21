import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
} from '../lib/env.mjs';
import {
  McpStdioClient,
  startMockBrowserBridgeServer,
} from '../lib/mcp_stdio.mjs';
import { registerCleanup } from '../lib/scenario_helpers.mjs';
import {
  auditDesktopElectron,
  auditDocsAndSymlinks,
  auditGeneratedDtos,
  findWebHostImportViolations,
  hasCargoDependency,
  measureWebBundleGzip,
  runArchConstraintsGuard,
} from '../lib/static_audit.mjs';

test('T1-SIDE-01: agistack-execd standalone NDJSON stdio handshake and exact 10 builtin tools', async (t) => {
  const binPath = assertBinaryExists('execd');
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-execd-t1-');
  cleanup.add(() => dirs.cleanup());

  const client = new McpStdioClient({
    command: binPath,
    args: ['--workspace', dirs.workspaceDir],
    env: { AGISTACK_PROJECT_ID: 'e2e-execd' },
  });
  cleanup.add(() => client.close());

  const init = await client.initialize();
  assert.equal(init.result.protocolVersion, '2025-03-26');
  assert.equal(init.result.serverInfo.name, 'agistack-execd');

  const toolsResp = await client.listTools();
  const tools = toolsResp.result.tools;
  assert.equal(tools.length, 10, `Expected 10 tools from execd, got ${tools.length}`);

  const names = tools.map((tool) => tool.name).sort();
  assert.deepEqual(names, [
    'bash',
    'edit',
    'glob',
    'grep',
    'list',
    'patch',
    'read',
    'web_fetch',
    'worktree',
    'write',
  ]);
  for (const tool of tools) {
    assert.ok(typeof tool.description === 'string' && tool.description.length > 0);
    assert.equal(typeof tool.inputSchema, 'object');
  }
});

test('T1-SIDE-02: agistack-execd tools/call round-trip (write, read, list) inside isolated workspace', async (t) => {
  const binPath = assertBinaryExists('execd');
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-execd-rw-');
  cleanup.add(() => dirs.cleanup());

  const client = new McpStdioClient({
    command: binPath,
    args: ['--workspace', dirs.workspaceDir],
  });
  cleanup.add(() => client.close());
  await client.initialize();

  const writeRes = await client.callTool('write', {
    path: 'notes/demo.txt',
    content: 'line-one\nline-two\n',
  });
  assert.equal(writeRes.result.isError, false);

  const readRes = await client.callTool('read', { path: 'notes/demo.txt' });
  assert.equal(readRes.result.isError, false);
  assert.match(readRes.result.content[0].text, /line-one/);
  assert.match(readRes.result.content[0].text, /line-two/);

  const listRes = await client.callTool('list', { path: 'notes', max_depth: 2 });
  assert.equal(listRes.result.isError, false);
  assert.match(listRes.result.content[0].text, /demo\.txt/);
});

test('T1-SIDE-03: agistack-browser-mcp NDJSON stdio with Mock Bridge WS server verifies Bearer token and 15 annotated tools', async (t) => {
  const binPath = assertBinaryExists('browser-mcp');
  const cleanup = registerCleanup(t);
  const expectedToken = 'browser-bridge-e2e-token';
  const bridge = await startMockBrowserBridgeServer({ expectedToken });
  cleanup.add(() => bridge.close());

  const client = new McpStdioClient({
    command: binPath,
    args: ['--bridge-url', bridge.wsUrl],
    env: { AGISTACK_BROWSER_BRIDGE_TOKEN: expectedToken },
  });
  cleanup.add(() => client.close());

  const init = await client.initialize();
  assert.equal(init.result.protocolVersion, '2025-03-26');
  assert.equal(init.result.serverInfo.name, 'agistack-browser-mcp');

  assert.ok(bridge.upgrades.length >= 1, 'Expected browser-mcp to dial bridge WS');
  assert.equal(bridge.upgrades[0].headers.authorization, `Bearer ${expectedToken}`);

  const toolsResp = await client.listTools();
  const tools = toolsResp.result.tools;
  assert.equal(tools.length, 15, `Expected 15 browser-mcp tools, got ${tools.length}`);

  const byName = Object.fromEntries(tools.map((tool) => [tool.name, tool]));
  for (const tool of tools) {
    assert.ok(tool.description?.trim(), tool.name + ' missing description');
    assert.equal(tool.inputSchema?.type, 'object', tool.name + ' missing MCP inputSchema');
    assert.ok(!Object.hasOwn(tool.inputSchema.properties, '_run_id'), tool.name);
  }
  assert.deepEqual(byName.browser_type.inputSchema.required, ['tabId', 'ref', 'text']);
  assert.deepEqual(byName.browser_click.inputSchema.required, ['tabId', 'ref']);
  for (const roName of [
    'browser_list_tabs',
    'browser_snapshot',
    'browser_screenshot',
    'browser_console_logs',
  ]) {
    assert.equal(byName[roName]?.annotations?.readOnlyHint, true, `${roName} should be readOnlyHint=true`);
    assert.equal(byName[roName]?.annotations?.destructiveHint, false, `${roName} should be destructiveHint=false`);
  }
  for (const mutName of [
    'browser_navigate',
    'browser_click',
    'browser_type',
    'browser_scroll',
    'browser_cdp_raw',
  ]) {
    assert.equal(byName[mutName]?.annotations?.readOnlyHint, false, `${mutName} should be readOnlyHint=false`);
    assert.equal(byName[mutName]?.annotations?.destructiveHint, true, `${mutName} should be destructiveHint=true`);
  }
});

test('T1-SIDE-04: agistack-cua-mcp NDJSON stdio initialize and 3 DSH annotated tools', async (t) => {
  const binPath = assertBinaryExists('cua-mcp');
  const client = new McpStdioClient({ command: binPath, args: [] });
  t.after(() => client.close());

  const init = await client.initialize();
  assert.equal(init.result.protocolVersion, '2025-03-26');
  assert.equal(init.result.serverInfo.name, 'agistack-cua-mcp');

  const toolsResp = await client.listTools();
  const tools = toolsResp.result.tools;
  assert.equal(tools.length, 3, `Expected 3 DSH CUA tools, got ${tools.length}`);

  const byName = Object.fromEntries(tools.map((tool) => [tool.name, tool]));
  assert.equal(byName.cua_get_api_reference?.annotations?.readOnlyHint, true);
  assert.equal(byName.cua_get_api_reference?.annotations?.destructiveHint, false);
  assert.equal(byName.cua_run_code?.annotations?.readOnlyHint, false);
  assert.equal(byName.cua_run_code?.annotations?.destructiveHint, true);
  assert.equal(byName.cua_reset?.annotations?.readOnlyHint, false);
  assert.equal(byName.cua_reset?.annotations?.destructiveHint, false);

  for (const tool of tools) {
    assert.ok(typeof tool.description === 'string' && tool.description.length > 0);
    assert.equal(typeof tool.inputSchema, 'object');
  }
});

test('T1-SIDE-05: agistack-host decouples browser/cua adapters and defaults both plugins OFF in profiles', () => {
  const hostToml = path.join(REPO_ROOT, 'apps/host/Cargo.toml');
  assert.equal(hasCargoDependency(hostToml, 'agistack-adapters-browser'), false);
  assert.equal(hasCargoDependency(hostToml, 'agistack-adapters-cua'), false);

  for (const rel of ['profiles/desktop.yaml', 'profiles/cloud.yaml']) {
    const yamlText = fs.readFileSync(path.join(REPO_ROOT, rel), 'utf8');
    assert.equal(yamlText.includes('agistack.browser'), false, `${rel} should default browser OFF`);
    assert.equal(yamlText.includes('agistack.cua'), false, `${rel} should default cua OFF`);
  }
});

test('T1-WEBDESK-01: apps/web/src/host import purity forbids apiClient, pluginApiClients, and stores', () => {
  const report = findWebHostImportViolations(REPO_ROOT);
  assert.ok(report.checkedFiles > 0, 'Expected files under apps/web/src/host');
  assert.deepEqual(
    report.violations,
    [],
    `Host shell import boundary violations:\n${JSON.stringify(report.violations, null, 2)}`,
  );
});

test('T1-WEBDESK-02: crates/api/Cargo.toml has zero dependency on agistack-core', () => {
  const apiToml = path.join(REPO_ROOT, 'crates/api/Cargo.toml');
  assert.equal(
    hasCargoDependency(apiToml, 'agistack-core'),
    false,
    'crates/api must not depend on agistack-core (domain DTOs belong in crates/contracts)',
  );
});

test('T1-WEBDESK-03: generated/*.ts has 1:1 parity with Rust ts-rs exports and 3 canonical WS frames', () => {
  const report = auditGeneratedDtos(REPO_ROOT);
  assert.ok(report.tsCount > 0, 'Expected generated .ts DTO files');
  assert.equal(report.hasWorkflowStepOutcomeZombie, false, 'Zombie WorkflowStepOutcomeDto.ts must be absent');
  assert.deepEqual(
    report.orphanTsFiles,
    [],
    `Orphan generated .ts files without Rust #[ts(export)]: ${report.orphanTsFiles.join(', ')}`,
  );
  assert.deepEqual(
    report.missingTsFiles,
    [],
    `Rust #[ts(export)] types missing from generated/: ${report.missingTsFiles.join(', ')}`,
  );
  assert.deepEqual(report.serverWireVariants, [
    'error',
    'projection',
    'session_event',
    'stream_frame',
  ]);
});

test('T1-WEBDESK-04: Production web JS bundle exists and combined gzip size is strictly < 512000 bytes', () => {
  const bundle = measureWebBundleGzip(REPO_ROOT);
  assert.equal(bundle.exists, true, 'Missing apps/web/dist/assets/*.js production bundle');
  assert.ok(
    bundle.totalGzipBytes > 0 && bundle.totalGzipBytes < 512_000,
    `Combined JS gzip size ${bundle.totalGzipBytes} bytes violates < 512000 byte budget`,
  );
});

test('T1-WEBDESK-05: Electron desktop build artifacts exist and enforce core security invariants', () => {
  const report = auditDesktopElectron(REPO_ROOT);
  assert.deepEqual(
    report.missingDist,
    [],
    `Missing compiled desktop dist artifacts: ${report.missingDist.join(', ')}`,
  );
  assert.match(report.combinedStripped, /contextIsolation\s*:\s*true/);
  assert.match(report.combinedStripped, /nodeIntegration\s*:\s*false/);
  assert.match(report.combinedStripped, /sandbox\s*:\s*true/);
  assert.match(report.combinedStripped, /requestSingleInstanceLock\s*\(/);
  assert.match(report.combinedStripped, /assertTrustedSender/);
  assert.match(report.combinedStripped, /will-navigate/);
  assert.match(report.combinedStripped, /mainFrame/);
});

test('T1-WEBDESK-06: Rust and Web plugin boundaries, CI export checks, symlinks and docs stay in sync', () => {
  runArchConstraintsGuard(REPO_ROOT);

  const docs = auditDocsAndSymlinks(REPO_ROOT);
  for (const link of docs.symlinks) {
    assert.equal(link.isSymlink, true, `${link.link} must be a symlink`);
    assert.equal(link.target, link.expectedTarget);
    assert.equal(link.resolvedExists, true);
  }
  assert.deepEqual(docs.productRequiredMissing, []);
  assert.deepEqual(docs.agentsRequiredMissing, []);
});
