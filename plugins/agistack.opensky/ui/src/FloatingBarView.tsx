import type React from 'react';
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  ExternalLink,
  Lock,
  Mic,
  MicOff,
  OctagonAlert,
  RotateCcw,
  Send,
  ShieldAlert,
  Sparkles,
  X,
} from 'lucide-react';
import {
  useI18n,
  usePluginScope,
  type ClientPluginViewProps,
  type PluginSlotProps,
} from '@agistack/plugin-ui-sdk';
import type { OpenskyBadgeDto } from '@agistack/opensky-contracts/generated/OpenskyBadgeDto';
import type { OpenskyStatusDto } from '@agistack/opensky-contracts/generated/OpenskyStatusDto';
import type { OpenskyStreamEvent } from '@agistack/opensky-contracts/generated/OpenskyStreamEvent';
import type { RiskCostDto } from '@agistack/opensky-contracts/generated/RiskCostDto';

import { translateOpensky, type OpenskyI18nKey } from './locale';
import {
  controlVoice,
  extractOpenskyErrorCode,
  fetchStatus,
  formatOpenskyError,
  getSurfaceBarBridge,
  submitCommand,
  triggerEmergencyStop,
  useOpenskyStream,
} from './openskyApi';

interface PendingConsent {
  requestId: string;
  title: string;
  summary: string;
  riskCost: RiskCostDto;
  needsHand: boolean;
}

interface TroubleState {
  code: string;
  message: string;
}

interface VoiceSetupGuidance {
  message: string;
  hint: string;
}

const WAVEFORM_WEIGHTS = [0.45, 0.72, 0.95, 1.0, 0.88, 0.65, 0.4] as const;

function modeLabelKey(mode: string): OpenskyI18nKey {
  switch (mode) {
    case 'listening':
      return 'opensky.bar.listening';
    case 'acting':
      return 'opensky.bar.working';
    case 'reply':
      return 'opensky.bar.done';
    case 'learning':
      return 'opensky.bar.learning';
    case 'trouble':
      return 'opensky.bar.trouble';
    default:
      return 'opensky.bar.ready';
  }
}

function modePillClass(mode: string): string {
  switch (mode) {
    case 'acting':
    case 'listening':
      return 'pill ok';
    case 'trouble':
      return 'pill err';
    case 'learning':
      return 'pill warn';
    case 'reply':
      return 'pill neutral';
    default:
      return 'pill';
  }
}

