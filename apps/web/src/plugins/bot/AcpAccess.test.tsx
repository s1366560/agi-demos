import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { ActionCard } from './ActionCard';
import { BotEditor } from './Editors';
import { Library } from './Library';
import { draftBot, useBotClient } from './client';
import { task } from './fixtures';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotEndpoint } from '@/generated/BotEndpoint';

const endpoint: BotEndpoint = {
  target:'acp:review', transport:'docker_stdio', workspace:'changes',
  allow_network:true, available:true, binding:'image-v1',
};
const initial = {
  ...draftBot(), id:'host', name:'Host', workspace:'notes',
  tools:['read','write'], targets:[endpoint.target], acp_grants:[endpoint],
};
function edit(bot: BotDefinition, advertised = endpoint, access = true) {
  const sdk = createPluginUiSdk('agistack.bot', {getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn()});
  const saved: BotDefinition[] = [];
  const catalog = {root:'/project', tools:['read','write'], targets:[advertised.target], endpoints:[advertised]};
  vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path === '/capabilities') return catalog;
    if (path === '/bots') {
      saved.push(JSON.parse(String(init?.body)));
      return bot;
    }
    if (path.startsWith('/events') || path === '/snapshot') return {revision:1, tasks:[], bots:[bot], messages:[], rooms:[]};
    throw new Error('Unexpected request ' + path);
  });
  function Form() {
    const client = useBotClient(sdk);
    return <BotEditor client={client} bots={[bot]} initial={bot} select={vi.fn()} close={vi.fn()} access={access} />;
  }
  render(<Form />);
  return { saved, catalog };
}

const workspace = () => screen.findByRole('combobox', {name:/Workspace access.*acp:review/});
const network = () => screen.getByRole('checkbox', {name:/Allow network.*acp:review/});
const collaborator = () => screen.findByRole('checkbox', {name:'acp:review'});
const next = () => fireEvent.click(screen.getByRole('button', {name:'Next'}));
const save = () => fireEvent.click(screen.getByRole('button', {name:'Save'}));

const changes = [
  {path:'docs/one', before:'old contents', content:'<img src=x>', status:'pending', version:'v1'},
  {path:'docs/two', before:null, content:'second file', status:'pending', version:null},
];
const pending = task({
  state:'waiting_approval', target:endpoint.target, approval_id:'approval-1', approval_text:'Proposed edit',
  parent_task_id:'root', changes,
});

describe('Docker ACP workspace permissions', () => {
  it('starts empty and offline, then saves a per-target grant independent of terminal networking', async () => {
    const {saved} = edit({...initial, targets:[], acp_grants:[]});
    fireEvent.click(await collaborator());
    expect(await workspace()).toHaveValue('none');
    expect(network()).not.toBeChecked();
    fireEvent.change(await workspace(), {target:{value:'changes'}});
    fireEvent.click(network());
    save();
    await waitFor(() => expect(saved[0]).toMatchObject({
      allow_network:false, acp_grants:[{target:endpoint.target, workspace:'changes', binding:'image-v1', allow_network:true}],
    }));
  });

  it('removes a grant with the target and allows revocation when offline', async () => {
    const {saved} = edit(initial, {...endpoint,available:false});
    fireEvent.click(await collaborator());
    save();
    await waitFor(() => expect(saved[0]).toMatchObject({targets:[], acp_grants:[]}));
  });

  it('blocks silent rebinding and resets both grants on explicit reauthorization', async () => {
    const {saved} = edit(initial, {...endpoint, binding:'image-v2'});
    expect(await screen.findByRole('alert')).toHaveTextContent(/Endpoint changed/);
    expect(screen.getByRole('button', {name:'Save'})).toBeDisabled();
    fireEvent.click(screen.getByRole('button', {name:/Reauthorize/}));
    expect(await workspace()).toHaveValue('none');
    expect(network()).not.toBeChecked();
    save();
    await waitFor(() => expect(saved[0]?.acp_grants?.[0]).toMatchObject({
      workspace:'none', binding:'image-v2', allow_network:false,
    }));
  });

  it('rechecks the operator binding before save and never applies stale grants', async () => {
    const {saved, catalog} = edit(initial);
    await workspace();
    catalog.endpoints = [{...endpoint, binding:'image-after-edit'}];
    save();
    expect(await screen.findByRole('alert')).toHaveTextContent(/Endpoint changed/);
    expect(saved).toHaveLength(0);
  });

  it('resolves a stale binding separately from the permissions step without losing draft changes', async () => {
    const {saved} = edit(initial, {...endpoint, binding:'image-v2'}, false);
    fireEvent.change(screen.getByLabelText('Bot name'), {target:{value:'New name'}});
    next();
    expect(screen.queryByRole('checkbox')).toBeNull();
    next();
    fireEvent.click(await screen.findByText('Manage connections'));
    fireEvent.click(screen.getByText('Reauthorize'));
    fireEvent.click(screen.getByText('Back to review'));
    save();
    await waitFor(() => expect(saved[0]).toMatchObject({
      name:'New name', acp_grants:[{binding:'image-v2', workspace:'none', allow_network:false}],
    }));
  });

  it('respects stricter operator limits even when the Bot has write access', async () => {
    edit({...initial, targets:[], acp_grants:[]}, {...endpoint, workspace:'read', allow_network:false});
    fireEvent.click(await collaborator());
    expect(await workspace()).toHaveValue('none');
    expect(screen.getByRole('option', {name:/Propose changes/})).toBeDisabled();
    expect(screen.getByRole('option', {name:/Read-only/})).toBeEnabled();
    expect(network()).toBeDisabled();
  });

  it('never copies Docker access grants to a duplicate', async () => {
    const {saved} = edit({...initial, approval_mode:'auto'}, endpoint, false);
    fireEvent.click(screen.getByRole('button', {name:'Duplicate'}));
    next();
    next();
    fireEvent.click(screen.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({targets:[], acp_grants:[], approval_mode:'ask_before_action', workspace:''}));
  });
});

describe('Isolated file proposals', () => {
  it('presents only the pending file as text and binds the decision to that approval', async () => {
    const control = vi.fn().mockResolvedValue(true);
    render(<ActionCard control={control} bots={[]} task={pending} />);
    expect(await screen.findByText('old contents')).toBeVisible();
    expect(screen.getByText('<img src=x>')).toBeVisible();
    expect(screen.queryByRole('img')).toBeNull();
    expect(screen.queryByText('second file')).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:/Approve once/}));
    await waitFor(() => expect(control).toHaveBeenCalledWith(expect.objectContaining({action:'approve', approval_id:'approval-1'})));
  });

  it('opens file changes independently of coordinator deliveries and keeps other conversations out', async () => {
    const sdk = createPluginUiSdk('agistack.bot', {getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn()});
    vi.spyOn(sdk.routes,'fetch').mockResolvedValue([]);
    const tasks = [pending, {...pending, task_id:'different', conversation_id:'bot:private', objective:'Confidential'}];
    render(<Library sdk={sdk} tasks={tasks} conversation="bot:host"
      data={{revision:1, bots:[initial], messages:[], tasks, rooms:[]}} inspect={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button',{name:/File changes.*Review/}));
    expect(screen.queryByText('second file')).toBeNull();
    fireEvent.click(await screen.findByText('docs/two'));
    expect(await screen.findByText('second file')).toBeVisible();
    expect(screen.queryByText(/Confidential/)).toBeNull();
  });
});
