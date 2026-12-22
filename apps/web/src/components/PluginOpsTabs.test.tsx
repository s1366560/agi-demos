import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { PluginCustomInstallTab, PluginTasksTab } from './PluginOpsTabs';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import { localeRuntime } from '@/i18n/localeRuntime';

afterEach(() => {
  act(() => localeRuntime.setLocale('en'));
});

it('shows the restart state on the task without a second top banner or local package path', () => {
  const task: PluginTaskDto = {
    id: 'ptask-1', kind: 'install', plugin_id: '/private/archive.agipkg', spec: '/private/archive.agipkg',
    status: 'done', progress: 100, stage: 'done', lines: [], error: null,
    needs_restart: true, needs_reload: true, created_at_ms: 0, started_at_ms: 1, finished_at_ms: 2,
  };
  const pending = {
    plugin_id: task.plugin_id, reason: '/private/patch', recorded_at_ms: 2, needs_restart: true, needs_reload: true,
  };
  render(<PluginTasksTab tasks={[task]} pendingRestarts={[pending]} onCancelTask={vi.fn()} />);
  expect(screen.queryByTestId('pending-restarts-banner')).toBeNull();
  expect(screen.getByTestId('plugin-task-ptask-1')).toHaveTextContent(/restart required/i);
  expect(document.body).not.toHaveTextContent('private');
});

it('keeps the custom install draft and submits the original spec after switching language', async () => {
  const inspect = vi.fn().mockResolvedValue(null);
  render(<PluginCustomInstallTab onInspect={inspect} onInstall={vi.fn()} />);
  const path = '/tmp/示例/plugin.agipkg';
  fireEvent.change(screen.getByLabelText('Custom plugin spec or local path'), { target: { value: path } });
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByLabelText('插件标识或本地路径')).toHaveValue(path);
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '安装前检查' })); });
  expect(inspect).toHaveBeenCalledExactlyOnceWith(path);
});

it('translates task progress and known stages while preserving identifiers, logs and unknown stages', () => {
  const task: PluginTaskDto = {
    id: 'ptask-1', kind: 'update', plugin_id: 'example.plugin', spec: 'example.plugin@2',
    status: 'running', progress: 85, stage: 'mounting', lines: ['Original message'], error: null,
    needs_restart: false, needs_reload: false, created_at_ms: 0, started_at_ms: 1, finished_at_ms: null,
  };
  const cancel = vi.fn();
  const ui = (next: PluginTaskDto) => (
    <PluginTasksTab tasks={[next]} pendingRestarts={[]} onCancelTask={cancel} />
  );
  const view = render(ui(task));
  expect(screen.getByText('running (85%)')).toBeVisible();
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByText('更新 · example.plugin')).toBeVisible();
  expect(screen.getByText('运行中（85%）')).toBeVisible();
  expect(screen.getByText('当前阶段：挂载插件')).toBeVisible();
  expect(screen.getByText('Original message')).toBeVisible();
  view.rerender(ui({ ...task, stage: 'new-stage' }));
  expect(screen.getByText('当前阶段：new-stage')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '取消' }));
  expect(cancel).toHaveBeenCalledExactlyOnceWith(task.id);
  view.rerender(ui({ ...task, stage: 'cancelled', status: 'cancelled' }));
  expect(screen.getByText('已取消（85%）')).toBeVisible();
  expect(screen.queryByText(/已生效/)).toBeNull();
  expect(screen.queryByRole('button', { name: '取消' })).toBeNull();
  view.rerender(ui({ ...task, stage: 'done', status: 'done', progress: 100 }));
  expect(screen.queryByText(/已生效|界面插槽已刷新/)).toBeNull();
  view.rerender(ui({ ...task, stage: 'done', status: 'done', progress: 100, needs_reload: true }));
  expect(screen.getByText(/已请求刷新界面/)).toBeVisible();
});

it('explains network failures in plugin tasks and removes signed URL data', () => {
  const task: PluginTaskDto = {
    id: 'ptask-dns', kind: 'install', plugin_id: 'example.plugin', spec: 'example.plugin@2',
    status: 'failed', progress: 12, stage: 'download',
    lines: ['download: MARKET_DNS_FAILED: release-assets.githubusercontent.com (private details)'],
    error: 'fetch https://example.org/file?private=data: MARKET_NETWORK_DENIED: example.org',
    needs_restart: false, needs_reload: false, created_at_ms: 0, started_at_ms: 1, finished_at_ms: 9,
  };
  render(<PluginTasksTab tasks={[task]} pendingRestarts={[]} onCancelTask={vi.fn()} />);
  const notice = screen.getByTestId('plugin-task-ptask-dns');
  expect(notice).toHaveTextContent(/Network policy blocked.*example.org/);
  expect(notice).toHaveTextContent(/DNS settings.*release-assets.githubusercontent.com/);
  expect(notice).not.toHaveTextContent('private');
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(notice).toHaveTextContent('网络策略已阻止插件市场访问');
  expect(notice).toHaveTextContent('插件市场域名解析失败');
});
