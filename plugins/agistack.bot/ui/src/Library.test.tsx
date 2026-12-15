import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { draftBot } from './client';
import { task, message } from './fixtures';
import { Library } from './Library';

import type { BotMaterial } from '@agistack/bot-contracts/generated/BotMaterial';
import type { BotMaterialInput } from '@agistack/bot-contracts/generated/BotMaterialInput';

const link: BotMaterial = {
  id: 'ref', version: 2, conversation_id: 'bot:host', kind: 'link', title: 'Reference',
  source: 'https://example.org/paper', content: '', excerpt: 'Short excerpt', digest: 'test-digest',
  seq: 50, created_at: Date.now(),
};

function setup(rows: BotMaterial[], allow = true, key = 'bot:host') {
  const { sdk } = createTestUiSdk('agistack.bot');
  const inspect = vi.fn();
  const bot = { ...draftBot(), id: 'host', name: 'Host', allow_public_links: allow };
  const tasks = [
    task({ conversation_id:key, state: 'completed', result: 'Reviewed' }),
    task({ conversation_id:key, task_id: 'sub', parent_task_id:'task', state:'completed', result:'Internal answer', objective:'Delegated review' }),
    task({ conversation_id:key, task_id: 'status', control: true, state: 'completed', objective: 'Progress?', result: 'Already done' }),
  ];
  const writes: BotMaterialInput[] = [];
  const fetch = vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    const url = new URL(path, 'https://test.local');
    const params = url.searchParams;
    if (url.pathname === '/materials/save') {
      const input = JSON.parse(String(init?.body)) as BotMaterialInput;
      writes.push(input);
      const next = input.refresh_id
        ? {...link, version: 3, seq: 51, content: 'Updated content'}
        : {...link, ...input, id:'new', version:1, seq:52};
      return next;
    }
    if (params.get('conversation_id') !== key) throw new Error('Wrong channel');
    if (url.pathname === '/deliveries') return [
      {...message, conversation_id:key, payload:{...message.payload, deliverables:['Reviewed']}},
      {...message, conversation_id:key, message_id:'steer', task_id:'status', payload:{...message.payload,text:'Already done'}},
    ];
    if (url.pathname === '/materials') return params.get('before') === '31'
      ? [{ ...link, title: 'Older file', kind:'file', seq: 30, id:'older' }] : rows;
    if (url.pathname === '/material' && params.get('id') === 'ref') {
      const version = Number(params.get('version'));
      return { ...link, version, content: version === 1 ? 'First version' : '<img src="https://example.org/photo.png">' };
    }
    throw new Error('Unexpected path ' + path);
  });
  render(<Library sdk={sdk} conversation={key} data={{ revision: 1, bots: [bot], rooms: [], tasks, messages: [] }}
    tasks={tasks} inspect={inspect} />);
  return { fetch, writes, inspect };
}

describe('Personal Bot library', () => {
  it('merges deliveries by task and does not expose control messages as documents', async () => {
    const { fetch } = setup([], false, 'room:board');
    expect(await screen.findAllByText('Review')).toHaveLength(1);
    expect(screen.queryByText('Progress?')).toBeNull();
    expect(screen.queryByText('Delegated review')).toBeNull();
    expect(screen.queryByText('Already done')).toBeNull();
    expect(screen.queryByRole('button', {name:'Add material'})).toBeNull();
    expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/deliveries?conversation_id=room%3Aboard']);
  });

  it('reads scoped reference versions safely and only refreshes manually', async () => {
    const {writes} = setup([link]);
    fireEvent.click(await screen.findByText('Reference'));
    const view = within(await screen.findByRole('dialog'));
    expect(await view.findByText(/<img src=/)).toBeVisible();
    expect(view.queryByRole('img')).toBeNull();
    fireEvent.click(view.getByRole('button', {name:'Previous version'}));
    await view.findByText('First version');
    expect(writes).toEqual([]);
    fireEvent.click(view.getByRole('button', {name:'Next version'}));
    await view.findByText(/<img src=/);
    fireEvent.click(view.getByRole('button', {name:'Refresh link'}));
    await view.findByText('Updated content');
    expect(writes).toMatchObject([{refresh_id: 'ref', conversation_id:'bot:host'}]);
  });

  it('requires separate public link access and rejects binary uploads', async () => {
    const {writes} = setup([], false);
    fireEvent.click(await screen.findByRole('button', {name:'Add material'}));
    const view = within(await screen.findByRole('dialog'));
    fireEvent.click(view.getByRole('button', {name:'Public link'}));
    expect(view.getByText(/Enable public links/)).toBeVisible();
    expect(view.getByRole('button', {name:'Save'})).toBeDisabled();
    fireEvent.click(view.getByRole('button', {name:'File'}));
    fireEvent.change(view.getByLabelText('Choose file'), {target: { files:[new File(['a\0b'],'raw.txt')] }});
    expect(await view.findByRole('alert')).toHaveTextContent(/UTF-8/);
    expect(writes).toEqual([]);
    fireEvent.change(view.getByLabelText('Choose file'), {target: {files:[new File(['Task notes'],'notes.md')]}});
    await waitFor(() => expect(view.getByRole('button',{name:'Save'})).toBeEnabled());
    fireEvent.click(view.getByRole('button',{name:'Save'}));
    await waitFor(() => expect(writes).toMatchObject([{kind:'file', title:'notes.md', content:'Task notes', conversation_id:'bot:host'}]));
  });

  it('uses the oldest returned sequence to fetch another page and searches all loaded titles', async () => {
    setup(Array.from({length:20},(_,i) => ({ ...link, id:'item-'+i, seq:50-i, title:'Recent '+i })));
    fireEvent.click(await screen.findByRole('button',{name:'More materials'}));
    await screen.findByText('Older file');
    fireEvent.change(screen.getByRole('searchbox'), {target:{value:'older'}});
    expect(screen.queryByText('Recent 1')).toBeNull();
    expect(screen.getByText('Older file')).toBeVisible();
  });

  it('rejects credentialed endpoints and custom ports, saving only the user-confirmed HTTPS source', async () => {
    const {writes} = setup([]);
    fireEvent.click(await screen.findByRole('button',{name:'Add material'}));
    const view = within(await screen.findByRole('dialog'));
    fireEvent.click(view.getByRole('button',{name:'Public link'}));
    const source = view.getByLabelText('Public HTTPS URL');
    const save = view.getByRole('button',{name:'Save'});
    for (const invalid of ['http://example.org','https://denied@example.org','https://example.org:8080','https://127.0.0.1']) {
      fireEvent.change(source,{target:{value:invalid}});
      expect(save).toBeDisabled();
    }
    expect(writes).toEqual([]);
    fireEvent.change(source,{target:{value:'https://example.org/topic'}});
    fireEvent.click(save);
    await waitFor(() => expect(writes).toMatchObject([{ source:'https://example.org/topic', kind:'link', conversation_id:'bot:host' }]));
  });
});
