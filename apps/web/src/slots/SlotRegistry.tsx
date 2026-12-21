import { ownChildren, type Dispose, type SlotSetup } from './slotOwnership';
import { useI18n } from '@/i18n/localeRuntime';
import React, {
  Suspense,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useInsertionEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';

export type SlotMode = 'single' | 'list' | 'keyed' | 'chain' | 'hoc';

export type SlotScope = 'root' | 'session' | 'session_maybe';
export interface SlotContext {
  readonly sessionId: string | null;
  readonly scope: SlotScope;
  readonly inject: (callback: SlotSetup) => Dispose;
}

export interface SlotContribution<P = Record<string, unknown>> {
  id: string;
  pluginId?: string;
  rev?: string;
  scope?: SlotScope;
  /** A dynamic contribution belongs to one session, unlike a reusable session-scoped module. */
  boundSessionId?: string;
  order?: number;
  matchKey?: string;
  render: (
    props: P,
    next?: (overrideProps?: P) => React.ReactNode,
    children?: React.ReactNode,
    context?: SlotContext,
  ) => React.ReactNode;
}

interface SlotBucket {
  owner?: symbol;
  mode: SlotMode;
  entries: SlotContribution<unknown>[];
}

function matchesSession(entry: SlotContribution<unknown>, sessionId: string | null): boolean {
  return (entry.scope !== 'session' || !!sessionId)
    && (entry.boundSessionId === undefined || entry.boundSessionId === sessionId);
}

function sameRegistration(a: SlotContribution<unknown>, b: SlotContribution<unknown>): boolean {
  return a.id === b.id && a.boundSessionId === b.boundSessionId
    && (a.boundSessionId === undefined || a.pluginId === b.pluginId);
}

/**
 * Fine-grained declarative Slot algebra supporting all five composition modes:
 * `single`, `list`, `keyed`, `chain`, and `hoc`.
 *
 * Improvements inspired by DeepSeek Harness `@dsh/ui-slots`:
 * - Per-slot version subscriptions so updating one slot never re-renders unrelated hosts.
 * - React error-boundary abdication so a crashing plugin entry drops cleanly without
 *   bringing down the workbench shell.
 */
export interface SlotRenderErrorSummary {
  slot: string;
  entry_id: string;
  plugin_id: string;
  rev: string | null;
  session_id: string | null;
  error_name: string;
  message: string;
  timestamp_ms: number;
}

export interface SlotInspectSnapshot {
  session_id: string | null;
  slots: Array<{
    name: string;
    mode: string;
    entries: Array<{
      id: string;
      plugin_id: string;
      rev: string | null;
      scope: string;
      order: number;
      match_key: string | null;
    }>;
  }>;
  errors: SlotRenderErrorSummary[];
}

export class SlotRegistry {
  private readonly buckets = new Map<string, SlotBucket>();
  private readonly globalListeners = new Set<() => void>();
  private readonly slotListeners = new Map<string, Set<() => void>>();
  private readonly slotVersions = new Map<string, number>();
  private readonly lastErrors = new Map<string, SlotRenderErrorSummary>();
  private readonly errorListeners = new Set<(err: SlotRenderErrorSummary) => void>();
  private version = 0;

  private readonly children = new Map<string, Set<Dispose>>();

  defineSlot(name: string, mode: SlotMode, parent?: string): Dispose {
    if (parent === name) throw new Error('A slot cannot own itself');
    if (parent) return this.inject(parent, children => children.defineSlot(name, mode));
    const bucket = this.buckets.get(name) ?? { mode, entries: [] };
    const owner = Symbol(name);
    bucket.owner = owner;
    bucket.mode = mode;
    this.buckets.set(name, bucket);
    this.notifySlot(name);
    return () => {
      if (this.buckets.get(name)?.owner !== owner) return;
      for (const entry of bucket.entries) this.clearErrors(name, entry);
      this.buckets.delete(name);
      this.releaseChildren(name);
      this.notifySlot(name);
    };
  }

  /** Dispose recursively when this declaration or its last parent entry goes away. */
  inject(name: string, callback: SlotSetup): Dispose {
    if (!this.buckets.has(name)) throw new Error(`Unknown parent slot: ${name}`);
    const owned = this.children.get(name) ?? new Set<Dispose>();
    this.children.set(name, owned);
    let release: Dispose | undefined;
    release = ownChildren(this, callback, () => {
      if (release) owned.delete(release);
      if (!owned.size && this.children.get(name) === owned) this.children.delete(name);
    });
    owned.add(release);
    return release;
  }

  private releaseChildren(name: string) {
    const owned = this.children.get(name);
    this.children.delete(name);
    for (const release of owned ?? []) release();
  }

  register<P>(name: string, contribution: SlotContribution<P>): () => void {
    let bucket = this.buckets.get(name);
    if (!bucket) {
      bucket = { mode: 'list', entries: [] };
      this.buckets.set(name, bucket);
    }
    const cast = { ...contribution } as SlotContribution<unknown>;
    const previous = bucket.entries.find(entry => sameRegistration(entry, cast));
    if (previous) this.clearErrors(name, previous);
    bucket.entries = [
      ...bucket.entries.filter(entry => entry !== previous),
      cast,
    ].sort((a, b) => (a.order ?? 100) - (b.order ?? 100));
    this.notifySlot(name);

    return () => {
      const current = this.buckets.get(name);
      if (!current) return;
      const before = current.entries.length;
      current.entries = current.entries.filter((e) => e !== cast);
      if (current.entries.length !== before) {
        this.clearErrors(name, cast);
        if (!current.entries.length) this.releaseChildren(name);
        this.notifySlot(name);
      }
    };
  }

  private clearErrors(name: string, entry: SlotContribution<unknown>): void {
    for (const [key, error] of this.lastErrors) {
      if (error.slot === name && error.entry_id === entry.id
        && error.plugin_id === (entry.pluginId ?? 'host') && matchesSession(entry, error.session_id)) {
        this.lastErrors.delete(key);
      }
    }
  }

  recordRenderError(summary: SlotRenderErrorSummary): void {
    const key = JSON.stringify([summary.slot, summary.entry_id, summary.plugin_id, summary.session_id]);
    this.lastErrors.set(key, summary);
    for (const listener of this.errorListeners) {
      try {
        listener(summary);
      } catch {
        // Isolate error listener failures
      }
    }
  }

  onRenderError(listener: (err: SlotRenderErrorSummary) => void): Dispose {
    this.errorListeners.add(listener);
    return () => {
      this.errorListeners.delete(listener);
    };
  }

  inspectSnapshot(sessionId: string | null): SlotInspectSnapshot {
    const slots = Array.from(this.buckets.entries())
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([name, bucket]) => ({
        name,
        mode: bucket.mode,
        entries: bucket.entries.filter(e => matchesSession(e, sessionId)).map((e) => ({
          id: e.id,
          plugin_id: e.pluginId ?? 'host',
          rev: e.rev ?? null,
          scope: e.scope ?? 'root',
          order: e.order ?? 100,
          match_key: e.matchKey ?? null,
        })),
      }));
    const errors = Array.from(this.lastErrors.values())
      .filter(error => error.session_id === null || error.session_id === sessionId)
      .sort((a, b) => b.timestamp_ms - a.timestamp_ms);
    return { session_id: sessionId, slots, errors };
  }

  getBucket(name: string): SlotBucket | undefined {
    return this.buckets.get(name);
  }

  getVersion = (): number => this.version;

  getSlotVersion(name: string): number {
    return this.slotVersions.get(name) ?? 0;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.globalListeners.add(listener);
    return () => {
      this.globalListeners.delete(listener);
    };
  };

  subscribeSlot(name: string, listener: () => void): () => void {
    let set = this.slotListeners.get(name);
    if (!set) {
      set = new Set();
      this.slotListeners.set(name, set);
    }
    set.add(listener);
    return () => {
      const current = this.slotListeners.get(name);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) {
        this.slotListeners.delete(name);
      }
    };
  }

  private notifySlot(name: string): void {
    this.version += 1;
    this.slotVersions.set(name, (this.slotVersions.get(name) ?? 0) + 1);
    const targeted = this.slotListeners.get(name);
    if (targeted) {
      for (const listener of targeted) {
        listener();
      }
    }
    for (const listener of this.globalListeners) {
      listener();
    }
  }
}

