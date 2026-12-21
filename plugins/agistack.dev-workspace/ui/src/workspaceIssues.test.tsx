import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginNotice, RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { WorkspaceProvider, createWorkspaceStore, WorkspacePortsProvider, createFileClient } from './runtime';
import { useWorkspaceStore } from './activeWorkspace';
import { TerminalDockTab, TerminalTabSlot } from './rightbar/TerminalDockTab';
import { FilesTabSlot } from './rightbar/FilesExplorerTab';

const snapshot = { revision:1, current_root:'/project', recent_workspaces:[], workspaces:[], folders:[] };
const hostRuntime = { setConnectionStatus:vi.fn(), setRuntimeError:vi.fn(), setActiveScopeKey:vi.fn(),
  navigate:vi.fn(), notify:vi.fn() };

function setup() {
  const current = new Map<string,PluginNotice>();
  const publishNotice = vi.fn((item: PluginNotice) => { current.set(item.id,item); });
  const withdrawNotice = vi.fn((id:string) => { current.delete(id); });
  const ui = { navigate:vi.fn(), notify:vi.fn(), publishNotice, withdrawNotice };
  const {sdk,emit,setScope} = createTestUiSdk('agistack.dev-workspace',{ui});
  const fetch = vi.spyOn(sdk.routes, 'fetch');
  const issue = () => [...current.values()][0];
  const store = createWorkspaceStore();
  const ports = { files:createFileClient(sdk), terminal:vi.fn(), mcp:null, openFolder:vi.fn() };
  const tab = { id:'the-tab', visible:true, revision:1, update:vi.fn(), focus:vi.fn() } satisfies RightbarTabProps;
  const props = { sdk, config:{}, sessionId:'session', scope:'session' as const,
    outlet:()=>null, inject:()=>()=>{} };
  return { sdk, setScope, current, issue, fetch, emit, ui, store, ports, tab, props };
}

afterEach(() => {
  cleanup();
  useWorkspaceStore.getState().retire();
  vi.restoreAllMocks();
});

it('recovers a workspace outage on read and retires its action after disposal', async () => {
  const {sdk,issue,current,fetch,ui,store,emit} = setup();
  fetch.mockRejectedValueOnce(Error('sensitive response')).mockRejectedValueOnce(Error('still unavailable'))
    .mockResolvedValueOnce(snapshot);
  const view = render(<WorkspaceProvider sdk={sdk} store={store} hostRuntime={hostRuntime}>{null}</WorkspaceProvider>);
  await waitFor(() => expect(current.size).toBe(1));
  const first = issue();
  expect(JSON.stringify(first)).not.toContain('sensitive');
  act(() => emit('workspace.switched',{}));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
  expect(current.size).toBe(1);
  await act(async () => { await issue().action?.run(); });
  expect(current.size).toBe(0);
  expect(ui.withdrawNotice).toHaveBeenCalledWith(first.id,'resolved');
  expect(store.getState().workspaceInfo?.current_root).toBe('/project');
  expect(ui.notify).not.toHaveBeenCalled();
  view.unmount();
  await first.action?.run();
  expect(fetch).toHaveBeenCalledTimes(3);
});

it('checks a native workspace switch with reads only and waits for explicit confirmation', async () => {
  const {sdk,store,current,issue,fetch,ui} = setup();
  const picked = vi.fn((_cb:(path:string) => void) => () => {});
  fetch.mockResolvedValueOnce(snapshot).mockRejectedValueOnce(Error('private server reply')).mockResolvedValue(snapshot);
  render(<WorkspaceProvider sdk={sdk} store={store} hostRuntime={hostRuntime}
    desktop={{onWorkspacePicked:picked}}>{null}</WorkspaceProvider>);
  await waitFor(() => expect(store.getState().workspaceInfo?.revision).toBe(1));
  act(() => picked.mock.calls[0][0]('/private/folder'));
  await waitFor(() => expect(current.size).toBe(1));
  expect(JSON.stringify(issue())).not.toMatch(/private/);
  await act(async () => { await issue().action?.run(); });
  expect(screen.getByRole('dialog')).toHaveTextContent('project');
  expect(current.size).toBe(1);
  expect(issue().inline).toBe(true);
  fireEvent.click(screen.getByRole('button', {name:'I checked the workspace'}));
  expect(current.size).toBe(0);
  expect(ui.notify).not.toHaveBeenCalled();
  expect(fetch.mock.calls.filter(([,init]) => init?.method === 'POST')).toHaveLength(1);
});

it('preserves an uncertain terminal change across hiding, focuses its exact tab and never replays creation', async () => {
  const {tab,props,ports,current,issue,fetch} = setup();
  fetch.mockResolvedValueOnce([]).mockRejectedValueOnce(Error('raw server message')).mockResolvedValue([]);
  const renderTab = (visible:boolean) => <WorkspacePortsProvider value={ports}>
    <TerminalTabSlot {...props} props={{...tab,visible}} />
  </WorkspacePortsProvider>;
  const view = render(renderTab(true));
  await waitFor(() => expect(fetch).toHaveBeenCalledOnce());
  fireEvent.click(screen.getByTestId('terminal-create'));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('raw server message');
  expect(issue().inline).toBe(true);
  view.rerender(renderTab(false));
  const hidden = issue();
  expect(hidden.inline).toBe(false);
  await act(async () => { await hidden.action?.run(); });
  expect(tab.focus).toHaveBeenCalledOnce();
  view.rerender(renderTab(true));
  await waitFor(() => expect(current.size).toBe(0));
  expect(fetch.mock.calls.filter(([,init]) => init?.method === 'POST')).toHaveLength(1);
  view.unmount();
  await hidden.action?.run();
  expect(tab.focus).toHaveBeenCalledOnce();
});

