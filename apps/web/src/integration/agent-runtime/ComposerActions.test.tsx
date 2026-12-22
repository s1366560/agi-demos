import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { render, testSdk } from '../render';
import { SessionSidebar } from '@/plugins/packages/SessionSidebar';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { ChatWorkbench } from '../views';

afterEach(() => {
  act(() => useSessionStore.getState().reset());
  vi.unstubAllGlobals();
});

function setup() {
  const store = useSessionStore.getState();
  store.setActiveSession('a');
  const actions = {onSend: vi.fn(), onSteer: vi.fn(), onCancel: vi.fn(), onFork: vi.fn()};
  render(<ChatWorkbench {...actions} />);
  return actions;
}

it('keeps the session target above the editor and permissions available next to the add button', async () => {
  const store = useSessionStore.getState();
  store.setActiveSession('a');
  store.setPermissionPreset('full_access');
  const registry = new SlotRegistry();
  registry.register<{ sessionId: string }>('composer.toolbar', {
    id: 'target',
    render: ({ sessionId }) => <button>Target {sessionId}</button>,
  });
  const onOpenPermissionsSettings = vi.fn();
  const onSend = vi.fn();
  render(<SlotRegistryProvider registry={registry}>
    <ChatWorkbench onOpenPermissionsSettings={onOpenPermissionsSettings}
      onSend={onSend} onSteer={vi.fn()} onCancel={vi.fn()} onFork={vi.fn()} />
  </SlotRegistryProvider>);
  const context = within(screen.getByRole('group', { name: 'Execution environment' }));
  expect(context.getByRole('button', { name: 'Target a' })).toBeInTheDocument();
  const editor = screen.getByRole('textbox', { name: 'Message' });
  fireEvent.change(editor, { target: { value: 'keep my draft' } });
  const permission = screen.getByRole('button', { name: 'Global tool permissions · Full Access' });
  expect(context.queryByRole('button', { name: /Global tool permissions/ })).toBeNull();
  expect(editor.compareDocumentPosition(permission) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  fireEvent.click(permission);
  expect(onOpenPermissionsSettings).toHaveBeenCalledOnce();
  expect(editor).toHaveValue('keep my draft');
  expect(onSend).not.toHaveBeenCalled();
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Send' })));
  expect(onSend).toHaveBeenCalledWith('keep my draft');
});

it('refits an unchanged draft when the chat column narrows and widens', () => {
  const callbacks = new Map<Element, () => void>();
  vi.stubGlobal('ResizeObserver', class {
    constructor(private notify: () => void) {}
    observe(element: Element) { callbacks.set(element, this.notify); }
    disconnect() { callbacks.clear(); }
  });
  setup();
  const editor = screen.getByRole('textbox', { name: 'Message' });
  let width = 700;
  Object.defineProperties(editor, {
    clientWidth: { get: () => width },
    scrollHeight: { get: () => width < 400 ? 185 : 72 },
  });
  fireEvent.change(editor, { target: { value: 'An existing draft' } });
  expect(editor.style.height).toBe('72px');
  width = 350;
  callbacks.get(editor)?.();
  expect(editor.style.height).toBe('168px');
  expect(editor.style.overflowY).toBe('auto');
  width = 700;
  callbacks.get(editor)?.();
  expect(editor.style.height).toBe('72px');
  expect(editor).toHaveValue('An existing draft');
});

it('exposes files and commands in plus menu, preserves drafts, and dismisses keyboard suggestions', () => {
  const { onSend } = setup();
  const input = screen.getByRole('textbox');
  fireEvent.change(input, {target: {value: 'draft'}});
  fireEvent.click(screen.getByTestId('composer-plus-btn'));
  const menu = within(screen.getByRole('dialog'));
  expect(menu.getByRole('button', { name: /Attach file or image/ })).toBeInTheDocument();
  expect(menu.getByRole('button', { name: /Clear input/ })).toBeInTheDocument();
  expect(screen.getByText('Attach file or image')).toBeInTheDocument();
  expect(fireEvent.keyDown(input, {key: 'Tab', shiftKey: true})).toBe(true);
  expect(screen.queryByRole('dialog')).toBeNull();
  fireEvent.click(screen.getByTestId('composer-plus-btn'));
  fireEvent.keyDown(input, {key: 'Escape'});
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(input).toHaveValue('draft');
  fireEvent.change(input, {target: {value: '/'}});
  expect(screen.getByTestId('slash-popover')).toBeInTheDocument();
  expect(screen.queryByText('Attach file or image')).toBeNull();
  expect(screen.queryByText('Reload workspace extensions')).toBeNull();
  expect(screen.queryByText('Plan mode')).toBeNull();
  fireEvent.keyDown(input, {key: 'Escape'});
  expect(screen.queryByRole('listbox')).toBeNull();
  fireEvent.keyDown(input, {key: 'Enter', shiftKey: true});
  expect(onSend).not.toHaveBeenCalled();
});

it.each(['/plan', '/execute', '/reload'])('does not forward unavailable %s commands to the model', async (command) => {
  const { onSend, onSteer } = setup();
  const input = screen.getByRole('textbox');
  fireEvent.change(input, {target: {value: command}});
  await act(async () => fireEvent.keyDown(input, {key: 'Enter'}));
  fireEvent.click(screen.getByRole('button', {name: 'Send'}));
  expect(onSend).not.toHaveBeenCalled();
  expect(onSteer).not.toHaveBeenCalled();
  expect(input).toHaveValue(command);
});

it('isolates presets, does not expose inherited model identifiers and blocks unresolved presets', () => {
  const store = useSessionStore.getState();
  store.setPresets([{id: 'preset', name: 'special', display_name: 'Special', model: 'inherit',
    max_iterations: 3, can_spawn: false, allowed_tools: []}]);
  setup();
  expect(screen.queryByLabelText(/Agent preset/)).toBeNull();
  fireEvent.click(screen.getByTestId('composer-plus-btn'));
  expect(screen.queryByText(/inherit/)).toBeNull();
  fireEvent.change(screen.getByLabelText(/Agent preset/), {target: {value: 'preset'}});
  expect(screen.getByLabelText(/Agent preset/)).toHaveDisplayValue('Special');
  fireEvent.keyDown(screen.getByLabelText(/Agent preset/), {key: 'Escape'});
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.getByRole('textbox')).toHaveFocus();
  act(() => store.setActiveSession('b'));
  fireEvent.click(screen.getByTestId('composer-plus-btn'));
  expect(screen.getByLabelText(/Agent preset/)).toHaveDisplayValue('Host default');
  act(() => { store.setActiveSession('a'); store.setPresets([]); });
  fireEvent.change(screen.getByRole('textbox'), {target: {value: 'test'}});
  expect(screen.getByRole('button', {name: 'Send'})).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent('Unavailable preset');
});

