import { act, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { SlotHost, SlotRegistry, SlotRegistryProvider, SlotSessionProvider } from '@/slots/SlotRegistry';

describe('SlotRegistry algebra', () => {
  it('supports single, list, keyed, chain, and hoc composition modes', () => {
    const reg = new SlotRegistry();
    reg.defineSlot('s.single', 'single');
    reg.defineSlot('s.list', 'list');
    reg.defineSlot('s.keyed', 'keyed');
    reg.defineSlot('s.chain', 'chain');
    reg.defineSlot('s.hoc', 'hoc');

    reg.register('s.single', { id: 'low', order: 20, render: () => <span>low</span> });
    reg.register('s.single', { id: 'high', order: 5, render: () => <span>high</span> });

    reg.register('s.list', { id: 'b', order: 2, render: () => <span>B</span> });
    reg.register('s.list', { id: 'a', order: 1, render: () => <span>A</span> });

    reg.register('s.keyed', {
      id: 'diff',
      matchKey: 'diff',
      render: () => <span>CustomDiff</span>,
    });

    reg.register<{ val: string }>('s.chain', {
      id: 'c1',
      order: 1,
      render: (p, next) => (
        <div data-testid="chain">{next?.({ val: `${p.val}+c1` })}</div>
      ),
    });
    reg.register<{ val: string }>('s.chain', {
      id: 'c2',
      order: 2,
      render: (p) => <span>{p.val}+c2</span>,
    });

    reg.register('s.hoc', {
      id: 'wrap',
      render: (_p, _next, children) => <section data-testid="hoc-wrap">{children}</section>,
    });

    render(
      <SlotRegistryProvider registry={reg}>
        <SlotHost name="s.single" props={{}} />
        <div data-testid="list">
          <SlotHost name="s.list" props={{}} />
        </div>
        <SlotHost name="s.keyed" matchKey="diff" props={{}} />
        <SlotHost name="s.chain" props={{ val: 'seed' }} />
        <SlotHost name="s.hoc" props={{}}>
          <span>InnerChild</span>
        </SlotHost>
      </SlotRegistryProvider>,
    );

    expect(screen.getByText('high')).toBeInTheDocument();
    expect(screen.queryByText('low')).not.toBeInTheDocument();
    expect(screen.getByTestId('list').textContent).toBe('AB');
    expect(screen.getByText('CustomDiff')).toBeInTheDocument();
    expect(screen.getByTestId('chain').textContent).toBe('seed+c1+c2');
    expect(screen.getByTestId('hoc-wrap').textContent).toBe('InnerChild');
  });

  it('notifies only listeners subscribed to the mutated slot', () => {
    const reg = new SlotRegistry();
    reg.defineSlot('slot.a', 'list');
    reg.defineSlot('slot.b', 'list');

    const listenerA = vi.fn();
    const listenerB = vi.fn();
    const unsubA = reg.subscribeSlot('slot.a', listenerA);
    const unsubB = reg.subscribeSlot('slot.b', listenerB);

    const disposeEntry = reg.register('slot.a', { id: 'p1', render: () => <span>P1</span> });
    expect(listenerA).toHaveBeenCalledTimes(1);
    expect(listenerB).toHaveBeenCalledTimes(0);

    disposeEntry();
    expect(listenerA).toHaveBeenCalledTimes(2);
    expect(listenerB).toHaveBeenCalledTimes(0);

    unsubA();
    unsubB();
  });

  it('abdicates crashing plugin slot entries without crashing the host shell', () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const reg = new SlotRegistry();
    reg.defineSlot('s.safe', 'single');

    reg.register('s.safe', {
      id: 'broken-plugin',
      order: 1,
      render: () => {
        throw new Error('plugin render crash');
      },
    });
    reg.register('s.safe', {
      id: 'healthy-fallback',
      order: 2,
      render: () => <span>HealthySurvivor</span>,
    });

    render(
      <SlotRegistryProvider registry={reg}>
        <div data-testid="shell">
          <SlotHost name="s.safe" props={{}} fallback={<span>DefaultFallback</span>} />
        </div>
      </SlotRegistryProvider>,
    );

    expect(screen.getByText('HealthySurvivor')).toBeInTheDocument();
    errorSpy.mockRestore();
  });

  it('preserves child component state across parent re-renders', async () => {
    const { fireEvent } = await import('@testing-library/react');
    const React = await import('react');
    const reg = new SlotRegistry();
    reg.defineSlot('s.stateful', 'single');

    function Counter({ label }: { label: string }): React.JSX.Element {
      const [count, setCount] = React.useState(0);
      return (
        <button type="button" data-testid="slot-counter" onClick={() => setCount((c) => c + 1)}>
          {label}:{count}
        </button>
      );
    }

    reg.register<{ label: string }>('s.stateful', {
      id: 'counter',
      render: (p) => <Counter label={p.label} />,
    });

    const { rerender } = render(
      <SlotRegistryProvider registry={reg}>
        <SlotHost name="s.stateful" props={{ label: 'v1' }} />
      </SlotRegistryProvider>,
    );

    fireEvent.click(screen.getByTestId('slot-counter'));
    expect(screen.getByTestId('slot-counter').textContent).toBe('v1:1');

    rerender(
      <SlotRegistryProvider registry={reg}>
        <SlotHost name="s.stateful" props={{ label: 'v2' }} />
      </SlotRegistryProvider>,
    );
    expect(screen.getByTestId('slot-counter').textContent).toBe('v2:1');
  });
});

