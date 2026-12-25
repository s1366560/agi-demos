import assert from 'node:assert/strict';
import {mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import test from 'node:test';
import {signedPackages} from '../tests/e2e/lib/signed_packages.mjs';

function fixture(t) {
  const cache = mkdtempSync(join(tmpdir(), 'unsigned-packages-'));
  t.after(() => rmSync(cache, {recursive:true, force:true}));
  const calls = [];
  function cli(command, file, ...args) {
    calls.push(command);
    if (command === 'keygen') {
      writeFileSync(join(dirname(args[0]), 'publisher.pub'), dirname(args[0]));
    } else if (command === 'pack') {
      const target = join(args.at(-1), 'plugin-1.0.0.agipkg');
      writeFileSync(target, args.includes('--prebuilt') ? 'prebuilt' : file);
    } else if (command === 'sign') {
      assert.equal(args[0], '--key');
      writeFileSync(file, readFileSync(file, 'utf8') + ' signed by ' + dirname(args[1]));
    } else if (command === 'verify') {
      assert.equal(args[0], '--trusted-keys');
      const [trusted] = JSON.parse(readFileSync(args[1], 'utf8'));
      assert.ok(readFileSync(file, 'utf8').endsWith(' signed by ' + trusted));
    } else {
      assert.fail('Unexpected plugin command ' + command);
    }
  }
  function kit(options = {}) {
    const publisher = signedPackages({cli, unsignedCache:cache, ...options});
    t.after(publisher.cleanup);
    return publisher;
  }
  return {kit, calls, cache, cli};
}

test('only the unsigned build is shared across publishers', t => {
  const {kit, calls, cache} = fixture(t);
  const first = kit();
  const pkg = first.pack('llm-router');
  assert.equal(first.pack('llm-router'), pkg);
  const original = readFileSync(pkg, 'utf8');
  const second = kit();
  const other = second.pack('llm-router');
  assert.notEqual(readFileSync(other, 'utf8'), original);
  assert.equal(readFileSync(pkg, 'utf8'), original);
  assert.deepEqual(calls, ['keygen', 'pack', 'sign', 'verify', 'keygen', 'sign', 'verify']);
  assert.equal(readdirSync(cache).length, 1);
});

test('variants, prebuilt input and uncached runs build independently', t => {
  const {kit, calls, cache} = fixture(t);
  const publisher = kit();
  const variant = join(publisher.stage, 'llm-router');
  mkdirSync(variant);
  publisher.pack('llm-router', variant);
  publisher.pack('llm-router', variant, {cacheKey:'modified'});
  publisher.pack('llm-router', undefined, {cacheKey:'override'});
  publisher.pack('generated-fixture');
  publisher.pack('nested/fixture');
  publisher.pack('llm-router', undefined, {});
  const prebuilt = publisher.pack('llm-router', undefined, {prebuilt:true});
  assert.match(readFileSync(prebuilt, 'utf8'), /^prebuilt /);
  kit({unsignedCache:''}).pack('llm-router');
  assert.equal(calls.filter(cmd => cmd === 'pack').length, 8);
  assert.deepEqual(readdirSync(cache), []);
});

test('failed builds leave no archive for another publisher to sign', t => {
  const {kit, cache, cli} = fixture(t);
  const broken = kit({cli(command, ...args) {
    cli(command, ...args);
    if (command === 'pack') throw new Error('failed build');
  }});
  assert.throws(() => broken.pack('llm-router'), /failed build/);
  assert.deepEqual(readdirSync(cache), []);
  kit().pack('llm-router');
});

test('a simultaneous cold build only publishes complete unsigned bytes', t => {
  const {kit, cache, cli} = fixture(t);
  const competing = kit();
  const publisher = kit({cli(command, ...args) {
    cli(command, ...args);
    if (command === 'pack') {
      writeFileSync(join(args.at(-1), 'plugin-1.0.0.agipkg'), 'pending');
      const winner = competing.pack('llm-router');
      assert.doesNotMatch(readFileSync(winner, 'utf8'), /pending/);
    }
  }});
  const pkg = publisher.pack('llm-router');
  assert.doesNotMatch(readFileSync(pkg, 'utf8'), /pending/);
  assert.deepEqual(readdirSync(cache), ['llm-router']);
  const unsigned = join(cache, 'llm-router', 'plugin-1.0.0.agipkg');
  assert.doesNotMatch(readFileSync(unsigned, 'utf8'), /signed by/);
});

test('cross-process lock avoids duplicate builds and recovers stale locks', async t => {
  const {execFile} = await import('node:child_process');
  const {promisify} = await import('node:util');
  const execFileAsync = promisify(execFile);
  const {kit, cache} = fixture(t);

  // Stale lock belonging to a non-existent PID is cleaned up automatically.
  writeFileSync(join(cache, '.lock-llm-router'), '999999999');
  const recovered = kit().pack('llm-router');
  assert.ok(readFileSync(recovered, 'utf8').includes('signed by'));
  assert.deepEqual(readdirSync(cache), ['llm-router']);

  // Two separate processes racing on the same cold plugin invoke pack only once.
  rmSync(join(cache, 'llm-router'), {recursive: true, force: true});
  const counterFile = join(cache, '..', 'pack-count.log');
  rmSync(counterFile, {force: true});
  t.after(() => rmSync(counterFile, {force: true}));
  const workerScript = `
    import {appendFileSync, readFileSync, writeFileSync} from 'node:fs';
    import {dirname, join} from 'node:path';
    import {signedPackages} from './tests/e2e/lib/signed_packages.mjs';
    const cache = process.env.TEST_CACHE;
    const counter = process.env.TEST_COUNTER;
    const kit = signedPackages({
      unsignedCache: cache,
      cli(command, file, ...args) {
        if (command === 'keygen') {
          writeFileSync(join(dirname(args[0]), 'publisher.pub'), dirname(args[0]));
        } else if (command === 'pack') {
          appendFileSync(counter, String(process.pid) + '\\n');
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
          writeFileSync(join(args.at(-1), 'plugin-1.0.0.agipkg'), file);
        } else if (command === 'sign') {
          writeFileSync(file, readFileSync(file, 'utf8') + ' signed by ' + dirname(args[1]));
        } else if (command === 'verify') {
          const [trusted] = JSON.parse(readFileSync(args[1], 'utf8'));
          if (!readFileSync(file, 'utf8').endsWith(' signed by ' + trusted)) throw new Error('bad sig');
        }
      },
    });
    const pkg = kit.pack('llm-router');
    process.stdout.write(readFileSync(pkg, 'utf8'));
    kit.cleanup();
  `;
  const env = {...process.env, TEST_CACHE: cache, TEST_COUNTER: counterFile};
  const [a, b] = await Promise.all([
    execFileAsync(process.execPath, ['--input-type=module', '-e', workerScript], {env}),
    execFileAsync(process.execPath, ['--input-type=module', '-e', workerScript], {env}),
  ]);
  const packRuns = readFileSync(counterFile, 'utf8').trim().split('\n').filter(Boolean);
  assert.equal(packRuns.length, 1, 'only one worker process should build the unsigned package');
  assert.notEqual(a.stdout, b.stdout, 'each publisher must still sign with its own key');
  assert.deepEqual(readdirSync(cache), ['llm-router']);
});

test('packAll packs distinct plugins with bounded concurrency and preserves order', async t => {
  const {kit, cache, cli} = fixture(t);
  let active = 0;
  let peak = 0;
  const publisher = kit({
    cli,
    async cliAsync(command, ...args) {
      if (command === 'pack') {
        active += 1;
        peak = Math.max(peak, active);
        await new Promise(resolveTimer => setTimeout(resolveTimer, 40));
        active -= 1;
      }
      return cli(command, ...args);
    },
  });
  const ids = ['llm-router', 'agent-runtime', 'plan-todo', 'deliverables', 'observability'];
  const paths = await publisher.packAll(ids, {concurrency: 2});
  assert.equal(paths.length, ids.length);
  assert.equal(peak, 2);
  for (let i = 0; i < ids.length; i += 1) {
    assert.ok(readFileSync(paths[i], 'utf8').includes('agistack.' + ids[i]));
  }
  assert.equal(readdirSync(cache).length, ids.length);
});
