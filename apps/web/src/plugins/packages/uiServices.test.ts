import { afterEach, expect, it, vi } from 'vitest';
import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';
import { activeSession } from '@agistack/agent-runtime-ui/scope';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { createPluginUiSdk, disposePluginUiSdk } from '@/host/PluginUiSdk';

const memory = 'agistack.memory-graph';
const observer = 'agistack.observability';
const mcp = 'agistack.mcp';
const cua = 'agistack.cua';

function scoped(owner: string, active: string[]) {
  return createPluginUiSdk(owner, {
    sources: { session: activeSession },
    getActivePlugins: () => active, navigate: vi.fn(), notify: vi.fn(),
    getPrincipal: () => ({
      tenant_id: 'tenant', user_id: 'user', email: '', role: 'member', auth_method: 'jwt',
      permissions: [memory + ':write'],
    }),
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  useSessionStore.getState().reset();
});

it.each([observer, mcp])('reports only active and connected providers to %s', async owner => {
  const active = [owner, cua, memory];
  const sdk = scoped(owner, active);
  const fetch = vi.fn(async () => Response.json({ mounted: true, connected: true }));
  vi.stubGlobal('fetch', fetch);
  const capabilities = () => sdk.commands.execute<CapabilitiesStatusDto>('capabilities.status');
  expect(await capabilities()).toMatchObject({
    vector_index_enabled: true, cua_mounted: true, dynamic_providers: ['cua'],
  });
  const before = sdk.scope.getSnapshot();
  active.pop();
  fetch.mockImplementationOnce(async () => Response.json({ mounted: true, connected: false }));
  expect(await capabilities()).toMatchObject({
    vector_index_enabled: false, cua_mounted: false, dynamic_providers: [],
  });
  expect(sdk.scope.getSnapshot()).not.toBe(before);
  active.pop();
  expect(await capabilities()).toMatchObject({ vector_index_enabled: false, cua_mounted: false });
  expect(fetch).toHaveBeenCalledTimes(2);
  disposePluginUiSdk(sdk);
});

it.each(['memory.distill', 'capabilities.status'])('cancels %s and denies new calls after revocation', async command => {
  useSessionStore.getState().setActiveSession('session');
  const sdk = scoped(observer, [observer, memory, cua]);
  let finish!: (value: Response) => void;
  const fetch = vi.fn((_url: string, _init: RequestInit) => new Promise<Response>(done => { finish = done; }));
  vi.stubGlobal('fetch', fetch);
  const pending = sdk.commands.execute(command);
  expect(fetch).toHaveBeenCalledTimes(1);
  disposePluginUiSdk(sdk);
  finish(Response.json({}));
  expect(fetch.mock.calls[0][1].signal?.aborted).toBe(true);
  await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  await expect(sdk.commands.execute(command)).rejects.toThrow('Command unavailable');
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('cannot see a session or open a file without the mounted package sources', () => {
  useSessionStore.getState().setActiveSession('private');
  const sdk = createPluginUiSdk('agistack.plan-todo', {
    getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    readNavigation: () => ({ sessionId: 'private', nav: {} as never }),
    getActivePlugins: () => ['agistack.plan-todo', 'agistack.dev-workspace'],
  });
  expect(sdk.scope.getSnapshot().sessionId).toBeNull();
  expect(sdk.commands.available('workspace.openFile')).toBe(false);
});

it('keeps Skills pending work on same-revision metadata refresh and retires it on workspace change', () => {
  let snapshot = {revision:3,folderCount:1};
  const workspace = {getSnapshot:()=>snapshot,subscribe:vi.fn(), fileResource:vi.fn()};
  const sdk = createPluginUiSdk('agistack.skills-rules',{
    sources:{workspace},getPrincipal:()=>null,navigate:vi.fn(),notify:vi.fn(),
  });
  const first = sdk.scope.getSnapshot().workspaceGeneration!;
  snapshot = {...snapshot};
  expect(sdk.scope.getSnapshot().workspaceGeneration).toBe(first);
  snapshot = {...snapshot, revision:4};
  expect(sdk.scope.getSnapshot().workspaceGeneration).toBe(first+1);
  disposePluginUiSdk(sdk);
});
