import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { BotEditor } from './Editors';
import { draftBot, useBotClient } from './client';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

const initial = { ...draftBot(), id:'a', version:3, name:'Example', targets:['agent:planner'] };

function open(error?: number, remote: Partial<BotDefinition> = {}, capabilityError?: number) {
  const { sdk } = createTestUiSdk('agistack.bot');
  const close = vi.fn();
  const saved: BotDefinition[] = [];
  const latest = { ...initial, version:4, name:'On server', targets:[], greeting:'Hello', ...remote };
  vi.spyOn(sdk.routes,'fetch').mockImplementation(async (path, init) => {
    if (path === '/capabilities') {
      if (capabilityError) throw {status:capabilityError};
      return {tools:[], targets:['agent:planner'], root:'.'};
    }
    if (path === '/bots') {
      const bot: BotDefinition = JSON.parse(String(init?.body));
      saved.push(bot);
      if (saved.length === 1 && error) throw { status:error };
      return bot;
    }
    if (path === '/snapshot' || path.startsWith('/events')) {
      return { revision:saved.length + 1, tasks:[], bots:[saved.length ? latest : initial], messages:[], rooms:[] };
    }
    throw new Error('Unexpected route ' + path);
  });
  function Form() {
    const client = useBotClient(sdk);
    return <BotEditor client={client} bots={[initial]} initial={initial} select={vi.fn()} close={close}/>;
  }
  render(<Form/>);
  fireEvent.change(screen.getByLabelText('Bot name'), {target:{value:'Local'}});
  return { close, saved };
}

function click(name:string) {
  fireEvent.click(screen.getByRole('button',{name}));
}

describe('Bot settings', () => {
  it('closes the editor on loss of access while reading capabilities', async () => {
    const { close, saved } = open(undefined, {}, 403);
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(saved).toHaveLength(0);
  });

  it('confirms only changed grants after editing several groups and saves one definition', async () => {
    const { saved } = open();
    expect(screen.queryByText('Next')).toBeNull();
    click('Model & context');
    fireEvent.change(screen.getByLabelText('Context window (tokens)'), {target:{value:'12000'}});
    click('Skills & memory');
    fireEvent.change(screen.getByLabelText('Long-term memory'), {target:{value:'My note'}});
    click('Connections & collaboration');
    fireEvent.click(await screen.findByLabelText('agent:planner'));
    click('Save');
    expect(saved).toHaveLength(0);
    expect(screen.getByText(/agent:planner/)).toBeVisible();
    expect(screen.queryByText('My note')).toBeNull();
    click('Back to editing');
    click('Save');
    click('Confirm and save');
    await waitFor(() => expect(saved).toHaveLength(1));
    expect(saved[0]).toMatchObject({name:'Local', memory:'My note', context_tokens:12000, targets:[], version:3});
  });

  it('keeps unsaved edits through Escape and discards only after confirmation', async () => {
    const { close, saved } = open();
    fireEvent(screen.getByRole('dialog'), new Event('cancel', {cancelable:true}));
    expect(close).not.toHaveBeenCalled();
    click('Back to editing');
    expect(screen.getByLabelText('Bot name')).toHaveValue('Local');
    click('Cancel');
    click('Discard changes');
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(saved).toHaveLength(0);
  });

  it('checks the latest version after a conflict and saves the reviewed merge without restoring revoked access', async () => {
    const { saved } = open(409);
    click('Save');
    fireEvent.click(await screen.findByText('Review my changes on latest'));
    expect(screen.getByLabelText('Bot name')).toHaveValue('Local');
    expect(screen.getByLabelText('Greeting')).toHaveValue('Hello');
    expect(saved).toHaveLength(1);
    click('Save');
    await waitFor(() => expect(saved).toHaveLength(2));
    expect(saved[1]).toMatchObject({version:4, name:'Local', greeting:'Hello', targets:[]});
  });

  it('never repeats an unconfirmed write and allows replacing the draft with the verified definition', async () => {
    const { saved } = open(503);
    click('Save');
    fireEvent.click(await screen.findByText('Load latest'));
    expect(screen.getByLabelText('Bot name')).toHaveValue('On server');
    expect(saved).toHaveLength(1);
  });

  it('preserves a concurrent model change when merging edits to reasoning only', async () => {
    const { saved } = open(409, {provider:'server', model:'new-model'});
    click('Model & context');
    fireEvent.change(screen.getByLabelText('Reasoning effort'), {target:{value:'high'}});
    click('Save');
    fireEvent.click(await screen.findByText('Review my changes on latest'));
    click('Save');
    await waitFor(() => expect(saved).toHaveLength(2));
    expect(saved[1]).toMatchObject({version:4, provider:'server', model:'new-model', reasoning:'high'});
  });

  it('clears pending skill text when replacing the entire draft with the latest version', async () => {
    const { saved } = open(409);
    click('Save');
    const reload = await screen.findByText('Load latest');
    click('Skills & memory');
    fireEvent.change(screen.getByLabelText('Skill instructions'), {target:{value:'Draft only'}});
    fireEvent.click(reload);
    expect(screen.getByLabelText('Skill instructions')).toHaveValue('');
    expect(screen.getByRole('button', {name:'Save'})).toBeEnabled();
    expect(saved).toHaveLength(1);
  });
});
