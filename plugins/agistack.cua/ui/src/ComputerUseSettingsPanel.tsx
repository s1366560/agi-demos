import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  AppWindow,
  CheckCircle2,
  ExternalLink,
  Keyboard,
  Monitor,
  RefreshCw,
  Shield,
  ShieldAlert,
  ShieldCheck,
} from 'lucide-react';

import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { CuaApplicationDecisionRequest } from '@agistack/cua-contracts/generated/CuaApplicationDecisionRequest';
import type { CuaApplicationGrantDto } from '@agistack/cua-contracts/generated/CuaApplicationGrantDto';
import type { CuaApplicationStateDto } from '@agistack/cua-contracts/generated/CuaApplicationStateDto';
import type { CuaPermissionStatus } from '@agistack/cua-contracts/generated/CuaPermissionStatus';
import type { CuaStatusDto } from '@agistack/cua-contracts/generated/CuaStatusDto';
import type { CuaSystemInputConfigDto } from '@agistack/cua-contracts/generated/CuaSystemInputConfigDto';
import type { CuaSystemPermission } from '@agistack/cua-contracts/generated/CuaSystemPermission';
import type { CuaSystemPermissionStateDto } from '@agistack/cua-contracts/generated/CuaSystemPermissionStateDto';

import { ApplicationDecisionEditor } from './ApplicationDecisionEditor';
import { translateCua, type CuaI18nKey } from './locale';
import {
  fetchApplicationIcons,
  fetchCuaStatus,
  fetchSavedApplications,
  fetchSystemInputConfig,
  fetchSystemPermissions,
  openSystemPermissionSettings,
  requestSystemPermission,
  retryApplicationApproval,
  revokeApplicationGrant,
  saveApplicationDecision,
  setSystemInputBlocked,
} from './cuaApi';

function statusBadgeKey(status: CuaPermissionStatus): CuaI18nKey {
  switch (status) {
    case 'granted':
      return 'cua.status.granted';
    case 'denied':
      return 'cua.status.denied';
    case 'not_determined':
      return 'cua.status.not_determined';
    default:
      return 'cua.status.unknown';
  }
}