it('continues an existing hidden preset without adding it to the directory or other sessions', async () => {
  const store = useSessionStore.getState();
  const hidden = 'builtin:workspace-planner';
  store.setPresets([{id:'public', name:'public', display_name:'Public', model:'inherit',
    max_iterations:3, can_spawn:false, allowed_tools:[]}]);
  store.setSessionSummaries(['a','b'].map(session_id => ({
    session_id, agent_preset:hidden, agent_preset_available:session_id === 'a',
    title:null, parent_session_id:null, workspace_root:null, pinned:false, archived:false,
    created_at_ms:0, updated_at_ms:0,
  })));
  const {onSend} = setup();
  act(() => { store.updateSessionTitle('a','Restored'); store.updateSessionMetaLocal('a',{pinned:true}); });
  fireEvent.change(screen.getByRole('textbox'), {target:{value:'continue'}});
  expect(screen.queryByText(/Unavailable preset/)).toBeNull();
  const send = screen.getByRole('button', {name:'Send'});
  expect(send).toBeEnabled();
  await act(async () => { fireEvent.click(send); });
  expect(onSend).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByTestId('composer-plus-btn'));
  expect(screen.getByLabelText(/Agent preset/)).toHaveValue(hidden);
  expect(screen.getByRole('option',{name:hidden})).toBeDisabled();
  fireEvent.change(screen.getByLabelText(/Agent preset/), {target:{value:'public'}});
  expect(screen.getByLabelText(/Agent preset/)).toHaveDisplayValue('Public');
  expect(screen.queryByRole('option',{name:hidden})).toBeNull();
  act(() => store.setActiveSession('b'));
  fireEvent.change(screen.getByRole('textbox'), {target:{value:'blocked'}});
  expect(screen.getByRole('button',{name:'Send'})).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent('Unavailable preset');
});

