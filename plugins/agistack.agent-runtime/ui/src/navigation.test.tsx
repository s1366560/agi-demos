import { act, cleanup, render, renderHook } from '@testing-library/react';
import { afterEach, expect, it } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useSessionStore } from './sessionStore';
import { SessionNavigator, useSessionNavigation } from './navigation';

afterEach(() => { cleanup(); useSessionStore.getState().reset(); });

it('shows the sending document’s session status even when the sidebar has an empty store', () => {
  const {sdk} = createTestUiSdk('agistack.agent-runtime');
  useSessionStore.setState({sessions:['one'],sessionStatusById:{one:'running'}});
  const {result} = renderHook(() => useSessionNavigation(sdk));
  const initial = result.current;
  act(() => useSessionStore.setState({sessionStatusById:{one:'awaiting_approval'}}));
  const pending = result.current;
  act(() => useSessionStore.getState().reset());
  const sidebar = (actions:typeof initial) => <SessionNavigator actions={actions} sdk={sdk} openChat={()=>{}}/>;
  const {container,rerender} = render(sidebar(initial));
  expect(container.querySelector('[data-session-status="running"]')).not.toBeNull();
  rerender(sidebar(pending));
  expect(container.querySelector('[data-session-status="awaiting_approval"]')).not.toBeNull();
});
