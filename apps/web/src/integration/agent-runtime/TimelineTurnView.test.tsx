import { render } from '@/integration/render';
import { act, fireEvent, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { MarkdownBody } from '@agistack/ui-primitives';
import { timelinePreferences } from '@agistack/agent-runtime-ui/testing';
import {
  extractPartialByteSize,
  extractPartialField,
  formatByteSize,
} from '@agistack/agent-runtime-ui/testing';
import { assembleTimeline } from '@agistack/agent-runtime-ui/testing';
import { TimelineTurnView } from '@agistack/agent-runtime-ui/testing';
import { TurnNavigator } from '@agistack/agent-runtime-ui/testing';

import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';

function buildMultiStepEvents(): { events: SessionEventDto[]; snapshot: SessionSnapshotDto } {
  const longRead = Array.from({ length: 14 }, (_, idx) => `${idx + 1}\tline_${idx + 1}()`).join('\n');
  const events: SessionEventDto[] = [
    { seq: 1, timestamp_ms: 1700000000000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
    {
      seq: 2,
      timestamp_ms: 1700000000100,
      event_type: 'user_message',
      text: 'Refactor timeline\n[image:att-shot-1]',
      payload: {
        type: 'user_message',
        data: {
          message_id: 'm-refactor',
          source: { kind: 'user' },
          content: [
            { kind: 'text', text: 'Refactor timeline' },
            { kind: 'image_ref', media_id: 'att-shot-1', mime_type: 'image/png', offloaded: false },
          ],
        },
      },
    },
    {
      seq: 3,
      timestamp_ms: 1700000001000,
      event_type: 'assistant_message',
      text: 'First I will read the source file.',
      payload: {
        type: 'assistant_message',
        data: {
          turn: 1,
          step: 1,
          content: [{ kind: 'text', text: 'First I will read the source file.' }],
          stream: [{ kind: 'thinking_delta', text: 'Check line 42 in assembler.' }],
          tool_calls: [{ call_id: 'c-read', name: 'read', raw_arguments: '{"path":"src/app.ts","offset":10}' }],
          usage: { prompt_tokens: 800, completion_tokens: 120, cached_tokens: 300, cache_write_tokens: 50 },
          interrupted: false,
        },
      },
    },
    {
      seq: 4,
      timestamp_ms: 1700000001100,
      event_type: 'tool_call',
      text: null,
      payload: {
        type: 'tool_call',
        data: {
          turn: 1,
          step: 1,
          call_id: 'c-read',
          name: 'read',
          raw_arguments: '{"path":"src/app.ts","offset":10}',
        },
      },
    },
    {
      seq: 5,
      timestamp_ms: 1700000001200,
      event_type: 'tool_result',
      text: longRead,
      payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c-read', is_error: false, content: [{ kind: 'text', text: longRead }] } },
    },
    {
      seq: 6,
      timestamp_ms: 1700000002000,
      event_type: 'tool_call',
      text: null,
      payload: {
        type: 'tool_call',
        data: {
          turn: 1,
          step: 2,
          call_id: 'c-bash',
          name: 'bash',
          raw_arguments: '{"command":"cargo test","description":"Run unit tests"}',
        },
      },
    },
    {
      seq: 7,
      timestamp_ms: 1700000002300,
      event_type: 'tool_result',
      text: 'test failed',
      payload: { type: 'tool_result', data: { turn: 1, step: 2, call_id: 'c-bash', is_error: true, content: [{ kind: 'text', text: 'test failed' }] } },
    },
    {
      seq: 8,
      timestamp_ms: 1700000003000,
      event_type: 'tool_call',
      text: null,
      payload: {
        type: 'tool_call',
        data: {
          turn: 1,
          step: 3,
          call_id: 'c-ptc',
          name: 'run_code',
          raw_arguments: '{"code":"const x = read(\\"a.ts\\");"}',
        },
      },
    },
    {
      seq: 9,
      timestamp_ms: 1700000003100,
      event_type: 'tool_ptc_dispatch',
      text: 'ok',
      payload: {
        type: 'tool_ptc_dispatch',
        data: {
          parent_call_id: 'c-ptc',
          sub_call_id: 'sub-1',
          name: 'grep',
          is_error: false,
          content: [{ kind: 'text', text: 'ok' }],
        },
      },
    },
    {
      seq: 10,
      timestamp_ms: 1700000003200,
      event_type: 'tool_result',
      text: 'done',
      payload: { type: 'tool_result', data: { turn: 1, step: 3, call_id: 'c-ptc', is_error: false, content: [{ kind: 'text', text: 'done' }] } },
    },
    {
      seq: 11,
      timestamp_ms: 1700000004000,
      event_type: 'assistant_message',
      text: 'Timeline refactor is complete.',
      payload: {
        type: 'assistant_message',
        data: {
          turn: 1,
          step: 4,
          content: [{ kind: 'text', text: 'Timeline refactor is complete.' }],
          tool_calls: [],
          stream: [],
          usage: { prompt_tokens: 400, completion_tokens: 80, cached_tokens: 200, cache_write_tokens: 0 },
          interrupted: false,
        },
      },
    },
    { seq: 12, timestamp_ms: 1700000004200, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'completed' } } },
  ];

  const snapshot: SessionSnapshotDto = {
    session_id: 's1',
    event_count: 12,
    plugin_projections: {},
    active_surface_count: 12,
    current_turn: 1,
    total_usage: { prompt_tokens: 1200, completion_tokens: 200, cached_tokens: 500, cache_write_tokens: 50 },
    tool_cards: [
      {
        call_id: 'c-bash',
        name: 'bash',
        turn: 1,
        step: 2,
        status: 'failed',
        is_error: true,
        view: {
          card: 'terminal',
          title: 'Run unit tests',
          command: 'cargo test',
          exit_code: 101,
        },
      },
    ],
    team_tasks: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    pending_hitl_calls: [],
    last_turn_end_reason: 'completed',
  };

  return { events, snapshot };
}

