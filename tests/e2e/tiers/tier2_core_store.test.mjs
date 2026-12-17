import assert from 'node:assert/strict';
import {signedPackages} from '../lib/signed_packages.mjs';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { createEphemeralDirs, sleep } from '../lib/env.mjs';
import { createForeignSqliteDb, openSqliteReadOnly } from '../lib/fixtures.mjs';
import { startHost, startHostExpectFailure } from '../lib/host_process.mjs';
import {
  extractToolResultText,
  findEventsByType,
  findToolResults,
  getEventData,
  installTenantPublisher,
  provisionTenantActors,
  registerCleanup,
  startCloudWithSuperadmin,
  startDesktopWithMockLlm,
} from '../lib/scenario_helpers.mjs';
import { connectRawWs, openSseStream } from '../lib/ws_client.mjs';

test('T2-CORE-01: FsObservationPolicy rejects unread edit on existing file and allows read-then-edit', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const filePath = path.join(host.workspaceDir, 'existing.txt');
  await fsp.writeFile(filePath, 'original line one\n', 'utf8');

  const { session_id: sessionId } = await host.createSession({ title: 'Read Before Write' });

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        {
          id: 'call_unread_edit',
          name: 'edit',
          arguments: {
            path: 'existing.txt',
            old_text: 'original line one',
            new_text: 'should fail',
          },
        },
      ],
    },
    {
      toolCalls: [{ id: 'call_read_first', name: 'read', arguments: { path: 'existing.txt' } }],
    },
    {
      toolCalls: [
        {
          id: 'call_edit_after_read',
          name: 'edit',
          arguments: {
            path: 'existing.txt',
            old_text: 'original line one',
            new_text: 'updated after read',
          },
        },
      ],
    },
    { text: 'Edit succeeded after read' },
  ]);

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Edit existing.txt safely' },
  });

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const unreadRes = findToolResults(events, 'call_unread_edit')[0];
  assert.ok(unreadRes, 'Expected tool_result for call_unread_edit');
  assert.equal(unreadRes.is_error, true, 'Unread edit on existing file must be denied');
  assert.match(extractToolResultText(unreadRes), /read|observ|unread|before/i);

  const editRes = findToolResults(events, 'call_edit_after_read')[0];
  assert.ok(editRes);
  assert.equal(editRes.is_error, false);

  const finalContent = await fsp.readFile(filePath, 'utf8');
  assert.equal(finalContent, 'updated after read\n');
});

test('T2-CORE-02: FsObservationPolicy rejects stale write after external modification without clobbering disk', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const filePath = path.join(host.workspaceDir, 'cas_target.txt');
  await fsp.writeFile(filePath, 'version-1\n', 'utf8');

  const { session_id: sessionId } = await host.createSession({ title: 'Stale Write CAS' });

  mockLlm.enqueueTurn({
    toolCalls: [{ id: 'call_cas_read', name: 'read', arguments: { path: 'cas_target.txt' } }],
  });
  mockLlm.enqueueScript(async () => {
    // External writer modifies file on disk after agent read it, advancing mtime/content.
    await sleep(25);
    await fsp.writeFile(filePath, 'external-version-2\n', 'utf8');
    return {
      toolCalls: [
        {
          id: 'call_cas_stale_write',
          name: 'write',
          arguments: { path: 'cas_target.txt', content: 'stale-agent-clobber\n' },
        },
      ],
    };
  });
  mockLlm.enqueueTurn({ text: 'Observed stale conflict cleanly' });

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Read then overwrite cas_target.txt' },
  });

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const staleRes = findToolResults(events, 'call_cas_stale_write')[0];
  assert.ok(staleRes, 'Expected tool_result for call_cas_stale_write');
  assert.equal(staleRes.is_error, true, 'Stale write after external edit must be rejected');
  assert.match(extractToolResultText(staleRes), /stale|modified|changed|conflict|version/i);

  const diskContent = await fsp.readFile(filePath, 'utf8');
  assert.equal(diskContent, 'external-version-2\n', 'External edit must not be clobbered');
});

