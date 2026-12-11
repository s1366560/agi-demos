import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { ObservabilityPanel } from '@/components/ObservabilityPanel';
import { WorkspaceSwitcher } from '@/components/WorkspaceSwitcher';
import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

describe('Stage 5 Ecosystem, Multi-Workspace & Observability', () => {
  afterEach(() => {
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

    vi.spyOn(apiClient, 'getTelemetrySummary').mockResolvedValue({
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
    vi.spyOn(apiClient, 'getCapabilities').mockResolvedValue({
      lsp_active: true,
      lsp_language: 'rust',
      lsp_command: 'rust-analyzer',
      detected_languages: ['rust (rust-analyzer)'],
      docker_available: true,
      sandbox_backend: 'local',
      browser_mounted: false,
      cua_mounted: false,
      vector_index_enabled: true,
      dynamic_providers: ['lsp'],
    });
    const listAuditSpy = vi.spyOn(apiClient, 'listAuditEntries').mockResolvedValue([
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
    const distillSpy = vi.spyOn(apiClient, 'distillSession').mockResolvedValue({
      session_id: 'sess-obs-1',
      memories_saved: 2,
      graph_edges_upserted: 1,
      skipped: false,
      rationale: 'Distilled architecture decisions via structured tool calls',
      latency_ms: 180,
    });

    render(<ObservabilityPanel />);

    await waitFor(() => {
      expect(screen.getByTestId('kv-cache-rate')).toHaveTextContent('75.0%');
    });
    expect(screen.getByText('LSP: rust')).toBeInTheDocument();
    expect(screen.getByText('Docker: available')).toBeInTheDocument();
    expect(screen.getByText('Hybrid Vector Index: enabled')).toBeInTheDocument();
    expect(screen.getByText('anthropic:claude-sonnet-4-20250514')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Model Route' }));
    await waitFor(() => {
      expect(listAuditSpy).toHaveBeenCalledWith({ kind: 'model_route', limit: 100 });
    });

    fireEvent.click(screen.getByRole('button', { name: /Distill Active Session/i }));
    await waitFor(() => {
      expect(distillSpy).toHaveBeenCalledWith('sess-obs-1');
      expect(screen.getByTestId('distill-outcome')).toHaveTextContent(
        'Saved 2 memories, upserted 1 graph facts (180ms)',
      );
    });
  });

  it('WorkspaceSwitcher uses inline browser switcher and native Electron dialog when available', async () => {
    vi.spyOn(apiClient, 'getWorkspaceInfo').mockResolvedValue({
      current_root: '/repos/alpha',
      folders: [{ path: '/repos/alpha', name: 'alpha', is_primary: true }],
      recent_workspaces: ['/repos/alpha', '/repos/beta'],
      workspaces: [
        {
          primary_root: '/repos/alpha',
          name: 'alpha',
          folders: [{ path: '/repos/alpha', name: 'alpha', is_primary: true }],
        },
        {
          primary_root: '/repos/beta',
          name: 'beta',
          folders: [{ path: '/repos/beta', name: 'beta', is_primary: true }],
        },
      ],
    });
    const switchSpy = vi.spyOn(apiClient, 'switchWorkspace').mockResolvedValue({
      current_root: '/repos/beta',
      folders: [{ path: '/repos/beta', name: 'beta', is_primary: true }],
      recent_workspaces: ['/repos/beta', '/repos/alpha'],
      workspaces: [
        {
          primary_root: '/repos/beta',
          name: 'beta',
          folders: [{ path: '/repos/beta', name: 'beta', is_primary: true }],
        },
      ],
      skills_count: 2,
      workflows_count: 1,
      rules_count: 1,
      lsp_active: true,
      lsp_language: 'typescript',
    });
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
      expect(switchSpy).toHaveBeenCalledWith({ path: '/repos/beta' });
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
      expect(switchSpy).toHaveBeenCalledWith({ path: '/repos/gamma' });
    });
    expect(onError).not.toHaveBeenCalled();
  });

  it('McpSettingsPanel renders Runtime Capabilities & Sandbox Status badges', async () => {
    vi.spyOn(apiClient, 'listMcpServers').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listSettings').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listSkills').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listProjectRules').mockResolvedValue([]);
    vi.spyOn(apiClient, 'getCapabilities').mockResolvedValue({
      lsp_active: false,
      lsp_language: null,
      lsp_command: null,
      detected_languages: [],
      docker_available: false,
      sandbox_backend: 'local',
      browser_mounted: true,
      cua_mounted: false,
      vector_index_enabled: true,
      dynamic_providers: ['browser'],
    });

    render(<McpSettingsPanel />);

    await waitFor(() => {
      expect(screen.getByTestId('capabilities-summary')).toBeInTheDocument();
    });
    expect(screen.getByText('local sandbox')).toBeInTheDocument();
    expect(screen.getByText('Browser: mounted')).toBeInTheDocument();
    expect(screen.getByText('Hybrid Vector Index: on')).toBeInTheDocument();
  });
});