export const defaultSlotRegistry = new SlotRegistry();
defaultSlotRegistry.defineSlot('header.actions', 'list');
defaultSlotRegistry.defineSlot('sidebar.header', 'list');
defaultSlotRegistry.defineSlot('chat.tool_card', 'keyed');
defaultSlotRegistry.defineSlot('chat.composer_wrap', 'hoc');
defaultSlotRegistry.defineSlot('chat.message_pipeline', 'chain');
defaultSlotRegistry.defineSlot('conversation.composer', 'chain');
defaultSlotRegistry.defineSlot('conversation.chat.node', 'keyed');
defaultSlotRegistry.defineSlot('conversation.chat.turnTail', 'list');
defaultSlotRegistry.defineSlot('tool.call.toolview', 'keyed');
defaultSlotRegistry.defineSlot('composer.toolbar', 'list');
defaultSlotRegistry.defineSlot('composer.input.dock', 'list');
defaultSlotRegistry.defineSlot('composer.input.left', 'list');
defaultSlotRegistry.defineSlot('composer.input.right', 'list');
defaultSlotRegistry.defineSlot('workspace.rightbar', 'single');
defaultSlotRegistry.defineSlot('workspace.bottom', 'single');
defaultSlotRegistry.defineSlot('rightbar.tab.body', 'keyed');
defaultSlotRegistry.defineSlot('rightbar.tab.title', 'keyed');
defaultSlotRegistry.defineSlot('rightbar.guide', 'keyed');
defaultSlotRegistry.defineSlot('workspace.directoryFlow', 'single');
defaultSlotRegistry.defineSlot('settings.section', 'list');
defaultSlotRegistry.defineSlot('plugins.header', 'list');
defaultSlotRegistry.defineSlot('sidebar.footer', 'single');

