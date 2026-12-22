import React, { useEffect, useRef, useState } from 'react';

import { useI18n, type I18nKey } from '@/i18n/localeRuntime';
import type {
  DesktopUpdateErrorCode,
  DesktopUpdatePreferences,
  DesktopUpdateState,
  DesktopUpdateTrack,
  DesktopUpdaterBridge,
} from '@/types/desktop';

const ERROR_KEYS: Record<DesktopUpdateErrorCode, I18nKey> = {
  network_error: 'update.error.network_error',
  verification_failed: 'update.error.verification_failed',
  signature_unsupported: 'update.error.signature_unsupported',
  download_failed: 'update.error.download_failed',
  no_published_release: 'update.error.no_published_release',
  install_failed: 'update.error.install_failed',
};

const formatVersion = (v: string): string => (v.startsWith('v') ? v : `v${v}`);
const formatMegabytes = (bytes: number): string => `${(Math.max(0, bytes) / (1024 * 1024)).toFixed(1)} MB`;
const formatSpeed = (bps: number): string => {
  const safe = Math.max(0, bps);
  return safe >= 1024 * 1024 ? `${(safe / (1024 * 1024)).toFixed(1)} MB/s` : `${Math.round(safe / 1024)} KB/s`;
};

function resolveStatusPill(
  state: DesktopUpdateState,
  t: ReturnType<typeof useI18n>['t'],
): { label: string; tone: '' | 'neutral' | 'ok' | 'warn' | 'err' } {
  if (state.capability === 'disabled' || state.phase === 'unsupported') return { label: t('update.status.disabled'), tone: '' };
  if (state.phase === 'checking') return { label: t('update.status.checking'), tone: 'neutral' };
  if (state.phase === 'downloading') return { label: t('update.status.downloading', { percent: Math.round(state.progress?.percent ?? 0) }), tone: 'neutral' };
  if (state.phase === 'downloaded') return { label: t('update.status.ready'), tone: 'ok' };
  if (state.phase === 'available') return { label: t('update.status.available'), tone: 'warn' };
  if (state.phase === 'error') return { label: t('update.status.error'), tone: 'err' };
  if (state.phase === 'idle' && state.capability === 'notify-only') return { label: t('update.status.notifyOnly'), tone: '' };
  return { label: t('update.status.upToDate'), tone: 'ok' };
}

function resolvePrimaryAction(
  state: DesktopUpdateState,
  updater: DesktopUpdaterBridge,
  t: ReturnType<typeof useI18n>['t'],
  runWithStateResult: (fn: () => Promise<DesktopUpdateState>) => void,
): { label: string; primary?: boolean; disabled?: boolean; onClick?: () => void } | null {
  if (state.phase === 'downloaded') {
    return { label: t('update.action.restart'), primary: true, onClick: () => void updater.installAndRestart().catch(() => {}) };
  }
  if (state.phase === 'available' && state.capability === 'notify-only') {
    return { label: t('update.action.openRelease'), primary: true, onClick: () => void updater.openReleasePage().catch(() => {}) };
  }
  if (state.phase === 'available' && state.capability === 'auto') {
    return { label: t('update.action.download'), primary: true, onClick: () => runWithStateResult(() => updater.downloadUpdate()) };
  }
  if (state.phase === 'checking' || state.phase === 'downloading') {
    return { label: t(state.phase === 'checking' ? 'update.action.checking' : 'update.action.downloading'), disabled: true };
  }
  if (state.capability !== 'disabled' && state.phase !== 'unsupported') {
    return { label: t('update.action.check'), onClick: () => runWithStateResult(() => updater.checkForUpdates()) };
  }
  return null;
}

