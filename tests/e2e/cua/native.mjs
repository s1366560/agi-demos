// Opt in only. The unique fixture is the sole target of observation and input.
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { fixture } from './probe.mjs';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, waitUntil } from '../lib/env.mjs';
import { McpStdioClient } from '../lib/mcp_stdio.mjs';

const helper = resolve(process.env.AGISTACK_CUA_TEST_HELPER || 'target/debug/agistack-cua-helper');
const options = { skip: process.platform !== 'darwin' || !process.env.AGISTACK_CUA_TEST_HELPER };

test('macOS MCP and QuickJS observe and operate only the disposable AppKit window', options, async (t) => {
  const mcp = new McpStdioClient({ command: assertBinaryExists('cua-mcp'), args: ['--helper-bin', helper] });
  t.after(() => mcp.close());
  await mcp.initialize();
  const call = async (code, error) => {
    const { result } = await mcp.callTool('cua_run_code', { code });
    const text = result.content[0].text;
    if (error) {
      assert.equal(result.isError, true);
      assert.match(text, error);
      return;
    }
    if (result.isError) assert.fail(text.slice(0, 300));
    return JSON.parse(text).output.result;
  };
  const cold = performance.now();
  const caps = await call('return await cua.getCapabilities()');
  t.diagnostic(`First getCapabilities after MCP initialization: ${Math.round(performance.now() - cold)} ms`);
  assert.equal(caps.systemInput, false);
  assert.ok(caps.accessibility && caps.screenRecording, 'macOS Accessibility and Screen Recording required');
  const { id, state, select, child, change } = await fixture(t);
  const apps = await call(`return await cua.findApps("${id}")`);
  assert.deepEqual(
    apps.map((a) => a.pid),
    [child.pid],
  );
  assert.equal(await call(`return (await cua.listApps()).find(app=>app.id==="${id}").pid`), child.pid);
  assert.deepEqual(await call('return await tools.cua({method:"getHeldInputs"})'), { held: [] });
  assert.deepEqual(await call('return await tools.cua({method:"releaseHeldInputs"})'), { released: 0 });
  const listed = await call(
    select +
      `
    const rows = await app.listWindows();
    const first = rows.find(w => w.windowId === win.windowId);
    return {same:first.title === "AGI CUA Test" && first.windowId === win.windowId,
      fields:(await first.getElements()).filter(e=>e.canSetValue).length,
      methodsEnumerated:Object.keys(first).includes("getElements"),
      fromGetWindows:typeof windows[0].getElements};
  `,
  );
  assert.deepEqual(listed, { same: true, fields: 1, methodsEnumerated: false, fromGetWindows: 'function' });
  const shot = await call(select + 'return await win.getScreenshot()');
  // A second JS program reselecting the same running app may reuse the
  // observed window identity. It does not inherit a previous click mapping.
  const windowId = await call(select + 'return win.windowId');
  const resume = `const app = await cua.getApp("${id}"); const win = await app.getWindow("${windowId}");`;
  assert.equal(await call(resume + 'return (await win.getScreenshot()).width'), shot.width);
  await call(resume + 'return await win.click([280,165])', /screenshot_required/);
  const image = Buffer.from(shot.dataUrl.split(',')[1], 'base64');
  assert.ok(shot.width >= 370 && shot.height >= 180 && image.length > 500);
  assert.equal(image.readUInt16BE(0), 0xffd8);
  t.diagnostic(`Screenshot ${shot.width}x${shot.height}, ${image.length} JPEG bytes`);
  const preview = await mcp.callTool('cua_run_code', { code: select + 'inspect(await win.getScreenshot())' });
  const [metadata, inline] = preview.result.content;
  assert.equal(inline?.type, 'image');
  assert.equal(inline.mimeType, 'image/jpeg');
  assert.equal(JSON.parse(metadata.text).output.inspected[0].contentIndex, 1);
  assert.ok(!metadata.text.includes('data:image'));
  const tree = await call(select + 'return await win.getAccessibilityTree()');
  const observed = await call(
    select +
      `
    const target = {appHandle: app.appHandle, windowId: win.windowId};
    const state = await tools.cua({method: "getState", params: target});
    return {target,state};`,
  );
  assert.equal(observed.state.appHandle, observed.target.appHandle);
  assert.equal(observed.state.windowId, observed.target.windowId);
  assert.ok(observed.state.snapshotId);
  assert.match(tree, /CUA Apply/);
  assert.match(tree, /AXTextField.*setValue/);
  const fields = await call(select + 'return await win.getElements()');
  const input = fields.find((el) => el.role === 'AXTextField' && el.description === 'CUA Input');
  assert.ok(input?.elementId && input.canSetValue);
  assert.ok(fields.some((el) => el.title === 'CUA Apply' && el.canPress));
  assert.ok(!fields.some((el) => el.role === 'AXSecureTextField'));
  assert.doesNotMatch(JSON.stringify(fields), /private-fixture-sentinel/);
  await call(
    select +
      'const els = await win.getElements(); return await win.click(els.find(el => el.canSetValue).elementId)',
    /not_pressable/i,
  );
  assert.doesNotMatch(tree, /private-fixture-sentinel/);
  const find = `const tree = await win.getAccessibilityTree();
    const el = (label) => tree.split("\\n").find(l => l.includes(label)).match(/\\[([^\\]]+)\\]/)[1];`;
  const long = '文'.repeat(310);
  await call(select + find + 'return await win.setValue(el("CUA Input"),' + JSON.stringify(long) + ')');
  const clipped = await call(select + 'return (await win.getElements()).find(e=>e.canSetValue)');
  assert.equal(clipped.value, long.slice(0, 256));
  assert.equal(clipped.valueTruncated, true);
  assert.match(await call(select + 'return await win.getAccessibilityTree()'), /value truncated/);
  await call(select + find + 'return await win.setValue(el("CUA Input"),"中文 + Café 42")');
  await waitUntil(() => state().text === '中文 + Café 42', { label: 'AX value readback' });
  const actions = await call(select + find + 'return await win.listActions(el("CUA Apply"))');
  assert.ok(actions.includes('AXPress'));
  await call(
    select + find + 'await win.selectText(el("CUA Input"),"Café"); return await win.typeText("测试")',
  );
  await waitUntil(() => state().text === '中文 + 测试 42', { label: 'AX selection replacement' });
  await call(select + find + 'return await win.invoke(el("CUA Apply"))');
  await waitUntil(() => state().presses === 1, { label: 'AX button feedback' });
  await call(select + find + 'return await win.click(el("CUA check"))');
  await waitUntil(() => state().checked, { label: 'AX checkbox feedback' });
  const screenshots = process.env.AGISTACK_CUA_UI_SCREENSHOTS;
  if (screenshots) {
    const frame = await call(select + 'return await win.getScreenshot()');
    writeFileSync(join(screenshots, 'fixture.jpg'), Buffer.from(frame.dataUrl.split(',')[1], 'base64'));
  }
  await call(
    select +
      find +
      'const old=el("CUA Apply"); await win.getAccessibilityTree(); return await win.invoke(old)',
    /stale_element/i,
  );
  await call(select + find + 'return await win.selectItem(el("CUA Apply"))', /unsupported|not_selectable/i);
  const unsupported = [
    'app.launch()',
    'app.activate()',
    'win.show()',
    'win.getActionSchema("AXPress")',
    'win.performAction(el("CUA Apply"),"AXPress")',
    'win.mouseMove([5,5])',
    'win.toggleMouse("left","up")',
    'win.scroll({deltaLinesY:1})',
    'win.drag([1,1],[2,2])',
    'win.paste("not pasted")',
    'win.pressKey("A")',
    'win.sendKeyEvent("A","up")',
  ];
  for (const operation of unsupported) {
    try {
      await call(select + find + 'return await ' + operation, /unsupported|not supported/i);
    } catch (error) {
      throw new Error(operation + ' did not report unsupported', { cause: error });
    }
  }
  assert.equal(caps.methods.length, 16);
  t.diagnostic(
    `Advertised methods: ${caps.methods.join(', ')}. Rejected ${unsupported.length} unsupported operations.`,
  );
  const click = select + 'await win.getScreenshot();';
  await call(click + 'return await win.click([280,165])');
  await waitUntil(() => state().presses === 2, { label: 'absolute coordinate press' });
  await call(click + 'return await win.click([736,781],{relative:true})');
  await waitUntil(() => state().presses === 3, { label: 'relative coordinate press' });
  await call(click + 'return await win.click([5000,5000])', /out_of_bounds/i);
  await call(select + 'return await win.click([280,165])', /screenshot_required/);
  await call(click + 'return await win.click([180,92])', /ambiguous_hit/);
  await call(select + 'return await win.click([280,165],{useSystemInput:true})', /SYSTEM_INPUT_BLOCKED/);
  const tiny = await call(select + 'return await win.getAccessibilityTree({maxElements:1})');
  assert.equal(tiny.split('\n').length, 1);
  assert.match(tree, /AXSecureTextField .redacted./);
  const measure = async (label, count, operation) => {
    const latencies = [];
    for (let n = 0; n < count; n++) {
      const start = performance.now();
      await operation();
      latencies.push(performance.now() - start);
    }
    latencies.sort((a, b) => a - b);
    const quantile = (q) => latencies[Math.ceil(q * count) - 1].toFixed(1);
    t.diagnostic(`${label} (n=${count}) p50 ${quantile(0.5)}, p95 ${quantile(0.95)}, max ${quantile(1)} ms`);
  };
  await measure('getApp + getWindows + AX', 30, async () => {
    assert.match(await call(select + 'return await win.getAccessibilityTree()'), /测试 42/);
  });
  await measure('getApp + getWindows + screenshot', 20, async () => {
    const frame = await call(select + 'return await win.getScreenshot()');
    assert.ok(
      frame.width === shot.width &&
        frame.height === shot.height &&
        frame.dataUrl.startsWith('data:image/jpeg;base64,'),
    );
  });
  const first = await call(select + 'return app.appHandle');
  for (let n = 0; n < 13; n++) {
    await call(`for(let i=0;i<10;i++) await tools.cua({method:"getApp",params:{selector:"${id}"}});`);
  }
  await call(
    `return await tools.cua({method:"listWindows",params:{appHandle:"${first}"}})`,
    /INVALID_APP_HANDLE/,
  );
  const handle = await call(select + 'return app.appHandle');
  assert.equal((await mcp.callTool('cua_reset', {})).result.isError, false);
  await call(resume + 'return await win.getScreenshot()', /invalid_window/i);
  await call(
    `return await tools.cua({method:"listWindows",params:{appHandle:"${handle}"}})`,
    /INVALID_APP_HANDLE/,
  );
  assert.match(await call(select + 'return await win.getAccessibilityTree()'), /CUA Apply/);
  const target = await call(click + 'return {appHandle:app.appHandle,windowId:win.windowId}');
  await change('renamed');
  const params = JSON.stringify({ ...target, x: 280, y: 165 });
  await call(`return await tools.cua({method:"click",params:${params}})`, /stale_window/i);
  await change('overlap');
  await call(select + 'return await win.getScreenshot()', /ambiguous_window/i);
  await change('minimized');
  await call(select + 'return await win.getScreenshot()', /invalid_window|ambiguous_window/i);
  assert.equal(state().presses, 3);
});

