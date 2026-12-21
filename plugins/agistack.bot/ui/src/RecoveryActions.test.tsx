import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { draftBot } from './client';
import { task } from './fixtures';
import { RecoveryActions } from './RecoveryActions';

import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

const host = { ...draftBot(), id: 'host', name: 'Host' };
const peer = { ...draftBot(), id: 'peer', name: 'Peer' };
function mount(fields: Partial<BotTask>, others: BotTask[] = []) {
  const current = task({ state: 'failed', revision: 9, ...fields });
  const control = vi.fn(async (_request: BotControl) => true);
  render(<RecoveryActions task={current} tasks={[current, ...others]} control={control}
    bots={[host, peer]} settings={vi.fn()} reply={vi.fn()} />);
  return { control };
}

describe('retry safety without fee prompts', () => {
  afterEach(() => { cleanup(); vi.restoreAllMocks(); });

  it('issues one retry directly when the Host identified no replay risk', async () => {
    const { control } = mount({ retry_requires_confirmation: false });
    const button = screen.getByRole('button', { name: 'Retry' });
    fireEvent.click(button);
    fireEvent.click(button);
    expect(screen.queryByRole('dialog')).toBeNull();
    await waitFor(() => expect(control).toHaveBeenCalledTimes(1));
    expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'retry', task_id: 'task', expected_revision: 9 }));
  });

  it.each([true, undefined])('confirms file and external effects when replay risk is %s', async flag => {
    const { control } = mount({ retry_requires_confirmation: flag });
    const button = screen.getByRole('button', { name: 'Retry' });
    fireEvent.click(button);
    expect(control).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');
    const warning = dialog.textContent ?? '';
    expect(warning).toMatch(/files|external/i);
    expect(warning).not.toMatch(/cost|charge|billed|payment|budget/i);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(control).not.toHaveBeenCalled();
    fireEvent.click(button);
    fireEvent.click(screen.getByRole('button', { name: 'Continue retry' }));
    await waitFor(() => expect(control).toHaveBeenCalledTimes(1));
  });

  it('requires confirmation before reissuing an external review to a named endpoint', () => {
    const { control } = mount({
      state: 'waiting_input', retry_requires_confirmation: true,
      pending_reviews: [{ review_id: 'one', target: 'acp:fixture', objective: 'Check changes' }],
    });
    fireEvent.click(screen.getByRole('button', { name: 'Request review again' }));
    const dialog = screen.getByRole('dialog');
    expect(dialog.textContent).toMatch(/acp:fixture.*Check changes/);
    expect(dialog.textContent).not.toMatch(/cost|charge|billed|payment|budget/i);
    expect(control).not.toHaveBeenCalled();
  });

  it('does not show a second confirmation for an internal review without external effects', async () => {
    const { control } = mount({
      state: 'waiting_input', retry_requires_confirmation: false,
      pending_reviews: [{ review_id: 'two', target: 'bot:peer', objective: 'Verify calculation' }],
    });
    fireEvent.click(screen.getByRole('button', { name: 'Request review again' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    await waitFor(() => expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'retry_review', review_id: 'two' })));
  });

  it('does not replay an unknown result even with a stale no-confirmation flag', () => {
    const { control } = mount({ state: 'unknown', retry_requires_confirmation: false });
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(control).not.toHaveBeenCalled();
  });
});
