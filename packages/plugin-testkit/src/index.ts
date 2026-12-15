/** In-process host for trusted plugin unit tests. Each harness owns one principal and row. */
import type {
  Fields, GuestEvent, GuestHost, Json, PluginFactory, RouteRequest,
} from '@agistack/plugin-sdk';

type Reply = (payload: Json) => Json | Promise<Json>;
type Subscriber = (payload: Json) => void | Promise<void>;
type Intercept = { priority?: number; short_circuit?: boolean };

export interface HarnessOptions {
  config?: Fields;
  permissions?: readonly string[];
  intercepts?: Readonly<Record<string, Intercept>>;
  principal?: RouteRequest['principal'];
}

function matches(pattern: string, actual: string): boolean {
  return actual === pattern || (pattern.endsWith('*') && actual.startsWith(pattern.slice(0, -1)));
}

export function createPluginTestHarness(plugin: PluginFactory, options: HarnessOptions = {}) {
  const principal = structuredClone(options.principal ?? {
    tenant_id: 'tenant', user_id: 'user', role: 'member',
  });
  const audit: { capability: string; granted: boolean }[] = [];
  const records = new Map<string, Json>();
  const secrets = new Map<string, string>();
  const requests = new Map<string, Reply>();
  const listeners: { topic: string; handler: Subscriber }[] = [];
  const interceptors: { topic: string; priority: number; run: Reply }[] = [];
  let config = structuredClone(options.config ?? {});
  let permissions = [...(options.permissions ?? [])];
  let seq = 0;
  let disposed = false;
  let activation: Promise<void> | undefined;

  function check(capability: string) {
    if (disposed) throw new Error('Plugin disposed');
    const granted = permissions.some(p => matches(p, capability));
    audit.push({ capability, granted });
    if (!granted) throw new Error(`Permission denied: ${capability}`);
  }

  function envelope(topic: string, payload: Json): GuestEvent {
    seq++;
    return {
      ...principal, topic, payload: structuredClone(payload), seq, event_id: String(seq),
      caller_role: principal.role, caller_superadmin: false, caller_auth_method: 'test',
      timestamp_ms: seq, source_plugin: 'test.client', trace_id: String(seq),
    };
  }

  const host: GuestHost = {
    storage: {
      async get(key) { check('storage:kv:self'); return structuredClone(records.get(key) ?? null); },
      async set(key, value) {
        check('storage:kv:self');
        records.set(key, structuredClone(value));
        return { ok: true };
      },
      async list(prefix = '') {
        check('storage:kv:self');
        return [...records.keys()].filter(k => k.startsWith(prefix)).sort();
      },
      async delete(key) { check('storage:kv:self'); return records.delete(key); },
    },
    secret: {
      async get(key) { check('secret:self'); return secrets.get(key) ?? null; },
      async set(key, value) {
        check('secret:self');
        secrets.set(key, value);
        return { ok: true };
      },
      async delete(key) { check('secret:self'); return secrets.delete(key); },
    },
    events: {
      async publish(topic, payload = {}) {
        check('event:publish:' + topic);
        const all = listeners.filter(entry => matches(entry.topic, topic));
        for (const entry of all) await entry.handler(structuredClone(payload));
        return { delivered: all.length };
      },
      async request(topic, payload = {}) {
        check('event:request:' + topic);
        const handler = requests.get(topic);
        if (!handler) throw new Error('No event handler for ' + topic);
        return structuredClone(await handler(structuredClone(payload)));
      },
    },
  };
  for (const port of Object.values(host)) Object.freeze(port);
  const handlers = plugin(Object.freeze(host));

  function activate() {
    if (disposed) throw new Error('Plugin disposed');
    activation ??= Promise.resolve().then(() => handlers.activate?.(host, structuredClone(config)));
    return activation;
  }

  return {
    get audit() { return structuredClone(audit); },
    setPermissions(next: readonly string[]) { permissions = [...next]; },
    onRequest(topic: string, handler: Reply) { requests.set(topic, handler); },
    subscribe(topic: string, handler: Subscriber) { listeners.push({ topic, handler }); },
    useInterceptor(topic: string, priority: number, run: Reply) {
      interceptors.push({ topic, priority, run });
    },
    activate,
    async setConfig(next: Fields) {
      await activate();
      await handlers.onConfigChange?.(structuredClone(next));
      config = structuredClone(next);
    },
    async callTool(name: string, args: Fields = {}) {
      check('event:handle:tools.invoke.' + name);
      check('event:intercept:tools.catalog');
      await activate();
      return handlers.handleTool(name, structuredClone(args), structuredClone(config));
    },
    async callRoute(request: Omit<RouteRequest, 'principal'>) {
      const input = { ...structuredClone(request), principal: structuredClone(principal) };
      check('route:register:' + handlers.routePattern(input));
      await activate();
      return handlers.handleRoute(input, structuredClone(config));
    },
    async request(topic: string, payload: Json = {}) {
      check('event:handle:' + topic);
      await activate();
      return handlers.handleEventRequest(envelope(topic, payload), structuredClone(config));
    },
    async emit(topic: string, payload: Json = {}) {
      check('event:subscribe:' + topic);
      await activate();
      await handlers.handleEvent(envelope(topic, payload), structuredClone(config));
    },
    async intercept(topic: string, payload: Json, terminal: Reply = value => value) {
      check('event:intercept:' + topic);
      await activate();
      const spec = options.intercepts?.[topic];
      const entry = {
        priority: spec?.priority ?? 0,
        run: (value: Json) => handlers.interceptEvent(envelope(topic, value), structuredClone(config)),
      };
      const chain = [entry, ...interceptors.filter(ic => ic.topic === topic)];
      let current = structuredClone(payload);
      for (const step of chain.sort((a, b) => a.priority - b.priority)) {
        const result = await step.run(structuredClone(current));
        if (result === null) continue;
        if (typeof result === 'object' && 'short_circuit' in result && result.short_circuit === true) {
          if (step === entry && !spec?.short_circuit) throw new Error('Undeclared short_circuit');
          if ('result' in result) return result.result;
          return 'payload' in result ? result.payload : null;
        }
        current = typeof result === 'object' && 'payload' in result ? result.payload : result;
      }
      return terminal(current);
    },
    async dispose() {
      if (disposed) return;
      disposed = true;
      secrets.clear();
      records.clear();
      if (activation) {
        await activation;
        await handlers.dispose?.();
      }
    },
  };
}
