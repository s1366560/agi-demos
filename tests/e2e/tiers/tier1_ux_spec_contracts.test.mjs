import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test, { after } from 'node:test';
import { checkCssHygiene } from '../../../scripts/lib/css-hygiene.mjs';
import {
  HOST_BOOT_TIMEOUT_MS,
  REPO_ROOT,
  assertBinaryExists,
  createEphemeralDirs,
  randomSecret,
  terminateChildProcess,
} from '../lib/env.mjs';
import {
  auditElectronDecision3AndLifecycle,
  auditFrontendResilience,
  auditUnifiedSpecDecision1,
  readDirStripped,
  readFileOrEmpty,
} from '../lib/phase_audits.mjs';
import {
  auditAllPluginI18n,
  auditPhase5ChatWorkbench,
  auditPhase5NavigationAndShell,
  auditPhase5UiAndPlugins,
  evaluateLayoutColumnsContract,
} from '../lib/phase_audits_ux.mjs';
import {
  createLazySignedKit,
  ensureHostWithPlugins,
  waitForProcessExit,
} from '../lib/phase_mocks.mjs';
import { registerCleanup } from '../lib/scenario_helpers.mjs';
import {
  measureWebBundleGzip,
  stripJsComments,
} from '../lib/static_audit.mjs';
import { openSseStream } from '../lib/ws_client.mjs';

const sharedKit = createLazySignedKit();
after(() => sharedKit.cleanup());

test('T1-PUX-01: User Decision #1 SPEC-01 unified DESIGN.md Quiet Studio v2 and PRODUCT.md Mission Control IA', () => {
  const result = auditUnifiedSpecDecision1(REPO_ROOT);
  assert.equal(result.ok, true, `SPEC-01 unified spec audit failed:\n${result.failures.join('\n')}`);
});

test('T1-PUX-02: User Decision #3 Electron single-mode Desktop Host, lifecycle signals, redacted stderr, and persisted theme', () => {
  const result = auditElectronDecision3AndLifecycle(REPO_ROOT);
  assert.equal(result.ok, true, `Electron Decision #3 / lifecycle audit failed:\n${result.failures.join('\n')}`);

  const bootstrap = stripJsComments(readFileOrEmpty(path.join(REPO_ROOT, 'apps/web/src/host/HostBootstrap.tsx')));
  assert.ok(bootstrap.length > 0, 'apps/web/src/host/HostBootstrap.tsx must exist');
  assert.ok(
    !/\b(?:set-?cloud-?host|switch-?host-?mode|connect-?(?:remote-?host|cloud)|set-?remote-?host|remote-?cloud-?mode|direct-?cloud-?(?:mode|host)?|use-?cloud-?host)\b/i.test(bootstrap),
    'HostBootstrap.tsx must keep Electron in single-mode local Desktop IPC authority',
  );
});

test('T1-PUX-03: F1.6c live agistack-host parent-death watchdog exits cleanly within 5s on stdin pipe EOF', async (t) => {
  const binPath = assertBinaryExists('host');
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-watchdog-t1-');
  cleanup.add(() => dirs.cleanup());

  const ipcSecret = randomSecret(32);
  const child = spawn(
    binPath,
    [
      '--profile', 'desktop',
      '--bind', '127.0.0.1:0',
      '--data-dir', dirs.dataDir,
      '--workspace', dirs.workspaceDir,
      '--skip-default-plugins',
    ],
    {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: {
        PATH: process.env.PATH || '/usr/bin:/bin',
        HOME: dirs.rootDir,
        AGISTACK_IPC_SECRET: ipcSecret,
        AGISTACK_MODELS_DEV_OFFLINE: '1',
      },
    },
  );
  cleanup.add(() => terminateChildProcess(child));

  const ready = await new Promise((resolve, reject) => {
    let buf = '';
    const timer = setTimeout(() => reject(new Error('Host did not emit ready JSON within boot timeout')), HOST_BOOT_TIMEOUT_MS);
    timer.unref?.();
    child.stdout.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      for (const line of buf.split(/\r?\n/)) {
        if (!line.trim().startsWith('{')) continue;
        try {
          const parsed = JSON.parse(line);
          if (parsed.ready === true && parsed.url) {
            clearTimeout(timer);
            resolve(parsed);
          }
        } catch {
          // Wait for complete JSON line
        }
      }
    });
    child.once('exit', (code, sig) => {
      clearTimeout(timer);
      reject(new Error(`Host exited before ready (code=${code}, signal=${sig})`));
    });
  });

  const healthRes = await fetch(`${ready.url}/health`);
  assert.equal(healthRes.status, 200);

  // Close parent stdin without sending SIGTERM/SIGKILL; host MUST self-terminate <= 5s
  const exitWait = waitForProcessExit(child, 5_000, 'parent-death watchdog exit after stdin EOF');
  const startedAt = Date.now();
  child.stdin.end();

  const exited = await exitWait;
  const elapsedMs = Date.now() - startedAt;
  assert.ok(elapsedMs <= 5_000, `Expected watchdog exit <= 5000ms, took ${elapsedMs}ms`);
  assert.ok(exited.code === 0 || exited.signal === 'SIGTERM', `Unexpected watchdog exit: ${JSON.stringify(exited)}`);
});

