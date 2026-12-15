import { useEffect } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { clientPluginRegistry, type PluginSettingsViewProps } from '@/host/PluginUiSdk';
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
    const other = screen.getByRole('button', { name: 'second-start-' });
    const targetButton = screen.getByRole('button', { name: 'first-network-example' });
    expect(other).toBeVisible();
    expect(other.compareDocumentPosition(targetButton) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();

    fireEvent.click(targetButton);
    fireEvent.click(screen.getByTestId('settings-close-btn'));
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.keyDown(window, { key: ',', metaKey: true });
    fireEvent.click(screen.getByRole('presentation'));
    fireEvent.click(screen.getByTestId('settings-cat-general'));
    const filter = screen.getByRole('textbox', { name: 'Filter plugin settings' });
    fireEvent.change(filter, { target: { value: 'second' } });
    expect(filter).toHaveValue('');
    expect(guard).toHaveBeenCalledTimes(7);
    expect(targetButton).toBeVisible();
    expect(onClose).not.toHaveBeenCalled();

    guard.mockReturnValue(true);
    fireEvent.click(targetButton);
    expect(onClose).toHaveBeenCalledOnce();
    expect(onNavigateView).not.toHaveBeenCalled();
  });
});
