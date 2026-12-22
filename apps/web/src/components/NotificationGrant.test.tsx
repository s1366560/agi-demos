import { act, fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import { PluginBatchUpdateReview } from './PluginUpdateReview';
import { PluginInstallReview } from './PluginInstallReview';
import { sampleInspection, sampleOverview } from './PluginsPanel.fixtures';

const review = (id: string, granted = false): PluginUpdateReviewDto => ({
  plugin_id:id, current_version:'1.0.0', target_version:'1.0.1',
  previous_signer_key_id:'trusted', signer_key_id:'trusted', missing_permissions:[],
  review_token:id.repeat(64), expected_sha256:'a'.repeat(64),
  permissions_optional:['ui:notify'], notification_granted:granted,
});

it('binds optional grant decisions to each inspected package without mutating the preview', () => {
  const reviews = [review('a'),review('b',true)];
  const submit = vi.fn();
  render(<PluginBatchUpdateReview reviews={reviews} canManageGrants onCancel={vi.fn()} onConfirm={submit}/>);
  const [first,second] = screen.getAllByRole('checkbox') as HTMLInputElement[];
  expect(first.checked).toBe(false);
  expect(second.checked).toBe(true);
  fireEvent.click(first);
  fireEvent.click(second);
  fireEvent.click(screen.getByTestId('plugin-batch-update-confirm'));
  expect(submit).toHaveBeenCalledWith([{...reviews[0], allow_notifications:true},{...reviews[1], allow_notifications:false}]);
  expect(reviews[0].allow_notifications).toBeUndefined();
});

it('preselects a retained grant on reinstall without sending a new approval unless changed', async () => {
  const installed = { ...sampleOverview.plugins[0], permissions_optional: ['ui:notify'], permissions_granted: ['ui:notify'] };
  const report = { ...sampleInspection, id: installed.id, version: installed.version,
    installed: true, installed_version: installed.version, permissions_optional: ['ui:notify'],
    signer_key_id: 'trusted', trusted: true };
  const submit = vi.fn().mockResolvedValue(undefined);
  const props = { installedPlugins: [installed], profile: 'desktop', spec: 'demo', canManageGrants: true, onInstall: submit };
  const { rerender } = render(<PluginInstallReview {...props} report={report} />);
  const input = screen.getByTestId('notification-grant');
  expect(input).toBeChecked();
  await act(async () => fireEvent.click(screen.getByTestId('plugin-confirm-install')));
  expect(submit.mock.calls[0][0]).not.toHaveProperty('allow_notifications');
  fireEvent.click(input);
  await act(async () => fireEvent.click(screen.getByTestId('plugin-confirm-install')));
  expect(submit.mock.calls[1][0].allow_notifications).toBe(false);
  rerender(<PluginInstallReview {...props} report={{ ...report, installed: false }} />);
  expect(input).not.toBeChecked();
  rerender(<PluginInstallReview {...props} report={{ ...report, package_sha256: 'b'.repeat(64) }}
    installedPlugins={[{ ...installed, permissions_optional: [] }]} />);
  expect(input).not.toBeChecked();
  rerender(<PluginInstallReview {...props} report={{ ...report,
    update_review: { ...review('a'), notification_granted: false } }} />);
  expect(input).not.toBeChecked();
});
