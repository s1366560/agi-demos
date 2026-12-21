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