test('T1-PUX-04: F1.7a-F1.7c frontend SSE/WS/Terminal/LeaseCoordinator resilience contract and live Last-Event-ID SSE handshake', async (t) => {
  const resilience = auditFrontendResilience(REPO_ROOT);
  assert.equal(resilience.ok, true, `Frontend resilience audit failed:\n${resilience.failures.join('\n')}`);

  const { host, cleanup } = await ensureHostWithPlugins(t, { profile: 'desktop' });
  const { ticket } = await host.issueWsTicket();
  const uiStream = await openSseStream(
    `${host.url}/api/v1/ui/stream?topics=host.ui.changed&ticket=${encodeURIComponent(ticket)}`,
    { headers: { 'Last-Event-ID': '0' } },
  );
  cleanup.add(() => uiStream.close());
  assert.equal(uiStream.status, 200, `Expected 200 from /api/v1/ui/stream with Last-Event-ID, got ${uiStream.status}`);
  assert.match(uiStream.headers.get('content-type') || '', /text\/event-stream/i);
  await uiStream.close();

  const evStream = await openSseStream(
    `${host.url}/api/v1/events/stream?topics=host.*`,
    { headers: { ...host.authHeaders(), 'Last-Event-ID': '0' } },
  );
  cleanup.add(() => evStream.close());
  assert.equal(evStream.status, 200, `Expected 200 from /api/v1/events/stream with Last-Event-ID, got ${evStream.status}`);
});

test('T1-PUX-05: F5.1a-F5.1c 4-group nav_group live GET /api/v1/ui/assembly, URL router, <SlotHost> decoupling, and 3-pill header', async (t) => {
  const navAudit = auditPhase5NavigationAndShell(REPO_ROOT);
  assert.equal(navAudit.ok, true, `Phase 5.1 navigation/shell audit failed:\n${navAudit.failures.join('\n')}`);

  const { host } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime', 'orchestration', 'mcp', 'memory-graph'],
    kit: sharedKit,
  });

  const assembly = await host.json('GET', '/api/v1/ui/assembly');
  const groups = new Set((assembly.views || []).map((v) => v.view?.nav_group ?? v.nav_group).filter(Boolean));
  for (const requiredGroup of ['work', 'automations', 'environment', 'insights']) {
    assert.ok(
      groups.has(requiredGroup),
      `Live GET /api/v1/ui/assembly missing nav_group '${requiredGroup}'; got groups=${JSON.stringify([...groups])}`,
    );
  }
});

