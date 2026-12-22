import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { PluginMarketTab } from './PluginMarketTab';

const item: MarketPluginSummaryDto = {
  id: 'demo.plugin', name: 'Demo tool', version: '1.0.0', description: 'Default description',
  locales: { 'zh-CN': { title: '示例工具', description: 12 } },
  author: 'Demo', category: 'developer-tools', kind: 'wasm_js', keywords: [], index_id: 'external',
  engine_range: null, platforms: [], stars: 1, forks: 0, homepage: null, repository: null,
  icon_url: null, updated_at: null, versions: [], install_spec: 'demo.plugin@1.0.0',
  installed: false, installed_version: null, update_available: false, compatibility: null,
};

const report: PluginInspectDto = {
  ...item, package_sha256: 'a'.repeat(64), signer_key_id: null, trusted: false,
  requires_publisher_trust: true, provides: [], dependencies: [], permissions_required: [],
  declared_permissions: [], declared_tools: [], declared_routes: [], declared_ui_views: [],
  declared_ui_slots: [], has_skills: false, has_workflows: false, has_rules: false,
  has_ui_assets: false, entries_valid: true, entry_error: null,
  compatibility: {
    state: 'compatible', host_api_version: '1.0.0', required_engine: null,
    current_platform: 'macos', reason: null,
  },
  added_permissions: [], removed_permissions: [], readme_markdown: null, config_schema: null,
};

afterEach(() => {
  cleanup();
  localeRuntime.setLocale('en');
});

it('localizes official online entries without replacing custom descriptions or source metadata', () => {
  localeRuntime.setLocale('zh-CN');
  const online = {
    ...item, id: 'agistack-plugin-release-pack', name: 'Release Engineering Pack', locales: {},
    description: 'Declarative bundle shipping release-audit Skill, Conventional Commit Rule, and release-check Workflow.',
    index_id: 'agistack-github', category: 'automation',
  };
  const pack = {
    id: 'developer-workstation', name: 'Developer Workstation', category: 'developer-tools',
    description: 'Workspace sidebar, multi-folder workspace, Git diff review, plan mode, LSP intelligence, MCP client, and QuickJS PTC.',
    installed_count: 0, total_count: 7, plugin_ids: [],
  };
  const show = (entry: MarketPluginSummaryDto) => (
    <PluginMarketTab
      market={{ items: [entry], categories: [entry.category, 'extensions'], total: 1, page: 1, page_size: 24, warnings: [] }}
      packs={[pack]} query="" category="all" sort="relevance" loading={false}
      onQueryChange={vi.fn()} onCategoryChange={vi.fn()} onSortChange={vi.fn()}
      onSearch={vi.fn()} onPlanInstall={vi.fn()} onBatchInstall={vi.fn()}
      onInspect={vi.fn()} onInstall={vi.fn()} onUpdate={vi.fn()}
    />
  );
  const { rerender } = render(show(online));
  expect(screen.getByTestId('market-pack-developer-workstation')).toHaveTextContent('工作区侧栏');
  const card = screen.getByTestId('market-card-agistack-plugin-release-pack');
  expect(card).toHaveTextContent('发布工程套件');
  expect(card).toHaveTextContent('提交规范');
  expect(screen.getByRole('option', { name: '自动化' })).toHaveValue('automation');
  expect(screen.getByRole('option', { name: '扩展' })).toHaveValue('extensions');
  rerender(show({ ...online, description: 'Updated metadata' }));
  expect(card).toHaveTextContent('Updated metadata');
  rerender(show({ ...online, index_id: 'external' }));
  expect(card).toHaveTextContent(online.description);
  expect(card).toHaveTextContent(online.name);
});

