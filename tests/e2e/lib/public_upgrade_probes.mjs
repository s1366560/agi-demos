// Exercise the active guest at each stage using a separate disposable session.
// Data created by the new release must still be visible after rollback.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from './env.mjs';
import { findEventsByType, findToolResults } from './scenario_helpers.mjs';

const api = '/api/v1/p/agistack.';
const bot = api + 'bot';
const acpTarget = 'acp:probe';

// One local ACP peer without workspace or network grants. Cloud must
// filter out a Desktop operator's local endpoint on both releases.
const peer = `
  const respond = (id, result) => console.log(JSON.stringify({ jsonrpc:'2.0', id, result }));
  require('node:readline').createInterface({ input:process.stdin }).on('line', line => {
    const { id, method, params } = JSON.parse(line);
    if (method === 'initialize') respond(id, { protocolVersion:1, agentCapabilities:{} });
    if (method === 'session/new') respond(id, { sessionId:'probe-' + process.pid });
    if (method === 'session/prompt') respond(id, {
      stopReason:'end_turn', text:'Peer received ' + params.prompt[0].text,
    });
  });
`;

export function publicProbeEnv(workspaceDir) {
  return {
    AGISTACK_EMBED_URL: undefined,
    AGISTACK_EMBED_API_KEY: undefined,
    OLLAMA_EMBED_MODEL: undefined,
    AGISTACK_BOT_ACP_ENDPOINTS: JSON.stringify([{
      name: 'probe', transport: 'local_stdio', tenant_id: 'default', user_id: 'local-owner',
      command: process.execPath, cwd: workspaceDir, args: ['-e', peer],
    }]),
  };
}

function botProbe({ id, profile, get, post, mock }) {
  const target = id === 'agistack.bot-acp' ? acpTarget : id === 'agistack.bot-agent-bridge' ? 'agent:default' : null;
  const completed = new Map();
  return async stage => {
    const caps = await get(bot + '/capabilities');
    if (target === acpTarget && profile === 'cloud') {
      // A missing bridge leaves endpoints null. An authorized call into
      // the bridge returns an empty set for this unprovisioned Cloud user.
      assert.deepEqual(caps.endpoints, []);
      assert.ok(!caps.targets.includes(acpTarget));
      return;
    }
    if (target) assert.ok(caps.targets.includes(target), target);
    const tag = stage + '-' + randomUUID().slice(0, 8);
    const saved = await post(bot + '/bots', { name:'Probe ' + tag, targets:target ? [target] : [] });
    const message = { message_id:tag, conversation_id:'bot:' + saved.id, text:'Check ' + tag };
    const decide = args => ({ toolCalls:[{ id:randomUUID(), name:'bot_decide', arguments:args }] });
    const answer = 'Confirmed ' + tag;
    const objective = 'objective-' + tag;
    let assigned = false;
    const privateRequests = [];
    mock.setDefaultTurn(({ body }) => {
      const tool = body.tools?.find(t => t.function?.name === 'bot_decide');
      if (!tool) {
        privateRequests.push(JSON.stringify(body.messages));
        return { text:'Agent received ' + objective };
      }
      const actions = tool.function.parameters.properties.action.enum;
      if (target && !assigned && actions.includes('delegate')) {
        assigned = true;
        return decide({ action:'delegate', text:'Check', assignments:[{ target, objective }] });
      }
      if (target && actions.includes('wait')) return decide({ action:'wait', text:'' });
      return decide({ action:'answer', text:answer, verified:true, verification:'Read result' });
    });
    try {
      const receipt = await post(bot + '/messages', message);
      assert.equal(receipt.message_id, tag);
      const tasks = await waitUntil(async () => {
        const { tasks } = await get(bot + '/snapshot');
        const root = tasks.find(t => t.task_id === receipt.task_id);
        return ['completed', 'failed', 'unknown', 'cancelled'].includes(root?.state) && tasks;
      }, { timeoutMs:20000, label:id + ' ' + stage + ' response' });
      assert.equal(privateRequests.length, target === 'agent:default' ? 1 : 0);
      if (privateRequests.length) {
        assert.ok(privateRequests[0].includes(objective));
        for (const prior of completed.values()) assert.ok(!privateRequests[0].includes(prior));
      }
      completed.set(receipt.task_id, answer);
      if (target) {
        const children = tasks.filter(t => t.root_task_id === receipt.task_id && t.target === target);
        assert.equal(children.length, 1);
        assert.ok(children[0].last_heartbeat_ms > 0, 'bridge push persisted');
        completed.set(children[0].task_id, objective);
      }
      for (const [key, text] of completed) {
        const task = tasks.find(t => t.task_id === key);
        assert.equal(task?.state, 'completed');
        assert.ok(task.result.includes(text));
      }
      assert.deepEqual(await post(bot + '/messages', message), receipt);
    } finally {
      mock.setDefaultTurn({ text:'mock-default-response' });
    }
  };
}

