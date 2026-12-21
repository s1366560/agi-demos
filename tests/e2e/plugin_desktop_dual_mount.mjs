// Both modes run the same continuity assertions. Online mode installs only
// signed market versions and never creates a local publisher or trust file.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { desktopHostPid, launch, liveTurn, duringUpdate } from './lib/desktop_dual_electron.mjs';
import { buildDesktopWeb, distinct, signedPair, support, variants } from './lib/desktop_dual_packages.mjs';
import { waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { recordingDesktop } from './lib/recording_desktop.mjs';
import { installLocalPluginAndWait } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const online = process.env.AGISTACK_DESKTOP_PUBLIC === '1';
const plugins = '/api/v1/plugins';
const leases = '/api/v1/ui/leases';
const agent = '/api/v1/p/agistack.agent-runtime/sessions/';

test('identify the unique Desktop host from macOS paths and Linux command names', () => {
  const others = ' 121 101 agistack-host-helper\n 122 102 agistack-host\n';
  const mac = ' 123 101 /tmp/AGI Stack/agistack-host\n';
  const linux = ' 124 101 agistack-host\n';
  assert.equal(desktopHostPid(others + mac, 101), 123);
  assert.equal(desktopHostPid(others + linux, 101), 124);
  assert.throws(() => desktopHostPid(others, 101), /one Electron child Host/);
  assert.throws(() => desktopHostPid(mac + linux, 101), /one Electron child Host/);
});

test('dual mount requires independently changed signed client and guest', () => {
  const a = { id:'sample', version:'1', client:'ui-a', backend:'guest-a', signer:'publisher' };
  const b = { ...a, version:'2' };
  assert.throws(()=>distinct(a,{...b,backend:'guest-b'}), /identical client/);
  assert.throws(()=>distinct(a,{...b,client:'ui-b'}), /identical guest/);
});

async function installed(ctx, pkg) {
  if (online) return ctx.api.installed(pkg);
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
  const root = roots[stage] = page.locator('[data-test-stage="'+stage+'"]');
  const locator = await variant.verify(root,next);
  const node = await locator.elementHandle();
  const digest = await waitUntil(()=>responses.get(lease.entry), {timeoutMs:5000,label:id+' executed client'});
  assert.equal(digest,pkg.client);
  return {
    generation:lease.generation,
    async verify() {
      validate(await post(path+'/renew'));
      assert.ok(await node.evaluate(el=>el.isConnected),'original component still connected');
      const control = await variant.verify(root,next);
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
  const first = await mount(ctx,a,'original');
  const turn = await liveTurn(ctx,id);
  if (online) {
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

test('Electron keeps real signed components and a live turn across independent upgrades and rollback',
  {timeout:2400000},async t=>{
    const kit = online ? await (await import('./lib/public_desktop_dual.mjs')).publicDesktop(t) : signedPackages();
    const gates = [];
    let host,client,mock;
    try {
      const desktop = recordingDesktop(kit);
      const web = await buildDesktopWeb(kit.stage);
      const names = Object.keys(variants);
      assert.equal(names.length,12);
      const pairs = online ? kit.pairs : names.map(name=>{
        const pair = signedPair(kit,name);
        t.diagnostic(name + ' signed pair verified with different client and guest code');
        return pair;
      });
      host = await startHost({...kit.options,skipDefaultPlugins:true});
      await kit.install(host,support);
      assert.equal(pairs.length,12);
      if (!online) for (const {a} of pairs) {
        const result = await installLocalPluginAndWait(host,a.spec,{acceptRisk:false});
        assert.equal(result.status,'done',a.id+' '+result.error);
      }
      mock = await startMockLlm();
      assert.ok((await host.configureMockLlm(mock)).ok);
      await host.createSession({session_id:'renderer-flow',title:'Renderer stream'});
      await host.stop({keepDirs:true});
      host = undefined;
      client = await launch(t,kit,web,mock,gates);
      const ledger = join(kit.options.dataDir,'profiles/desktop/installed-versions.json');
      for (const {a,b,variant} of pairs) {
        let completed = false;
        await t.test(a.id+' '+a.version+' -> '+b.version+' -> '+a.version,async child=>{
          await exercise({...client,desktop,ledger,id:a.id,variant,roots:{},state:{}},a,b);
          child.diagnostic('Both original components retained through rollback, two in-flight turns completed');
          completed = true;
        });
        assert.ok(completed, 'Cannot continue after a failed switch of ' + a.id);
      }
    } finally {
      for (const gate of gates) gate.resolve();
      try { await client?.app.close(); }
      finally {
        try { await host?.stop(); }
        finally { try { await mock?.close(); } finally { await kit.cleanup(); } }
      }
    }
  });