test('T2-CORE-03: read_only permission preset allows read while denying write and bash with PERMISSION_READ_ONLY', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  await fsp.writeFile(path.join(host.workspaceDir, 'ro.txt'), 'readable-content\n', 'utf8');

  const permResp = await host.json('PUT', '/api/v1/p/agistack.agent-runtime/permissions', {
    json: { preset: 'read_only' },
  });
  assert.equal(permResp.preset, 'read_only');

  const { session_id: sessionId } = await host.createSession({ title: 'Read Only Preset' });
  mockLlm.enqueueTurns([
    {
      toolCalls: [
        { id: 'ro_read', name: 'read', arguments: { path: 'ro.txt' } },
        { id: 'ro_write', name: 'write', arguments: { path: 'bad.txt', content: 'nope' } },
        { id: 'ro_bash', name: 'bash', arguments: { command: 'echo nope' } },
      ],
    },
    { text: 'Checked read_only boundaries' },
  ]);

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Test read_only preset' },
  });
  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );

  const readRes = findToolResults(events, 'ro_read')[0];
  assert.equal(readRes.is_error, false);

  const writeRes = findToolResults(events, 'ro_write')[0];
  assert.equal(writeRes.is_error, true);
  assert.match(extractToolResultText(writeRes), /PERMISSION_READ_ONLY/);

  const bashRes = findToolResults(events, 'ro_bash')[0];
  assert.equal(bashRes.is_error, true);
  assert.match(extractToolResultText(bashRes), /PERMISSION_READ_ONLY/);
});

