/** QuickJS-NG callbacks receive the request-bound, frozen host from WasmPluginToolHost. */
import type { CallContext, EventEnvelope, Json } from '@agistack/plugin-contracts';
export type { Json } from '@agistack/plugin-contracts';
export type Fields = Readonly<Record<string, Json>>;
type Strings = Readonly<Record<string, string>>;

export interface GuestHost {
  readonly events: {
    publish(topic: string, payload?: Json): Promise<{ delivered: number }>;
    request(topic: string, payload?: Json): Promise<Json>;
  };
  readonly storage: {
    get(key: string): Promise<Json>;
    set(key: string, value: Json): Promise<{ ok: true }>;
    delete(key: string): Promise<boolean>;
    list(prefix?: string): Promise<string[]>;
  };
  readonly secret: {
    get(key: string): Promise<string | null>;
    set(key: string, value: string): Promise<{ ok: true }>;
    delete(key: string): Promise<boolean>;
  };
}

export interface RouteRequest {
  readonly method: string;
  readonly path: string;
  readonly params: Strings;
  readonly query: Strings;
  readonly headers: Strings;
  readonly body: Json;
  readonly principal: Readonly<CallContext>;
}

export type GuestEvent = Readonly<EventEnvelope>;

type Handler<T, R = Json> = (input: T, config: Fields, host: GuestHost) => R | Promise<R>;
type Handlers<T, R = Json> = Readonly<Record<string, Handler<T, R>>>;
type Route = `${'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'} /${string}`;

export interface PluginDefinition {
  activate?(host: GuestHost, config: Fields): void | Promise<void>;
  onConfigChange?(config: Fields): void | Promise<void>;
  dispose?(): void | Promise<void>;
  tools?: Handlers<Fields>;
  routes?: Partial<Record<Route, Handler<RouteRequest, { status: number; body: Json }>>>;
  events?: {
    subscribes?: Handlers<GuestEvent, Json | void>;
    handles?: Handlers<GuestEvent>;
    intercepts?: Handlers<GuestEvent>;
  };
}

function lookup<T>(table: Readonly<Record<string, T>> | undefined, key: string): T {
  if (!table || !Object.hasOwn(table, key)) throw new Error(`Undeclared plugin handler: ${key}`);
  return table[key];
}

function topicHandler<R>(handlers: Handlers<GuestEvent, R> | undefined, topic: string) {
  if (handlers && Object.hasOwn(handlers, topic)) return handlers[topic];
  const pattern = Object.keys(handlers ?? {}).sort().find((key) =>
    key.endsWith('*') && topic.startsWith(key.slice(0, -1)));
  return lookup(handlers, pattern ?? topic);
}

// The host already selected the route and extracted parameters. Use those
// values to recover the declared key without competing with the host router.
function routeKey(routes: PluginDefinition['routes'], request: RouteRequest): string {
  const method = request.method.toUpperCase() + ' ';
  const normalize = (path: string) => path.split('/').filter(Boolean).join('/');
  const path = normalize(request.path);
  const params = Object.keys(request.params);
  const matches = Object.keys(routes ?? {}).filter((route) => {
    if (!route.startsWith(method)) return false;
    const parts = route.slice(method.length).split('/');
    const keys = new Set<string>();
    const rendered = parts.map((segment) => {
      const name = /^\{\*?([^}]+)\}$/.exec(segment)?.[1];
      if (!name) return segment;
      keys.add(name);
      return request.params[name];
    });
    return keys.size === params.length && params.every((key) => keys.has(key))
      && normalize(rendered.join('/')) === path;
  });
  if (matches.length !== 1) throw new Error(`No unique handler for ${method}${request.path}`);
  return matches[0];
}

/** Bind to the injected host once per evaluation. No ambient host or Node imports. */
export function definePlugin(plugin: PluginDefinition) {
  return (host: GuestHost) => ({
    activate: plugin.activate,
    onConfigChange: plugin.onConfigChange,
    dispose: plugin.dispose,
    routePattern(request: RouteRequest) {
      return routeKey(plugin.routes, request).slice(request.method.length + 1);
    },
    handleTool(tool: string, args: Fields, config: Fields) {
      return lookup(plugin.tools, tool)(args, config, host);
    },
    handleRoute(request: RouteRequest, config: Fields) {
      const handler = lookup(plugin.routes, routeKey(plugin.routes, request));
      if (!handler) throw new Error('Missing route handler');
      return handler(request, config, host);
    },
    handleEvent(event: GuestEvent, config: Fields) {
      return topicHandler(plugin.events?.subscribes, event.topic)(event, config, host);
    },
    handleEventRequest(event: GuestEvent, config: Fields) {
      return topicHandler(plugin.events?.handles, event.topic)(event, config, host);
    },
    interceptEvent(event: GuestEvent, config: Fields) {
      return topicHandler(plugin.events?.intercepts, event.topic)(event, config, host);
    },
  });
}

export type PluginFactory = ReturnType<typeof definePlugin>;