test('T1-PUX-06: F5.1d-F5.1e live computeLayoutColumns SIDEBAR_AUTO_COLLAPSE math across 1440/1100/900/700px and <dialog> CommandPalette', async () => {
  const layout = await evaluateLayoutColumnsContract(REPO_ROOT);
  assert.equal(layout.SIDEBAR_AUTO_COLLAPSE, 1024);
  assert.equal(layout.SIDEBAR_DRAWER_BREAKPOINT, 768);

  // 1440px: all 3 columns docked cleanly
  assert.equal(layout.wide.leftDrawer, false);
  assert.equal(layout.wide.leftTrack, 260);
  assert.ok(layout.wide.rightTrack >= 300, `Expected 1440px rightTrack >= 300, got ${layout.wide.rightTrack}`);
  assert.equal(layout.wide.centerMin, 400);
  assert.equal(layout.wide.rightAutoFullscreen, false);

  // 1100px (>= 1024): docked without forcing rightAutoFullscreen
  assert.equal(layout.mid.leftDrawer, false);
  assert.equal(layout.mid.rightAutoFullscreen, false);
  assert.ok(layout.mid.rightTrack >= 300, `Expected 1100px rightTrack >= 300, got ${layout.mid.rightTrack}`);

  // 900px (768 <= vw < SIDEBAR_AUTO_COLLAPSE=1024): auto-collapses left sidebar so center+right dock cleanly
  assert.equal(layout.autoCollapse.leftDrawer, false);
  assert.equal(layout.autoCollapse.leftTrack, 0, `F5.1d: 900px (<1024) must auto-collapse leftTrack to 0: ${JSON.stringify(layout.autoCollapse)}`);
  assert.equal(
    layout.autoCollapse.rightAutoFullscreen,
    false,
    `F5.1d: 900px auto-collapse must prevent forced rightAutoFullscreen: ${JSON.stringify(layout.autoCollapse)}`,
  );
  assert.ok(layout.autoCollapse.rightTrack >= 300, `Expected 900px rightTrack >= 300, got ${layout.autoCollapse.rightTrack}`);
  assert.equal(layout.autoCollapse.centerMin, 400);

  // 700px (< 768): left sidebar becomes overlay drawer
  assert.equal(layout.narrow.leftDrawer, true);
  assert.equal(layout.narrow.leftTrack, 0);

  const navAudit = auditPhase5NavigationAndShell(REPO_ROOT);
  const cpFailures = navAudit.failures.filter((f) => f.includes('F5.1e'));
  assert.deepEqual(cpFailures, [], cpFailures.join('\n'));
});

test('T1-PUX-07: F5.2a-F5.2d Chat Workbench contracts and live POST /sessions/{id}/fork at_seq exact truncation', async (t) => {
  const chatAudit = auditPhase5ChatWorkbench(REPO_ROOT);
  assert.equal(chatAudit.ok, true, `Phase 5.2 chat workbench audit failed:\n${chatAudit.failures.join('\n')}`);

  const { host, mockLlm } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['llm-router', 'agent-runtime'],
    withMockLlm: true,
    kit: sharedKit,
  });

  const { session_id: sid } = await host.createSession({ title: 'Fork Boundary' });
  mockLlm.enqueueTurn({ text: 'Turn-one alpha marker' });
  const t1 = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'First turn prompt' },
  });
  assert.equal(t1.reason, 'completed');

  const eventsAfterT1 = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/events`, {
    query: { limit: 100 },
  });
  const turn1EndSeq = eventsAfterT1[eventsAfterT1.length - 1].seq;
  assert.ok(Number.isInteger(turn1EndSeq) && turn1EndSeq > 0);

  mockLlm.enqueueTurn({ text: 'Turn-two beta marker' });
  const t2 = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/messages`, {
    json: { message: 'Second turn prompt' },
  });
  assert.equal(t2.reason, 'completed');

  const forked = await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sid}/fork`, {
    json: { at_seq: turn1EndSeq },
  });
  assert.ok(forked.session_id && forked.session_id !== sid);

  const childEvents = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${forked.session_id}/events`, {
    query: { limit: 200 },
  });
  const childSerialized = JSON.stringify(childEvents);
  assert.match(childSerialized, /Turn-one alpha marker/, 'Forked child must preserve Turn 1 content');
  assert.ok(!childSerialized.includes('Turn-two beta marker'), 'F5.2d: Fork with at_seq must exclude Turn 2 events');
});

test('T1-PUX-08: F5.3a Unified Automations & Runs UI contract (7 schedule kinds, Goals/Jobs, Workflows, Team, Remote Tasks)', () => {
  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  const failures = ux.failures.filter((f) => f.includes('F5.3a'));
  assert.deepEqual(failures, [], `F5.3a audit failed:\n${failures.join('\n')}`);
});

