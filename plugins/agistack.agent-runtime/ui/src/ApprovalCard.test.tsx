import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import { ApprovalCard, type ApprovalCardFeedback } from './ApprovalCard';
import {
  askUserCopy,
  classifyAskUserResolveError,
  type ResolveApprovalOutcome,
} from './askUserFeedback';

const sampleApproval: PendingApprovalDto = {
  call_id: 'call-42',
  session_id: 'sess-1',
  tool_name: 'bash',
  kind: 'tool_approval',
  reason: 'Run build script',
  raw_arguments: '{"command":"echo hi"}',
  options: [],
  created_at_ms: 1700000000000,
};

const sampleQuestion: PendingApprovalDto = {
  call_id: 'ask-synthetic-1',
  session_id: 'sess-1',
  tool_name: 'ask_user',
  kind: 'ask_user',
  reason: 'Choose how to continue this read-only synthetic check',
  raw_arguments: '{}',
  options: [
    'Proceed with local deterministic read-only verification without touching external targets',
    'https://synthetic.example.invalid/super-long-unbroken-english-option-token-without-any-spaces/fixture.json',
    '选项三：使用本地只读合成问答验证长中文选项在窄布局与 320px 视口下的自然换行与按钮可达性',
  ],
  created_at_ms: 1700000001000,
};

afterEach(cleanup);

