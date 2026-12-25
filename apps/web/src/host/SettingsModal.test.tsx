import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SettingsModal } from '@/host/SettingsModal';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';
import { themeRuntime } from '@/theme/themeRuntime';

import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

const sampleSections: UiAssemblySettingsSectionDto[] = [
  {
    plugin_id: 'agistack.llm-router',
    plugin_name: 'LLM Router',
    description: 'Model routing configuration',
    scope: 'tenant',
    category: 'models',
    schema: {
      type: 'object',
      properties: {
        model: { type: 'string', title: 'Model', default: 'gpt-4o' },
        streaming: { type: 'boolean', title: 'Streaming', default: true },
      },
    },
    ui_schema: {},
    secret_fields: [],
    settings_view: null,
    settings_asset_url: null,
    value: { model: 'deepseek-reasoner', streaming: true },
  },
];

describe('SettingsModal', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    themeRuntime.resetDefaults();
    localeRuntime.setLocale('en');
    localStorage.clear();
  });

  it('pins a category selection across catalog reorder and never substitutes a missing instance', async () => {
    const [first, second] = ['first', 'second'].map(plugin_id => ({ ...sampleSections[0], plugin_id }));
    const read = vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockImplementation(async plugin_id =>
      ({ plugin_id, config: { model: plugin_id }, revision: 2, patchRevision: 5 }));
    const modal = (sections: UiAssemblySettingsSectionDto[], target?: string) =>
      <SettingsModal open initialCategory="models" principal={null} sections={sections}
        initialTarget={target ? { viewId: target, tab: '' } : undefined} access={{ can_manage_plugins: true }}
        onNotify={vi.fn()} onRefreshAssembly={vi.fn()} onNavigateView={vi.fn()} onClose={vi.fn()} />;
    const view = render(modal([first, second]));
    fireEvent.change(await screen.findByDisplayValue('first'), { target: { value: 'draft' } });
    view.rerender(modal([second, first]));
    expect(screen.getByLabelText('Model')).toHaveValue('draft');
    view.rerender(modal([second]));
    expect(screen.queryByLabelText('Model')).toBeNull();
    view.unmount();
    render(modal([second], 'first:config'));
    expect(read).toHaveBeenCalledOnce();
  });

  it('drops the editor and its secrets immediately when a write is forbidden', async () => {
    const section = { ...sampleSections[0], secret_fields: ['model'] };
    const refresh = vi.fn().mockResolvedValue(undefined);
    const close = vi.fn();
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: section.plugin_id, config: {}, revision: 1, patchRevision: 7,
    });
    vi.spyOn(hostApiClient, 'updatePluginConfig').mockRejectedValue(new HttpError(403, ''));
    render(<SettingsModal open initialCategory="models" principal={null} sections={[section]}
      access={{ can_manage_plugins: true }} onNotify={vi.fn()} onRefreshAssembly={refresh}
      onNavigateView={vi.fn()} onClose={close} />);
    fireEvent.change(await screen.findByLabelText('Model'), { target: { value: 'temporary' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    await screen.findByRole('alert');
    expect(screen.queryByDisplayValue('temporary')).toBeNull();
    expect(refresh).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByTestId('settings-close-btn'));
    expect(close).toHaveBeenCalledOnce();
  });

  it('switches themes, switches language live to zh-CN, and resets overridden plugin defaults', async () => {
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: sampleSections[0].plugin_id, config: sampleSections[0].value, revision: 1, patchRevision: 7,
    });
    const updateSpy = vi.spyOn(hostApiClient, 'updatePluginConfig').mockResolvedValue({
      plugin_id: 'agistack.llm-router',
      config: { model: 'gpt-4o', streaming: true },
      revision: 1,
    });
    const onRefresh = vi.fn().mockResolvedValue(undefined);
    const onNotify = vi.fn();

    render(
      <SettingsModal
        open
        access={{ can_manage_plugins: true }}
        sections={sampleSections}
        principal={null}
        profile="desktop"
        onClose={vi.fn()}
        onNavigateView={vi.fn()}
        onNotify={onNotify}
        onRefreshAssembly={onRefresh}
      />,
    );

    expect(screen.queryByTestId('schema-settings-agistack.llm-router')).toBeNull();
    expect(screen.queryByTestId('settings-cat-workspace')).toBeNull();
    expect(screen.queryByTestId('settings-cat-inspector')).toBeNull();
    // 1. Appearance Light card live-switches document theme
    fireEvent.click(screen.getByTestId('theme-card-light'));
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');

    // 2. Language selector live-switches modal labels to Chinese
    fireEvent.change(screen.getByTestId('settings-locale-select'), {
      target: { value: 'zh-CN' },
    });
    expect(document.documentElement.lang).toBe('zh-CN');
    expect(screen.getByRole('dialog', { name: '设置' })).toBeInTheDocument();

    // 3. Navigate to Models category and reset overridden field back to schema default
    fireEvent.click(screen.getByTestId('settings-cat-models'));
    expect(await screen.findByTestId('schema-settings-agistack.llm-router')).toBeInTheDocument();
    expect(screen.getByText('已覆盖')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /重置 Model/i }));
    expect(screen.getByLabelText('Model')).toHaveValue('gpt-4o');

    fireEvent.click(screen.getByRole('button', { name: /保存设置/i }));
    await waitFor(() => {
      expect(updateSpy).toHaveBeenCalledTimes(1);
      expect(onRefresh).toHaveBeenCalledTimes(1);
    });
  });

  it('uses distinct instance snapshots, keeps the guarded instance selected, and discards on revocation', async () => {
    const sections = ['one', 'two'].map(plugin_id => ({ ...sampleSections[0], plugin_id, plugin_name: plugin_id }));
    const read = vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockImplementation(async plugin_id =>
      ({ plugin_id, config: { model: plugin_id }, revision: 2, patchRevision: 5 }));
    const modal = (manage: boolean, items = sections) => <SettingsModal open initialCategory="models"
      principal={null} sections={items} access={{ can_manage_plugins: manage }} onNotify={vi.fn()}
      onRefreshAssembly={vi.fn()} onNavigateView={vi.fn()} onClose={vi.fn()} />;
    const view = render(modal(true));
    await screen.findByTestId('schema-settings-one');
    fireEvent.click(screen.getByRole('button', { name: 'two' }));
    const input = await screen.findByLabelText('Model');
    fireEvent.change(input, { target: { value: 'draft' } });
    fireEvent.click(screen.getByTestId('settings-cat-models'));
    expect(input).toHaveValue('draft');
    fireEvent.click(screen.getByRole('button', { name: 'one' }));
    const dialog = screen.getByRole('dialog', { name: 'Discard unsaved changes?' });
    expect(dialog).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.getByLabelText('Model')).toHaveValue('draft');
    view.rerender(modal(false));
    expect(screen.getByLabelText('Model')).toBeDisabled();
    expect(screen.queryByDisplayValue('draft')).toBeNull();
    view.rerender(modal(true, []));
    expect(screen.queryByTestId('unified-settings-assembler')).toBeNull();
    expect(read.mock.calls.map(([id]) => id)).toEqual(['one', 'two']);
    expect(read.mock.calls.every(([, signal]) => signal?.aborted)).toBe(true);
  });

  it('preconfigures a disabled instance without executing a plugin or bypassing confirmation', async () => {
    const item = { ...sampleSections[0], plugin_id: 'example.off', placement: 'plugin' as const,
      ui_schema:{ model:{confirm_value:'privileged'} } };
    const makeSdk = vi.fn();
    vi.spyOn(hostApiClient,'getPluginConfigVersioned').mockResolvedValue({
      plugin_id:item.plugin_id, revision:4, patchRevision:9, config:{ model:'ordinary' },
    });
    const update = vi.spyOn(hostApiClient,'updatePluginConfig').mockResolvedValue({
      plugin_id:item.plugin_id, revision:5, patchRevision:10, config:{ model:'privileged' }, applied:false,
    });
    render(<SettingsModal open principal={null} sections={[]} access={{can_manage_plugins:true}}
      initialTarget={{viewId:'example.off:config',tab:''}} inactiveSection={item} makeSdk={makeSdk}
      onClose={vi.fn()} onNotify={vi.fn()} onRefreshAssembly={vi.fn()} onNavigateView={vi.fn()} />);
    fireEvent.change(await screen.findByLabelText('Model'), {target:{value:'privileged'}});
    const save = screen.getByRole('button',{name:'Save Settings'});
    fireEvent.click(save);
    expect(screen.getByRole('dialog', { name: 'Confirm sensitive setting change' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(update).not.toHaveBeenCalled();
    fireEvent.click(save);
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(await screen.findByRole('status')).toHaveTextContent('activated');
    expect(makeSdk).not.toHaveBeenCalled();
    expect(update).toHaveBeenCalledWith(item.plugin_id, {
      config:{model:'privileged'}, expected_revision:4, expected_patch_revision:9,
    });
  });

  it('surfaces workspace category plugins with placement=plugin so tools-workspace and lsp settings are editable', async () => {
    const workspaceSections: UiAssemblySettingsSectionDto[] = [
      {
        ...sampleSections[0],
        plugin_id: 'agistack.tools-workspace',
        plugin_name: 'Workspace & Sandbox Tools',
        category: 'workspace',
        placement: 'plugin',
        schema: { type: 'object', properties: { backend: { type: 'string', title: 'Sandbox Backend' } } },
        value: { backend: 'local' },
      },
      {
        ...sampleSections[0],
        plugin_id: 'agistack.lsp',
        plugin_name: 'LSP',
        category: 'workspace',
        placement: 'plugin',
        schema: { type: 'object', properties: { language: { type: 'string', title: 'Language ID' } } },
        value: { language: 'rust' },
      },
    ];
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockImplementation(async (plugin_id) => ({
      plugin_id,
      config: plugin_id === 'agistack.lsp' ? { language: 'rust' } : { backend: 'local' },
      revision: 1,
      patchRevision: 3,
    }));
    render(
      <SettingsModal
        open
        principal={null}
        sections={workspaceSections}
        access={{ can_manage_plugins: true }}
        onClose={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn()}
        onNavigateView={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByTestId('settings-cat-workspace'));
    expect(await screen.findByTestId('schema-settings-agistack.tools-workspace')).toBeInTheDocument();
    expect(screen.getByLabelText('Sandbox Backend')).toHaveValue('local');
    fireEvent.click(screen.getByRole('button', { name: 'LSP' }));
    expect(await screen.findByTestId('schema-settings-agistack.lsp')).toBeInTheDocument();
    expect(screen.getByLabelText('Language ID')).toHaveValue('rust');
  });

  it('finds plugin fields across languages and focuses the matching setting', async () => {
    const item = { ...sampleSections[0], plugin_id:'instance-2', category:'custom',
      ui_schema: { streaming: {label:'Streaming', search_keywords:'流式传输'} } };
    vi.spyOn(hostApiClient,'getPluginConfigVersioned').mockResolvedValue({
      plugin_id:item.plugin_id, revision:1, patchRevision:2, config:item.value,
    });
    render(<SettingsModal open principal={null} sections={[item]} access={{can_manage_plugins:true}}
      onClose={vi.fn()} onNotify={vi.fn()} onRefreshAssembly={vi.fn()} onNavigateView={vi.fn()} />);
    fireEvent.change(screen.getByRole('searchbox'), {target:{value:'流式'}});
    fireEvent.click(screen.getByRole('button',{name:/Streaming/}));
    const field = await screen.findByLabelText('Streaming');
    expect(field).toHaveFocus();
    const search = screen.getByRole('searchbox');
    search.focus();
    fireEvent.change(search, {target:{value:'streaming'}});
    fireEvent.click(screen.getByRole('button',{name:/Streaming/}));
    expect(field).toHaveFocus();
  });

  it('opens the global network security settings pane from the sidebar', async () => {
    vi.spyOn(hostApiClient, 'getGlobalNetworkPolicy').mockResolvedValue({
      profile: 'desktop',
      can_manage: true,
      revision: 0,
      policy: {
        mode: 'unrestricted',
        allow_loopback: true,
        allow_private_ips: true,
        allow_synthetic_dns: true,
        allow_special_ips: true,
        allow_redirects: true,
        allow_system_proxy: true,
        allowed_hosts: [],
        blocked_hosts: [],
      },
    });
    render(
      <SettingsModal
        open
        principal={null}
        sections={[]}
        access={{ can_manage_network_policy: true }}
        onClose={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn()}
        onNavigateView={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByTestId('settings-cat-network'));
    expect(await screen.findByTestId('network-security-pane')).toBeInTheDocument();
    expect(await screen.findByTestId('network-mode-unrestricted')).toHaveAttribute('aria-checked', 'true');
  });

  it('mounts embedded settings pages inside .settings-assembler-host across category switches', async () => {
    const embeddedSections: UiAssemblySettingsSectionDto[] = [
      {
        ...sampleSections[0],
        plugin_id: 'agistack.llm-router',
        plugin_name: 'Models',
        category: 'models',
        placement: 'settings',
        schema: null,
        settings_view: {
          id: 'models-config',
          title: 'Models',
          description: '',
          icon: '',
          nav_group: 'settings',
          order: 1,
          chrome: 'standard',
          renderer: 'client_module',
          entry: null,
          declarative_spec: null,
        },
      },
      {
        ...sampleSections[0],
        plugin_id: 'agistack.agent-runtime',
        plugin_name: 'Agent',
        category: 'agent-loop',
        placement: 'settings',
        schema: null,
        settings_view: {
          id: 'permissions-config',
          title: 'Agent',
          description: '',
          icon: '',
          nav_group: 'settings',
          order: 2,
          chrome: 'standard',
          renderer: 'client_module',
          entry: null,
          declarative_spec: null,
        },
      },
      {
        ...sampleSections[0],
        plugin_id: 'agistack.skills-rules',
        plugin_name: 'Skills & Project Rules',
        category: 'skills',
        placement: 'settings',
        schema: null,
        settings_view: {
          id: 'skills',
          title: 'Skills & Project Rules',
          description: '',
          icon: '',
          nav_group: 'settings',
          order: 3,
          chrome: 'standard',
          renderer: 'client_module',
          entry: null,
          declarative_spec: null,
        },
      },
      {
        ...sampleSections[0],
        plugin_id: 'agistack.cloud-edge',
        plugin_name: 'Cloud-Edge Fusion & Device Hub',
        category: 'cloud-edge',
        placement: 'settings',
        schema: null,
        settings_view: {
          id: 'cloud-edge-settings',
          title: 'Cloud-Edge Fusion & Device Hub',
          description: '',
          icon: '',
          nav_group: 'settings',
          order: 4,
          chrome: 'standard',
          renderer: 'client_module',
          entry: null,
          declarative_spec: null,
        },
      },
    ];
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockImplementation(async (plugin_id) => ({
      plugin_id,
      config: {},
      revision: 1,
      patchRevision: 1,
    }));

    render(
      <SettingsModal
        open
        principal={null}
        sections={embeddedSections}
        access={{ can_manage_plugins: true }}
        onClose={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn()}
        onNavigateView={vi.fn()}
      />,
    );

    expect(screen.getByTestId('general-settings-pane')).toBeInTheDocument();
    for (const cat of [
      'models',
      'agent-loop',
      'section:agistack.skills-rules',
      'section:agistack.cloud-edge',
    ]) {
      fireEvent.click(screen.getByTestId('settings-cat-' + cat));
      const host = await screen.findByTestId('unified-settings-assembler');
      expect(host).toHaveClass('settings-assembler-host');
      expect(host.closest('.settings-content-scroll')).not.toBeNull();
    }
    fireEvent.click(screen.getByTestId('settings-cat-general'));
    expect(screen.getByTestId('general-settings-pane')).toBeInTheDocument();
  });
});
