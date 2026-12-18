import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { createWindowFilter } from './window_filter.mjs';

const hash = (value) => createHash('sha256').update(value).digest('hex');
const receipt = { role: 'AXTextField', description: 'Receipt', value: '合计 100', canSetValue: true };
const text = { role: 'AXTextArea', value: 'Pending order', canSetValue: true };
const item = { role: 'AXTextField', value: 'CUA-RIVER-21', canSelect: true, selected: true };

async function fixture(kind, elements = []) {
  const target = { id: kind, kind, title: 'CUA Orders 123abc', files: ['CUA-RIVER-21.txt'] };
  const state = { windows: [{ title: target.title, windowId: 'win' }], elements, audit: [], calls: [] };
  let id = 0;
  let handles = 0;
  const rpc = async ({ id, method, params }) => {
    state.calls.push(method);
    let result = { dispatched: true };
    if (method === 'getApp') result = { appHandle: String(++handles), retiredAppHandles: state.retired };
    if (method === 'listWindows') result = state.windows;
    if (method === 'getState') {
      state.afterRead?.();
      assert.equal(params.details, true);
      const rows = state.elements.map((e, i) => ({ ...e, elementId: 'el-' + i }));
      result = { elements: rows, tree: rows.map((e) => '[' + e.elementId + '] ' + e.value).join('\n') };
    }
    if (method === 'screenshot') {
      state.afterCapture?.();
      result = { image: 'sensitive data' };
    }
    return { id, result };
  };
  const filter = createWindowFilter([target], rpc, (record) => state.audit.push(record));
  const send = (method, params = {}) =>
    filter({
      id: ++id,
      method,
      params: { session_id: 'sid', input_generation: 'gen', appHandle: '1', windowId: 'win', ...params },
    });
  await send('getApp', { selector: kind });
  await send('listWindows');
  return { ...state, send, target, state };
}

test('proxy rechecks ownership before editing and before returning a screenshot', async () => {
  const { send, state, calls, audit, target } = await fixture('browser', [receipt]);
  state.windows[0].title = target.title + ' - Google Chrome for Testing';
  await send('getState');
  assert.equal(audit.at(-1).valueHash, hash(receipt.value));
  state.windows[0].title = 'Other ' + target.title;
  assert.ok((await send('setValue', { elementId: 'el-0', value: 'ok' })).error);
  assert.ok(!calls.includes('setValue'));
  state.windows[0].title = target.title;
  await send('listWindows');
  state.afterCapture = () => {
    state.windows[0].title = 'Other';
  };
  const reply = await send('screenshot');
  assert.ok(reply.error);
  assert.equal(reply.result, undefined);
  assert.equal(audit.filter((e) => e.method === 'listWindows').length, 2);
});

test('receipt, button and status rows cannot stand in for one another', async () => {
  const { send, audit } = await fixture('browser', [
    receipt,
    { role: 'AXStaticText', value: 'Order accepted' },
    { role: 'AXTextField', value: 'Ready', canSetValue: true },
    { role: 'AXButton', title: 'Submit order' },
  ]);
  const { result } = await send('getState', { details: true });
  assert.deepEqual(
    result.elements.map((e) => e.elementId),
    ['el-0', 'el-1', 'el-3'],
  );
  assert.equal(audit.at(-1).accepted, true);
  assert.ok(!JSON.stringify(audit).includes(receipt.value));
  assert.ok((await send('setValue', { elementId: 'el-2', value: 'bad' })).error);
  assert.ok((await send('setValue', { elementId: 'el-0', value: 'ok' })).result);
  assert.ok((await send('invoke', { elementId: 'el-3' })).result);
});

test('TextEdit requires its exact document and a single text area', async () => {
  const { send, state, target, audit } = await fixture('text', [text]);
  state.windows[0].title = target.title + ' — 已编辑';
  const { result } = await send('getState');
  assert.equal(result.elements, undefined);
  assert.equal(audit.at(-1).valueHash, hash(text.value));
  state.elements = [text, text];
  assert.equal((await send('getState')).result.tree, '');
  assert.equal(audit.at(-1).valueHash, null);
  assert.ok((await send('setValue', { elementId: 'el-0', value: 'x' })).error);
  state.windows[0].title = target.title + '.backup';
  assert.ok((await send('getState')).error);
});

test('Finder uses fixture filenames and scoped window IDs across app handles', async () => {
  const { send, state, target, audit } = await fixture('finder', [item, { ...item, value: 'CUA-OTHER-99' }]);
  const app = (await send('getApp', { selector: 'finder' })).result.appHandle;
  const { result } = await send('getState', { appHandle: app });
  assert.ok(!result.tree.includes('OTHER'));
  assert.equal(audit.at(-1).selected, target.files[0]);
  assert.ok((await send('performAction', { appHandle: app, elementId: 'el-0', action: 'AXSelect' })).result);
  assert.ok((await send('performAction', { appHandle: app, elementId: 'el-1', action: 'AXSelect' })).error);
  assert.ok((await send('getState', { appHandle: app, input_generation: 'other' })).error);
  state.elements = [{ ...item, selected: false }];
  await send('getState');
  assert.equal(audit.at(-1).selected, null);
  state.windows.push({ title: target.title, windowId: 'other' });
  assert.ok((await send('getState')).error);
});

test('a changed title during a read withholds the data and drops window access', async () => {
  const { send, state, audit, target } = await fixture('text', [text]);
  state.afterRead = () => {
    state.windows[0].title = 'Another file';
  };
  const reply = await send('getState', { details: true });
  assert.ok(reply.error);
  assert.equal(reply.result, undefined);
  assert.equal(audit.at(-1).valueHash, undefined);
  assert.equal(audit.at(-1).blocked, true);
  state.windows[0].title = target.title;
  assert.ok((await send('getState')).error);
});

test('retired handles and stopped sessions cannot reuse the shared window grant', async () => {
  const { send, state } = await fixture('text', [text]);
  state.retired = ['1'];
  const second = (await send('getApp', { selector: 'text' })).result.appHandle;
  assert.ok((await send('getState')).error);
  assert.ok((await send('getState', { appHandle: second })).result);
  await send('stop_session');
  assert.ok((await send('getState', { appHandle: second })).error);
  const third = (await send('getApp', { selector: 'text' })).result.appHandle;
  assert.ok((await send('getState', { appHandle: third })).error);
});
