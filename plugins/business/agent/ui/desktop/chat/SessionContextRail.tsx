import { useTranslation } from 'react-i18next';

import type { SessionDetailViewModel, SessionStage } from '@memstack/agent-page-adapter';

import './SessionContextRail.css';

const LABELS: Record<'en' | 'zh', Record<string, string>> = {
  en: {
    'myWork.runStatus': 'Run status',
    'session.currentStage': 'Current stage',
    'session.overviewEnvironment': 'Environment',
    'session.elapsed': 'Elapsed',
    'session.runMode': 'Run mode',
    'session.permission': 'Permission',
    'session.loadedToolActivity': 'Loaded tool activity',
    'session.loadedFailedToolActivity': 'Loaded failed activity',
    'session.runContext': 'Run context',
    'session.dataUnavailableTitle': 'Session data unavailable',
    'session.planMode': 'Plan mode',
    'session.exploreMode': 'Explore',
    'session.buildMode': 'Build mode',
    'session.notAvailable': 'Not available',
    'session.statusActive': 'Active',
    'session.statusQueued': 'Queued',
    'session.statusRunning': 'Running',
    'session.statusCompleted': 'Completed',
    'session.statusBlocked': 'Blocked',
    'session.statusNeedsInput': 'Needs input',
    'session.statusNeedsApproval': 'Needs approval',
    'session.statusPaused': 'Paused',
    'session.statusReadyReview': 'Ready for review',
    'session.statusFailed': 'Failed',
    'session.statusInterrupted': 'Interrupted',
    'session.statusDisconnected': 'Disconnected',
    'session.statusCancelled': 'Cancelled',
    'session.stageUnderstand': 'Understand',
    'session.stageImplement': 'Implement',
    'session.stageVerify': 'Verify',
    'session.stageReview': 'Review',
  },
  zh: {
    'myWork.runStatus': '运行状态',
    'session.currentStage': '当前阶段',
    'session.overviewEnvironment': '运行环境',
    'session.elapsed': '已用时间',
    'session.runMode': '运行模式',
    'session.permission': '权限',
    'session.loadedToolActivity': '已加载工具活动',
    'session.loadedFailedToolActivity': '已加载失败活动',
    'session.runContext': '运行上下文',
    'session.dataUnavailableTitle': '会话数据不可用',
    'session.planMode': '计划模式',
    'session.exploreMode': '探索',
    'session.buildMode': '执行模式',
    'session.notAvailable': '暂无',
    'session.statusActive': '活跃',
    'session.statusQueued': '排队中',
    'session.statusRunning': '执行中',
    'session.statusCompleted': '已完成',
    'session.statusBlocked': '已阻塞',
    'session.statusNeedsInput': '需要输入',
    'session.statusNeedsApproval': '等待批准',
    'session.statusPaused': '已暂停',
    'session.statusReadyReview': '等待审查',
    'session.statusFailed': '失败',
    'session.statusInterrupted': '已中断',
    'session.statusDisconnected': '连接已断开',
    'session.statusCancelled': '已取消',
    'session.stageUnderstand': '理解',
    'session.stageImplement': '执行',
    'session.stageVerify': '验证',
    'session.stageReview': '审查',
  },
};

type SessionContextRailProps = {
  viewModel: Pick<
    SessionDetailViewModel,
    | 'status'
    | 'stage'
    | 'environmentLabel'
    | 'elapsedLabel'
    | 'executionMode'
    | 'permissionLabel'
    | 'observedToolActivityCount'
    | 'observedFailedToolActivityCount'
    | 'error'
  >;
};

const stageLabels: Record<Exclude<SessionStage, 'unavailable'>, string> = {
  understand: 'session.stageUnderstand',
  implement: 'session.stageImplement',
  verify: 'session.stageVerify',
  review: 'session.stageReview',
};

/** Read-only run details. Actions stay in the conversation's status banner. */
export function SessionContextRail({ viewModel }: SessionContextRailProps) {
  const { i18n } = useTranslation();
  const table = i18n.language.toLowerCase().startsWith('zh') ? LABELS.zh : LABELS.en;
  const t = (key: string) => table[key] ?? key;
  const facts = [
    {
      label: t('myWork.runStatus'),
      value: viewModel.status === 'unavailable' ? null : statusLabel(viewModel.status, t),
    },
    {
      label: t('session.currentStage'),
      value: viewModel.stage === 'unavailable' ? null : t(stageLabels[viewModel.stage]),
    },
    {
      label: t('session.overviewEnvironment'),
      value: viewModel.environmentLabel,
    },
    { label: t('session.elapsed'), value: viewModel.elapsedLabel },
    {
      label: t('session.runMode'),
      value:
        viewModel.executionMode === 'unavailable'
          ? null
          : executionModeLabel(viewModel.executionMode, t),
    },
    { label: t('session.permission'), value: viewModel.permissionLabel },
    {
      label: t('session.loadedToolActivity'),
      value:
        (viewModel.observedToolActivityCount ?? 0) > 0
          ? String(viewModel.observedToolActivityCount)
          : null,
    },
    {
      label: t('session.loadedFailedToolActivity'),
      value:
        (viewModel.observedFailedToolActivityCount ?? 0) > 0
          ? String(viewModel.observedFailedToolActivityCount)
          : null,
    },
  ].filter((fact) => fact.value !== null && fact.value !== '');

  return (
    <aside className="session-context-rail" aria-label={t('session.runContext')}>
      {viewModel.error ? (
        <p className="session-context-error" role="alert">
          {viewModel.error}
        </p>
      ) : null}
      {facts.length > 0 ? (
        <dl className="session-context-facts">
          {facts.map(({ label, value }) => (
            <div key={label}>
              <dt>{label}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
      ) : !viewModel.error ? (
        <p className="session-context-empty">{t('session.dataUnavailableTitle')}</p>
      ) : null}
    </aside>
  );
}

function executionModeLabel(
  mode: Exclude<SessionDetailViewModel['executionMode'], 'unavailable'>,
  t: (key: string) => string
) {
  if (mode === 'plan') return t('session.planMode');
  if (mode === 'explore') return t('session.exploreMode');
  return t('session.buildMode');
}

function statusLabel(status: string, t: (key: string) => string): string {
  const normalized = status.trim().toLowerCase();
  const labels: Record<string, string> = {
    unavailable: 'session.notAvailable',
    active: 'session.statusActive',
    queued: 'session.statusQueued',
    pending: 'session.statusQueued',
    running: 'session.statusRunning',
    completed: 'session.statusCompleted',
    accepted: 'session.statusCompleted',
    blocked: 'session.statusBlocked',
    needs_input: 'session.statusNeedsInput',
    needs_approval: 'session.statusNeedsApproval',
    awaiting_leader_adjudication: 'session.statusNeedsApproval',
    paused: 'session.statusPaused',
    ready_review: 'session.statusReadyReview',
    failed: 'session.statusFailed',
    rejected: 'session.statusFailed',
    interrupted: 'session.statusInterrupted',
    disconnected: 'session.statusDisconnected',
    cancelled: 'session.statusCancelled',
  };
  return t(labels[normalized] ?? 'session.notAvailable');
}
