import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { task } from './fixtures';
import { TaskArchive } from './TaskArchive';

it('pages a read-only archive on demand and keeps other conversations and controls out', async () => {
  const { sdk } = createTestUiSdk('agistack.bot');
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

it('pages the explicit account scope, hiding live rows, duplicate summaries, control tasks and child runs', async () => {
  const {sdk} = createTestUiSdk('agistack.bot');
  const run = task({task_id:'archived',root_task_id:'archived',conversation_id:'room:away',state:'completed',objective:'Shipped'});
  const fetch = vi.spyOn(sdk.routes,'fetch').mockResolvedValue([
    {task:run,seq:15},
    {task:{...run,objective:'Stale'},seq:14},
    {task:task({task_id:'now',state:'completed',objective:'Live'}),seq:12},
    {task:{...run,task_id:'child',objective:'Child',parent_task_id:'archived'},seq:11},
    {task:task({control:true,state:'completed',objective:'Other control'}),seq:9},
  ]);
  render(<TaskArchive sdk={sdk} bots={[]} conversation="" live={[task({task_id:'now'})]} />);
  fireEvent.click(screen.getByRole('button',{name:'Task history'}));
  expect(await screen.findByText('Shipped')).toBeVisible();
  expect(screen.queryByText(/Stale|Live|Child|Other control/)).toBeNull();
  expect(fetch.mock.calls[0][0]).toBe('/history?kind=tasks&scope=all');
});

it('skips a full page of live summaries before displaying older tasks', async () => {
  const {sdk} = createTestUiSdk('agistack.bot');
  const live = Array.from({length:20},(_,i) => task({task_id:String(i),state:'completed',objective:'Live batch '+i}));
  const fetch = vi.spyOn(sdk.routes,'fetch').mockImplementation(async path =>
    path.endsWith('&before=11') ? [{task:task({task_id:'earlier',state:'completed',objective:'Older item'}),seq:9}]
      : live.map((row,i) => ({task:row,seq:30-i})));
  render(<TaskArchive sdk={sdk} bots={[]} conversation="" live={live}/>);
  fireEvent.click(screen.getByRole('button',{name:'Task history'}));
  expect(await screen.findByText('Older item')).toBeVisible();
  expect(screen.queryByText(/Live batch/)).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});
