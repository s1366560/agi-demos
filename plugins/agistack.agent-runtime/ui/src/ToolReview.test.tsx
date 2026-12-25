import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { ToolReview } from './ToolReview';

const receipt = {
  operation_id: 'o1', session_id: 's1', revision: 4, status: 'unknown' as const,
  tool_review: { call_id: 'call-1', tracking_stopped: false, evidence_chars: 0 },
};
afterEach(cleanup);

it('renders read-only status without a 4-choice form and reuses the same review_id when stop_tracking hits transport loss', async () => {
  const fetch = vi.fn().mockResolvedValueOnce(receipt).mockRejectedValueOnce(new TypeError())
    .mockResolvedValueOnce({ ...receipt, revision: 5,
      tool_review: { ...receipt.tool_review, tracking_stopped: true } });
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} />);
  fireEvent.click(screen.getByText('Inspect tool status'));
  await screen.findByText(/Outcome unconfirmed/);
  expect(screen.queryByRole('combobox')).toBeNull();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.queryByText('Save review')).toBeNull();
  expect(screen.getByText(/will not resume or rerun tools/)).toBeInTheDocument();
  fireEvent.click(screen.getByText('Stop tracking'));
  await screen.findByRole('alert');
  fireEvent.click(screen.getByText('Stop tracking'));
  await screen.findByText(/Tracking stopped\. The original outcome remains unknown/);
  expect(fetch.mock.calls[1]).toEqual(fetch.mock.calls[2]);
  expect(fetch.mock.calls[1][0]).toBe('/operations/o1/review');
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id: 's1', review_id: expect.any(String), expected_revision: 4, call_id: 'call-1', action: 'stop_tracking',
  });
  expect(screen.queryByText('Stop tracking')).toBeNull();
});

const reviews = [1, 2].map(step => ({ ...receipt.tool_review, step, turn: 1, seq: 2 * step }));
const multi = { ...receipt, tool_reviews: reviews };

it('dismisses reused call IDs individually with sequence and the latest operation revision', async () => {
  const first = { ...reviews[0], tracking_stopped: true };
  const next = { ...multi, revision: 5, tool_reviews: [first, reviews[1]] };
  const final = { ...next, revision: 6, tool_reviews: [first, { ...reviews[1], tracking_stopped: true }] };
  const fetch = vi.fn().mockResolvedValueOnce(multi).mockResolvedValueOnce(next).mockResolvedValueOnce(final);
  const onReceipt = vi.fn();
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} onReceipt={onReceipt} />);
  fireEvent.click(screen.getByText('Inspect tool status'));
  const buttons = await screen.findAllByText('Stop tracking');
  expect(buttons).toHaveLength(2);
  expect(screen.queryByRole('combobox')).toBeNull();
  expect(screen.queryByRole('textbox')).toBeNull();
  fireEvent.click(buttons[0]);
  await screen.findByText(/Tracking stopped/);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toMatchObject({
    seq: 2, call_id: 'call-1', action: 'stop_tracking', expected_revision: 4,
  });
  expect(screen.getAllByText('Stop tracking')).toHaveLength(1);
  fireEvent.click(screen.getByText('Stop tracking'));
  await screen.findAllByText(/Tracking stopped/);
  expect(JSON.parse(fetch.mock.calls[2][1].body)).toMatchObject({
    seq: 4, call_id: 'call-1', action: 'stop_tracking', expected_revision: 5,
  });
  expect(onReceipt.mock.calls.map(([r]) => r)).toEqual([multi, next, final]);
  expect(screen.queryByText('Stop tracking')).toBeNull();
});

