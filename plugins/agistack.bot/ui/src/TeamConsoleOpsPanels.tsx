import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import {
  CalendarClock, CheckCircle2, Cpu, ExternalLink, ListChecks,
  Pause, Play, RotateCw, XCircle,
} from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useBotI18n, type BotMessageKey } from './i18n';
import { BotAvatar } from './ui/Avatar';
import { EmptyState } from './ui/Controls';

import type { BotBatchModelResult } from '@agistack/bot-contracts/generated/BotBatchModelResult';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotModelOption } from '@agistack/bot-contracts/generated/BotModelOption';
import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRoutineAction } from '@agistack/bot-contracts/generated/BotRoutineAction';
import type { BotSchedule } from '@agistack/bot-contracts/generated/BotSchedule';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

const SCHEDULE_KIND_KEYS: Record<BotSchedule['kind'], BotMessageKey> = {
  once: 'bot.routines.kind.once',
  interval: 'bot.routines.kind.interval',
  daily: 'bot.routines.kind.daily',
  weekly: 'bot.routines.kind.weekly',
  monthly: 'bot.routines.kind.monthly',
  cron: 'bot.routines.kind.cron',
};

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

function conversationDisplayName(conversationId: string, data: BotSnapshot): string {
  if (conversationId.startsWith('bot:')) {
    const id = conversationId.slice(4);
    return data.bots.find((b) => b.id === id)?.name || id;
  }
  if (conversationId.startsWith('room:')) {
    const id = conversationId.slice(5);
    return data.rooms.find((r) => r.id === id)?.name || id;
  }
  return conversationId;
}

function formatNextRun(item: BotRoutine, locale: string): string {
  if (!item.next_run_at) return '';
  const at = new Date(item.next_run_at);
  const timeZone = 'time_zone' in item.schedule ? item.schedule.time_zone : undefined;
  try {
    return at.toLocaleString(locale, {
      timeZone,
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      timeZoneName: 'short',
    });
  } catch {
    return at.toLocaleString(locale);
  }
}

export interface RoutinesPanelProps {
  sdk: PluginUiSdk;
  data: BotSnapshot;
  client: BotClient;
  onOpenRoutines?: (conversationKey: string) => void;
  onSelectConversation: (conversationKey: string) => void;
  onClose: () => void;
}

