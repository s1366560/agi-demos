import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChatWorkbench } from '@/components/ChatWorkbench';
import { useSessionStore } from '@/stores/sessionStore';

describe('ChatWorkbench', () => {
  afterEach(() => {
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('renders HITL awaiting_human banner, usage metrics, and submits messages', () => {
    const onSend = vi.fn();
    const onSteer = vi.fn();
    const onCancel = vi.fn();
    const onFork = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-hitl');
    store.setPresets([
      {
        id: 'default',
        name: 'default',
        display_name: 'AGI Stack General',
        model: 'gpt-4o',
        max_iterations: 24,
        can_spawn: true,
        allowed_tools: ['*'],
      },
    ]);
    store.hydrateSession(
      'sess-hitl',
      [
        {
          seq: 1,
          timestamp_ms: 1700000000000,
          event_type: 'user_message',
          text: 'Deploy release build',
          payload: { type: 'user_message' },
        },
      ],
      {
        session_id: 'sess-hitl',
        event_count: 1,
        active_surface_count: 1,
        current_turn: 1,
        total_usage: {
          prompt_tokens: 400,
          completion_tokens: 60,
          cached_tokens: 200,
          cache_write_tokens: 45,
        },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: ['call-deploy'],
        last_turn_end_reason: 'awaiting_human',
      },
    );

    render(
      <ChatWorkbench
        onSend={onSend}
        onSteer={onSteer}
        onCancel={onCancel}
        onFork={onFork}
      />,
    );

    expect(screen.getByRole('alert')).toHaveTextContent(/call-deploy/);
    expect(screen.getByText('Deploy release build')).toBeInTheDocument();
    expect(screen.getByText('cache_w 45')).toBeInTheDocument();

    const input = screen.getByPlaceholderText(/Ask AGI Stack/i);
    fireEvent.change(input, { target: { value: 'Approved, proceed' } });
    fireEvent.click(screen.getByRole('button', { name: /Send/i }));

    expect(onSend).toHaveBeenCalledWith('Approved, proceed');
  });

  it('renders interactive ApprovalCard actions and live permission switcher', () => {
    const onResolveApproval = vi.fn();
    const onChangePermissionPreset = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-approve');
    store.setPermissionPreset('workspace_write');
    store.setApprovals('sess-approve', [
      {
        call_id: 'c-bash-42',
        session_id: 'sess-approve',
        tool_name: 'bash',
        kind: 'tool_approval',
        reason: 'Approval required to run bash under workspace_write preset',
        raw_arguments: '{"command":"cargo test"}',
        options: ['Approve once', 'Approve for session', 'Deny'],
        created_at_ms: 1700000000000,
      },
    ]);

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
        onChangePermissionPreset={onChangePermissionPreset}
      />,
    );

    expect(screen.getByText(/Approval Required: bash/i)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Approve Once/i }));
    expect(onResolveApproval).toHaveBeenCalledWith('c-bash-42', 'approve_once', undefined);

    const permSelect = screen.getByLabelText('Permission preset');
    fireEvent.change(permSelect, { target: { value: 'read_only' } });
    expect(onChangePermissionPreset).toHaveBeenCalledWith('read_only');
  });

  it('renders Execute/Plan switcher, Plan Review approval card, and Live Todo checklist', () => {
    const onChangeExecutionMode = vi.fn();
    const onApprovePlan = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-plan');
    store.setSessionMode('sess-plan', 'plan');
    store.setSessionPlan('sess-plan', {
      session_id: 'sess-plan',
      version: 2,
      title: 'Refactor Storage Layer',
      content_markdown: '1. Add local blob store\n2. Run cargo test',
      status: 'pending_approval',
      updated_at_ms: 1700000000000,
    });
    store.setSessionTodos('sess-plan', [
      { id: 't1', content: 'Draft local blob store', status: 'completed' },
      { id: 't2', content: 'Wire API routes', status: 'in_progress' },
    ]);

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onChangeExecutionMode={onChangeExecutionMode}
        onApprovePlan={onApprovePlan}
      />,
    );

    expect(screen.getByTestId('plan-review-card')).toHaveTextContent(/Refactor Storage Layer/);
    expect(screen.getByTestId('todo-checklist')).toHaveTextContent('1/2 done');

    fireEvent.change(screen.getByLabelText('Plan feedback'), {
      target: { value: 'Ship it' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Approve & Execute/i }));
    expect(onApprovePlan).toHaveBeenCalledWith(true, 'Ship it');

    fireEvent.click(screen.getByRole('button', { name: 'Execute' }));
    expect(onChangeExecutionMode).toHaveBeenCalledWith('execute');
  });

  it('renders centered welcome starter prompts and collapsed sidebar toggle', () => {
    const onSend = vi.fn();
    const onToggleSidebar = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-welcome');

    render(
      <ChatWorkbench
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        sidebarOpen={false}
        onToggleSidebar={onToggleSidebar}
      />,
    );

    expect(screen.getByRole('heading', { name: /What can we build together\?/i })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Open sidebar/i }));
    expect(onToggleSidebar).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: /Inspect workspace Git diff/i }));
    const input = screen.getByPlaceholderText(/Ask AGI Stack/i);
    expect(input).toHaveValue(
      'Inspect the current workspace Git diff and summarize the key changes.',
    );

    fireEvent.click(screen.getByRole('button', { name: /Send/i }));
    expect(onSend).toHaveBeenCalledWith(
      'Inspect the current workspace Git diff and summarize the key changes.',
    );
  });
});
