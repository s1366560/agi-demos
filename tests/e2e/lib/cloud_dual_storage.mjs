import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { invoke } from './desktop_dual_panels.mjs';
import { findToolResults } from './scenario_helpers.mjs';

// A large tool result stores only a preview in the PostgreSQL session.
// The full result is retrieved via its reservation and the S3 object.
// Put the unique search string outside both preview fragments.
export async function cloudSpill(ctx) {
  const sessionId = 'spill-' + ctx.id.slice('agistack.'.length);
  const path = sessionId + '.txt';
  const marker = randomUUID();
  const padding = ('x'.repeat(128)+'\n').repeat(180);
  writeFileSync(join(ctx.workspaceDir, path), padding + marker + '\n' + padding, {flag:'wx'});
  await ctx.host.createSession({session_id:sessionId, title:sessionId});
  const api = '/api/v1/p/agistack.agent-runtime/sessions/' + sessionId;
  const read = async () => {
    const results = findToolResults(await ctx.get(api+'/events'), 'panel-read-original');
    assert.equal(results.length, 1);
    return results[0].content[0];
  };
  await invoke({...ctx, sessionId, stage:'original'}, 'read', {path});
  const original = await read();
  assert.equal(original.kind, 'spill_preview', 'Expected a stored object, not inline or truncated text');
  assert.ok(original.total_bytes > 32768 && !original.preview.includes(marker));
  let offset;
  return async stage => {
    assert.deepEqual(await read(), original);
    const {spill_id} = original;
    if (stage === 'updated') {
      const result = await invoke({...ctx, sessionId, stage}, 'spill_grep', {spill_id, pattern:marker});
      const {matches} = JSON.parse(result);
      assert.equal(matches.length, 1);
      offset = matches[0].byte_offset;
      assert.ok(offset > 2048 && matches[0].snippet.includes(marker));
    } else {
      assert.equal(stage, 'rollback');
      const result = await invoke({...ctx, sessionId, stage}, 'spill_read',
        {spill_id, start_byte:offset, max_bytes:marker.length, max_lines:1});
      assert.equal(JSON.parse(result).text, marker);
    }
  };
}