test('T2-CORE-04: Plan Mode denies mutations, allows read and submit_plan, resumes approval and survives restart', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  await fsp.writeFile(path.join(host.workspaceDir, 'spec.txt'), 'plan-input\n', 'utf8');

  const { session_id: sessionId } = await host.createSession({ title: 'Plan Mode Enforcement' });

  const invalidMode = await host.request(
    'PUT',
    `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`,
    { json: { mode: 'Agent' } },
  );
  assert.equal(invalidMode.status, 400);

  const setPlan = await host.json(
    'PUT',
    `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/mode`,
    { json: { mode: 'plan' } },
  );
  assert.equal(setPlan.mode, 'plan');

  mockLlm.enqueueTurns([
    {
      toolCalls: [
        { id: 'pm_read', name: 'read', arguments: { path: 'spec.txt' } },
        { id: 'pm_write', name: 'write', arguments: { path: 'blocked.txt', content: 'x' } },
        { id: 'pm_bash', name: 'bash', arguments: { command: 'echo blocked' } },
        {
          id: 'pm_ptc',
          name: 'run_code',
          arguments: { source: 'return 1;' },
        },
        {
          id: 'pm_submit',
          name: 'submit_plan',
          arguments: { title: 'Safe Plan', content_markdown: '1. Inspect\n2. Apply' },
        },
      ],
    },
    { text: 'Plan submitted for approval' },
  ]);

  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Draft a plan' },
  });

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  assert.equal(findToolResults(events, 'pm_read')[0].is_error, false);
  assert.equal(findToolResults(events, 'pm_submit')[0].is_error, false);

  for (const blockedId of ['pm_write', 'pm_bash', 'pm_ptc']) {
    const tr = findToolResults(events, blockedId)[0];
    assert.equal(tr.is_error, true, `${blockedId} must be denied in Plan Mode`);
    assert.match(extractToolResultText(tr), /PLAN_MODE_ACTIVE/);
  }

  const planDoc = await host.json('GET', `/api/v1/p/agistack.plan-todo/sessions/${sessionId}/plan`);
  assert.equal(planDoc.title, 'Safe Plan');
  assert.equal(planDoc.status, 'pending_approval');
  mockLlm.enqueueTurns([{ text: 'Continuing the approved plan' }]);
  const base = `/api/v1/p/agistack.plan-todo/sessions/${sessionId}`;
  const approval = await host.json('POST', `${base}/plan/approve`, { json: { approve: true, version: planDoc.version } });
  assert.equal(approval.plan.status, 'approved');
  assert.equal(approval.turn.reason, 'completed');
  const history = await host.json('GET', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`);
  assert.match(JSON.stringify(history), /Continuing the approved plan/);

  const cleanup = registerCleanup(t);
  cleanup.add(() => host.cleanupDirs());
  await host.stop({ keepDirs: true });
  const restarted = await startHost({
    profile: 'desktop', dataDir: host.dataDir, workspaceDir: host.workspaceDir,
  });
  cleanup.add(() => restarted.stop({ keepDirs: true }));
  assert.equal((await restarted.json('GET', `${base}/mode`)).mode, 'execute');
  const restored = await restarted.json('GET', `${base}/plan`);
  assert.equal(restored.status, 'approved');
  assert.equal(restored.content_markdown, planDoc.content_markdown);
});

test('T2-CORE-05: Mid-stream cancellation aborts turn cleanly and persists interrupted assistant_message with partial text', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'Mid-Stream Cancel' });

  const ws = await connectRawWs(`${host.wsUrl}/api/v1/ws`, { headers: host.authHeaders() });
  cleanup.add(() => ws.close());
  ws.sendJson({ type: 'subscribe', session_id: sessionId });
  await ws.waitForJson((f) => f.wire === 'projection' && f.session_id === sessionId, 5000);

  const chunks = Array.from({ length: 40 }, (_, i) => `part-${i} `);
  mockLlm.enqueueTurn({
    text: chunks,
    chunkDelayMs: 60,
  });

  const turnPromise = host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`,
    { json: { message: 'Generate long streaming response' } },
  );

  // Synchronize cancel on host-side WS text_delta receipt so partial text is guaranteed buffered.
  await ws.waitForJson(
    (f) =>
      f.wire === 'stream_frame' &&
      f.session_id === sessionId &&
      f.frame?.frame === 'text_delta' &&
      typeof f.frame?.text === 'string' &&
      f.frame.text.includes('part-0'),
    10_000,
  );
  const cancelResp = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/cancel`,
    { json: {} },
  );
  assert.equal(cancelResp.cancelled, true);

  const turnResp = await turnPromise;
  assert.equal(turnResp.reason, 'aborted');

  const events = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
  );
  const assistantMsgs = findEventsByType(events, 'assistant_message').map(getEventData);
  const interruptedMsg = assistantMsgs.find((m) => m.interrupted === true);
  assert.ok(
    interruptedMsg,
    `Expected persisted assistant_message with interrupted: true; got: ${JSON.stringify(assistantMsgs)}`,
  );
  const textJoined = (interruptedMsg.content || [])
    .filter((b) => typeof b.text === 'string')
    .map((b) => b.text)
    .join('');
  assert.match(textJoined, /part-0/);
});

test('T2-CORE-06: WS protocol returns error on malformed JSON & unknown command, and unsubscribed sockets receive zero broadcasts', async (t) => {
  const { host, mockLlm, cleanup } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'WS Boundary' });

  const ws = await connectRawWs(`${host.wsUrl}/api/v1/ws`, {
    headers: host.authHeaders(),
  });
  cleanup.add(() => ws.close());

  ws.sendText('{invalid-json');
  const err1 = await ws.waitForJson((f) => f.wire === 'error', 5000);
  assert.equal(err1.wire, 'error');

  const countAfterErr1 = ws.jsonFrames.length;
  ws.sendJson({ type: 'unsubscribe', session_id: sessionId });
  const err2 = await ws.waitForJson((f) => f.wire === 'error', 5000, countAfterErr1);
  assert.equal(err2.wire, 'error');

  // Without subscribing to sessionId, run a complete turn and verify zero session broadcasts leak.
  const beforeTurnFrames = ws.jsonFrames.length;
  mockLlm.enqueueTurn({ text: 'Silent to unsubscribed client' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Run turn without WS subscription' },
  });
  await sleep(200);
  const leaked = ws.jsonFrames
    .slice(beforeTurnFrames)
    .filter((f) => f.session_id === sessionId);
  assert.deepEqual(
    leaked,
    [],
    `Unsubscribed WS client received unexpected session frames: ${JSON.stringify(leaked)}`,
  );
});

test('T2-CORE-07: a deliverables revert requires the exact reviewed workspace and file version', async (t) => {
  const cleanup = registerCleanup(t);
  const kit = signedPackages();
  const dirs = kit.options;
  cleanup.add(() => kit.cleanup());
  const file = path.join(dirs.workspaceDir, 'review.txt');
  const git = (...args) => execFileSync('git', [
    '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'core.hooksPath=/dev/null',
    ...args,
  ], { cwd: dirs.workspaceDir, env: { PATH: process.env.PATH, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' } });
  git('init', '-q');
  await fsp.writeFile(file, 'base');
  git('add', 'review.txt');
  git('commit', '-qm', 'test: create review fixture');
  await fsp.writeFile(file, 'edit');
  const host = await startHost(kit.options);
  cleanup.add(() => host.stop({keepDirs:true}));
  await kit.install(host, ['llm-router','agent-runtime','deliverables']);
  const route = '/api/v1/p/agistack.deliverables';
  assert.equal((await host.request('GET',route+'/changes')).status,503);
  const {session_id} = await host.createSession({title:'No workspace'});
  assert.deepEqual(await host.json('GET',route+'/sessions/'+session_id+'/deliverables'),[]);
  await kit.install(host,['dev-workspace']);

  const routes = '/api/v1/p/agistack.deliverables';
  const review = async () => {
    const entries = await host.json('GET', routes + '/changes');
    const item = entries.find(entry => entry.path === 'review.txt');
    assert.ok(item?.revision && item.file_version, 'expected a versioned review');
    return { path: item.path, revision: item.revision, file_version: item.file_version, folder_root: item.folder_root };
  };
  const revert = (json) => host.request('POST', routes + '/revert', { json });
  const initial = await review();
  assert.equal((await revert({ ...initial, file_version: undefined })).status, 409);
  await fsp.writeFile(file, 'next');
  assert.equal((await revert(initial)).status, 409);
  assert.equal(await fsp.readFile(file, 'utf8'), 'next');
  const current = await review();
  assert.notEqual(current.file_version, initial.file_version);
  assert.equal((await revert(current)).status, 200);
  assert.equal(await fsp.readFile(file, 'utf8'), 'base');
});

test('T2-STORE-01: FTS5 search escapes special characters without SQL syntax errors', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: sessionId } = await host.createSession({ title: 'FTS5 Escaping' });

  mockLlm.enqueueTurn({ text: 'Indexed foo-bar and baz:qux cleanly.' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/messages`, {
    json: { message: 'Save foo-bar (alpha) baz:qux' },
  });

  const trickyQueries = [
    '"unclosed',
    'foo-bar',
    'a*b',
    'AND OR NOT',
    '(foo)',
    'foo:bar',
    '"""',
  ];

  for (const q of trickyQueries) {
    const res = await host.request('GET', '/api/v1/p/agistack.agent-runtime/sessions/search', {
      query: { q, limit: 10 },
    });
    assert.equal(res.status, 200, `FTS5 query '${q}' failed with ${res.status}: ${res.text}`);
    assert.ok(Array.isArray(res.json), `Expected array response for query '${q}'`);
    if (q === 'foo-bar') {
      assert.ok(
        res.json.length >= 1 && res.json.some((hit) => hit.session_id === sessionId),
        `Expected >= 1 FTS5 hit matching session ${sessionId} for 'foo-bar', got: ${JSON.stringify(res.json)}`,
      );
    }
  }
});

