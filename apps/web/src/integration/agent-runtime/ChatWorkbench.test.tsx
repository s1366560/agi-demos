import { render } from '@/integration/render';
import { PlanProvider, usePlan } from '@agistack/plan-todo-ui/provider';
import { useEffect } from 'react';
import { createPluginUiSdk } from '@/integration/packages';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChatWorkbench } from '@/integration/views';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

describe('ChatWorkbench', () => {
  afterEach(() => {
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('keeps the same composer and keyboard focus while restoring an existing conversation', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('restoring');
    render(<ChatWorkbench onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} onFork={vi.fn()} />);
    const input = screen.getByRole('textbox');
    input.focus();
    act(() => store.hydrateSession('restoring', [{
      seq: 1, timestamp_ms: 1, event_type: 'user_message', text: 'Previously sent',
      payload: { type: 'user_message', data: { message_id: 'm1',
        content: [{ kind: 'text', text: 'Previously sent' }], source: { kind: 'user' } } },
    }], {
      session_id: 'restoring', event_count: 1, active_surface_count: 1, current_turn: 1, plugin_projections: {},
      total_usage: { prompt_tokens: 30000, completion_tokens: 2000, cached_tokens: 0, cache_write_tokens: 0 },
      tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0,
      pending_hitl_calls: [], last_turn_end_reason: null,
    }));
    expect(screen.getByTestId('agent-timeline')).toHaveTextContent('Previously sent');
    expect(screen.getByRole('textbox')).toBe(input);
    expect(input).toHaveFocus();
    const meter = screen.getByRole('button', { name: /Context usage/ });
    fireEvent.click(meter);
    expect(screen.getByRole('progressbar', { name: 'Context usage (estimated)' })).toHaveAttribute('aria-valuenow', '25');
    expect(screen.getByTestId('context-meter-count')).toHaveTextContent('32.0k / 128.0k');
    expect(screen.getByRole('button', { name: 'Stop' })).toBeEnabled();
    expect(screen.getByTestId('context-meter-compact-btn')).toBeDisabled();
  });

  it('reloads missing approval details and keeps ordinary chat separate from approval', async () => {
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
          payload: {
            type: 'user_message',
            data: {
              message_id: 'm-deploy',
              content: [{ kind: 'text', text: 'Deploy release build' }],
              source: { kind: 'user' },
            },
          },
        },
      ],
      {
        session_id: 'sess-hitl',
        event_count: 1,
        plugin_projections: {},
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
    expect(screen.getByRole('button', { name: 'Reload approval' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Approve Once' })).toBeNull();
    expect(screen.queryByText(/Type your approval/)).toBeNull();
    expect(screen.getByText('Deploy release build')).toBeInTheDocument();
    expect(screen.queryByPlaceholderText(/Ask AGI Stack/i)).toBeNull();
    expect(screen.queryByText('Cache write')).toBeNull();

    act(() => {
      store.hydrateSession(
        'sess-hitl',
        [
          {
            seq: 1,
            timestamp_ms: 1700000000000,
            event_type: 'user_message',
            text: 'Deploy release build',
            payload: {
              type: 'user_message',
              data: {
                message_id: 'm-deploy',
                content: [{ kind: 'text', text: 'Deploy release build' }],
                source: { kind: 'user' },
              },
            },
          },
          {
            seq: 2,
            timestamp_ms: 1700000001000,
            event_type: 'turn_end',
            text: null,
            payload: {
              type: 'turn_end',
              data: { turn: 1, reason: 'completed' },
            },
          },
        ],
        {
          session_id: 'sess-hitl',
          event_count: 1,
          plugin_projections: {},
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
          pending_hitl_calls: [],
          last_turn_end_reason: 'completed',
        },
      );
    });

    fireEvent.click(screen.getByRole('button', { name: /Context/i }));
    expect(screen.getByText('Cache write')).toBeInTheDocument();
    expect(screen.getByText('45')).toBeInTheDocument();

    const input = screen.getByRole('textbox');
    fireEvent.change(input, { target: { value: 'Approved, proceed' } });
    await act(async () => fireEvent.click(screen.getByRole('button', { name: /Send/i })));

    expect(onSend).toHaveBeenCalledWith('Approved, proceed');
  });

  it('renders interactive ApprovalCard actions and a link to global permission settings', () => {
    const onResolveApproval = vi.fn();
    const onOpenPermissionsSettings = vi.fn();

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
        onOpenPermissionsSettings={onOpenPermissionsSettings}
      />,
    );

    expect(screen.getByText(/Approval Required: bash/i)).toBeInTheDocument();
    expect(screen.getByTestId('hitl-takeover-gate')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Approve Once/i }));
    expect(onResolveApproval).toHaveBeenCalledWith('c-bash-42', 'approve_once', undefined);

    act(() => {
      store.setApprovals('sess-approve', []);
    });

    expect(screen.queryByLabelText('Permission preset')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: /Global tool permissions.*Workspace Write/ }));
    expect(onOpenPermissionsSettings).toHaveBeenCalledOnce();
  });

  it('renders Execute/Plan switcher, Plan Review approval card, and Live Todo checklist', async () => {
    let confirm!: () => void;
    const onChangeExecutionMode = vi.fn(() => new Promise<void>(resolve => { confirm = resolve; }));
    const onSend = vi.fn();
    const onApprovePlan = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-plan');
    let planStatus = 'pending_approval';
    const plan = () => ({
      session_id: 'sess-plan',
      version: 2,
      title: 'Refactor Storage Layer',
      content_markdown: '1. Add local blob store\n2. Run cargo test',
      status: planStatus,
      updated_at_ms: 1700000000000,
    });
    const todos = [
      { id: 't1', content: 'Draft local blob store', status: 'completed' },
      { id: 't2', content: 'Wire API routes', status: 'in_progress' },
    ];
    const sdk = createPluginUiSdk('agistack.plan-todo', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    const routes = { ...sdk.routes, fetch: async <T,>(path: string) =>
      (path.endsWith('/plan') ? plan() : path.endsWith('/todos') ? todos : { mode: 'plan' }) as T };
    let refreshPlanRef: ((sid: string) => Promise<void>) | undefined;
    function Hydrate() {
      const { refreshTodos, refreshPlanAndMode } = usePlan();
      refreshPlanRef = refreshPlanAndMode;
      useEffect(() => {
        void refreshTodos('sess-plan');
        void refreshPlanAndMode('sess-plan');
      }, [refreshTodos, refreshPlanAndMode]);
      return null;
    }

    render(
      <PlanProvider sdk={{ ...sdk, routes }}>
        <Hydrate />
        <ChatWorkbench
        onSend={onSend}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onChangeExecutionMode={onChangeExecutionMode}
        onApprovePlan={onApprovePlan}
        />
      </PlanProvider>,
    );

    expect(await screen.findByTestId('plan-review-card')).toHaveTextContent(/Refactor Storage Layer/);
    expect(screen.getByTestId('todo-checklist')).toHaveTextContent('1/2 done');

    fireEvent.change(screen.getByLabelText('Plan feedback'), {
      target: { value: 'Ship it' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Approve & Execute/i }));
    expect(onApprovePlan).toHaveBeenCalledWith(true, 'Ship it');

    planStatus = 'approved';
    await act(async () => { await refreshPlanRef?.('sess-plan'); });
    expect(screen.queryByRole('button', { name: 'Execute' })).toBeNull();
    const editor = screen.getByRole('textbox', { name: 'Message' });
    fireEvent.change(editor, { target: { value: 'Keep this draft' } });
    fireEvent.click(screen.getByTestId('composer-plus-btn'));
    fireEvent.click(screen.getByRole('button', { name: 'Execute' }));
    expect(screen.queryByTestId('plus-command-popover')).toBeNull();
    expect(onChangeExecutionMode).toHaveBeenCalledWith('execute');
    expect(editor).toHaveFocus();
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    fireEvent.keyDown(editor, { key: 'Enter' });
    expect(onSend).not.toHaveBeenCalled();
    await act(async () => confirm());
    expect(editor).toHaveValue('Keep this draft');
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
  });

  it('renders centered welcome starter prompts and collapsed sidebar toggle', async () => {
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

    await act(async () => fireEvent.click(screen.getByRole('button', { name: /Send/i })));
    expect(onSend).toHaveBeenCalledWith(
      'Inspect the current workspace Git diff and summarize the key changes.',
    );
  });

  it('immediately hides ApprovalCard without flashing fallback banner and transitions to RunningStatus when HITL is resolved', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-hitl-click');
    store.hydrateSession(
      'sess-hitl-click',
      [
        { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
        { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Run build', payload: { type: 'user_message', data: { message_id: 'm-build', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Run build' }] } } },
        { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-bash-1', name: 'bash', raw_arguments: '{"command":"cargo build"}' } } },
        {
          seq: 4,
          timestamp_ms: 130,
          event_type: 'tool_result',
          text: 'Approval required',
          payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c-bash-1', is_error: true, error: { name: 'ApprovalRequired', code: 'APPROVAL_REQUIRED' }, content: [{ kind: 'text', text: 'Approval required' }] } },
        },
        { seq: 5, timestamp_ms: 140, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } },
      ],
      {
        session_id: 'sess-hitl-click',
        event_count: 5,
        plugin_projections: {},
        active_surface_count: 5,
        current_turn: 1,
        total_usage: { prompt_tokens: 100, completion_tokens: 20, cached_tokens: 0, cache_write_tokens: 0 },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: ['c-bash-1'],
        last_turn_end_reason: 'awaiting_human',
      },
    );
    store.setApprovals('sess-hitl-click', [
      {
        call_id: 'c-bash-1',
        session_id: 'sess-hitl-click',
        tool_name: 'bash',
        kind: 'tool_approval',
        reason: 'Approve bash command',
        raw_arguments: '{"command":"cargo build"}',
        options: [],
        created_at_ms: 135,
      },
    ]);

    const onResolveApproval = vi.fn((callId: string, decision: string, text?: string) => {
      useSessionStore
        .getState()
        .markApprovalResolving('sess-hitl-click', callId, 'bash', decision, text);
    });

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
      />,
    );

    expect(screen.getByTestId('approval-card-c-bash-1')).toHaveTextContent('$ cargo build');
    expect(screen.queryByTestId('running-status')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Approve Once/i }));

    expect(onResolveApproval).toHaveBeenCalledWith('c-bash-1', 'approve_once', undefined);
    // Card disappears immediately, fallback yellow banner does NOT flash, inline HITL badge and RunningStatus appear
    expect(screen.queryByTestId('approval-card-c-bash-1')).not.toBeInTheDocument();
    expect(screen.queryByTestId('hitl-fallback-banner')).not.toBeInTheDocument();
    expect(screen.getByTestId('hitl-resolution-c-bash-1')).toBeInTheDocument();
    expect(screen.getByTestId('running-status')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Stop/i })).toBeInTheDocument();
  });

  it('keeps ask_user visible while submitting, preserves draft on failure, and shows honest status on receipt', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-ask-ui');
    let failFirst = true;
    const askApproval = {
      call_id: 'c-ask-1',
      session_id: 'sess-ask-ui',
      tool_name: 'ask_user',
      kind: 'ask_user',
      reason: 'Choose synthetic read-only branch',
      raw_arguments: '{}',
      options: ['Option A with long English text for layout verification'],
      created_at_ms: 1700000000500,
    };
    store.setApprovals('sess-ask-ui', [askApproval]);

    const onResolveApproval = vi.fn(async (callId: string, decision: string, text?: string) => {
      useSessionStore
        .getState()
        .markApprovalResolving('sess-ask-ui', callId, 'ask_user', decision, text);
      if (failFirst) {
        failFirst = false;
        useSessionStore.getState().clearApprovalResolving('sess-ask-ui', callId);
        // Simulate offline/failed refreshApprovals: store approvals remain empty,
        // yet pure-UI retention keeps the card, draft, and error alert visible.
        return {
          status: 'not_submitted' as const,
          message: 'Question state changed or expired. Your reply was not submitted; your draft is kept and state refreshed.',
        };
      }
      useSessionStore.getState().setApprovals('sess-ask-ui', [askApproval]);
      return {
        status: 'submitted' as const,
        message: 'Reply received. Waiting for the session to continue; receipt alone does not mean the task is complete.',
      };
    });

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
      />,
    );

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Synthetic custom reply' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'alert');
    });
    expect(screen.getByTestId('approval-card-c-ask-1')).toBeInTheDocument();
    expect(screen.getByTestId('hitl-question-dismiss')).toBeInTheDocument();
    expect(input).toHaveValue('Synthetic custom reply');

    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));
    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'status');
    });
    expect(screen.getByTestId('hitl-question-feedback')).toHaveTextContent(
      'receipt alone does not mean the task is complete',
    );
    expect(screen.queryByTestId('hitl-question-dismiss')).not.toBeInTheDocument();
    expect(input).toHaveValue('');
    expect(onResolveApproval).toHaveBeenCalledTimes(2);

    // Once the server consumes the ask_user prompt, the card unmounts cleanly.
    act(() => {
      useSessionStore.getState().setApprovals('sess-ask-ui', []);
    });
    expect(screen.queryByTestId('approval-card-c-ask-1')).not.toBeInTheDocument();
  });

  it('allows dismissing a retained offline/expired ask_user card to return to the normal composer', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-ask-dismiss');
    store.setApprovals('sess-ask-dismiss', [
      {
        call_id: 'c-ask-exp',
        session_id: 'sess-ask-dismiss',
        tool_name: 'ask_user',
        kind: 'ask_user',
        reason: 'Expired synthetic question',
        raw_arguments: '{}',
        options: [],
        created_at_ms: 1700000000600,
      },
    ]);

    const onResolveApproval = vi.fn(async (callId: string, decision: string, text?: string) => {
      useSessionStore
        .getState()
        .markApprovalResolving('sess-ask-dismiss', callId, 'ask_user', decision, text);
      useSessionStore.getState().clearApprovalResolving('sess-ask-dismiss', callId);
      return {
        status: 'not_submitted' as const,
        message: 'Question state changed or expired. Your reply was not submitted; your draft is kept and state refreshed.',
      };
    });

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
      />,
    );

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Draft to recover' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-dismiss')).toBeInTheDocument();
    });
    expect(input).toHaveValue('Draft to recover');

    fireEvent.click(screen.getByTestId('hitl-question-dismiss'));
    expect(screen.queryByTestId('approval-card-c-ask-exp')).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Message' })).toBeInTheDocument();
  });

  it('surfaces post-unmount honest receipt notice until new events arrive and keeps retained card across mid-flight refreshes', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-ask-race');
    const askApproval = {
      call_id: 'shared-call-1',
      session_id: 'sess-ask-race',
      tool_name: 'ask_user',
      kind: 'ask_user',
      reason: 'Confirm read-only scope',
      raw_arguments: '{}',
      options: [],
      created_at_ms: 1700000000700,
    };
    store.setApprovals('sess-ask-race', [askApproval]);

    let settleFirst!: (v: { status: 'not_submitted'; message: string }) => void;
    let attempt = 0;
    const onResolveApproval = vi.fn(() => {
      attempt += 1;
      if (attempt === 1) {
        useSessionStore.getState().markApprovalResolving('sess-ask-race', 'shared-call-1', 'ask_user', 'answer', 'Race draft');
        return new Promise<{ status: 'not_submitted'; message: string }>((resolve) => {
          settleFirst = resolve;
        });
      }
      useSessionStore.getState().setApprovals('sess-ask-race', []);
      return Promise.resolve({
        status: 'submitted' as const,
        message: 'Reply received. Waiting for the session to continue; receipt alone does not mean the task is complete.',
      });
    });

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
      />,
    );

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Race draft' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    // Mid-flight live refresh returns the approval and then clears it before reject settles (P1-2).
    act(() => {
      useSessionStore.getState().setApprovals('sess-ask-race', [askApproval]);
    });
    await act(async () => {
      useSessionStore.getState().clearApprovalResolving('sess-ask-race', 'shared-call-1');
      useSessionStore.getState().setApprovals('sess-ask-race', []);
      settleFirst({
        status: 'not_submitted',
        message: 'Question state changed or expired. Your reply was not submitted; your draft is kept and state refreshed.',
      });
    });

    expect(screen.getByTestId('approval-card-shared-call-1')).toBeInTheDocument();
    expect(screen.getByLabelText('Your reply')).toHaveValue('Race draft');
    expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'alert');

    // Switch to another session with the same call_id: state is isolated per session (P1-3).
    act(() => {
      useSessionStore.getState().setActiveSession('sess-ask-other');
      useSessionStore.getState().setApprovals('sess-ask-other', [
        { ...askApproval, session_id: 'sess-ask-other' },
      ]);
    });
    expect(screen.getByLabelText('Your reply')).toHaveValue('');
    expect(screen.queryByTestId('hitl-question-feedback')).not.toBeInTheDocument();

    // Switch back and submit cleanly: card unmounts and standalone receipt notice renders (P1-4).
    act(() => {
      useSessionStore.getState().setActiveSession('sess-ask-race');
    });
    expect(screen.getByLabelText('Your reply')).toHaveValue('Race draft');
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-receipt')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('approval-card-shared-call-1')).not.toBeInTheDocument();
    expect(screen.getByTestId('hitl-question-receipt')).toHaveTextContent(
      'receipt alone does not mean the task is complete',
    );

    // Arriving follow-up event clears the standalone receipt notice automatically.
    act(() => {
      useSessionStore.getState().hydrateSession(
        'sess-ask-race',
        [{ seq: 1, timestamp_ms: 200, event_type: 'user_message', text: 'Race draft', payload: { type: 'user_message', data: { message_id: 'm1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Race draft' }] } } }],
        {
          session_id: 'sess-ask-race', event_count: 1, plugin_projections: {}, active_surface_count: 1,
          current_turn: 2, total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
          tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0,
          pending_hitl_calls: [], last_turn_end_reason: null,
        },
      );
    });
    expect(screen.queryByTestId('hitl-question-receipt')).not.toBeInTheDocument();
  });

  it('preserves ask_user draft and shows honest error when onResolveApproval is omitted', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-ask-no-handler');
    store.setApprovals('sess-ask-no-handler', [
      {
        call_id: 'c-ask-nh',
        session_id: 'sess-ask-no-handler',
        tool_name: 'ask_user',
        kind: 'ask_user',
        reason: 'Missing handler check',
        raw_arguments: '{}',
        options: [],
        created_at_ms: 1700000000800,
      },
    ]);

    render(<ChatWorkbench onSend={vi.fn()} onSteer={vi.fn()} onCancel={vi.fn()} onFork={vi.fn()} />);
    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Do not wipe me' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'alert');
    });
    expect(input).toHaveValue('Do not wipe me');
  });

  it('does not show a stuck receipt notice when session events already advance before resolveApproval settles', async () => {
    const store = useSessionStore.getState();
    store.setActiveSession('sess-ask-durable');
    store.setApprovals('sess-ask-durable', [
      {
        call_id: 'c-ask-dur',
        session_id: 'sess-ask-durable',
        tool_name: 'ask_user',
        kind: 'ask_user',
        reason: 'Confirm durable resume',
        raw_arguments: '{}',
        options: [],
        created_at_ms: 1700000000900,
      },
    ]);

    const onResolveApproval = vi.fn(async () => {
      const s = useSessionStore.getState();
      s.hydrateSession(
        'sess-ask-durable',
        [{ seq: 1, timestamp_ms: 300, event_type: 'user_message', text: 'Done', payload: { type: 'user_message', data: { message_id: 'm-dur', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Done' }] } } }],
        {
          session_id: 'sess-ask-durable', event_count: 1, plugin_projections: {}, active_surface_count: 1,
          current_turn: 2, total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
          tool_cards: [], team_tasks: [], pending_inbox_next_turn: 0, pending_inbox_next_step: 0,
          pending_hitl_calls: [], last_turn_end_reason: 'completed',
        },
      );
      s.setApprovals('sess-ask-durable', []);
      return {
        status: 'submitted' as const,
        message: 'Reply received. Waiting for the session to continue; receipt alone does not mean the task is complete.',
      };
    });

    render(
      <ChatWorkbench
        onSend={vi.fn()}
        onSteer={vi.fn()}
        onCancel={vi.fn()}
        onFork={vi.fn()}
        onResolveApproval={onResolveApproval}
      />,
    );

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Done' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit Answer/i }));

    await waitFor(() => {
      expect(screen.queryByTestId('approval-card-c-ask-dur')).not.toBeInTheDocument();
    });
    expect(screen.queryByTestId('hitl-question-receipt')).not.toBeInTheDocument();
  });

  it('keeps Stop and Steer active during tool execution, preserves per-session drafts, and respects IME composition', async () => {
    const onSend = vi.fn();
    const onSteer = vi.fn();
    const onCancel = vi.fn();

    const store = useSessionStore.getState();
    store.setActiveSession('sess-tool-run');
    store.hydrateSession(
      'sess-tool-run',
      [
        { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
        { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Run checks', payload: { type: 'user_message', data: { message_id: 'm-checks', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Run checks' }] } } },
        { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c1', name: 'bash', raw_arguments: '{"command":"sleep 5"}' } } },
      ],
      {
        session_id: 'sess-tool-run',
        event_count: 3,
        plugin_projections: {},
        active_surface_count: 3,
        current_turn: 1,
        total_usage: { prompt_tokens: 50, completion_tokens: 10, cached_tokens: 0, cache_write_tokens: 0 },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: [],
        last_turn_end_reason: null,
      },
    );

    render(
      <ChatWorkbench
        onSend={onSend}
        onSteer={onSteer}
        onCancel={onCancel}
        onFork={vi.fn()}
      />,
    );

    // Stop is immediately available. Typing also exposes the mid-turn guidance action.
    expect(screen.getByRole('button', { name: /Stop/i })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Steer' })).toBeNull();
    const input = screen.getByPlaceholderText(/steer/i);
    fireEvent.change(input, { target: { value: 'Skip slow tests' } });
    expect(screen.getByRole('button', { name: 'Steer' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Stop' })).toBeEnabled();

    // IME composition Enter (keyCode 229) must NOT submit
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
    expect(onSteer).not.toHaveBeenCalled();

    // Switching sessions saves draft for sess-tool-run and clears composer for sess-other
    act(() => {
      useSessionStore.getState().setActiveSession('sess-other');
    });
    expect(screen.getByPlaceholderText(/Ask AGI Stack/i)).toHaveValue('');

    // Returning to sess-tool-run restores its draft and submits via Steer
    act(() => {
      useSessionStore.getState().setActiveSession('sess-tool-run');
    });
    const restoredInput = screen.getByPlaceholderText(/steer/i);
    expect(restoredInput).toHaveValue('Skip slow tests');
    await act(async () => fireEvent.keyDown(restoredInput, { key: 'Enter' }));
    expect(onSteer).toHaveBeenCalledWith('Skip slow tests');
    expect(onSend).not.toHaveBeenCalled();
  });
});
