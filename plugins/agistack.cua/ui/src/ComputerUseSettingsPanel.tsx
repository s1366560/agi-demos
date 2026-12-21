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

import { usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { CuaApplicationDecisionRequest } from '@agistack/cua-contracts/generated/CuaApplicationDecisionRequest';
import type { CuaApplicationGrantDto } from '@agistack/cua-contracts/generated/CuaApplicationGrantDto';
import type { CuaApplicationStateDto } from '@agistack/cua-contracts/generated/CuaApplicationStateDto';
import type { CuaPermissionStatus } from '@agistack/cua-contracts/generated/CuaPermissionStatus';
import type { CuaStatusDto } from '@agistack/cua-contracts/generated/CuaStatusDto';
import type { CuaSystemInputConfigDto } from '@agistack/cua-contracts/generated/CuaSystemInputConfigDto';
import type { CuaSystemPermission } from '@agistack/cua-contracts/generated/CuaSystemPermission';
import type { CuaSystemPermissionStateDto } from '@agistack/cua-contracts/generated/CuaSystemPermissionStateDto';

import { ApplicationDecisionEditor } from './ApplicationDecisionEditor';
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

function statusBadgeLabel(status: CuaPermissionStatus, zh: boolean): string {
  switch (status) {
    case 'granted':
      return zh ? '已允许' : 'Allowed';
    case 'denied':
      return zh ? '已拒绝' : 'Denied';
    case 'not_determined':
      return zh ? '未授权' : 'Not determined';
    default:
      return zh ? '未知' : 'Unknown';
  }
}

type PanelProps = Pick<PluginSettingsViewProps,'sdk'|'reportIssue'|'registerCloseGuard'>;

export function ComputerUseSettingsPanel({ sdk, reportIssue, registerCloseGuard }: PanelProps) {
  const { locale } = usePluginScope(sdk);
  const zh = locale === 'zh-CN';

  const [status, setStatus] = useState<CuaStatusDto | null>(null);
  const [sysPerms, setSysPerms] = useState<CuaSystemPermissionStateDto | null>(null);
  const [sysError, setSysError] = useState<string | null>(null);
  const [apps, setApps] = useState<CuaApplicationStateDto | null>(null);
  const [appsError, setAppsError] = useState<string | null>(null);
  const appRead = useRef(0);
  const reads = useRef(0);
  const uncertain = useRef(0);
  const [checked,setChecked] = useState(0);
  const [icons, setIcons] = useState<Record<string, string>>({});
  const [sysInput, setSysInput] = useState<CuaSystemInputConfigDto | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  useEffect(() => registerCloseGuard?.(() => !busyAction), [registerCloseGuard, busyAction]);
  const report = useCallback((kind:'read'|'write', active:boolean) => {
    if (kind === 'write' && active) uncertain.current++;
    if (reportIssue) return reportIssue(kind,active);
    // The normal contribution is a page. Its SDK outlives the page, so the
    // notice can route back without keeping a permission or request around.
    const id = 'permissions-' + kind;
    const viewId = sdk.pluginId + ':computer-use';
    if (!active) return sdk.ui?.withdrawNotice?.(id,'resolved');
    sdk.ui?.publishNotice?.({
      id, viewId, suppressWhenVisible:true,
      title:kind === 'read'
        ? zh ? '未能读取电脑操作权限。' : 'Could not load computer use permissions.'
        : zh ? '尚未确认电脑操作权限更改。' : 'Computer use permission change unconfirmed.',
      action:{label:zh ? '核对权限' : 'Check permissions', run:() => sdk.ui.navigate(viewId)},
    });
  }, [reportIssue,sdk,zh]);
  const helperSupportsInput = sysPerms?.helper_available && sysPerms.supports_system_input === true;
  const canToggleInput = sysInput?.supported && sysInput.writable &&
    (!sysInput.blocked || helperSupportsInput) && busyAction === null;

  // Query status, system permissions, saved applications, policy, and icons independently
  // so each section renders immediately as its query completes (matching DSH behavior).
  const refreshAll = useCallback(() => {
    const token = ++reads.current;
    const previous = uncertain.current;
    const latest = () => token === reads.current;
    const current = ++appRead.current;
    const system = fetchSystemPermissions(sdk).then(res => {
      if (!latest()) return;
      setSysPerms(res);
      setSysError(null);
    }, () => {
      if (!latest()) return;
      setSysPerms(null);
      setSysError(zh ? '无法读取系统权限。' : 'Could not load system permissions.');
      return false;
    });
    const applications = fetchSavedApplications(sdk).then(res => {
      if (appRead.current !== current) return;
      setApps(res);
      setAppsError(null);
    }, () => {
      if (appRead.current !== current) return;
      setApps(null);
      setAppsError(zh ? '无法读取应用授权列表。' : 'Could not load application permissions.');
      return false;
    });
    const input = fetchSystemInputConfig(sdk).then(res => {
      if (!latest()) return;
      setSysInput(res);
      setInputError(null);
    }, () => {
      if (!latest()) return;
      setSysInput(null);
      setInputError(zh ? '无法读取系统输入策略。' : 'Could not load the system input policy.');
      return false;
    });
    void Promise.all([system,applications,input]).then(outcomes => {
      if (!latest() || current !== appRead.current) return;
      const failed = outcomes.includes(false);
      report('read',failed);
      if (!failed && previous === uncertain.current) {
        report('write',false);
        setChecked(previous);
        if (previous) setActionError(null);
      }
    });
    void fetchCuaStatus(sdk).then(value => { if (latest()) setStatus(value); }).catch(() => null);
    void fetchApplicationIcons(sdk).then(value => { if (latest()) setIcons(value); }).catch(() => {});
  }, [sdk, zh, report]);

  useEffect(() => {
    refreshAll();
    const onFocus = () => refreshAll();
    window.addEventListener('focus', onFocus);
    return () => {
      reads.current++;
      appRead.current++;
      window.removeEventListener('focus', onFocus);
    };
  }, [refreshAll]);

  const handleToggleSystemInput = async () => {
    if (!sysInput || !canToggleInput) return;
    const nextBlocked = !sysInput.blocked;
    setBusyAction('system-input');
    setNotice(null);
    setActionError(null);
    try {
      const updated = await setSystemInputBlocked(sdk, nextBlocked);
      setSysInput(updated);
      setNotice(
        zh
          ? updated.blocked
            ? '已禁止使用系统键鼠输入'
            : '已允许请求使用系统键鼠输入'
          : updated.blocked
            ? 'System mouse and keyboard input blocked'
            : 'System mouse and keyboard input requests allowed',
      );
      refreshAll();
    } catch {
      report('write',true);
      setActionError(zh ? '尚未确认系统输入策略是否更改，请刷新后核对。' : 'Input policy change unconfirmed. Refresh to check the current policy.');
    } finally {
      setBusyAction(null);
    }
  };

  const handleRequestPerm = async (permission: CuaSystemPermission) => {
    if (busyAction) return;
    setBusyAction(`req:${permission}`);
    setActionError(null);
    setNotice(null);
    try {
      const updated = await requestSystemPermission(sdk, permission, locale || 'en');
      setSysPerms(updated);
      setSysError(null);
    } catch {
      report('write',true);
      setSysError(zh ? '尚未确认系统权限请求结果，请刷新后核对。' : 'Permission request unconfirmed. Refresh to check system permissions.');
    } finally {
      setBusyAction(null);
    }
  };

  const handleOpenSettings = async (permission: CuaSystemPermission) => {
    if (busyAction) return;
    setBusyAction(`open:${permission}`);
    setActionError(null);
    setNotice(null);
    try {
      await openSystemPermissionSettings(sdk, permission, locale || 'en');
    } catch {
      setActionError(zh ? '无法打开系统设置，请在系统设置中检查权限。' : 'Could not open system settings. Check permissions there.');
    } finally {
      setBusyAction(null);
    }
  };

  const handleDecision = async (request: CuaApplicationDecisionRequest) => {
    setBusyAction('decision');
    setNotice(null);
    setActionError(null);
    try {
      const updated = await saveApplicationDecision(sdk, request);
      // A slower focus refresh must not replace this newer decision.
      appRead.current++;
      setApps(updated);
      setAppsError(null);
    } catch (error) {
      report('write',true);
      throw error;
    } finally {
      setBusyAction(null);
    }
  };

  const handleAskAgain = async (row: CuaApplicationGrantDto) => {
    if (busyAction) return;
    setBusyAction(`app:${row.id}`);
    setNotice(null);
    setActionError(null);
    try {
      if (row.decision === 'always_allow') {
        await revokeApplicationGrant(sdk, row.id);
      } else {
        await retryApplicationApproval(sdk, row.id);
      }
      refreshAll();
    } catch {
      report('write',true);
      setActionError(zh ? '尚未确认应用授权是否更改，请刷新列表后核对。' : 'Application permission change unconfirmed. Refresh the list to check.');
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
            <h2>{zh ? '电脑操作 (Computer Use)' : 'Computer Use'}</h2>
            <p>
              {zh
                ? '使用面向对象的 cua_run_code 沙箱安全观察并操作桌面应用；默认仅允许后台低干扰交互。'
                : 'Observe and operate desktop applications via cua_run_code with per-app consent and least-disruptive background input by default.'}
            </p>
          </div>
        </div>
        <button
          type="button"
          className="cua-btn-secondary"
          onClick={() => { setActionError(null); setNotice(null); refreshAll(); }}
          disabled={busyAction !== null}
          data-testid="cua-refresh-btn"
        >
          <RefreshCw size={14} />
          <span>{zh ? '刷新' : 'Refresh'}</span>
        </button>
      </header>

      {actionError && <div role="alert" className="cua-error-banner">{actionError}</div>}
      {notice && (
        <div className="cua-notice" role="status" data-testid="cua-notice">
          {notice}
        </div>
      )}

      {/* System Permissions Section */}
      <section className="cua-card" data-testid="cua-system-permissions">
        <div className="cua-card-header">
          <Shield size={16} />
          <h3>{zh ? '系统权限' : 'System permissions'}</h3>
          <span className="cua-badge">{platform}</span>
        </div>

        {sysError && (
          <div className="cua-error-banner" role="alert" data-testid="cua-system-error">
            <AlertTriangle size={14} />
            <span>{sysError}</span>
            <button type="button" onClick={refreshAll}>
              {zh ? '重试' : 'Retry'}
            </button>
          </div>
        )}

        {(sysPerms?.helper_error || sysPerms?.recovery_guidance) && (
          <div className="cua-warning-banner" data-testid="cua-helper-warning">
            <AlertTriangle size={14} />
            <div>
              {sysPerms.helper_error && <div>{zh ? '桌面辅助进程不可用。' : 'The desktop helper is unavailable.'}</div>}
              {sysPerms.recovery_guidance && (
                <div className="cua-muted">
                  {platform === 'unsupported' && zh
                    ? '请在桌面应用中打开电脑操作。'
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
                  ? zh
                    ? '辅助功能 (Accessibility)'
                    : 'Accessibility'
                  : zh
                    ? '屏幕录制 (Screen Recording)'
                    : 'Screen Recording';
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
                      {statusBadgeLabel(permStatus, zh)}
                    </span>
                    {permStatus !== 'granted' && (
                      <button
                        type="button"
                        onClick={() => void handleRequestPerm(perm)}
                        disabled={!sysPerms?.helper_available || busyAction !== null}
                        data-testid={`cua-request-${perm}`}
                      >
                        {zh ? '请求权限' : 'Request permission'}
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => void handleOpenSettings(perm)}
                      disabled={!sysPerms?.helper_available || busyAction !== null}
                      data-testid={`cua-open-settings-${perm}`}
                    >
                      <ExternalLink size={13} />
                      <span>{zh ? '打开系统设置' : 'Open settings'}</span>
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : platform === 'windows' ? (
          <div className="cua-windows-status" data-testid="cua-windows-guidance">
            <p>
              {zh
                ? 'Windows 使用 UI Automation 与窗口捕获。请保持桌面处于解锁状态，并以标准用户权限运行目标应用。'
                : 'Windows uses UI Automation and window capture. Keep the desktop unlocked and run target applications at standard privilege.'}
            </p>
            <ul>
              <li>
                {zh ? '桌面锁定：' : 'Desktop locked: '}
                {String(sysPerms?.desktop_locked ?? statusBadgeLabel('unknown', zh))}
              </li>
              <li>
                {zh ? '窗口捕获可用：' : 'Window capture available: '}
                {String(sysPerms?.capture_available ?? statusBadgeLabel('unknown', zh))}
              </li>
              <li>
                {zh ? '管理员权限提升：' : 'Elevated session: '}
                {String(sysPerms?.elevated ?? statusBadgeLabel('unknown', zh))}
              </li>
            </ul>
          </div>
        ) : platform !== 'unsupported' && (
          <div className="cua-generic-status" data-testid="cua-generic-status">
            <p>
              {zh
                ? `当前提供程序：${status?.provider_name ?? '未注册'}，辅助进程状态：${sysPerms?.helper_available ? '已连接' : '未连接'}`
                : `Active provider: ${status?.provider_name ?? 'none'}, helper status: ${sysPerms?.helper_available ? 'connected' : 'unavailable'}`}
            </p>
          </div>
        )}
      </section>

      {/* Preferences Section */}
      <section className="cua-card" data-testid="cua-preferences">
        <div className="cua-card-header">
          <Keyboard size={16} />
          <h3>{zh ? '偏好设置' : 'Preferences'}</h3>
        </div>
        {inputError && <div className="cua-error-banner" role="alert">{inputError}</div>}
        <label className="cua-toggle-row">
          <div>
            <div className="cua-toggle-title">
              {zh
                ? '允许请求使用系统鼠标和键盘'
                : 'Allow requests to use the system mouse and keyboard'}
            </div>
            <div className="cua-muted">
              {zh
                ? '默认关闭。开启后，模型可请求使用系统键鼠输入。'
                : 'Off by default. This policy lets the model request system input.'}
            </div>
            {sysPerms?.helper_available && !helperSupportsInput && (
              <div className="cua-muted">
                {zh
                  ? '当前助手不支持系统键鼠输入。即使已保存允许策略，系统键鼠也不可用。'
                  : 'This helper does not support system input. A saved policy cannot enable it.'}
              </div>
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
          <h3>{zh ? '已保存的应用权限' : 'Saved application permissions'}</h3>
        </div>

        {apps?.persistence_available && savedRows.length > 0 && (
          <p className="cua-muted">
            {zh
              ? `已允许 ${apps.grants.length} · 已拒绝 ${apps.refusals.length}`
              : `${apps.grants.length} allowed · ${apps.refusals.length} denied`}
          </p>
        )}

        {appsError && (
          <div className="cua-error-banner" role="alert">
            <AlertTriangle size={14} />
            <span>{appsError}</span>
          </div>
        )}

        {apps?.persistence_available ? (
          <ApplicationDecisionEditor
            zh={zh}
            busy={busyAction !== null}
            checked={checked} onDecision={handleDecision}
          />
        ) : apps && (
          <p className="cua-muted">
            {zh ? '只能在桌面应用中保存授权。' : 'Saved permissions are only available in the desktop app.'}
          </p>
        )}

        {apps?.persistence_available && savedRows.length === 0 ? (
          <p className="cua-muted" data-testid="cua-saved-empty">
            {zh
              ? '暂无已保存的“始终允许”或“始终拒绝”应用记录。仅限当前会话的授权不会显示在此处。'
              : 'No saved Always-allow or Always-deny application decisions yet. Session-only grants are omitted.'}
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
                          <span>{zh ? '始终允许' : 'Always allow'}</span>
                        </>
                      ) : (
                        <>
                          <AlertTriangle size={12} />
                          <span>{zh ? '始终拒绝' : 'Always deny'}</span>
                        </>
                      )}
                    </span>
                    <button
                      type="button"
                      onClick={() => void handleAskAgain(row)}
                      disabled={busyAction !== null}
                      data-testid={`cua-ask-again-${row.id}`}
                    >
                      {zh ? '重新询问' : 'Ask again'}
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
