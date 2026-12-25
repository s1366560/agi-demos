// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { HostAppShell } from '@/host/HostAppShell';
import { HostEventRouteInspector } from '@/host/HostEventRouteInspector';
import { HostSecurityAdminPanel } from '@/host/HostSecurityAdminPanel';
import { GeneralSettingsPane } from '@/host/settings/GeneralSettingsPane';
import { SettingsModal } from '@/host/SettingsModal';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

const principal: PrincipalDto = {
  user_id: 'usr-admin',
  email: 'admin@agistack.local',
  tenant_id: 'default',
  role: 'owner',
  permissions: ['*'],
  auth_method: 'local',
};

const sampleAssembly: UiAssemblyDto = {
  active_plugins: ['agistack.mcp', 'demo.custom'],
  views: [
    {
      plugin_id: 'agistack.mcp',
      plugin_name: 'MCP Client Manager',
      full_view_id: 'agistack.mcp:mcp',
      view: {
        id: 'mcp',
        title: 'MCP Servers',
        description: 'Connect MCP servers',
        icon: 'plug',
        nav_group: 'extensions',
        order: 10,
        chrome: 'standard',
        renderer: 'declarative',
        entry: null,
        declarative_spec: { title: 'MCP' },
      },
      asset_url: null,
      module_url: null,
    },
    {
      plugin_id: 'demo.custom',
      plugin_name: 'Custom Studio',
      full_view_id: 'demo.custom:home',
      view: {
        id: 'home',
        title: 'Custom Studio',
        description: 'Third-party plugin view',
        icon: 'box',
        nav_group: 'workspace',
        order: 20,
        chrome: 'standard',
        renderer: 'declarative',
        entry: null,
        declarative_spec: { title: 'Custom' },
      },
      asset_url: null,
      module_url: null,
    },
  ],
  slots: [],
  commands: [],
  settings_sections: [
    {
      plugin_id: 'agistack.cloud-edge',
      plugin_name: 'Cloud-Edge Fusion & Device Hub',
      description: '',
      scope: 'tenant',
      category: 'section:agistack.cloud-edge',
      placement: 'settings',
      schema: null,
      ui_schema: {},
      secret_fields: [],
      value: {},
      settings_view: null,
      settings_asset_url: null,
    },
  ],
  host_access: {
    can_inspect_plugins: true,
    can_manage_plugins: true,
    can_manage_grants: true,
    can_inspect_routes: true,
    can_inspect_events: true,
    can_publish_events: true,
    can_admin_tenants: true,
    can_create_tenants: true,
    can_manage_users: true,
    can_manage_network_policy: true,
  },
};

function stubBootstrap(assembly: UiAssemblyDto = sampleAssembly) {
  vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
    status: 'ok',
    profile: 'local',
    version: '0.3.1',
    active_capabilities: [],
    active_plugins: assembly.active_plugins,
  });
  vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue(principal);
  vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(assembly);
}

