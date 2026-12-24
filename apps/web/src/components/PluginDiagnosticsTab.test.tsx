import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { PluginDiagnosticsTab } from './PluginDiagnosticsTab';
import { sampleOverview } from './PluginsPanel.fixtures';
import { localeRuntime } from '@/i18n/localeRuntime';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';

const index = {
  id: 'agistack-github', name: 'AGI Stack GitHub Market',
  url: 'https://s1366560.github.io/agi-stack/index.json', enabled: true,
  priority: 0, kind: 'dsh_v1', public_key: 'test-only',
};
const blocked = 'SSRF_DENIED: synthetic DNS answer blocked (benchmarking address 198.18.0.0/15)';
const diagnostics: PluginDiagnosticsDto = {
  profile: 'desktop', platform: 'macos', profile_dir: '/tmp/desktop', profile_dir_writable: true,
  wasm_ptc_ready: false, active_fibers_count: 2, active_capabilities_count: 3, installed_packages_count: 1,
  enabled_indexes_count: 1, host_api_version: '0.2.0', pending_restarts: [],
  index_checks: [{ ...index, ok: false, message: blocked }],
};
const log = {
  level: 'info', category: 'install', timestamp_ms: 1, plugin_id: 'demo.tool', task_id: null,
  message: "Installed & hot-mounted 'demo.tool' v1.0.0", details: { version: '1.0.0' },
};
const props = {
  diagnostics, indexes: [index], publishers: [], exemptions: [], logs: [log],
  onSaveIndexes: vi.fn(), onRefreshIndexes: vi.fn(), onAddPublisher: vi.fn(), onRemovePublisher: vi.fn(),
  onRevokeExemption: vi.fn(), onClearLogs: vi.fn(),
};

afterEach(() => {
  cleanup();
  localeRuntime.setLocale('en');
  vi.clearAllMocks();
});

it('separates a registered plugin from its process state and translates only safe diagnostics', () => {
  const plugin = { ...sampleOverview.plugins[1], id: 'vendor.audit', name: 'Audit', state: 'active' };
  const { rerender } = render(<PluginDiagnosticsTab {...props} plugins={[plugin]} />);
  expect(screen.queryByTestId('plugin-process-diagnostics')).toBeNull();
  const execution = { state: 'dormant', start_count: 0, last_start_reason: null, last_start_ms: null, last_error: null };
  rerender(<PluginDiagnosticsTab {...props} plugins={[{ ...plugin, execution }]} />);
  const card = screen.getByTestId('plugin-process-diagnostics');
  expect(card).toHaveTextContent('Audit');
  expect(card).toHaveTextContent('vendor.audit');
  expect(card).toHaveTextContent('Dormant');
  expect(card).toHaveTextContent('Start attempts 0');
  expect(card).not.toHaveTextContent('Last start');

  rerender(<PluginDiagnosticsTab {...props} plugins={[{ ...plugin, execution: {
    state: 'running', start_count: 2, last_start_reason: 'restart', last_start_ms: 0, last_error: 'worker_exited',
  } }]} />);
  expect(card).toHaveTextContent('Running');
  expect(card).toHaveTextContent('Last start took 0 ms');
  expect(card).toHaveTextContent('Restart');
  expect(card).toHaveTextContent('Process exited');
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(card).toHaveTextContent('运行中');
  expect(card).toHaveTextContent('已尝试启动 2 次');
  expect(card).toHaveTextContent('上次启动耗时 0 毫秒');
  expect(card).toHaveTextContent('重新启动');
  expect(card).toHaveTextContent('进程已退出');

  rerender(<PluginDiagnosticsTab {...props} plugins={[{ ...plugin, execution: {
    state: 'failed', start_count: 3, last_start_reason: 'untrusted reason', last_start_ms: 52, last_error: 'private stderr',
  } }]} />);
  expect(card).toHaveTextContent('运行失败');
  expect(card).toHaveTextContent('进程错误');
  expect(card).not.toHaveTextContent(/untrusted|private/);
});