export function ComputerUseSettingsPanel({ sdk }: { sdk: PluginUiSdk }) {
  const { locale: scopeLocale } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const locale = scopeLocale || i18nLocale || 'en';
  const tr = (key: CuaI18nKey, params?: Record<string, string | number>) =>
    translateCua(key, locale, t, params);

  const [status, setStatus] = useState<CuaStatusDto | null>(null);
  const [sysPerms, setSysPerms] = useState<CuaSystemPermissionStateDto | null>(null);
  const [sysError, setSysError] = useState<string | null>(null);
  const [apps, setApps] = useState<CuaApplicationStateDto | null>(null);
  const [appsError, setAppsError] = useState<string | null>(null);
  const appRead = useRef(0);
  const [icons, setIcons] = useState<Record<string, string>>({});
  const [sysInput, setSysInput] = useState<CuaSystemInputConfigDto | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const helperSupportsInput = sysPerms?.helper_available && sysPerms.supports_system_input === true;
  const canToggleInput = sysInput?.supported && sysInput.writable &&
    (!sysInput.blocked || helperSupportsInput) && busyAction === null;

  // Query status, system permissions, saved applications, policy, and icons independently
  // so each section renders immediately as its query completes (matching DSH behavior).
  const refreshAll = useCallback(() => {
    void fetchCuaStatus(sdk).then(setStatus).catch(() => null);
    void fetchSystemPermissions(sdk)
      .then((res) => {
        setSysPerms(res);
        setSysError(null);
      })
      .catch((err) => {
        setSysPerms(null);
        setSysError(err instanceof Error ? err.message : String(err));
      });
    const current = ++appRead.current;
    void fetchSavedApplications(sdk)
      .then((res) => {
        if (appRead.current !== current) return;
        setApps(res);
        setAppsError(null);
      })
      .catch((err) => {
        if (appRead.current !== current) return;
        setApps(null);
        setAppsError(err instanceof Error ? err.message : String(err));
      });
    void fetchSystemInputConfig(sdk)
      .then((res) => {
        setSysInput(res);
        setInputError(null);
      })
      .catch((err) => {
        setSysInput(null);
        setInputError(err instanceof Error ? err.message : String(err));
      });
    void fetchApplicationIcons(sdk).then(setIcons).catch(() => {});
  }, [sdk]);

  useEffect(() => {
    refreshAll();
    const onFocus = () => refreshAll();
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [refreshAll]);

  const handleToggleSystemInput = async () => {
    if (!sysInput || !canToggleInput) return;
    const nextBlocked = !sysInput.blocked;
    setBusyAction('system-input');
    setNotice(null);
    try {
      const updated = await setSystemInputBlocked(sdk, nextBlocked);
      setSysInput(updated);
      setNotice(
        tr(updated.blocked ? 'cua.systemInputBlocked' : 'cua.systemInputAllowed'),
      );
      refreshAll();
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleRequestPerm = async (permission: CuaSystemPermission) => {
    if (busyAction) return;
    setBusyAction(`req:${permission}`);
    try {
      const updated = await requestSystemPermission(sdk, permission, locale || 'en');
      setSysPerms(updated);
      setSysError(null);
    } catch (err) {
      setSysError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleOpenSettings = async (permission: CuaSystemPermission) => {
    if (busyAction) return;
    setBusyAction(`open:${permission}`);
    try {
      await openSystemPermissionSettings(sdk, permission, locale || 'en');
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleDecision = async (request: CuaApplicationDecisionRequest) => {
    setBusyAction('decision');
    setNotice(null);
    try {
      const updated = await saveApplicationDecision(sdk, request);
      // A slower focus refresh must not replace this newer decision.
      appRead.current++;
      setApps(updated);
      setAppsError(null);
    } finally {
      setBusyAction(null);
    }
  };

  const handleAskAgain = async (row: CuaApplicationGrantDto) => {
    if (busyAction) return;
    setBusyAction(`app:${row.id}`);
    setNotice(null);
    try {
      if (row.decision === 'always_allow') {
        await revokeApplicationGrant(sdk, row.id);
      } else {
        await retryApplicationApproval(sdk, row.id);
      }
      refreshAll();
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const platform = sysPerms?.platform ?? status?.platform ?? 'unknown';
  const savedRows: CuaApplicationGrantDto[] = [
    ...(apps?.grants ?? []),
    ...(apps?.refusals ?? []),
  ];

  return (
    <div className="cua-settings-page" data-testid="cua-settings-panel">
      <header className="cua-settings-header">
        <div className="cua-settings-title-group">
          <Monitor size={18} />
          <div>
            <h2>{tr('cua.title')}</h2>
            <p>{tr('cua.subtitle')}</p>
          </div>
        </div>
        <button
          type="button"
          className="cua-btn-secondary"
          onClick={refreshAll}
          disabled={busyAction !== null}
          data-testid="cua-refresh-btn"
        >
          <RefreshCw size={14} />
          <span>{tr('cua.refresh')}</span>
        </button>
      </header>

      {notice && (
        <div className="cua-notice" role="status" data-testid="cua-notice">
          {notice}
        </div>
      )}

      {/* System Permissions Section */}
      <section className="cua-card" data-testid="cua-system-permissions">
        <div className="cua-card-header">
          <Shield size={16} />
          <h3>{tr('cua.systemPermissions')}</h3>
          <span className="cua-badge">{platform}</span>
        </div>

        {sysError && (
          <div className="cua-error-banner" role="alert" data-testid="cua-system-error">
            <AlertTriangle size={14} />
            <span>{sysError}</span>
            <button type="button" onClick={refreshAll}>
              {tr('cua.retry')}
            </button>
          </div>
        )}

        {(sysPerms?.helper_error || sysPerms?.recovery_guidance) && (
          <div className="cua-warning-banner" data-testid="cua-helper-warning">
            <AlertTriangle size={14} />
            <div>
              {sysPerms.helper_error && <div>{sysPerms.helper_error}</div>}
              {sysPerms.recovery_guidance && (
                <div className="cua-muted">
                  {platform === 'unsupported'
                    ? tr('cua.unsupportedDesktopHint')
                    : sysPerms.recovery_guidance}
                </div>
              )}
            </div>
          </div>
        )}

        {platform === 'darwin' ? (
          <div className="cua-perm-list">
            {(['accessibility', 'screen_recording'] as const).map((perm) => {
              const permStatus =
                perm === 'accessibility'
                  ? (sysPerms?.accessibility ?? 'unknown')
                  : (sysPerms?.screen_recording ?? 'unknown');
              const label =
                perm === 'accessibility'
                  ? tr('cua.perm.accessibility')
                  : tr('cua.perm.screen_recording');
              return (
                <div className="cua-perm-row" key={perm} data-testid={`cua-perm-${perm}`}>
                  <div className="cua-perm-info">
                    <span className="cua-perm-name">{label}</span>
                    {sysPerms?.responsible_process?.name && (
                      <span className="cua-muted">{sysPerms.responsible_process.name}</span>
                    )}
                  </div>
                  <div className="cua-perm-actions">
                    <span className={`cua-status-pill status-${permStatus}`}>
                      {tr(statusBadgeKey(permStatus))}
                    </span>
                    {permStatus !== 'granted' && (
                      <button
                        type="button"
                        onClick={() => void handleRequestPerm(perm)}
                        disabled={!sysPerms?.helper_available || busyAction !== null}
                        data-testid={`cua-request-${perm}`}
                      >
                        {tr('cua.requestPermission')}
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => void handleOpenSettings(perm)}
                      disabled={!sysPerms?.helper_available || busyAction !== null}
                      data-testid={`cua-open-settings-${perm}`}
                    >
                      <ExternalLink size={13} />
                      <span>{tr('cua.openSettings')}</span>
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : platform === 'windows' ? (
          <div className="cua-windows-status" data-testid="cua-windows-guidance">
            <p>{tr('cua.windowsGuidance')}</p>
            <ul>
              <li>
                {tr('cua.windowsDesktopLocked')}
                {String(sysPerms?.desktop_locked ?? tr('cua.status.unknown'))}
              </li>
              <li>
                {tr('cua.windowsCaptureAvailable')}
                {String(sysPerms?.capture_available ?? tr('cua.status.unknown'))}
              </li>
              <li>
                {tr('cua.windowsElevated')}
                {String(sysPerms?.elevated ?? tr('cua.status.unknown'))}
              </li>
            </ul>
          </div>
        ) : platform !== 'unsupported' && (
          <div className="cua-generic-status" data-testid="cua-generic-status">
            <p>
              {tr('cua.genericStatus', {
                provider: status?.provider_name ?? tr('cua.providerNone'),
                helper: sysPerms?.helper_available
                  ? tr('cua.helperConnected')
                  : tr('cua.helperUnavailable'),
              })}
            </p>
          </div>
        )}
      </section>

      {/* Preferences Section */}
      <section className="cua-card" data-testid="cua-preferences">
        <div className="cua-card-header">
          <Keyboard size={16} />
          <h3>{tr('cua.preferences')}</h3>
        </div>
        {inputError && <div className="cua-error-banner" role="alert">{inputError}</div>}
        <label className="cua-toggle-row">
          <div>
            <div className="cua-toggle-title">{tr('cua.allowSystemInputTitle')}</div>
            <div className="cua-muted">{tr('cua.allowSystemInputDesc')}</div>
            {sysPerms?.helper_available && !helperSupportsInput && (
              <div className="cua-muted">{tr('cua.helperUnsupportedInput')}</div>
            )}
          </div>
          <input
            type="checkbox"
            checked={sysInput ? !sysInput.blocked : false}
            disabled={!canToggleInput}
            onChange={() => void handleToggleSystemInput()}
            data-testid="cua-system-input-toggle"
          />
        </label>
      </section>

      {/* Saved Application Permissions Section */}
      <section className="cua-card" data-testid="cua-saved-applications">
        <div className="cua-card-header">
          <AppWindow size={16} />
          <h3>{tr('cua.savedApplications')}</h3>
        </div>

        {appsError && (
          <div className="cua-error-banner" role="alert">
            <AlertTriangle size={14} />
            <span>{appsError}</span>
          </div>
        )}

        {apps?.persistence_available ? (
          <ApplicationDecisionEditor
            locale={locale}
            busy={busyAction !== null}
            onDecision={handleDecision}
          />
        ) : apps && (
          <p className="cua-muted">{tr('cua.persistenceDesktopOnly')}</p>
        )}

        {apps?.persistence_available && savedRows.length === 0 ? (
          <p className="cua-muted" data-testid="cua-saved-empty">
            {tr('cua.savedEmpty')}
          </p>
        ) : (
          <ul className="cua-app-list">
            {savedRows.map((row) => {
              const iconKey = row.icon_target ?? row.executable_path ?? '';
              const iconUrl = iconKey ? icons[iconKey] : undefined;
              const isAllow = row.decision === 'always_allow';
              return (
                <li
                  key={row.id}
                  className="cua-app-row"
                  title={row.executable_path ?? undefined}
                  data-testid={`cua-app-row-${row.id}`}
                >
                  <div className="cua-app-identity">
                    {iconUrl ? (
                      <img src={iconUrl} alt="" width={20} height={20} />
                    ) : isAllow ? (
                      <ShieldCheck size={18} />
                    ) : (
                      <ShieldAlert size={18} />
                    )}
                    <div>
                      <div className="cua-app-name">{row.app_name}</div>
                      {row.app_name !== row.id && <div className="cua-muted">{row.id}</div>}
                    </div>
                  </div>
                  <div className="cua-app-actions">
                    <span className={`cua-decision-pill decision-${row.decision}`}>
                      {isAllow ? (
                        <>
                          <CheckCircle2 size={12} />
                          <span>{tr('cua.alwaysAllow')}</span>
                        </>
                      ) : (
                        <>
                          <AlertTriangle size={12} />
                          <span>{tr('cua.alwaysDeny')}</span>
                        </>
                      )}
                    </span>
                    <button
                      type="button"
                      onClick={() => void handleAskAgain(row)}
                      disabled={busyAction !== null}
                      data-testid={`cua-ask-again-${row.id}`}
                    >
                      {tr('cua.askAgain')}
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
