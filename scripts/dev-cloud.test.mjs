import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import {prepareDevCloud} from './dev-cloud.mjs';

function fixture(t, config = '') {
  const root = mkdtempSync(join(tmpdir(), 'cloud dev-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  if (config) writeFileSync(join(root, '.env'), config);
  return (args = [], env = {}) => prepareDevCloud(args, {root, env});
}

test('plain make dev starts authenticated loopback SQLite without exported variables', t => {
  const prepare = fixture(t);
  const first = prepare();
  assert.deepEqual(first.args, ['--profile', 'cloud', '--bind', '127.0.0.1:8000', '--data-dir', '.agistack-data']);
  assert.equal(first.env.AGISTACK_ALLOW_INSECURE_NO_AUTH, undefined);
  assert.ok(first.env.SECRET_KEY.length >= 32);
  assert.ok(first.env.SECRET_KEY !== prepare().env.SECRET_KEY);
  assert.ok(!first.args.includes(first.env.SECRET_KEY));
});

test('development market DNS is an explicit Host argument, with shell overriding .env', t => {
  const flag = '--dev-market-fake-dns';
  const prepare = fixture(t, 'DEV_MARKET_FAKE_DNS=1');
  assert.ok(prepare().args.includes(flag));
  const disabled = prepare([], {DEV_MARKET_FAKE_DNS: '0'});
  assert.ok(!disabled.args.includes(flag));
  assert.ok(!Object.hasOwn(disabled.env, 'DEV_MARKET_FAKE_DNS'));
  const env = {DEV_MARKET_FAKE_DNS: '1'};
  const plan = fixture(t, 'DEV_MARKET_FAKE_DNS=0')(['--bind', '[::1]:0'], env);
  assert.ok(plan.args.includes(flag));
  assert.equal(env.DEV_MARKET_FAKE_DNS, '1');
  assert.ok(!Object.hasOwn(plan.env, 'DEV_MARKET_FAKE_DNS'));
  assert.equal(prepare([flag]).args.filter(arg => arg === flag).length, 1);
  assert.throws(() => prepare([], {DEV_MARKET_FAKE_DNS: 'yes'}), /DEV_MARKET_FAKE_DNS/);
});

test('development market DNS refuses non-loopback and non-Cloud targets', t => {
  const prepare = fixture(t, 'DEV_MARKET_FAKE_DNS=1');
  const env = {SECRET_KEY: randomBytes(32).toString('hex')};
  for (const bind of ['0.0.0.0:8000', '[::]:8000', '192.168.1.10:8000']) {
    assert.throws(() => prepare(['--bind', bind], env), /loopback Cloud/);
  }
  assert.throws(() => prepare(['--profile', 'desktop'], env), /loopback Cloud/);
  assert.throws(() => fixture(t)(['--bind', '[::]:0', '--dev-market-fake-dns'], env), /loopback Cloud/);
});

test('load the project cloud config as data, preserve shell overrides and reject the published sample key', t => {
  const sample = randomBytes(32).toString('hex');
  const secret = randomBytes(32).toString('hex');
  const root = mkdtempSync(join(tmpdir(), 'cloud sample-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  writeFileSync(join(root, '.env.example'), 'SECRET_KEY=' + sample);
  writeFileSync(join(root, '.env'), [
    'SECRET_KEY=' + sample, 'DATABASE_URL=postgres://localhost/dev',
    'S3_ENDPOINT=http://127.0.0.1:9000', 'S3_BUCKET=dev', 'AGISTACK_ALLOW_INSECURE_NO_AUTH=1',
    'NODE_OPTIONS=--untrusted', 'PATH=ignored', 'DEEPSEEK_API_KEY="literal $(false) # text"',
  ].join('\n'));
  const first = prepareDevCloud([], {root, env: {}});
  assert.ok(first.env.SECRET_KEY !== sample && first.env.SECRET_KEY.length >= 32);
  assert.equal(first.env.DATABASE_URL, 'postgres://localhost/dev');
  assert.equal(first.env.S3_BUCKET, 'dev');
  assert.equal(first.env.DEEPSEEK_API_KEY, 'literal $(false) # text');
  assert.equal(first.env.AGISTACK_STORAGE_BACKEND, undefined);
  assert.equal(first.env.AGISTACK_ALLOW_INSECURE_NO_AUTH, undefined);
  assert.equal(first.env.NODE_OPTIONS, undefined);
  assert.equal(first.env.PATH, undefined);
  const env = {SECRET_KEY: secret, S3_BUCKET: 'custom'};
  const next = prepareDevCloud([], {root, env});
  assert.ok(next.env.SECRET_KEY === secret);
  assert.equal(next.env.S3_BUCKET, 'custom');
  assert.equal(env.DATABASE_URL, undefined);
});

test('shell S3 settings take precedence across both Host variable names', t => {
  const prepare = fixture(t, 'AGISTACK_S3_BUCKET=file\nS3_REGION=file\nS3_KEY_PREFIX=unchanged');
  const {env} = prepare([], {S3_BUCKET: 'shell', AGISTACK_S3_REGION: 'shell'});
  assert.equal(env.AGISTACK_S3_BUCKET, undefined);
  assert.equal(env.S3_BUCKET, 'shell');
  assert.equal(env.S3_REGION, undefined);
  assert.equal(env.AGISTACK_S3_REGION, 'shell');
  assert.equal(env.S3_KEY_PREFIX, 'unchanged');
});

test('conflicting storage settings in the same file reach Host validation', t => {
  const prepare = fixture(t, 'AGISTACK_STORAGE_BACKEND=sqlite\nDATABASE_URL=postgres://localhost/dev');
  const {env} = prepare();
  assert.equal(env.AGISTACK_STORAGE_BACKEND, 'sqlite');
  assert.equal(env.DATABASE_URL, 'postgres://localhost/dev');
});

test('explicit SQLite profiles ignore file storage but never discard exported storage or CLI arguments', t => {
  const prepare = fixture(t, 'DATABASE_URL=postgres://localhost/dev\nS3_BUCKET=dev\nNEO4J_URI=bolt://localhost:7687');
  const args = ['--data-dir', 'local data', '--bind', '127.0.0.1:0', '--skip-default-plugins'];
  const plan = prepare(args);
  assert.deepEqual(plan.args.slice(-args.length), args);
  assert.equal(plan.args.filter(x => x === '--data-dir').length, 1);
  for (const name of ['DATABASE_URL', 'S3_BUCKET', 'NEO4J_URI']) assert.equal(plan.env[name], undefined);
  assert.equal(prepare([], {AGISTACK_STORAGE_BACKEND: 'sqlite'}).env.DATABASE_URL, undefined);
  assert.equal(prepare(args, {DATABASE_URL: 'custom'}).env.DATABASE_URL, 'custom');
});

test('temporary signing keys are local only and malformed explicit keys still reach Host validation', t => {
  const prepare = fixture(t);
  assert.throws(() => prepare(['--bind', '0.0.0.0:8000']), /SECRET_KEY/);
  assert.equal(prepare([], {SECRET_KEY: 'short'}).env.SECRET_KEY, 'short');
  const secret = randomBytes(32).toString('hex');
  const explicit = fixture(t, 'SECRET_KEY=' + secret);
  assert.ok(explicit(['--bind', '0.0.0.0:8000']).env.SECRET_KEY === secret);
});
