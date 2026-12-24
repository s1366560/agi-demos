import { useI18n, type I18nKey } from '@/i18n/localeRuntime';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { PluginExecutionDto } from '@/generated/PluginExecutionDto';

const states = new Map<string, I18nKey>([
  ['dormant', 'plugin.process.dormant'],
  ['starting', 'plugin.process.starting'],
  ['running', 'plugin.process.running'],
  ['stopping', 'plugin.process.stopping'],
  ['failed', 'plugin.process.failed'],
]);

const errors = new Map<string, I18nKey>([
  ['start_failed', 'plugin.process.startFailed'],
  ['worker_exited', 'plugin.process.exited'],
  ['restart_limit', 'plugin.process.restartLimit'],
  ['timeout', 'plugin.process.timeout'],
  ['protocol_error', 'plugin.process.protocol'],
]);

function ProcessStats({ execution }: { execution: PluginExecutionDto }) {
  const { t } = useI18n();
  const { state, start_count, last_start_reason, last_start_ms, last_error } = execution;
  return <>
    <span className={state === 'running' ? 'pill ok' : state === 'failed' ? 'pill err' : 'pill'}>
      {t(states.get(state) ?? 'plugin.process.unknown')}
    </span>
    <span>{t('plugin.process.starts', { count: start_count })}</span>
    {last_start_reason === 'request' && <span>{t('plugin.process.request')}</span>}
    {last_start_reason === 'restart' && <span>{t('plugin.process.restart')}</span>}
    {last_start_ms != null && <span>{t('plugin.process.elapsed', { ms: last_start_ms })}</span>}
    {last_error && <span>{t('plugin.process.error', {
      message: t(errors.get(last_error) ?? 'plugin.process.workerError'),
    })}</span>}
  </>;
}

/** The overview contains the host's aggregate for each published generation.
 * Reading it must never invoke an individual plugin's routes. */
export function PluginProcessDiagnostics({ plugins }: { plugins: InstalledPluginDto[] }) {
  const { t } = useI18n();
  if (!plugins.some(plugin => plugin.execution)) return null;
  return (
    <section className="card" data-testid="plugin-process-diagnostics" aria-label={t('plugin.process.title')}>
      <div className="card-title">{t('plugin.process.title')}</div>
      {plugins.map(({ id, name, execution }) => execution && (
        <div key={id} style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10, fontSize: 12, paddingBlock: 5 }}>
          <strong>{name}</strong>
          <span className="mono" style={{ color: 'var(--text-muted)' }}>{id}</span>
          <ProcessStats execution={execution} />
        </div>
      ))}
    </section>
  );
}