describe('Quiet Studio TimelineTurnView, ToolViews, PartialJson, TurnNavigator & MarkdownBody', () => {
  afterEach(() => {
    act(() => {
      timelinePreferences.resetDefaults();
      localStorage.clear();
    });
  });

  it('extractPartialField & extractPartialByteSize safely scan incomplete streaming JSON', () => {
    const partial = '{"path":"src/main.rs","content":"fn main() {\\n  println!(\\"hi';
    expect(extractPartialField(partial)).toBe('src/main.rs');
    const bytes = extractPartialByteSize(partial);
    expect(bytes).toBeGreaterThan(10);
    expect(formatByteSize(1536)).toBe('1.5 KB');
  });

  it('renders borderless prose with zero avatars/#seq, chronological interleaving, foldedReplies gating, beforematch, and specialized ToolViews', () => {
    act(() => {
      timelinePreferences.setAutoCollapseTurns(true);
      timelinePreferences.setFoldedReplies('all');
    });

    const { events, snapshot } = buildMultiStepEvents();
    const [turn] = assembleTimeline(events, undefined, snapshot);
    const onOpenFile = vi.fn();

    const { container, rerender } = render(
      <TimelineTurnView turn={turn} isLatestTurn onOpenFile={onOpenFile} />,
    );

    // 1. Zero robot avatars, zero `assistant` role header, zero `#seq`
    expect(container.querySelector('.assistant-avatar')).toBeNull();
    expect(screen.queryByText('#3')).not.toBeInTheDocument();
    expect(screen.queryByText('#11')).not.toBeInTheDocument();

    // 2. User image attachment renders ABOVE user bubble cleanly
    expect(screen.getByTestId('user-attachments')).toBeInTheDocument();
    expect(screen.getByText('Refactor timeline')).toBeInTheDocument();

    // 3. Under default foldedReplies === 'all', intermediate reply stays visible outside fold
    const intermediate = screen.getByTestId('assistant-reply-3');
    const finalReply = screen.getByTestId('assistant-reply-11');
    expect(intermediate.closest('[hidden]')).toBeNull();
    expect(finalReply.closest('[hidden]')).toBeNull();
    expect(
      Boolean(intermediate.compareDocumentPosition(finalReply) & Node.DOCUMENT_POSITION_FOLLOWING),
    ).toBe(true);

    // 4. Switching to foldedReplies === 'final' folds intermediate reply while keeping final reply visible
    act(() => {
      timelinePreferences.setFoldedReplies('final');
    });
    rerender(<TimelineTurnView turn={turn} isLatestTurn onOpenFile={onOpenFile} />);
    const foldedHost = screen.getByTestId('assistant-reply-3').closest('[hidden]') as HTMLElement | null;
    expect(foldedHost).not.toBeNull();
    expect(screen.getByTestId('assistant-reply-11').closest('[hidden]')).toBeNull();

    // 5. Ctrl+F searchable folding (`beforematch`) automatically expands folded turn
    act(() => {
      foldedHost?.dispatchEvent(new Event('beforematch', { bubbles: false }));
    });
    expect(screen.getByTestId('assistant-reply-3').closest('[hidden]')).toBeNull();

    // Re-collapse and expand via fold bar click
    fireEvent.click(screen.getByTestId('turn-fold-1'));
    expect(screen.getByTestId('assistant-reply-3').closest('[hidden]')).not.toBeNull();
    fireEvent.click(screen.getByTestId('turn-fold-1'));
    expect(screen.getByTestId('assistant-reply-3').closest('[hidden]')).toBeNull();

    // Expand process group containing c-read, c-bash, c-ptc
    const processGroups = screen.getAllByTestId(/^process-group-/);
    fireEvent.click(processGroups[1].querySelector('[role="button"]')!);

    // Click file link on read tool -> calls onOpenFile with line number
    fireEvent.click(screen.getByRole('button', { name: 'src/app.ts:10' }));
    expect(onOpenFile).toHaveBeenCalledWith('src/app.ts', 10);

    // Expand ReadBlock -> verifies 8-line truncation & Show all expansion
    fireEvent.click(screen.getByTestId('timeline-tool-c-read').querySelector('[role="button"]')!);
    expect(screen.getByTestId('tool-body-read-c-read')).toHaveTextContent('6 lines hidden');

    // TerminalBlock displays non-zero ExitCodeBadge
    expect(screen.getByTestId('timeline-tool-c-bash')).toHaveTextContent('exit code 101');

    // ProgramCallBranch expands nested sub-calls
    fireEvent.click(screen.getByTestId('timeline-tool-c-ptc').querySelector('[role="button"]')!);
    expect(screen.getByTestId('program-branch-c-ptc')).toHaveTextContent('grep');

    // 6. Clickable Token Usage Popover shows turn usage breakdown
    fireEvent.click(screen.getByTestId('turn-usage-pill'));
    expect(screen.getByRole('dialog', { name: /Turn token usage/i })).toHaveTextContent('1,400');
  });

  it('TurnNavigator displays hover preview tooltip and triggers onJumpToTurn', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'First prompt question', payload: { type: 'user_message', data: { message_id: 'm1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'First prompt question' }] } } },
      { seq: 3, timestamp_ms: 120, event_type: 'assistant_message', text: 'First answer preview.', payload: { type: 'assistant_message', data: { turn: 1, step: 1, content: [{ kind: 'text', text: 'First answer preview.' }], tool_calls: [], stream: [], interrupted: false } } },
      { seq: 4, timestamp_ms: 130, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'completed' } } },
      { seq: 5, timestamp_ms: 200, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 2 } } },
      { seq: 6, timestamp_ms: 210, event_type: 'user_message', text: 'Second prompt question', payload: { type: 'user_message', data: { message_id: 'm2', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Second prompt question' }] } } },
      { seq: 7, timestamp_ms: 220, event_type: 'assistant_message', text: 'Second answer preview.', payload: { type: 'assistant_message', data: { turn: 2, step: 1, content: [{ kind: 'text', text: 'Second answer preview.' }], tool_calls: [], stream: [], interrupted: false } } },
      { seq: 8, timestamp_ms: 230, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 2, reason: 'completed' } } },
    ];
    const turns = assembleTimeline(events);
    const onJump = vi.fn();

    render(<TurnNavigator turns={turns} activeTurn={1} onJumpToTurn={onJump} />);
    const ticks = screen.getAllByRole('button');
    fireEvent.mouseEnter(ticks[1]);

    const tooltip = screen.getByTestId('turn-nav-tooltip');
    expect(tooltip).toHaveTextContent('Second prompt question');
    expect(tooltip).toHaveTextContent('Second answer preview.');

    fireEvent.click(ticks[1]);
    expect(onJump).toHaveBeenCalledWith(2);
  });

  it('MarkdownBody renders compact variant, italic, hr, task list, diff fence, Wrap button, and wide tables', () => {
    const md = [
      'A *subtle* italic note with `foo_bar_baz` identifier.',
      '',
      '---',
      '',
      '- [x] Completed step',
      '- [ ] Pending step',
      '',
      '```diff',
      '-const oldVal = 1;',
      '+const newVal = 2;',
      '```',
      '',
      '| A | B | C | D |',
      '| --- | --- | --- | --- |',
      '| 1 | 2 | 3 | 4 |',
    ].join('\n');

    const { container } = render(<MarkdownBody text={md} variant="compact" />);
    expect(container.querySelector('.md-body.compact')).not.toBeNull();
    expect(container.querySelector('em')?.textContent).toBe('subtle');
    expect(container.querySelector('hr.md-hr')).not.toBeNull();
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
    expect(screen.getByTestId('md-diff-fence').querySelector('.md-diff-line.add')).not.toBeNull();
    expect(screen.getByTestId('md-diff-fence').querySelector('.md-diff-line.del')).not.toBeNull();
    expect(container.querySelector('.md-table-wide')).not.toBeNull();

    const wrapBtn = screen.getByRole('button', { name: /Wrap/i });
    fireEvent.click(wrapBtn);
    expect(wrapBtn).toHaveAttribute('aria-pressed', 'true');
  });

  it('auto-expands live DeepThink streaming reasoning, shows streaming caret, cache hit rate, HITL pills, and Retry/Edit callbacks', () => {
    const onRetry = vi.fn();
    const onEditPrompt = vi.fn();

    // 1. Live streaming turn with active thinking + text
    const [streamingTurn] = assembleTimeline(
      [
        { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
        { seq: 2, timestamp_ms: 1010, event_type: 'user_message', text: 'Explain Rust lifetimes', payload: { type: 'user_message', data: { message_id: 'm-lt-1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Explain Rust lifetimes' }] } } },
      ],
      {
        turn: 1,
        step: 1,
        text: 'Lifetimes ensure references stay valid.',
        thinking: 'First explain borrow checker basics.',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 1020,
        thinkingStartedAtMs: 1020,
      },
    );

    const { container, rerender } = render(
      <TimelineTurnView
        turn={streamingTurn}
        isLatestTurn
        onRetry={onRetry}
        onEditPrompt={onEditPrompt}
      />,
    );

    // Streaming caret is rendered on active reply
    expect(container.querySelector('.streaming-caret')).not.toBeNull();

    // Streaming thinking without text auto-expands DeepThink rail
    const [thinkingOnlyTurn] = assembleTimeline(
      [
        { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
        { seq: 2, timestamp_ms: 1010, event_type: 'user_message', text: 'Explain Rust lifetimes', payload: { type: 'user_message', data: { message_id: 'm-lt-2', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Explain Rust lifetimes' }] } } },
      ],
      {
        turn: 1,
        step: 1,
        text: '',
        thinking: 'Checking borrow checker rules step by step.',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 1020,
        thinkingStartedAtMs: 1020,
      },
    );
    rerender(
      <TimelineTurnView
        turn={thinkingOnlyTurn}
        isLatestTurn
        onRetry={onRetry}
        onEditPrompt={onEditPrompt}
      />,
    );
    expect(screen.getByText('Checking borrow checker rules step by step.')).toBeVisible();
    expect(container.querySelector('.reasoning-rail')).not.toBeNull();

    // 2. Paused HITL tool renders amber awaiting badge (never red .failed)
    const [hitlPausedTurn] = assembleTimeline([
      { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 1010, event_type: 'user_message', text: 'Run tests', payload: { type: 'user_message', data: { message_id: 'm-hitl-run', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Run tests' }] } } },
      { seq: 3, timestamp_ms: 1020, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-hitl', name: 'bash', raw_arguments: '{"command":"cargo test"}' } } },
      {
        seq: 4,
        timestamp_ms: 1030,
        event_type: 'tool_result',
        text: 'Approval required',
        payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c-hitl', is_error: true, error: { name: 'ApprovalRequired', code: 'APPROVAL_REQUIRED' }, content: [{ kind: 'text', text: 'Approval required' }] } },
      },
      { seq: 5, timestamp_ms: 1040, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } },
    ]);
    rerender(
      <TimelineTurnView
        turn={hitlPausedTurn}
        isLatestTurn
        onRetry={onRetry}
        onEditPrompt={onEditPrompt}
      />,
    );
    fireEvent.click(screen.getByTestId(/^process-group-/).querySelector('[role="button"]')!);
    const toolRow = screen.getByTestId('timeline-tool-c-hitl');
    expect(toolRow).toHaveClass('awaiting');
    expect(toolRow).not.toHaveClass('failed');
    expect(screen.getByTestId('tool-awaiting-pill')).toHaveTextContent('Awaiting approval');

    // 3. Completed turn with usage cache hit rate, Retry button, and Edit-in-input button
    const { events, snapshot } = buildMultiStepEvents();
    const [completedTurn] = assembleTimeline(events, undefined, snapshot);
    rerender(
      <TimelineTurnView
        turn={completedTurn}
        isLatestTurn
        onRetry={onRetry}
        onEditPrompt={onEditPrompt}
      />,
    );

    fireEvent.click(screen.getByTestId('turn-usage-pill'));
    expect(screen.getByRole('dialog', { name: /Turn token usage/i })).toHaveTextContent('42%');

    fireEvent.click(screen.getByRole('button', { name: /Regenerate/i }));
    expect(onRetry).toHaveBeenCalledWith('Refactor timeline');

    fireEvent.click(screen.getByRole('button', { name: /Edit in input/i }));
    expect(onEditPrompt).toHaveBeenCalledWith('Refactor timeline');
  });
});
