import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { FolderPicker } from './WorkspaceFolder';
import { BotEditor } from './Editors';
import { draftBot, useBotClient } from './client';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEndpoint } from '@agistack/bot-contracts/generated/BotEndpoint';
import type { BotFolder } from '@agistack/bot-contracts/generated/BotFolder';

const reads = ['read', 'list', 'glob', 'grep'];
const actions = ['write', 'edit', 'patch', 'bash'];
const workspaceTools = [...reads, ...actions];
const mcp = 'mcp__notes__search';
const endpoint: BotEndpoint = {target:'acp:test', transport:'docker_stdio', workspace:'changes', allow_network:true, binding:'image'};
const automatic: BotDefinition = {
  ...draftBot(), autonomous:false, id:'example', name:'Example', approval_mode:'auto', workspace:'notes',
  tools:[...workspaceTools, mcp], preapproved:[...actions, mcp],
  allow_network:true, targets:[endpoint.target], acp_grants:[endpoint],
};

function edit(initial: BotDefinition, access = false, system?: {
  root?: string;
  folder: (query: string) => BotFolder | Promise<BotFolder>;
}, pickWorkspace?: () => Promise<string | null>) {
  const { sdk } = createTestUiSdk('agistack.bot');
  const saved: BotDefinition[] = [];
  const requests: string[] = [];
  vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path === '/capabilities') return {root:system?.root ?? '/project', system_folders:!!system,
      tools:[...workspaceTools,mcp], targets:[endpoint.target], endpoints:[endpoint]};
    if (path.startsWith('/directories?system=1&') && system) return system.folder(path);
    if (path.startsWith('/directories?')) return ['notes'];
    if (path.startsWith('/bots')) {
      saved.push(JSON.parse(String(init?.body)));
      requests.push(path);
      return initial;
    }
    if (path.startsWith('/events') || path === '/snapshot') return {revision:1, tasks:[], bots:[initial], messages:[], rooms:[]};
    throw new Error('Unexpected request ' + path);
  });
  function Form() {
    const client = useBotClient(sdk);
    return <BotEditor client={client} bots={[initial]} initial={initial} select={vi.fn()} close={vi.fn()} initialSection={access ? 'connections' : 'permissions'} />;
  }
  render(<FolderPicker.Provider value={pickWorkspace}><Form /></FolderPicker.Provider>);
  async function save() {
    fireEvent.click(screen.getByRole('button', {name:'Save'}));
    const confirm = screen.queryByRole('button', {name:'Confirm and save'});
    if (confirm) fireEvent.click(confirm);
    await waitFor(() => expect(saved).toHaveLength(1));
    return saved[0];
  }
  return { save, requests };
}

async function chooseRoot() {
  await startPicker();
  await screen.findByText('notes');
  fireEvent.click(screen.getByText('Use this folder'));
}

async function startPicker() {
  await waitFor(() => expect(screen.getByText('Choose folder')).toBeEnabled());
  await act(async () => { fireEvent.click(screen.getByText('Choose folder')); });
}

