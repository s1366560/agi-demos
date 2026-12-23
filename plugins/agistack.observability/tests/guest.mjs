// Exercise a real wasm32 build, with the host supplying the caller on every request.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import test from 'node:test';

const path = resolve(process.env.CARGO_TARGET_DIR || 'target',
  'wasm32-unknown-unknown/debug/agistack_observability.wasm');
const module = await WebAssembly.compile(await readFile(path));

test('guest has a single host import, enforces the ABI and propagates host denials', () => {
  assert.deepEqual(WebAssembly.Module.imports(module), [
    { module: 'env', name: '__agistack_host_call', kind: 'function' },
  ]);
  const calls = [];
  let allowed = true;
  let drift = false;
  const summary = {total_sessions:1,total_turns:2,prompt_tokens:4,completion_tokens:2,
    cached_tokens:0,cache_write_tokens:0,kv_cache_hit_rate:0,audit_events_count:0,dynamic_providers:[]};
  const host = (opPtr, opLen, reqPtr, reqLen) => {
    const op = string(opPtr, opLen);
    const request = JSON.parse(string(reqPtr, reqLen));
    calls.push({ op, request });
    const [ptr, len] = write(allowed
      ? { Ok: op === 'events_request_capability_bound'
        ? [drift && request.topic === 'agent.audit.list' ? '2' : '1',
          request.topic === 'agent.audit.list' ? [] : summary]
        : { summary: 'ok' } }
      : { Err: { code: 'denied', message: 'missing capability' } });
    return (BigInt(ptr) << 32n) | BigInt(len);
  };
  const { exports: guest } = new WebAssembly.Instance(module, { env: { __agistack_host_call: host } });
  function string(ptr, len) {
    return new TextDecoder().decode(new Uint8Array(guest.memory.buffer, ptr, len));
  }
  function write(data) {
    const bytes = new TextEncoder().encode(JSON.stringify(data));
    const ptr = guest.__agistack_alloc(bytes.length);
    assert.ok(ptr > 0);
    new Uint8Array(guest.memory.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  }
  function read(packed) {
    const ptr = Number(packed >> 32n);
    const len = Number(packed & 0xffffffffn);
    try { return JSON.parse(string(ptr, len)); }
    finally { guest.__agistack_dealloc(ptr, len); }
  }
  function call(fn, payload, ...args) {
    const input = write(payload);
    try { return read(fn(...args, ...input)); }
    finally { guest.__agistack_dealloc(...input); }
  }
  assert.equal(guest.__agistack_abi_version(), 1);
  const manifest = read(guest.__agistack_manifest());
  assert.equal(manifest.id, 'agistack.observability');
  assert.equal(manifest.schema_version, '2.2');
  assert.equal(manifest.runtime.kind, 'wasm_module');
  assert.equal(manifest.runtime.execution, 'process');
  assert.equal(manifest.runtime.activation, 'on_request');
  assert.equal(manifest.runtime.entry, 'backend/plugin.wasm');
  assert.deepEqual(call(guest.__agistack_activate, {}), { Ok: null });
  const request = {
    method: 'GET', plugin_id: manifest.id, relative_path: '/audit', full_path: '/audit',
    principal: { tenant_id: 'tenant-a', user_id: 'reader', role: 'member' },
    path_params: {}, query: { limit: '3', kind: 'routing' }, body: [], headers: {}, trace_id: 'trace',
  };
  const response = call(guest.__agistack_invoke, request, 2).Ok;
  assert.equal(response.status, 200);
  assert.deepEqual(JSON.parse(new TextDecoder().decode(Uint8Array.from(response.body))), { summary: 'ok' });
  assert.deepEqual(calls, [{
    op: 'events_request', request: { topic: 'agent.audit.list', payload: { limit: 3, kind: 'routing' } },
  }]);
  allowed = false;
  assert.equal(call(guest.__agistack_invoke, request, 2).Err.code, 'denied');
  allowed = true;
  const refresh = () => {
    const res = call(guest.__agistack_invoke, {...request,relative_path:'/summary',
      query:{include_audit:'true',kind:'router'}}, 2).Ok;
    return JSON.parse(new TextDecoder().decode(Uint8Array.from(res.body)));
  };
  assert.deepEqual(refresh(),{source_instance:'1',version:manifest.version,summary,average_turns_per_session:2,audit:[],failed_stage:null});
  assert.deepEqual(calls.slice(-2), [
    {
      op: 'events_request_capability_bound',
      request: { capability: 'capability:agent-runtime', topic: 'agent.telemetry.summary', payload: {} },
    },
    {
      op: 'events_request_capability_bound',
      request: { capability: 'capability:agent-runtime', topic: 'agent.audit.list', payload: { limit: 100, kind: 'router' } },
    },
  ]);
  drift = true;
  const rejected = refresh();
  assert.equal(rejected.failed_stage,'binding');
  assert.deepEqual(rejected.audit,[]);
  assert.equal(rejected.summary,null);
  assert.equal(rejected.average_turns_per_session,undefined);
  allowed=false;
  assert.equal(refresh().failed_stage,'summary');
  guest.__agistack_dispose();
  assert.ok(call(guest.__agistack_invoke, request, 2).Err);
  assert.equal(calls.length, 7);
});
