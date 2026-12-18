// Test-only stdio tool. Never execute a model-provided command or source.
import { appendFileSync, readFileSync, realpathSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { createInterface } from 'node:readline';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

const cwd = realpathSync(process.argv[2]);
if (
  !cwd.startsWith(join(realpathSync(tmpdir()), 'agistack-package-')) ||
  !cwd.endsWith('/workspace') ||
  process.env.AGISTACK_IPC_SECRET
)
  process.exit(1);
const source = '#include <stdio.h>\nint main(void) { puts("verified"); }\n';
const names = ['compile', 'report'];
function invoke(name) {
  if (!names.includes(name)) throw Error('unknown fixture operation');
  if (readFileSync(join(cwd, 'source.c'), 'utf8') !== source) throw Error('unexpected source');
  if (name === 'compile') {
    execFileSync('cc', ['source.c', '-o', 'verify'], { cwd, timeout: 15000 });
    appendFileSync(join(cwd, 'builds.txt'), 'compiled\n');
  }
  if (name === 'report') {
    const output = execFileSync('./verify', [], { cwd, timeout: 5000 });
    appendFileSync(join(cwd, 'report.txt'), output);
  }
  return { content: [{ type: 'text', text: name + ' complete' }], isError: false };
}
for await (const line of createInterface({ input: process.stdin })) {
  const { method, params, id } = JSON.parse(line);
  if (id == null) continue;
  let result;
  if (method === 'initialize')
    result = {
      protocolVersion: '2025-03-26',
      capabilities: { tools: {} },
      serverInfo: { name: 'build', version: '1' },
    };
  if (method === 'tools/list')
    result = {
      tools: names.map((name) => ({
        name,
        description: 'Controlled build fixture ' + name,
        inputSchema: { type: 'object', properties: {}, additionalProperties: false },
      })),
    };
  if (method === 'tools/call') result = invoke(params.name);
  console.log(JSON.stringify({ id, jsonrpc: '2.0', result }));
}
