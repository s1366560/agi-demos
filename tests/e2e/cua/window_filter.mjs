// Extra isolation for tests on a shared desktop. This sits in front of the
// unmodified native stdio helper. It can reject requests or discard rows.
// It never chooses the application's target control or supplies an action.
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const quote = (s) => "'" + s.replaceAll("'", "'\\''") + "'";
export function restrictedHelper(dir, helper, targets) {
  const executable = join(dir, 'scoped-helper');
  const config = join(dir, 'scope.json');
  const audit = join(dir, 'events.jsonl');
  writeFileSync(config, JSON.stringify({ helper, targets, audit }), { mode: 0o600 });
  writeFileSync(audit, '', { mode: 0o600 });
  writeFileSync(
    executable,
    '#!/bin/sh\nexec ' +
      [process.execPath, fileURLToPath(import.meta.url), config].map(quote).join(' ') +
      ' "$@"\n',
    { mode: 0o700 },
  );
  return {
    executable,
    events: () =>
      readFileSync(audit, 'utf8')
        .trim()
        .split('\n')
        .filter(Boolean)
        .map((x) => JSON.parse(x)),
  };
}

async function* frames(stream) {
  let pending = Buffer.alloc(0);
  for await (const part of stream) {
    pending = Buffer.concat([pending, part]);
    while (pending.length >= 4) {
      const size = pending.readUInt32LE();
      if (size > 8 * 1024 * 1024) throw new Error('oversize IPC');
      if (pending.length < 4 + size) break;
      yield JSON.parse(pending.subarray(4, size + 4));
      pending = pending.subarray(size + 4);
    }
  }
}
function send(target, message) {
  const bytes = Buffer.from(JSON.stringify(message));
  const len = Buffer.alloc(4);
  len.writeUInt32LE(bytes.length);
  target.write(Buffer.concat([len, bytes]));
}
const lifecycle = new Set([
  'initialize',
  'capabilities',
  'getCapabilities',
  'begin_session',
  'end_session',
  'stop_session',
  'releaseHeldInputs',
  'getHeldInputs',
]);
function matchingWindow(rows, target) {
  const matches = rows.filter(({ title }) => {
    if (title === target.title) return true;
    if (target.kind === 'browser')
      return [' - ', ' — ', ' – '].some((separator) => title.startsWith(target.title + separator));
    if (target.kind === 'text' && title.startsWith(target.title)) {
      return /^ [—–-] (?:Edited|已编辑)$/.test(title.slice(target.title.length));
    }
    return false;
  });
  return matches.length === 1 ? matches[0] : undefined;
}

function filterState(result, handle, details) {
  const { target } = handle;
  const permitted = new Map();
  const evidence = {};
  const rows = result.elements;
  if (target.kind === 'finder') {
    const selected = [];
    for (const row of rows) {
      if (!row.canSelect || row.role !== 'AXTextField') continue;
      const file = target.files?.find((name) => row.value === name || row.value + '.txt' === name);
      if (!file) continue;
      permitted.set(row.elementId, 'select');
      if (row.selected) selected.push(file);
    }
    evidence.selected = selected.length === 1 ? selected[0] : null;
  } else {
    const fields = rows.filter((e) =>
      target.kind === 'text'
        ? e.role === 'AXTextArea'
        : e.role === 'AXTextField' && e.description === 'Receipt',
    );
    const field = fields.length === 1 ? fields[0] : undefined;
    if (field) permitted.set(field.elementId, field.canSetValue ? 'edit' : 'read');
    evidence.valueHash =
      typeof field?.value === 'string' && !field.valueTruncated
        ? createHash('sha256').update(field.value, 'utf8').digest('hex')
        : null;
    if (target.kind === 'browser') {
      const buttons = rows.filter((e) => e.role === 'AXButton' && e.title === 'Submit order');
      if (buttons.length === 1) permitted.set(buttons[0].elementId, 'press');
      const status = rows.filter(
        (e) => e.role === 'AXStaticText' && ['Ready', 'Order accepted', 'Check receipt'].includes(e.value),
      );
      if (status.length === 1) permitted.set(status[0].elementId, 'read');
      evidence.accepted = status.length === 1 && status[0].value === 'Order accepted';
    }
  }
  // Retain only element capabilities, never an older observation's text.
  handle.elements = permitted;
  result.tree = result.tree
    .split('\n')
    .filter((line) => permitted.has(line.match(/^\s*\[(el-[^\]]+)\]/)?.[1]))
    .join('\n');
  if (details) result.elements = rows.filter((e) => permitted.has(e.elementId));
  else delete result.elements;
  return evidence;
}

