import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { Radio, Trash2 } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { denied } from './access';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ConfigureRealtimeModelRequest } from '@agistack/llm-router-contracts/generated/ConfigureRealtimeModelRequest';
import type { RealtimeModelStatusDto } from '@agistack/llm-router-contracts/generated/RealtimeModelStatusDto';
import type { RealtimeProviderStatusDto } from '@agistack/llm-router-contracts/generated/RealtimeProviderStatusDto';

function isRealtimeStatusDto(value: unknown): value is RealtimeModelStatusDto {
  if (!value || typeof value !== 'object') return false;
  const record = value as Record<string, unknown>;
  return (
    typeof record.configured === 'boolean' &&
    typeof record.bound === 'boolean' &&
    Array.isArray(record.providers)
  );
}

function nonDefaultOriginDestination(
  rawUrl: string,
  defaultUrl: string | undefined,
  fallbackName: string,
): string | null {
  const trimmed = rawUrl.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    const defaultOrigin = defaultUrl ? new URL(defaultUrl).origin : null;
    if (defaultOrigin && parsed.origin === defaultOrigin) return null;
    // Show sanitized origin only — never echo userinfo, paths, or query parameters.
    return parsed.origin && parsed.origin !== 'null' ? parsed.origin : fallbackName;
  } catch {
    return fallbackName;
  }
}

interface Props {
  sdk: PluginUiSdk;
  canConfigure: boolean;
  disabled?: boolean;
  refreshKey?: number;
  onDenied?: () => void;
}

