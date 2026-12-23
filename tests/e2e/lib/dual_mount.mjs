// Shared runtime assertions for Electron Desktop and authenticated Chrome Cloud.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { liveTurn, duringUpdate } from './desktop_dual_electron.mjs';
import { waitUntil } from './env.mjs';
import { installLocalPluginAndWait } from './scenario_helpers.mjs';

const plugins = '/api/v1/plugins';
const leases = '/api/v1/ui/leases';
const agent = '/api/v1/p/agistack.agent-runtime/sessions/';

async function installed(ctx, pkg) {
  if (ctx.online) return ctx.api.installed(pkg);
  const record = JSON.parse(readFileSync(ctx.ledger,'utf8')).packages[pkg.id];
  assert.equal(record.version,pkg.version);
  assert.equal(record.package_trust.signer_key_id,pkg.signer);
  assert.ok(record.package_trust.trusted && !record.package_trust.risk_accepted);
  const current = await ctx.get(plugins+'/'+pkg.id+'/release');
  assert.equal(current.artifact,record.sha256);
  const row = (await ctx.get(plugins)).plugins.find(p=>p.id===pkg.id);
  assert.equal(row.state,'active');
  assert.equal(row.version,pkg.version);
  return current;
}

async function dispatch(page, detail) {
  await page.evaluate(detail=>window.dispatchEvent(new CustomEvent('test-desktop-mount',{detail})),detail);
}

async function mount(ctx, pkg, stage) {
  const { page, get, post, host, variant, id, responses, roots } = ctx;
  const sessionId = 'panel-'+id.slice(9)+'-'+stage;
  const next = stage==='updated';
  await host.createSession({session_id:sessionId,title:sessionId});
  await variant.probe({...ctx, stage, next, sessionId});
  const assembly = await get('/api/v1/ui/assembly');
  const entry = [...assembly.views,...assembly.slots].find(row=>row.plugin_id===id && row.module_url)?.module_url;
  assert.ok(entry && assembly.parallel_plugins.includes(id));
  const request = {plugin_id:id,scope:'page-'+randomUUID(),entry};
  if (assembly.session_plugins.includes(id)) request.session_id = sessionId;
  const lease = await post(leases,request);
  const path = leases+'/'+lease.lease_id;
  const validate = row=>{
    assert.equal(row.plugin_id,id);
    assert.equal(row.scope,request.scope);
    assert.equal(row.lease_id,lease.lease_id);
    assert.equal(row.entry,lease.entry);
    assert.equal(row.generation,lease.generation);
    assert.equal(row.generation,row.assembly.plugin_generations[id]);
    assert.equal(row.graph.plugins.find(item=>item.plugin_id===id)?.version,pkg.version);
  };
  validate(lease);
  assert.ok(!responses.has(lease.entry));
  const snapshot = await get(agent+sessionId);
  assert.equal(snapshot.session_id, sessionId);
  await dispatch(page,{stage,sessionId,lease,assembly,snapshot});
  const seat = page.locator('[data-test-stage="'+stage+'"]');
  const root = roots[stage] = ['agistack.rightbar','agistack.plan-todo','agistack.bot','agistack.orchestration','agistack.workflows','agistack.cua','agistack.deliverables','agistack.mcp','agistack.skills-rules','agistack.memory-graph','agistack.observability','agistack.subagent-team'].includes(id)
    ? seat.frameLocator('iframe[data-plugin-frame="'+id+'"]').locator(id==='agistack.rightbar' ? 'body' : '#root') : seat;
  const locator = await variant.verify(root,next,stage);
  const node = await locator.elementHandle();
  await waitUntil(()=>responses.has(lease.entry), {timeoutMs:5000,label:id+' executed client'});
  const network = await responses.get(lease.entry);
  const streamed = await page.evaluate(entry=>window.__testClientDigests?.get(entry),lease.entry);
  // A dynamic import uses the network response. A frame must additionally
  // match the bytes passed to its loader, even if CDP no longer has the body.
  if (root !== seat) assert.equal(streamed,pkg.client,id+' streamed entry');
  if (network || root === seat) assert.equal(network,pkg.client,id+' network entry');
  return {
    generation:lease.generation,
    async verify() {
      validate(await post(path+'/renew'));
      assert.ok(await node.evaluate(el=>el.isConnected),'original component still connected');
      const control = await variant.verify(root,next,stage);
      assert.ok(await control.isVisible(),id+' visible '+stage);
      assert.ok(await control.evaluate((el,prior)=>el===prior,node),'same node across changes');
    },
    async close() {
      await node.dispose();
      await host.json('DELETE',path);
    },
  };
}

