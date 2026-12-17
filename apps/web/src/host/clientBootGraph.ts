import { sharedModules } from '@agistack/plugin-bundler/shared';
import type { ClientBootGraphDto } from '@/generated/ClientBootGraphDto';
import { API_BASE, onHostAuthTokenChange, requestJson } from '@/services/httpBase';

type BootPlugin = ClientBootGraphDto['plugins'][number];
export type ModuleLoader = (url: string) => Promise<object>;
// Browsers cache a rejected import for the lifetime of a document. Only a
// host-generated retry suffix is allowed, after graph and revision validation.
// Retain the successful URL so all views and providers share one ESM namespace.
const attempts = new Map<string, number>();
export const nativeImport: ModuleLoader = async url => {
  const attempt = attempts.get(url) ?? 0;
  const entry = attempt === 0 ? url : url + (url.includes('?') ? '&' : '?') + 'retry=' + attempt;
  try {
    return await import(/* @vite-ignore */ entry);
  } catch (error) {
    attempts.set(url, Math.max(attempts.get(url) ?? 0, attempt + 1));
    throw error;
  }
};

const ID = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const SHA = /^[0-9a-f]{64}$/;
const JS = /^(?:[A-Za-z0-9][A-Za-z0-9._-]*\/)*[A-Za-z0-9_-][A-Za-z0-9._-]*\.[mM]?[jJ][sS]$/;
const MODULE = /^modules\/([0-9a-f]{64})\/(.+)$/;
const ASSET = /^assets\/([^?]+)(?:\?rev=([0-9a-f]{64}))?$/;
const BASE = API_BASE + '/plugins/';

function parseEntry(url: string, id: string) {
  const base = BASE + id + '/';
  if (!ID.test(id) || !url?.startsWith(base) || /[\s%#\\\x00-\x1f\x7f]/.test(url) || url.includes('..')) return;
  const path = url.slice(base.length);
  const module = MODULE.exec(path);
  if (module && JS.test(module[2])) return { path: module[2], rev: module[1] };
  const legacy = ASSET.exec(path);
  if (legacy && JS.test(legacy[1])) return { path: legacy[1], rev: legacy[2] };
}

export function isAllowedPluginModuleUrl(url: string, expectedPluginId: string): boolean {
  return !!parseEntry(url, expectedPluginId);
}

const prefix = (row: BootPlugin) => BASE + row.plugin_id + '/modules/' + row.rev + '/';
function validate(row: BootPlugin) {
  if (!ID.test(row.plugin_id) || !SHA.test(row.rev) || !Array.isArray(row.entries) || !row.entries.length ||
      !row.entries.every(url => typeof url === 'string' && url.startsWith(prefix(row)) &&
        isAllowedPluginModuleUrl(url, row.plugin_id))) throw Error('Invalid plugin module binding');
}

export function resolveClientEntry(graph: ClientBootGraphDto, id: string, url: string) {
  const asset = parseEntry(url, id);
  if (!asset) throw Error('Blocked untrusted plugin module URL');
  const plugins = new Map(graph.plugins.map(p => [p.plugin_id, p]));
  if (plugins.size !== graph.plugins.length) throw Error('Duplicate plugin in boot graph');
  const plugin = plugins.get(id);
  if (!plugin || (asset.rev && asset.rev !== plugin.rev) ||
      !plugin.entries.includes(prefix(plugin) + asset.path)) {
    throw Error('Plugin entry is stale or unauthorized');
  }
  const visiting = new Set<string>();
  const ordered = new Map<string, BootPlugin>();
  const scopes: Record<string, Record<string, string>> = {};
  function visit(row: BootPlugin) {
    if (ordered.has(row.plugin_id)) return;
    if (visiting.has(row.plugin_id)) throw Error('Cyclic plugin module dependencies');
    validate(row);
    visiting.add(row.plugin_id);
    for (const dep of row.external_imports) {
      if (sharedModules.includes(dep)) continue;
      const target = plugins.get(dep);
      if (!target) throw Error('Missing authorized dependency');
      visit(target);
      (scopes[prefix(row)] ??= Object.create(null))[dep] = target.entries[0];
    }
    visiting.delete(row.plugin_id);
    ordered.set(row.plugin_id, row);
  }
  visit(plugin);
  return { plugin, url: prefix(plugin) + asset.path, scopes, ordered: [...ordered.values()] };
}

export function comboUrls(plugins: readonly BootPlugin[]): string[] {
  const base = BASE + 'combo.mjs?entries=';
  const urls: string[] = [];
  let current = '';
  for (const row of plugins) {
    validate(row);
    const key = row.plugin_id + '@' + row.rev;
    if (base.length + current.length + key.length + 1 > 3072) {
      urls.push(base + current);
      current = '';
    }
    current += (current ? ',' : '') + key;
  }
  if (current) urls.push(base + current);
  return urls;
}

const installed = new Map<string, string>();
function installDependencies(scopes: Record<string, Record<string, string>>) {
  const pending: typeof scopes = {};
  for (const [url, imports] of Object.entries(scopes)) {
    const binding = JSON.stringify(imports);
    const previous = installed.get(url);
    if (previous === binding) continue;
    // Browsers cannot replace the bindings of a previously resolved specifier.
    if (previous) throw Error('Plugin dependencies changed. Reload the page.');
    pending[url] = imports;
  }
  if (!Object.keys(pending).length) return;
  const map = document.createElement('script');
  map.type = 'importmap';
  const nonce = document.head.querySelector<HTMLMetaElement>('meta[property="csp-nonce"]')?.nonce;
  if (nonce) map.nonce = nonce;
  map.textContent = JSON.stringify({ scopes: pending });
  document.head.append(map);
  for (const [url, imports] of Object.entries(pending)) installed.set(url, JSON.stringify(imports));
}

// Concurrent slots share one session-bound graph request. Never cache a
// completed authorization decision across unmounts or account transitions.
let pendingGraph: Promise<ClientBootGraphDto> | undefined;
let identity = 0;
onHostAuthTokenChange(() => { identity++; pendingGraph = undefined; });
function issueTicket() {
  if (!pendingGraph) {
    const current = requestJson<ClientBootGraphDto>(API_BASE + '/ui/boot-graph', {
      credentials: 'same-origin', cache: 'no-store', redirect: 'error',
    }).finally(() => { if (pendingGraph === current) pendingGraph = undefined; });
    pendingGraph = current;
  }
  return pendingGraph;
}

export async function loadClientEntry(id: string, url: string, load = nativeImport, signal?: AbortSignal) {
  if (!isAllowedPluginModuleUrl(url, id)) throw Error('Blocked untrusted plugin module URL');
  const account = identity;
  const check = () => {
    signal?.throwIfAborted();
    if (identity !== account) throw new DOMException('Account changed', 'AbortError');
  };
  const graph = await issueTicket();
  check();
  const plan = resolveClientEntry(graph, id, url);
  installDependencies(plan.scopes);
  if (plan.ordered.length > 1) {
    for (const combo of comboUrls(plan.ordered.slice(0, -1))) {
      check();
      await load(combo);
    }
  }
  check();
  const exports = await load(plan.url);
  check();
  return { exports, config: plan.plugin.config, moduleUrl: plan.url };
}
