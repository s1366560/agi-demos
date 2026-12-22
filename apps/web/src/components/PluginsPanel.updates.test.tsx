import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { HttpError } from '@/services/httpBase';
import { hostApiClient } from '@/services/hostApiClient';
import { PluginsPanel } from './PluginsPanel';
import { admin, mockPluginPanel, sampleInspection, sampleOverview } from './PluginsPanel.fixtures';

const candidates: PluginUpdateCandidateDto[] = sampleOverview.plugins.map(p => ({
  plugin_id: p.id, name: p.name, current_version: p.version, latest_version: '2.0.0',
  index_id: 'official', source: p.source, is_major_update: true, signer_matches_installed: true,
  compatibility: p.compatibility, available_versions: ['2.0.0'],
}));

const reviews: PluginUpdateReviewDto[] = candidates.map((candidate, index) => ({
  plugin_id: candidate.plugin_id, current_version: candidate.current_version,
  target_version: candidate.latest_version, expected_sha256: 'a'.repeat(64),
  signer_key_id: 'current-signer', previous_signer_key_id: index ? 'old-signer' : 'current-signer',
  missing_permissions: index ? [] : ['event:request:host.session.document'],
  review_token: String(index).repeat(64),
}));

beforeEach(() => {
  mockPluginPanel();
  vi.spyOn(hostApiClient, 'checkPluginUpdates').mockResolvedValue(candidates);
  vi.spyOn(hostApiClient, 'previewPluginUpdates').mockResolvedValue(reviews);
  vi.spyOn(hostApiClient, 'applyPluginUpdates').mockResolvedValue(sampleOverview.tasks);
});

afterEach(() => {
  act(() => localeRuntime.setLocale('en'));
});

async function check(access = admin, onAssemblyChanged?: () => Promise<void>) {
  const panel = render(<PluginsPanel access={access} onAssemblyChanged={onAssemblyChanged} />);
  const checkUpdates = await screen.findByText('Check Updates');
  await waitFor(() => expect(checkUpdates).toBeEnabled());
  fireEvent.click(checkUpdates);
  await screen.findByTestId('plugin-update-all');
  return panel;
}

it('shows each new permission and signer change before applying exactly the approved batch', async () => {
  await check();
  const button = screen.getByTestId('plugin-update-all');
  fireEvent.click(button);
  const review = within(await screen.findByTestId('plugin-batch-update-review'));
  expect(hostApiClient.previewPluginUpdates).toHaveBeenCalledWith(candidates.map(p => p.plugin_id), expect.anything());
  expect(review.getByText('event:request:host.session.document')).toBeVisible();
  expect(review.getByText('old-signer')).toBeVisible();
  expect(review.getByText('current-signer')).toBeVisible();
  expect(button).toBeDisabled();
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
  fireEvent.click(review.getByTestId('plugin-batch-update-cancel'));
  expect(screen.queryByTestId('plugin-batch-update-review')).toBeNull();
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
  const fresh = reviews.map(r => ({ ...r, review_token: 'b'.repeat(64) }));
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce(fresh);
  fireEvent.click(button);
  const confirm = await screen.findByTestId('plugin-batch-update-confirm');
  fireEvent.click(confirm);
  await act(async () => { fireEvent.click(confirm); });
  expect(hostApiClient.applyPluginUpdates).toHaveBeenCalledExactlyOnceWith({ reviewed_updates: fresh });
  await screen.findByTestId('plugin-task-ptask-1234');
});

it('applies the filtered selection immediately when there is no change in grants or signer', async () => {
  await check({ ...admin, can_manage_grants: false });
  const unchanged = { ...reviews[1], previous_signer_key_id: reviews[1].signer_key_id };
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce([unchanged]);
  fireEvent.click(screen.getByText('Compiled WASM (1)'));
  fireEvent.click(screen.getByText('Update All (1)'));
  await screen.findByTestId('plugin-task-ptask-1234');
  expect(hostApiClient.previewPluginUpdates).toHaveBeenCalledWith([unchanged.plugin_id], expect.anything());
  expect(hostApiClient.applyPluginUpdates).toHaveBeenCalledExactlyOnceWith({ reviewed_updates: [unchanged] });
});

