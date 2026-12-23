import { cleanup, render } from '@testing-library/react';
import { useEffect, type PropsWithChildren } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { guestProvider } from './guestProvider';

afterEach(cleanup);

const sdk = { ui:{notify:vi.fn(),navigate:vi.fn()} } as unknown as PluginUiSdk;

it('uses only the configured provider and retains its reconnect subscription through scope updates',()=>{
  const ready = vi.fn();
  const connected = vi.fn();
  function Listener({sdk:owner,hostRuntime,children}: ClientPluginProviderProps) {
    expect(owner).toBe(sdk);
    useEffect(()=>{
      ready();
      return hostRuntime.onReconnect!(connected);
    },[hostRuntime]);
    return <section>{children}</section>;
  }
  const { Provider, reconnect } = guestProvider({sdkVersion:1,
    ports:{version:1,bindings:{Listener,other:vi.fn()}}},'Listener',sdk);
  const view = render(<Provider>first</Provider>);
  view.rerender(<Provider>second</Provider>);
  expect(view.container.querySelector('section')?.textContent).toBe('second');
  expect(ready).toHaveBeenCalledOnce();
  reconnect();
  expect(connected).toHaveBeenCalledOnce();
  view.unmount();
  reconnect();
  expect(connected).toHaveBeenCalledOnce();
});

it('preserves pre-provider views and never looks up inherited ports or replaces a local provider',()=>{
  const local = ({children}: PropsWithChildren)=><main>{children}</main>;
  const bindings = Object.create({Listener:()=>null});
  const { Provider } = guestProvider({sdkVersion:1,ports:{version:1,bindings}},'Listener',sdk);
  expect(render(<Provider>old</Provider>).container.textContent).toBe('old');
  const current = guestProvider({sdkVersion:1,provider:local,
    ports:{version:1,bindings:{Listener:()=>null}}},'Listener',sdk);
  expect(current.Provider).toBe(local);
});
