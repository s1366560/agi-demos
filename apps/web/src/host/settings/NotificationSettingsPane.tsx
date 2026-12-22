import { useI18n } from '@/i18n/localeRuntime';
import type { NotificationPreferences } from '../notifications/preferences';

export function NotificationSettingsPane({ preferences }: { preferences: NotificationPreferences }) {
  const { t } = useI18n();
  const { plugins, ready, issue, saving, desktop } = preferences;
  const canEdit = plugins.some(plugin => plugin.granted);

  return <section className="general-settings-pane" data-testid="notification-settings">
    <div className="settings-group">
      <h3 className="settings-group-title">{t('preferences.notices.heading')}</h3>
      <p className="settings-row-desc">
        {t(desktop ? 'preferences.notices.desktop' : 'preferences.notices.cloud')}
      </p>
      {!plugins.length && <p>{t('preferences.notices.empty')}</p>}
      {!!plugins.length && <div className="settings-card">
        {plugins.map(({ id, name, granted }) => {
          const key = 'notice.source.' + id;
          const translated = t(key);
          const label = translated === key ? name : translated;
          return <div key={id} className="settings-row">
            <div className="settings-row-info">
              <span className="settings-row-label">{label}</span>
              {label !== id && <span className="settings-row-desc">{id}</span>}
              {!granted && <span className="settings-row-desc">{t('preferences.notices.denied')}</span>}
            </div>
            <label className="toggle-switch">
              <input type="checkbox" role="switch" aria-label={label}
                data-testid={'notification-toggle-' + id}
                disabled={!granted || preferences.decision(id) === undefined || saving || preferences.pending.has(id)}
                checked={preferences.enabled(id)}
                onChange={event => preferences.setEnabled(id, event.currentTarget.checked)} />
              <span className="toggle-track" aria-hidden="true"><span className="toggle-thumb" /></span>
            </label>
          </div>;
        })}
      </div>}
      {canEdit && <div role="status" className="settings-row-desc">
        {issue ? <>
          {t('preferences.notices.' + issue)}
          {issue !== 'conflict' && <button type="button" className="btn ghost sm"
            onClick={preferences.retry}>{t('auth.retry')}</button>}
        </> : saving ? t('preferences.notices.saving') : !ready && t('common.loading')}
      </div>}
    </div>
  </section>;
}
