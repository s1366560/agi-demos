import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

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
});