describe('slot ownership and revision isolation', () => {
  it.each(['single', 'keyed'] as const)('selects only eligible %s entries before choosing a renderer', mode => {
    const registry = new SlotRegistry();
    registry.defineSlot('panel', mode);
    registry.register('panel', {
      id: 'widget', matchKey: '*', render: () => 'default panel',
    });
    registry.register('panel', {
      id: 'widget', pluginId: 'demo', matchKey: 'item', scope: 'session', boundSessionId: 'a',
      order: 10, render: () => 'panel A',
    });
    const view = (sessionId?: string | null) => (
      <SlotRegistryProvider registry={registry}>
        <SlotSessionProvider value="a">
          <SlotHost name="panel" matchKey="item" props={{ sessionId }} />
        </SlotSessionProvider>
      </SlotRegistryProvider>
    );
    const { rerender } = render(view());
    expect(screen.getByText('panel A')).toBeInTheDocument();
    rerender(view('b'));
    expect(screen.getByText('default panel')).toBeInTheDocument();
    rerender(view(null));
    expect(screen.getByText('default panel')).toBeInTheDocument();
  });

  it('isolates equal entry IDs, failures and inspection by plugin and session', () => {
    const registry = new SlotRegistry();
    registry.defineSlot('panel', 'list');
    const register = (boundSessionId: string, pluginId: string) => registry.register('panel', {
      id: 'widget', pluginId, scope: 'session', boundSessionId, rev: '1',
      render: () => <span>{boundSessionId}-{pluginId}</span>,
    });
    const removeA = register('a', 'chart');
    register('a', 'table');
    register('b', 'chart');
    for (const session_id of ['a', 'b']) {
      registry.recordRenderError({
        slot: 'panel', entry_id: 'widget', plugin_id: 'chart', rev: '1', session_id,
        error_name: 'Error', message: session_id, timestamp_ms: 1,
      });
    }
    render(<SlotRegistryProvider registry={registry}>
      <SlotHost name="panel" props={{ sessionId: 'a' }} />
    </SlotRegistryProvider>);
    expect(screen.getByText('a-chart')).toBeInTheDocument();
    expect(screen.getByText('a-table')).toBeInTheDocument();
    expect(screen.queryByText('b-chart')).toBeNull();
    expect(registry.inspectSnapshot('a').errors.map(error => error.message)).toEqual(['a']);
    expect(registry.inspectSnapshot(null).errors).toEqual([]);
    expect(registry.inspectSnapshot(null).slots[0].entries).toEqual([]);
    act(removeA);
    expect(registry.inspectSnapshot('a').errors).toEqual([]);
    expect(registry.inspectSnapshot('b').errors.map(error => error.message)).toEqual(['b']);
    expect(registry.inspectSnapshot('b').slots[0].entries).toMatchObject([{ id: 'widget', plugin_id: 'chart' }]);
  });

  it('retires nested declarations and stale disposers cannot detach replacements', () => {
    const registry = new SlotRegistry();
    const owner = registry.defineSlot('parent', 'single');
    const cleanup = vi.fn();
    registry.inject('parent', children => {
      children.defineSlot('child', 'list');
      children.inject('child', nested => {
        nested.register('other', { id: 'widget', render: () => null });
        return cleanup;
      });
    });
    const stale = registry.register('other', { id: 'widget', render: () => null });
    const latest = registry.register('other', { id: 'widget', pluginId: 'next', render: () => null });
    stale();
    owner();
    owner();
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(registry.getBucket('child')).toBeUndefined();
    expect(registry.getBucket('other')?.entries[0].pluginId).toBe('next');
    latest();
  });

  it('retries a failed entry only for a new revision and scopes inline DOM to the owner', async () => {
    const { act } = await import('@testing-library/react');
    const registry = new SlotRegistry();
    registry.defineSlot('example', 'single');
    const caught = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const broken = vi.fn(() => { throw Error('bad plugin'); });
      registry.register('example', { id: 'entry', pluginId: 'demo', rev: '1', render: broken });
      render(<SlotRegistryProvider registry={registry}>
        <SlotHost name="example" inline props={{}} fallback="fallback" />
      </SlotRegistryProvider>);
      expect(screen.getByText('fallback')).toBeVisible();
      const before = broken.mock.calls.length;
      act(() => { registry.register('example', { id: 'entry', pluginId: 'demo', rev: '1', render: broken }); });
      expect(broken).toHaveBeenCalledTimes(before);
      act(() => { registry.register('example', { id: 'entry', pluginId: 'demo', rev: '2', render: () => 'fixed' }); });
      const root = screen.getByText('fixed');
      expect(root.tagName).toBe('SPAN');
      expect(root).toHaveAttribute('data-plugin', 'demo');
      expect(root).toHaveAttribute('data-slot', 'example');
      expect(root.style.display).toBe('contents');
    } finally {
      caught.mockRestore();
    }
  });
});
