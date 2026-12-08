import React, { createContext, useContext, useSyncExternalStore } from 'react';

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
 */
export class SlotRegistry {
  private readonly buckets = new Map<string, SlotBucket>();
  private readonly listeners = new Set<() => void>();
  private version = 0;

  defineSlot(name: string, mode: SlotMode): void {
    const existing = this.buckets.get(name);
    if (existing) {
      existing.mode = mode;
    } else {
      this.buckets.set(name, { mode, entries: [] });
    }
    this.notify();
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
    this.notify();

    return () => {
      const current = this.buckets.get(name);
      if (!current) return;
      current.entries = current.entries.filter((e) => e.id !== contribution.id);
      this.notify();
    };
  }

  getBucket(name: string): SlotBucket | undefined {
    return this.buckets.get(name);
  }

  getVersion = (): number => this.version;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private notify(): void {
    this.version += 1;
    for (const listener of this.listeners) {
      listener();
    }
  }
}

const defaultRegistry = new SlotRegistry();
defaultRegistry.defineSlot('header.actions', 'list');
defaultRegistry.defineSlot('chat.tool_card', 'keyed');
defaultRegistry.defineSlot('chat.composer_wrap', 'hoc');
defaultRegistry.defineSlot('chat.message_pipeline', 'chain');
defaultRegistry.defineSlot('sidebar.footer', 'single');

const SlotRegistryContext = createContext<SlotRegistry>(defaultRegistry);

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
  useSyncExternalStore(registry.subscribe, registry.getVersion, registry.getVersion);
  const bucket = registry.getBucket(name);
  if (!bucket || bucket.entries.length === 0) {
    return children ?? fallback;
  }

  switch (bucket.mode) {
    case 'single': {
      const top = bucket.entries[0];
      return top ? top.render(props, undefined, children) : (children ?? fallback);
    }
    case 'list': {
      return (
        <>
          {bucket.entries.map((entry) => (
            <React.Fragment key={entry.id}>
              {entry.render(props, undefined, children)}
            </React.Fragment>
          ))}
        </>
      );
    }
    case 'keyed': {
      const matched =
        bucket.entries.find((e) => e.matchKey === matchKey) ??
        bucket.entries.find((e) => e.matchKey === '*');
      return matched ? matched.render(props, undefined, children) : (children ?? fallback);
    }
    case 'chain': {
      const dispatch = (index: number, currentProps: unknown): React.ReactNode => {
        const entry = bucket.entries[index];
        if (!entry) {
          return children ?? fallback;
        }
        return entry.render(
          currentProps,
          (overrideProps) => dispatch(index + 1, overrideProps ?? currentProps),
          children,
        );
      };
      return dispatch(0, props);
    }
    case 'hoc': {
      return bucket.entries.reduceRight<React.ReactNode>(
        (acc, entry) => entry.render(props, undefined, acc),
        children ?? fallback,
      );
    }
  }
}
