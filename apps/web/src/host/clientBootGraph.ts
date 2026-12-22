/// <reference types="vite/client" />
import { frameResources } from './frame/resources';
import { sharedModules } from '@agistack/plugin-bundler/shared';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { ClientBootGraphDto } from '@/generated/ClientBootGraphDto';
import { API_BASE, onHostAuthTokenChange, requestJson } from '@/services/httpBase';

type BootPlugin = ClientBootGraphDto['plugins'][number];
export class IncompatibleUi extends Error {
  constructor() { super('Plugin UI update required'); }
}
export type ModuleLoader = (url: string) => Promise<object>;
const ID = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const SHA = /^[0-9a-f]{64}$/;
const JS = /^(?:[A-Za-z0-9][A-Za-z0-9._-]*\/)*[A-Za-z0-9_-][A-Za-z0-9._-]*\.[mM]?[jJ][sS]$/;
const MODULE = /^modules\/([0-9a-f]{64})\/(.+)$/;
const ASSET = /^assets\/([^?]+)(?:\?rev=([0-9a-f]{64}))?$/;
const BASE = API_BASE + '/plugins/';

function leasePath(lease?: string) {
  if (lease === undefined) return '';
  if (!/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(lease)) {
    throw Error('Invalid UI lease');
  }
  return 'leases/' + lease + '/';
}

function parseEntry(url: string, id: string, lease?: string) {
  const base = BASE + id + '/' + leasePath(lease);
  if (!ID.test(id) || !url?.startsWith(base) || /[\s%#\\\x00-\x1f\x7f]/.test(url) || url.includes('..')) return;
  const path = url.slice(base.length);
  const module = MODULE.exec(path);
  if (module && JS.test(module[2])) return { path: module[2], rev: module[1] };
  if (lease) return;
  const legacy = ASSET.exec(path);
  if (legacy && JS.test(legacy[1])) return { path: legacy[1], rev: legacy[2] };
}

export function isAllowedPluginModuleUrl(url: string, expectedPluginId: string): boolean {
  return !!parseEntry(url, expectedPluginId);
}

// A lease and a live activation have independent generations. Only the
// revision of the same plugin's module graph is comparable across the two.
export function pageNeedsReload(lease: UiLeaseDto, publishedUrl: string): boolean {
  const published = parseEntry(publishedUrl, lease.plugin_id)?.rev;
  const loaded = lease.graph.plugins.find(row => row.plugin_id === lease.plugin_id)?.rev;
  return !!published && !!loaded && published !== loaded;
}

const prefix = (row: BootPlugin, lease?: string) => BASE + row.plugin_id + '/' + leasePath(lease) + 'modules/' + row.rev + '/';
function validate(row: BootPlugin, lease?: string) {
  if (!ID.test(row.plugin_id) || !SHA.test(row.rev) || !Array.isArray(row.entries) || !row.entries.length ||
      !row.entries.every(url => typeof url === 'string' && url.startsWith(prefix(row, lease)) &&
        parseEntry(url, row.plugin_id, lease))) throw Error('Invalid plugin module binding');
}

export function resolveClientEntry(graph: ClientBootGraphDto, id: string, url: string, lease?: string) {
  const asset = parseEntry(url, id, lease);
  if (!asset) throw Error('Blocked untrusted plugin module URL');
  const plugins = new Map(graph.plugins.map(p => [p.plugin_id, p]));
  if (plugins.size !== graph.plugins.length) throw Error('Duplicate plugin in boot graph');
  const plugin = plugins.get(id);
  if (!plugin || (asset.rev && asset.rev !== plugin.rev) ||
      !plugin.entries.includes(prefix(plugin, lease) + asset.path)) {
    throw Error('Plugin entry is stale or unauthorized');
  }
  const visiting = new Set<string>();
  const ordered = new Map<string, BootPlugin>();
  const scopes: Record<string, Record<string, string>> = {};
  function visit(row: BootPlugin) {
    if (ordered.has(row.plugin_id)) return;
    if (visiting.has(row.plugin_id)) throw Error('Cyclic plugin module dependencies');
    validate(row, lease);
    visiting.add(row.plugin_id);
    for (const dep of row.external_imports) {
      if (sharedModules.includes(dep)) continue;
      const target = plugins.get(dep);
      if (!target) throw Error('Missing authorized dependency');
      visit(target);
      (scopes[prefix(row, lease)] ??= Object.create(null))[dep] = target.entries[0];
    }
    visiting.delete(row.plugin_id);
    ordered.set(row.plugin_id, row);
  }
  visit(plugin);
  return { plugin, url: prefix(plugin, lease) + asset.path, scopes, ordered: [...ordered.values()] };
}

export function comboUrls(plugins: readonly BootPlugin[], lease?: string): string[] {
  const base = BASE + leasePath(lease) + 'combo.mjs?entries=';
  const urls: string[] = [];
  let current = '';
  for (const row of plugins) {
    validate(row, lease);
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

export async function authorizedEntry(id: string, url: string, signal?: AbortSignal, lease?: UiLeaseDto) {
  if ((lease && lease.plugin_id !== id) || !parseEntry(url, id, lease?.lease_id)) throw Error('Blocked untrusted plugin module URL');
  const account = identity;
  const check = () => {
    signal?.throwIfAborted();
    if (identity !== account) throw new DOMException('Account changed', 'AbortError');
  };
  const graph = lease?.graph ?? await issueTicket();
  check();
  const plan = resolveClientEntry(graph, id, url, lease?.lease_id);
  // Check the entire graph before touching the document or evaluating the
  // first dependency. A pinned lease may refer to a pre-upgrade package.
  if (plan.ordered.some(entry => entry.sandbox !== true)) throw new IncompatibleUi();
  return {plan,check};
}

export async function loadClientEntry(id: string, url: string, load?: ModuleLoader, signal?: AbortSignal,
  lease?: UiLeaseDto, runtime: 'frame' | 'provider' = 'frame') {
  const {plan,check} = await authorizedEntry(id,url,signal,lease);
  check();
  // A provider binding authorizes only its own entry, never another package.
  if (runtime === 'provider' && plan.ordered.length !== 1) throw new IncompatibleUi();
  const base = { config: plan.plugin.config, moduleUrl: plan.url,
    ...(plan.plugin.version && { version: plan.plugin.version }) };
  if (!load || import.meta.env.MODE !== 'test') {
    const resources = await frameResources(plan.url,signal ?? new AbortController().signal,plan.scopes);
    check();
    return { ...base, resources, exports: undefined };
  }
  // Only test fixtures may supply an evaluator. Production never imports plugin bytes.
  const evaluate = load;
  installDependencies(plan.scopes);
  if (plan.ordered.length > 1) {
    for (const combo of comboUrls(plan.ordered.slice(0, -1), lease?.lease_id)) {
      check();
      await evaluate(combo);
    }
  }
  check();
  const exports = await evaluate(plan.url);
  check();
  return { ...base, exports };
}
