import assert from 'node:assert/strict';
import { waitUntil } from './env.mjs';
import { findEventsByType, getEventData } from './scenario_helpers.mjs';
import { connectRawWs, connectTicketWs } from './ws_client.mjs';

const agent = 'agistack.agent-runtime';

// 0.3.1 normalizes arrays of text parts. Deliver the second array after
// rollback, so finishing with 0.3.0 would lose text or fail the request.
function segmented(gate, first, last) {
  return async (_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
    function send(parts, finish_reason) {
      const content = parts.map(text => ({ type: 'text', text }));
      const choices = [{ index: 0, delta: { content }, finish_reason }];
      response.write('data: ' + JSON.stringify({ id: 'chatcmpl-parts', choices }) + '\n\n');
    }
    send(first, null);
    await gate.promise;
    if (response.destroyed) return;
    send(last, 'stop');
    response.end('data: [DONE]\n\n');
  };
}

// Callers own all gates and sockets so even a failed assertion unblocks the upstream.
export function heldTurns({ host, auth, get, mock, sockets, gates }) {
  return async function pause(id, parts = false) {
    await host.createSession({ session_id: id, title: id }, auth);
    const url = host.wsUrl + '/api/v1/ws';
    const ws = auth
      ? await connectTicketWs(url + '?ticket=' + encodeURIComponent((await host.issueWsTicket(auth)).ticket))
      : await connectRawWs(url, { headers: host.authHeaders() });
    sockets.push(ws);
    ws.sendJson({ type: 'subscribe', session_id: id });
    const projection = f => f.wire === 'projection' && f.session_id === id;
    await ws.waitForJson(projection, 10000);
    const gate = Promise.withResolvers();
    gates.push(gate);
    const first = [id, '-start'], last = ['-after', '-switch'];
    const prefix = first.join(''), suffix = last.join('');
    const command = { type: 'send_message', session_id: id, message: 'request-' + id, operation_id: 'op-' + id };
    if (parts) mock.enqueueScript(segmented(gate, first, last));
    else mock.enqueueTurn({ text: [prefix, suffix], beforeChunk: i => i === 1 ? gate.promise : undefined });
    const frames = () => ws.jsonFrames.filter(f => f.session_id === id);
    const text = () => frames().filter(f => f.wire === 'stream_frame' && f.frame.frame === 'text_delta')
      .map(f => f.frame.text).join('');
    ws.sendJson(command);
    await waitUntil(() => text() === prefix, { label: 'initial streamed text ' + id, timeoutMs: 15000 });
    const body = mock.requests.filter(r => r.body?.messages).at(-1).body;
    assert.equal(body.stream, true);
    assert.equal(body.model, 'mock-gpt-4');
    const inputs = body.messages.filter(m => m.role === 'user');
    const textOf = content => typeof content === 'string' ? content : content.map(part => part.text).join('');
    assert.equal(textOf(inputs[0].content), command.message);
    const events = () => get('/api/v1/p/' + agent + '/sessions/' + id + '/events');
    return {
      async pending() {
        assert.equal(text(), prefix);
        assert.equal(findEventsByType(await events(), 'turn_end').length, 0);
      },
      async finish() {
        gate.resolve();
        await ws.waitForJson(f => projection(f) && f.snapshot.last_turn_end_reason === 'completed', 15000);
        assert.equal(text(), prefix + suffix);
        const rows = await events();
        // The provider encodes injected context as user messages too. Check
        // the durable source of each input and its position on the wire.
        const messages = findEventsByType(rows, 'user_message').map(getEventData);
        assert.equal(messages[0].source.kind, 'user');
        assert.equal(messages.length, inputs.length);
        const allowed = new Set(['skill-catalog', 'runtime_reminder']);
        for (const [index, message] of messages.entries()) {
          if (index > 0) {
            assert.equal(message.source.kind, 'injected');
            assert.ok(allowed.delete(message.source.producer), 'Unexpected or repeated injected message');
          }
          assert.equal(textOf(message.content), textOf(inputs[index].content));
        }
        assert.equal(findEventsByType(rows, 'turn_end').length, 1);
        const answers = findEventsByType(rows, 'assistant_message');
        assert.equal(answers.length, 1);
        assert.ok(JSON.stringify(answers[0]).includes(prefix + suffix));
        assert.deepEqual(frames().filter(f => f.wire === 'session_event').map(f => f.event.seq), rows.map(r => r.seq));
      },
    };
  };
}