it.each([
  { ...multi, session_id: 'other' },
  { ...multi, tool_reviews: [reviews[0], reviews[0]] },
  { ...multi, tool_reviews: [] },
])('rejects mismatched or ambiguous records without a legacy downgrade', async invalid => {
  const fetch = vi.fn().mockResolvedValueOnce(invalid);
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} />);
  fireEvent.click(screen.getByText('Inspect tool status'));
  await screen.findByRole('alert');
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.queryByText('Stop tracking')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('refreshes a stale revision on 409 without replaying the request automatically', async () => {
  const fetch = vi.fn().mockResolvedValueOnce(multi).mockRejectedValueOnce({status:409})
    .mockResolvedValueOnce({...multi,revision:7})
    .mockResolvedValueOnce({...multi,revision:8,tool_reviews:[{...reviews[0],tracking_stopped:true},reviews[1]]});
  render(<ToolReview operationId="o1" sessionId="s1" routes={{fetch}} />);
  fireEvent.click(screen.getByText('Inspect tool status'));
  fireEvent.click((await screen.findAllByText('Stop tracking'))[0]);
  expect(await screen.findByRole('alert')).toHaveTextContent('Record updated');
  expect(fetch.mock.calls[2]).toEqual(['/operations/o1?session_id=s1']);
  fireEvent.click(screen.getAllByText('Stop tracking')[0]);
  await screen.findByText(/Tracking stopped/);
  expect(JSON.parse(fetch.mock.calls[3][1].body)).toMatchObject({expected_revision:7,seq:2,action:'stop_tracking'});
  expect(screen.getAllByText('Stop tracking')).toHaveLength(1);
});

it('keeps pre-existing historical review evidence readable in read-only mode without a pending task', () => {
  const fetch = vi.fn();
  render(<ToolReview operationId="o1" sessionId="s1" routes={{fetch}}
    receipt={{...receipt,status:'unknown',tool_reviews:[{...reviews[0],outcome:'verified',evidence_chars:12}]}} />);
  expect(screen.queryByText('Inspect tool status')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:/Historical review/}));
  expect(screen.getByText(/Evidence saved · Executed as expected/)).toBeInTheDocument();
  expect(screen.queryByRole('combobox')).toBeNull();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.queryByText('Stop tracking')).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});

it('locks bilingual safe next-step guidance without implying recovery or bypassing checks', async () => {
  const { en, zhCN } = await import('./locale');
  expect(en['toolReview.nextStepHint']).toContain('will not resume or rerun tools');
  expect(en['toolReview.nextStepHint']).not.toMatch(/change (?:the )?arguments|bypass/i);
  expect(zhCN['toolReview.nextStepHint']).toContain('不会恢复任务或重新执行工具');
  expect(zhCN['toolReview.nextStepHint']).not.toMatch(/调整参数|修改参数|绕过/);
});

it('keeps Tracking stopped label when expanded without historical outcome and keeps legacy uncertain records pending', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({
    ...receipt, revision: 5, tool_review: { ...receipt.tool_review, tracking_stopped: true },
  });
  const { rerender } = render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} receipt={receipt} />);
  fireEvent.click(screen.getByRole('button', { name: 'Inspect tool status' }));
  fireEvent.click(screen.getByRole('button', { name: 'Stop tracking' }));
  await screen.findByText(/Tracking stopped\. The original outcome remains unknown/);
  expect(screen.getByRole('button', { name: 'Tracking stopped' })).toHaveAttribute('aria-expanded', 'true');
  expect(screen.queryByRole('button', { name: /Historical review/ })).toBeNull();

  const legacyUncertain = {
    ...receipt,
    operation_id: 'o2',
    tool_reviews: [{ ...reviews[0], outcome: 'uncertain' as const, evidence_chars: 9 }],
  };
  rerender(<ToolReview operationId="o2" sessionId="s1" routes={{ fetch }} receipt={legacyUncertain} />);
  fireEvent.click(screen.getByRole('button', { name: 'Inspect tool status' }));
  expect(screen.getByText(/Evidence saved · Still uncertain/)).toBeInTheDocument();
  expect(screen.getByText(/Outcome unconfirmed/)).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Stop tracking' })).toBeInTheDocument();
});
