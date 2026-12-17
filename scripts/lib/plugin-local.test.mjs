// Run after building agistack-host, alongside the public plugin CLI tests.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import {
  appendFileSync, copyFileSync, mkdtempSync, readFileSync, readdirSync, rmSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { prepareLocalMarket } from '../plugin-local.mjs';

test('local publisher signs same-version rebuilds and keeps the last good package on failure', t => {
  const home = mkdtempSync(join(tmpdir(), 'agistack-local-market-'));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const project = join(home, 'example.plugin');
  const env = { ...process.env, HOME: home, PLUGIN: project };
  const prepare = mode => prepareLocalMarket(mode, mode === 'publish' ? [] : ['--disable-external-plugins'],
    { home, env, run: (file, args, options) => execFileSync(file, args, { ...options, stdio: 'pipe' }) });
  const cloud = prepare('cloud');
  const desktop = prepare('desktop');
  const cli = (...args) => execFileSync(cloud.command, ['plugin', ...args], { env, stdio: 'pipe' });
  cli('init', project, '--template', 'declarative');
  const { archives } = prepare('publish');
  const [name] = readdirSync(archives);
  const file = join(archives, name);
  const saved = join(home, 'original.agipkg');
  copyFileSync(file, saved);
  const trust = (launch, profile) =>
    join(launch.env.AGISTACK_DATA_DIR, 'profiles', profile, 'trusted_publishers.json');
  cli('verify', saved, '--trusted-keys', trust(cloud, 'cloud'));
  appendFileSync(join(project, 'README.md'), 'Updated content');
  prepare('publish');
  assert.deepEqual(readdirSync(archives), [name]);
  cli('verify', file, '--trusted-keys', trust(desktop, 'desktop'));
  assert.throws(() => cli('verify', file, '--same-payload-as', saved), /payload/);
  const good = readFileSync(file);
  appendFileSync(join(project, 'agistack-plugin.toml'), '\n[invalid');
  assert.throws(() => prepare('publish'));
  assert.deepEqual(readFileSync(file), good);
});
