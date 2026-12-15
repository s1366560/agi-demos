import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { task } from './fixtures';
import { Routines } from './Routines';
import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRoutineControl } from '@agistack/bot-contracts/generated/BotRoutineControl';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';

const routine: BotRoutine = {
  id: 'r', name: 'Week in review', version: 4, conversation_id: 'bot:host',
  report: true, enabled: false, objective: '', schedule: { kind: 'weekly', weekdays: [1], time: '09:00', time_zone: 'UTC' },
  next_run_at: null, exhausted: false, last_error: '',
};

function setup(items: BotRoutine[] = [], runs: BotRun[] = []) {
  const { sdk } = createTestUiSdk('agistack.bot');
  const inspect = vi.fn();
  const refresh = vi.fn();
  const writes: BotRoutine[] = [];
  const controls: BotRoutineControl[] = [];
  const tasks = [task({ routine_id: 'r', state: 'completed' })];
  const pages: string[] = [];
  vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path.startsWith('/runs?')) {
      pages.push(path);
      const before = new URL(path, 'http://localhost').searchParams.get('before');
      return runs.filter(row => !before || row.seq < Number(before)).slice(0, 20);
    }
    switch (path) {
      case '/routines': return items;
      case '/routines/save': {
        const saved = JSON.parse(String(init?.body));
        writes.push(saved);
        items = [{ ...saved, id: 'new', version: 1 }];
        return items[0];
      }
      case '/routines/control': {
        const command = JSON.parse(String(init?.body));
        controls.push(command);
        const enabled = command.action === 'resume';
        items = [{ ...items[0], enabled, version: items[0].version + 1, next_run_at: enabled ? Date.now() : null }];
        return items[0];
      }
      default: throw new Error('Unexpected path ' + path);
    }
  });
  render(<Routines sdk={sdk} conversation="bot:host" tasks={tasks} data={{revision:1,bots:[],rooms:[],messages:[],tasks}}
    inspect={inspect} refresh={refresh} />);
  return { writes, controls, inspect, refresh, tasks, pages };
}

describe('Personal Bot routines', () => {
  it('configures daily and weekly reports with automation off by default', async () => {
    const { writes, refresh } = setup();
    fireEvent.click(await screen.findByRole('button', {name: /Routines/}));
    const view = within(await screen.findByRole('dialog'));
    fireEvent.click(view.getByText('New report'));
    expect(view.getByLabelText('Enable on save')).not.toBeChecked();
    expect(view.getByLabelText('Frequency')).toHaveValue('daily');
    fireEvent.change(view.getByLabelText('Frequency'), { target: { value: 'weekly' } });
    fireEvent.click(view.getByRole('button', {name: 'Wed'}));
    fireEvent.change(view.getByLabelText('Time zone'), { target: { value: 'Asia/Shanghai' } });
    fireEvent.change(view.getByLabelText('Name'), { target: { value: 'Progress notes' } });
    fireEvent.click(view.getByText('Save'));
    await view.findByText('Progress notes');
    expect(writes).toMatchObject([{name:'Progress notes',report:true, enabled:false,conversation_id:'bot:host',
      schedule:{kind:'weekly', weekdays:[1,3],time_zone:'Asia/Shanghai'}}]);
    expect(refresh).toHaveBeenCalledOnce();
  });

  it('controls a versioned routine and opens its actual run, isolated by conversation', async () => {
    const { controls, inspect, tasks } = setup([routine, {...routine, conversation_id:'room:outside',id:'other',name:'Elsewhere'}]);
    fireEvent.click(await screen.findByRole('button',{name:/Routines/}));
    const view = within(await screen.findByRole('dialog'));
    fireEvent.click(await view.findByText('Resume'));
    expect(view.queryByText('Elsewhere')).toBeNull();
    await view.findByText('Pause');
    expect(controls).toEqual([{id:'r',version:4,action:'resume'}]);
    fireEvent.click(view.getByText('Run now'));
    await view.findByText('Resume');
    expect(controls[1]).toEqual({id:'r',version:5,action:'run'});
    fireEvent.click(view.getByText(/Run history/));
    await act(async () => { fireEvent.click(view.getByText('Completed')); });
    expect(inspect).toHaveBeenCalledWith(tasks[0]);
  });

  it('saves the exact calendar rule and requires explicit enablement', async () => {
    const { writes } = setup();
    fireEvent.click(await screen.findByRole('button', {name:/Routines/}));
    const view=within(await screen.findByRole('dialog'));
    fireEvent.click(view.getByText('New routine'));
    fireEvent.change(view.getByLabelText('Name'),{target:{value:'Monthly review'}});
    fireEvent.change(view.getByLabelText('Instructions'),{target:{value:'Review files'}});
    fireEvent.change(view.getByLabelText('Frequency'),{target:{value:'monthly'}});
    fireEvent.change(view.getByLabelText('Day of month'),{target:{value:'26'}});
    fireEvent.click(view.getByLabelText('Enable on save'));
    fireEvent.click(view.getByText('Save'));
    await view.findByText('Monthly review');
    expect(writes).toMatchObject([{report:false,enabled:true,schedule:{kind:'monthly',day:26}}]);
  });

  it('merges archived pages with live status and opens read-only details for older runs', async () => {
    const archived: BotRun[] = Array.from({length:21}, (_, index) => ({
      seq: 101 - index,
      task: task({task_id: index ? 'archived-' + index : 'task', routine_id: 'r', created_at: 101 - index,
        state: index === 20 ? 'cancelled' : 'failed', result: 'Archived report ' + index}),
    }));
    const { pages, inspect } = setup([routine], archived);
    fireEvent.click(await screen.findByRole('button', {name:/Routines/}));
    const view = within(await screen.findByRole('dialog'));
    const summary = await view.findByText(/Run history/);
    expect(pages).toEqual([]);
    fireEvent.click(summary);
    const next = await view.findByText('Older runs');
    expect(pages).toEqual(['/runs?routine_id=r']);
    expect(view.getAllByText('Failed')).toHaveLength(19);
    expect(view.getAllByText('Completed')).toHaveLength(1);
    fireEvent.click(next);
    fireEvent.click(await view.findByText('Cancelled'));
    expect(pages[1]).toBe('/runs?routine_id=r&before=82');
    expect(view.getByText('Archived report 20')).toBeVisible();
    expect(view.queryByText('Older runs')).toBeNull();
    expect(inspect).not.toHaveBeenCalled();
  });
});