async function exercise(ctx, a, b) {
  const { id, host, roots, variant, page, siblings, rollback, check } = ctx;
  const before = await installed(ctx,a);
  const stable = await siblings(id);
  const verifyStorage = await ctx.storage?.(ctx);
  const first = await mount(ctx,a,'original');
  const turn = await liveTurn(ctx,id);
  if (ctx.online) {
    await ctx.api.update(b);
  } else {
    const result = await installLocalPluginAndWait(host,b.spec,{acceptRisk:false});
    assert.equal(result.status,'done',id+' '+result.error);
    assert.equal(result.needs_restart,false);
  }
  const next = await installed(ctx,b);
  assert.equal(next.previous_artifact,before.artifact);
  assert.notEqual(next.artifact,before.artifact);
  assert.ok(BigInt(next.revision)>BigInt(before.revision));
  assert.deepEqual(await siblings(id),stable);
  await verifyStorage?.('updated');
  const second = await mount(ctx,b,'updated');
  assert.notEqual(first.generation,second.generation);
  await first.verify();
  await second.verify();
  await turn.pending();
  await check();
  if (process.env.AGISTACK_DUAL_SCREENSHOTS) {
    await page.getByTestId('desktop-surfaces').screenshot({
      scale: 'css', path: join(process.env.AGISTACK_DUAL_SCREENSHOTS,id+'.png'),
    });
  }
  const finishSecond = await duringUpdate(ctx,id);
  await rollback(id,next.revision);
  const back = await installed(ctx,a);
  assert.equal(back.previous_artifact,next.artifact);
  assert.equal(back.artifact,before.artifact);
  assert.ok(BigInt(back.revision)>BigInt(next.revision));
  await verifyStorage?.('rollback');
  const restored = await mount(ctx,a,'rollback');
  assert.equal(Object.keys(roots).length,3);
  assert.notEqual(restored.generation,second.generation);
  assert.deepEqual(await siblings(id),stable);
  for (const surface of [first,second,restored]) await surface.verify();
  await turn.pending();
  await check();
  if (process.env.AGISTACK_DUAL_SCREENSHOTS) {
    await page.getByTestId('desktop-surfaces').screenshot({
      scale: 'css', path: join(process.env.AGISTACK_DUAL_SCREENSHOTS,id+'-rollback.png'),
    });
  }
  await finishSecond();
  await turn.finish();
  await variant.finish?.(ctx);
  await check();
  await dispatch(page,null);
  await page.locator('[data-test-stage]').waitFor({state:'detached'});
  for (const surface of [first,second,restored]) await surface.close();
  await check();
}

export async function exercisePairs(t, client, pairs) {
  assert.equal(pairs.length,12);
  for (const {a,b,variant} of pairs) {
    let completed = false;
    await t.test(a.id+' '+a.version+' -> '+b.version+' -> '+a.version,async child=>{
      await exercise({...client,id:a.id,variant,roots:{},state:{}},a,b);
      if (client.storage) child.diagnostic('PostgreSQL session and MinIO spill read after upgrade and rollback');
      child.diagnostic('Both original components retained through rollback, two in-flight turns completed');
      completed = true;
    });
    assert.ok(completed, 'Cannot continue after a failed switch of ' + a.id);
  }
}
