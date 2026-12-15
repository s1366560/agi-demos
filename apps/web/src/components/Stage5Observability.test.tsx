import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { ObservabilityPanel } from '@agistack/observability-ui';
import { WorkspaceSwitcher } from '@/components/WorkspaceSwitcher';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: 'OK',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

describe('Stage 5 Ecosystem, Multi-Workspace & Observability', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
    delete window.agistackDesktop;
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('ObservabilityPanel renders KV-cache hit rate, capabilities matrix, audit filtering, and Agent-First distillation', async () => {
    act(() => {
      useSessionStore.getState().setActiveSession('sess-obs-1');
    });

    const auditUrls: string[] = [];
    const distillUrls: string[] = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.observability/summary') {
        return jsonRes({
          total_sessions: 3,
          total_turns: 11,
          prompt_tokens: 4000,
          completion_tokens: 900,
          cached_tokens: 3000,
          cache_write_tokens: 500,
          kv_cache_hit_rate: 0.75,
          audit_events_count: 2,
          dynamic_providers: ['lsp'],
        });
      }
      if (url === '/api/v1/p/agistack.lsp/status') {
        return jsonRes({
          active: true,
          language: 'rust',
          command: 'rust-analyzer',
          detected_languages: ['rust (rust-analyzer)'],
        });
      }
      if (url === '/api/v1/p/agistack.tools-workspace/status') {
        return jsonRes({ sandbox_backend: 'local', docker_available: true });
      }
      if (url === '/api/v1/p/agistack.browser/status') {
        return jsonRes({ connected: false });
      }
      if (url === '/api/v1/p/agistack.cua/status') {
        return jsonRes({ mounted: false });
      }
      if (url.startsWith('/api/v1/p/agistack.observability/audit')) {
        auditUrls.push(url);
        return jsonRes([
          {
            id: 'aud-1',
            kind: 'model_route',
            session_id: null,
            agent_id: 'auto-broker',
            tool_name: 'route_request',
            verdict: 'anthropic:claude-sonnet-4-20250514',
            rationale: 'Selected vision-capable target for screenshot analysis',
            latency_ms: 42,
            payload: {},
            created_at_ms: 1700000000000,
          },
        ]);
      }
      if (url === '/api/v1/p/agistack.memory-graph/distill/sess-obs-1' && method === 'POST') {
        distillUrls.push(url);
        return jsonRes({
          session_id: 'sess-obs-1',
          memories_saved: 2,
          graph_edges_upserted: 1,
          skipped: false,
          rationale: 'Distilled architecture decisions via structured tool calls',
          latency_ms: 180,
        });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const sdk = createPluginUiSdk('agistack.observability', {
      getPrincipal: () => ({ user_id: 'u', tenant_id: 't', role: 'member', email: '',
        auth_method: 'jwt', permissions: ['agistack.memory-graph:write'] }),
      getActivePlugins: () => ['agistack.observability', 'agistack.memory-graph', 'agistack.lsp',
        'agistack.tools-workspace', 'agistack.browser', 'agistack.cua'],
      navigate: vi.fn(), notify: vi.fn(),
    });
    render(<ObservabilityPanel sdk={sdk} />);

    await waitFor(() => {
      expect(screen.getByTestId('kv-cache-rate')).toHaveTextContent('75.0%');
    });
    expect(screen.getByText('LSP: rust')).toBeInTheDocument();
    expect(screen.getByText('Docker: available')).toBeInTheDocument();
    expect(screen.getByText('Hybrid Vector Index: enabled')).toBeInTheDocument();
    expect(screen.getByText('anthropic:claude-sonnet-4-20250514')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Model Route' }));
    await waitFor(() => {
      expect(auditUrls).toContain('/api/v1/p/agistack.observability/audit?limit=100&kind=model_route');
    });

    fireEvent.click(screen.getByRole('button', { name: /Distill Active Session/i }));
    await waitFor(() => {
      expect(distillUrls).toEqual(['/api/v1/p/agistack.memory-graph/distill/sess-obs-1']);
      expect(screen.getByTestId('distill-outcome')).toHaveTextContent(
        'Saved 2 memories, upserted 1 graph facts (180ms)',
      );
    });
  });

  it('WorkspaceSwitcher uses inline browser switcher and native Electron dialog when available', async () => {
    const switchPayloads: unknown[] = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.dev-workspace/workspace' && method === 'GET') {
        return jsonRes({
          current_root: '/repos/alpha',
          recent_workspaces: ['/repos/alpha', '/repos/beta'],
        });
      }
      if (url === '/api/v1/p/agistack.dev-workspace/workspace/switch' && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as { path: string };
        switchPayloads.push(body);
        return jsonRes({
          current_root: body.path,
          recent_workspaces: [body.path, '/repos/alpha'],
        });
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const onSwitched = vi.fn();
    const onError = vi.fn();

    render(<WorkspaceSwitcher onSwitched={onSwitched} onError={onError} />);

    await waitFor(() => {
      expect(screen.getByText('alpha')).toBeInTheDocument();
    });

    // Browser mode: open inline picker and select recent workspace
    fireEvent.click(screen.getByRole('button', { name: /Open/i }));
    fireEvent.click(screen.getByRole('button', { name: 'beta' }));
    await waitFor(() => {
      expect(switchPayloads).toContainEqual({ path: '/repos/beta' });
      expect(onSwitched).toHaveBeenCalledTimes(1);
    });

    // Electron Desktop mode: clicking Open invokes native folder picker
    const pickWorkspace = vi.fn().mockResolvedValue('/repos/gamma');
    window.agistackDesktop = {
      getInfo: vi.fn(),
      openExternal: vi.fn(),
      pickWorkspace,
    };
    fireEvent.click(screen.getByRole('button', { name: /Open/i }));
    await waitFor(() => {
      expect(pickWorkspace).toHaveBeenCalledTimes(1);
      expect(switchPayloads).toContainEqual({ path: '/repos/gamma' });
    });
    expect(onError).not.toHaveBeenCalled();
  });

  it('McpSettingsPanel renders Runtime Capabilities & Sandbox Status badges', async () => {
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === '/api/v1/p/agistack.mcp/servers') return jsonRes([]);
      if (url === '/api/v1/ui/assembly') {
        return jsonRes({
          active_plugins: [],
          views: [],
          slots: [],
          commands: [],
          settings_sections: [],
        });
      }
      if (url === '/api/v1/p/agistack.skills-rules/skills') return jsonRes([]);
      if (url === '/api/v1/p/agistack.skills-rules/rules') return jsonRes([]);
      if (url === '/api/v1/p/agistack.lsp/status') return jsonRes({ active: false });
      if (url === '/api/v1/p/agistack.tools-workspace/status') {
        return jsonRes({ sandbox_backend: 'local', docker_available: false });
      }
      if (url === '/api/v1/p/agistack.browser/status') return jsonRes({ connected: true });
      if (url === '/api/v1/p/agistack.cua/status') return jsonRes({ mounted: false });
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    render(<McpSettingsPanel />);

    await waitFor(() => {
      expect(screen.getByTestId('capabilities-summary')).toBeInTheDocument();
    });
    expect(screen.getByText('local sandbox')).toBeInTheDocument();
    expect(screen.getByText('Browser: mounted')).toBeInTheDocument();
    expect(screen.getByText('Hybrid Vector Index: on')).toBeInTheDocument();
  });
});
