import type { SlotContribution, SlotMode, SlotRegistry } from './SlotRegistry';

export type Dispose = () => void;
export type SlotSetup = (children: SlotChildren) => void | Dispose;

/** The closure owns its registrations, even when another plugin shares the target slot. */
export interface SlotChildren {
  defineSlot(name: string, mode: SlotMode): Dispose;
  register<P>(name: string, contribution: SlotContribution<P>): Dispose;
  inject(name: string, setup: SlotSetup): Dispose;
}

export function ownChildren(registry: SlotRegistry, setup: SlotSetup, detach: Dispose): Dispose {
  const owned = new Set<Dispose>();
  let closed = false;
  function own(create: () => Dispose): Dispose {
    if (closed) throw new Error('Parent slot was unloaded');
    const release = create();
    const remove = () => { if (owned.delete(remove)) release(); };
    owned.add(remove);
    return remove;
  }
  const close = () => {
    if (closed) return;
    closed = true;
    detach();
    for (const remove of [...owned].reverse()) {
      try { remove(); } catch { /* A broken disposer must not retain its siblings. */ }
    }
    owned.clear();
  };
  try {
    const cleanup = setup({
      defineSlot: (name, mode) => own(() => registry.defineSlot(name, mode)),
      register: (name, value) => own(() => registry.register(name, value)),
      inject: (name, callback) => own(() => registry.inject(name, callback)),
    });
    if (cleanup) owned.add(cleanup);
    return close;
  } catch (error) {
    close();
    throw error;
  }
}
