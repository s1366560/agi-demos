import { render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { ObservabilityPanel } from './ObservabilityPanel';

it('keeps telemetry and audits available without optional memory or status providers', async () => {
  const fetch = vi.fn(async (path: string) => path.startsWith('/summary?')
    ? { source_instance:'42', version:'0.3.0', failed_stage:null, average_turns_per_session: 1, audit:[], summary:{ kv_cache_hit_rate: 0.25, prompt_tokens: 100, completion_tokens: 20, cached_tokens: 25,
        cache_write_tokens: 0, total_sessions: 1, total_turns: 1, audit_events_count: 0, dynamic_providers: [] } }
    : []);
  const { sdk } = createTestUiSdk('agistack.observability', { fetch, scope: { sessionId: 'sid' } });
  const { unmount } = render(<ObservabilityPanel sdk={sdk} />);
  expect(await screen.findByText('25.0%')).toBeTruthy();
  expect(screen.getByText(/1.00 turns per session/)).toBeTruthy();
  expect(screen.getByText(/Agent #42/)).toBeTruthy();
  expect(screen.getByText(/No audited decisions/)).toBeTruthy();
  expect(screen.queryByRole('button', { name: /Distill Active Session/ })).toBeNull();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/summary?include_audit=true&limit=100']);
  unmount();
});
