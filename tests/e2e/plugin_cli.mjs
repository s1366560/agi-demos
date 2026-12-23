// Public CLI, out-of-tree source projects, production host binary, fresh profiles.
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { promisify } from 'node:util';
import { assertBinaryExists, createEphemeralDirs, REPO_ROOT } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';

async function project(t, token) {
  const dirs = await createEphemeralDirs('agistack-project-');
  t.after(() => dirs.cleanup());
  const cwd = dirs.rootDir;
  const binary = assertBinaryExists('host');
  const env = { ...process.env, AGISTACK_SDK_ROOT: REPO_ROOT };
  delete env.AGISTACK_IPC_SECRET;
  delete env.AGISTACK_API_TOKEN;
  if (token) env.AGISTACK_API_TOKEN = token;
  const cli = async (...args) => (await promisify(execFile)(binary, ['plugin', ...args], {
    cwd, env, timeout: 180_000,
  })).stdout;
  return { cwd, cli };
}

test('plugin dev uses the normal Desktop consent, install and update paths', async t => {
  const host = await startHost({ profile: 'desktop' });
  t.after(() => host.stop());
  const { cli } = await project(t, host.ipcSecret);
  const id = 'demo.local';
  await cli('init', id, '--template', 'ts-fullstack');
  const dev = ['dev', id, '--host', host.url, '--once'];
  await assert.rejects(cli(...dev), /host rejected installation/);
  for (let run = 0; run < 2; run++) {
    await cli(...dev, '--accept-risk');
    const value = await host.json('GET', `/api/v1/p/${id}/hello`);
    assert.equal(value.message, 'Hello from QuickJS');
  }
});

test('external templates reproduce, sign and serve working guest routes', async t => {
  const { cwd, cli } = await project(t);
  const { host, adminAuth: auth } = await startCloudWithSuperadmin(t);
  await cli('keygen', '--out', 'publisher.key');
  const key = (await readFile(path.join(cwd, 'publisher.pub'), 'utf8')).trim();
  const trust = path.join(host.dataDir, 'profiles/cloud/trusted_publishers.json');
  await writeFile(trust, JSON.stringify([key]), { flag: 'wx' });
  for (const template of ['declarative', 'ui-only', 'mcp-bundle', 'ts-fullstack', 'rust-wasm', 'rust-process']) {
    await t.test(template, async () => {
      const id = `demo.${template}`;
      await cli('init', id, '--template', template);
      await cli('check', id, '--strict');
      const archive = async output => {
        const log = await cli('pack', id, '--out-dir', output);
        const file = path.join(cwd, output, `${id}-0.1.0.agipkg`);
        const bytes = await readFile(file);
        const digest = createHash('sha256').update(bytes).digest('hex');
        assert.ok(log.includes(`sha256=${digest}`));
        return { file, bytes };
      };
      const { file, bytes } = await archive('first');
      assert.ok(bytes.equals((await archive('second')).bytes), 'non-deterministic archive');
      await cli('sign', file, '--key', 'publisher.key');
      assert.match(await cli('verify', file, '--trusted-keys', trust), / trusted publisher=/);
      if (!['ts-fullstack', 'rust-wasm', 'rust-process'].includes(template)) return;
      const inspect = await host.json('POST', '/api/v1/plugins/inspect', { auth, json: { spec: file } });
      assert.equal(inspect.trusted, true);
      assert.match(inspect.signer_key_id, /^[0-9a-f]{32}$/);
      const task = await installLocalPluginAndWait(host, file, { auth });
      assert.equal(task.status, 'done', task.error);
      const expected = template === 'ts-fullstack' ? 'Hello from QuickJS' : 'Hello from Rust';
      const route = `/api/v1/p/${id}/hello`;
      const hello = async () => (await host.json('GET', route, { auth })).message;
      const execution = async () => (await host.json('GET', '/api/v1/plugins', { auth }))
        .plugins.find(row => row.id === id).execution;
      if (template === 'rust-process') {
        assert.equal((await host.request('GET', route, { auth: 'none' })).status, 401);
        const cold = await execution();
        assert.equal(cold.state, 'dormant');
        assert.equal(cold.start_count, 0);
      }
      assert.equal(await hello(), expected);
      if (template === 'rust-process') {
        const warm = await execution();
        assert.equal(warm.state, 'running');
        assert.equal(warm.start_count, 1);
        assert.equal(warm.last_start_reason, 'request');
      }
      const damaged = await readFile(file);
      damaged[Math.floor(damaged.length / 2)] ^= 1;
      await writeFile(file, damaged);
      assert.equal((await installLocalPluginAndWait(host, file, { auth })).status, 'failed');
      assert.equal(await hello(), expected, 'old route lost after rejecting the update');
    });
  }
});

test('check and pack reject a string-valued MCP readiness flag', async t => {
  const { cwd, cli } = await project(t);
  const id = 'demo.readiness';
  await cli('init', id, '--template', 'mcp-bundle');
  const file = path.join(cwd, id, 'agistack-plugin.toml');
  const source = await readFile(file, 'utf8');
  const flag = value => source.replace('enabled = false', 'enabled = true\nrequired = ' + value);
  await writeFile(file, flag('"true"'));
  const expected = /manifest schema mismatch at \/runtime\/mcp_servers\/0\/required/;
  await assert.rejects(cli('check', id, '--strict'), expected);
  await assert.rejects(cli('pack', id, '--out-dir', 'dist'), expected);
  await writeFile(file, flag('true'));
  await cli('check', id, '--strict');
  await cli('pack', id, '--out-dir', 'dist');
});

test('check and pack reject an unsupported WebSocket before installation', async t => {
  const { cwd, cli } = await project(t);
  const id = 'demo.unsupported';
  await cli('init', id, '--template', 'ts-fullstack');
  const file = path.join(cwd, id, 'agistack-plugin.toml');
  const manifest = await readFile(file, 'utf8');
  assert.match(manifest, /method = "GET"/);
  await writeFile(file, manifest.replace('method = "GET"', 'method = "WS"'));
  await assert.rejects(cli('check', id, '--strict'), /WebSocket requires a scoped duplex service/);
  await assert.rejects(cli('pack', id, '--out-dir', 'dist'), /WebSocket requires a scoped duplex service/);
});
