import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { createPluginUiSdk } from './PluginUiSdk';
import { DeclarativeViewRenderer } from './DeclarativeViewRenderer';

afterEach(cleanup);

it('clears a previous result and keeps request errors private without retrying the submitted action', async () => {
  const sdk = createPluginUiSdk('example.widget',{ getPrincipal:()=>null,navigate:vi.fn(),notify:vi.fn() });
  const fetch = vi.spyOn(sdk.routes,'fetch').mockResolvedValueOnce('previous result')
    .mockRejectedValueOnce(Error('private diagnostic'));
  render(<DeclarativeViewRenderer sdk={sdk} pluginId={sdk.pluginId} title="Example"
    spec={{action:{path:'/run',label:'Execute'}}}/>);
  fireEvent.click(screen.getByText('Execute'));
  await screen.findByText(/previous result/);
  fireEvent.click(screen.getByText('Execute'));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private diagnostic');
  expect(screen.queryByText(/previous result/)).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});
