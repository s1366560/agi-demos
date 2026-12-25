// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { MarketPluginIcon, isSafeIconUrl } from './MarketPluginIcon';
import { PluginMarketTab } from './PluginMarketTab';

const officialItem: MarketPluginSummaryDto = {
  id: 'agistack.llm-router',
  name: 'LLM Providers & Models.dev Catalog',
  version: '0.3.2',
  description: 'Configure any models.dev provider with just an API key, plus Ollama, custom gateways, and Agent-First AutoBroker.',
  locales: {},
  author: 'AGI Stack',
  category: 'models',
  kind: 'wasm_module',
  keywords: ['llm', 'models'],
  index_id: 'agistack-github',
  engine_range: '^0.3.0',
  platforms: ['*'],
  stars: 42,
  forks: 4,
  homepage: null,
  repository: null,
  icon_url: null,
  updated_at: '2026-12-24T00:00:00Z',
  versions: [],
  install_spec: 'agistack.llm-router@0.3.2',
  installed: false,
  installed_version: null,
  update_available: false,
  compatibility: null,
};

const inspectReport: PluginInspectDto = {
  ...officialItem,
  package_sha256: 'b'.repeat(64),
  signer_key_id: '59bd41e38fbcfd96a988853575e5a3e8',
  trusted: true,
  requires_publisher_trust: false,
  provides: [],
  dependencies: [],
  permissions_required: [],
  declared_permissions: [],
  declared_tools: ['list_models'],
  declared_routes: [],
  declared_ui_views: [],
  declared_ui_slots: [],
  has_skills: false,
  has_workflows: false,
  has_rules: false,
  has_ui_assets: true,
  entries_valid: true,
  entry_error: null,
  compatibility: {
    state: 'compatible',
    host_api_version: '0.3.0',
    required_engine: '^0.3.0',
    current_platform: 'linux-x86_64',
    reason: null,
  },
  added_permissions: [],
  removed_permissions: [],
  readme_markdown: '# LLM Router\n\n' + 'Line detail\n'.repeat(40),
  config_schema: null,
};

afterEach(() => {
  cleanup();
  localeRuntime.setLocale('en');
  vi.restoreAllMocks();
});

describe('PluginMarket UX: detail visibility, icons, and official catalog localization', () => {
  it('validates safe icon URLs and falls back cleanly on missing or failed images', () => {
    expect(isSafeIconUrl('https://cdn.example/icon.png', false)).toBe(true);
    expect(isSafeIconUrl('https://cdn.example/icon.png', true)).toBe(false);
    expect(isSafeIconUrl('http://insecure.example/icon.png', false)).toBe(false);
    expect(isSafeIconUrl('javascript:alert(1)', false)).toBe(false);
    expect(isSafeIconUrl('data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=', true)).toBe(true);

    const { container, rerender } = render(
      <MarketPluginIcon iconUrl={null} category="models" kind="wasm_module" local={false} />,
    );
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByTestId('market-plugin-icon-fallback')).toBeInTheDocument();

    rerender(
      <MarketPluginIcon
        iconUrl="https://cdn.example/broken-icon.png"
        category="models"
        kind="wasm_module"
        local={false}
      />,
    );
    const img = container.querySelector('img')!;
    expect(img).not.toBeNull();
    fireEvent.error(img);
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByTestId('market-plugin-icon-fallback')).toBeInTheDocument();
  });

  it('auto-scrolls, focuses, renders semantic detail card with readable README, and closes on Escape', async () => {
    const scrollIntoView = vi.fn();
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      value: scrollIntoView,
      configurable: true,
    });
    const onInspect = vi.fn().mockResolvedValue(inspectReport);

    render(
      <PluginMarketTab
        market={{
          items: [officialItem],
          categories: ['models'],
          total: 1,
          page: 1,
          page_size: 24,
          warnings: [],
        }}
        packs={[]}
        query=""
        category="all"
        sort="relevance"
        loading={false}
        onQueryChange={vi.fn()}
        onCategoryChange={vi.fn()}
        onSortChange={vi.fn()}
        onSearch={vi.fn()}
        onInspect={onInspect}
        onInstall={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );

    const card = screen.getByTestId('market-card-agistack.llm-router');
    expect(within(card).getByTestId('market-plugin-icon-fallback')).toBeInTheDocument();

    fireEvent.click(within(card).getByRole('button', { name: /Details/i }));

    const detail = await screen.findByTestId('plugin-detail-card');
    expect(detail.tagName).toBe('SECTION');
    expect(detail).toHaveAttribute('aria-labelledby', 'plugin-detail-heading');
    expect(within(detail).getByRole('heading', { level: 3 })).toHaveTextContent(
      'LLM Providers & Models.dev Catalog',
    );
    expect(within(detail).getByTestId('market-plugin-icon-fallback')).toBeInTheDocument();
    expect(detail.querySelector('pre.plugin-detail-readme')).not.toBeNull();
    await waitFor(() => {
      expect(scrollIntoView).toHaveBeenCalledWith({ behavior: 'smooth', block: 'nearest' });
      expect(document.activeElement).toBe(detail);
    });

    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => {
      expect(screen.queryByTestId('plugin-detail-card')).toBeNull();
    });
  });

  it('localizes official first-party plugins in zh-CN while keeping custom metadata intact', () => {
    localeRuntime.setLocale('zh-CN');
    const customItem: MarketPluginSummaryDto = {
      ...officialItem,
      id: 'agistack.mcp',
      name: 'MCP Client Manager',
      description: 'Custom updated MCP description',
      category: 'integrations',
    };

    render(
      <PluginMarketTab
        market={{
          items: [officialItem, customItem],
          categories: ['models', 'integrations'],
          total: 2,
          page: 1,
          page_size: 24,
          warnings: [],
        }}
        packs={[]}
        query=""
        category="all"
        sort="relevance"
        loading={false}
        onQueryChange={vi.fn()}
        onCategoryChange={vi.fn()}
        onSortChange={vi.fn()}
        onSearch={vi.fn()}
        onInspect={vi.fn()}
        onInstall={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );

    const llmCard = screen.getByTestId('market-card-agistack.llm-router');
    expect(llmCard).toHaveTextContent('模型供应商与目录');
    expect(llmCard).toHaveTextContent('Agent-First 自动路由');

    const mcpCard = screen.getByTestId('market-card-agistack.mcp');
    expect(mcpCard).toHaveTextContent('MCP 客户端管理');
    expect(mcpCard).toHaveTextContent('Custom updated MCP description');
  });
});
