import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SettingsModal } from '@/host/SettingsModal';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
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

describe('SettingsModal (824px Two-Pane)', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    themeRuntime.resetDefaults();
    localeRuntime.setLocale('en');
    localStorage.clear();
  });

  it('switches themes, switches language live to zh-CN, and resets overridden plugin defaults', async () => {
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
        sections={sampleSections}
        principal={null}
        profile="desktop"
        onClose={vi.fn()}
        onNavigateView={vi.fn()}
        onNotify={onNotify}
        onRefreshAssembly={onRefresh}
      />,
    );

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
    expect(screen.getByTestId('schema-settings-agistack.llm-router')).toBeInTheDocument();
    expect(screen.getByText('已覆盖')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /重置 Model/i }));
    expect(screen.getByLabelText('Model')).toHaveValue('gpt-4o');

    fireEvent.click(screen.getByRole('button', { name: /保存设置/i }));
    await waitFor(() => {
      expect(updateSpy).toHaveBeenCalledTimes(1);
      expect(onRefresh).toHaveBeenCalledTimes(1);
    });
  });
});