it('translates catalog and approval controls live while preserving metadata, specs and consent', async () => {
  const onInspect = vi.fn().mockResolvedValue(report);
  const onInstall = vi.fn().mockResolvedValue(undefined);
  const onCategoryChange = vi.fn();
  const warning = "index 'demo' unavailable: fetch https://example.org/index.json: SSRF_DENIED: synthetic DNS answer blocked (benchmarking address 198.18.0.0/15)";
  const pack = {
    id: 'core-agent', name: 'Core Agent Essentials', description: 'Custom description',
    category: 'runtime', installed_count: 0, total_count: 1, plugin_ids: ['demo.plugin'],
  };
  render(
    <PluginMarketTab
      market={{ items: [item], categories: [item.category], total: 1, page: 1, page_size: 24, warnings: [warning] }}
      packs={[pack, { ...pack, id: 'custom' }]}
      query="" category="all" sort="relevance" loading={false} profile="desktop"
      onQueryChange={vi.fn()} onCategoryChange={onCategoryChange} onSortChange={vi.fn()}
      onSearch={vi.fn()} onPlanInstall={vi.fn()} onBatchInstall={vi.fn()}
      onInspect={onInspect} onInstall={onInstall} onUpdate={vi.fn()}
    />,
  );
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByTitle(warning)).toHaveTextContent(/索引.*demo.*不可用.*已拦截.*DNS/);
  expect(screen.getByTestId('market-pack-core-agent')).toHaveTextContent('智能体基础套件');
  expect(screen.getByTestId('market-pack-core-agent')).toHaveTextContent(pack.description);
  expect(screen.getByTestId('market-pack-custom')).toHaveTextContent(pack.name);
  const card = screen.getByTestId('market-card-demo.plugin');
  expect(card).toHaveTextContent('示例工具');
  expect(card).toHaveTextContent(item.description);
  expect(card).toHaveTextContent('开发工具');
  const select = screen.getByLabelText('按分类筛选');
  expect(within(select).getByRole('option', { name: '开发工具' })).toHaveValue(item.category);
  fireEvent.change(select, { target: { value: item.category } });
  expect(onCategoryChange).toHaveBeenCalledWith(item.category);
  fireEvent.click(within(card).getByRole('button', { name: '安装' }));
  expect(onInspect).toHaveBeenCalledWith(item.install_spec);
  const review = within(await screen.findByTestId('plugin-install-review-card'));
  expect(review.getByText('未签名的插件包')).toBeVisible();
  expect(review.getByRole('button', { name: '接受风险并安装' })).toBeDisabled();
  fireEvent.click(review.getByRole('checkbox'));
  act(() => localeRuntime.setLocale('en'));
  expect(screen.getByTitle(warning)).toHaveTextContent(warning);
  expect(card).toHaveTextContent(item.name);
  expect(review.getByRole('checkbox')).toBeChecked();
  await act(async () => {
    fireEvent.click(review.getByRole('button', { name: 'Accept Risk & Install' }));
  });
  expect(onInstall).toHaveBeenCalledWith(expect.objectContaining({
    spec: item.install_spec, accept_risk: true, expected_sha256: report.package_sha256,
  }));
});

it('localizes scoped network failures without exposing raw URLs in warnings or hover text', () => {
  const warning = "index 'demo' unavailable: fetch https://example.org/index.json?private=sample: MARKET_SYNTHETIC_DNS_DENIED: example.org";
  render(
    <PluginMarketTab
      market={{ items: [], categories: [], total: 0, page: 1, page_size: 24, warnings: [warning] }}
      packs={[]} query="" category="all" sort="relevance" loading={false}
      onQueryChange={vi.fn()} onCategoryChange={vi.fn()} onSortChange={vi.fn()}
      onSearch={vi.fn()} onPlanInstall={vi.fn()} onBatchInstall={vi.fn()}
      onInspect={vi.fn()} onInstall={vi.fn()} onUpdate={vi.fn()}
    />,
  );
  expect(screen.getByText(/Fake-IP.*example.org/)).toBeVisible();
  expect(document.body.innerHTML).not.toContain('private=sample');
  act(() => localeRuntime.setLocale('zh-CN'));
  expect(screen.getByText(/网络安全.*example.org/)).toBeVisible();
});
