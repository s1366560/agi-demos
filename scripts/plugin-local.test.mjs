import assert from 'node:assert/strict';
import {
  existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync,
  statSync, symlinkSync, unlinkSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import test from 'node:test';
import { prepareDevCloud } from './dev-cloud.mjs';
import { prepareLocalMarket } from './plugin-local.mjs';

function fixture(t) {
  const home = mkdtempSync(join(tmpdir(), 'agistack local test-'));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const root = join(home, 'work tree');
  mkdirSync(join(root, 'profiles'), { recursive: true });
  for (const profile of ['cloud', 'desktop']) {
    const extra = profile === 'desktop' ? '  - sample.desktop\n' : '';
    writeFileSync(join(root, 'profiles', profile + '.yaml'),
      'default_plugins:\n  - sample.core\n' + extra + 'host:\n  bind: 127.0.0.1:0\n');
  }
  const project = dir => {
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'agistack-plugin.toml'), '');
    return dir;
  };
  for (const name of ['sample.extra', 'sample.desktop', 'sample.core']) {
    project(join(root, 'plugins', name));
  }
  mkdirSync(join(root, 'plugins', 'unrelated'));
  const commands = [];
  function run(host, args) {
    commands.push(args);
    assert.equal(args[0], 'plugin');
    if (args[1] === 'keygen') {
      assert.equal(args[2], '--out');
      writeFileSync(args[3], '', { mode: 0o600, flag: 'wx' });
      writeFileSync(join(dirname(args[3]), 'publisher.pub'), 'development-public-key\n');
    } else {
      const [, action, source, keyFlag, key, targetFlag, target] = args;
      assert.deepEqual([action, keyFlag, targetFlag], ['publish', '--key', '--target']);
      assert.ok(existsSync(key));
      assert.ok(target.startsWith('dir://'));
      writeFileSync(join(target.slice(6), basename(source) + '-1.0.0.agipkg'), '');
    }
  }
  const env = { CARGO_TARGET_DIR: 'test-target', AGISTACK_DATA_DIR: join(home, 'normal') };
  const prepare = (mode, args = [], options = {}) =>
    prepareLocalMarket(mode, args, { home, root, env, run, ...options });
  const publish = PLUGIN => prepare('publish', [], { env: { ...env, PLUGIN } });
  const sources = () => commands.filter(cmd => cmd[1] === 'publish').map(cmd => cmd[2]);
  return { home, root, env, run, project, commands, prepare, publish, sources };
}

test('make dev with a local market keeps its private SQLite profile and Cloud authentication', t => {
  const { root, home, env, run } = fixture(t);
  writeFileSync(join(root, '.env'), 'DATABASE_URL=postgres://localhost/dev\nS3_BUCKET=dev\nLLM_MODEL=echo');
  const cloud = prepareDevCloud(['--local-market', '--bind', '127.0.0.1:0'], { root, home, env, run });
  assert.equal(cloud.env.AGISTACK_STORAGE_BACKEND, 'sqlite');
  assert.equal(cloud.env.DATABASE_URL, undefined);
  assert.equal(cloud.env.S3_BUCKET, undefined);
  assert.equal(cloud.env.LLM_MODEL, 'echo');
  assert.ok(cloud.env.SECRET_KEY.length >= 32);
  assert.equal(cloud.env.AGISTACK_ALLOW_INSECURE_NO_AUTH, undefined);
  assert.equal(cloud.env.AGISTACK_LOCAL_MARKET_DIR, cloud.archives);
  assert.deepEqual(cloud.args.slice(-4), ['--data-dir', cloud.env.AGISTACK_DATA_DIR, '--bind', '127.0.0.1:0']);
});

test('publish selects a full ID, an external source path, or all workspace projects', t => {
  const { root, home, project, publish, commands, sources } = fixture(t);
  assert.throws(() => publish(''), /PLUGIN/);
  assert.throws(() => publish('missing.plugin'), /missing.plugin/);
  assert.equal(commands.length, 0);
  const extra = join(root, 'plugins', 'sample.extra');
  const external = project(join(home, 'external plugin'));
  publish('sample.extra');
  publish('sample.extra');
  publish(external);
  publish('all');
  assert.deepEqual(sources(), [extra, extra, external,
    join(root, 'plugins', 'sample.core'), join(root, 'plugins', 'sample.desktop'), extra]);
  assert.equal(commands.filter(cmd => cmd[1] === 'keygen').length, 1);
  assert.equal(new Set(commands.slice(1).map(cmd => cmd[4])).size, 1);
  assert.equal(new Set(commands.slice(1).map(cmd => cmd[6])).size, 1);
});