describe('Host UX-04 / UX-05 / UX-07: narrow drawer, zh-CN localization, and ARIA landmarks', () => {
  const origInnerWidth = window.innerWidth;

  beforeEach(() => {
    localeRuntime.setLocale('en');
  });

  afterEach(() => {
    cleanup();
    localeRuntime.setLocale('en');
    Object.defineProperty(window, 'innerWidth', { value: origInnerWidth, configurable: true });
    vi.restoreAllMocks();
  });

  it('starts with sidebar closed on narrow viewports, closes on view selection, and dismisses on Escape (UX-04)', async () => {
    stubBootstrap();
    Object.defineProperty(window, 'innerWidth', { value: 390, configurable: true });

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    const openBtn = await screen.findByRole('button', { name: 'Open sidebar' });
    expect(screen.queryByTestId('host-sidebar')).toBeNull();
    expect(screen.queryByTestId('sidebar-drawer-backdrop')).toBeNull();

    // Open overlay drawer and verify focus moves inside while main becomes inert
    openBtn.focus();
    fireEvent.click(openBtn);
    const drawer = await screen.findByTestId('host-sidebar');
    expect(drawer).toHaveAttribute('role', 'dialog');
    expect(drawer).toHaveAttribute('aria-modal', 'true');
    expect(screen.getByTestId('sidebar-drawer-backdrop')).toBeInTheDocument();
    expect(screen.getByRole('main')).toHaveAttribute('inert');
    await waitFor(() => {
      expect(drawer.contains(document.activeElement)).toBe(true);
    });

    // Shift+Tab from first control wraps to last focusable control inside the drawer
    const firstBtn = screen.getByRole('button', { name: 'Collapse sidebar' });
    const lastBtn = screen.getByTestId('nav-host:settings');
    firstBtn.focus();
    fireEvent.keyDown(drawer, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(lastBtn);
    fireEvent.keyDown(drawer, { key: 'Tab' });
    expect(document.activeElement).toBe(firstBtn);

    // Selecting a navigation view auto-closes the drawer
    fireEvent.click(screen.getByTestId('nav-view-demo.custom:home'));
    await waitFor(() => {
      expect(screen.queryByTestId('host-sidebar')).toBeNull();
      expect(screen.queryByTestId('sidebar-drawer-backdrop')).toBeNull();
      expect(screen.getByRole('main')).not.toHaveAttribute('inert');
    });

    // Reopen and dismiss via Escape; verify focus restores to trigger button
    const triggerBtn = screen.getByRole('button', { name: 'Open sidebar' });
    triggerBtn.focus();
    fireEvent.click(triggerBtn);
    await screen.findByTestId('host-sidebar');
    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => {
      expect(screen.queryByTestId('host-sidebar')).toBeNull();
      expect(screen.queryByTestId('sidebar-drawer-backdrop')).toBeNull();
      expect(document.activeElement).toBe(triggerBtn);
    });
  });

  it('renders semantic landmarks, localized official labels, and preserves third-party names in zh-CN (UX-05 & UX-07)', async () => {
    stubBootstrap();
    localeRuntime.setLocale('zh-CN');
    Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    const main = await screen.findByRole('main', { name: '主工作区' });
    expect(main).toHaveAttribute('id', 'main-content');
    expect(screen.getByRole('complementary', { name: '主导航栏' })).toBeInTheDocument();
    expect(screen.getByRole('navigation', { name: '已装配插件视图' })).toBeInTheDocument();

    const heading = screen.getByRole('heading', { level: 1 });
    expect(heading).toHaveTextContent('MCP 服务');
    expect(screen.getByTestId('nav-view-agistack.mcp:mcp')).toHaveTextContent('MCP 服务');
    expect(screen.getByTestId('nav-view-demo.custom:home')).toHaveTextContent('Custom Studio');
  });

  it('localizes SettingsModal sections, GeneralSettingsPane steppers, Security Admin, and Event Inspector in zh-CN', async () => {
    localeRuntime.setLocale('zh-CN');
    vi.spyOn(hostApiClient, 'listTenants').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listUsers').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listApiKeys').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listPermissionCatalog').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listSecurityAudit').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listRegisteredRoutes').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listEventCatalog').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listEventAudit').mockResolvedValue([]);

    const { unmount } = render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <SettingsModal
          open
          sections={sampleAssembly.settings_sections}
          access={sampleAssembly.host_access}
          principal={principal}
          makeSdk={vi.fn()}
          onClose={vi.fn()}
          onNavigateView={vi.fn()}
          onNotify={vi.fn()}
          onRefreshAssembly={vi.fn().mockResolvedValue(undefined)}
        />
      </SlotRegistryProvider>,
    );
    expect(screen.getByTestId('settings-cat-section:agistack.cloud-edge')).toHaveTextContent(
      '云边融合与设备中心',
    );
    unmount();

    const general = render(<GeneralSettingsPane />);
    expect(screen.getByRole('button', { name: '减小正文字号' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '增大正文字号' })).toBeInTheDocument();
    general.unmount();

    const security = render(
      <HostSecurityAdminPanel principal={principal} access={sampleAssembly.host_access!} />,
    );
    expect(await screen.findByText('宿主安全、租户与权限')).toBeInTheDocument();
    expect(screen.getByText('租户（0）')).toBeInTheDocument();
    expect(screen.getByLabelText('成员用户 ID')).toBeInTheDocument();
    security.unmount();

    render(<HostEventRouteInspector access={sampleAssembly.host_access!} />);
    expect(await screen.findByText('宿主事件总线与动态路由注册表')).toBeInTheDocument();
    expect(screen.getByText('插件路由（0）')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '发布事件' })).toBeInTheDocument();
  });
});
