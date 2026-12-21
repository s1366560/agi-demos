// Both modes run the same continuity assertions. Online mode installs only
// signed market versions and never creates a local publisher or trust file.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import test from 'node:test';
import { desktopHostPid, launch } from './lib/desktop_dual_electron.mjs';
import { buildDesktopWeb, distinct, signedPair, support, variants } from './lib/desktop_dual_packages.mjs';
import { exercisePairs } from './lib/dual_mount.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { recordingDesktop } from './lib/recording_desktop.mjs';
import { installLocalPluginAndWait } from './lib/scenario_helpers.mjs';
import { publicPairs } from './lib/public_dual_packages.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const online = process.env.AGISTACK_DESKTOP_PUBLIC === '1';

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

test('Electron keeps real signed components and a live turn across independent upgrades and rollback',
  {timeout:2400000},async t=>{
    const kit = online ? await publicPairs(t,'desktop') : signedPackages();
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
      if (online) await kit.installSupport(host);
      else await kit.install(host,support);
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
      await exercisePairs(t,{...client,online,desktop,ledger},pairs);
    } finally {
      for (const gate of gates) gate.resolve();
      try { await client?.app.close(); }
      finally {
        try { await host?.stop(); }
        finally { try { await mock?.close(); } finally { await kit.cleanup(); } }
      }
    }
  });