test('T2-STORE-02: Zero-copy fork GC preserves parent events, segments, and shared attachment blobs after child delete', async (t) => {
  const { host, mockLlm } = await startDesktopWithMockLlm(t);
  const { session_id: parentId } = await host.createSession({ title: 'Parent Session' });

  mockLlm.enqueueTurn({ text: 'Parent durable answer' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/messages`, {
    json: { message: 'Parent prompt' },
  });

  const attBytes = Buffer.from('shared-parent-blob-data');
  const att = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/attachments`,
    {
      json: {
        filename: 'shared.txt',
        mime_type: 'text/plain',
        data_base64: attBytes.toString('base64'),
      },
    },
  );
  const blobPath = path.join(host.dataDir, 'blobs', att.sha256);
  assert.equal(fs.existsSync(blobPath), true);

  const forkResp = await host.json(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/fork`,
    { json: {} },
  );
  const childId = forkResp.session_id;
  assert.ok(childId && childId !== parentId);

  mockLlm.enqueueTurn({ text: 'Child-only answer' });
  await host.json('POST', `/api/v1/p/agistack.agent-runtime/sessions/${childId}/messages`, {
    json: { message: 'Child prompt' },
  });

  const delChild = await host.json(
    'DELETE',
    `/api/v1/p/agistack.agent-runtime/sessions/${childId}`,
  );
  assert.equal(delChild.deleted, true);

  const parentEvents = await host.json(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${parentId}/events`,
  );
  assert.ok(parentEvents.length >= 3, 'Parent events were damaged by child deletion');
  assert.equal(fs.existsSync(blobPath), true, 'Shared blob file was wrongly deleted on child delete');

  const downloadRes = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/attachments/${att.id}`,
  );
  assert.equal(downloadRes.status, 200);
  assert.equal(downloadRes.text, 'shared-parent-blob-data');
});

test('T2-STORE-03: Foreign SQLite application_id causes agistack-host to fail cleanly without overwriting DB', async (t) => {
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-foreign-db-');
  cleanup.add(() => dirs.cleanup());

  const dbPath = path.join(dirs.dataDir, 'agistack.db');
  createForeignSqliteDb(dbPath, 0x12345678);

  const failed = await startHostExpectFailure({
    profile: 'desktop',
    dataDir: dirs.dataDir,
    workspaceDir: dirs.workspaceDir,
  });
  assert.equal(failed.signal, null);
  assert.equal(typeof failed.exitCode, 'number');
  assert.notEqual(failed.exitCode, 0);
  assert.match(failed.stderr, /application_id|foreign|incompatible|unexpected.*database/i);

  // Verify the foreign SQLite database was neither overwritten nor modified on disk.
  const roDb = openSqliteReadOnly(dbPath);
  cleanup.add(() => roDb.close());
  const appId = roDb.prepare('PRAGMA application_id').get();
  assert.equal(appId.application_id, 0x12345678, 'Foreign SQLite application_id was overwritten');
  const row = roDb.prepare('SELECT note FROM foreign_records').get();
  assert.equal(row?.note, 'do-not-overwrite', 'Foreign SQLite table row was altered or dropped');
});

test('T2-STORE-04: Attachment upload boundaries (empty, invalid base64, 404 missing) and empty pagination edge', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const { session_id: sessionId } = await host.createSession({ title: 'Attachment & Pagination Edge' });

  const emptyUpload = await host.request(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    { json: { filename: 'empty.txt', mime_type: 'text/plain', data_base64: '' } },
  );
  assert.equal(emptyUpload.status, 400);

  const invalidB64 = await host.request(
    'POST',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/attachments`,
    { json: { filename: 'bad.txt', mime_type: 'text/plain', data_base64: '!!!not-valid-base64!!!' } },
  );
  assert.equal(invalidB64.status, 400);

  const missingAtt = await host.request(
    'GET',
    '/api/v1/p/agistack.agent-runtime/attachments/att-doesnotexist',
  );
  assert.equal(missingAtt.status, 404);

  const emptyPage = await host.request(
    'GET',
    `/api/v1/p/agistack.agent-runtime/sessions/${sessionId}/events`,
    { query: { before_seq: 1, limit: 5 } },
  );
  assert.equal(emptyPage.status, 200);
  assert.deepEqual(emptyPage.json, []);
  assert.equal(emptyPage.headers.get('x-has-more'), 'false');
});

