import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { McpSettingsPanel } from './McpSettingsPanel';

afterEach(cleanup);

it('keeps MCP independent of disabled workspace, model and capability providers', async () => {
  const fetch = vi.fn(async (_path: string) => [{ name: 'local docs', transport: 'stdio', enabled: true, tool_count: 3 }]);
  const { sdk } = createTestUiSdk('agistack.mcp', { fetch });
  render(<McpSettingsPanel sdk={sdk} />);
  expect(await screen.findByText('local docs')).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path).sort()).toEqual(['/capabilities', '/servers']);
  expect(await screen.findByRole('alert')).toHaveTextContent('Management access unconfirmed');
  expect(screen.queryByRole('button', {name: 'Connect MCP'})).toBeNull();
  expect(screen.queryByRole('button', {name: 'Remove'})).toBeNull();
  expect(screen.queryByTestId('capabilities-summary')).toBeNull();
  expect(screen.queryByText('Test Connection')).toBeNull();
  expect(screen.queryByText('Rescan Workspace')).toBeNull();
});

it('filters callers by supported transport and removes writes immediately after capability changes', async () => {
  let can_manage = true;
  const host = createTestUiSdk('agistack.mcp', {
    fetch: async path => path === '/capabilities'
      ? { can_manage, transports: ['http', 'ws', 'invalid'], execd_modes: [] }
      : [{ name: 'docs', transport: 'http', enabled: true, tool_count: 3 }],
  });
  render(<McpSettingsPanel sdk={host.sdk} />);
  const select = await screen.findByLabelText('MCP transport');
  expect(Array.from(select.querySelectorAll('option'), o => o.value)).toEqual(['http', 'ws']);
  expect(screen.queryByLabelText('MCP command')).toBeNull();
  fireEvent.change(screen.getByLabelText('MCP server name'), {target: {value: 'before-revocation'}});
  fireEvent.change(screen.getByLabelText('MCP URL'), {target: {value: 'https://example.test/mcp'}});
  fireEvent.change(screen.getByLabelText('MCP bearer token'), {target: {value: 'test-only'}});
  fireEvent.change(select, {target: {value: 'ws'}});
  expect(screen.getByLabelText('MCP bearer token')).toHaveValue('');
  can_manage = false;
  await act(async () => host.setScope({capabilityGeneration: 2}));
  expect(screen.getByText('docs')).toBeInTheDocument();
  expect(screen.getByText('Server list is read-only')).toBeInTheDocument();
  expect(screen.queryByLabelText('MCP transport')).toBeNull();
  expect(screen.queryByRole('button', {name: 'Reload'})).toBeNull();
  expect(screen.queryByRole('button', {name: 'Remove'})).toBeNull();
  can_manage = true;
  await act(async () => host.setScope({capabilityGeneration: 3}));
  expect(screen.getByLabelText('MCP server name')).toHaveValue('');
  expect(screen.getByLabelText('MCP URL')).toHaveValue('');
});

it('does not let a previous MCP grant complete into a new editor', async () => {
  let finish!: (data: unknown) => void;
  const host = createTestUiSdk('agistack.mcp', {
    fetch: async (path, init) => {
      if (path === '/capabilities') return { can_manage: true, transports: ['http'], execd_modes: [] };
      if (init?.method === 'POST') return new Promise(resolve => { finish = resolve; });
      return [];
    },
  });
  const { rerender } = render(<McpSettingsPanel sdk={host.sdk} />);
  fireEvent.change(await screen.findByLabelText('MCP server name'), {target: {value: 'old'}});
  fireEvent.change(screen.getByLabelText('MCP URL'), {target: {value: 'https://example.test/mcp'}});
  fireEvent.click(screen.getByRole('button', {name: 'Connect MCP'}));
  const next = createTestUiSdk('agistack.mcp', {
    fetch: async path => path === '/capabilities' ? { can_manage: true, transports: ['http'], execd_modes: [] } : [],
  });
  rerender(<McpSettingsPanel sdk={next.sdk} />);
  expect(await screen.findByLabelText('MCP server name')).toBeEnabled();
  fireEvent.change(screen.getByLabelText('MCP server name'), {target: {value: 'new'}});
  await act(async () => finish({ name: 'old', tool_count: 3 }));
  expect(screen.getByLabelText('MCP server name')).toHaveValue('new');
  expect(screen.queryByRole('status')).toBeNull();
});

it('disables connection fields and ignores the initial server list after connecting', async () => {
  let initial!: (data: unknown) => void;
  let connect!: (data: unknown) => void;
  let lists = 0;
  const server = { name: 'fresh', transport: 'http', enabled: true, tool_count: 3 };
  const { sdk } = createTestUiSdk('agistack.mcp', {
    fetch: async (path, init) => {
      if (path === '/capabilities') return { can_manage: true, transports: ['http', 'ws'], execd_modes: [] };
      if (init?.method === 'POST') return new Promise(resolve => { connect = resolve; });
      if (!lists++) return new Promise(resolve => { initial = resolve; });
      return [server];
    },
  });
  render(<McpSettingsPanel sdk={sdk} />);
  const name = await screen.findByLabelText('MCP server name');
  const url = screen.getByLabelText('MCP URL');
  const token = screen.getByLabelText('MCP bearer token');
  fireEvent.change(name, {target: {value: 'fresh'}});
  fireEvent.change(url, {target: {value: 'https://example.test/mcp'}});
  fireEvent.change(token, {target: {value: 'test-only'}});
  fireEvent.click(screen.getByRole('button', {name: 'Connect MCP'}));
  for (const field of [name, url, token, screen.getByLabelText('MCP transport')]) {
    expect(field).toBeDisabled();
  }
  expect(token).toHaveValue('');
  await act(async () => connect(server));
  expect(name).toBeEnabled();
  expect(screen.getByText('fresh')).toBeVisible();
  expect(screen.getByText('1 server · 3 tools')).toBeVisible();
  await act(async () => initial([]));
  expect(screen.getByText('fresh')).toBeVisible();
});
