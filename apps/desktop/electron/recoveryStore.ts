import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';

type Entry = { id: string; kind: string; text?: string; reply?: string;
  mentions?: string[]; attachmentIds?: string[]; preset?: string | null; turn?: number };
type Contents = { draft: string; operations: Entry[] };
type Change = { draft?: string; put?: Entry; clearMatchingDraft?: boolean; remove?: string };

// Serialize read-modify-write across renderer lifetimes in this main process.
// Atomic rename alone cannot protect two simultaneous readers from lost updates.
const inFlight = new Map<string, Promise<unknown>>();

async function withLocalFile<T>(dir: string, key: string, access: (file: string) => Promise<T>): Promise<T> {
  const file = path.join(dir, crypto.createHash('sha256').update(key).digest('hex') + '.json');
  const previous = inFlight.get(file);
  const run = () => access(file);
  const current = previous ? previous.then(run, run) : run();
  inFlight.set(file, current);
  try {
    return await current;
  } finally {
    if (inFlight.get(file) === current) inFlight.delete(file);
  }
}

async function writeAtomic(file: string, body: string): Promise<void> {
  const tmp = file + '.' + crypto.randomUUID();
  const handle = await fs.open(tmp, 'wx', 0o600);
  try {
    try { await handle.writeFile(body); }
    finally { await handle.close(); }
    await fs.rename(tmp, file);
  } catch (error) {
    await fs.rm(tmp, { force: true });
    throw error;
  }
}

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
  return withLocalFile(dir, key, file => accessRecoveryFile(dir, file, change));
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
    await writeAtomic(file, body);
  }
  return data;
}

const PANEL_BYTES = 256 * 1024;

function parsePanelJson(value: string): unknown {
  try { return JSON.parse(value); }
  catch { throw new Error('Invalid panel JSON'); }
}

function panelObject(value: unknown): string {
  if (typeof value !== 'string' || Buffer.byteLength(value) > PANEL_BYTES) {
    throw new Error('Invalid panel state size');
  }
  const parsed = parsePanelJson(value);
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error('Invalid panel state');
  }
  return value;
}

// Layouts are replaceable. The selected layout defines the object schema.
// A null session selects only its account-level preferences.
export async function localPanelState(
  root: string, owner: string, rawKey: unknown, value?: unknown,
): Promise<string | null> {
  const scope = parsePanelJson(bounded(rawKey, 2048));
  if (!Array.isArray(scope) || scope.length !== 3 || !owner || scope[0] !== owner) {
    throw new Error('Invalid panel owner');
  }
  const [, plugin, session] = scope;
  if (typeof plugin !== 'string' || !/^[a-z0-9][a-z0-9._-]{0,127}$/.test(plugin) ||
      plugin === 'host' || plugin.includes('..') ||
      (session !== null && !bounded(session, 512))) {
    throw new Error('Invalid panel scope');
  }
  const body = value === undefined ? undefined : panelObject(value);
  const dir = path.join(root, 'panel-state');
  return withLocalFile(dir, JSON.stringify(scope), async file => {
    if (body !== undefined) await fs.mkdir(dir, { recursive: true, mode: 0o700 });
    const directory = await fs.lstat(dir).catch(missing);
    if (!directory) return null;
    if (!directory.isDirectory()) throw new Error('Invalid panel directory');
    const info = await fs.lstat(file).catch(missing);
    if (info && (!info.isFile() || info.nlink !== 1)) throw new Error('Invalid panel file');
    if (body !== undefined) {
      await writeAtomic(file, body);
      return body;
    }
    if (!info) return null;
    const handle = await fs.open(file, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
    try {
      const opened = await handle.stat();
      if (!opened.isFile() || opened.nlink !== 1 || opened.dev !== info.dev ||
          opened.ino !== info.ino || opened.size > PANEL_BYTES) {
        throw new Error('Invalid panel file');
      }
      // Bound the read even if a different process changes the file after stat.
      const buffer = Buffer.alloc(opened.size + 1);
      const { bytesRead } = await handle.read(buffer);
      if (bytesRead !== opened.size) throw new Error('Panel file changed');
      return panelObject(buffer.toString('utf8', 0, bytesRead));
    } finally { await handle.close(); }
  });
}

function missing(error: NodeJS.ErrnoException): undefined {
  if (error.code !== 'ENOENT') throw error;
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

type ActiveHost = { handshake: { port: number }; secret: string };

export function bindRecoveryStores(
  ipc: Electron.IpcMain,
  verify: (event: Electron.IpcMainInvokeEvent) => void,
  getHost: () => ActiveHost | undefined,
  dataDir: () => string,
): void {
  let cached: { handshake: ActiveHost['handshake']; identity: Promise<string> } | undefined;
  async function owner(event: Electron.IpcMainInvokeEvent) {
    verify(event);
    const host = getHost();
    if (!host) throw new Error('No active Host');
    const { handshake, secret } = host;
    if (cached?.handshake !== handshake) {
      const identity = identityForRecovery(handshake.port, secret);
      cached = { handshake, identity };
      void identity.catch(() => { if (cached?.identity === identity) cached = undefined; });
    }
    const current = await cached.identity;
    if (getHost()?.handshake !== handshake) throw new Error('Host changed');
    verify(event);
    return current;
  }

  ipc.handle('desktop:recovery', async (event, key: unknown, change) => {
    const current = await owner(event);
    return localRecovery(dataDir(), current, key, change);
  });
  ipc.handle('desktop:panel-state', async (event, key: unknown, value: unknown) => {
    const current = await owner(event);
    try { return await localPanelState(dataDir(), current, key, value); }
    catch { throw new Error('Panel state unavailable'); }
  });
}