export function DesktopUpdateCard(): React.JSX.Element | null {
  const { locale, t, formatRelativeTime } = useI18n();
  const updater = typeof window !== 'undefined' ? window.agistackDesktop?.updater : undefined;
  const [state, setState] = useState<DesktopUpdateState | null>(null);
  const [busyPref, setBusyPref] = useState(false);
  const mountedRef = useRef(true);
  const pushSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    if (!updater) { setState(null); return; }
    let cancelled = false;
    const initSeq = pushSeqRef.current;
    const unsubscribe = updater.onStateChange((next) => {
      if (!cancelled) {
        pushSeqRef.current += 1;
        setState(next);
      }
    });
    void updater.getState().then((initial) => {
      if (!cancelled && pushSeqRef.current === initSeq) setState(initial);
    }).catch(() => {});
    return () => { cancelled = true; mountedRef.current = false; unsubscribe(); };
  }, [updater]);

  if (!updater || !state) return null;

  const isDisabled = state.capability === 'disabled' || state.phase === 'unsupported';
  const isNotifyOnly = state.capability === 'notify-only';
  const pill = resolveStatusPill(state, t);
  const percent = Math.min(100, Math.max(0, state.progress?.percent ?? 0));
  const roundedPercent = Math.round(percent);
  const lastCheckedTs = state.lastCheckedAt ? Date.parse(state.lastCheckedAt) : Number.NaN;
  const lastCheckedLabel = Number.isFinite(lastCheckedTs)
    ? formatRelativeTime(lastCheckedTs) || new Date(lastCheckedTs).toLocaleString(locale)
    : null;

  const applyResult = (next: DesktopUpdateState | undefined, expectedSeq: number): void => {
    if (mountedRef.current && pushSeqRef.current === expectedSeq && next && typeof next === 'object') setState(next);
  };
  const runWithStateResult = (fn: () => Promise<DesktopUpdateState>): void => {
    const seq = pushSeqRef.current;
    void fn().then((next) => applyResult(next, seq)).catch(() => {});
  };
  const updatePref = (patch: Partial<DesktopUpdatePreferences>): void => {
    setBusyPref(true);
    void updater
      .setPreferences(patch)
      .then((updated) => {
        if (!mountedRef.current) return;
        setState((prev) =>
          prev
            ? { ...prev, preferences: updated && typeof updated === 'object' ? updated : { ...prev.preferences, ...patch } }
            : prev,
        );
      })
      .catch(() => {})
      .finally(() => { if (mountedRef.current) setBusyPref(false); });
  };

  const action = resolvePrimaryAction(state, updater, t, runWithStateResult);
  const versionHint =
    state.phase === 'downloaded' && state.downloadedVersion
      ? t('update.version.ready', { version: state.downloadedVersion })
      : state.phase === 'available' && state.availableVersion
        ? t('update.version.available', { version: state.availableVersion })
        : null;
  const showSecondaryRelease = Boolean(state.releaseUrl) && state.phase !== 'error' && !(state.phase === 'available' && isNotifyOnly);
  const errorDesc = t((state.errorCode ? ERROR_KEYS[state.errorCode] : undefined) ?? 'update.error.unknown');
  const toggleRows = [
    {
      key: 'autoCheck' as const, label: t('update.pref.autoCheck'), desc: t('update.pref.autoCheckDesc'),
      checked: state.preferences.autoCheck, disabled: isDisabled || busyPref, testId: 'desktop-update-autocheck-toggle',
    },
    {
      key: 'autoDownload' as const, label: t('update.pref.autoDownload'),
      desc: t(isNotifyOnly ? 'update.pref.autoDownloadNotifyOnly' : 'update.pref.autoDownloadDesc'),
      checked: state.preferences.autoDownload, disabled: isDisabled || isNotifyOnly || busyPref, testId: 'desktop-update-autodownload-toggle',
    },
  ];

  return (
    <section className="settings-group" data-testid="desktop-update-card">
      <h3 className="settings-group-title">{t('update.group.title')}</h3>
      <div className="settings-card">
        <div className="settings-row vertical">
          <div className="desktop-update-header">
            <div className="desktop-update-meta">
              <span className="settings-row-label">{t('update.version.label')}</span>
              <span className="desktop-update-version" data-testid="desktop-update-version">{formatVersion(state.currentVersion)}</span>
              <span className={pill.tone ? `pill ${pill.tone}` : 'pill'} data-testid="desktop-update-status">{pill.label}</span>
            </div>
            <div className="desktop-update-actions">
              {action && (
                <button type="button" className={action.primary ? 'btn primary sm' : 'btn sm'} disabled={action.disabled} onClick={action.onClick}>
                  {action.label}
                </button>
              )}
              {showSecondaryRelease && (
                <button type="button" className="btn ghost sm" onClick={() => void updater.openReleasePage().catch(() => {})}>
                  {t('update.action.openRelease')}
                </button>
              )}
            </div>
          </div>
          {(versionHint || lastCheckedLabel) && (
            <div className="desktop-update-subtext">
              {[versionHint, lastCheckedLabel ? t('update.lastChecked', { time: lastCheckedLabel }) : null].filter(Boolean).join(' · ')}
            </div>
          )}
          {state.phase === 'downloading' && (
            <div className="desktop-update-progress" data-testid="desktop-update-progress">
              <div
                className="desktop-update-progress-track"
                role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={roundedPercent}
                aria-label={t('update.status.downloading', { percent: roundedPercent })}
              >
                <div className="desktop-update-progress-fill" style={{ width: `${percent}%` }} />
              </div>
              <div className="desktop-update-progress-stats">
                <span>{roundedPercent}%</span>
                <span>
                  {t('update.progress.stats', {
                    transferred: formatMegabytes(state.progress?.transferred ?? 0),
                    total: formatMegabytes(state.progress?.total ?? 0),
                    speed: formatSpeed(state.progress?.bytesPerSecond ?? 0),
                  })}
                </span>
              </div>
            </div>
          )}
          {state.phase === 'error' && (
            <div className="desktop-update-error" role="alert" data-testid="desktop-update-error">
              <span>{errorDesc}</span>
              {state.errorMessage && <span className="desktop-update-error-detail">{state.errorMessage}</span>}
              {state.releaseUrl && (
                <div className="desktop-update-actions">
                  <button type="button" className="btn ghost sm" onClick={() => void updater.openReleasePage().catch(() => {})}>
                    {t('update.action.openRelease')}
                  </button>
                </div>
              )}
            </div>
          )}
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <span className="settings-row-label">{t('update.track.label')}</span>
            <span className="settings-row-desc">{t('update.track.desc')}</span>
          </div>
          <select
            aria-label={t('update.track.label')} className="select-input desktop-update-select"
            value={state.preferences.track} disabled={isDisabled || busyPref}
            onChange={(e) => updatePref({ track: e.target.value as DesktopUpdateTrack })}
            data-testid="desktop-update-track-select"
          >
            <option value="stable">{t('update.track.stable')}</option>
            <option value="beta">{t('update.track.beta')}</option>
          </select>
        </div>

        {toggleRows.map((row) => (
          <div className="settings-row" key={row.key}>
            <div className="settings-row-info">
              <span className="settings-row-label">{row.label}</span>
              <span className="settings-row-desc">{row.desc}</span>
            </div>
            <label className="toggle-switch">
              <input
                type="checkbox" role="switch" aria-label={row.label} checked={row.checked}
                disabled={row.disabled} onChange={(e) => updatePref({ [row.key]: e.target.checked })}
                data-testid={row.testId}
              />
              <span className="toggle-track" aria-hidden="true"><span className="toggle-thumb" /></span>
            </label>
          </div>
        ))}
      </div>
    </section>
  );
}
