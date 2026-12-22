// Live market acceptance uses one authenticated Cloud Host and one Chrome tab.
// Missing storage fixtures must fail before installation, never select SQLite.
import assert from 'node:assert/strict';
import test from 'node:test';
import { launchCloud } from './lib/cloud_dual_chrome.mjs';
import { cloudSpill } from './lib/cloud_dual_storage.mjs';
import { buildDesktopWeb } from './lib/desktop_dual_packages.mjs';
import { exercisePairs } from './lib/dual_mount.mjs';
import { randomSecret } from './lib/env.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { publicPairs } from './lib/public_dual_packages.mjs';
import { recordingDesktop } from './lib/recording_desktop.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { publicMarketArgs } from './lib/public_market.mjs';
import { allowMarketWithLoopbackModel } from './lib/public_upgrade_host.mjs';

test('Chrome keeps public Cloud releases mounted across upgrades and rollback on PostgreSQL and MinIO',
  {timeout:2400000}, async t => {
    const kit = await publicPairs(t, 'cloud');
    const gates = [];
    let client, host, mock;
    try {
      const desktop = recordingDesktop(kit);
      const web = await buildDesktopWeb(kit.stage);
      const cloud = await startCloudWithSuperadmin(t, {
        adminPassword:randomSecret()+'!Aa',
        hostOpts:{
          ...kit.options, skipDefaultPlugins:true, extraArgs:['--web-dist',web, ...publicMarketArgs('cloud')],
          env:{...kit.options.env, AGISTACK_STORAGE_BACKEND:'postgres'},
        },
      });
      host = cloud.host;
      const api = await kit.installSupport(host, cloud.adminAuth);
      mock = await startMockLlm();
      await allowMarketWithLoopbackModel(host, cloud.adminAuth);
      assert.ok((await host.configureMockLlm(mock,{auth:cloud.adminAuth})).ok);
      await host.createSession({session_id:'renderer-flow', title:'Renderer stream'}, cloud.adminAuth);
      client = await launchCloud({...cloud, t, kit, mock, gates, api});
      await exercisePairs(t, {...client, online:true, desktop, storage:cloudSpill}, kit.pairs);
      assert.deepEqual(desktop.pids(), []);
    } finally {
      for (const gate of gates) gate.resolve();
      try { await client?.app.close(); }
      finally {
        try { await host?.stop(); }
        finally { try { await mock?.close(); } finally { await kit.cleanup(); } }
      }
    }
  });
