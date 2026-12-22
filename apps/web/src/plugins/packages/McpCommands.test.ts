import { afterEach, expect, it, vi } from 'vitest';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { createPluginUiSdk, disposePluginUiSdk } from '@/host/PluginUiSdk';
import { mcpCommands } from './McpCommands';

const id = 'agistack.mcp';
const workspace = 'agistack.dev-workspace';
const request = { name:'local', mode:'local', workspace_root:'.', target:null, binary_path:null, call_timeout_ms:30000 };
const capabilities = { can_manage:true, transports:['stdio'], execd_modes:['local','ssh','unsupported'] };
function context() {
  const lease = {plugin_id:id, lease_id:crypto.randomUUID(), generation:'generation-one',
    graph:{plugins:[{plugin_id:id}]}} as UiLeaseDto;
  const sdk = createPluginUiSdk(id, { lease, generation:lease.generation, pageLease:true,
    getActivePlugins:()=>[id,workspace], getPrincipal:()=>null, navigate:vi.fn(), notify:vi.fn() });
  return {sdk,lease};
}

afterEach(()=>vi.unstubAllGlobals());

it('limits workspace commands to the same MCP page and generation', async () => {
  const {sdk,lease}=context();
  const fetch=vi.fn(async (_url:string, init:RequestInit) =>
    Response.json(init.method==='POST' ? {name:'local',tool_count:3,extra:'private'} : capabilities));
  vi.stubGlobal('fetch',fetch);
  expect(mcpCommands('demo.other',sdk,lease)).toBeNull();
  expect(mcpCommands(workspace,sdk,undefined)).toBeNull();
  expect(mcpCommands(workspace,sdk,{...lease,generation:'two'})).toBeNull();
  expect(mcpCommands(workspace,sdk,{...lease,lease_id:'other'})).toBeNull();
  const commands=mcpCommands(workspace,sdk,lease)!;
  expect(Object.keys(commands).sort()).toEqual(['execdModes','mountExecd']);
  expect(await commands.execdModes()).toEqual(['local','ssh']);
  const source={...request,extra:'ignored'};
  expect(await commands.mountExecd(source)).toEqual({name:'local',tool_count:3});
  const [url,init]=fetch.mock.calls.at(-1)!;
  expect(url).toBe('/api/v1/p/agistack.mcp/execd/mount');
  expect(JSON.parse(String(init.body))).toEqual(request);
  for (const [,options] of fetch.mock.calls) {
    const headers = new Headers(options.headers);
    expect(headers.get('x-agistack-ui-lease')).toBe(lease.lease_id);
    expect(headers.get('x-agistack-plugin-generation')).toBe(lease.generation);
  }
  disposePluginUiSdk(sdk);
  await expect(commands.mountExecd(request)).rejects.toThrow();
});

it('rechecks the advertised modes after a grant change before submitting', async () => {
  const {sdk,lease}=context();
  const fetch=vi.fn(async (_path:string, _init:RequestInit) => Response.json(capabilities));
  vi.stubGlobal('fetch',fetch);
  const commands=mcpCommands(workspace,sdk,lease)!;
  expect(await commands.execdModes()).toContain('local');
  fetch.mockResolvedValueOnce(Response.json({...capabilities,can_manage:false}));
  await expect(commands.mountExecd(request)).rejects.toThrow();
  fetch.mockResolvedValueOnce(Response.json({...capabilities,execd_modes:['docker','ssh']}));
  await expect(commands.mountExecd(request)).rejects.toThrow();
  expect(fetch.mock.calls.some(([,opts])=>opts.method==='POST')).toBe(false);
});