it('switches the diagnostics UI in place without translating custom data or changing request values', async () => {
  render(<PluginDiagnosticsTab {...props} indexes={[index, { ...index, id: 'custom', name: 'Research' }]} />);
  fireEvent.change(screen.getByPlaceholderText('Index name'), { target: { value: 'My Index' } });
  act(() => localeRuntime.setLocale('zh-CN'));
  const card = within(screen.getByTestId('plugin-diagnostics-card'));
  expect(card.getByText('插件运行时诊断')).toBeVisible();
  expect(card.getByText(/桌面/)).toBeVisible();
  expect(card.getByText(/不可用/)).toBeVisible();
  expect(card.getByText(/配置目录.*\/tmp\/desktop/)).toBeVisible();
  expect(screen.getByText('AGI Stack GitHub 插件市场')).toBeVisible();
  expect(screen.getByText('Research')).toBeVisible();
  expect(screen.getByTitle(blocked)).toHaveTextContent(/已拦截.*198\.18\.0\.0\/15.*DNS/);
  expect(screen.getByPlaceholderText('索引名称')).toHaveValue('My Index');
  expect(screen.getByRole('button', { name: '全部刷新' })).toBeVisible();
  expect(screen.getByRole('button', { name: '信任发布者' })).toBeVisible();
  expect(screen.getByLabelText('发布者标签')).toBeVisible();
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '移除索引 Research' })); });
  expect(props.onSaveIndexes).toHaveBeenCalledWith([index]);
  act(() => localeRuntime.setLocale('en'));
  expect(screen.getByText('Plugin Runtime Diagnostics')).toBeVisible();
  expect(screen.getByPlaceholderText('Index name')).toHaveValue('My Index');
  expect(screen.getByText(blocked)).toBeVisible();
});

it('localizes host-managed local index health without exposing its URL or editing controls', () => {
  const local = {
    id: 'agistack-local', name: 'Development', kind: 'local_dir',
    url: 'local://hidden', enabled: true, priority: 0,
  };
  const renderLocal = (ok: boolean) => (
    <PluginDiagnosticsTab {...props} indexes={[local]} diagnostics={{
      ...diagnostics,
      index_checks: [{ ...local, ok, message: ok ? 'local market directory ready' : 'local market directory unavailable' }],
    }} />
  );
  const { rerender } = render(renderLocal(true));
  expect(screen.getByText('Managed by the host')).toBeVisible();
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByText('本地开发')).toBeVisible();
  expect(screen.getByText('由宿主管理')).toBeVisible();
  expect(screen.getByTitle('本地市场目录已就绪')).toHaveTextContent('正常');
  rerender(renderLocal(false));
  expect(screen.getByTitle('local market directory unavailable')).toHaveTextContent('本地市场目录不可用');
  expect(screen.queryByText(local.url)).toBeNull();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.queryByRole('button', { name: /移除索引/ })).toBeNull();
});

it('keeps Chinese index names distinct when creating their identifiers', async () => {
  localeRuntime.setLocale('zh-CN');
  render(<PluginDiagnosticsTab {...props} />);
  fireEvent.change(screen.getByLabelText('索引名称'), { target: { value: '团队 市场' } });
  fireEvent.change(screen.getByLabelText('索引地址'), { target: { value: 'https://example.com/index.json' } });
  await act(async () => {
    fireEvent.click(screen.getByRole('button', { name: '添加索引' }));
  });
  expect(props.onSaveIndexes).toHaveBeenCalledWith([
    index, expect.objectContaining({ name: '团队 市场', id: '团队-市场' }),
  ]);
});

it('localizes host audit records and preserves the original log and unrecognized messages', () => {
  localeRuntime.setLocale('zh-CN');
  render(<PluginDiagnosticsTab {...props} logs={[
    log,
    { ...log, message: 'Third-party log: keep original' },
    { ...log, category: 'lifecycle', message: "Disabled plugin 'demo.tool' (cascade=false)", details: { enabled: false } },
  ]} />);
  expect(screen.getByText(/已安装并.*demo.tool.*1.0.0/)).toBeVisible();
  expect(screen.getByText(/已停用.*demo.tool.*未级联/)).toBeVisible();
  expect(screen.getByText(/Third-party log: keep original/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '查看原文' }));
  expect(screen.getByText(/\[INFO\]\[install\].*Installed & hot-mounted/)).toBeVisible();
  expect(props.onClearLogs).not.toHaveBeenCalled();
});

it('drops legacy URL user information and query strings from diagnostic details and titles', () => {
  const url = 'https://private@example.org/index.json?private=data';
  render(<PluginDiagnosticsTab {...props} indexes={[{ ...index, url }]} diagnostics={{
    ...diagnostics, index_checks: [{ ...index, ok: false, message: 'unreachable: ' + url }],
  }} />);
  expect(document.body.innerHTML).not.toContain('private');
  expect(screen.getByText(/unreachable: https:\/\/example.org/)).toBeVisible();
});
