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
});