it('prevents duplicate previews and ignores even a safe result after leaving the tab', async () => {
  let finish!: (rows: PluginUpdateReviewDto[]) => void;
  vi.mocked(hostApiClient.previewPluginUpdates).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await check();
  const button = screen.getByTestId('plugin-update-all');
  fireEvent.click(button);
  fireEvent.click(button);
  expect(button).toBeDisabled();
  expect(hostApiClient.previewPluginUpdates).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
  await act(async () => finish(reviews.map(r => ({ ...r, previous_signer_key_id: r.signer_key_id, missing_permissions: [] }))));
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
});

it('requires approval for signer changes alone and localizes the review without replacing it', async () => {
  await check();
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce([reviews[1]]);
  fireEvent.click(screen.getByText('Compiled WASM (1)'));
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  const confirm = await screen.findByTestId('plugin-batch-update-confirm');
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByText('发布者签名密钥变更')).toBeVisible();
  expect(confirm).toHaveTextContent('授权并全部更新（1）');
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
  fireEvent.click(confirm);
  await screen.findByTestId('plugin-task-ptask-1234');
  expect(hostApiClient.applyPluginUpdates).toHaveBeenCalledExactlyOnceWith({ reviewed_updates: [reviews[1]] });
});

it('reports a denied Fake-IP lookup without stale update notices or raw HTTP diagnostics', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockResolvedValueOnce([]).mockRejectedValueOnce(
    new HttpError(400, JSON.stringify({
      error: "index 'demo' unavailable: MARKET_SYNTHETIC_DNS_DENIED: s1366560.github.io (private details)",
      debug: 'private backend detail',
    })),
  );
  render(<PluginsPanel access={admin} />);
  const button = await screen.findByText('Check Updates');
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  await screen.findByText(/up to date/i);
  fireEvent.click(button);
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent(/Fake-IP.*s1366560.github.io/);
  expect(alert).not.toHaveTextContent('private');
  expect(screen.queryByText(/up to date/i)).toBeNull();
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(alert).toHaveTextContent(/网络安全.*s1366560.github.io/);
});

it('distinguishes unavailable market indexes from an outdated inspection', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockRejectedValueOnce(
    new HttpError(400, JSON.stringify({ error: 'MARKET_UNAVAILABLE: market.example.org (HTTP 503)' })),
  );
  await clickAdvancedUpdate();
  expect(await screen.findByRole('alert')).toHaveTextContent(/market.*unavailable.*market.example.org/i);
});

it('explains a failed review without exposing response text or falling back to an unreviewed batch', async () => {
  vi.mocked(hostApiClient.previewPluginUpdates).mockRejectedValueOnce(new HttpError(400, 'raw response text'));
  await check();
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  const error = await screen.findByRole('alert');
  expect(error).toHaveTextContent(/check for updates again/i);
  expect(error).toHaveTextContent(/no updates were queued/i);
  expect(error).not.toHaveTextContent(/does not match|raw response text/i);
  const retry = screen.getByTestId('plugin-update-all');
  expect(retry).toBeEnabled();
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
  fireEvent.click(retry);
  await screen.findByTestId('plugin-batch-update-review');
  expect(hostApiClient.previewPluginUpdates).toHaveBeenCalledTimes(2);
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
});

it('rejects a missing or mismatched preview instead of applying an unintended selection', async () => {
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce([]);
  await check();
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/check for updates again/i);
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
});

it('keeps permission and signer changes blocked for a plugin manager without grant access', async () => {
  await check({ ...admin, can_manage_grants: false });
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  const confirm = await screen.findByTestId('plugin-batch-update-confirm');
  expect(confirm).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent(/permission/i);
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
});

it('does not offer a single permission grant to a plugin manager without grant access', async () => {
  const review = reviews[0];
  vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, id: review.plugin_id, installed: true, installed_version: review.current_version,
    trusted: true, signer_key_id: review.signer_key_id, version: review.target_version, update_review: review,
  });
  await check({ ...admin, can_manage_grants: false });
  fireEvent.click(screen.getByTestId('update-available-' + review.plugin_id));
  expect(await screen.findByTestId('plugin-confirm-install')).toBeDisabled();
  expect(screen.queryByTestId('plugin-update-consent')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/permission/i);
});

