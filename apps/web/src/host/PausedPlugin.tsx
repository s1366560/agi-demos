import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { useI18n } from '@/i18n/localeRuntime';

export function PausedPlugin({ id, assembly, open }: {
  id: string; assembly?: UiAssemblyDto; open: () => void;
}) {
  const {t} = useI18n();
  const name = assembly?.views.find(v => v.plugin_id === id)?.plugin_name
    ?? assembly?.settings_sections.find(s => s.plugin_id === id)?.plugin_name;
  return <div className="workspace-body host-view-unavailable" data-testid="plugin-ui-paused">
    {name && <strong>{name}</strong>}
    <span role="status">{t('notice.pluginPaused')}</span>
    {!assembly?.notification_policies?.[id]?.pending_source && <small>{t('notice.pendingIncomplete')}</small>}
    {assembly?.host_access?.can_manage_plugins
      ? <button type="button" className="btn sm" onClick={open}>{t('notice.updatePlugin')}</button>
      : <small>{t('notice.contactAdmin')}</small>}
  </div>;
}