export async function businessProbe(options) {
  const { id, host, auth, workspaceDir, sessionId, get, post, mock } = options;
  const plugin = '/api/v1/p/' + id;
  const session = api + 'agent-runtime/sessions/' + sessionId;
  const records = new Map();
  const invoke = async (name, args = {}, route = session) => {
    const call = randomUUID();
    mock.enqueueTurns([
      { toolCalls:[{ id:call, name, arguments:args }] },
      { text:'Completed ' + call },
    ]);
    const turn = await post(route + '/messages', { message:'Invoke ' + name + ' ' + call });
    assert.equal(turn.reason, 'completed', name);
    const results = findToolResults(await get(route + '/events'), call);
    assert.equal(results.length, 1, name);
    assert.equal(results[0].is_error, false, name);
    return results[0].content[0].text;
  };
  switch (id) {
    case 'agistack.cloud-edge': {
      let desktop;
      return async stage => {
        const status = await get(plugin + '/cloud/status');
        assert.equal(status.runtime_profile, options.profile);
        assert.equal(status.connected, false);
        if (options.profile === 'desktop') {
          assert.equal(status.tunnel_state, 'disconnected');
          assert.match(status.device_id, /^dev-[0-9a-f]{12}$/);
          desktop ??= status.device_id;
          assert.equal(status.device_id, desktop, 'Desktop device identity changed during ' + stage);
          return;
        }
        assert.equal(status.tunnel_state, 'server_mode');
        const device_id = 'web-' + stage;
        const presence = await post(plugin + '/devices/presence', {
          device_id, device_name:'Probe ' + stage, kind:'web',
        });
        assert.equal(presence.device_id, device_id);
        records.set(device_id, presence.device_name);
        const { devices } = await get(plugin + '/devices');
        for (const [key, name] of records) {
          const row = devices.find(d => d.device_id === key);
          assert.equal(row?.kind, 'web');
          assert.equal(row.device_name, name);
        }
      };
    }
    case 'agistack.cloud-sandbox':
      return async () => {
        const status = await get(plugin + '/status');
        assert.equal(status.active_provider, 'cubesandbox');
        assert.equal(status.fallback_provider, 'docker');
        assert.equal(status.fallback_enabled, true);
        const { providers } = await get(plugin + '/providers');
        assert.deepEqual(providers.filter(p => p.active).map(p => p.provider_id), [status.active_provider]);
        assert.ok(providers.some(p => p.provider_id === status.fallback_provider));
      };
    case 'agistack.bot':
    case 'agistack.bot-agent-bridge':
    case 'agistack.bot-acp':
      return botProbe(options);
    case 'agistack.deliverables':
      return async stage => {
        const title = 'Report ' + stage;
        await invoke('present_deliverable', { kind:'report', title, content:'Text ' + stage });
        const rows = await get(plugin + '/sessions/' + sessionId + '/deliverables');
        records.set(title, 'Text ' + stage);
        assert.equal(rows.length, records.size);
        for (const row of rows) assert.equal(row.content, records.get(row.title));
      };
    case 'agistack.memory-graph':
      return async stage => {
        const memory = { title:'Memory ' + stage, content:'Note ' + stage };
        const saved = await post(plugin + '/memories', memory);
        assert.ok(saved.id && !records.has(saved.id));
        records.set(saved.id, memory);
        const rows = await get(plugin + '/memories');
        for (const [key, item] of records) {
          const row = rows.find(r => r.id === key);
          assert.equal(row?.title, item.title);
          assert.equal(row.content, item.content);
        }
      };
    case 'agistack.observability':
      return async stage => {
        const before = await get(plugin + '/summary');
        mock.enqueueTurn({ text:stage });
        await post(session + '/messages', { message:'Observe ' + stage });
        const panel = await get(plugin + '/summary?include_audit=true');
        assert.ok(!panel.failed_stage);
        assert.ok(panel.summary.total_turns > before.total_turns);
        assert.ok(Array.isArray(panel.audit));
      };
    case 'agistack.orchestration':
      return async stage => {
        const path = plugin + '/schedules';
        const saved = await post(path, {
          scope_id:sessionId, kind:'after', after_seconds:86400, title:stage, prompt:'Run ' + stage,
        });
        assert.ok(saved.id && !records.has(saved.id));
        records.set(saved.id, stage);
        const rows = await get(path + '?scope=' + encodeURIComponent(sessionId));
        for (const [key, title] of records) assert.equal(rows.find(r => r.id === key)?.title, title);
      };
    case 'agistack.plan-todo': {
      // Plans pin their creating artifact. A new release needs its own
      // session, even while the previous approval is still live.
      return async stage => {
        for (const [sid, title] of records) {
          const path = plugin + '/sessions/' + sid + '/plan';
          const plan = await get(path);
          assert.equal(plan.status, 'pending_approval');
          assert.equal(plan.title, title);
          if (stage === 'rollback' && sid !== sessionId) {
            const command = { version:plan.version, approve:true };
            mock.enqueueTurn({ text:'Continued after approval' });
            const approve = () => post(path + '/approve', command);
            const { receipt } = await approve();
            assert.ok(receipt.approve && receipt.operation_id);
            assert.equal((await approve()).receipt.operation_id, receipt.operation_id);
            const saved = await get(path);
            assert.equal(saved.status, 'approved');
            assert.equal(saved.receipt.operation_id, receipt.operation_id);
            const rows = await get(api + 'agent-runtime/sessions/' + sid + '/events');
            const resumed = findEventsByType(rows, 'user_message')
              .filter(row => JSON.stringify(row).includes('op-' + receipt.operation_id));
            assert.equal(resumed.length, 1);
          }
        }
        const sid = stage === 'original' ? sessionId : sessionId + '-' + stage;
        const title = 'Plan ' + stage;
        if (sid !== sessionId) await host.createSession({ session_id:sid, title }, auth);
        const path = plugin + '/sessions/' + sid;
        await host.json('PUT', path + '/mode', { auth, json:{ mode:'plan' } });
        await invoke('submit_plan', { title, content_markdown:'- [ ] Check ' + stage },
          api + 'agent-runtime/sessions/' + sid);
        const plan = await get(path + '/plan');
        assert.equal(plan.status, 'pending_approval');
        assert.equal(plan.title, title);
        assert.equal(plan.version, 1);
        records.set(sid, title);
        return sid;
      };
    }
    case 'agistack.plugin-tools':
      return async stage => {
        if (options.profile === 'cloud') {
          // In Cloud the tool caller is a session identity. Verify the
          // guest's catalog interceptor, without requesting admin access.
          const from = mock.requests.length;
          const reply = 'Catalog check ' + stage;
          mock.enqueueTurn({ text:reply });
          const turn = await post(session + '/messages', { message:reply });
          assert.equal(turn.reason, 'completed');
          assert.equal(turn.final_text, reply);
          const request = mock.requests.slice(from).find(row => row.body?.messages);
          const names = request.body.tools.map(tool => tool.function.name);
          for (const name of ['plugin_market', 'plugin_manager', 'runtime_inspect', 'session_plugin', 'plugin_recommend']) {
            assert.equal(names.filter(n => n === name).length, 1, name);
          }
          return;
        }
        const result = JSON.parse(await invoke('runtime_inspect', { scope:'runtime' }));
        assert.equal(result.scope, 'runtime');
        assert.equal(result.profile, options.profile);
        assert.ok(result.active_plugins.includes(id));
      };
    case 'agistack.ptc-wasm':
      return async stage => {
        const source = 'return "result-' + stage + '-" + (6 * 7);';
        const text = await invoke('run_code', { source });
        assert.ok(text.includes('result-' + stage + '-42'));
      };
    case 'agistack.skills-rules': {
      const dir = join(workspaceDir, '.agents/skills/public-upgrade');
      mkdirSync(dir, { recursive:true });
      return async stage => {
        const description = 'Probe ' + stage;
        writeFileSync(join(dir, 'SKILL.md'), '---\nname: public-upgrade\ndescription: ' + description + '\n---\nTest');
        const counts = await post(plugin + '/reload', {});
        const rows = await get(plugin + '/skills');
        assert.equal(counts.skills_count, rows.length);
        assert.equal(rows.find(item => item.name === 'public-upgrade')?.description, description);
      };
    }
    case 'agistack.subagent-team':
      return async stage => {
        const subject = 'Review ' + stage;
        const task = JSON.parse(await invoke('team_task_create', { id:stage, subject }));
        assert.equal(task.revision, 1);
        records.set(task.id, subject);
        const board = JSON.parse(await invoke('team_task_list'));
        assert.equal(board.tasks.length, records.size);
        for (const item of board.tasks) assert.equal(item.subject, records.get(item.id));
      };
    case 'agistack.workflows': {
      const workflow = 'upgrade-' + randomUUID().slice(0, 8);
      const path = plugin + '/workflows';
      await post(path, { id:workflow, name:'Compute', steps:[{ kind:'ptc_script', id:'product', source:'return 6 * 7;' }] });
      return async () => {
        const run = await post(path + '/' + workflow + '/run', { session_id:sessionId });
        assert.equal(run.status, 'completed');
        assert.deepEqual(run.steps.map(step => step.output), ['42']);
      };
    }
    case 'agistack.opensky': {
      const path = plugin + '/workflows';
      return async stage => {
        const status = await get(plugin + '/status');
        assert.equal(status.mounted, true);
        const created = await post(path, {
          name: 'Probe ' + stage,
          description: 'Public upgrade probe ' + stage,
          lines: ['wait 10'],
        });
        records.set(created.id, created.name);
        const listed = await get(path);
        for (const [wfId, name] of records) {
          assert.equal(listed.find(item => item.id === wfId)?.name, name);
        }
      };
    }
    default:
      throw new Error('Unsupported public probe ' + id);
  }
}
