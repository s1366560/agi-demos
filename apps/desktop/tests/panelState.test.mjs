import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, readdir, rm, stat, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { bindRecoveryStores, localPanelState, localRecovery } from '../dist/recoveryStore.js';

const owner = JSON.stringify(['tenant', 'user', 'project']);
const scope = (session, plugin = 'example.layout', identity = owner) =>
  JSON.stringify([identity, plugin, session]);

async function temporaryRoot(t) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'agistack-panels-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  return root;
}

test('persistent preferences and layouts are separate per owner, plugin, and session', async t => {
  const root = await temporaryRoot(t);
  const state = (key, body) => localPanelState(root, owner, key, body);
  assert.equal(await state(scope(null)), null);
  assert.equal(await state(scope(null), '{"rows":3}'), '{"rows":3}');
  await state(scope('first'), '{"right":{"open":true}}');
  assert.equal(await state(scope(null)), '{"rows":3}');
  assert.equal(await state(scope('first')), '{"right":{"open":true}}');
  assert.equal(await state(scope('second')), null);
  assert.equal(await state(scope('first', 'other.layout')), null);
  const other = JSON.stringify(['tenant', 'user', 'other-project']);
  await assert.rejects(localPanelState(root, other, scope('first')));
  assert.equal(await localPanelState(root, other, scope('first', 'example.layout', other)), null);
  await assert.rejects(localRecovery(root, owner, scope('first')));
  const draft = scope('first', 'agistack.agent-runtime');
  await localRecovery(root, owner, draft, { draft: 'test draft' });
  assert.equal(await state(draft), null);
  await state(draft, '{}');
  assert.equal((await localRecovery(root, owner, draft)).draft, 'test draft');
});

test('invalid scopes and malformed or oversized state never overwrite a valid object', async t => {
  const root = await temporaryRoot(t);
  const state = (key, value) => localPanelState(root, owner, key, value);
  for (const key of [
    null, {}, '[', '{}', '[]', JSON.stringify([owner, 'test']), scope(''), scope(123),
    scope('a'.repeat(2049)), scope('id', '../test'), scope('id', 'host'), scope('id', 'No'),
  ]) await assert.rejects(state(key, '{}'));
  await assert.rejects(localPanelState(root, '', scope('id', 'other', ''), '{}'));
  const key = scope('first');
  await state(key, '{}');
  for (const value of [
    null, 12, {}, [], '', 'nope', 'null', '[]', '"string"', 'false', '1',
    JSON.stringify({ text: '宽'.repeat(100000) }),
  ]) await assert.rejects(state(key, value));
  assert.equal(await state(key), '{}');
});

test('concurrent saves run in order and publish a single private file with an opaque name', async t => {
  const root = await temporaryRoot(t);
  const state = value => localPanelState(root, owner, scope('session-a'), value);
  const bodies = Array.from({ length: 20 }, (_, i) => JSON.stringify({ i }));
  const saved = await Promise.all(bodies.flatMap(body => [state(body), state()]));
  assert.deepEqual(saved, bodies.flatMap(body => [body, body]));
  const dir = path.join(root, 'panel-state');
  const files = await readdir(dir);
  assert.equal(files.length, 1);
  assert.match(files[0], /^[0-9a-f]{64}\.json$/);
  const file = path.join(dir, files[0]);
  if (process.platform !== 'win32') {
    assert.equal((await stat(dir)).mode & 0o077, 0);
    assert.equal((await stat(file)).mode & 0o077, 0);
  }
  assert.equal(await readFile(file, 'utf8'), bodies.at(-1));
});

test('rejects invalid on-disk contents and linked files or directories', async t => {
  const root = await temporaryRoot(t);
  const state = value => localPanelState(root, owner, scope(null), value);
  await state('{}');
  const dir = path.join(root, 'panel-state');
  const file = path.join(dir, (await readdir(dir))[0]);
  await writeFile(file, '[]');
  await assert.rejects(state());
  await writeFile(file, JSON.stringify({ text: 'a'.repeat(262144) }));
  await assert.rejects(state());
  if (process.platform === 'win32') return;
  const outside = path.join(root, 'outside');
  await writeFile(outside, '{"other":true}');
  await rm(file);
  await symlink(outside, file);
  await assert.rejects(state());
  await assert.rejects(state('{}'));
  assert.equal(await readFile(outside, 'utf8'), '{"other":true}');
  await rm(dir, { recursive: true });
  await symlink(root, dir);
  await assert.rejects(state());
  await assert.rejects(state('{}'));
});

test('both IPC stores require a trusted sender and the current host identity', async t => {
  const root = await temporaryRoot(t);
  const handlers = {};
  const ipc = { handle: (name, callback) => { handlers[name] = callback; } };
  const trusted = {};
  let handshake = { port: 40000 };
  const identity = t.mock.method(globalThis, 'fetch', async () =>
    Response.json({ tenant_id: 'tenant', user_id: 'user', project_id: 'project' }));
  bindRecoveryStores(ipc, event => assert.equal(event, trusted),
    () => handshake && { handshake, secret: 'test' }, () => root);
  const state = handlers['desktop:panel-state'];
  const recovery = handlers['desktop:recovery'];
  await assert.rejects(state({}, scope(null)));
  await assert.rejects(recovery({}, scope('session', 'agistack.bot')));
  assert.equal(identity.mock.callCount(), 0);
  await state(trusted, scope(null), '{"rows":2}');
  await recovery(trusted, scope('session', 'agistack.bot'));
  assert.equal(identity.mock.callCount(), 1);
  handshake = { port: 40001 };
  assert.equal(await state(trusted, scope(null)), '{"rows":2}');
  assert.equal(identity.mock.callCount(), 2);
  handshake = { port: 40002 };
  const pending = state(trusted, scope(null), '{"rows":8}');
  handshake = undefined;
  await assert.rejects(pending);
  await assert.rejects(state(trusted, scope(null)));
  assert.equal(await localPanelState(root, owner, scope(null)), '{"rows":2}');
});