describe('ApprovalCard', () => {
  it('passes optional deny reason to onResolve instead of hardcoded text', () => {
    const onResolve = vi.fn();
    render(<ApprovalCard approval={sampleApproval} onResolve={onResolve} />);

    expect(screen.getByTestId('approval-card-call-42')).toHaveAttribute('role', 'alert');

    const reasonInput = screen.getByRole('textbox');
    fireEvent.change(reasonInput, { target: { value: 'Use dry-run flag first' } });
    fireEvent.click(screen.getByRole('button', { name: /hitl\.deny|Deny/ }));

    expect(onResolve).toHaveBeenCalledWith('call-42', 'deny', 'Use dry-run flag first');
  });

  it('supports Enter to approve and Escape to deny while ignoring IME composition events', () => {
    const onResolve = vi.fn();
    render(<ApprovalCard approval={sampleApproval} onResolve={onResolve} />);

    const imeEnter = new KeyboardEvent('keydown', { key: 'Enter', isComposing: true });
    window.dispatchEvent(imeEnter);
    expect(onResolve).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onResolve).toHaveBeenLastCalledWith('call-42', 'deny', undefined);

    fireEvent.keyDown(window, { key: 'Enter' });
    expect(onResolve).toHaveBeenLastCalledWith('call-42', 'approve_once');
  });

  it('renders ask_user as an accessible region with wrapping option buttons and semantic form', () => {
    const onResolve = vi.fn();
    render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);

    const card = screen.getByTestId('approval-card-ask-synthetic-1');
    expect(card).toHaveAttribute('role', 'region');

    const optionButtons = card.querySelectorAll('button.hitl-option-btn');
    expect(optionButtons).toHaveLength(3);
    for (const btn of optionButtons) {
      expect(btn).toHaveAttribute('type', 'button');
    }

    const form = card.querySelector('form.hitl-question-form');
    expect(form).not.toBeNull();
    const input = screen.getByLabelText('Your reply');
    expect(input).toHaveClass('hitl-question-input');
    expect(input).toHaveAttribute('name', 'ask_user_reply');

    const submitBtn = card.querySelector('button.hitl-submit-btn');
    expect(submitBtn).toHaveAttribute('type', 'submit');
    expect(submitBtn).toBeDisabled();
  });

  it('preserves custom draft and displays honest error feedback when submission is not submitted or unconfirmed', async () => {
    const notSubmittedOutcome: ResolveApprovalOutcome = {
      status: 'not_submitted',
      message: askUserCopy('en').notSubmittedStale,
    };
    const onResolve = vi.fn().mockResolvedValueOnce(notSubmittedOutcome);

    render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);
    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Keep this synthetic draft' } });
    fireEvent.click(screen.getByRole('button', { name: /hitl\.submitAnswer|Submit Answer/ }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'alert');
    });
    expect(screen.getByTestId('hitl-question-feedback')).toHaveTextContent(
      'Your reply was not submitted; your draft is kept',
    );
    expect(input).toHaveValue('Keep this synthetic draft');
    expect(input).toHaveAttribute('aria-invalid', 'true');

    // Editing the draft clears the stale validation alert without losing text
    fireEvent.change(input, { target: { value: 'Keep this synthetic draft v2' } });
    expect(screen.queryByTestId('hitl-question-feedback')).not.toBeInTheDocument();
    expect(input).toHaveValue('Keep this synthetic draft v2');
  });

  it('preserves draft and reports unconfirmed status when onResolve rejects', async () => {
    const onResolve = vi.fn().mockRejectedValueOnce(new Error('network drop'));
    render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Unconfirmed reply draft' } });
    fireEvent.click(screen.getByRole('button', { name: /hitl\.submitAnswer|Submit Answer/ }));

    await waitFor(() => {
      expect(screen.getByTestId('hitl-question-feedback')).toHaveAttribute('role', 'alert');
    });
    expect(screen.getByTestId('hitl-question-feedback')).toHaveTextContent(
      'Could not confirm whether your reply was received. Your draft is kept',
    );
    expect(input).toHaveValue('Unconfirmed reply draft');
  });

  it('guards against rapid duplicate clicks and clears draft only after confirmed receipt', async () => {
    let settle!: (value: ResolveApprovalOutcome) => void;
    const onResolve = vi.fn(
      () =>
        new Promise<ResolveApprovalOutcome>((resolve) => {
          settle = resolve;
        }),
    );

    render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);
    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Confirmed synthetic answer' } });

    const submitBtn = screen.getByRole('button', { name: /hitl\.submitAnswer|Submit Answer/ });
    fireEvent.click(submitBtn);
    fireEvent.click(submitBtn);

    expect(onResolve).toHaveBeenCalledTimes(1);
    expect(onResolve).toHaveBeenCalledWith(
      'ask-synthetic-1',
      'answer',
      'Confirmed synthetic answer',
    );
    expect(screen.getByTestId('approval-card-ask-synthetic-1')).toHaveAttribute('aria-busy', 'true');
    // Draft stays visible while request is in flight
    expect(input).toHaveValue('Confirmed synthetic answer');

    await act(async () => {
      settle({ status: 'submitted', message: askUserCopy('en').received });
    });

    expect(input).toHaveValue('');
    const feedback = screen.getByTestId('hitl-question-feedback');
    expect(feedback).toHaveAttribute('role', 'status');
    expect(feedback).toHaveTextContent('receipt alone does not mean the task is complete');
  });

  it('ignores IME composition Enter on ask_user input and submits normal Enter once', async () => {
    const onResolve = vi.fn().mockResolvedValue({
      status: 'submitted',
      message: askUserCopy('en').received,
    } satisfies ResolveApprovalOutcome);
    render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: '你好' } });

    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
    expect(onResolve).not.toHaveBeenCalled();
    expect(input).toHaveValue('你好');

    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => {
      expect(onResolve).toHaveBeenCalledTimes(1);
    });
    expect(onResolve).toHaveBeenCalledWith('ask-synthetic-1', 'answer', '你好');
  });

  it('supports controlled draft and feedback persistence across remounts', () => {
    let draft = 'Preserved across refresh';
    let feedback: ApprovalCardFeedback | null = {
      tone: 'error',
      text: askUserCopy('en').unconfirmed,
    };
    const onResolve = vi.fn();

    const { unmount } = render(
      <ApprovalCard
        approval={sampleQuestion}
        draft={draft}
        onDraftChange={(v) => {
          draft = v;
        }}
        feedback={feedback}
        onFeedbackChange={(f) => {
          feedback = f;
        }}
        onResolve={onResolve}
      />,
    );
    unmount();

    render(
      <ApprovalCard
        approval={sampleQuestion}
        draft={draft}
        feedback={feedback}
        onResolve={onResolve}
      />,
    );
    expect(screen.getByLabelText('Your reply')).toHaveValue('Preserved across refresh');
    expect(screen.getByTestId('hitl-question-feedback')).toHaveTextContent(
      askUserCopy('en').unconfirmed,
    );
  });

  it('resets uncontrolled state when approval identity changes without remounting', () => {
    const onResolve = vi.fn();
    const { rerender } = render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);

    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Session 1 draft' } });
    expect(input).toHaveValue('Session 1 draft');

    rerender(
      <ApprovalCard
        approval={{ ...sampleQuestion, session_id: 'sess-2', call_id: 'ask-synthetic-2' }}
        onResolve={onResolve}
      />,
    );
    expect(screen.getByLabelText('Your reply')).toHaveValue('');
  });

  it('shows Reply received instead of Submitting when status feedback is already confirmed', () => {
    render(
      <ApprovalCard
        approval={sampleQuestion}
        busy
        feedback={{ tone: 'status', text: askUserCopy('en').received }}
        onResolve={vi.fn()}
      />,
    );

    const card = screen.getByTestId('approval-card-ask-synthetic-1');
    expect(card).toHaveTextContent('Reply received');
    expect(card).not.toHaveTextContent('Submitting reply...');
  });

  it('avoids duplicate feedback updates when feedback is controlled by parent', async () => {
    const onFeedbackChange = vi.fn();
    const onResolve = vi.fn().mockResolvedValue({
      status: 'not_submitted',
      message: askUserCopy('en').notSubmittedStale,
    } satisfies ResolveApprovalOutcome);

    render(
      <ApprovalCard
        approval={sampleQuestion}
        draft="Controlled draft"
        onDraftChange={vi.fn()}
        feedback={null}
        onFeedbackChange={onFeedbackChange}
        onResolve={onResolve}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /hitl\.submitAnswer|Submit Answer/ }));
    await waitFor(() => {
      expect(onResolve).toHaveBeenCalledTimes(1);
    });
    expect(onFeedbackChange).not.toHaveBeenCalled();
  });

  it('ignores stale in-flight resolution if standalone approval identity changes mid-flight', async () => {
    let settleFirst!: (v: ResolveApprovalOutcome) => void;
    const onResolve = vi.fn(
      () =>
        new Promise<ResolveApprovalOutcome>((resolve) => {
          settleFirst = resolve;
        }),
    );

    const { rerender } = render(<ApprovalCard approval={sampleQuestion} onResolve={onResolve} />);
    const input = screen.getByLabelText('Your reply');
    fireEvent.change(input, { target: { value: 'Q1 reply' } });
    fireEvent.click(screen.getByRole('button', { name: /hitl\.submitAnswer|Submit Answer/ }));

    // Swap approval identity while Q1 promise is still pending, then type Q2 draft.
    rerender(
      <ApprovalCard
        approval={{ ...sampleQuestion, call_id: 'ask-synthetic-2' }}
        onResolve={onResolve}
      />,
    );
    const input2 = screen.getByLabelText('Your reply');
    fireEvent.change(input2, { target: { value: 'Q2 draft' } });

    await act(async () => {
      settleFirst({ status: 'submitted', message: askUserCopy('en').received });
    });

    // Q1 settling must not wipe Q2's draft or inject Q1's feedback into Q2.
    expect(input2).toHaveValue('Q2 draft');
    expect(screen.queryByTestId('hitl-question-feedback')).not.toBeInTheDocument();
  });
});

describe('classifyAskUserResolveError', () => {
  it('distinguishes explicit rejection from unconfirmed network or server failures', () => {
    expect(classifyAskUserResolveError({ status: 409 }, 'en')).toEqual({
      status: 'not_submitted',
      message: askUserCopy('en').notSubmittedStale,
    });
    expect(classifyAskUserResolveError({ status: 403 }, 'zh-CN')).toEqual({
      status: 'not_submitted',
      message: askUserCopy('zh-CN').notSubmittedDenied,
    });
    expect(classifyAskUserResolveError({ status: 503 }, 'en')).toEqual({
      status: 'unconfirmed',
      message: askUserCopy('en').unconfirmed,
    });
    expect(classifyAskUserResolveError(new Error('offline'), 'zh-CN')).toEqual({
      status: 'unconfirmed',
      message: askUserCopy('zh-CN').unconfirmed,
    });
  });
});