function allowedControl(method, p, access) {
  if (method === 'listActions') return !!access;
  if (method === 'setValue') return access === 'edit' && typeof p.value === 'string' && p.value.length <= 180;
  if (method === 'invoke' || method === 'click') return access === 'press';
  return method === 'performAction' && access === 'select' && p.action === 'AXSelect';
}

export function createWindowFilter(targets, rpc, audit) {
  const handles = new Map();
  const windows = new Map();
  return async (request) => {
    const { id, method, params: p } = request;
    const session = JSON.stringify([p.session_id, p.input_generation]);
    const keyFor = (target) => JSON.stringify([session, target.id]);
    if (lifecycle.has(method)) {
      const reply = await rpc(request);
      if (!reply.error && ['stop_session', 'end_session'].includes(method)) {
        for (const [key, handle] of handles) if (handle.session === session) handles.delete(key);
        for (const target of targets) windows.delete(keyFor(target));
      }
      return reply;
    }
    const handle = handles.get(p.appHandle);
    const target =
      method === 'getApp'
        ? targets.find((t) => t.id === p.selector)
        : handle?.session === session
          ? handle.target
          : undefined;
    const blocked = () => {
      audit({ kind: target?.kind, method, blocked: true });
      return {
        jsonrpc: '2.0',
        id,
        error: {
          code: -32000,
          message: 'Outside the requested test windows, observation or action scope',
          data: { kind: 'unsupported' },
        },
      };
    };
    if (!target) return blocked();
    const key = keyFor(target);
    const scoped = method !== 'getApp' && method !== 'listWindows';
    const observation = method === 'getState' || (method === 'screenshot' && target.kind === 'browser');
    // The same AX window can show another tab/document. Bracket every sensitive
    // read and check immediately before actions. These private checks go directly
    // to the native helper, never to the model or the agent-operation audit.
    const current = async () => {
      const { appHandle, session_id, input_generation, input_mode } = p;
      const check = await rpc({
        ...request,
        method: 'listWindows',
        params: { appHandle, session_id, input_generation, input_mode },
      });
      if (!check.error && matchingWindow(check.result, target)?.windowId === p.windowId) return true;
      windows.delete(key);
      return false;
    };
    if (scoped) {
      if (!p.windowId || windows.get(key) !== p.windowId) return blocked();
      if (!observation && !allowedControl(method, p, handle.elements?.get(p.elementId))) return blocked();
      if (!(await current())) return blocked();
    }
    const reply = await rpc(
      method === 'getState' ? { ...request, params: { ...p, details: true } } : request,
    );
    const result = reply.result;
    let evidence;
    if (method === 'listWindows') windows.delete(key);
    if (result && !reply.error) {
      if (observation && !(await current())) return blocked();
      if (method === 'getApp') {
        for (const retired of result.retiredAppHandles ?? []) handles.delete(retired);
        handles.set(result.appHandle, { session, target });
      }
      if (method === 'listWindows') {
        const match = matchingWindow(result, target);
        reply.result = match ? [match] : [];
        if (match) windows.set(key, match.windowId);
      }
      if (method === 'getState') evidence = filterState(result, handle, p.details);
    }
    audit({ kind: target.kind, method, ok: !reply.error, ...evidence });
    return reply;
  };
}

async function proxy(config) {
  const { helper, targets, audit } = JSON.parse(readFileSync(config));
  const native = spawn(helper, ['--stdio'], { stdio: ['pipe', 'pipe', 'ignore'] });
  const replies = frames(native.stdout);
  const rpc = async (request) => {
    send(native.stdin, request);
    const { value: reply, done } = await replies.next();
    if (done || reply.id !== request.id) throw new Error('invalid native response');
    return reply;
  };
  const filter = createWindowFilter(targets, rpc, (record) =>
    appendFileSync(audit, JSON.stringify(record) + '\n'),
  );
  try {
    for await (const request of frames(process.stdin)) {
      send(process.stdout, await filter(request));
    }
  } finally {
    native.stdin.end();
  }
}
if (process.argv[1] === fileURLToPath(import.meta.url) && process.argv[3] === '--stdio') {
  await proxy(process.argv[2]);
}