test(
  'signed desktop plugin gates actual native operations via host and agent session',
  options,
  async (t) => {
    const { signedPackages } = await import('../lib/signed_packages.mjs');
    const { startHost } = await import('../lib/host_process.mjs');
    const { startMockLlm } = await import('../lib/mock_llm.mjs');
    const { extractToolResultText, findToolResults } = await import('../lib/scenario_helpers.mjs');
    const kit = signedPackages();
    const mock = await startMockLlm();
    let host;
    t.after(async () => {
      await host?.stop();
      await mock.close();
      kit.cleanup();
    });
    kit.options.env.AGISTACK_CUA_HELPER_BIN = helper;
    host = await startHost(kit.options);
    await kit.install(host, ['cua', 'llm-router', 'agent-runtime']);
    const base = '/api/v1/p/agistack.cua';
    const get = (path) => host.json('GET', base + path);
    const post = (path, json) => host.json('POST', base + path, { json });
    const status = await get('/status');
    assert.ok(status.mounted && status.connected);
    const sys = await get('/access/system');
    assert.equal(sys.supports_system_input, false);
    assert.equal(sys.accessibility, 'granted');
    assert.equal(sys.screen_recording, 'granted');
    assert.equal((await get('/access/system-input')).blocked, true);
    assert.equal((await host.request('GET', base + '/access/system', { auth: 'none' })).status, 401);
    assert.equal(
      (
        await host.request('POST', base + '/access/decision', {
          json: { id: 'com.apple.Passwords', decision: 'always_allow' },
        })
      ).status,
      403,
    );
    assert.equal((await host.configureMockLlm(mock)).ok, true);
    const { id, state, select } = await fixture(t);
    let index = 0;
    const run = async (code, error, check, existingSession) => {
      const callId = 'cua-call-' + ++index;
      const { session_id } = existingSession ?? (await host.createSession({ title: callId }));
      const session = '/api/v1/p/agistack.agent-runtime/sessions/' + session_id;
      mock.clearQueue();
      mock.enqueueTurns([
        { toolCalls: [{ id: callId, name: 'cua_run_code', arguments: { code } }] },
        { text: 'done' },
      ]);
      await host.json('POST', session + '/messages', {
        json: { message: 'Test isolated Computer Use fixture.' },
      });
      const events = await host.json('GET', session + '/events');
      const result = findToolResults(events, callId)[0];
      const text = extractToolResultText(result);
      assert.equal(result?.is_error, !!error, text.slice(0, 300));
      if (error) assert.match(text, error);
      if (check) check(result);
      return text;
    };
    const press =
      select +
      `
    const tree = await win.getAccessibilityTree();
    const row = tree.split("\\n").find(l=>l.includes("CUA Apply"));
    const result = await win.invoke(row.match(/\\[([^\\]]+)\\]/)[1]);
    return result.dispatched ? "fixture-invoked" : "failed";`;
    await run(press, /APP_CONSENT_REQUIRED/);
    assert.equal(state().presses, 0);
    assert.equal((await post('/access/decision', { id, decision: 'always_allow' })).grants[0].id, id);
    // The real model first confused a bundle ID with an appHandle. A later
    // program clicked a text field. Both rejections predate any native write.
    const recovery = await host.createSession({ title: 'Recover from invalid controls' });
    const path = '/api/v1/p/agistack.agent-runtime/sessions/' + recovery.session_id;
    const fieldClick =
      select +
      'const fields = await win.getElements(); return await win.click(fields.find(f=>f.canSetValue).elementId)';
    const write =
      select +
      'const fields = await win.getElements(); await win.setValue(fields.find(f=>f.canSetValue).elementId,"recovered");';
    mock.clearQueue();
    mock.enqueueTurns([
      {
        toolCalls: [
          { id: 'bad-handle', name: 'cua', arguments: { method: 'getState', params: { appHandle: id } } },
        ],
      },
      { toolCalls: [{ id: 'not-pressable', name: 'cua_run_code', arguments: { code: fieldClick } }] },
      { toolCalls: [{ id: 'fixed', name: 'cua_run_code', arguments: { code: write } }] },
      { text: 'recovered' },
    ]);
    const turn = await host.json('POST', path + '/messages', {
      json: { message: 'Repair the rejected actions.' },
    });
    assert.equal(turn.reason, 'completed');
    const resultLog = findToolResults(await host.json('GET', path + '/events'));
    assert.deepEqual(
      resultLog.map((r) => r.is_error),
      [true, true, false],
    );
    assert.match(extractToolResultText(resultLog[0]), /INVALID_APP_HANDLE/);
    assert.match(extractToolResultText(resultLog[1]), /not_pressable/);
    await waitUntil(() => state().text === 'recovered', { label: 'corrected input' });
    // Once a program actually mutated the window it must not automatically replay.
    mock.clearQueue();
    const interrupted = write + 'throw new Error("after-write");';
    mock.enqueueTurns([
      { toolCalls: [{ id: 'partial-write', name: 'cua_run_code', arguments: { code: interrupted } }] },
      { text: 'unexpected' },
    ]);
    const unknown = await host.json('POST', path + '/messages', {
      json: { message: 'Simulate failure after write.' },
    });
    assert.equal(unknown.reason, 'error');
    assert.match(await run(press), /fixture-invoked/);
    await waitUntil(() => state().presses === 1, { label: 'native feedback from installed plugin' });
    const handle = (await run(select + 'return app.appHandle')).match(/[0-9a-fA-F-]{36}/)?.[0];
    assert.ok(handle);
    await run(
      `return await tools.cua({method:"listWindows",params:{appHandle:"${handle}"}})`,
      /INVALID_APP_HANDLE/,
    );
    const visionSession = await host.createSession({ title: 'CUA screenshot and click' });
    const observe =
      select + 'inspect(await win.getScreenshot()); return "capture:" + app.appHandle + ":" + win.windowId';
    const screenshotText = await run(
      observe,
      null,
      (result) => {
        const media = result.content.filter((block) => block.kind === 'image_ref');
        assert.equal(media.length, 1, 'expected a real image in the tool result');
        assert.equal(media[0].mime_type, 'image/jpeg');
        assert.ok(media[0].media_id && !media[0].media_id.startsWith('data:'));
      },
      visionSession,
    );
    assert.ok(!screenshotText.includes('base64,'));
    const parts = mock.requests.at(-1).body.messages.flatMap((msg) => msg.content);
    const url = parts.find((part) => part.type === 'image_url')?.image_url.url;
    assert.ok(
      url?.startsWith('data:image/jpeg;base64,/9j/') && url.length > 500,
      'next local model request must include the hydrated JPEG',
    );
    const target = screenshotText.match(/capture:([0-9a-fA-F-]{36}):([0-9a-fA-F-]{36})/);
    assert.ok(target, 'screenshot must be accompanied by the selected window handles');
    const params = { appHandle: target[1], windowId: target[2], x: 280, y: 165 };
    const click = `return await tools.cua({method:"click",params:${JSON.stringify(params)}})`;
    await run(click, null, null, visionSession);
    await waitUntil(() => state().presses === 2, { label: 'same-session click after image delivery' });
    await run(click, /screenshot_required/i, null, visionSession);
    const before = (await get('/status')).active_sessions;
    const deleted = await host.json(
      'DELETE',
      '/api/v1/p/agistack.agent-runtime/sessions/' + visionSession.session_id,
    );
    assert.equal(deleted.deleted, true);
    await waitUntil(async () => (await get('/status')).active_sessions === before - 1, {
      label: 'deleted session releases its own CUA handles',
    });
    const reused = await host.createSession({ session_id: visionSession.session_id, title: 'Reused ID' });
    assert.equal(reused.session_id, visionSession.session_id);
    await run(click, /INVALID_APP_HANDLE/, null, reused);
    assert.equal((await post('/access/revoke', { id })).revoked, true);
    await run(press, /APP_CONSENT_REQUIRED/);
    assert.equal((await post('/access/decision', { id, decision: 'always_deny' })).refusals[0].id, id);
    await run(press, /APP_ACCESS_DENIED/);
    assert.equal((await post('/access/retry-approval', { id })).cleared, true);
    assert.equal(state().presses, 2);
    assert.equal((await get('/access/applications')).grants.length, 0);
  },
);
