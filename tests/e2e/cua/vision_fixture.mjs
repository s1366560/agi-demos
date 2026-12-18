// Deterministic native preflight. Only this test reads the private answers to
// drive the disposable window. There is no model or network dependency.
import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, waitUntil } from '../lib/env.mjs';
import { McpStdioClient } from '../lib/mcp_stdio.mjs';
import { fixture } from './probe.mjs';

const helper = process.env.AGISTACK_CUA_TEST_HELPER;
const options = { skip: process.platform !== 'darwin' || !helper };

test('macOS visual challenge hides instructions from AX and accepts retries', options, async (t) => {
  const mcp = new McpStdioClient({
    command: assertBinaryExists('cua-mcp'),
    args: ['--helper-bin', resolve(helper)],
  });
  t.after(() => mcp.close());
  await mcp.initialize();
  const call = async (code) => {
    const { result } = await mcp.callTool('cua_run_code', { code });
    const [metadata, image] = result.content;
    if (result.isError) assert.fail(metadata.text.slice(0, 300));
    return { value: JSON.parse(metadata.text).output.result, image };
  };
  const { value: caps } = await call('return await cua.getCapabilities()');
  assert.ok(caps.accessibility && caps.screenRecording, 'macOS Accessibility and Screen Recording required');
  const { state, select, change } = await fixture(t, 'VisionFixture.swift');
  const target = select.replace('AGI CUA Test', 'CUA Dispatch');
  const lookup =
    target +
    `
    const tree = await win.getAccessibilityTree();
    const el = (label) => tree.split("\\n").find(l => l.includes(label)).match(/\\[([^\\]]+)\\]/)[1];`;
  const observe = async () => {
    const { phase, code, attempts, selected, text, success } = state();
    assert.deepEqual(
      { attempts, selected, text, success },
      { attempts: 0, selected: '', text: '', success: false },
    );
    const { value, image } = await call(
      lookup +
        `
      const actions = {};
      for (const label of ["Red", "Green", "Blue", "CUA Confirm"]) {
        actions[label] = await win.listActions(el(label));
      }
      const shot = await win.getScreenshot();
      inspect(shot);
      return {tree, actions, width:shot.width, height:shot.height};`,
    );
    // A numeric challenge can coincidentally occur within an element UUID.
    const tree = value.tree.replace(/\[el-[^\]]+\]/g, '');
    assert.ok(!tree.includes(code), 'random code leaked into AX');
    assert.doesNotMatch(tree, /Enter code|Select color/);
    assert.match(tree, /AXTextField.*CUA Code/);
    for (const label of ['Red', 'Green', 'Blue', 'CUA Confirm']) {
      const rows = tree.split('\n').filter((line) => line.includes(label));
      assert.equal(rows.length, 1, 'each label should occur only on its own button');
      // macOS exposes a push-on/push-off NSButton as an AXCheckBox.
      if (label !== 'CUA Confirm') {
        assert.match(rows[0], /AX(?:Button|CheckBox) "(Red|Green|Blue)"(?: 0)?\s*$/);
      }
      assert.ok(value.actions[label].includes('AXPress'), label);
    }
    assert.equal(image?.type, 'image');
    assert.equal(image.mimeType, 'image/jpeg');
    const jpeg = Buffer.from(image.data, 'base64');
    assert.equal(jpeg.readUInt16BE(0), 0xffd8);
    assert.equal(jpeg.readUInt16BE(jpeg.length - 2), 0xffd9);
    assert.ok(jpeg.length > 1000 && jpeg.length <= 45 * 1024);
    assert.equal(value.width, 520);
    assert.ok(value.height >= 340 && value.height <= 420);
    t.diagnostic(
      `Phase ${phase}: ${value.width}x${value.height}, JPEG ${jpeg.length} bytes, four AXPress controls`,
    );
    return jpeg;
  };

  const submit = async (text, color, success) => {
    const { attempts, order } = state();
    // The centers are in content coordinates, measured from the bottom edge
    // to account for differences in title bar height across macOS releases.
    const x = 96 + 164 * order.indexOf(color);
    await call(
      lookup +
        `
      await win.setValue(el("CUA Code"), ${JSON.stringify(text)});
      const shot = await win.getScreenshot();
      return await win.click([${x}, shot.height - 106]);`,
    );
    await waitUntil(() => state().text === text && state().selected === color, {
      label: 'fixture selection',
    });
    await call(lookup + 'return await win.invoke(el("CUA Confirm"))');
    await waitUntil(() => state().attempts === attempts + 1, { label: 'fixture submission' });
    assert.equal(state().success, success);
    const { value: tree } = await call(target + 'return await win.getAccessibilityTree()');
    assert.match(tree, success ? /Success/ : /Incorrect/);
  };

  const first = state();
  const jpeg = await observe();
  const other = first.order.find((color) => color !== first.color);
  await submit(first.code, other, false);
  await submit(first.code, first.color, true);
  await change(2);
  const second = state();
  assert.notEqual(second.code, first.code);
  assert.notEqual(second.color, first.color);
  assert.notDeepEqual(second.order, first.order);
  const next = await observe();
  assert.ok(!jpeg.equals(next), 'phase change did not refresh the image');
  await submit(first.code, second.color, false);
  await submit(second.code, second.color, true);
  assert.deepEqual(
    state().history.map(({ phase, success }) => [phase, success]),
    [
      [1, false],
      [1, true],
      [2, false],
      [2, true],
    ],
  );
});