test('T1-PUX-09: F5.3b Cloud-Edge session targets, generated DTO parity and live workspace Settings category in /api/v1/ui/assembly', async (t) => {
  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  const failures = ux.failures.filter((f) => f.includes('F5.3b'));
  assert.deepEqual(failures, [], `F5.3b audit failed:\n${failures.join('\n')}`);

  // A target belongs to a session. Exercise the real selector with no session,
  // stale reads and rejected writes, including the user-visible error state.
  const edgeUi = spawnSync(process.execPath, [
    'node_modules/vitest/vitest.mjs', 'run', '../../plugins/agistack.cloud-edge/ui/src/client.test.tsx',
  ], { cwd: path.join(REPO_ROOT, 'apps/web'), encoding: 'utf8', timeout: 60_000 });
  assert.ifError(edgeUi.error);
  assert.equal(edgeUi.status, 0, `Cloud-Edge UI tests failed:\n${edgeUi.stdout}\n${edgeUi.stderr}`);

  const { host } = await ensureHostWithPlugins(t, {
    profile: 'desktop',
    plugins: ['dev-workspace', 'tools-workspace', 'mcp', 'lsp'],
    kit: sharedKit,
  });

  const assembly = await host.json('GET', '/api/v1/ui/assembly');
  const sections = assembly.settings_sections || [];
  for (const pid of ['agistack.tools-workspace', 'agistack.lsp']) {
    const sec = sections.find((s) => s.plugin_id === pid);
    assert.ok(sec, `Expected settings_section for ${pid} in live GET /api/v1/ui/assembly`);
    assert.equal(sec.placement, 'settings', `${pid} placement must be 'settings'`);
    assert.equal(sec.category, 'workspace', `${pid} category must be 'workspace'`);
  }
});

test('T1-PUX-10: F5.3c-F5.3d Browser/CUA live preview kill switch, Update All review, ConfirmDialog, onboarding, and MemoryGraph', () => {
  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  const failures = ux.failures.filter((f) => f.includes('F5.3c') || f.includes('F5.3d'));
  assert.deepEqual(failures, [], `F5.3c/d audit failed:\n${failures.join('\n')}`);

  // Verify MemoryGraph UI resolves node UUIDs via lookup map rather than rendering raw source_uuid directly
  const memUi = readDirStripped(path.join(REPO_ROOT, 'plugins/agistack.memory-graph/ui/src'));
  assert.ok(
    /(nodeById|nodeMap|nodesById|nameById|nodes\.find)/i.test(memUi.combined),
    'F5.3d: agistack.memory-graph/ui must resolve source_uuid/target_uuid to readable node names',
  );
});

test('T1-PUX-11: F5.4a-F5.4c @agistack/ui-primitives 10 exports, zero window.confirm(), SettingsModal deps, and TSX CSS hygiene', () => {
  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  const failures = ux.failures.filter((f) => f.includes('F5.4a') || f.includes('F5.4b'));
  assert.deepEqual(failures, [], `F5.4a/b audit failed:\n${failures.join('\n')}`);

  const cssRes = checkCssHygiene(REPO_ROOT);
  assert.equal(cssRes.ok, true, `checkCssHygiene failed:\n${cssRes.failures.join('\n')}`);

  const arch = spawnSync(process.execPath, [path.join(REPO_ROOT, 'scripts/check-arch-constraints.mjs')], {
    cwd: REPO_ROOT,
    encoding: 'utf8',
    timeout: 60_000,
  });
  assert.equal(arch.status, 0, `check-arch-constraints.mjs failed:\n${arch.stdout}\n${arch.stderr}`);
});

test('T1-PUX-12: F5.4d-F5.4e 100% EN/zh-CN i18n parity across all UI plugins, lazy composition.ts, and <500 KB gzipped JS budget', () => {
  const i18n = auditAllPluginI18n(REPO_ROOT);
  assert.equal(i18n.ok, true, `F5.4d i18n audit failed:\n${i18n.failures.join('\n')}`);

  const ux = auditPhase5UiAndPlugins(REPO_ROOT);
  const lazyFailures = ux.failures.filter((f) => f.includes('F5.4e'));
  assert.deepEqual(lazyFailures, [], `F5.4e lazy loading audit failed:\n${lazyFailures.join('\n')}`);

  const bundle = measureWebBundleGzip(REPO_ROOT);
  assert.equal(bundle.exists, true, 'apps/web/dist/assets production bundle must exist');
  assert.ok(bundle.totalGzipBytes > 0, 'Expected non-empty production JS bundle');
  assert.ok(
    bundle.totalGzipBytes < 512_000,
    `F5.4e: gzipped JS bundle ${bundle.totalGzipBytes} bytes exceeds 512,000 byte CI budget`,
  );
  assert.ok(fs.existsSync(path.join(REPO_ROOT, 'apps/web/dist/index.html')), 'Expected apps/web/dist/index.html');
});
