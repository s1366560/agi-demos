import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { ResumeTurn } from './ResumeTurn';

afterEach(cleanup);

it('resumes the verified revision without sending the prompt again', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({
    operation_id:'o1', session_id:'s1', revision:4, status:'failed',
    failure:{code:'FIRST_TOKEN_TIMEOUT', actions:['resume']},
  }).mockResolvedValueOnce({operation_id:'child',session_id:'s1',status:'completed'});
  render(<ResumeTurn operationId="o1" sessionId="s1" routes={{fetch}} />);
  fireEvent.click(await screen.findByText('Continue'));
  await screen.findByText('Completed');
  expect(fetch.mock.calls[1][0]).toBe('/operations/o1/review?action=resume');
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id:'s1', expected_revision:4, request_id:expect.any(String),
  });
});

it('follows a committed successor when the response was lost', async () => {
  const fetch = vi.fn()
    .mockResolvedValueOnce({operation_id:'o1', session_id:'s1', status:'failed', successor_id:'o2'})
    .mockResolvedValueOnce({operation_id:'o2', session_id:'s1', status:'completed'});
  render(<ResumeTurn operationId="o1" sessionId="s1" routes={{fetch}} />);
  await screen.findByText('Completed');
  expect(fetch.mock.calls[1]).toEqual(['/operations/o2?session_id=s1']);
});

it('does not trust a successor that belongs to a different session', async () => {
  const fetch = vi.fn()
    .mockResolvedValueOnce({operation_id:'o1', session_id:'s1', status:'failed', successor_id:'o2'})
    .mockResolvedValueOnce({operation_id:'o2', session_id:'s2', status:'completed'});
  render(<ResumeTurn operationId="o1" sessionId="s1" routes={{fetch}} />);
  await screen.findByText(/Check progress/);
  expect(screen.queryByText('Completed')).not.toBeInTheDocument();
});

it('keeps the parent resume action when a reserved successor never started', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({
    operation_id:'o1', session_id:'s1', revision:4, status:'failed', successor_id:'o2',
    failure:{code:'FIRST_TOKEN_TIMEOUT',actions:['resume']},
  }).mockResolvedValueOnce({operation_id:'o2',session_id:'s1',status:'completed'});
  render(<ResumeTurn operationId="o1" sessionId="s1" routes={{fetch}} />);
  fireEvent.click(await screen.findByText('Continue'));
  await screen.findByText('Completed');
  expect(fetch.mock.calls.map(([path])=>path)).toEqual([
    '/operations/o1?session_id=s1','/operations/o1/review?action=resume',
  ]);
});

it('keeps progress inline and never exposes raw failure codes in a checkpoint', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({operation_id:'o1',session_id:'s1',revision:4,status:'failed',
    failure:{code:'PARTIAL_RESPONSE',actions:['resume']}});
  render(<ResumeTurn operationId="o1" sessionId="s1" routes={{fetch}} />);
  await screen.findByText('Confirm regeneration');
  expect(screen.queryByText(/PARTIAL_RESPONSE/)).toBeNull();
  expect(document.querySelector('.turn-terminal-notice')).toBeNull();
});
