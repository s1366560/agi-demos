import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { task } from './fixtures';
import { TaskArchive } from './TaskArchive';

it('pages a read-only archive on demand and keeps other conversations and controls out', async () => {
  const sdk = createPluginUiSdk('agistack.bot', {getPrincipal:() => null,navigate:vi.fn(),notify:vi.fn()});
  const fetch = vi.spyOn(sdk.routes,'fetch').mockImplementation(async path => {
    if (path.endsWith('&before=11')) return [
      {task:task({control:true,state:'completed',objective:'Other control'}),seq:7},
      {task:task({conversation_id:'room:away',state:'completed',objective:'Different room'}),seq:5},
      {task:task({state:'failed',objective:'Previous request'}),seq:2},
    ];
    return Array.from({length:20},(_,i) => ({
      task:task({task_id:String(i),state:'completed',objective:'Closed batch '+i}),seq:30-i,
    }));
  });
  render(<TaskArchive sdk={sdk} conversation="bot:host" bots={[]}/>);
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button',{name:'Task history'}));
  await screen.findByText('Closed batch 1');
  fireEvent.click(screen.getByRole('button',{name:'Older tasks'}));
  await screen.findByText('Previous request');
  expect(screen.queryByText('Other control')).toBeNull();
  expect(screen.queryByText('Different room')).toBeNull();
  expect(screen.queryByText('Closed batch 1')).toBeNull();
  expect(screen.queryByRole('button',{name:'Retry'})).toBeNull();
  await waitFor(() => expect(fetch.mock.calls[1][0]).toBe('/history?kind=tasks&conversation_id=bot%3Ahost&before=11'));
  fireEvent.click(screen.getByRole('button',{name:'Latest tasks'}));
  await screen.findByText('Closed batch 1');
});
