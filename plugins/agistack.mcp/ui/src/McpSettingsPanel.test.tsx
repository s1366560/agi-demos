import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { render, screen } from '@testing-library/react';
import { McpSettingsPanel } from './McpSettingsPanel';

it('keeps MCP independent of disabled workspace, model and capability providers', async () => {
  const fetch = vi.fn(async (_path: string) => [{ name: 'local docs', transport: 'stdio', enabled: true, tool_count: 3 }]);
  const { sdk } = createTestUiSdk('agistack.mcp', { fetch });
  render(<McpSettingsPanel sdk={sdk} />);
  expect(await screen.findByText('local docs')).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/servers']);
  expect(screen.queryByTestId('capabilities-summary')).toBeNull();
  expect(screen.queryByText('Test Connection')).toBeNull();
  expect(screen.queryByText('Rescan Workspace')).toBeNull();
});
