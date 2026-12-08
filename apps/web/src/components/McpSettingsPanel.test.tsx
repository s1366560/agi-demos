import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { apiClient } from '@/services/apiClient';

describe('McpSettingsPanel', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('connects, reloads, and removes dynamic MCP servers via API', async () => {
    const listMcp = vi
      .spyOn(apiClient, 'listMcpServers')
      .mockResolvedValueOnce([
        {
          name: 'docs',
          transport: 'http',
          enabled: true,
          call_timeout_ms: 30000,
          tool_count: 3,
        },
      ])
      .mockResolvedValue([
        {
          name: 'docs',
          transport: 'http',
          enabled: true,
          call_timeout_ms: 30000,
          tool_count: 3,
        },
        {
          name: 'github',
          transport: 'stdio',
          enabled: true,
          call_timeout_ms: 30000,
          tool_count: 5,
        },
      ]);
    vi.spyOn(apiClient, 'listSettings').mockResolvedValue([]);
    const addMcp = vi.spyOn(apiClient, 'addMcpServer').mockResolvedValue({
      name: 'github',
      transport: 'stdio',
      enabled: true,
      call_timeout_ms: 30000,
      tool_count: 5,
    });
    const reloadMcp = vi
      .spyOn(apiClient, 'reloadMcpServer')
      .mockResolvedValue({ reloaded: true, name: 'docs', tool_count: 3 });
    const deleteMcp = vi
      .spyOn(apiClient, 'deleteMcpServer')
      .mockResolvedValue({ removed: true, name: 'docs' });

    render(<McpSettingsPanel />);

    await waitFor(() => expect(screen.getByText('docs')).toBeInTheDocument());
    expect(screen.getByText(/http · 3 tools/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Reload/i }));
    await waitFor(() => expect(reloadMcp).toHaveBeenCalledWith('docs'));

    fireEvent.change(screen.getByLabelText('MCP server name'), {
      target: { value: 'github' },
    });
    fireEvent.change(screen.getByLabelText('MCP command'), {
      target: { value: 'npx' },
    });
    fireEvent.change(screen.getByLabelText('MCP args'), {
      target: { value: '-y @modelcontextprotocol/server-github' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Connect MCP/i }));

    await waitFor(() =>
      expect(addMcp).toHaveBeenCalledWith({
        name: 'github',
        transport: 'stdio',
        command: 'npx',
        args: ['-y', '@modelcontextprotocol/server-github'],
        url: null,
        bearer_token: null,
        call_timeout_ms: 30000,
      }),
    );

    const removeButtons = screen.getAllByRole('button', { name: /Remove/i });
    fireEvent.click(removeButtons[0]);
    await waitFor(() => expect(deleteMcp).toHaveBeenCalledWith('docs'));
    expect(listMcp).toHaveBeenCalled();
  });
});