it('does not read files dropped onto a modal over chat', () => {
  setup();
  render(<dialog open aria-modal="true"><input aria-label="Settings search" /></dialog>);
  const target = screen.getByLabelText('Settings search');
  const reader = vi.spyOn(FileReader.prototype, 'readAsDataURL').mockImplementation(() => {});
  try {
    const dataTransfer = { types: ['Files'], files: [new File(['text'], 'a.txt')] };
    fireEvent.dragEnter(target, { dataTransfer });
    fireEvent.drop(target, { dataTransfer });
    expect(reader).not.toHaveBeenCalled();
  } finally {
    reader.mockRestore();
  }
});

it('blocks Enter and clicks during upload, and stages delayed files only on the originating session', async () => {
  let finish!: (response: Response) => void;
  const upload = new Promise<Response>(resolve => { finish = resolve; });
  const fetch = vi.fn(async () => upload);
  vi.stubGlobal('fetch', fetch);
  const { onSend } = setup();
  const input = screen.getByRole('textbox');
  fireEvent.change(input, {target: {value: 'original'}});
  fireEvent.change(screen.getByLabelText('Attach local file'), {
    target: { files: [new File(['text'], 'a.txt', {type: 'text/plain'})] },
  });
  await waitFor(() => expect(fetch).toHaveBeenCalledOnce());
  expect(screen.getByRole('button', {name: 'Send'})).toBeDisabled();
  fireEvent.keyDown(input, {key: 'Enter'});
  expect(onSend).not.toHaveBeenCalled();
  const store = useSessionStore.getState();
  act(() => store.setActiveSession('b'));
  fireEvent.change(screen.getByRole('textbox'), {target: {value: 'other'}});
  await act(async () => finish(new Response(JSON.stringify({
    session_id: 'a', id: 'att', filename: 'a.txt', mime_type: 'text/plain',
  }), {status: 200, headers: {'content-type': 'application/json'}})));
  expect(screen.queryByText('a.txt')).toBeNull();
  expect(screen.getByRole('textbox')).toHaveValue('other');
  act(() => store.setActiveSession('a'));
  expect(await screen.findByText('a.txt')).toBeInTheDocument();
  await act(async () => fireEvent.keyDown(screen.getByRole('textbox'), {key: 'Enter'}));
  expect(onSend).toHaveBeenCalledWith('original', ['att']);
});

it('opens chat and exposes the same session menu with the workspace plugin disabled', () => {
  const state = useSessionStore.getState();
  state.setSessions(['a', 'b']);
  state.updateSessionTitle('a', 'Current');
  state.updateSessionTitle('b', 'Other');
  state.setActiveSession('a');
  const navigate = vi.fn();
  render(<SessionSidebar sdk={testSdk('agent-runtime')} host={{
    principal: null, sidebarOpen: true, rightbarOpen: false,
    onToggleSidebar: vi.fn(), onToggleRightbar: vi.fn(),
    onOpenFile: vi.fn(), onOpenChanges: vi.fn(), onOpenSettings: vi.fn(),
    onOpenCommandPalette: vi.fn(), onNavigateView: navigate,
    onNotify: vi.fn(), onAssemblyChanged: vi.fn(),
  }} />);
  const manage = screen.getByRole('button', {name: 'Manage Other'});
  fireEvent.click(manage);
  expect(screen.getByRole('button', {name: 'Pin'})).toHaveFocus();
  expect(screen.getByRole('button', {name: 'Rename'})).toBeInTheDocument();
  expect(screen.getByRole('button', {name: 'Archive'})).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', {name: 'Delete'}));
  expect(screen.getByText('Permanently delete “Other”?')).toBeInTheDocument();
  fireEvent.keyDown(screen.getByRole('button', {name: 'Cancel'}), {key: 'Escape'});
  expect(manage).toHaveFocus();
  expect(navigate).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', {name: 'Other'}));
  expect(navigate).toHaveBeenCalledWith('agistack.agent-runtime:chat');
});
