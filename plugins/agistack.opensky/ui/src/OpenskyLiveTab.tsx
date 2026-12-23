import type React from 'react';
import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  Lock,
  OctagonAlert,
  RefreshCw,
  Sparkles,
  Unlock,
} from 'lucide-react';
import { useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { OpenskyBadgeDto } from '@agistack/opensky-contracts/generated/OpenskyBadgeDto';
import type { OpenskyStatusDto } from '@agistack/opensky-contracts/generated/OpenskyStatusDto';
import type { OpenskyStreamEvent } from '@agistack/opensky-contracts/generated/OpenskyStreamEvent';

import { translateOpensky, type OpenskyI18nKey } from './locale';
import {
  fetchStatus,
  fetchWindowLock,
  setWindowLock,
  submitCommand,
  triggerEmergencyStop,
  useOpenskyStream,
  type WindowLockResponse,
} from './openskyApi';

export interface OpenskyLiveTabProps {
  sdk: PluginUiSdk;
}

interface TimelineEntry {
  id: number;
  kind: string;
  summary: string;
}

const MAX_TIMELINE_ENTRIES = 25;

export function OpenskyLiveTab({ sdk }: OpenskyLiveTabProps): React.JSX.Element {
  const { locale: scopeLocale } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const activeLocale = scopeLocale || i18nLocale || 'en';
  const tr = useCallback(
    (key: OpenskyI18nKey, params?: Record<string, string | number>) =>
      translateOpensky(key, activeLocale, t, params),
    [activeLocale, t],
  );

  const [status, setStatus] = useState<OpenskyStatusDto | null>(null);
  const [windowLock, setWindowLockState] = useState<WindowLockResponse | null>(null);
  const [badges, setBadges] = useState<OpenskyBadgeDto[]>([]);
  const [timeline, setTimeline] = useState<TimelineEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const pushTimeline = useCallback((kind: string, summary: string) => {
    setTimeline((prev) => {
      const nextId = prev.length > 0 ? prev[0].id + 1 : 1;
      return [{ id: nextId, kind, summary }, ...prev].slice(0, MAX_TIMELINE_ENTRIES);
    });
  }, []);

  const loadSnapshot = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [nextStatus, nextLock] = await Promise.all([
        fetchStatus(sdk),
        fetchWindowLock(sdk).catch(() => null),
      ]);
      setStatus(nextStatus);
      if (nextLock) setWindowLockState(nextLock);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [sdk]);

  useEffect(() => {
    void loadSnapshot();
  }, [loadSnapshot]);

  const handleEvent = useCallback(
    (event: OpenskyStreamEvent) => {
      switch (event.kind) {
        case 'status':
          setStatus(event.status);
          setWindowLockState((prev) => ({
            window_locked: event.status.window_locked,
            window_id: event.status.window_locked ? prev?.window_id ?? null : null,
            title: event.status.locked_window_title,
          }));
          break;
        case 'note':
          pushTimeline('note', event.text);
          break;
        case 'transcript':
          pushTimeline('transcript', event.text);
          break;
        case 'voice_level':
          break;
        case 'action_proposed':
          pushTimeline('action', `${event.proposal} (${event.risk_cost})`);
          break;
        case 'action_completed':
          pushTimeline(
            'action',
            `${event.action}: ${event.ok ? 'ok' : 'failed'}${event.detail ? ` - ${event.detail}` : ''}`,
          );
          break;
        case 'consent_required':
          pushTimeline('consent', `${event.title} [${event.risk_cost}]`);
          break;
        case 'consent_resolved':
          pushTimeline('consent', event.approved ? 'Approved' : 'Denied');
          break;
        case 'badges_updated':
          setBadges(event.badges);
          break;
        case 'workflow_progress':
          pushTimeline(
            'workflow',
            `${event.workflow_id} ${event.step_index + 1}/${event.total_steps}: ${event.status}`,
          );
          break;
        case 'error':
          pushTimeline('error', `${event.code}: ${event.message}`);
          break;
      }
    },
    [pushTimeline],
  );

  useOpenskyStream(sdk, handleEvent);

  const handleToggleWindowLock = async (): Promise<void> => {
    setError(null);
    setNotice(null);
    try {
      const locked = windowLock?.window_locked ?? status?.window_locked ?? false;
      const next = await setWindowLock(sdk, locked ? { release: true } : { lock: true });
      setWindowLockState(next);
      setStatus((prev) =>
        prev
          ? {
              ...prev,
              window_locked: next.window_locked,
              locked_window_title: next.title,
            }
          : prev,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleEmergencyStop = async (): Promise<void> => {
    if (stopping) return;
    setStopping(true);
    setError(null);
    setNotice(null);
    try {
      const res = await triggerEmergencyStop(sdk);
      if (res.status) setStatus(res.status);
      setNotice(tr('opensky.bar.stopped'));
      pushTimeline('stop', tr('opensky.bar.stopped'));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setStopping(false);
    }
  };

  const handleClickBadge = async (num: number): Promise<void> => {
    try {
      await submitCommand(sdk, {
        text: `/badges click ${num}`,
        locale: activeLocale,
        source: 'live_tab',
        session_id: null,
        display_id: status?.selected_display_id ?? null,
        window_only: null,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const isLocked = windowLock?.window_locked ?? status?.window_locked ?? false;
  const lockedTitle = windowLock?.title ?? status?.locked_window_title ?? '';

  return (
    <div className="opensky-live-root" data-testid="opensky-live-tab">
      <div className="opensky-live-header">
        <div className="opensky-inline-title">
          <Sparkles size={15} />
          <strong>{tr('opensky.live.title')}</strong>
          <span className={status?.active ? 'pill ok' : 'pill'}>
            {status?.mode ?? 'idle'}
          </span>
        </div>
        <div className="opensky-row-actions">
          <button
            type="button"
            className="btn sm"
            disabled={loading || stopping}
            onClick={() => void loadSnapshot()}
          >
            <RefreshCw size={12} />
            {tr('opensky.workbench.refresh')}
          </button>
          <button
            type="button"
            className="btn danger sm"
            data-testid="opensky-live-stop-btn"
            disabled={stopping}
            onClick={() => void handleEmergencyStop()}
          >
            <OctagonAlert size={12} />
            {stopping ? tr('opensky.bar.stopping') : tr('opensky.bar.stop')}
          </button>
        </div>
      </div>

      {notice && (
        <div className="opensky-notice" role="status" data-testid="opensky-live-notice">
          {notice}
        </div>
      )}
      {error && (
        <div className="opensky-error" role="alert" data-testid="opensky-live-error">
          {error}
        </div>
      )}

      <section className="opensky-live-card" data-testid="opensky-live-window-lock">
        <div className="opensky-card-header">
          <div className="opensky-inline-title">
            {isLocked ? <Lock size={14} /> : <Unlock size={14} />}
            <strong>{tr('opensky.live.windowLock')}</strong>
          </div>
          <button
            type="button"
            className="btn sm"
            data-testid="opensky-live-window-lock-toggle"
            onClick={() => void handleToggleWindowLock()}
          >
            {isLocked ? tr('opensky.live.releaseLock') : tr('opensky.live.lockWindow')}
          </button>
        </div>
        <p className="opensky-muted">
          {isLocked
            ? tr('opensky.live.lockedTo', { title: lockedTitle || 'Active window' })
            : tr('opensky.live.unlocked')}
        </p>
      </section>

      <section className="opensky-live-card mono">
        <div>
          Model: <strong>{status?.active_model ?? 'offline-local'}</strong>
        </div>
        <div>
          Voice: <strong>{status?.active_realtime_model ?? 'off'}</strong>
        </div>
        <div>
          Display: <strong>{status?.selected_display_id ?? 'primary'}</strong>
        </div>
      </section>

      {badges.length > 0 && (
        <section className="opensky-live-card" data-testid="opensky-live-badges">
          <div className="opensky-card-header">
            <strong>{tr('opensky.live.badges')}</strong>
            <span className="count-badge">{badges.length}</span>
          </div>
          <div className="opensky-badges-strip">
            {badges.slice(0, 16).map((badge) => (
              <button
                key={badge.control_ref}
                type="button"
                className="btn sm"
                onClick={() => void handleClickBadge(badge.number)}
              >
                <span className="count-badge">{badge.number}</span>
                <span>{badge.label}</span>
              </button>
            ))}
          </div>
        </section>
      )}

      <section className="opensky-live-card" data-testid="opensky-live-timeline">
        <div className="opensky-card-header">
          <div className="opensky-inline-title">
            <Activity size={14} />
            <strong>{tr('opensky.live.timeline')}</strong>
          </div>
        </div>
        {timeline.length === 0 ? (
          <p className="opensky-muted">{tr('opensky.live.emptyTimeline')}</p>
        ) : (
          <ul className="opensky-timeline-list">
            {timeline.map((item) => (
              <li key={item.id} className="opensky-timeline-item">
                <span className="pill">{item.kind}</span>
                <span>{item.summary}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