test('T2-STORE-05: SSE stream rejects unauthenticated clients and isolates topics and tenants', async (t) => {
  const { host, adminAuth, cleanup } = await startCloudWithSuperadmin(t);

  const unauthSse = await openSseStream(`${host.url}/api/v1/events/stream?topics=e2e.alpha`);
  assert.equal(unauthSse.ok, false);
  assert.equal(unauthSse.status, 401);
  await unauthSse.close();

  const alpha = await provisionTenantActors(host, adminAuth, {
    tenantId: 'sse-alpha',
    tenantName: 'SSE Alpha',
  });
  const beta = await provisionTenantActors(host, adminAuth, {
    tenantId: 'sse-beta',
    tenantName: 'SSE Beta',
  });

  const alphaSse = await openSseStream(`${host.url}/api/v1/events/stream?topics=e2e.alpha`, {
    headers: host.authHeaders(alpha.owner.auth),
  });
  cleanup.add(() => alphaSse.close());
  assert.equal(alphaSse.ok, true);

  const publish = await installTenantPublisher(host, adminAuth, ['e2e.alpha', 'e2e.beta']);
  const denied = await host.request('POST', '/api/v1/events/publish', {
    auth: alpha.owner.auth, json: { topic: 'e2e.alpha', payload: {} },
  });
  assert.equal(denied.status, 403);
  // Publish non-matching topic in Tenant A and matching topic in Tenant B — neither should arrive.
  await publish(alpha.owner.auth, 'e2e.beta', { marker: 'wrong-topic' });
  await publish(beta.owner.auth, 'e2e.alpha', { marker: 'wrong-tenant' });
  // Publish matching topic in Tenant A as a fence marker.
  await publish(alpha.owner.auth, 'e2e.alpha', { marker: 'right-tenant-topic', secret: 'redaction-probe' });

  const got = await alphaSse.waitForEvent(
    (ev) => ev.data.includes('right-tenant-topic'),
    10_000,
  );
  assert.match(got.data, /right-tenant-topic/);
  assert.match(got.data, /\[REDACTED\]/);
  assert.ok(!got.data.includes('redaction-probe'));

  const allData = alphaSse.events.map((e) => e.data).join('\n');
  assert.equal(allData.includes('wrong-topic'), false, 'Topic filter leaked e2e.beta');
  assert.equal(allData.includes('wrong-tenant'), false, 'Tenant filter leaked Tenant B event');
});