it('keeps a failed file preview scoped to its own tab and omits paths from the notification', async () => {
  const {tab,props,ports,current,issue,fetch} = setup();
  useWorkspaceStore.getState().setWorkspaceInfo(snapshot);
  fetch.mockImplementation(async url => {
    if (url.startsWith('/files/content')) throw Error('raw diagnostic');
    return {entries:[]};
  });
  const params = {path:'private.md'};
  const renderTab = (visible:boolean) => <WorkspacePortsProvider value={ports}>
    <FilesTabSlot {...props} props={{...tab,params,visible}} />
  </WorkspacePortsProvider>;
  const view = render(renderTab(true));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('raw diagnostic');
  expect(issue().inline).toBe(true);
  view.rerender(renderTab(false));
  expect(issue().inline).toBe(false);
  expect(JSON.stringify(issue())).not.toMatch(/private.md|raw diagnostic/);
  await act(async () => { await issue().action?.run(); });
  expect(tab.focus).toHaveBeenCalledOnce();
  view.unmount();
  expect(current.size).toBe(0);
});

it('follows a standalone terminal problem away from the page and removes the action on a session switch', async () => {
  const {sdk,store,current,issue,ports,setScope,fetch,ui} = setup();
  setScope({sessionId:'A'});
  fetch.mockImplementation(async path => {
    if (path.startsWith('/terminals')) throw Error('/private-data');
    return snapshot;
  });
  const renderPage = (open:boolean) => <WorkspaceProvider sdk={sdk} store={store} hostRuntime={hostRuntime}>
    <WorkspacePortsProvider value={ports}>{open ? <TerminalDockTab sessionId="A"/> : null}</WorkspacePortsProvider>
  </WorkspaceProvider>;
  const page = render(renderPage(true));
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private-data');
  // The standalone terminal reports to WorkspaceHealth in a passive effect.
  // Its parent publishes the notice in the following commit.
  await waitFor(() => expect([...current.keys()]).toEqual(['terminal-page']));
  expect(JSON.stringify(issue())).not.toContain('private-data');
  page.rerender(renderPage(false));
  const problem = issue();
  expect(problem).toMatchObject({sessionId:'A',suppressWhenVisible:true,viewId:'agistack.dev-workspace:terminal'});
  await act(async () => { await problem.action?.run(); });
  expect(ui.navigate).toHaveBeenCalledWith('agistack.dev-workspace:terminal');
  act(() => setScope({sessionId:'B'}));
  expect(current.size).toBe(0);
  expect(ui.withdrawNotice).toHaveBeenCalledWith(problem.id,'removed');
  await act(async () => { await problem.action?.run(); });
  expect(ui.navigate).toHaveBeenCalledOnce();
});

it('reports a shared workspace metadata outage once even when two leased panels load it too', async () => {
  const {sdk,store,current,fetch,ui} = setup();
  const files = createWorkspaceStore();
  const terminal = createWorkspaceStore();
  fetch.mockRejectedValue(Error('/private-data'));
  const props = {sdk, hostRuntime};
  render(<>
    <WorkspaceProvider {...props} store={store}>{null}</WorkspaceProvider>
    <WorkspaceProvider {...props} store={files} panel>{null}</WorkspaceProvider>
    <WorkspaceProvider {...props} store={terminal} panel>{null}</WorkspaceProvider>
  </>);
  await waitFor(() => expect([store,files,terminal].every(s => s.getState().unavailable)).toBe(true));
  expect(current.size).toBe(1);
  expect(ui.publishNotice).toHaveBeenCalledOnce();
});

it('keeps the inline read fallback usable when an older host provides no notification API', async () => {
  const {sdk,props,ports,tab,fetch,ui} = setup();
  const legacy = {...sdk,ui:{...sdk.ui,publishNotice:undefined,withdrawNotice:undefined}};
  fetch.mockRejectedValueOnce(Error('private terminal failure')).mockResolvedValue([]);
  render(<WorkspacePortsProvider value={ports}>
    <TerminalTabSlot {...props} sdk={legacy} props={{...tab,focus:undefined}}/>
  </WorkspacePortsProvider>);
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private terminal failure');
  fireEvent.click(screen.getByLabelText('terminal.reload'));
  await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  expect(ui.notify).not.toHaveBeenCalled();
  expect(fetch.mock.calls.every(([,init]) => !init?.method)).toBe(true);
});

it('never hands an old terminal action to a different SDK with the same session id', async () => {
  const a = setup();
  const b = setup();
  for (const item of [a,b]) {
    item.setScope({sessionId:'A'});
    item.fetch.mockImplementation(async path => {
      if (path.startsWith('/terminals')) throw Error('private failure');
      return snapshot;
    });
  }
  const page = render(<WorkspaceProvider sdk={a.sdk} store={a.store} hostRuntime={hostRuntime}>
    <WorkspacePortsProvider value={a.ports}><TerminalDockTab sessionId="A"/></WorkspacePortsProvider>
  </WorkspaceProvider>);
  await waitFor(() => expect(a.current.size).toBe(1));
  const previous = a.issue();
  page.rerender(<WorkspaceProvider sdk={b.sdk} store={b.store} hostRuntime={hostRuntime}>{null}</WorkspaceProvider>);
  await waitFor(() => expect(b.store.getState().workspaceInfo?.revision).toBe(1));
  expect(a.current.size).toBe(0);
  expect(b.ui.publishNotice).not.toHaveBeenCalled();
  await previous.action?.run();
  expect(a.ui.navigate).not.toHaveBeenCalled();
  expect(b.ui.navigate).not.toHaveBeenCalled();
});
