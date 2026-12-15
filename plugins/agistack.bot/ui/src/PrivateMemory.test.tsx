import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { PrivateMemory } from './PrivateMemory';
import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryControl } from '@agistack/bot-contracts/generated/BotMemoryControl';
import type { BotMemoryReceipt } from '@agistack/bot-contracts/generated/BotMemoryReceipt';

const proposal: BotMemory = {
  id: 'proposal', text: 'Use short summaries', version: 3, state: 'pending', conversation_id: 'bot:one',
  source: 'proposal', task_id: 'task-a', updated_at: 10000,
};

describe('private memory', () => {
  it('reads only on demand and sends an exact revision for confirmation and removal', async () => {
    const memories = vi.fn().mockResolvedValueOnce([proposal, {...proposal, conversation_id:'bot:two',text:'hidden'}])
      .mockResolvedValueOnce([{...proposal, state:'saved', version:4}]).mockResolvedValue([]);
    const controlMemory = vi.fn(async (cmd: BotMemoryControl): Promise<BotMemoryReceipt> => ({
      id:cmd.id, version:cmd.version + 1, status:cmd.action === 'delete' ? 'deleted' : 'saved',
    }));
    render(<PrivateMemory bot="one" client={{memories,controlMemory}} />);
    expect(memories).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText('Manage chat memories'));
    await screen.findByText('Use short summaries');
    expect(screen.queryByText('hidden')).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'Remember'}));
    await screen.findByText('Saved');
    expect(controlMemory).toHaveBeenCalledWith({bot_id:'one',id:'proposal',version:3,action:'confirm'});
    fireEvent.click(await screen.findByRole('button',{name:'Remove'}));
    expect(controlMemory).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText('Confirm removal'));
    expect(controlMemory).toHaveBeenLastCalledWith({bot_id:'one',id:'proposal',version:4,action:'delete'});
    // The previous rows are hidden before the refresh effect runs.
    await waitFor(() => expect(memories).toHaveBeenCalledTimes(3));
    await waitFor(() => expect(screen.queryByText('Checking memories…')).toBeNull());
    expect(screen.queryByText('Use short summaries')).toBeNull();
  });

  it('checks the latest version after a lost acknowledgement without resubmitting', async () => {
    const memories = vi.fn().mockResolvedValueOnce([proposal])
      .mockResolvedValueOnce([{...proposal, state:'saved',version:4}]);
    const controlMemory = vi.fn().mockRejectedValue({status:409});
    render(<PrivateMemory bot="one" client={{memories,controlMemory}} receipt={{id:proposal.id,version:3,status:'pending'}} />);
    fireEvent.click(screen.getByText('Memory suggested this turn'));
    fireEvent.click(await screen.findByRole('button',{name:'Remember'}));
    await screen.findByRole('alert');
    await screen.findByText('Edit');
    expect(controlMemory).toHaveBeenCalledTimes(1);
    expect(memories).toHaveBeenCalledTimes(2);
  });
});
