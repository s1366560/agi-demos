import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChatWorkbench } from '@/components/ChatWorkbench';
import { CommandPalette } from '@/components/CommandPalette';
import { MarkdownBody } from '@/components/MarkdownBody';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { ToolCard } from '@/components/ToolCard';
import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

describe('Stage 4 Local Developer Workbench', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('MarkdownBody renders fenced code copy button, tables, and local image lightbox', () => {
    const md = [
      '## Release Check',
      '',
      '```rust',
      'fn main() { println!("hi"); }',
      '```',
      '',
      '| Crate | Status |',
      '| --- | --- |',
      '| agistack-core | wasm32 |',
      '',
      'Screenshot attached: [image:att-local-42]',
    ].join('\n');

    render(<MarkdownBody text={md} />);

    expect(screen.getByText('Release Check')).toBeInTheDocument();
    expect(screen.getByText('rust')).toBeInTheDocument();
    expect(screen.getByText('agistack-core')).toBeInTheDocument();

    const copyBtn = screen.getByRole('button', { name: /Copy/i });
    fireEvent.click(copyBtn);
    expect(screen.getByRole('button', { name: /Copied/i })).toBeInTheDocument();

    // Open local image preview lightbox
    const thumbBtn = screen.getByRole('button', { name: /att-local-42/i });
    fireEvent.click(thumbBtn);
    const dialog = screen.getByRole('dialog', { name: /Image preview att-local-42/i });
    expect(dialog).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Close/i }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('CommandPalette filters commands and executes selected action via Enter', () => {
    const onClose = vi.fn();
    const runPlan = vi.fn();
    const runFork = vi.fn();

    render(
      <CommandPalette
        open
        onClose={onClose}
        actions={[
          { id: 'plan', group: 'Mode', label: 'Switch to Plan Mode', run: runPlan },
          { id: 'fork', group: 'Session', label: 'Fork Active Session', run: runFork },
        ]}
      />,
    );

    const filterInput = screen.getByLabelText('Filter commands');
    fireEvent.change(filterInput, { target: { value: 'fork' } });
    expect(screen.queryByText('Switch to Plan Mode')).not.toBeInTheDocument();
    expect(screen.getByText('Fork Active Session')).toBeInTheDocument();

    fireEvent.keyDown(filterInput, { key: 'Enter' });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(runFork).toHaveBeenCalledTimes(1);
    expect(runPlan).not.toHaveBeenCalled();
  });

  it('ToolCard toggles expandable JSON payload inspector', () => {
    render(
      <ToolCard
        card={{
          call_id: 'call-9',
          name: 'bash',
          turn: 2,
          step: 1,
          status: 'succeeded',
          is_error: false,
          view: {
            card: 'terminal',
            title: 'Run tests',
            command: 'cargo test',
            exit_code: 0,
          },
        }}
      />,
    );

    expect(screen.queryByTestId('tool-card-details-call-9')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Inspect details for bash/i }));
    expect(screen.getByTestId('tool-card-details-call-9')).toHaveTextContent('"call_id": "call-9"');
  });

  it('ChatWorkbench supports @file autocomplete, /plan slash command, and Lineage popover', async () => {
    const onChangeExecutionMode = vi.fn();
    const onSelectSession = vi.fn();

    vi.spyOn(apiClient, 'searchWorkspaceFiles').mockResolvedValue([
      { path: 'crates/harness/src/lib.rs', is_dir: false, size_bytes: 2048 },
    ]);
    vi.spyOn(apiClient, 'getSessionLineage').mockResolvedValue({
      session_id: 'sess-child',
      parent_session_id: 'sess-root',
      ancestors: ['sess-root'],
      children: ['sess-grandchild'],
      inherited_event_count: 4,
    });

    const store = useSessionStore.getState();
    store.setActiveSession('sess-child');

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onChangeExecutionMode={onChangeExecutionMode}
        onSelectSession={onSelectSession}
      />,
    );

    // 1. @file autocomplete
    const input = screen.getByPlaceholderText(/Ask AGI Stack/i);
    fireEvent.change(input, { target: { value: 'Check @crates/h' } });
    await waitFor(() => expect(screen.getByTestId('at-file-popover')).toBeInTheDocument());
    fireEvent.click(screen.getByText('crates/harness/src/lib.rs'));
    expect(input).toHaveValue('Check @crates/harness/src/lib.rs ');

    // 2. /plan slash command
    fireEvent.change(input, { target: { value: '/plan' } });
    expect(screen.getByTestId('slash-popover')).toBeInTheDocument();
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(onChangeExecutionMode).toHaveBeenCalledWith('plan');
    expect(input).toHaveValue('');

    // 3. Session lineage popover
    fireEvent.click(screen.getByRole('button', { name: 'Session lineage' }));
    await waitFor(() => expect(screen.getByText('sess-root')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: 'sess-root' }));
    expect(onSelectSession).toHaveBeenCalledWith('sess-root');
  });

  it('McpSettingsPanel displays Project Rules, Rescan Workspace, and live LLM Test Connection', async () => {
    vi.spyOn(apiClient, 'listMcpServers').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listSkills').mockResolvedValue([]);
    vi.spyOn(apiClient, 'listProjectRules').mockResolvedValue([
      { name: 'AGENTS.md', path: '/workspace/AGENTS.md', byte_len: 4200 },
    ]);
    vi.spyOn(apiClient, 'listSettings').mockResolvedValue([
      {
        namespace: 'llm',
        title: 'LLM Provider',
        description: 'Live model settings',
        json_schema: {
          type: 'object',
          properties: {
            provider: { type: 'string', enum: ['local', 'ollama', 'openai'] },
            base_url: { type: 'string' },
            model: { type: 'string' },
          },
        },
        current_value: { provider: 'ollama', base_url: 'http://127.0.0.1:11434/v1', model: 'llama3.2' },
      },
    ]);
    const reloadSpy = vi
      .spyOn(apiClient, 'reloadWorkspaceExtensions')
      .mockResolvedValue({ skills_count: 2, workflows_count: 1, rules_count: 1 });
    const probeSpy = vi.spyOn(apiClient, 'testLlmConnection').mockResolvedValue({
      ok: true,
      provider: 'ollama',
      model: 'llama3.2',
      latency_ms: 14,
      message: 'Connected (2 models discovered).',
      available_models: ['llama3.2', 'qwen2.5-coder'],
    });

    render(<McpSettingsPanel />);

    await waitFor(() => expect(screen.getByText(/AGENTS\.md \(4200 B\)/)).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Rescan Workspace/i }));
    await waitFor(() => expect(reloadSpy).toHaveBeenCalledTimes(1));

    fireEvent.click(screen.getByRole('button', { name: /Test Connection/i }));
    await waitFor(() => expect(probeSpy).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByTestId('llm-probe-result')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'qwen2.5-coder' }));
    expect(screen.getByLabelText('model')).toHaveValue('qwen2.5-coder');
  });
});
