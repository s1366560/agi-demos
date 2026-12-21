import { StrictMode, useEffect } from 'react';
import { PanelFeedback } from './notifications/panels';
import { NotificationStore } from './notifications/store';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { clientPluginRegistry, type PluginSettingsViewProps, type PluginUiSdk } from '@/host/PluginUiSdk';
import { SettingsModal } from '@/host/SettingsModal';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

function example(plugin: string): UiAssemblySettingsSectionDto {
  return {
    plugin_id: plugin, plugin_name: plugin, category: 'models', description: 'Test',
    scope: 'tenant', schema: null, ui_schema: {}, secret_fields: [], value: {},
    settings_view: {
      id: 'config', title: 'Test', description: '', icon: '', nav_group: '',
      order: 0, chrome: 'standard', renderer: 'client_module', entry: null, declarative_spec: null,
    },
    settings_asset_url: null,
  };
}

describe('Settings plugin navigation', () => {
  afterEach(() => { vi.restoreAllMocks(); });

  it('keeps an embedded settings SDK live across StrictMode replay and retires it on close', async () => {
    let mounted!: PluginUiSdk;
    vi.spyOn(clientPluginRegistry, 'getSettingsView').mockReturnValue(({ sdk }) => {
      mounted = sdk;
      return null;
    });
    const principal = { user_id:'user', tenant_id:'tenant', role:'admin', email:'', auth_method:'jwt', permissions:[] };
    const view = render(<StrictMode>
      <SettingsModal open initialCategory="models" sections={[example('first')]} principal={principal}
        onClose={vi.fn()} onNavigateView={vi.fn()} onNotify={vi.fn()} onRefreshAssembly={vi.fn()} />
    </StrictMode>);
    await Promise.resolve();
    expect(mounted.auth.getPrincipal()).toBe(principal);
    view.unmount();
    await Promise.resolve();
    expect(mounted.auth.getPrincipal()).toBeNull();
  });

  it('isolates a settings target and guards draft dismissal from every entry point', () => {
    const onClose = vi.fn();
    const onNavigateView = vi.fn();
    const guard = vi.fn(() => false);
    const target = { viewId: 'first:config', tab: 'network', params: { provider: 'example' } };

    function Section({ initialTarget, registerCloseGuard, onClose: close, sdk }: PluginSettingsViewProps) {
      useEffect(() => {
        if (sdk.pluginId === 'first') return registerCloseGuard?.(guard);
      }, [registerCloseGuard, sdk]);
      return (
        <button onClick={close}>
          {sdk.pluginId}-{initialTarget?.tab ?? 'start'}-{initialTarget?.params?.provider}
        </button>
      );
    }

    vi.spyOn(clientPluginRegistry, 'getSettingsView').mockReturnValue(Section);
    render(
      <SettingsModal
        open
        initialCategory="models"
        initialTarget={target}
        sections={[example('second'), example('first')]}
        principal={null}
        onClose={onClose}
        onNavigateView={onNavigateView}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn()}
      />,
    );
    const other = screen.queryByRole('button', { name: 'second-start-' });
    const targetButton = screen.getByRole('button', { name: 'first-network-example' });
    expect(other).toBeNull();

    fireEvent.click(targetButton);
    fireEvent.click(screen.getByTestId('settings-close-btn'));
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.keyDown(window, { key: ',', metaKey: true });
    fireEvent.click(screen.getByRole('presentation'));
    fireEvent.click(screen.getByTestId('settings-cat-general'));
    const filter = screen.getByRole('searchbox');
    fireEvent.change(filter, { target: { value: 'second' } });
    fireEvent.click(screen.getByRole('button', { name: /second/ }));
    expect(guard).toHaveBeenCalledTimes(7);
    expect(targetButton).toBeVisible();
    expect(onClose).not.toHaveBeenCalled();

    guard.mockReturnValue(true);
    fireEvent.click(targetButton);
    expect(onClose).toHaveBeenCalledOnce();
    expect(onNavigateView).not.toHaveBeenCalled();
  });
});

it('keeps plugin-owned read and write failures separate across navigation and capability changes', () => {
  const store = new NotificationStore();
  const openSettings = vi.fn();
  let report!: NonNullable<PluginSettingsViewProps['reportIssue']>;
  vi.spyOn(clientPluginRegistry,'getSettingsView').mockReturnValue(({reportIssue})=>{
    report = reportIssue!;
    return null;
  });
  const sections=[example('first')];
  function View({open, generation}:{open:boolean; generation:string}) {
    return <PanelFeedback store={store} openSettings={openSettings} select={vi.fn()}
      assembly={{settings_sections:sections,commands:[],views:[],active_plugins:['first'],slots:[],
        plugin_generations:{first:generation}}}>
      <SettingsModal open={open} initialCategory="models" sections={sections} principal={null}
        onClose={vi.fn()} onNavigateView={vi.fn()} onNotify={vi.fn()} onRefreshAssembly={vi.fn()} />
    </PanelFeedback>;
  }
  try {
    const {rerender}=render(<View open generation="v1" />);
    act(()=>{report('read',true);report('write',true);report('read',false);});
    expect(store.read().current).toHaveLength(1);
    expect(store.read().current[0].inline).toBe(true);
    const stale=report;
    rerender(<View open={false} generation="v1" />);
    expect(store.read().current[0].inline).toBe(false);
    const action=store.read().current[0].action!;
    action.run();
    expect(openSettings).toHaveBeenCalledWith('plugin',{viewId:'first:config',tab:''});
    rerender(<View open generation="v1" />);
    act(()=>stale('write',false));
    expect(store.read().current).toHaveLength(1);
    rerender(<View open generation="v2" />);
    expect(store.read().current).toHaveLength(0);
    action.run();
    expect(openSettings).toHaveBeenCalledOnce();
    act(()=>report('read',true));
    expect(store.read().current).toHaveLength(1);
  } finally { vi.restoreAllMocks(); }
});