describe('Bot workspace permissions', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('saves the native pick as resolved by the host, including outside the startup folder', async () => {
    const pickWorkspace = vi.fn().mockResolvedValue('/tmp/Research & QA ');
    const path = '/private/tmp/Research & QA ';
    const folder = vi.fn(() => ({path, parent:null, directories:[]}));
    const {save} = edit(automatic, false, {folder}, pickWorkspace);
    await startPicker();
    await waitFor(() => expect(screen.getByLabelText('Workspace')).toHaveAttribute('title', path));
    expect(pickWorkspace).toHaveBeenCalledOnce();
    expect(folder).toHaveBeenCalledWith('/directories?system=1&resolve=1&path=%2Ftmp%2FResearch%20%26%20QA%20');
    expect(await save()).toMatchObject({workspace:path,approval_mode:'ask_before_action',
      allow_network:false, preapproved:[mcp], acp_grants:[{workspace:'none'}]});
    expect(screen.getByText(path.trim())).toBeVisible();
  });

  it('preserves the old grant when a native pick is cancelled or denied even if startup is unavailable', async () => {
    const pickWorkspace = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce('/denied');
    const folder = vi.fn().mockRejectedValue(new Error('access denied'));
    const {save} = edit({...automatic, workspace:'/existing'}, false, {root:'', folder}, pickWorkspace);
    await startPicker();
    await waitFor(() => expect(screen.getByText('Choose folder')).toBeEnabled());
    expect(folder).not.toHaveBeenCalled();
    expect(screen.queryByRole('alert')).toBeNull();
    await startPicker();
    await screen.findByRole('alert');
    expect(await save()).toMatchObject({workspace:'/existing', approval_mode:'auto', allow_network:true});
  });

  it('does not use the native picker when only the configured root is allowed', async () => {
    const pickWorkspace = vi.fn();
    edit(automatic, false, undefined, pickWorkspace);
    await chooseRoot();
    expect(pickWorkspace).not.toHaveBeenCalled();
    expect(screen.queryByLabelText('Folder path')).toBeNull();
  });

  it('browses beyond startup and never applies a stale path after typing another address', async () => {
    let delayed!: (folder: BotFolder) => void;
    const pending = new Promise<BotFolder>(resolve => { delayed = resolve; });
    const {save} = edit(automatic, false, {folder: query => {
      switch (query) {
        case '/directories?system=1&path=.': return {path:'.', parent:'/parent',directories:['notes']};
        case '/directories?system=1&path=%2Fparent': return {path:'/parent', parent:null,directories:['/parent/sibling']};
        case '/directories?system=1&path=%2Fparent%2Fsibling': return pending;
        case '/directories?system=1&path=%2Fdata': return {path:'/actual/data',parent:'/actual',directories:[]};
        default: throw new Error('Unexpected folder');
      }
    }});
    await startPicker();
    await screen.findByText('notes');
    fireEvent.click(screen.getByLabelText('Parent directory'));
    fireEvent.click(await screen.findByText('sibling'));
    const input = screen.getByLabelText('Folder path');
    fireEvent.change(input, {target:{value:'/data'}});
    expect(screen.getByText('Use this folder')).toBeDisabled();
    fireEvent.keyDown(input, {key:'Enter'});
    await waitFor(() => expect(screen.getByText('Use this folder')).toBeEnabled());
    await act(async () => delayed({path:'/parent/sibling', parent:'/parent', directories:[]}));
    fireEvent.click(screen.getByText('Use this folder'));
    expect(await save()).toMatchObject({workspace:'/actual/data', approval_mode:'ask_before_action'});
  });

  it.each([
    {tools:[...reads].reverse(), preapproved:[], mode:'Read only'},
    {tools:workspaceTools, preapproved:[], mode:'Ask before action'},
    {tools:workspaceTools, preapproved:actions, mode:'Automatic'},
  ])('recognizes legacy $mode without altering the grants', async ({tools, preapproved, mode}) => {
    const original = {...automatic, approval_mode:undefined, tools:[...tools,mcp], preapproved:[...preapproved,mcp], allow_network:false, acp_grants:[]};
    const { save } = edit(original);
    expect(screen.getByLabelText(mode)).toBeChecked();
    const saved = await save();
    expect(saved.approval_mode).toBeUndefined();
    expect(saved.tools).toEqual(original.tools);
    expect(saved.preapproved).toEqual(original.preapproved);
  });

  it('does not replace custom grants when only the name changes', async () => {
    const { save } = edit({...automatic, approval_mode:undefined, tools:['read','write'], preapproved:['write']});
    expect(screen.getByText('Keep existing settings')).toBeVisible();
    expect(screen.getAllByRole('radio').every(el => !el.matches(':checked'))).toBe(true);
    fireEvent.click(screen.getByText('Basic info'));
    fireEvent.change(screen.getByLabelText('Bot name'), {target:{value:'Renamed'}});
    const saved = await save();
    expect(saved.approval_mode).toBeUndefined();
    expect(saved).toMatchObject({name:'Renamed',tools:['read','write'],preapproved:['write']});
  });

  it('resets local and copied workspace access on folder change while retaining independent grants', async () => {
    const {save, requests} = edit(automatic);
    await chooseRoot();
    expect(screen.getByLabelText('Ask before action')).toBeChecked();
    expect(await save()).toMatchObject({workspace:'.',approval_mode:'ask_before_action', preapproved:[mcp],
      allow_network:false, acp_grants:[{workspace:'none',allow_network:true}]});
    expect(requests).toEqual(['/bots']);
  });

  it('requires a new automatic selection after a workspace change', async () => {
    const {save, requests} = edit(automatic);
    await chooseRoot();
    fireEvent.click(screen.getByLabelText('Automatic'));
    expect(await save()).toMatchObject({workspace:'.', approval_mode:'auto'});
    expect(requests).toEqual(['/bots?confirm_auto=true']);
  });

  it('retains read-only mode when switching to another folder', async () => {
    const {save} = edit({...automatic, approval_mode:'read_only', tools:reads, preapproved:[], acp_grants:[]});
    await chooseRoot();
    expect(await save()).toMatchObject({workspace:'.', approval_mode:'read_only'});
  });

  it('clears local and snapshot capabilities when detaching a folder', async () => {
    const {save} = edit(automatic);
    fireEvent.click(screen.getByLabelText('Remove workspace'));
    expect(screen.getByLabelText('Automatic')).toBeDisabled();
    expect(await save()).toMatchObject({workspace:'', tools:[mcp], preapproved:[mcp], allow_network:false,
      approval_mode:'ask_before_action', acp_grants:[{workspace:'none',allow_network:true}]});
  });

  it('revokes terminal networking and file changes on read-only transition', async () => {
    const {save} = edit(automatic);
    fireEvent.click(screen.getByLabelText('Read only'));
    expect(await save()).toMatchObject({approval_mode:'read_only', allow_network:false,
      preapproved:[mcp], acp_grants:[{workspace:'none',allow_network:true}]});
  });

  it('retains only the previous local tool subset when moving custom grants', async () => {
    const {save} = edit({...automatic, approval_mode:undefined, tools:['read','bash',mcp], preapproved:['bash',mcp]});
    await chooseRoot();
    const result = await save();
    expect(result.approval_mode).toBeUndefined();
    expect(result).toMatchObject({tools:['read','bash',mcp], preapproved:[mcp],allow_network:false});
  });

  it('groups new MCP grants by service and keeps them independent of local automation', async () => {
    const {save} = edit({...automatic, tools:workspaceTools, preapproved:actions},true);
    expect(await screen.findByRole('group', {name:'notes'})).toBeVisible();
    fireEvent.click(screen.getByRole('checkbox', {name:mcp}));
    expect(await save()).toMatchObject({tools:[...workspaceTools,mcp], preapproved:actions, approval_mode:'auto'});
  });

  it('keeps MCP independent and allows revoking old automatic grants without removing the tool', async () => {
    const {save} = edit(automatic,true);
    await screen.findByRole('checkbox', {name:mcp});
    expect(screen.queryByText('Preapprove')).toBeNull();
    fireEvent.click(screen.getByRole('button', {name:'Revoke automatic MCP access'}));
    expect(await save()).toMatchObject({tools:automatic.tools, preapproved:actions, approval_mode:'auto'});
  });
});

it('switches to autonomous execution without erasing the stored custom profile', async () => {
  const {save} = edit(automatic);
  fireEvent.click(screen.getByRole('checkbox',{name:'Autonomous mode'}));
  expect(screen.queryByLabelText('Choose folder')).toBeNull();
  expect(screen.queryByRole('radio')).toBeNull();
  const saved=await save();
  expect(saved).toMatchObject({autonomous:true, workspace:automatic.workspace, tools:automatic.tools,
    preapproved:automatic.preapproved, targets:automatic.targets, acp_grants:automatic.acp_grants});
});

it('restores the existing custom settings on an explicit return to manual mode', async () => {
  const {save} = edit({...automatic,autonomous:true});
  fireEvent.click(screen.getByRole('checkbox',{name:'Autonomous mode'}));
  expect(screen.getByLabelText('Automatic')).toBeChecked();
  const saved=await save();
  expect(saved).toMatchObject({autonomous:false, workspace:automatic.workspace, tools:automatic.tools,
    targets:automatic.targets, acp_grants:automatic.acp_grants});
});