it('keeps the legacy session document migration behind grant access for custom installs', async () => {
  vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, installed: true, trusted: true, signer_key_id: 'publisher',
    session_document_migration: 'a'.repeat(64),
  });
  render(<PluginsPanel access={{ ...admin, can_manage_grants: false }} profile="desktop" />);
  fireEvent.click(screen.getByRole('tab', { name: 'Custom Install' }));
  fireEvent.change(await screen.findByRole('textbox', { name: 'Custom plugin spec or local path' }),
    { target: { value: 'demo@1.0.0' } });
  fireEvent.click(screen.getByText('Preflight Inspect'));
  expect(await screen.findByTestId('plugin-confirm-install')).toBeDisabled();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/permission/i);
});

it('blocks a legacy workspace UI permission migration without grant access', async () => {
  const review = reviews[0];
  vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, id: review.plugin_id, installed: true, installed_version: review.current_version,
    trusted: true, signer_key_id: review.signer_key_id, version: review.target_version,
    ui_module_migration: 'd'.repeat(64), added_permissions: ['ui:client_module', 'ui:slot:workspace.resources'],
  });
  await check({ ...admin, can_manage_grants: false });
  fireEvent.click(screen.getByTestId('update-available-' + review.plugin_id));
  expect(await screen.findByTestId('plugin-confirm-install')).toBeDisabled();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/permission/i);
});

it('prevents approving an incompatible release together with a grant', async () => {
  const review = reviews[0];
  vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, id: review.plugin_id, installed: true, installed_version: review.current_version,
    trusted: true, signer_key_id: review.signer_key_id, version: review.target_version, update_review: review,
    compatibility: { ...sampleInspection.compatibility, state: 'incompatible' },
  });
  await check();
  fireEvent.click(screen.getByTestId('update-available-' + review.plugin_id));
  expect(await screen.findByTestId('plugin-confirm-install')).toBeDisabled();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/incompatible/i);
});

it('binds individual approval to the inspected update and does not also send a legacy migration', async () => {
  const review = reviews[0];
  vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, id: review.plugin_id, installed: true, installed_version: review.current_version,
    trusted: true, signer_key_id: review.signer_key_id, version: review.target_version, update_review: review,
    session_document_migration: 'c'.repeat(64),
  });
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await check();
  fireEvent.click(screen.getByTestId('update-available-' + review.plugin_id));
  const consent = await screen.findByTestId('plugin-update-consent');
  const submit = screen.getByTestId('plugin-confirm-install');
  expect(screen.getAllByRole('checkbox')).toHaveLength(1);
  expect(consent).not.toBeChecked();
  expect(submit).toBeDisabled();
  fireEvent.click(consent);
  fireEvent.click(submit);
  await screen.findByTestId('plugin-task-ptask-1234');
  expect(update).toHaveBeenCalledWith(review.plugin_id, expect.objectContaining({
    approved_review: review, expected_sha256: review.expected_sha256, target_version: review.target_version,
    allow_downgrade: false, accept_risk: false,
  }));
  expect(update.mock.calls[0][1]).not.toHaveProperty('session_document_migration');
});

async function clickAdvancedUpdate() {
  render(<PluginsPanel access={admin} />);
  fireEvent.click(await screen.findByTestId('details-' + reviews[1].plugin_id));
  fireEvent.click(screen.getByText('Advanced'));
  const button = screen.getByRole('button', { name: 'Update' });
  await waitFor(() => expect(button).toBeEnabled());
  await act(async () => { fireEvent.click(button); });
}

it('checks for a market release before Advanced Update and requires approval of a publisher change', async () => {
  const review = reviews[1];
  const inspect = vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
    ...sampleInspection, id: review.plugin_id, installed: true, installed_version: review.current_version,
    trusted: true, signer_key_id: review.signer_key_id, version: review.target_version, update_review: review,
  });
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await clickAdvancedUpdate();
  expect(hostApiClient.checkPluginUpdates).toHaveBeenCalledWith(true);
  const consent = await screen.findByTestId('plugin-update-consent');
  expect(inspect).toHaveBeenCalledWith({ spec: review.plugin_id + '@' + review.target_version });
  expect(update).not.toHaveBeenCalled();
  expect(screen.getByTestId('plugin-confirm-install')).toBeDisabled();
  fireEvent.click(consent);
  fireEvent.click(screen.getByTestId('plugin-confirm-install'));
  await screen.findByTestId('plugin-task-ptask-1234');
  expect(update).toHaveBeenCalledWith(review.plugin_id, expect.objectContaining({ approved_review: review }));
});

