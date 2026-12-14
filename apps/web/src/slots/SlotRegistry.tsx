import { useI18n } from '@/i18n/localeRuntime';
import React, {
  Suspense,
  createContext,
  useCallback,
  useContext,
  useState,
  useSyncExternalStore,
} from 'react';

export type SlotMode = 'single' | 'list' | 'keyed' | 'chain' | 'hoc';

export interface SlotContribution<P = Record<string, unknown>> {
  id: string;
  order?: number;
  matchKey?: string;
  render: (
    props: P,
    next?: (overrideProps?: P) => React.ReactNode,
    children?: React.ReactNode,
  ) => React.ReactNode;
}

interface SlotBucket {
  mode: SlotMode;
  entries: SlotContribution<unknown>[];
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
export class SlotRegistry {
  private readonly buckets = new Map<string, SlotBucket>();
  private readonly globalListeners = new Set<() => void>();
  private readonly slotListeners = new Map<string, Set<() => void>>();
  private readonly slotVersions = new Map<string, number>();
  private version = 0;

  defineSlot(name: string, mode: SlotMode): void {
    const existing = this.buckets.get(name);
    if (existing) {
      existing.mode = mode;
    } else {
      this.buckets.set(name, { mode, entries: [] });
    }
    this.notifySlot(name);
  }

  register<P>(name: string, contribution: SlotContribution<P>): () => void {
    let bucket = this.buckets.get(name);
    if (!bucket) {
      bucket = { mode: 'list', entries: [] };
      this.buckets.set(name, bucket);
    }
    const cast = contribution as SlotContribution<unknown>;
    bucket.entries = [
      ...bucket.entries.filter((e) => e.id !== contribution.id),
      cast,
    ].sort((a, b) => (a.order ?? 100) - (b.order ?? 100));
    this.notifySlot(name);

    return () => {
      const current = this.buckets.get(name);
      if (!current) return;
      const before = current.entries.length;
      current.entries = current.entries.filter((e) => e.id !== contribution.id);
      if (current.entries.length !== before) {
        this.notifySlot(name);
      }
    };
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
defaultSlotRegistry.defineSlot('rightbar.tab.body', 'keyed');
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
  onAbdicate: (entryId: string) => void;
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

  componentDidCatch(_error: Error): void {
    this.props.onAbdicate(this.props.entryId);
  }

  render(): React.ReactNode {
    if (this.state.crashed) {
      return <>{this.props.fallback}
        <RetryView reset={() => this.setState({crashed:false})} />
      </>;
    }
    return this.props.children;
  }
}

function SlotRenderInvoker<P>({
  entry,
  props,
  next,
  children,
}: {
  entry: SlotContribution<unknown>;
  props: P;
  next?: (overrideProps?: unknown) => React.ReactNode;
  children?: React.ReactNode;
}): React.ReactNode {
  return entry.render(props, next, children);
}

function IsolatedSlotEntry<P>({
  entry,
  props,
  next,
  children,
  onAbdicate,
}: {
  entry: SlotContribution<unknown>;
  props: P;
  next?: (overrideProps?: unknown) => React.ReactNode;
  children?: React.ReactNode;
  onAbdicate: (entryId: string) => void;
}): React.JSX.Element {
  return (
    <SlotEntryBoundary entryId={entry.id} onAbdicate={onAbdicate}>
      <Suspense fallback={null}>
        <SlotRenderInvoker entry={entry} props={props} next={next}>
          {children}
        </SlotRenderInvoker>
      </Suspense>
    </SlotEntryBoundary>
  );
}

export interface SlotHostProps<P> {
  name: string;
  props: P;
  matchKey?: string;
  fallback?: React.ReactNode;
  children?: React.ReactNode;
}

export function SlotHost<P>({
  name,
  props,
  matchKey,
  fallback = null,
  children,
}: SlotHostProps<P>): React.ReactNode {
  const registry = useSlotRegistry();


  const subscribe = useCallback(
    (cb: () => void) => registry.subscribeSlot(name, cb),
    [registry, name],
  );
  const getSnapshot = useCallback(() => registry.getSlotVersion(name), [registry, name]);
  const version = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const [failed, setFailed] = useState({name, version, ids: [] as string[]});
  const abdicated = failed.name === name && failed.version === version ? failed.ids : [];
  const handleAbdicate = useCallback((entryId: string) => {
    setFailed(prev => {
      const ids = prev.name === name && prev.version === version ? prev.ids : [];
      return ids.includes(entryId) ? prev : {name, version, ids:[...ids,entryId]};
    });
  }, [version, name]);

  const bucket = registry.getBucket(name);
  const entries = bucket ? bucket.entries.filter((e) => !abdicated.includes(e.id)) : [];
  if (!bucket || entries.length === 0) {
    return children ?? fallback;
  }

  switch (bucket.mode) {
    case 'single': {
      const top = entries[0];
      return top ? (
        <IsolatedSlotEntry
          key={top.id}
          entry={top}
          props={props}
          onAbdicate={handleAbdicate}
        >
          {children}
        </IsolatedSlotEntry>
      ) : (
        (children ?? fallback)
      );
    }
    case 'list': {
      return (
        <>
          {entries.map((entry) => (
            <IsolatedSlotEntry
              key={entry.id}
              entry={entry}
              props={props}
              onAbdicate={handleAbdicate}
            >
              {children}
            </IsolatedSlotEntry>
          ))}
        </>
      );
    }
    case 'keyed': {
      const matched =
        entries.find((e) => e.matchKey === matchKey) ??
        entries.find((e) => e.matchKey === '*');
      return matched ? (
        <IsolatedSlotEntry
          key={matched.id}
          entry={matched}
          props={props}
          onAbdicate={handleAbdicate}
        >
          {children}
        </IsolatedSlotEntry>
      ) : (
        (children ?? fallback)
      );
    }
    case 'chain': {
      const dispatch = (index: number, currentProps: unknown): React.ReactNode => {
        const entry = entries[index];
        if (!entry) {
          return children ?? fallback;
        }
        return (
          <IsolatedSlotEntry
            key={entry.id}
            entry={entry}
            props={currentProps}
            next={(overrideProps) => dispatch(index + 1, overrideProps ?? currentProps)}
            onAbdicate={handleAbdicate}
          >
            {children}
          </IsolatedSlotEntry>
        );
      };
      return dispatch(0, props);
    }
    case 'hoc': {
      return entries.reduceRight<React.ReactNode>(
        (acc, entry) => (
          <IsolatedSlotEntry
            key={entry.id}
            entry={entry}
            props={props}
            onAbdicate={handleAbdicate}
          >
            {acc}
          </IsolatedSlotEntry>
        ),
        children ?? fallback,
      );
    }
  }
}
