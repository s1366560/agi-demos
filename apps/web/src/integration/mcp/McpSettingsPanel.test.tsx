import { render } from '@/integration/render';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { McpSettingsPanel } from '@/integration/views';

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: 'OK',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

describe('McpSettingsPanel', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it('connects, reloads, and removes dynamic MCP servers via scoped plugin routes and renders canonical toggle switches', async () => {
    let listCount = 0;
    const reloadedNames: string[] = [];
    const addedPayloads: unknown[] = [];
    const deletedNames: string[] = [];
    const skillToggleCalls: Array<{ name: string; body: unknown }> = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url === '/api/v1/p/agistack.mcp/servers' && method === 'GET') {
        listCount += 1;
        if (listCount === 1) {
          return jsonRes([
            {
              name: 'docs',
              transport: 'http',
              enabled: true,
              call_timeout_ms: 30000,
              tool_count: 3,
            },
          ]);
        }
        return jsonRes([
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
      }
      if (url === '/api/v1/p/agistack.mcp/servers' && method === 'POST') {
        addedPayloads.push(JSON.parse(String(init?.body ?? '{}')));
        return jsonRes({
          name: 'github',
          transport: 'stdio',
          enabled: true,
          call_timeout_ms: 30000,
          tool_count: 5,
        });
      }
      if (url === '/api/v1/p/agistack.mcp/servers/docs/reload' && method === 'POST') {
        reloadedNames.push('docs');
        return jsonRes({ name: 'docs', tool_count: 3 });
      }
      if (url === '/api/v1/p/agistack.mcp/servers/docs' && method === 'DELETE') {
        deletedNames.push('docs');
        return jsonRes({ removed: true, name: 'docs' });
      }
      if (url === '/api/v1/ui/assembly' && method === 'GET') {
        return jsonRes({
          active_plugins: ['agistack.mcp'],
          views: [],
          slots: [],
          commands: [],
          settings_sections: [
            {
              plugin_id: 'demo.flags',
              plugin_name: 'Demo Flags',
              description: 'Boolean toggle test',
              scope: 'tenant',
              category: 'extensions',
              schema: { type: 'object', properties: { strict_mode: { type: 'boolean' } } },
              ui_schema: {},
              secret_fields: [],
              value: { strict_mode: true },
              settings_view: null,
              settings_asset_url: null,
            },
          ],
        });
      }
      if (url === '/api/v1/p/agistack.skills-rules/skills' && method === 'GET') {
        return jsonRes([
          {
            name: 'rust-audit',
            description: 'Rust audit skill',
            source_scope: 'project',
            enabled: true,
            resources: [],
          },
        ]);
      }
      if (url === '/api/v1/p/agistack.skills-rules/skills/rust-audit' && method === 'PUT') {
        const body = JSON.parse(String(init?.body ?? '{}'));
        skillToggleCalls.push({ name: 'rust-audit', body });
        return jsonRes({
          name: 'rust-audit',
          description: 'Rust audit skill',
          source_scope: 'project',
          enabled: Boolean(body.enabled),
          resources: [],
        });
      }
      if (url === '/api/v1/p/agistack.skills-rules/rules' && method === 'GET') {
        return jsonRes([]);
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const { container } = render(<McpSettingsPanel />);

    await waitFor(() => expect(screen.getByText('docs')).toBeInTheDocument());
    expect(screen.getByText(/http · 3 tools/i)).toBeInTheDocument();

    // Verify canonical pill toggle markup (.toggle-switch-labeled + .toggle-track + .toggle-thumb)
    const toggleLabels = container.querySelectorAll('label.toggle-switch.toggle-switch-labeled');
    expect(toggleLabels.length).toBeGreaterThanOrEqual(2);
    for (const label of Array.from(toggleLabels)) {
      expect(label.querySelector('.toggle-track .toggle-thumb')).not.toBeNull();
    }

    fireEvent.click(screen.getByLabelText('Enable skill rust-audit'));
    await waitFor(() =>
      expect(skillToggleCalls).toEqual([{ name: 'rust-audit', body: { enabled: false } }]),
    );

    fireEvent.click(screen.getByRole('button', { name: /Reload/i }));
    await waitFor(() => expect(reloadedNames).toEqual(['docs']));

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
      expect(addedPayloads).toEqual([
        {
          name: 'github',
          transport: 'stdio',
          command: 'npx',
          args: ['-y', '@modelcontextprotocol/server-github'],
          url: null,
          bearer_token: null,
          call_timeout_ms: 30000,
        },
      ]),
    );

    const removeButtons = screen.getAllByRole('button', { name: /Remove/i });
    fireEvent.click(removeButtons[0]);
    await waitFor(() => expect(deletedNames).toEqual(['docs']));
    expect(listCount).toBeGreaterThanOrEqual(2);
  });
});
