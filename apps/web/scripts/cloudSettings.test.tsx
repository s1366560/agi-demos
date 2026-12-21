import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { CloudEdgeSettingsView, DevicesAndTasksView } from '../../../plugins/agistack.cloud-edge/ui/src/client';
import { CloudSandboxSettingsView } from '../../../plugins/agistack.cloud-sandbox/ui/src/client';

afterEach(cleanup);

function fixture(id: string) {
  const sdk = createPluginUiSdk(id, { getPrincipal: () => ({
    tenant_id: 't', user_id: 'u', role: 'member', email: '', auth_method: 'ipc',
    permissions: [id + ':read', id + ':connect', id + ':dispatch'],
  }), navigate:vi.fn(), notify:vi.fn() });
  const fetch = vi.spyOn(sdk.routes,'fetch');
  const reportIssue = vi.fn();
  const props: PluginSettingsViewProps = {
    sdk, reportIssue, onSave:vi.fn(), onRefreshAssembly:vi.fn(),
    section:{plugin_id:id,plugin_name:'Cloud',description:'',scope:'tenant',category:null,
      schema:null,ui_schema:{},secret_fields:[],value:{},settings_view:null,settings_asset_url:null},
  };
  return {props,fetch,reportIssue};
}

it('keeps cloud connection diagnostics out of settings and rechecks a disconnect with GET only', async () => {
  const {props,fetch,reportIssue} = fixture('agistack.cloud-edge');
  fetch.mockResolvedValueOnce({connected:true,last_error:'private diagnostic'})
    .mockRejectedValueOnce(Error('private diagnostic')).mockResolvedValue({connected:false});
  render(<CloudEdgeSettingsView {...props}/>);
  const button = await screen.findByRole('button',{name:'Disconnect'});
  expect(screen.queryByText(/private diagnostic/)).toBeNull();
  fireEvent.click(button);
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button',{name:'Disconnect'}));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private diagnostic');
  expect(reportIssue).toHaveBeenLastCalledWith('write',true);
  fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
  await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  expect(reportIssue).toHaveBeenCalledWith('write',false);
  expect(fetch.mock.calls.map(([path])=>path)).toEqual(['/cloud/status','/cloud/disconnect','/cloud/status']);
});

it('does not show sandbox diagnostics or replay a failed deletion on refresh', async () => {
  const {props,fetch,reportIssue} = fixture('agistack.cloud-sandbox');
  fetch.mockImplementation(async (url,opts) => {
    if (url === '/test') return {healthy:false,latency_ms:42,message:'private diagnostic'};
    if (opts?.method === 'DELETE') throw Error('private diagnostic');
    if (url === '/sandboxes') return {sandboxes:[{sandbox_id:'box',state:'running'}]};
    if (url === '/providers') return {providers:[]};
    return {active_provider:'docker',lifecycle:'per_session',idle_timeout_secs:600,allow_internet_access:false,
      cubesandbox_api_url:'',cubesandbox_domain:'',cubesandbox_proxy_node_ip:'',cubesandbox_proxy_port:80,
      cubesandbox_template_id:'',docker_image:'example'};
  });
  render(<CloudSandboxSettingsView {...props}/>);
  const button = await screen.findByTitle('Destroy');
  fireEvent.click(screen.getByRole('button',{name:'Test Connection'}));
  await screen.findByText(/42ms/);
  expect(screen.queryByText(/private diagnostic/)).toBeNull();
  fireEvent.click(button);
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button',{name:'Destroy'}));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private diagnostic');
  expect(reportIssue).toHaveBeenLastCalledWith('write',true);
  fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
  await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  expect(reportIssue).toHaveBeenCalledWith('write',false);
  expect(fetch.mock.calls.filter(([,opts])=>opts?.method === 'DELETE')).toHaveLength(1);
});

it.each([false,true])('keeps write warnings when the status read fails, including an incomplete response (%s)', async incomplete => {
  const {props,fetch,reportIssue} = fixture('agistack.cloud-edge');
  fetch.mockResolvedValueOnce({connected:true}).mockRejectedValueOnce(Error('write'))
    .mockImplementationOnce(async () => { if (incomplete) return {}; throw Error('read'); })
    .mockResolvedValue({connected:false});
  render(<CloudEdgeSettingsView {...props}/>);
  const button = await screen.findByRole('button',{name:'Disconnect'});
  reportIssue.mockClear();
  fireEvent.click(button);
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button',{name:'Disconnect'}));
  await screen.findByRole('alert');
  expect(button).toBeDisabled();
  fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
  await waitFor(()=>expect(reportIssue).toHaveBeenCalledWith('read',true));
  expect(reportIssue).not.toHaveBeenCalledWith('write',false);
  fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
  await waitFor(()=>expect(reportIssue).toHaveBeenCalledWith('read',false));
  expect(reportIssue).toHaveBeenCalledWith('write',false);
  expect(fetch.mock.calls.filter(([,init])=>init?.method==='POST')).toHaveLength(1);
});

it('does not offer a second dispatch before checking an uncertain result', async () => {
  const {props, fetch} = fixture('agistack.cloud-edge');
  const host = {principal:null,sidebarOpen:false,rightbarOpen:false,onToggleSidebar:vi.fn(),
    onOpenFile:vi.fn(),onOpenChanges:vi.fn(),onOpenSettings:vi.fn(),onOpenCommandPalette:vi.fn(),
    onNavigateView:vi.fn(),onNotify:vi.fn(),onAssemblyChanged:vi.fn()};
  fetch.mockImplementation(async (url,opts) => {
    if (opts?.method === 'POST') throw Error('private diagnostic');
    if (url === '/cloud/status') return {runtime_profile:'desktop',device_id:'source',connected:true};
    if (url === '/devices') return {devices:[{device_id:'d',device_name:'Test desktop',kind:'desktop',status:'online'}]};
    return {tasks:[{task_id:'t',error:'private diagnostic',status:'failed'}]};
  });
  render(<DevicesAndTasksView host={host} sdk={props.sdk}/>);
  await screen.findByRole('option',{name:/Test desktop/});
  expect(screen.queryByText('private diagnostic')).toBeNull();
  fireEvent.change(screen.getByRole('textbox'),{target:{value:'Status'}});
  const send = screen.getByRole('button',{name:'Dispatch Task'});
  fireEvent.click(send);
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private diagnostic');
  expect(send).toBeDisabled();
  fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
  await waitFor(()=>expect(send).toBeEnabled());
  expect(fetch.mock.calls.filter(([,init])=>init?.method==='POST')).toHaveLength(1);
  expect(screen.getByRole('textbox')).toHaveValue('Status');
});