test('launchers share signed archives but isolate databases and build only missing defaults', t => {
  const { prepare, env, sources, root } = fixture(t);
  const cloud = prepare('cloud', ['--workspace', root]);
  assert.deepEqual(cloud.args, ['--profile', 'cloud', '--bind', '127.0.0.1:8000',
    '--data-dir', cloud.env.AGISTACK_DATA_DIR, '--workspace', root]);
  assert.equal(cloud.env.AGISTACK_STORAGE_BACKEND, 'sqlite');
  assert.equal(dirname(cloud.command), join(root, 'test-target', 'debug'));
  assert.deepEqual(sources(), [join(root, 'plugins', 'sample.core')]);
  const desktop = prepare('desktop', ['--test-arg']);
  assert.deepEqual(desktop.args, ['--filter', '@agistack/desktop', 'start', '--test-arg']);
  assert.equal(desktop.env.AGISTACK_HOST_BIN, cloud.command);
  assert.notEqual(cloud.env.AGISTACK_DATA_DIR, desktop.env.AGISTACK_DATA_DIR);
  assert.notEqual(cloud.env.AGISTACK_DATA_DIR, env.AGISTACK_DATA_DIR);
  assert.equal(desktop.env.AGISTACK_LOCAL_MARKET_DIR, cloud.env.AGISTACK_SEED_PLUGINS_DIR);
  assert.equal(desktop.env.AGISTACK_SEED_PLUGINS_DIR, cloud.env.AGISTACK_LOCAL_MARKET_DIR);
  assert.equal(existsSync(env.AGISTACK_DATA_DIR), false);
  assert.deepEqual(readdirSync(desktop.env.AGISTACK_LOCAL_MARKET_DIR).sort(),
    ['sample.core-1.0.0.agipkg', 'sample.desktop-1.0.0.agipkg']);
  prepare('desktop');
  prepare('cloud');
  assert.equal(sources().length, 2);
  assert.throws(() => prepare('cloud', ['--data-dir', env.AGISTACK_DATA_DIR]), /--data-dir/);
});

test('setup never silently re-trusts a revoked publisher or replaces a lost key', t => {
  const { prepare, publish, commands } = fixture(t);
  const { env } = prepare('cloud');
  const trust = join(env.AGISTACK_DATA_DIR, 'profiles', 'cloud', 'trusted_publishers.json');
  assert.deepEqual(JSON.parse(readFileSync(trust, 'utf8')), ['development-public-key']);
  writeFileSync(trust, '[]');
  prepare('cloud');
  assert.equal(readFileSync(trust, 'utf8'), '[]');
  unlinkSync(trust);
  publish('sample.extra');
  prepare('cloud');
  assert.equal(existsSync(trust), false);
  const key = commands.find(cmd => cmd[1] === 'publish')[4];
  if (process.platform !== 'win32') {
    assert.equal(statSync(dirname(key)).mode & 0o077, 0);
    assert.equal(statSync(dirname(dirname(key))).mode & 0o077, 0);
  }
  unlinkSync(key);
  assert.throws(() => publish('sample.extra'), /publisher.key/);
  assert.equal(commands.filter(cmd => cmd[1] === 'keygen').length, 1);
});

test('worktree identity and first-boot opt-outs are respected', t => {
  const { home, prepare, commands, sources } = fixture(t);
  const first = prepare('cloud', ['--skip-default-plugins']);
  const other = join(home, 'second');
  mkdirSync(other);
  const second = prepare('desktop', ['--disable-external-plugins'], { root: other });
  assert.notEqual(first.env.AGISTACK_LOCAL_MARKET_DIR, second.env.AGISTACK_LOCAL_MARKET_DIR);
  assert.equal(commands.filter(cmd => cmd[1] === 'keygen').length, 2);
  assert.deepEqual(sources(), []);
});

test('a completed profile does not republish archives removed from the market', t => {
  const { prepare, sources } = fixture(t);
  const { archives, env } = prepare('cloud');
  const marker = join(env.AGISTACK_DATA_DIR, 'profiles/cloud/.bootstrap-state.json');
  writeFileSync(marker, JSON.stringify({ completed: true }));
  unlinkSync(join(archives, 'sample.core-1.0.0.agipkg'));
  prepare('cloud');
  assert.deepEqual(readdirSync(archives), []);
  assert.equal(sources().length, 1);
});

test('concurrent first launches use the first completed environment', t => {
  const { prepare } = fixture(t);
  let first;
  const second = prepare('cloud', ['--skip-default-plugins'], {
    run: (host, args) => {
      first = prepare('desktop', ['--skip-default-plugins']);
      writeFileSync(args[3], '', { mode: 0o600, flag: 'wx' });
      writeFileSync(join(dirname(args[3]), 'publisher.pub'), 'unused-public-key');
    },
  });
  assert.equal(first.archives, second.archives);
  const trust = join(second.env.AGISTACK_DATA_DIR, 'profiles/cloud/trusted_publishers.json');
  assert.deepEqual(JSON.parse(readFileSync(trust, 'utf8')), ['development-public-key']);
});

test('refuse redirected state directories before writing a development key', {
  skip: process.platform === 'win32',
}, t => {
  const { root, home, publish, commands } = fixture(t);
  symlinkSync(root, join(home, '.agistack'));
  assert.throws(() => publish('sample.extra'), /directory/);
  assert.equal(existsSync(join(root, 'dev')), false);
  assert.equal(commands.length, 0);
});
