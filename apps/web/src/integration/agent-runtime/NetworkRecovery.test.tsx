import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ChatWorkbench } from '@/integration/views';
import { render } from '@/integration/render';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { assembleTimeline } from '@agistack/agent-runtime-ui/testing';
import { TimelineTurnView } from '@agistack/agent-runtime-ui/testing';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionEventPayloadDto } from '@/generated/SessionEventPayloadDto';

const networkError = {
  code: 'synthetic', provider: 'deepseek', diagnostic_id: 'NET-1234567890ABCDEF',
};
const message = 'SSRF_DENIED: code=synthetic; provider=deepseek; diag=NET-1234567890ABCDEF';
const failure = 'runtime error: llm error: ' + message;

function event(seq: number, payload: SessionEventPayloadDto): SessionEventDto {
  return { seq, event_type: payload.type, timestamp_ms: seq * 1000, text: null, payload };
}

const start = event(1, { type: 'turn_start', data: { turn: 1 } });
const input = event(2, {
  type: 'user_message',
  data: {
    message_id: 'm',
    source: { kind: 'user' },
    content: [
      { kind: 'text', text: 'Question' },
      { kind: 'image_ref', mime_type: 'image/png', media_id: 'img-id', offloaded: false },
    ],
  },
});
const attempt = event(4, {
  type: 'assistant_attempt',
  data: { turn: 1, step: 2, stream: [], network_error: networkError },
});
const end = event(6, { type: 'turn_end', data: { turn: 1, reason: 'error' } });

function stream(value: SessionEventDto) {
  useSessionStore.getState().ingestWireFrame({ wire: 'session_event', session_id: 'active', event: value });
}

function terminal(message: string) {
  useSessionStore.getState().ingestWireFrame({ wire: 'error', message });
}

