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