it('keeps the original source for Advanced Update only after checking for a market candidate', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockResolvedValueOnce([candidates[0]]);
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await clickAdvancedUpdate();
  await screen.findByTestId('plugin-task-ptask-1234');
  expect(hostApiClient.checkPluginUpdates).toHaveBeenCalledBefore(update);
  expect(update).toHaveBeenCalledWith(reviews[1].plugin_id, undefined);
});

it('does not fall back to a direct update when the market check fails', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockRejectedValueOnce(new Error('Index unavailable'));
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await clickAdvancedUpdate();
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not check this operation');
  expect(screen.queryByText(/Index unavailable/)).toBeNull();
  expect(update).not.toHaveBeenCalled();
});

async function switchTabsAndReviewBatch() {
  fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
  fireEvent.click(screen.getByRole('tab', { name: /Installed/ }));
  const checkUpdates = screen.getByText('Check Updates');
  await waitFor(() => expect(checkUpdates).toBeEnabled());
  fireEvent.click(checkUpdates);
  fireEvent.click(await screen.findByTestId('plugin-update-all'));
  return screen.findByTestId('plugin-batch-update-review');
}

it('discards a late Advanced Update result after switching tabs and starting a batch', async () => {
  let finish!: (rows: PluginUpdateCandidateDto[]) => void;
  vi.mocked(hostApiClient.checkPluginUpdates).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await clickAdvancedUpdate();
  expect(screen.getByText('Check Updates')).toBeDisabled();
  const review = await switchTabsAndReviewBatch();
  await act(async () => finish([]));
  expect(review).toBeVisible();
  expect(update).not.toHaveBeenCalled();
  expect(hostApiClient.applyPluginUpdates).not.toHaveBeenCalled();
});

it('does not submit or replace an active batch when a previous Advanced Update inspection fails late', async () => {
  let reject!: (error: Error) => void;
  const inspect = vi.spyOn(hostApiClient, 'inspectPlugin').mockReturnValueOnce(new Promise((_, fail) => { reject = fail; }));
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
  await clickAdvancedUpdate();
  await waitFor(() => expect(inspect).toHaveBeenCalled());
  const review = await switchTabsAndReviewBatch();
  await act(async () => reject(new Error('Late inspection')));
  expect(review).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(update).not.toHaveBeenCalled();
});

it('leaves the selected tab alone when the original-source request finishes after navigation', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockResolvedValueOnce([]);
  let finish!: (task: typeof sampleOverview.tasks[number]) => void;
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await clickAdvancedUpdate();
  await waitFor(() => expect(update).toHaveBeenCalled());
  fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
  await act(async () => finish(sampleOverview.tasks[0]));
  expect(screen.getByRole('tab', { name: 'Market' })).toHaveAttribute('aria-selected', 'true');
});

it('keeps an unconfirmed update on the submitting tab after leaving it', async () => {
  vi.mocked(hostApiClient.checkPluginUpdates).mockResolvedValueOnce([]);
  let reject!: (error: Error) => void;
  const update = vi.spyOn(hostApiClient, 'updatePlugin').mockReturnValueOnce(new Promise((_, fail) => { reject = fail; }));
  await clickAdvancedUpdate();
  await waitFor(() => expect(update).toHaveBeenCalled());
  fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
  await act(async () => reject(Error('private diagnostics')));
  expect(screen.getByRole('tab', { name: 'Market', selected: true })).toBeVisible();
  expect(screen.queryByText(/Request unconfirmed/)).toBeNull();
  fireEvent.click(screen.getByRole('tab', { name: /Installed/ }));
  expect(await screen.findByText(/Request unconfirmed/)).toBeVisible();
  expect(document.body.textContent).not.toContain('private diagnostics');
  expect(update).toHaveBeenCalledOnce();
});

