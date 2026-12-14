import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';

type Entry = { id: string; kind: string; text?: string; reply?: string;
  mentions?: string[]; attachmentIds?: string[]; preset?: string | null; turn?: number };
type Contents = { draft: string; operations: Entry[] };
type Change = { draft?: string; put?: Entry; clearMatchingDraft?: boolean; remove?: string };

// Serialize read-modify-write across renderer lifetimes in this main process.
// Atomic rename alone cannot protect two simultaneous readers from lost updates.
const inFlight = new Map<string, Promise<Contents>>();

function bounded(input: unknown, max: number): string {
  if (typeof input !== 'string' || input.length > max) throw new Error('Invalid recovery field');
  return input;
}
function entry(raw: Entry): Entry {
  const result: Entry = {id: bounded(raw.id, 128), kind: bounded(raw.kind, 64)};
  if (raw.text !== undefined) result.text = bounded(raw.text, 262144);
  if (raw.reply !== undefined) result.reply = bounded(raw.reply, 256);
  if (raw.preset !== undefined) result.preset = raw.preset === null ? null : bounded(raw.preset, 256);
  if (typeof raw.turn === 'number' && Number.isSafeInteger(raw.turn)) result.turn = raw.turn;
  if (raw.mentions !== undefined) {
    if (!Array.isArray(raw.mentions) || raw.mentions.length > 256) throw new Error('Too many mentions');
    result.mentions = raw.mentions.map(id => bounded(id, 256));
  }
  if (raw.attachmentIds !== undefined) {
    if (!Array.isArray(raw.attachmentIds) || raw.attachmentIds.length > 256) throw new Error('Too many attachments');
    result.attachmentIds = raw.attachmentIds.map(id => bounded(id, 256));
  }
  return result;
}

// Trusted main-frame IPC only. Bind account to the current authenticated Host,
// and derive the filename entirely here, independent of the loopback port.
export async function localRecovery(root: string, owner: string, rawKey: unknown,
  change?: Change): Promise<Contents> {
  const key = bounded(rawKey, 2048);
  const scope = JSON.parse(key);
  if (!Array.isArray(scope) || scope.length !== 3 || scope[0] !== owner || !owner ||
      !['agistack.bot', 'agistack.agent-runtime'].includes(scope[1]) || !bounded(scope[2], 512)) {
    throw new Error('Invalid recovery scope');
  }
  const dir = path.join(root, 'local-drafts');
  const file = path.join(dir, crypto.createHash('sha256').update(key).digest('hex') + '.json');
  const previous = inFlight.get(file);
  const run = () => accessRecoveryFile(dir, file, change);
  const current = previous ? previous.then(run, run) : run();
  inFlight.set(file, current);
  try {
    return await current;
  } finally {
    if (inFlight.get(file) === current) inFlight.delete(file);
  }
}

async function accessRecoveryFile(dir: string, file: string, change?: Change): Promise<Contents> {
  let data: Contents = { draft: '', operations: [] };
  try {
    const info = await fs.lstat(file);
    if (!info.isFile() || info.size > 8388608) throw new Error('Invalid recovery file');
    const saved = JSON.parse(await fs.readFile(file,'utf8'));
    data = {draft:bounded(saved.draft,262144), operations: saved.operations.map(entry)};
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code !== 'ENOENT') throw err;
  }
  if (!change) return data;
  if (change.draft !== undefined) data.draft = bounded(change.draft,262144);
  else {
    const item = change.put && entry(change.put);
    const id = item ? item.id : bounded(change.remove,128);
    data.operations = data.operations.filter(op => op.id !== id);
    if (item) {
      data.operations.push(item);
      if (change.clearMatchingDraft === true && item.text !== undefined && data.draft.trim() === item.text.trim()) {
        data.draft = '';
      }
    }
  }
  if (!data.operations.length && !data.draft) await fs.rm(file, {force:true});
  else {
    const body = JSON.stringify(data);
    if (Buffer.byteLength(body) > 8388608) throw new Error('Local draft limit');
    await fs.mkdir(dir, {recursive:true,mode:0o700});
    const tmp = file + '.' + crypto.randomUUID();
    try {
      await fs.writeFile(tmp, body, {flag:'wx',mode:0o600});
      await fs.rename(tmp,file);
    } finally { await fs.rm(tmp,{force:true}); }
  }
  return data;
}

export function identityForRecovery(port: number, secret: string): Promise<string> {
  return fetch(`http://127.0.0.1:${port}/api/v1/auth/me`, {
      headers: { 'X-AgiStack-IPC-Secret': secret }, redirect: 'error',
      cache: 'no-store', signal: AbortSignal.timeout(3000),
    }).then(async response => {
      if (!response.ok) throw new Error('Unavailable');
      const user = await response.json();
      if (!user.tenant_id || !user.user_id) throw new Error('Identity unavailable');
      return JSON.stringify([user.tenant_id, user.user_id, user.project_id ?? 'default']);
    });
}