const SlotRegistryContext = createContext<SlotRegistry>(defaultSlotRegistry);

export function SlotRegistryProvider({
  registry,
  children,
}: {
  registry: SlotRegistry;
  children: React.ReactNode;
}): React.JSX.Element {
  return (
    <SlotRegistryContext.Provider value={registry}>
      {children}
    </SlotRegistryContext.Provider>
  );
}

export function useSlotRegistry(): SlotRegistry {
  return useContext(SlotRegistryContext);
}

function RetryView({reset}: {reset:()=>void}) {
  const {t} = useI18n();
  return <button type="button" className="btn sm" onClick={reset}>{t('auth.retry')}</button>;
}

interface SlotBoundaryProps {
  entryId: string;
  onAbdicate?: (entryId: string, error?: Error) => void;
  renderFailure?: (reset: () => void) => React.ReactNode;
  fallback?: React.ReactNode;
  children: React.ReactNode;
}

interface SlotBoundaryState {
  crashed: boolean;
}

export class SlotEntryBoundary extends React.Component<SlotBoundaryProps, SlotBoundaryState> {
  state: SlotBoundaryState = { crashed: false };

  static getDerivedStateFromError(): SlotBoundaryState {
    return { crashed: true };
  }

  componentDidCatch(error: Error): void {
    this.props.onAbdicate?.(this.props.entryId, error);
  }

  private reset = () => this.setState({ crashed:false });

  render(): React.ReactNode {
    if (this.state.crashed) {
      if (this.props.renderFailure) return this.props.renderFailure(this.reset);
      return <>{this.props.fallback}
        <RetryView reset={this.reset} />
      </>;
    }
    return this.props.children;
  }
}

const SlotSession = createContext<string | null>(null);
export const SlotSessionProvider = SlotSession.Provider;

function identity(entry: SlotContribution<unknown>) {
  return JSON.stringify([entry.boundSessionId, entry.pluginId, entry.id, entry.rev]);
}

interface Invocation {
  entry: SlotContribution<unknown>;
  props: unknown;
  next?: (overrideProps?: unknown) => React.ReactNode;
  children?: React.ReactNode;
}

function SlotRenderInvoker({ entry, props, next, children, context }: Invocation & {
  context: SlotContext;
}): React.ReactNode {
  return entry.render(props, next, children, context);
}

function IsolatedSlotEntry({ entry, name, inline, sessionId, onAbdicate, ...args }: Invocation & {
  name: string;
  inline: boolean;
  sessionId: string | null;
  onAbdicate: (entryId: string) => void;
}): React.JSX.Element {
  const registry = useSlotRegistry();
  const owned = useMemo(() => new Set<Dispose>(), []);
  const mounted = useRef(false);
  useInsertionEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => () => {
    for (const release of owned) release();
    owned.clear();
  }, [owned]);
  const handleAbdicate = useCallback(
    (entryId: string, error?: Error) => {
      if (error) {
        registry.recordRenderError({
          slot: name,
          entry_id: entry.id,
          plugin_id: entry.pluginId ?? 'host',
          rev: entry.rev ?? null,
          session_id: sessionId,
          error_name: error.name || 'Error',
          message: error.message || String(error),
          timestamp_ms: Date.now(),
        });
      }
      onAbdicate(entryId);
    },
    [entry.id, entry.pluginId, entry.rev, name, onAbdicate, registry, sessionId],
  );
  const context = useMemo<SlotContext>(() => ({
    scope: entry.scope ?? 'root',
    sessionId,
    inject: (setup) => {
      if (!mounted.current) throw Error('Slot is not mounted');
      const release = registry.inject(name, setup);
      owned.add(release);
      return () => { owned.delete(release); release(); };
    },
  }), [name, sessionId, registry, entry.scope, owned]);
  const Wrapper = inline ? 'span' : 'div';
  return (
    <SlotEntryBoundary entryId={identity(entry)} onAbdicate={handleAbdicate}>
      <Suspense fallback={args.children ?? null}>
        <Wrapper data-slot={name} data-plugin={entry.pluginId ?? 'host'} style={{ display: 'contents' }}>
          <SlotRenderInvoker {...args} entry={entry} context={context} />
        </Wrapper>
      </Suspense>
    </SlotEntryBoundary>
  );
}

