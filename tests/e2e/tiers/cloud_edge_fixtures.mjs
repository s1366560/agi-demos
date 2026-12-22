import assert from 'node:assert/strict';
import { symlink } from 'node:fs/promises';
import { join } from 'node:path';
import { createEphemeralDirs, waitUntil } from '../lib/env.mjs';
import { startHost } from '../lib/host_process.mjs';

export async function startCloudReplica({ primary, auth, pgEnv, secretKey, cleanup }) {
  const dirs = await createEphemeralDirs('agistack-cloud-replica-');
  cleanup.add(() => dirs.cleanup());
  // Tickets use PG but the Host still rechecks membership in identity.db.
  // Bootstrapping the same email twice would create two different user IDs.
  await symlink(join(primary.dataDir, 'identity.db'), join(dirs.dataDir, 'identity.db'));
  const replica = await startHost({
    profile: 'cloud', env: pgEnv, secretKey, dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir,
  });
  cleanup.add(() => replica.stop());
  const member = await primary.json('GET', '/api/v1/auth/me', { auth });
  const peer = await replica.json('GET', '/api/v1/auth/me', { auth });
  assert.ok(member.user_id && member.tenant_id);
  assert.equal(peer.user_id, member.user_id);
  assert.equal(peer.tenant_id, member.tenant_id);
  assert.equal(peer.role, member.role);
  return replica;
}

// The device owns the approval challenge. Cloud can observe the pause but
// cannot authorize a decision using a call ID from a projection.
export async function verifyDeviceApproval({ host, auth, ws, taskId, callId, finalText }) {
  const path = '/api/v1/p/agistack.cloud-edge/tasks/' + taskId;
  const read = () => host.json('GET', path, { auth });
  const waitForStatus = (status) => waitUntil(async () => {
    const task = await read();
    return task.status === status ? task : null;
  }, { timeoutMs: 5_000, intervalMs: 50, label: `task ${taskId} ${status}` });

  const paused = await waitForStatus('waiting_approval');
  assert.ok(paused.remote_session_id);
  const response = await host.request('POST', path + '/approve', {
    auth, json: { call_id: callId, decision: 'approve_once' },
  });
  assert.equal(response.status, 400);
  assert.match(response.json.error, /resolve the approval on the target device/);
  assert.deepEqual(await read(), paused);

  // Simulate the original device resuming after a local decision. Wait for
  // the persisted transition before completing the same task.
  ws.sendJson({
    type: 'task_wire_frame', task_id: taskId, topic: 'wire.stream_frame',
    payload: {
      wire: 'stream_frame', session_id: paused.remote_session_id,
      frame: { frame: 'text_delta', turn: 1, step: 2, text: finalText },
    },
  });
  await waitForStatus('running');
  ws.sendJson({ type: 'task_completed', task_id: taskId, final_text: finalText });
  const completed = await waitForStatus('completed');
  assert.equal(completed.remote_session_id, paused.remote_session_id);
  assert.equal(completed.final_text, finalText);
  assert.equal(ws.jsonFrames.some(f => f.type === 'task_approval_resolve' && f.task_id === taskId), false);
}