export function RealtimeModelCard({ sdk, canConfigure, disabled = false, refreshKey = 0, onDenied }: Props) {
  const { t } = useI18n();
  const providerSelectId = useId();
  const modelInputId = useId();
  const baseUrlInputId = useId();

  const [status, setStatus] = useState<RealtimeModelStatusDto | null>(null);
  const [provider, setProvider] = useState<string>('google');
  const [model, setModel] = useState<string>('');
  const [baseUrl, setBaseUrl] = useState<string>('');
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<'saved' | 'cleared' | 'error'>();
  const [pendingDestination, setPendingDestination] = useState<{
    description: string;
    run: () => void;
  } | null>(null);
  const mountedRef = useRef(true);
  const initializedRef = useRef(false);
  const getSeqRef = useRef(0);
  const submitSeqRef = useRef(0);
  const inFlightSubmitRef = useRef(false);
  const pendingRefreshRef = useRef(false);
  const getControllerRef = useRef<AbortController | null>(null);

  const syncDraftFromStatus = useCallback((next: RealtimeModelStatusDto, force: boolean) => {
    if (!force && initializedRef.current) return;
    initializedRef.current = true;
    const chosenId =
      next.provider ??
      next.providers.find((p) => p.key_available)?.id ??
      next.providers[0]?.id ??
      'google';
    const meta = next.providers.find((p) => p.id === chosenId);
    setProvider(chosenId);
    setModel(next.model ?? meta?.default_model ?? '');
    setBaseUrl(next.base_url ?? '');
  }, []);

  const loadRealtime = useCallback(() => {
    getControllerRef.current?.abort();
    const controller = new AbortController();
    getControllerRef.current = controller;
    const getSeq = ++getSeqRef.current;
    const submitEpoch = submitSeqRef.current;

    sdk.routes
      .fetch<RealtimeModelStatusDto>('/realtime', {
        signal: controller.signal,
        cache: 'no-store',
      })
      .then((res) => {
        if (
          controller.signal.aborted ||
          !mountedRef.current ||
          inFlightSubmitRef.current ||
          getSeq !== getSeqRef.current ||
          submitEpoch !== submitSeqRef.current
        ) {
          return;
        }
        if (!isRealtimeStatusDto(res)) return;
        setStatus(res);
        syncDraftFromStatus(res, false);
      })
      .catch((err) => {
        if (
          controller.signal.aborted ||
          !mountedRef.current ||
          inFlightSubmitRef.current ||
          getSeq !== getSeqRef.current ||
          submitEpoch !== submitSeqRef.current
        ) {
          return;
        }
        if (denied(err)) {
          setStatus(null);
        }
      });

    return () => {
      controller.abort();
      if (getControllerRef.current === controller) {
        getControllerRef.current = null;
      }
    };
  }, [sdk, syncDraftFromStatus]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      getControllerRef.current?.abort();
      getControllerRef.current = null;
    };
  }, []);

  useEffect(() => {
    if (inFlightSubmitRef.current) {
      pendingRefreshRef.current = true;
      return;
    }
    return loadRealtime();
  }, [refreshKey, loadRealtime]);

  if (!status) return null;

  const editable = canConfigure && status.can_configure !== false;
  const busy = disabled || saving;
  const providers: RealtimeProviderStatusDto[] = status.providers;
  const selectedMeta = providers.find((p) => p.id === provider) ?? providers[0];
  const activeMeta = status.provider
    ? providers.find((p) => p.id === status.provider)
    : undefined;
  const selectedKeyAvailable = selectedMeta?.key_available === true;

  function handleProviderChange(nextId: string) {
    const prevMeta = providers.find((p) => p.id === provider);
    const nextMeta = providers.find((p) => p.id === nextId);
    setProvider(nextId);
    setFeedback(undefined);
    if (!model.trim() || model.trim() === prevMeta?.default_model) {
      setModel(nextMeta?.default_model ?? '');
    }
  }

  async function submit(request: ConfigureRealtimeModelRequest, kind: 'saved' | 'cleared') {
    if (!editable || busy || inFlightSubmitRef.current) return;
    getControllerRef.current?.abort();
    getControllerRef.current = null;
    getSeqRef.current += 1;
    const submitSeq = ++submitSeqRef.current;
    inFlightSubmitRef.current = true;
    pendingRefreshRef.current = false;

    setSaving(true);
    setFeedback(undefined);
    try {
      const next = await sdk.routes.fetch<RealtimeModelStatusDto>('/realtime', {
        method: 'POST',
        body: JSON.stringify(request),
      });
      if (!mountedRef.current || submitSeq !== submitSeqRef.current) return;
      if (isRealtimeStatusDto(next)) {
        setStatus(next);
        syncDraftFromStatus(next, true);
      }
      setFeedback(kind);
    } catch (err) {
      if (!mountedRef.current || submitSeq !== submitSeqRef.current) return;
      if (denied(err)) {
        onDenied?.();
      } else {
        setFeedback('error');
      }
    } finally {
      if (submitSeq === submitSeqRef.current) {
        inFlightSubmitRef.current = false;
        if (mountedRef.current) {
          setSaving(false);
          if (pendingRefreshRef.current) {
            pendingRefreshRef.current = false;
            loadRealtime();
          }
        }
      }
    }
  }

  function handleSaveSubmit() {
    if (!selectedKeyAvailable || busy) return;
    const payload: ConfigureRealtimeModelRequest = {
      provider,
      model: model.trim() || null,
      base_url: baseUrl.trim() || null,
      clear: false,
    };
    const destination = nonDefaultOriginDestination(
      baseUrl,
      selectedMeta?.default_base_url,
      selectedMeta?.name ?? provider,
    );
    if (destination) {
      setPendingDestination({
        description: t('models.confirmKeyDestination', { destination }),
        run: () => void submit(payload, 'saved'),
      });
      return;
    }
    void submit(payload, 'saved');
  }

  const statusPillClass = status.bound ? 'ok' : 'neutral';
  const statusPillLabel = status.bound
    ? t('models.realtime.status.active')
    : status.configured
      ? status.key_available
        ? t('models.realtime.status.inactive')
        : t('models.realtime.status.missingKey')
      : t('models.realtime.status.unbound');

  return (
    <section className="llm-detail-card" data-testid="llm-realtime-card">
      <div className="llm-detail-header">
        <div className="llm-active-title-row">
          <Radio size={15} aria-hidden="true" />
          <strong>{t('models.realtime.title')}</strong>
          <span className="pill neutral">{t('models.realtime.optional')}</span>
        </div>
        <span className={`pill ${statusPillClass}`} data-testid="llm-realtime-status-pill">
          {statusPillLabel}
        </span>
      </div>

      <p className="llm-field-hint">{t('models.realtime.description')}</p>

      {status.configured && (
        <div className="llm-active-meta" data-testid="llm-realtime-summary">
          <span className="mono">
            {(activeMeta?.name ?? status.provider ?? '') + (status.model ? ` · ${status.model}` : '')}
          </span>
          {status.base_url && <span className="llm-source-meta mono">{status.base_url}</span>}
        </div>
      )}

      {editable ? (
        <form
          className="llm-settings-root"
          onSubmit={(e) => {
            e.preventDefault();
            handleSaveSubmit();
          }}
        >
          <label className="llm-sub-field" htmlFor={providerSelectId}>
            {t('models.realtime.provider')}
            <select
              id={providerSelectId}
              className="select-input"
              data-testid="llm-realtime-provider-select"
              disabled={busy}
              value={provider}
              onChange={(e) => handleProviderChange(e.target.value)}
            >
              {providers.map((item) => (
                <option key={item.id} value={item.id}>
                  {item.name}
                  {item.key_available
                    ? ` (${t('models.realtime.keySaved')})`
                    : ` (${t('models.realtime.status.missingKey')})`}
                </option>
              ))}
            </select>
          </label>

          <div data-testid="llm-realtime-key-status">
            {selectedKeyAvailable ? (
              <span className="pill ok">{t('models.realtime.keySaved')}</span>
            ) : (
              <span className="llm-field-hint">{t('models.realtime.keyMissing')}</span>
            )}
          </div>

          <label className="llm-sub-field" htmlFor={modelInputId}>
            {t('models.realtime.model')}
            <input
              id={modelInputId}
              className="text-input mono"
              data-testid="llm-realtime-model-input"
              spellCheck={false}
              autoComplete="off"
              disabled={busy}
              value={model}
              placeholder={selectedMeta?.default_model ?? ''}
              onChange={(e) => {
                setModel(e.target.value);
                setFeedback(undefined);
              }}
            />
          </label>

          <label className="llm-sub-field" htmlFor={baseUrlInputId}>
            {t('models.realtime.baseUrl')}
            <input
              id={baseUrlInputId}
              type="url"
              className="text-input mono"
              data-testid="llm-realtime-base-url-input"
              spellCheck={false}
              autoComplete="off"
              disabled={busy}
              value={baseUrl}
              placeholder={selectedMeta?.default_base_url ?? 'wss://...'}
              onChange={(e) => {
                setBaseUrl(e.target.value);
                setFeedback(undefined);
              }}
            />
            <span className="llm-field-hint">{t('models.realtime.baseUrlHint')}</span>
          </label>

          <div className="llm-key-actions">
            <button
              type="submit"
              className="btn primary sm"
              data-testid="llm-realtime-save-btn"
              disabled={busy || !selectedKeyAvailable}
            >
              {t('models.realtime.save')}
            </button>
            {(status.configured || status.bound) && (
              <button
                type="button"
                className="btn ghost sm"
                data-testid="llm-realtime-clear-btn"
                disabled={busy}
                onClick={() =>
                  void submit(
                    { provider: null, model: null, base_url: null, clear: true },
                    'cleared',
                  )
                }
              >
                <Trash2 size={13} aria-hidden="true" />
                {t('models.realtime.clear')}
              </button>
            )}
          </div>
        </form>
      ) : (
        <span className="llm-field-hint">{t('models.realtime.readOnly')}</span>
      )}

      {feedback && (
        <div role="status" className="llm-field-hint" data-testid="llm-realtime-feedback">
          {t(`models.realtime.${feedback}`)}
        </div>
      )}

      <ConfirmDialog
        open={pendingDestination !== null}
        tone="danger"
        title={t('models.confirmEndpointTitle')}
        description={pendingDestination?.description}
        confirmLabel={t('models.confirmAction')}
        cancelLabel={t('common.cancel')}
        onCancel={() => setPendingDestination(null)}
        onConfirm={() => {
          const run = pendingDestination?.run;
          setPendingDestination(null);
          run?.();
        }}
      />
    </section>
  );
}