export interface SlotHostProps<P> {
  /** An assembly-owned entry cannot be substituted by a wildcard or session overlay. */
  only?: {pluginId: string; id: string; rev?: string};
  name: string;
  props: P;
  inline?: boolean;
  matchKey?: string;
  fallback?: React.ReactNode;
  children?: React.ReactNode;
}

const inlineSlots = new Set(['header.actions', 'plugins.header', 'composer.toolbar',
  'composer.input.left', 'composer.input.right']);

export function SlotHost<P>({
  name, props, only, inline = inlineSlots.has(name), matchKey, fallback = null, children,
}: SlotHostProps<P>): React.ReactNode {
  const registry = useSlotRegistry();
  const active = useContext(SlotSession);
  const explicit = props && typeof props === 'object' && 'sessionId' in props ? props.sessionId : undefined;
  const sessionId = explicit === undefined ? active : typeof explicit === 'string' && explicit ? explicit : null;
  const subscribe = useCallback(
    (cb: () => void) => registry.subscribeSlot(name, cb), [registry, name],
  );
  const getSnapshot = useCallback(() => registry.getSlotVersion(name), [registry, name]);
  const version = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const [failed, setFailed] = useState({ name, ids: [] as string[] });
  const bucket = registry.getBucket(name);
  const abdicated = failed.name === name ? failed.ids : [];
  useEffect(() => {
    setFailed(prev => {
      const ids = prev.ids.filter(id => bucket?.entries.some(e => identity(e) === id));
      return prev.name === name && ids.length === prev.ids.length ? prev : { name, ids };
    });
  }, [name, version, bucket]);
  const onAbdicate = useCallback((entryId: string) => {
    setFailed(prev => {
      const ids = prev.name === name ? prev.ids : [];
      return ids.includes(entryId) ? prev : { name, ids: [...ids, entryId] };
    });
  }, [name]);
  const entries = bucket?.entries.filter(e =>
    matchesSession(e, sessionId) && (!abdicated.length || !abdicated.includes(identity(e)))) ?? [];
  const base = children ?? fallback;
  if (!bucket || !entries.length) return base;
  function mount(entry: SlotContribution<unknown>, current: unknown, content: React.ReactNode,
    next?: Invocation['next']) {
    const scope = entry.scope && entry.scope !== 'root' ? sessionId : null;
    return <IsolatedSlotEntry key={`${identity(entry)}:${scope ?? ''}`} entry={entry} name={name}
      sessionId={scope} inline={inline} props={current} next={next} onAbdicate={onAbdicate}>
      {content}
    </IsolatedSlotEntry>;
  }
  if (only) {
    const entry = entries.find(e => e.boundSessionId === undefined &&
      e.id === only.id && e.pluginId === only.pluginId && e.rev === only.rev);
    return entry ? mount(entry, props, children) : base;
  }
  switch (bucket.mode) {
    case 'single': return mount(entries[0], props, children);
    case 'list': return entries.map(entry => mount(entry, props, children));
    case 'keyed': {
      const entry = entries.find(e => e.matchKey === matchKey) ?? entries.find(e => e.matchKey === '*');
      return entry ? mount(entry, props, children) : base;
    }
    case 'chain': {
      const dispatch = (index: number, current: unknown): React.ReactNode => {
        const entry = entries[index];
        return entry ? mount(entry, current, children, override => dispatch(index + 1, override ?? current)) : base;
      };
      return dispatch(0, props);
    }
    case 'hoc': return entries.reduceRight<React.ReactNode>((acc, entry) => mount(entry, props, acc), base);
  }
}
