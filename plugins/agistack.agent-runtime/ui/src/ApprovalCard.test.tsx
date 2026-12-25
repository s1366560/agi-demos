import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import { ApprovalCard } from './ApprovalCard';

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

afterEach(cleanup);

describe('ApprovalCard', () => {
  it('passes optional deny reason to onResolve instead of hardcoded text', () => {
    const onResolve = vi.fn();
    render(<ApprovalCard approval={sampleApproval} onResolve={onResolve} />);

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

  it('renders long English and Chinese options with wrapping classes and native form submit', () => {
    const onResolve = vi.fn().mockResolvedValue({ ok: true });
    const questionApproval: PendingApprovalDto = {
      call_id: 'ask-wrap-1',
      session_id: 'sess-1',
      tool_name: 'ask_user',
      kind: 'ask_user',
      reason: 'Choose the verification strategy for this synthetic task',
      raw_arguments: '{}',
      options: [
        'Use deterministic local read-only fixtures with https://example.invalid/super-long-unbroken-segment-for-wrapping-check/path/to/resource',
        '选项二：使用本地只读合成数据验证长中文选项自然换行且不溢出右侧边界',
      ],
      created_at_ms: 1700000000001,
    };

    const { container } = render(<ApprovalCard approval={questionApproval} onResolve={onResolve} />);
    const optionButtons = container.querySelectorAll('button.hitl-option-btn');
    expect(optionButtons).toHaveLength(2);
    expect(container.querySelector('form.hitl-question-form')).not.toBeNull();
    const submitBtn = screen.getByRole('button', { name: /hitl\.submitAnswer|Submit/ });
    expect(submitBtn).toHaveAttribute('type', 'submit');
  });

  it('preserves custom reply on failure, clears only on confirmed success, and blocks duplicate clicks while in flight', async () => {
    let resolveFirst!: (value: { ok: boolean; message?: string }) => void;
    const onResolve = vi
      .fn()
      .mockImplementationOnce(() => new Promise((r) => { resolveFirst = r; }))
      .mockResolvedValueOnce({ ok: true });
    const questionApproval: PendingApprovalDto = {
      call_id: 'ask-custom-1',
      session_id: 'sess-1',
      tool_name: 'ask_user',
      kind: 'ask_user',
      reason: 'Provide a synthetic label',
      raw_arguments: '{}',
      options: ['Alpha'],
      created_at_ms: 1700000000002,
    };

    render(<ApprovalCard approval={questionApproval} onResolve={onResolve} />);
    const input = screen.getByRole('textbox');
    const submitBtn = screen.getByRole('button', { name: /hitl\.submitAnswer|Submit/ });
    const optionBtn = screen.getByRole('button', { name: 'Alpha' });

    fireEvent.change(input, { target: { value: 'Keep my draft text' } });
    // IME composition Enter must not submit.
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    expect(onResolve).not.toHaveBeenCalled();

    fireEvent.click(submitBtn);
    fireEvent.click(submitBtn);
    fireEvent.click(optionBtn);
    expect(onResolve).toHaveBeenCalledTimes(1);
    expect(onResolve).toHaveBeenCalledWith('ask-custom-1', 'answer', 'Keep my draft text');
    expect(submitBtn).toBeDisabled();

    resolveFirst({ ok: false, message: 'Reply could not be delivered.' });
    expect(await screen.findByText('Reply could not be delivered.')).toBeInTheDocument();
    expect(input).toHaveValue('Keep my draft text');

    fireEvent.click(submitBtn);
    expect(onResolve).toHaveBeenCalledTimes(2);
    await vi.waitFor(() => {
      expect(input).toHaveValue('');
    });
  });
});

