import { useEffect, useState } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { SessionProviderHost, createSessionContext } from './session';

it('rotates a package provider without remounting the chat or publishing to a sibling module', () => {
  const A = createSessionContext<string>();
  const B = createSessionContext<string>();
  const detached = vi.fn();
  function Chat() {
    const [n,set] = useState(0);
    useEffect(() => detached, []);
    return <button onClick={() => set(n+1)}>{A.useValue() ?? '-'} {B.useValue() ?? '-'} {n}</button>;
  }
  const ui = (version: 'A'|'B') => <SessionProviderHost
    provider={version === 'A' ? <A.Publish value="old" /> : <B.Publish value="new" />}>
    <Chat />
  </SessionProviderHost>;
  const view = render(ui('A'));
  fireEvent.click(screen.getByText('old - 0'));
  view.rerender(ui('B'));
  expect(screen.getByText('- new 1')).toBeTruthy();
  expect(detached).not.toHaveBeenCalled();
  view.unmount();
});