export function FloatingBarView({
  sdk,
  host,
}: Partial<ClientPluginViewProps> & Pick<ClientPluginViewProps, 'sdk'>): React.JSX.Element {
  const { locale: scopeLocale } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const activeLocale = scopeLocale || i18nLocale || 'en';
  const tr = useCallback(
    (key: OpenskyI18nKey, params?: Record<string, string | number>) =>
      translateOpensky(key, activeLocale, t, params),
    [activeLocale, t],
  );

  const [status, setStatus] = useState<OpenskyStatusDto | null>(null);
  const [input, setInput] = useState('');
  const [lastCommand, setLastCommand] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [voiceBusy, setVoiceBusy] = useState(false);
  const [voiceStreamActive, setVoiceStreamActive] = useState(false);
  const [voiceRms, setVoiceRms] = useState(0);
  const [voiceMuted, setVoiceMuted] = useState(false);
  const [voiceSetup, setVoiceSetup] = useState<VoiceSetupGuidance | null>(null);
  const [resetNextSession, setResetNextSession] = useState(false);
  const [replyText, setReplyText] = useState<string | null>(null);
  const [transcript, setTranscript] = useState<string | null>(null);
  const transcriptIsFinalRef = useRef(true);
  const [actionDetail, setActionDetail] = useState<string | null>(null);
  const [trouble, setTrouble] = useState<TroubleState | null>(null);
  const [consent, setConsent] = useState<PendingConsent | null>(null);
  const [badges, setBadges] = useState<OpenskyBadgeDto[]>([]);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void fetchStatus(sdk)
      .then((next) => {
        if (active) {
          setStatus(next);
          setVoiceStreamActive(next.voice_active);
          if (next.realtime_bound) {
            setVoiceSetup(null);
          }
        }
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [sdk]);

  const handleStreamEvent = useCallback((event: OpenskyStreamEvent) => {
    switch (event.kind) {
      case 'status':
        setStatus(event.status);
        setVoiceStreamActive(event.status.voice_active);
        if (event.status.realtime_bound) {
          setVoiceSetup(null);
        }
        if (!event.status.voice_active) {
          setVoiceRms(0);
          setVoiceMuted(false);
        }
        if (event.status.mode === 'acting') {
          setTrouble(null);
        } else if (event.status.mode === 'trouble') {
          setTrouble((prev) => prev ?? { code: 'TROUBLE', message: 'Action could not complete.' });
        }
        break;
      case 'note':
        setReplyText(event.text);
        setTrouble(null);
        break;
      case 'transcript':
        if (event.is_final) {
          transcriptIsFinalRef.current = true;
          setTranscript(event.text);
        } else {
          const startFresh = transcriptIsFinalRef.current;
          transcriptIsFinalRef.current = false;
          setTranscript((prev) => (startFresh || !prev ? event.text : `${prev}${event.text}`));
        }
        break;
      case 'voice_level':
        setVoiceStreamActive(event.active);
        setVoiceRms(event.active ? Math.max(0, Math.min(1, event.rms)) : 0);
        setVoiceMuted(event.muted);
        break;
      case 'action_proposed':
        setActionDetail(event.proposal || event.action.effect);
        break;
      case 'action_completed':
        setActionDetail(
          event.detail
            ? `${event.action}: ${event.detail}`
            : `${event.action} (${event.ok ? 'ok' : 'failed'})`,
        );
        break;
      case 'consent_required':
        setVoiceMuted(true);
        setConsent({
          requestId: event.request_id,
          title: event.title,
          summary: event.summary,
          riskCost: event.risk_cost,
          needsHand: event.needs_hand,
        });
        break;
      case 'consent_resolved':
        setVoiceMuted(false);
        setConsent((prev) => (prev?.requestId === event.request_id ? null : prev));
        break;
      case 'badges_updated':
        setBadges(event.badges);
        break;
      case 'workflow_progress':
        setActionDetail(
          `${event.workflow_id}: ${event.step_index + 1}/${event.total_steps} (${event.status})`,
        );
        break;
      case 'error':
        setTrouble({ code: event.code, message: event.message });
        break;
    }
  }, []);

  useOpenskyStream(sdk, handleStreamEvent);

  const voiceActive = Boolean(status?.voice_active || voiceStreamActive);
  const effectiveVoiceMuted = Boolean(voiceMuted || consent);
  const hasExpandedSheet = Boolean(
    replyText ||
      trouble ||
      consent ||
      voiceSetup ||
      voiceActive ||
      transcript ||
      actionDetail ||
      badges.length > 0 ||
      notice,
  );

  useEffect(() => {
    const bridge = getSurfaceBarBridge();
    if (!bridge?.resize) return;
    const height = trouble || consent || voiceSetup ? 236 : hasExpandedSheet ? 168 : 76;
    void Promise.resolve(bridge.resize(620, height)).catch(() => undefined);
  }, [hasExpandedSheet, trouble, consent, voiceSetup]);

  const sendCommandText = useCallback(
    async (rawText: string) => {
      const trimmed = rawText.trim();
      if (!trimmed || submitting) return;
      setSubmitting(true);
      setTrouble(null);
      setNotice(null);
      setLastCommand(trimmed);
      const shouldReset = resetNextSession;

      try {
        const resp = await submitCommand(sdk, {
          text: trimmed,
          locale: activeLocale,
          source: 'floating_bar',
          session_id: shouldReset ? 'new' : null,
          display_id: status?.selected_display_id ?? null,
          window_only: null,
        });
        if (!resp.handled_locally) {
          setResetNextSession(false);
        }
        setInput('');
        if (resp.handled_locally) {
          setReplyText(resp.message);
        } else if (resp.status === 'acting') {
          setActionDetail(resp.message || trimmed);
          setStatus((prev) => (prev ? { ...prev, active: true, mode: 'acting' } : prev));
        } else if (resp.message) {
          setReplyText(resp.message);
        }
      } catch (err) {
        setTrouble({
          code: extractOpenskyErrorCode(err) ?? 'COMMAND_ERROR',
          message: formatOpenskyError(err, tr),
        });
      } finally {
        setSubmitting(false);
      }
    },
    [activeLocale, resetNextSession, sdk, status?.selected_display_id, submitting, tr],
  );

  const handleToggleVoice = async (): Promise<void> => {
    if (voiceBusy) return;
    setVoiceBusy(true);
    setTrouble(null);
    setNotice(null);
    try {
      if (voiceActive) {
        await controlVoice(sdk, {
          action: 'stop',
          locale: activeLocale,
          display_id: status?.selected_display_id ?? null,
          window_only: null,
        });
        setVoiceStreamActive(false);
        setVoiceRms(0);
        setVoiceMuted(false);
        setStatus((prev) =>
          prev ? { ...prev, voice_active: false, active: false, mode: 'idle' } : prev,
        );
      } else {
        const resp = await controlVoice(sdk, {
          action: 'start',
          locale: activeLocale,
          display_id: status?.selected_display_id ?? null,
          window_only: null,
        });
        if (resp.needs_realtime_model) {
          setVoiceSetup({
            message: resp.message,
            hint: resp.setup_hint || tr('opensky.bar.voiceSetupHint'),
          });
          setVoiceStreamActive(false);
          setVoiceRms(0);
        } else if (resp.active) {
          setVoiceSetup(null);
          setVoiceStreamActive(true);
          setStatus((prev) =>
            prev
              ? {
                  ...prev,
                  voice_active: true,
                  realtime_bound: true,
                  active: true,
                  mode: 'listening',
                }
              : prev,
          );
        }
      }
    } catch (err) {
      setTrouble({
        code: extractOpenskyErrorCode(err) ?? 'VOICE_ERROR',
        message: formatOpenskyError(err, tr),
      });
    } finally {
      setVoiceBusy(false);
    }
  };

  const handleInterruptVoice = async (): Promise<void> => {
    if (voiceBusy || !voiceActive) return;
    try {
      await controlVoice(sdk, {
        action: 'interrupt',
        locale: activeLocale,
        display_id: status?.selected_display_id ?? null,
        window_only: null,
      });
    } catch (err) {
      setTrouble({
        code: extractOpenskyErrorCode(err) ?? 'VOICE_INTERRUPT_ERROR',
        message: formatOpenskyError(err, tr),
      });
    }
  };

  const handleSubmit = (e: React.FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    void sendCommandText(input);
  };

  const handleNewSession = (): void => {
    if (voiceActive) {
      void controlVoice(sdk, {
        action: 'stop',
        locale: activeLocale,
        display_id: status?.selected_display_id ?? null,
        window_only: null,
      }).catch(() => undefined);
    }
    setResetNextSession(true);
    setReplyText(null);
    setTrouble(null);
    setVoiceSetup(null);
    setVoiceStreamActive(false);
    setVoiceRms(0);
    setVoiceMuted(false);
    transcriptIsFinalRef.current = true;
    setTranscript(null);
    setActionDetail(null);
    setConsent(null);
    setBadges([]);
    setNotice(tr('opensky.bar.newSessionReady'));
    setStatus((prev) =>
      prev ? { ...prev, active: false, voice_active: false, mode: 'idle' } : prev,
    );
  };

  const handleEmergencyStop = async (): Promise<void> => {
    if (stopping) return;
    setStopping(true);
    setTrouble(null);
    setVoiceSetup(null);
    try {
      const res = await triggerEmergencyStop(sdk);
      if (res.status) setStatus(res.status);
      else setStatus((prev) => (prev ? { ...prev, active: false, voice_active: false, mode: 'idle' } : prev));
      setVoiceStreamActive(false);
      setVoiceRms(0);
      setVoiceMuted(false);
      setConsent(null);
      setActionDetail(null);
      setNotice(tr('opensky.bar.stopped'));
    } catch (err) {
      setTrouble({
        code: extractOpenskyErrorCode(err) ?? 'STOP_ERROR',
        message: formatOpenskyError(err, tr),
      });
    } finally {
      setStopping(false);
    }
  };

  const handleOpenWorkbench = (): void => {
    const bridge = getSurfaceBarBridge();
    void Promise.resolve(bridge?.focusMain?.()).catch(() => undefined);
    sdk.ui.navigate('agistack.opensky:opensky-workbench');
  };

  const handleOpenSettings = (): void => {
    const bridge = getSurfaceBarBridge();
    void Promise.resolve(bridge?.focusMain?.()).catch(() => undefined);
    if (host?.onOpenSettings) {
      host.onOpenSettings();
    } else {
      sdk.ui.navigate('agistack.llm-router:llm-settings');
    }
  };

  const handleHide = (): void => {
    if (host?.onCloseView) {
      host.onCloseView();
      return;
    }
    void Promise.resolve(getSurfaceBarBridge()?.hide?.()).catch(() => undefined);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLElement>): void => {
    if (e.key !== 'Escape') return;
    if (trouble) {
      setTrouble(null);
      return;
    }
    if (voiceSetup) {
      setVoiceSetup(null);
      return;
    }
    if (replyText) {
      setReplyText(null);
      return;
    }
    handleHide();
  };

  const mode = status?.mode ?? (voiceActive ? 'listening' : 'idle');

  return (
    <section
      className="opensky-bar-shell"
      data-testid="opensky-floating-bar"
      aria-label={tr('opensky.title')}
      onKeyDown={handleKeyDown}
    >
      <div className="opensky-bar-row">
        <div className="opensky-bar-brand">
          <Sparkles size={15} />
          <span
            className={modePillClass(mode)}
            data-testid="opensky-bar-mode"
          >
            {tr(modeLabelKey(mode))}
          </span>
          {status?.window_locked && (
            <span className="pill warn" data-testid="opensky-bar-window-lock">
              <Lock size={11} />
              {status.locked_window_title || tr('opensky.bar.windowLocked')}
            </span>
          )}
        </div>

        <form
          className="opensky-bar-form"
          data-testid="opensky-bar-form"
          onSubmit={handleSubmit}
        >
          <input
            type="text"
            className="text-input opensky-bar-input"
            data-testid="opensky-bar-input"
            value={input}
            onChange={(e) => setInput(e.target.value)}
            placeholder={tr('opensky.bar.placeholder')}
            disabled={submitting}
            aria-label={tr('opensky.bar.placeholder')}
          />
          <button
            type="submit"
            className="btn primary sm"
            data-testid="opensky-bar-submit"
            disabled={submitting || !input.trim()}
          >
            <Send size={13} />
            {tr('opensky.bar.send')}
          </button>
        </form>

        <div className="opensky-bar-actions">
          <button
            type="button"
            className={voiceActive ? 'btn primary sm' : 'btn ghost sm'}
            data-testid="opensky-voice-toggle-btn"
            aria-pressed={voiceActive}
            disabled={voiceBusy || stopping}
            onClick={() => void handleToggleVoice()}
            title={voiceActive ? tr('opensky.bar.voiceStop') : tr('opensky.bar.voiceStart')}
          >
            {voiceActive ? <MicOff size={13} /> : <Mic size={13} />}
            {voiceActive ? tr('opensky.bar.voiceStop') : tr('opensky.bar.voiceStart')}
          </button>
          <button
            type="button"
            className="btn ghost sm"
            data-testid="opensky-new-session-btn"
            onClick={handleNewSession}
            title={tr('opensky.bar.newSession')}
          >
            <RotateCcw size={13} />
            {tr('opensky.bar.newSession')}
          </button>
          <button
            type="button"
            className="btn danger sm"
            data-testid="opensky-emergency-stop-btn"
            disabled={stopping}
            onClick={() => void handleEmergencyStop()}
          >
            <OctagonAlert size={13} />
            {stopping ? tr('opensky.bar.stopping') : tr('opensky.bar.stop')}
          </button>
          <button
            type="button"
            className="btn ghost sm"
            data-testid="opensky-open-workbench-btn"
            onClick={handleOpenWorkbench}
            title={tr('opensky.bar.openWorkbench')}
          >
            <ExternalLink size={13} />
          </button>
          <button
            type="button"
            className="btn ghost sm"
            data-testid="opensky-hide-bar-btn"
            onClick={handleHide}
            aria-label={tr('opensky.bar.hide')}
          >
            <X size={13} />
          </button>
        </div>
      </div>

      {(voiceActive || transcript) && (
        <div className="opensky-bar-strip" data-testid="opensky-transcript-strip">
          <div className="opensky-inline-title">
            <span className={effectiveVoiceMuted ? 'pill warn' : 'pill ok'}>
              {effectiveVoiceMuted ? tr('opensky.bar.voiceMuted') : tr('opensky.bar.listening')}
            </span>
            {voiceActive && (
              <div
                className="opensky-voice-waveform"
                data-testid="opensky-voice-waveform"
                role="meter"
                aria-label={tr('opensky.bar.listening')}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(voiceRms * 100)}
              >
                {WAVEFORM_WEIGHTS.map((weight, idx) => {
                  const heightPx = Math.max(4, Math.min(18, Math.round(4 + voiceRms * weight * 14)));
                  return (
                    <span
                      key={idx}
                      className="opensky-voice-bar"
                      style={{ height: `${heightPx}px` }}
                    />
                  );
                })}
              </div>
            )}
            {transcript && <span>{transcript}</span>}
          </div>
          {voiceActive && (
            <button
              type="button"
              className="btn ghost sm"
              data-testid="opensky-voice-interrupt-btn"
              onClick={() => void handleInterruptVoice()}
            >
              {tr('opensky.bar.voiceInterrupt')}
            </button>
          )}
        </div>
      )}

      {voiceSetup && (
        <div
          className="opensky-voice-setup"
          role="status"
          data-testid="opensky-voice-setup-guidance"
        >
          <div className="opensky-consent-header">
            <MicOff size={15} />
            <strong>{tr('opensky.bar.voiceSetupTitle')}</strong>
          </div>
          <p>{voiceSetup.message}</p>
          <p className="opensky-muted">{voiceSetup.hint}</p>
          <div className="opensky-trouble-actions">
            <button
              type="button"
              className="btn sm"
              data-testid="opensky-voice-open-settings-btn"
              onClick={handleOpenSettings}
            >
              {tr('opensky.bar.openSettings')}
            </button>
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => setVoiceSetup(null)}
            >
              {tr('opensky.bar.dismiss')}
            </button>
          </div>
        </div>
      )}

      {actionDetail && mode === 'acting' && (
        <div className="opensky-bar-strip" data-testid="opensky-acting-strip">
          <span className="status-dot active" />
          <span className="mono">{actionDetail}</span>
        </div>
      )}

      {consent && (
        <div className="opensky-consent-banner" role="alert" data-testid="opensky-consent-banner">
          <div className="opensky-consent-header">
            <ShieldAlert size={15} />
            <strong>{consent.title}</strong>
            <span className="pill warn">{consent.riskCost}</span>
          </div>
          <p>{consent.summary}</p>
          {consent.needsHand && (
            <p className="opensky-hand-warning">{tr('opensky.consent.handRequired')}</p>
          )}
        </div>
      )}

      {replyText && !trouble && (
        <div className="opensky-reply-panel" role="status" data-testid="opensky-reply-panel">
          <span className="opensky-reply-text">{replyText}</span>
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => setReplyText(null)}
          >
            {tr('opensky.bar.dismiss')}
          </button>
        </div>
      )}

      {trouble && (
        <div className="opensky-trouble-sheet" role="alert" data-testid="opensky-trouble-sheet">
          <div className="opensky-trouble-header">
            <AlertTriangle size={15} />
            <strong>{tr('opensky.bar.troubleTitle')}</strong>
            <span className="pill err mono">{trouble.code}</span>
          </div>
          <p className="opensky-trouble-message">{trouble.message}</p>
          <div className="opensky-trouble-actions">
            {lastCommand && (
              <button
                type="button"
                className="btn sm"
                data-testid="opensky-trouble-retry-btn"
                onClick={() => void sendCommandText(lastCommand)}
              >
                {tr('opensky.bar.retry')}
              </button>
            )}
            <button
              type="button"
              className="btn sm"
              onClick={handleOpenWorkbench}
            >
              {tr('opensky.bar.openWorkbench')}
            </button>
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => setTrouble(null)}
            >
              {tr('opensky.bar.dismiss')}
            </button>
          </div>
        </div>
      )}

      {badges.length > 0 && (
        <div className="opensky-badges-strip" data-testid="opensky-bar-badges">
          {badges.slice(0, 12).map((badge) => (
            <button
              key={badge.control_ref}
              type="button"
              className="btn sm"
              onClick={() => void sendCommandText(`/badges click ${badge.number}`)}
            >
              <span className="count-badge">{badge.number}</span>
              <span>{badge.label}</span>
            </button>
          ))}
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => void sendCommandText('/badges hide')}
          >
            {tr('opensky.bar.hideBadges')}
          </button>
        </div>
      )}

      {notice && !trouble && (
        <div className="opensky-bar-notice" role="status" data-testid="opensky-bar-notice">
          {notice}
        </div>
      )}
    </section>
  );
}

export function OpenskyHeaderAction({
  sdk,
  open,
}: Pick<PluginSlotProps, 'sdk' | 'open'>): React.JSX.Element {
  const { locale: scopeLocale } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const label = translateOpensky('opensky.header.label', scopeLocale || i18nLocale || 'en', t);
  const handleClick = (): void => {
    if (open) {
      open();
    } else {
      sdk.ui.navigate('agistack.opensky:opensky-workbench');
    }
  };
  return (
    <button
      type="button"
      className="btn ghost sm"
      data-testid="opensky-header-action"
      aria-label={label}
      title={label}
      onClick={handleClick}
    >
      <Sparkles size={15} />
      <span>Opensky</span>
    </button>
  );
}