export function ConsoleRoutinesPanel({
  sdk,
  data,
  client,
  onOpenRoutines,
  onSelectConversation,
  onClose,
}: RoutinesPanelProps): JSX.Element {
  const { bt, locale } = useBotI18n();
  const [items, setItems] = useState<BotRoutine[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState('');
  const sdkRef = useRef(sdk);
  sdkRef.current = sdk;
  const clientRef = useRef(client);
  clientRef.current = client;
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    const controller = new AbortController();
    setLoading(true);
    setError('');
    const fetcher =
      typeof clientRef.current.routines === 'function'
        ? clientRef.current.routines(controller.signal)
        : sdkRef.current.routes.fetch<BotRoutine[]>('/routines', { signal: controller.signal, cache: 'no-store' });
    void fetcher
      .then((list) => {
        if (controller.signal.aborted || !mountedRef.current) return;
        setItems(list);
        setLoading(false);
      })
      .catch((err) => {
        if (controller.signal.aborted || !mountedRef.current || isAbortError(err)) return;
        setError(errorText(err, clientRef.current.getLocale()));
        setLoading(false);
      });
    return () => {
      mountedRef.current = false;
      controller.abort();
    };
  }, []);

  async function act(item: BotRoutine, action: BotRoutineAction) {
    if (busyId) return;
    setBusyId(item.id);
    setError('');
    try {
      const payload = { id: item.id, version: item.version, action };
      const updated =
        typeof clientRef.current.controlRoutine === 'function'
          ? await clientRef.current.controlRoutine(payload)
          : await sdkRef.current.routes.fetch<BotRoutine>('/routines/control', {
              method: 'POST',
              body: JSON.stringify(payload),
            });
      if (!mountedRef.current) return;
      setItems((prev) => [
        ...prev.filter((r) => r.id !== updated.id),
        ...(action === 'remove' ? [] : [updated]),
      ]);
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, clientRef.current.getLocale()));
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  const sorted = useMemo(
    () =>
      [...items].sort(
        (a, b) => (a.next_run_at ?? Infinity) - (b.next_run_at ?? Infinity) || a.name.localeCompare(b.name),
      ),
    [items],
  );

  return (
    <>
      <div className="bt-console-head">
        <h2>{bt('bot.console.routinesHeading')}</h2>
      </div>

      {error && <div className="bot-banner" role="alert">{error}</div>}

      {loading ? (
        <p role="status" className="bot-empty">{bt('bot.console.routinesLoading')}</p>
      ) : sorted.length === 0 ? (
        <EmptyState
          icon={<CalendarClock size={24} />}
          title={bt('bot.console.routinesEmpty')}
          description={bt('bot.console.routinesEmptyDesc')}
        />
      ) : (
        <div className="bt-console-list">
          {sorted.map((item) => {
            const isBusy = busyId === item.id;
            const convName = conversationDisplayName(item.conversation_id, data);
            return (
              <div key={item.id} className="bt-console-row">
                <div className="bt-console-row-main">
                  {item.report ? <ListChecks size={18} /> : <CalendarClock size={18} />}
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{item.name}</span>
                    <span className="bt-console-card-desc">
                      {bt('bot.console.routineConversation', { name: convName })}
                      {' · '}
                      {item.enabled && item.next_run_at
                        ? bt('bot.routines.nextRun', { when: formatNextRun(item, locale) })
                        : item.exhausted
                          ? bt('bot.routines.ended')
                          : bt('bot.routines.paused')}
                    </span>
                    <div className="bt-console-pills">
                      <span className="bt-console-pill">{bt(SCHEDULE_KIND_KEYS[item.schedule.kind])}</span>
                      {item.last_error && (
                        <span className="bt-console-pill" data-tone="warn">
                          {bt('bot.routines.lastRunIncomplete')}
                        </span>
                      )}
                    </div>
                  </div>
                </div>
                <div className="bt-console-row-controls">
                  <button
                    type="button"
                    className="btn sm"
                    disabled={isBusy}
                    onClick={() => void act(item, 'run')}
                  >
                    <Play size={13} />
                    {bt('bot.routines.runNow')}
                  </button>
                  {!item.exhausted && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={isBusy}
                      onClick={() => void act(item, item.enabled ? 'pause' : 'resume')}
                    >
                      {item.enabled ? <Pause size={13} /> : <RotateCw size={13} />}
                      {item.enabled ? bt('bot.routines.pause') : bt('bot.routines.resume')}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => {
                      if (onOpenRoutines) {
                        onOpenRoutines(item.conversation_id);
                      } else {
                        onSelectConversation(item.conversation_id);
                        onClose();
                      }
                    }}
                  >
                    <ExternalLink size={13} />
                    {bt('bot.console.openRoutineEditor')}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}

function modelOptionLabel(option: BotModelOption): string {
  const id = option.provider + '/' + option.model;
  return option.name && option.name !== option.model ? option.name + ' · ' + id : id;
}

export interface BatchModelsPanelProps {
  data: BotSnapshot;
  client: BotClient;
}

export function ConsoleBatchModelsPanel({ data, client }: BatchModelsPanelProps): JSX.Element {
  const { bt } = useBotI18n();
  const activeBots = useMemo(
    () => data.bots.filter((b) => !b.archived && !b.disabled),
    [data.bots],
  );
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [catalog, setCatalog] = useState<BotCapabilities | null>(null);
  const [modelChoice, setModelChoice] = useState('');
  const [provider, setProvider] = useState('');
  const [model, setModel] = useState('');
  const [reasoning, setReasoning] = useState('');
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState('');
  const [result, setResult] = useState<BotBatchModelResult | null>(null);

  const clientRef = useRef(client);
  clientRef.current = client;
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    void clientRef.current
      .capabilities()
      .then((cap) => {
        if (mountedRef.current) setCatalog(cap);
      })
      .catch((err) => {
        if (mountedRef.current) setError(errorText(err, clientRef.current.getLocale()));
      });
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const models = catalog?.models ?? [];
  const manual = modelChoice === 'manual';

  function handleSelectModel(choice: string) {
    setModelChoice(choice);
    if (choice === 'manual') return;
    if (!choice) {
      setProvider('');
      setModel('');
      return;
    }
    const option = models[Number(choice)];
    setProvider(option?.provider ?? '');
    setModel(option?.model ?? '');
  }

  const activeIdSet = useMemo(() => new Set(activeBots.map((b) => b.id)), [activeBots]);
  const activeSelected = useMemo(
    () => selectedIds.filter((id) => activeIdSet.has(id)),
    [selectedIds, activeIdSet],
  );

  function toggleBot(id: string) {
    setSelectedIds((prev) => (prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id]));
  }

  async function applyBatch() {
    if (applying || activeSelected.length === 0) return;
    setApplying(true);
    setError('');
    setResult(null);
    try {
      const res = await clientRef.current.batchModels({
        bot_ids: activeSelected,
        provider: provider.trim(),
        model: model.trim(),
        ...(reasoning ? { reasoning } : {}),
      });
      if (mountedRef.current) setResult(res);
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, clientRef.current.getLocale()));
    } finally {
      if (mountedRef.current) setApplying(false);
    }
  }

  const botNameById = useMemo(() => new Map(data.bots.map((b) => [b.id, b.name])), [data.bots]);

  return (
    <div className="bt-batch-panel">
      <div className="bt-console-head">
        <div>
          <h2>{bt('bot.console.batchTitle')}</h2>
          <p className="bt-console-sub">{bt('bot.console.batchDesc')}</p>
        </div>
        {activeBots.length > 0 && (
          <div className="bt-console-actions">
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => setSelectedIds(activeBots.map((b) => b.id))}
            >
              {bt('bot.console.selectAll')}
            </button>
            <button
              type="button"
              className="btn ghost sm"
              disabled={activeSelected.length === 0}
              onClick={() => setSelectedIds([])}
            >
              {bt('bot.console.clearSelection')}
            </button>
          </div>
        )}
      </div>

      {error && <div className="bot-banner" role="alert">{error}</div>}

      {activeBots.length === 0 ? (
        <EmptyState
          icon={<Cpu size={24} />}
          title={bt('bot.console.batchNoActiveBots')}
          description={bt('bot.console.batchNoActiveBotsDesc')}
        />
      ) : (
        <>
          <div className="bt-console-list">
            {activeBots.map((bot) => {
              const checked = activeSelected.includes(bot.id);
              const currentModel = [bot.provider.trim(), bot.model.trim()].filter(Boolean).join('/')
                || bt('bot.model.systemDefault');
              return (
                <label key={bot.id} className="bt-batch-bot-row">
                  <input
                    type="checkbox"
                    checked={checked}
                    onChange={() => toggleBot(bot.id)}
                  />
                  <BotAvatar bot={bot} size={30} showBadge={false} />
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{bot.name}</span>
                    <span className="bt-console-card-desc">{currentModel}</span>
                  </div>
                  {bot.model_blocked && (
                    <span className="bt-console-pill" data-tone="danger">
                      {bt('bot.console.modelBlockedBadge')}
                    </span>
                  )}
                </label>
              );
            })}
          </div>

          <div className="bt-batch-form">
            <div className="bt-batch-fields">
              <label>
                {bt('bot.console.targetModel')}
                <select
                  className="select-input"
                  value={modelChoice}
                  onChange={(e) => handleSelectModel(e.target.value)}
                >
                  <option value="">{bt('bot.model.systemDefault')}</option>
                  {models.length > 0 && (
                    <optgroup label={bt('bot.model.configuredModels')}>
                      {models.map((opt, idx) => (
                        <option key={`${opt.provider}/${opt.model}`} value={String(idx)}>
                          {modelOptionLabel(opt)}
                        </option>
                      ))}
                    </optgroup>
                  )}
                  <option value="manual">{bt('bot.model.manualIds')}</option>
                </select>
              </label>

              <label>
                {bt('bot.model.reasoningEffort')}
                <select
                  className="select-input"
                  value={reasoning}
                  onChange={(e) => setReasoning(e.target.value)}
                >
                  <option value="">{bt('bot.console.batchKeepReasoning')}</option>
                  <option value="low">{bt('bot.model.low')}</option>
                  <option value="medium">{bt('bot.model.medium')}</option>
                  <option value="high">{bt('bot.model.high')}</option>
                </select>
              </label>
            </div>

            {manual && (
              <div className="bt-batch-fields">
                <label>
                  {bt('bot.model.provider')}
                  <input
                    className="text-input"
                    value={provider}
                    placeholder={bt('bot.model.useDefault')}
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(e) => setProvider(e.target.value)}
                  />
                </label>
                <label>
                  {bt('bot.model.modelId')}
                  <input
                    className="text-input"
                    value={model}
                    placeholder={bt('bot.model.useDefault')}
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(e) => setModel(e.target.value)}
                  />
                </label>
              </div>
            )}

            <div className="bt-console-actions">
              <span className="bt-console-sub">
                {bt('bot.console.selectedCount', { count: activeSelected.length })}
              </span>
              <button
                type="button"
                className="btn primary sm"
                disabled={applying || activeSelected.length === 0}
                onClick={() => void applyBatch()}
              >
                {applying
                  ? bt('bot.console.applyingBatch')
                  : bt('bot.console.applyBatch', { count: activeSelected.length })}
              </button>
            </div>
          </div>

          {result && (
            <section className="bt-batch-results" role="status">
              <strong>
                {bt('bot.console.batchSummary', { updated: result.updated, failed: result.failed })}
              </strong>
              {result.results.map((item) => (
                <div key={item.bot_id} className="bt-batch-result-item">
                  <span>{botNameById.get(item.bot_id) || item.bot_id}</span>
                  {item.ok ? (
                    <span className="bt-console-pill" data-tone="ok">
                      <CheckCircle2 size={12} />
                      {bt('bot.console.batchItemOk')}
                    </span>
                  ) : (
                    <span className="bt-batch-err bot-row">
                      <XCircle size={13} />
                      {item.error || bt('bot.error.generic')}
                    </span>
                  )}
                </div>
              ))}
            </section>
          )}
        </>
      )}
    </div>
  );
}
