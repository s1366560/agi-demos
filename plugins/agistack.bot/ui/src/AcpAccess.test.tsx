import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { updateAccess } from './AcpAccess';
import { ActionCard } from './ActionCard';
import { BotEditor } from './Editors';
import { Library } from './Library';
import { draftBot, useBotClient } from './client';
import { task } from './fixtures';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEndpoint } from '@agistack/bot-contracts/generated/BotEndpoint';

const endpoint: BotEndpoint = {
  target:'acp:review', transport:'docker_stdio', workspace:'changes',
  allow_network:true, available:true, binding:'image-v1',
};
const initial = {
  ...draftBot(), autonomous:false, id:'host', name:'Host', workspace:'notes',
  tools:['read','write'], targets:[endpoint.target], acp_grants:[endpoint],
};
function edit(bot: BotDefinition, advertised = endpoint, access = true, opening?: Promise<BotEndpoint>) {
  const { sdk } = createTestUiSdk('agistack.bot');
  const saved: BotDefinition[] = [];
  const catalog = {root:'/project', tools:['read','write'], targets:[advertised.target], endpoints:[advertised]};
  let reads = 0;
  vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path === '/capabilities' && ++reads === 1 && opening) return {...catalog, endpoints:[await opening]};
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
    return <BotEditor client={client} bots={[bot]} initial={bot} select={vi.fn()} close={vi.fn()} initialSection={access ? 'connections' : 'general'} />;
  }
  render(<Form />);
  return { saved, catalog };
}

const workspace = () => screen.findByRole('combobox', {name:/Workspace access.*acp:review/});
const network = () => screen.getByRole('checkbox', {name:/Allow network.*acp:review/});
const collaborator = () => screen.findByRole('checkbox', {name:'acp:review'});
function save() {
  fireEvent.click(screen.getByRole('button', {name:'Save'}));
  const confirm = screen.queryByRole('button', {name:'Confirm and save'});
  if (confirm) fireEvent.click(confirm);
}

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

  it('keeps the newer authorization check when the opening request finishes late', async () => {
    let finish!: (previous: BotEndpoint) => void;
    const opening = new Promise<BotEndpoint>(resolve => {finish = resolve;});
    const {saved} = edit(initial, {...endpoint, binding:'image-v2'}, false, opening);
    save();
    expect(await screen.findByRole('alert')).toHaveTextContent(/Endpoint changed/);
    await act(async () => finish(endpoint));
    expect(screen.getByRole('button', {name:'Save'})).toBeDisabled();
    expect(screen.getByRole('button', {name:'Reauthorize'})).toBeVisible();
    expect(saved).toHaveLength(0);
  });

  it('resolves a stale binding separately from the permissions step without losing draft changes', async () => {
    const {saved} = edit(initial, {...endpoint, binding:'image-v2'}, false);
    fireEvent.change(screen.getByLabelText('Bot name'), {target:{value:'New name'}});
    fireEvent.click(screen.getByText('Workspace & permissions'));
    expect(screen.getByRole('checkbox',{name:'Autonomous mode'})).not.toBeChecked();
    expect(screen.queryByRole('checkbox',{name:endpoint.target})).toBeNull();
    fireEvent.click(await screen.findByText('Manage connections'));
    fireEvent.click(screen.getByText('Reauthorize'));
    save();
    await waitFor(() => expect(saved[0]).toMatchObject({
      name:'New name', acp_grants:[{binding:'image-v2', workspace:'none', allow_network:false}],
    }));
  });

  it('preserves a new file grant when another connection changes before the explicit mode is saved', () => {
    const next = updateAccess({...initial, tools:[]}, {tools:['mcp__notes__list']});
    expect(next.acp_grants?.[0].workspace).toBe('changes');
    expect(updateAccess(next,{approval_mode:'read_only'}).acp_grants?.[0].workspace).toBe('none');
    expect(updateAccess({...initial, approval_mode:undefined}, {tools:['read']}).acp_grants?.[0].workspace).toBe('none');
  });

  it('respects stricter operator limits even when the Bot has write access', async () => {
    edit({...initial, targets:[], acp_grants:[]}, {...endpoint, workspace:'read', allow_network:false});
    fireEvent.click(await collaborator());
    expect(await workspace()).toHaveValue('none');
    expect(screen.getByRole('option', {name:/Propose changes/})).toBeDisabled();
    expect(screen.getByRole('option', {name:/Read-only/})).toBeEnabled();
    expect(network()).toBeDisabled();
  });

  it('starts a duplicate in autonomous mode without the original memory, project or explicit grants', async () => {
    const {saved} = edit({...initial, approval_mode:'auto', memory:'private', allow_network:true, allow_public_links:true,
      tools:['write','bash','mcp__notes__create'], preapproved:['bash','mcp__notes__create'],
      targets:[endpoint.target,'agent:private','bot:peer'],role:'Reviewer',skills:['Read reports']}, endpoint, false);
    fireEvent.click(screen.getByRole('button', {name:'Duplicate'}));
    expect(screen.getByRole('checkbox',{name:'Autonomous mode'})).toBeChecked();
    fireEvent.click(screen.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({...draftBot(),name:'Host copy',role:'Reviewer',
      skills:['Read reports'],autonomous:true,acp_grants:[]}));
  });

  it('lets a user opt out of autonomous execution on a copy of unsaved edits', async () => {
    const {saved} = edit(initial, endpoint, false);
    fireEvent.change(screen.getByLabelText('Bot name'), {target:{value:'Edited'}});
    fireEvent.click(screen.getByRole('button', {name:'Duplicate'}));
    expect(screen.getByText(/autonomous mode by default/)).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'Create copy'}));
    const mode = screen.getByRole('checkbox',{name:'Autonomous mode'});
    expect(mode).toBeChecked();
    fireEvent.click(mode);
    fireEvent.click(screen.getByRole('button',{name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({name:'Edited copy',id:'',autonomous:false,
      targets:[],workspace:'',tools:[],acp_grants:[]}));
    expect(saved).toHaveLength(1);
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
    const { sdk } = createTestUiSdk('agistack.bot');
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
