import { Boxes, RefreshCw } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import { SlotHost } from '@/slots/SlotRegistry';

export type PluginSubTab = 'market' | 'installed' | 'custom' | 'tasks' | 'diagnostics';

type PluginPanelHeaderProps = {
  selectedTab: PluginSubTab;
  feedback?: string;
  manage: boolean;
  loading: boolean;
  installedCount: number;
  activeTasksCount: number;
  taskCount: number;
  onSelect: (tab: PluginSubTab) => void;
  onRefresh: () => void;
};

export function PluginPanelHeader({
  selectedTab,
  feedback,
  manage,
  loading,
  installedCount,
  activeTasksCount,
  taskCount,
  onSelect,
  onRefresh,
}: PluginPanelHeaderProps) {
  const { t } = useI18n();

  return (
    <>
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Boxes size={16} />
          {t('settings.cat.plugins')}
        </span>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
          {feedback && <small className="host-settings-feedback" role="status">{feedback}</small>}
          <SlotHost name="plugins.header" props={{}} />
          <button
            type="button"
            className="btn sm"
            disabled={loading}
            onClick={onRefresh}
          >
            <RefreshCw size={12} />
            {t(loading ? 'plugin.hub.refreshing' : 'common.refresh')}
          </button>
        </div>
      </div>

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }} role="tablist">
        {(
          [
            ['installed', t('plugin.installedTab.filter', { kind: t('plugin.installed'), count: installedCount })],
            ['market', t('plugin.market')],
            ['custom', t('plugin.install')],
            [
              'tasks',
              activeTasksCount > 0
                ? t('plugin.hub.activeTasks', { count: activeTasksCount })
                : t('plugin.hub.tasks', { count: taskCount }),
            ],
            ['diagnostics', t('plugin.hub.diagnostics')],
          ] as const
        ).filter(([id]) => manage || id === 'installed').map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={selectedTab === id}
            className={`btn sm ${selectedTab === id ? 'primary' : 'ghost'}`}
            onClick={() => onSelect(id)}
          >
            {label}
          </button>
        ))}
      </div>
    </>
  );
}