it('polls queued updates without piling up profile reads on each assembly event', async () => {
  const refresh = vi.fn().mockResolvedValue(undefined);
  const panel = await check(admin, refresh);
  const unchanged = { ...reviews[1], previous_signer_key_id: reviews[1].signer_key_id };
  const task = { ...sampleOverview.tasks[0], id: 'batch-1', kind: 'update', plugin_id: unchanged.plugin_id };
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce([unchanged]);
  vi.mocked(hostApiClient.applyPluginUpdates).mockResolvedValueOnce([{ ...task, status: 'pending', progress: 0 }]);
  const poll = vi.spyOn(hostApiClient, 'listPluginTasks')
    .mockResolvedValueOnce([{ ...task, status: 'running', progress: 47 }])
    .mockResolvedValue([task]);
  const overview = vi.mocked(hostApiClient.getPluginsOverview);
  overview.mockClear().mockResolvedValue({ ...sampleOverview, patchRevision: 7, tasks: [task] });
  fireEvent.click(screen.getByText('Compiled WASM (1)'));
  fireEvent.click(screen.getByText('Update All (1)'));
  const card = await screen.findByTestId('plugin-task-batch-1');
  expect(screen.queryByText(/queued .*update task/i)).toBeNull();
  expect(within(card).getByRole('button', { name: 'Cancel' })).toBeEnabled();
  for (let i = 0; i < 8; i++) {
    panel.rerender(<PluginsPanel access={admin} onAssemblyChanged={refresh} sections={[]} />);
  }
  await within(card).findByText(/47%/, {}, { timeout: 2500 });
  expect(overview).not.toHaveBeenCalled();
  await within(card).findByText(/100%/, {}, { timeout: 2500 });
  expect(screen.getByTestId('plugin-task-batch-1')).toBeVisible();
  expect(poll).toHaveBeenCalledTimes(2);
  expect(refresh).toHaveBeenCalledOnce();
  await waitFor(() => expect(overview).toHaveBeenCalledOnce());
  panel.rerender(<PluginsPanel access={admin} onAssemblyChanged={refresh} sections={[]} />);
  await waitFor(() => expect(overview).toHaveBeenCalledTimes(2));
});

