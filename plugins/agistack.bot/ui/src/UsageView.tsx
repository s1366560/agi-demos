import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import { BarChart3, RotateCw } from 'lucide-react';

import { formatCompactTokens } from './BotDetails';
import { errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';
import { resolveBotInk, type BotInkKey } from './ui/Avatar';
import { EmptyState, Segmented, type SegmentedOption } from './ui/Controls';
import './TeamConsole.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotUsageBreakdown } from '@agistack/bot-contracts/generated/BotUsageBreakdown';
import type { BotUsageRange } from '@agistack/bot-contracts/generated/BotUsageRange';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';

export interface UsageViewProps {
  client: Pick<BotClient, 'usageReport' | 'getLocale'>;
  bots: BotDefinition[];
  initialRange?: BotUsageRange;
}

type ChartMode = 'by_bot' | 'by_model';

const RANGE_OPTIONS: ReadonlyArray<SegmentedOption<BotUsageRange>> = [
  { value: '24h', label: '24h' },
  { value: '7d', label: '7d' },
  { value: '30d', label: '30d' },
  { value: '12w', label: '12w' },
  { value: '12m', label: '12m' },
];

const MODEL_INK_CYCLE: readonly BotInkKey[] = [
  'blue',
  'cyan',
  'green',
  'orange',
  'violet',
  'magenta',
  'yellow',
  'red',
  'brown',
  'gray',
];

const INK_FILL_VAR: Readonly<Record<BotInkKey, string>> = {
  blue: 'var(--bot-ink-blue)',
  cyan: 'var(--bot-ink-cyan)',
  green: 'var(--bot-ink-green)',
  orange: 'var(--bot-ink-orange)',
  red: 'var(--bot-ink-red)',
  violet: 'var(--bot-ink-violet)',
  magenta: 'var(--bot-ink-magenta)',
  yellow: 'var(--bot-ink-yellow)',
  brown: 'var(--bot-ink-brown)',
  gray: 'var(--bot-ink-gray)',
  black: 'var(--bot-ink-black)',
  aurora: 'var(--bot-ink-aurora)',
};

function hashKey(input: string): number {
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function inkForSeries(key: string, mode: ChartMode, botById: ReadonlyMap<string, BotDefinition>): BotInkKey {
  if (mode === 'by_bot') {
    const bot = botById.get(key);
    if (bot) return resolveBotInk(bot);
  }
  return MODEL_INK_CYCLE[hashKey(key) % MODEL_INK_CYCLE.length];
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

const CHART_WIDTH = 640;
const CHART_HEIGHT = 216;
const PAD_LEFT = 48;
const PAD_RIGHT = 12;
const PAD_TOP = 14;
const PAD_BOTTOM = 30;
const PLOT_W = CHART_WIDTH - PAD_LEFT - PAD_RIGHT;
const PLOT_H = CHART_HEIGHT - PAD_TOP - PAD_BOTTOM;

export function UsageView({ client, bots, initialRange = '7d' }: UsageViewProps): JSX.Element {
  const { bt } = useBotI18n();
  const [range, setRange] = useState<BotUsageRange>(initialRange);
  const [mode, setMode] = useState<ChartMode>('by_bot');
  const [report, setReport] = useState<BotUsageReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [reloadSeq, setReloadSeq] = useState(0);

  const clientRef = useRef(client);
  clientRef.current = client;
  const reqGenRef = useRef(0);

  useEffect(() => {
    const gen = ++reqGenRef.current;
    const controller = new AbortController();
    setLoading(true);
    setError('');
    void clientRef.current
      .usageReport(range, controller.signal)
      .then((next) => {
        if (controller.signal.aborted || gen !== reqGenRef.current) return;
        setReport(next);
        setLoading(false);
      })
      .catch((err) => {
        if (controller.signal.aborted || gen !== reqGenRef.current || isAbortError(err)) return;
        setError(errorText(err, clientRef.current.getLocale()));
        setLoading(false);
      });
    return () => {
      controller.abort();
    };
  }, [range, reloadSeq]);

  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots]);

  const modeOptions = useMemo<ReadonlyArray<SegmentedOption<ChartMode>>>(
    () => [
      { value: 'by_bot', label: bt('bot.usage.byBot') },
      { value: 'by_model', label: bt('bot.usage.byModel') },
    ],
    [bt],
  );

  const seriesMeta = useMemo(() => {
    if (!report) return [];
    const breakdown: BotUsageBreakdown[] = mode === 'by_bot' ? report.by_bot : report.by_model;
    const keys = new Map<string, string>();
    for (const row of breakdown) {
      const display = mode === 'by_bot' ? (botById.get(row.key)?.name || row.label || row.key) : (row.label || row.key);
      keys.set(row.key, display);
    }
    for (const bucket of report.buckets) {
      const map = mode === 'by_bot' ? bucket.by_bot : bucket.by_model;
      for (const k of Object.keys(map)) {
        if (!keys.has(k)) keys.set(k, mode === 'by_bot' ? (botById.get(k)?.name || k) : k);
      }
    }
    return [...keys.entries()].map(([key, label]) => {
      const ink = inkForSeries(key, mode, botById);
      return { key, label, ink, fill: INK_FILL_VAR[ink] };
    });
  }, [report, mode, botById]);

  const maxBucketTotal = useMemo(() => {
    if (!report || report.buckets.length === 0) return 0;
    let max = 0;
    for (const bucket of report.buckets) {
      const map = mode === 'by_bot' ? bucket.by_bot : bucket.by_model;
      const stacked = Object.values(map).reduce((sum, val) => sum + (val > 0 ? val : 0), 0);
      const bucketTotal = Math.max(bucket.total_tokens, stacked);
      if (bucketTotal > max) max = bucketTotal;
    }
    return max;
  }, [report, mode]);

  const hasData = Boolean(report && (report.total_tokens > 0 || report.calls > 0));

  return (
    <div className="bt-usage-shell">
      <div className="bt-console-head">
        <h2>{bt('bot.usage.title')}</h2>
        <div className="bt-usage-controls">
          <Segmented
            label={bt('bot.usage.rangeLabel')}
            value={range}
            options={RANGE_OPTIONS}
            onChange={setRange}
          />
          <Segmented
            label={bt('bot.usage.modeLabel')}
            value={mode}
            options={modeOptions}
            onChange={setMode}
          />
        </div>
      </div>

      {error && (
        <div className="bot-banner" role="alert">
          <span>{error}</span>
          <button type="button" className="btn ghost sm" onClick={() => setReloadSeq((n) => n + 1)}>
            <RotateCw size={13} />
            {bt('bot.common.retry')}
          </button>
        </div>
      )}

      {loading && !report ? (
        <p role="status" className="bot-empty">{bt('bot.usage.loading')}</p>
      ) : error && !hasData ? null : !hasData || !report ? (
        <EmptyState
          icon={<BarChart3 size={24} />}
          title={bt('bot.usage.emptyTitle')}
          description={bt('bot.usage.emptyDesc')}
        />
      ) : (
        <>
          <div className="bt-usage-kpis">
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.totalTokens')}</span>
              <span className="bt-usage-kpi-val" title={report.total_tokens.toLocaleString()}>
                {formatCompactTokens(report.total_tokens)}
              </span>
              <span className="bt-usage-kpi-sub">{report.total_tokens.toLocaleString()}</span>
            </div>
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.inputOutput')}</span>
              <span className="bt-usage-kpi-val">
                {formatCompactTokens(report.input_tokens)} / {formatCompactTokens(report.output_tokens)}
              </span>
              <span className="bt-usage-kpi-sub">
                {bt('bot.usage.inOutShort', {
                  input: report.input_tokens.toLocaleString(),
                  output: report.output_tokens.toLocaleString(),
                })}
              </span>
            </div>
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.calls')}</span>
              <span className="bt-usage-kpi-val">{report.calls.toLocaleString()}</span>
              <span className="bt-usage-kpi-sub">{range}</span>
            </div>
          </div>

          <section className="bt-usage-chart-card">
            <svg
              role="img"
              aria-label={bt('bot.usage.chartAria')}
              viewBox={`0 0 ${CHART_WIDTH} ${CHART_HEIGHT}`}
              className="bt-usage-svg"
            >
              {[0, 0.5, 1].map((ratio) => {
                const y = PAD_TOP + PLOT_H * (1 - ratio);
                const tickVal = Math.round(maxBucketTotal * ratio);
                return (
                  <g key={ratio}>
                    <line
                      x1={PAD_LEFT}
                      x2={CHART_WIDTH - PAD_RIGHT}
                      y1={y}
                      y2={y}
                      stroke="var(--bt-hairline)"
                      strokeWidth="1"
                    />
                    <text x={PAD_LEFT - 6} y={y + 3} textAnchor="end" className="bt-usage-axis">
                      {formatCompactTokens(tickVal)}
                    </text>
                  </g>
                );
              })}

              {report.buckets.map((bucket, idx) => {
                const count = Math.max(1, report.buckets.length);
                const step = PLOT_W / count;
                const barW = Math.max(6, Math.min(34, step * 0.62));
                const x = PAD_LEFT + idx * step + (step - barW) / 2;
                const seriesMap = mode === 'by_bot' ? bucket.by_bot : bucket.by_model;
                const labelStride = count > 14 ? Math.ceil(count / 8) : count > 8 ? 2 : 1;
                const showLabel = idx % labelStride === 0 || idx === count - 1;
                let stackedHeight = 0;

                return (
                  <g key={`${bucket.start_ms}-${idx}`}>
                    {seriesMeta.map((series) => {
                      const val = seriesMap[series.key] ?? 0;
                      if (val <= 0 || maxBucketTotal <= 0) return null;
                      const segH = Math.max(1.5, (val / maxBucketTotal) * PLOT_H);
                      const y = PAD_TOP + PLOT_H - stackedHeight - segH;
                      const clampedY = Math.max(PAD_TOP, y);
                      const clampedH = Math.max(0, y + segH - clampedY);
                      stackedHeight += segH;
                      if (clampedH <= 0) return null;
                      return (
                        <rect
                          key={series.key}
                          data-series={series.key}
                          x={x}
                          y={clampedY}
                          width={barW}
                          height={clampedH}
                          rx={2}
                          fill={series.fill}
                        >
                          <title>{`${bucket.label} · ${series.label}: ${val.toLocaleString()}`}</title>
                        </rect>
                      );
                    })}
                    {showLabel && (
                      <text
                        x={x + barW / 2}
                        y={CHART_HEIGHT - 8}
                        textAnchor="middle"
                        className="bt-usage-axis"
                      >
                        {bucket.label}
                      </text>
                    )}
                  </g>
                );
              })}
            </svg>

            {seriesMeta.length > 0 && (
              <div className="bt-usage-legend">
                {seriesMeta.map((series) => (
                  <span key={series.key} className="bt-usage-legend-item">
                    <span className="bt-usage-swatch" data-ink={series.ink} aria-hidden="true" />
                    <span>{series.label}</span>
                  </span>
                ))}
              </div>
            )}
          </section>

          <div className="bt-usage-breakdowns">
            <BreakdownCard
              title={bt('bot.usage.breakdownByBot')}
              rows={report.by_bot}
              total={report.total_tokens}
              mode="by_bot"
              botById={botById}
            />
            <BreakdownCard
              title={bt('bot.usage.breakdownByModel')}
              rows={report.by_model}
              total={report.total_tokens}
              mode="by_model"
              botById={botById}
            />
          </div>
        </>
      )}
    </div>
  );
}

function BreakdownCard({
  title,
  rows,
  total,
  mode,
  botById,
}: {
  title: string;
  rows: BotUsageBreakdown[];
  total: number;
  mode: ChartMode;
  botById: ReadonlyMap<string, BotDefinition>;
}): JSX.Element {
  const { bt } = useBotI18n();
  return (
    <section className="bt-usage-breakdown-card">
      <h3>{title}</h3>
      {rows.map((row) => {
        const pct = total > 0 ? Math.min(100, Math.round((row.total_tokens / total) * 100)) : 0;
        const ink = inkForSeries(row.key, mode, botById);
        const label =
          mode === 'by_bot'
            ? (botById.get(row.key)?.name || row.label || row.key)
            : (row.provider ? `${row.provider}/${row.label || row.key}` : (row.label || row.key));
        return (
          <div key={row.key} className="bt-usage-bar-row">
            <div className="bt-usage-bar-head">
              <span className="bot-cut">{label}</span>
              <span>
                {formatCompactTokens(row.total_tokens)} · {bt('bot.usage.callsCount', { count: row.calls })} ({pct}%)
              </span>
            </div>
            <div className="bt-usage-bar-track">
              <div className="bt-usage-bar-fill" data-ink={ink} style={{ width: `${pct}%` }} />
            </div>
          </div>
        );
      })}
    </section>
  );
}