describe('Agent network failure recovery', () => {
  afterEach(() => {
    cleanup();
    useSessionStore.getState().reset();
    vi.restoreAllMocks();
  });

  it('keeps visible partial text without exposing reasoning or retrying an unconfirmed write', () => {
    const partial = event(4, {type:'assistant_attempt',data:{
      turn:1,step:1,stream:[{kind:'thinking_delta',text:'private trace'},{kind:'text_delta',text:'partial output'}],
      failure:{code:'STREAM_INTERRUPTED',domain:'model',severity:'error',effect:'unknown',
        diagnostic_id:'partial-attempt',actions:['confirm_retry']},
    }});
    const unknown = event(3, {type:'tool_result',data:{call_id:'write1',is_error:true,
      turn:1,step:1,content:[],error:{name:'write',code:'EXECUTION_FAILED',effect:'unknown'}}});
    const [turn] = assembleTimeline([start,input,unknown,partial,end]);
    render(<TimelineTurnView turn={turn} isLatestTurn onRetry={vi.fn()} />);
    expect(screen.getByText('partial output')).toBeInTheDocument();
    expect(screen.queryByText('private trace')).toBeNull();
    expect(screen.getByText(/Tool outcome unconfirmed/)).toBeInTheDocument();
    expect(screen.queryByRole('button', {name: /Retry|Regenerate|Continue answer/})).toBeNull();
  });

  it('summarizes an unknown result once after the process and focuses only the matching step', () => {
    const calls = [1, 2].flatMap(step => [
      event(2 * step + 1, { type: 'tool_call', data: {
        turn: 1, step, call_id: 'reused', name: 'bash', raw_arguments: '{}',
      } }),
      event(2 * step + 2, { type: 'tool_result', data: {
        turn: 1, step, call_id: 'reused', is_error: true, content: [{ kind: 'text', text: 'output ' + step }],
        error: { name: 'bash', code: 'EXECUTION_FAILED', effect: 'unknown' },
      } }),
    ]);
    const [turn] = assembleTimeline([start, input, ...calls, { ...end, seq: 7 }]);
    render(<TimelineTurnView turn={turn} isLatestTurn={false} onRetry={vi.fn()} onOpenModelsSettings={vi.fn()}
      toolReview={<button type="button">Review evidence</button>}
      reviewTarget={{callId:'reused',step:2,seq:6,token:'jump'}} />);
    const result = screen.getByTestId('turn-error-7');
    expect(result).toHaveTextContent('Tool outcome unconfirmed');
    expect(result).toHaveTextContent('Review evidence');
    expect(screen.queryByTestId('turn-fold-1')).toBeNull();
    expect(screen.queryByRole('button', { name: /Retry|Model settings|Continue answer/ })).toBeNull();
    const rows = screen.getAllByTestId('timeline-tool-reused');
    expect(rows[0].querySelector('[role=button]')).toHaveAttribute('aria-expanded', 'false');
    expect(rows[1].querySelector('[role=button]')).toHaveAttribute('aria-expanded', 'true');
    expect(rows[1].querySelector('[role=button]')).toHaveFocus();
    expect(rows[1].compareDocumentPosition(result) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('offers model settings only for a structured model configuration failure', () => {
    const auth = event(4, { type: 'assistant_attempt', data: {
      turn: 1, step: 1, stream: [], failure: { code: 'AUTH_ERROR', domain: 'model', severity: 'error',
        effect: 'none', diagnostic_id: 'config', actions: ['open_settings'] },
    } });
    const [turn] = assembleTimeline([start, input, auth, end]);
    const onSettings = vi.fn();
    render(<TimelineTurnView turn={turn} isLatestTurn onOpenModelsSettings={onSettings} />);
    fireEvent.click(screen.getByRole('button', { name: 'Model settings' }));
    expect(onSettings).toHaveBeenCalledWith();
  });

  it('offers a separate reviewable continuation for the latest interrupted text without repeating tools', () => {
    const partial = event(4, {type:'assistant_attempt', data:{
      turn:1, step:1, stream:[{kind:'thinking_delta',text:'private'},{kind:'text_delta',text:'last words'}],
      failure:{code:'STREAM_INTERRUPTED',domain:'model',severity:'error',effect:'unknown',
        diagnostic_id:'partial-attempt',actions:['confirm_retry']},
    }});
    const original = event(2,{type:'user_message',data:{message_id:'op-id-1',source:{kind:'user'},
      content:[{kind:'text',text:'Question'}]}});
    const [turn] = assembleTimeline([start,original,partial,end]);
    expect(turn.userMessages[0].operationId).toBe('id-1');
    const send = vi.fn();
    render(<TimelineTurnView turn={turn} isLatestTurn onRetry={send} />);
    fireEvent.click(screen.getByRole('button', {name:'Continue answer'}));
    expect(send).not.toHaveBeenCalled();
    const edit = screen.getByRole('textbox') as HTMLTextAreaElement;
    expect(edit.value).toContain('last words');
    expect(edit.value).not.toContain('private');
    fireEvent.change(edit, {target:{value:'Continue writing'}});
    fireEvent.click(screen.getByRole('button', {name:'Send new request'}));
    expect(send).toHaveBeenCalledExactlyOnceWith('Continue writing');
  });

  it('routes the failure to the exact provider, displays a diagnostic and retries attachments only on request', () => {
    const onSettings = vi.fn();
    const onRetry = vi.fn();
    const [turn] = assembleTimeline([start, input, attempt, end]);
    render(
      <TimelineTurnView turn={turn} isLatestTurn onOpenModelsSettings={onSettings} onRetry={onRetry} />,
    );
    expect(screen.getByText(networkError.diagnostic_id)).toBeInTheDocument();
    expect(screen.queryByText(/SSRF_DENIED/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('open-network-settings'));
    expect(onSettings).toHaveBeenCalledWith(networkError);
    expect(onRetry).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onRetry).toHaveBeenCalledExactlyOnceWith('Question', ['img-id']);
  });

  it('requires confirmation when tools have already run', () => {
    const tool = event(3, {
      type: 'tool_call',
      data: { turn: 1, step: 1, call_id: 't', name: 'write', raw_arguments: '{}' },
    });
    const onRetry = vi.fn();
    const [turn] = assembleTimeline([start, input, tool, attempt, end]);
    render(<TimelineTurnView turn={turn} isLatestTurn onRetry={onRetry} />);
    const retry = screen.getByRole('button', { name: 'Retry' });
    fireEvent.click(retry);
    const firstDialog = screen.getByRole('dialog');
    fireEvent.click(Array.from(firstDialog.querySelectorAll('button'))[0]);
    expect(onRetry).not.toHaveBeenCalled();
    fireEvent.click(retry);
    const secondDialog = screen.getByRole('dialog');
    const buttons = Array.from(secondDialog.querySelectorAll('button'));
    fireEvent.click(buttons[buttons.length - 1]);
    expect(screen.queryByText('Failed')).not.toBeInTheDocument();
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('does not infer a provider from unrelated failures, injected text, or a superseded attempt', () => {
    const next = event(5, { type: 'assistant_attempt', data: { turn: 1, step: 3, stream: [] } });
    const onSettings = vi.fn();
    const [turn] = assembleTimeline([start, input, attempt, next, { ...end, text: failure }]);
    render(<TimelineTurnView turn={turn} isLatestTurn onOpenModelsSettings={onSettings} />);
    expect(screen.queryByTestId('open-network-settings')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Model settings' })).toBeNull();
    expect(onSettings).not.toHaveBeenCalled();
    const otherEnd = event(8, { type: 'turn_end', data: { turn: 2, reason: 'error' } });
    const [other] = assembleTimeline([start, input, attempt, otherEnd]).slice(-1);
    expect(other.items.find(i => i.kind === 'turn_error')?.networkError).toBeUndefined();
  });

  it('preserves the composer draft through settings and manual retry', async () => {
    useSessionStore.getState().setActiveSession('active');
    for (const event of [start, input, attempt, end]) stream(event);
    const onSend = vi.fn();
    const onOpenModelsSettings = vi.fn();
    render(<ChatWorkbench
      onSend={onSend}
      onSteer={vi.fn()}
      onCancel={vi.fn()}
      onFork={vi.fn()}
      onOpenModelsSettings={onOpenModelsSettings}
    />);
    const draft = await screen.findByPlaceholderText(/Ask AGI Stack/);
    fireEvent.change(draft, { target: { value: 'Unsent question' } });
    fireEvent.click(screen.getByTestId('open-network-settings'));
    expect(onOpenModelsSettings).toHaveBeenCalledWith(networkError);
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onSend).toHaveBeenCalledExactlyOnceWith('Question', ['img-id']);
    expect(draft).toHaveValue('Unsent question');
  });

  it('keeps a new pending message when the previous turn sends a late terminal error', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('active');
    for (const event of [start, input, attempt, end]) stream(event);
    store.addPendingInput('active', {
      id: 'later', text: 'Next request', placement: 'turn', attachmentIds: [], createdAtMs: 8000,
    });
    terminal(failure);
    expect(useSessionStore.getState().pendingInputsBySession.active).toHaveLength(1);
  });

  it('retains a global diagnostic until its session becomes visible', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('other');
    for (const event of [start, input, attempt, end]) stream(event);
    store.addPendingInput('other', {
      id: 'other', text: 'Unrelated', placement: 'turn', attachmentIds: [], createdAtMs: 8000,
    });
    terminal(failure);
    expect(useSessionStore.getState().lastError).toBe(failure);
    expect(useSessionStore.getState().pendingInputsBySession.other).toHaveLength(1);
    store.setActiveSession('active');
    expect(useSessionStore.getState().lastError).toBeNull();
  });

  it.each(['error-first', 'turn-first', 'out-of-order'])('deduplicates only a matching terminal error (%s)', order => {
    const store = useSessionStore.getState();
    store.setActiveSession('active');
    stream(start);
    if (order === 'error-first') terminal(failure);
    if (order === 'out-of-order') stream(end);
    stream(attempt);
    if (order !== 'out-of-order') stream(end);
    if (order !== 'error-first') terminal(message);
    expect(useSessionStore.getState().lastError).toBeNull();
    terminal('remote response: ' + failure);
    expect(useSessionStore.getState().lastError).toBe('remote response: ' + failure);
    const other = failure.replace('1234', 'ABCD');
    terminal(other);
    expect(useSessionStore.getState().lastError).toBe(other);
  });
});
