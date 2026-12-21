import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { ToolReview } from './ToolReview';

const receipt = {
  operation_id: 'o1', session_id: 's1', revision: 4, status: 'unknown',
  tool_review: { call_id: 'call-1', tracking_stopped: false, evidence_chars: 0 },
};
afterEach(cleanup);

it('requires an explicit outcome, retains evidence on transport loss and reuses the same id', async () => {
  const fetch = vi.fn().mockResolvedValueOnce(receipt).mockRejectedValueOnce(new TypeError())
    .mockResolvedValueOnce({ ...receipt, revision: 5,
      tool_review: { ...receipt.tool_review, outcome: 'not_executed', evidence_chars: 3 } });
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} />);
  fireEvent.click(screen.getByText('Review evidence'));
  fireEvent.change(await screen.findByRole('textbox'), {target: {value:'未执行'}});
  expect(screen.getByText('Save review')).toBeDisabled();
  fireEvent.change(screen.getByRole('combobox'), {target: {value:'not_executed'}});
  fireEvent.click(screen.getByText('Save review'));
  await screen.findByRole('alert');
  expect(screen.getByRole('textbox')).toHaveValue('未执行');
  fireEvent.click(screen.getByText('Save review'));
  await screen.findByText(/Evidence saved/);
  expect(fetch.mock.calls[1]).toEqual(fetch.mock.calls[2]);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toMatchObject({
    call_id:'call-1', session_id:'s1', action:'review_evidence', expected_revision:4,
    outcome:'not_executed', evidence:'未执行',
  });
});

it('submits only a tracking change and never replays an uncertain call', async () => {
  const fetch = vi.fn().mockResolvedValueOnce(receipt).mockResolvedValueOnce({
    ...receipt, revision:5, tool_review:{...receipt.tool_review, tracking_stopped:true},
  });
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} />);
  fireEvent.click(screen.getByText('Review evidence'));
  fireEvent.click(await screen.findByText('Stop tracking'));
  await screen.findByText(/Tracking stopped/);
  expect(fetch.mock.calls[1][0]).toBe('/operations/o1/review');
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id:'s1', review_id:expect.any(String), expected_revision:4, call_id:'call-1', action:'stop_tracking',
  });
  expect(screen.queryByRole('textbox')).toBeNull();
});

const reviews = [1, 2].map(step => ({ ...receipt.tool_review, step, turn: 1, seq: 2 * step }));
const multi = { ...receipt, tool_reviews: reviews };

it('reviews reused call IDs individually with sequence and the latest operation revision', async () => {
  const first = { ...reviews[0], outcome: 'verified', evidence_chars: 4 };
  const next = { ...multi, revision: 5, tool_reviews: [first, reviews[1]] };
  const final = { ...next, revision: 6, tool_reviews: [first, { ...reviews[1], tracking_stopped: true }] };
  const fetch = vi.fn().mockResolvedValueOnce(multi).mockResolvedValueOnce(next).mockResolvedValueOnce(final);
  const onReceipt = vi.fn();
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} onReceipt={onReceipt} />);
  fireEvent.click(screen.getByText('Review evidence'));
  const fields = await screen.findAllByRole('textbox');
  expect(fields).toHaveLength(2);
  fireEvent.change(fields[1], { target: { value: 'keep second draft' } });
  fireEvent.change(fields[0], { target: { value: 'done' } });
  fireEvent.change(screen.getAllByRole('combobox')[0], { target: { value: 'verified' } });
  fireEvent.click(screen.getAllByText('Save review')[0]);
  await screen.findByText(/Evidence saved/);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toMatchObject({
    seq: 2, call_id: 'call-1', outcome: 'verified', expected_revision: 4, evidence: 'done',
  });
  expect(screen.getByRole('textbox')).toHaveValue('keep second draft');
  fireEvent.click(screen.getByText('Stop tracking'));
  await screen.findByText(/Tracking stopped/);
  expect(JSON.parse(fetch.mock.calls[2][1].body)).toMatchObject({
    seq: 4, call_id: 'call-1', action: 'stop_tracking', expected_revision: 5,
  });
  expect(onReceipt.mock.calls.map(([r]) => r)).toEqual([multi, next, final]);
  expect(screen.queryByRole('textbox')).toBeNull();
});

it.each([
  { ...multi, session_id: 'other' },
  { ...multi, tool_reviews: [reviews[0], reviews[0]] },
  { ...multi, tool_reviews: [] },
])('rejects mismatched or ambiguous records without a legacy downgrade', async invalid => {
  const fetch = vi.fn().mockResolvedValueOnce(invalid);
  render(<ToolReview operationId="o1" sessionId="s1" routes={{ fetch }} />);
  fireEvent.click(screen.getByText('Review evidence'));
  await screen.findByRole('alert');
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('refreshes a stale revision without replaying the request or dropping draft evidence', async () => {
  const fetch = vi.fn().mockResolvedValueOnce(multi).mockRejectedValueOnce({status:409})
    .mockResolvedValueOnce({...multi,revision:7})
    .mockResolvedValueOnce({...multi,revision:8,tool_reviews:[{...reviews[0],outcome:'uncertain'},reviews[1]]});
  render(<ToolReview operationId="o1" sessionId="s1" routes={{fetch}} />);
  fireEvent.click(screen.getByText('Review evidence'));
  const draft = (await screen.findAllByRole('textbox'))[0];
  fireEvent.change(draft, {target:{value:'will check later'}});
  fireEvent.change(screen.getAllByRole('combobox')[0], {target:{value:'uncertain'}});
  fireEvent.click(screen.getAllByText('Save review')[0]);
  expect(await screen.findByRole('alert')).toHaveTextContent('Record updated');
  expect(draft).toHaveValue('will check later');
  expect(fetch.mock.calls[2]).toEqual(['/operations/o1?session_id=s1']);
  fireEvent.click(screen.getAllByText('Save review')[0]);
  await screen.findByText(/Evidence saved/);
  expect(JSON.parse(fetch.mock.calls[3][1].body)).toMatchObject({expected_revision:7,seq:2});
  expect(screen.getAllByRole('textbox')).toHaveLength(2);
});

it('keeps reviewed records readable when reopening the session without a pending task', () => {
  const fetch = vi.fn();
  render(<ToolReview operationId="o1" sessionId="s1" routes={{fetch}}
    receipt={{...receipt,status:'unknown',tool_reviews:[{...reviews[0],outcome:'verified'}]}} />);
  expect(screen.queryByText('Review evidence')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:/Reviewed/}));
  expect(screen.getByText(/Evidence saved/)).toBeInTheDocument();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});
