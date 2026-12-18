import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { WorkspacePortsProvider, type WorkspacePorts } from '../ports';
import { createFileClient } from '../fileClient';
import { TerminalTabSlot } from './TerminalDockTab';

const pty = vi.hoisted(() => ({
  onInput: (_text: string) => {},
  write: vi.fn(),
  dispose: vi.fn(),
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    cols = 109;
    rows = 37;
    options = {};
    loadAddon() {}
    open() {}
    focus() {}
    onData(fn: typeof pty.onInput) { pty.onInput = fn; return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    resize() {}
    write = pty.write;
    dispose = pty.dispose;
  },
}));
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const term = {
  session_id: 's1', terminal_id: 'term-42', cwd: '/workspace', shell: '/bin/sh',
  cols: 100, rows: 24, created_at_ms: 1, alive: true,
};

function setup(create = async () => term) {
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/terminals' && init?.method === 'POST') return create();
    if (path === '/terminals/term-42?session_id=s1' && init?.method === 'DELETE') return {};
    if (path === '/terminals?session_id=s1') return [term];
    if (path === '/terminals?session_id=s2') return [];
    throw new Error('Unexpected operation');
  });
  const { sdk } = createTestUiSdk('agistack.dev-workspace', { fetch });
  const send = vi.fn();
  const close = vi.fn();
  const terminal = vi.fn<WorkspacePorts['terminal']>((_id, receive, status) => ({
    connect() {
      status(true);
      receive({ type: 'output', data: 'replay' });
    },
    send, close,
  }));
  const ports = { files: createFileClient(sdk), mcp: null, terminal, openFolder: vi.fn() };
  const update = vi.fn();
  const tab = (sessionId = 's1', terminalId?: string, visible = true) =>
    <WorkspacePortsProvider value={ports}>
      <TerminalTabSlot sdk={sdk} sessionId={sessionId} scope="session_maybe" config={null}
        inject={() => () => {}} outlet={() => null}
        props={{ id: 'test', revision: 1, visible, update, params: { terminalId } }} />
    </WorkspacePortsProvider>;
  return { tab, fetch, update, terminal, send, close };
}

it('requires explicit selection, reconnects the bound PTY and only terminates on request', async () => {
  const { tab, fetch, update, terminal, send, close } = setup();
  const ui = render(tab());
  const select = await screen.findByTestId('terminal-select');
  expect(terminal).not.toHaveBeenCalled();
  fireEvent.change(select, { target: { value: term.terminal_id } });
  expect(update).toHaveBeenCalledWith(expect.objectContaining({
    params: { terminalId: 'term-42' }, contentId: 'term-42',
  }));
  ui.rerender(tab('s1', 'term-42'));
  await waitFor(() => expect(pty.write).toHaveBeenCalledWith('replay'));
  expect(terminal).toHaveBeenCalledWith('term-42', expect.any(Function), expect.any(Function), 's1');
  expect(send).toHaveBeenCalledWith({ type: 'resize', cols: 109, rows: 37 });
  pty.onInput('pwd\r');
  expect(send).toHaveBeenCalledWith({ type: 'input', data: 'pwd\r' });
  ui.rerender(tab('s1', 'term-42', false));
  expect(close).toHaveBeenCalledTimes(1);
  expect(pty.dispose).toHaveBeenCalledTimes(1);
  ui.rerender(tab('s2', 'term-42'));
  await waitFor(() => expect(fetch.mock.calls.some(([path]) => path === '/terminals?session_id=s2')).toBe(true));
  expect(terminal).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls.every(([, init]) => !init?.method)).toBe(true);
  ui.rerender(tab('s1', 'term-42'));
  await waitFor(() => expect(pty.write).toHaveBeenCalledTimes(2));
  fireEvent.click(screen.getByTestId('terminal-terminate'));
  await waitFor(() => expect(fetch).toHaveBeenCalledWith(
    '/terminals/term-42?session_id=s1', expect.objectContaining({ method: 'DELETE' })));
});

it('never binds a late create result into a different session', async () => {
  let finish!: (value: typeof term) => void;
  const { tab, fetch, update, terminal } = setup(() => new Promise(resolve => { finish = resolve; }));
  const ui = render(tab());
  await screen.findByTestId('terminal-select');
  fireEvent.click(screen.getByTestId('terminal-create'));
  const post = fetch.mock.calls.find(([, init]) => init?.method === 'POST');
  expect(JSON.parse(String(post?.[1]?.body))).toEqual({ session_id: 's1', cwd: null, cols: null, rows: 24 });
  ui.rerender(tab('s2'));
  await act(async () => finish(term));
  expect(update).not.toHaveBeenCalled();
  expect(terminal).not.toHaveBeenCalled();
});

it('does not start a shell for a missing persisted PTY', async () => {
  const { tab, fetch, terminal } = setup();
  render(tab('s2', 'missing'));
  await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('terminal.missing'));
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls[0][0]).toBe('/terminals?session_id=s2');
  expect(fetch.mock.calls[0][1]?.method).toBeUndefined();
  expect(terminal).not.toHaveBeenCalled();
});

it('offers a new terminal after shell exit while keeping the final output readable', async () => {
  const { tab, terminal, send } = setup();
  render(tab('s1', 'term-42'));
  await waitFor(() => expect(pty.write).toHaveBeenCalledWith('replay'));
  expect(screen.queryByTestId('terminal-create')).toBeNull();
  act(() => terminal.mock.calls[0][1]({ type: 'exit', message: 'Done' }));
  expect(screen.getByTestId('terminal-create')).toBeEnabled();
  expect(screen.getByTestId('pty-output')).toHaveAttribute('data-status', 'exited');
  pty.onInput('ls\r');
  expect(send).not.toHaveBeenCalledWith(expect.objectContaining({ type: 'input' }));
});
