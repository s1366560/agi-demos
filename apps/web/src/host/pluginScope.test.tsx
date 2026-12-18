import { act, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { PluginSdkProvider, usePluginProjection, usePluginScope } from '@agistack/plugin-ui-sdk';
import { activeSession } from '@agistack/agent-runtime-ui/scope';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { createPluginUiSdk } from './PluginUiSdk';

function Probe() {
  const { sessionId } = usePluginScope();
  const state = usePluginProjection<{ count: number }>('counter');
  return <span>{sessionId ?? 'none'} {state?.count ?? 'empty'}</span>;
}

it('detaches projections, strips sibling namespaces and respects session guard on switch', () => {
  const sdk = createPluginUiSdk('demo.ui', { sources: { session: activeSession }, getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const store = useSessionStore.getState();
  store.setActiveSession('one');
  const state = { count: 2 };
  store.ingestWireFrame({
    wire: 'projection', session_id: 'one', snapshot: {
      session_id: 'one', event_count: 1, active_surface_count: 1, current_turn: 1,
      total_usage: { prompt_tokens: 1, completion_tokens: 2, cached_tokens: 0, cache_write_tokens: 0 },
      tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0,
      pending_hitl_calls: [], last_turn_end_reason: null,
      plugin_projections: { 'demo.ui:counter': state, 'other:private': { x: 1 } },
    },
  });
  expect(sdk.scope.getSnapshot().projections).toEqual({ counter: { count: 2 } });
  expect(sdk.scope.getSnapshot().projections.counter).not.toBe(state);
  expect(Object.isFrozen(sdk.scope.getSnapshot().projections.counter)).toBe(true);
  const { rerender, unmount } = render(<PluginSdkProvider sdk={sdk} sessionId={null}><Probe /></PluginSdkProvider>);
  expect(screen.getByText('none empty')).toBeTruthy();
  rerender(<PluginSdkProvider sdk={sdk} sessionId="one"><Probe /></PluginSdkProvider>);
  expect(screen.getByText('one 2')).toBeTruthy();
  act(() => store.setActiveSession('two'));
  expect(screen.getByText('none empty')).toBeTruthy();
  unmount();
  store.reset();
});