it('opens Tasks directly, refreshes and cancels without waiting for the profile lock', async () => {
  const task = { ...sampleOverview.tasks[0], status: 'running', progress: 35 };
  const cancelled = { ...task, status: 'cancelled', stage: 'cancelled' };
  const overview = vi.mocked(hostApiClient.getPluginsOverview).mockReturnValue(new Promise(() => {}));
  const poll = vi.spyOn(hostApiClient, 'listPluginTasks')
    .mockResolvedValueOnce([task])
    .mockResolvedValueOnce([{ ...task, progress: 50 }])
    .mockResolvedValue([cancelled]);
  const cancel = vi.spyOn(hostApiClient, 'cancelPluginTask').mockResolvedValue(cancelled);
  render(<PluginsPanel access={admin} navigation={{ tab: 'tasks', select: vi.fn() }} />);
  const card = await screen.findByTestId('plugin-task-' + task.id);
  expect(within(card).getByText(/35%/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await within(card).findByText(/50%/);
  expect(overview).not.toHaveBeenCalled();
  fireEvent.click(within(card).getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(within(card).queryByRole('button', { name: 'Cancel' })).toBeNull());
  // The deferred overview resumes in an effect after the terminal task renders.
  await waitFor(() => expect(overview).toHaveBeenCalledOnce());
  expect(cancel).toHaveBeenCalledExactlyOnceWith(task.id);
  expect(poll).toHaveBeenCalledTimes(3);
});

it('discovers an external update when switching to Tasks while the Installed overview is pending', async () => {
  const task = { ...sampleOverview.tasks[0], id: 'external-update' };
  const overview = vi.mocked(hostApiClient.getPluginsOverview);
  let release!: (value: Awaited<ReturnType<typeof hostApiClient.getPluginsOverview>>) => void;
  overview.mockReturnValueOnce(new Promise(resolve => { release = resolve; }))
    .mockResolvedValue({ ...sampleOverview, patchRevision: 8, tasks: [task] });
  const poll = vi.spyOn(hostApiClient, 'listPluginTasks')
    .mockResolvedValueOnce([{ ...task, status: 'running', progress: 41 }])
    .mockResolvedValue([task]);
  const refresh = vi.fn().mockResolvedValue(undefined);
  render(<PluginsPanel access={admin} onAssemblyChanged={refresh} />);
  expect(overview).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole('tab', { name: /Tasks/ }));
  const card = await screen.findByTestId('plugin-task-external-update');
  expect(within(card).getByText(/41%/)).toBeVisible();
  await act(async () => release({ ...sampleOverview, patchRevision: 6, tasks: [] }));
  expect(overview).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await within(card).findByText(/100%/);
  await waitFor(() => expect(overview).toHaveBeenCalledTimes(2));
  expect(poll).toHaveBeenCalledTimes(2);
  expect(refresh).toHaveBeenCalledOnce();
});

it('loads a newly selected tab during a running update and ignores its late overview on return', async () => {
  const task = { ...sampleOverview.tasks[0], status: 'running', progress: 24 };
  vi.spyOn(hostApiClient, 'listPluginTasks').mockResolvedValue([task]);
  const overview = vi.mocked(hostApiClient.getPluginsOverview);
  let release!: (value: Awaited<ReturnType<typeof hostApiClient.getPluginsOverview>>) => void;
  overview.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  const panel = render(<PluginsPanel access={admin} navigation={{ tab: 'tasks', select: vi.fn() }} />);
  await screen.findByText(/24%/);
  panel.rerender(<PluginsPanel access={admin} navigation={{ tab: 'installed', select: vi.fn() }} />);
  expect(overview).toHaveBeenCalledOnce();
  panel.rerender(<PluginsPanel access={admin} navigation={{ tab: 'installed', select: vi.fn() }} sections={[]} />);
  expect(overview).toHaveBeenCalledTimes(2);
  panel.rerender(<PluginsPanel access={admin} navigation={{ tab: 'tasks', select: vi.fn() }} />);
  await act(async () => release({ ...sampleOverview, patchRevision: 6, tasks: [] }));
  expect(screen.getByText(/24%/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled();
  expect(overview).toHaveBeenCalledTimes(2);
});

it('keeps cards in queue display order and refreshes the assembly for a fast batch', async () => {
  const refresh = vi.fn().mockResolvedValue(undefined);
  await check(admin, refresh);
  const done = reviews.map(({ plugin_id }, i) => ({
    ...sampleOverview.tasks[0], id: 'fast-' + i, kind: 'update', plugin_id,
  }));
  const newestFirst = [...done].reverse();
  vi.mocked(hostApiClient.previewPluginUpdates).mockResolvedValueOnce(reviews.map(row => ({
    ...row, previous_signer_key_id: row.signer_key_id, missing_permissions: [],
  })));
  vi.mocked(hostApiClient.applyPluginUpdates).mockResolvedValueOnce(
    done.map(task => ({ ...task, status: 'pending', progress: 0 })));
  vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({
    ...sampleOverview, patchRevision: 8, tasks: newestFirst,
  });
  vi.spyOn(hostApiClient, 'listPluginTasks').mockResolvedValue(newestFirst);
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  const cards = await screen.findAllByTestId(/^plugin-task-fast-/);
  expect(cards.map(card => card.dataset.testid)).toEqual(newestFirst.map(task => 'plugin-task-' + task.id));
  await waitFor(() => expect(refresh).toHaveBeenCalledOnce(), { timeout: 2500 });
  expect(within(cards[0]).getByText(/100%/)).toBeVisible();
});

it('includes signed updates skipped at startup in All and submits their exact reviews', async () => {
  vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({
    ...sampleOverview, patchRevision: 6, plugins: sampleOverview.plugins.slice(1),
  });
  await check();
  expect(screen.getByTestId('plugin-update-all')).toHaveTextContent('Update All (2)');
  expect(screen.getByTestId('unloaded-update-' + candidates[0].plugin_id)).toBeVisible();
  fireEvent.click(screen.getByText('Compiled WASM (1)'));
  expect(screen.getByTestId('plugin-update-all')).toHaveTextContent('Update All (1)');
  expect(screen.queryByTestId('unloaded-update-' + candidates[0].plugin_id)).toBeNull();
  fireEvent.click(screen.getByText('All (1)'));
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  const confirm = await screen.findByTestId('plugin-batch-update-confirm');
  expect(hostApiClient.previewPluginUpdates).toHaveBeenCalledWith(candidates.map(p => p.plugin_id), expect.anything());
  fireEvent.click(confirm);
  expect(hostApiClient.applyPluginUpdates).toHaveBeenCalledExactlyOnceWith({ reviewed_updates: reviews });
  await screen.findByTestId('plugin-task-ptask-1234');
});
