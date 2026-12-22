import { useI18n } from '@/i18n/localeRuntime';

export function declaresNotifications(report: { permissions_optional?: string[] }) {
  return report.permissions_optional?.includes('ui:notify') === true;
}

export function NotificationGrant({checked, onChange, disabled}: {
  checked: boolean;
  onChange: (enabled: boolean) => void;
  disabled?: boolean;
}) {
  const { t } = useI18n();
  return <label className="notification-grant">
    <input data-testid="notification-grant" type="checkbox" disabled={disabled} checked={checked} onChange={e => onChange(e.target.checked)} />
    <span>{t('notice.grant')}<small>{t('notice.grantScope')}</small></span>
  </label>;
}
