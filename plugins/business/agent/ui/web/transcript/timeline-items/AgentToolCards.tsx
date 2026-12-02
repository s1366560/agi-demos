import { memo, useState } from 'react';

import { useTranslation } from 'react-i18next';

import {
  Rocket,
  CircleStop,
  Send,
  Users,
  Bot,
  Network,
  Terminal,
  History,
  AlertCircle,
  Check,
} from 'lucide-react';

import { AgentSection } from '../../../signed/views/AgentSection';
import { getPersistedToolStatus } from '@memstack/agent-page-adapter';

import { TimeBadge } from './shared';

import type { ActEvent, ObserveEvent } from '@memstack/agent-page-adapter';

interface StatusBadgeProps {
  status: 'running' | 'success' | 'error' | 'cancelled';
  label?: string | undefined;
  duration?: number | undefined;
}

function StatusBadge({ status, label, duration }: StatusBadgeProps) {
  const { t } = useTranslation();

  const formatDuration = (ms: number) => {
    if (ms < 1000) return `${String(ms)}ms`;
    if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
    return `${(ms / 60000).toFixed(1)}m`;
  };

  if (status === 'running') {
    return (
      <span className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-blue-50 dark:bg-blue-500/10 text-blue-600 dark:text-blue-400 text-2xs font-semibold uppercase tracking-label">
        <span className="w-1.5 h-1.5 rounded-full bg-blue-500 animate-pulse motion-reduce:animate-none" />
        {label ?? t('agent.agentToolCards.status.running')}
      </span>
    );
  }
  if (status === 'cancelled') {
    return (
      <span className="text-2xs text-content-tertiary">
        {t('agent.timeline.cancelled', 'Cancelled')}
      </span>
    );
  }
  if (status === 'error') {
    return (
      <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-red-50 dark:bg-red-500/10 text-red-600 dark:text-red-400 text-2xs font-semibold uppercase tracking-label">
        <AlertCircle size={12} />
        {label ?? t('agent.agentToolCards.status.error')}
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-50 dark:bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 text-2xs font-semibold uppercase tracking-label">
      <Check size={12} />
      {label ?? t('agent.agentToolCards.status.done')}
      {duration !== undefined && (
        <span className="ml-0.5 opacity-70">({formatDuration(duration)})</span>
      )}
    </span>
  );
}

function parseResult(raw: unknown): Record<string, unknown> | unknown[] | null {
  if (typeof raw === 'string') {
    try {
      return JSON.parse(raw) as Record<string, unknown>;
    } catch {
      return null;
    }
  }
  if (typeof raw === 'object' && raw !== null) {
    return raw as Record<string, unknown>;
  }
  return null;
}

function truncate(s: string, max: number): string {
  return s.length > max ? s.slice(0, max) + '…' : s;
}

interface AgentSpawnCardProps {
  params: Record<string, unknown>;
  result: Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentSpawnCard({ params, result, status, error, duration }: AgentSpawnCardProps) {
  const { t } = useTranslation();
  const agentName =
    (result?.['agent_name'] as string | undefined) ??
    (params['agent_id'] as string | undefined) ??
    t('agent.agentToolCards.agentFallback');
  const sessionId = result?.['session_id'] as string | undefined;
  const mode =
    (result?.['mode'] as string | undefined) ?? (params['mode'] as string | undefined) ?? 'run';
  const message = params['message'] as string | undefined;

  return (
    <div className="rounded-lg border border-emerald-200 dark:border-emerald-800/50 bg-emerald-50/50 dark:bg-emerald-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-emerald-100/60 dark:bg-emerald-900/30">
        <Rocket size={16} className="text-emerald-600 dark:text-emerald-400" />
        <span className="text-xs font-semibold text-emerald-800 dark:text-emerald-200">
          {t('agent.agentToolCards.spawnAgent')}
        </span>
        <span className="text-2xs text-emerald-600/70 dark:text-emerald-400/60 bg-emerald-200/60 dark:bg-emerald-800/40 px-1.5 py-0.5 rounded">
          {mode}
        </span>
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      <div className="px-3 py-2 space-y-1.5">
        <div className="flex items-center gap-2">
          <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-12 shrink-0">
            {t('agent.agentToolCards.agent')}
          </span>
          <span className="text-xs font-medium text-slate-700 dark:text-slate-200">
            {agentName}
          </span>
        </div>
        {sessionId && (
          <div className="flex items-center gap-2">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-12 shrink-0">
              {t('agent.agentToolCards.session')}
            </span>
            <code className="text-2xs text-slate-500 dark:text-slate-400 font-mono bg-slate-100 dark:bg-slate-800 px-1.5 py-0.5 rounded">
              {sessionId.slice(0, 12)}…
            </code>
          </div>
        )}
        {message && (
          <div className="flex items-start gap-2 mt-1">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-12 shrink-0 pt-0.5">
              {t('agent.agentToolCards.task')}
            </span>
            <span className="text-xs-plus text-slate-600 dark:text-slate-300 leading-relaxed">
              {truncate(message, 200)}
            </span>
          </div>
        )}
        {error && (
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1 mt-1">
            {error}
          </div>
        )}
      </div>
    </div>
  );
}

interface AgentStopCardProps {
  params: Record<string, unknown>;
  result: Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentStopCard({ params, result, status, error, duration }: AgentStopCardProps) {
  const { t } = useTranslation();
  const sessionId = params['session_id'] as string | undefined;
  const cascade = params['cascade'] as boolean | undefined;
  const stopped = result?.['stopped_sessions'] as string[] | undefined;
  const count = (result?.['count'] as number | undefined) ?? stopped?.length ?? 0;

  return (
    <div className="rounded-lg border border-red-200 dark:border-red-800/50 bg-red-50/50 dark:bg-red-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-red-100/60 dark:bg-red-900/30">
        <CircleStop size={16} className="text-red-600 dark:text-red-400" />
        <span className="text-xs font-semibold text-red-800 dark:text-red-200">
          {t('agent.agentToolCards.stopAgent')}
        </span>
        {cascade && (
          <span className="text-2xs text-red-600/70 dark:text-red-400/60 bg-red-200/60 dark:bg-red-800/40 px-1.5 py-0.5 rounded">
            {t('agent.agentToolCards.cascade')}
          </span>
        )}
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      <div className="px-3 py-2 space-y-1.5">
        {sessionId && (
          <div className="flex items-center gap-2">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-14 shrink-0">
              {t('agent.agentToolCards.session')}
            </span>
            <code className="text-2xs text-slate-500 dark:text-slate-400 font-mono bg-slate-100 dark:bg-slate-800 px-1.5 py-0.5 rounded">
              {sessionId.slice(0, 12)}…
            </code>
          </div>
        )}
        {status === 'success' && (
          <div className="flex items-center gap-2">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-14 shrink-0">
              {t('agent.agentToolCards.stopped')}
            </span>
            <span className="text-xs text-slate-600 dark:text-slate-300">
              {t('agent.agentToolCards.sessionCount', { count })}
            </span>
          </div>
        )}
        {error && (
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1 mt-1">
            {error}
          </div>
        )}
      </div>
    </div>
  );
}

interface AgentSendCardProps {
  params: Record<string, unknown>;
  result: Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentSendCard({ params, result, status, error, duration }: AgentSendCardProps) {
  const { t } = useTranslation();
  const agentId = params['agent_id'] as string | undefined;
  const message = params['message'] as string | undefined;
  const targetSession =
    (result?.['session_id'] as string | undefined) ?? (params['session_id'] as string | undefined);

  return (
    <div className="rounded-lg border border-blue-200 dark:border-blue-800/50 bg-blue-50/50 dark:bg-blue-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-blue-100/60 dark:bg-blue-900/30">
        <Send size={16} className="text-blue-600 dark:text-blue-400" />
        <span className="text-xs font-semibold text-blue-800 dark:text-blue-200">
          {t('agent.agentToolCards.sendMessage')}
        </span>
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      <div className="px-3 py-2 space-y-1.5">
        {agentId && (
          <div className="flex items-center gap-2">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-8 shrink-0">
              {t('agent.agentToolCards.to')}
            </span>
            <span className="text-xs font-medium text-slate-700 dark:text-slate-200">
              {truncate(agentId, 24)}
            </span>
          </div>
        )}
        {targetSession && (
          <div className="flex items-center gap-2">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-8 shrink-0">
              {t('agent.agentToolCards.sessionShort')}
            </span>
            <code className="text-2xs text-slate-500 dark:text-slate-400 font-mono bg-slate-100 dark:bg-slate-800 px-1.5 py-0.5 rounded">
              {targetSession.slice(0, 12)}…
            </code>
          </div>
        )}
        {message && (
          <div className="flex items-start gap-2 mt-1">
            <span className="text-2xs font-semibold uppercase tracking-label text-content-tertiary w-8 shrink-0 pt-0.5">
              {t('agent.agentToolCards.messageShort')}
            </span>
            <span className="text-xs-plus text-slate-600 dark:text-slate-300 leading-relaxed">
              {truncate(message, 200)}
            </span>
          </div>
        )}
        {error && (
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1 mt-1">
            {error}
          </div>
        )}
      </div>
    </div>
  );
}

interface AgentListCardProps {
  result: unknown[] | Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentListCard({ result, status, error, duration }: AgentListCardProps) {
  const { t } = useTranslation();
  const agents = Array.isArray(result) ? result : [];

  return (
    <div className="rounded-lg border border-violet-200 dark:border-violet-800/50 bg-violet-50/50 dark:bg-violet-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-violet-100/60 dark:bg-violet-900/30">
        <Users size={16} className="text-violet-600 dark:text-violet-400" />
        <span className="text-xs font-semibold text-violet-800 dark:text-violet-200">
          {t('agent.agentToolCards.availableAgents')}
        </span>
        {agents.length > 0 && (
          <span className="text-2xs text-violet-600/70 dark:text-violet-400/60 bg-violet-200/60 dark:bg-violet-800/40 px-1.5 py-0.5 rounded">
            {agents.length}
          </span>
        )}
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      {agents.length > 0 && (
        <div className="px-3 py-2 space-y-1.5">
          {agents.map((agent, i) => {
            const a = agent as Record<string, unknown>;
            const name =
              (a['display_name'] as string | undefined) ??
              (a['name'] as string | undefined) ??
              t('agent.agentToolCards.unknown');
            const canSpawn = a['can_spawn'] as boolean | undefined;
            const id = (a['id'] as string | undefined) ?? String(i);
            return (
              <div
                key={id}
                className="flex items-center gap-2 py-1 px-2 rounded bg-white/60 dark:bg-slate-800/40"
              >
                <Bot size={14} className="text-violet-500 dark:text-violet-400" />
                <span className="text-xs font-medium text-slate-700 dark:text-slate-200 flex-1">
                  {name}
                </span>
                {canSpawn && (
                  <span className="text-2xs text-emerald-600 dark:text-emerald-400 bg-emerald-100 dark:bg-emerald-900/40 px-1.5 py-0.5 rounded">
                    {t('agent.agentToolCards.spawnable')}
                  </span>
                )}
              </div>
            );
          })}
        </div>
      )}
      {error && (
        <div className="px-3 pb-2">
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1">
            {error}
          </div>
        </div>
      )}
    </div>
  );
}

interface AgentSessionsCardProps {
  result: unknown[] | Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentSessionsCard({ result, status, error, duration }: AgentSessionsCardProps) {
  const { t } = useTranslation();
  const sessions = Array.isArray(result) ? result : [];

  return (
    <div className="rounded-lg border border-amber-200 dark:border-amber-800/50 bg-amber-50/50 dark:bg-amber-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-amber-100/60 dark:bg-amber-900/30">
        <Network size={16} className="text-amber-600 dark:text-amber-400" />
        <span className="text-xs font-semibold text-amber-800 dark:text-amber-200">
          {t('agent.agentToolCards.activeSessions')}
        </span>
        {sessions.length > 0 && (
          <span className="text-2xs text-amber-600/70 dark:text-amber-400/60 bg-amber-200/60 dark:bg-amber-800/40 px-1.5 py-0.5 rounded">
            {sessions.length}
          </span>
        )}
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      {sessions.length > 0 && (
        <div className="px-3 py-2 space-y-1.5">
          {sessions.map((session, i) => {
            const s = session as Record<string, unknown>;
            const childId = (s['child_session_id'] as string | undefined) ?? String(i);
            const agentId = s['child_agent_id'] as string | undefined;
            const st = (s['status'] as string | undefined) ?? 'unknown';
            const statusLabel =
              st === 'running'
                ? t('agent.agentToolCards.sessionStatus.running')
                : st === 'completed'
                  ? t('agent.agentToolCards.sessionStatus.completed')
                  : st === 'unknown'
                    ? t('agent.agentToolCards.sessionStatus.unknown')
                    : st;
            const mode = s['mode'] as string | undefined;
            const taskSummary = s['task_summary'] as string | undefined;
            return (
              <div
                key={childId}
                className="flex items-start gap-2 py-1.5 px-2 rounded bg-white/60 dark:bg-slate-800/40"
              >
                <Terminal size={14} className="text-amber-500 dark:text-amber-400 mt-0.5" />
                <div className="flex-1 min-w-0">
                  <div className="flex items-center gap-2">
                    <code className="text-2xs text-slate-500 dark:text-slate-400 font-mono">
                      {childId.slice(0, 12)}…
                    </code>
                    {agentId && (
                      <span className="text-2xs text-slate-600 dark:text-slate-300">
                        {truncate(agentId, 16)}
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-2 mt-0.5">
                    <span
                      className={`text-2xs font-semibold uppercase tracking-label px-1.5 py-0.5 rounded ${
                        st === 'running'
                          ? 'bg-blue-100 dark:bg-blue-900/40 text-blue-600 dark:text-blue-400'
                          : st === 'completed'
                            ? 'bg-emerald-100 dark:bg-emerald-900/40 text-emerald-600 dark:text-emerald-400'
                            : 'bg-slate-100 dark:bg-slate-800 text-slate-500 dark:text-slate-400'
                      }`}
                    >
                      {statusLabel}
                    </span>
                    {mode && <span className="text-2xs text-content-tertiary">{mode}</span>}
                  </div>
                  {taskSummary && (
                    <div className="text-2xs text-slate-500 dark:text-slate-400 mt-0.5 truncate">
                      {truncate(taskSummary, 100)}
                    </div>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
      {error && (
        <div className="px-3 pb-2">
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1">
            {error}
          </div>
        </div>
      )}
    </div>
  );
}

interface AgentHistoryCardProps {
  params: Record<string, unknown>;
  result: unknown[] | Record<string, unknown> | null;
  status: 'running' | 'success' | 'error' | 'cancelled';
  error?: string | undefined;
  duration?: number | undefined;
}

function AgentHistoryCard({ params, result, status, error, duration }: AgentHistoryCardProps) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const messages = Array.isArray(result) ? result : [];
  const sessionId = params['session_id'] as string | undefined;
  const visibleMessages = expanded ? messages : messages.slice(0, 3);

  return (
    <div className="rounded-lg border border-slate-200 dark:border-slate-700/50 bg-slate-50/50 dark:bg-slate-950/20 overflow-hidden">
      <div className="flex items-center gap-2.5 px-3 py-2 bg-slate-100/60 dark:bg-slate-800/30">
        <History size={16} className="text-slate-600 dark:text-slate-400" />
        <span className="text-xs font-semibold text-slate-800 dark:text-slate-200">
          {t('agent.agentToolCards.sessionHistory')}
        </span>
        {sessionId && (
          <code className="text-2xs text-slate-500 dark:text-slate-400 font-mono bg-slate-200/60 dark:bg-slate-700/40 px-1.5 py-0.5 rounded">
            {sessionId.slice(0, 12)}…
          </code>
        )}
        {messages.length > 0 && (
          <span className="text-2xs text-slate-500 dark:text-slate-400">
            {t('agent.agentToolCards.messageCount', { count: messages.length })}
          </span>
        )}
        <div className="ml-auto">
          <StatusBadge status={status} duration={duration} />
        </div>
      </div>
      {visibleMessages.length > 0 && (
        <div className="px-3 py-2 space-y-1">
          {visibleMessages.map((msg, i) => {
            const m = msg as Record<string, unknown>;
            const role = (m['message_type'] as string | undefined) ?? 'message';
            const content = (m['content'] as string | undefined) ?? '';
            const from = m['from_agent_id'] as string | undefined;
            return (
              <div
                key={(m['id'] as string | undefined) ?? String(i)}
                className="flex items-start gap-2 py-1 px-2 rounded bg-white/60 dark:bg-slate-800/40"
              >
                <span
                  className={`text-2xs font-semibold uppercase tracking-label px-1.5 py-0.5 rounded shrink-0 mt-0.5 ${
                    role === 'task' || role === 'request'
                      ? 'bg-blue-100 dark:bg-blue-900/40 text-blue-600 dark:text-blue-400'
                      : role === 'response' || role === 'result'
                        ? 'bg-emerald-100 dark:bg-emerald-900/40 text-emerald-600 dark:text-emerald-400'
                        : 'bg-slate-100 dark:bg-slate-800 text-slate-500 dark:text-slate-400'
                  }`}
                >
                  {role}
                </span>
                {from && (
                  <span className="text-2xs text-content-tertiary shrink-0">
                    {truncate(from, 12)}
                  </span>
                )}
                <span className="text-xs-plus text-slate-600 dark:text-slate-300 leading-relaxed min-w-0 break-words">
                  {truncate(content, 300)}
                </span>
              </div>
            );
          })}
          {messages.length > 3 && (
            <button
              type="button"
              onClick={(event) => {
                event.stopPropagation();
                setExpanded((v) => !v);
              }}
              onKeyDown={(event) => {
                event.stopPropagation();
              }}
              className="text-2xs text-blue-600 dark:text-blue-400 hover:underline cursor-pointer px-2 py-0.5"
            >
              {expanded
                ? t('agent.agentToolCards.showLess')
                : t('agent.agentToolCards.showMore', { count: messages.length - 3 })}
            </button>
          )}
        </div>
      )}
      {error && (
        <div className="px-3 pb-2">
          <div className="text-xs-plus text-red-600 dark:text-red-400 bg-red-50 dark:bg-red-950/30 rounded px-2 py-1">
            {error}
          </div>
        </div>
      )}
    </div>
  );
}

interface AgentToolStepCardProps {
  toolName: string;
  input?: Record<string, unknown>;
  output?: string | Record<string, unknown>;
  status: 'running' | 'success' | 'error' | 'cancelled';
  isError?: boolean;
  duration?: number;
  onAgentSessionSelect?: ((sessionId: string) => void) | undefined;
}

function sessionIdFromAgentTool(
  toolName: string,
  params: Record<string, unknown>,
  result: Record<string, unknown> | unknown[] | null
): string | null {
  const inputSessionId = params['session_id'];
  if (typeof inputSessionId === 'string' && inputSessionId.trim().length > 0) {
    return inputSessionId;
  }

  if (Array.isArray(result)) return null;

  const resultSessionId = result?.['session_id'];
  if (typeof resultSessionId === 'string' && resultSessionId.trim().length > 0) {
    return resultSessionId;
  }

  if (toolName === 'agent_spawn') {
    const childSessionId = result?.['child_session_id'];
    if (typeof childSessionId === 'string' && childSessionId.trim().length > 0) {
      return childSessionId;
    }
  }

  return null;
}

export const AgentToolStepCard = memo(function AgentToolStepCard({
  toolName,
  input,
  output,
  status,
  isError,
  duration,
  onAgentSessionSelect,
}: AgentToolStepCardProps) {
  const { t } = useTranslation();
  const errorMsg = isError && typeof output === 'string' ? output : undefined;
  const parsed = output ? parseResult(output) : null;
  const params = input ?? {};
  const selectedSessionId = sessionIdFromAgentTool(toolName, params, parsed);

  let card: React.ReactNode;

  switch (toolName) {
    case 'agent_spawn':
      card = (
        <AgentSpawnCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_stop':
      card = (
        <AgentStopCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_send':
      card = (
        <AgentSendCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_list':
      card = <AgentListCard result={parsed} status={status} error={errorMsg} duration={duration} />;
      break;
    case 'agent_sessions':
      card = (
        <AgentSessionsCard result={parsed} status={status} error={errorMsg} duration={duration} />
      );
      break;
    case 'agent_history':
      card = (
        <AgentHistoryCard
          params={params}
          result={parsed}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    default:
      return null;
  }

  if (selectedSessionId && onAgentSessionSelect) {
    return (
      <div className="flex flex-col gap-1">
        {card}
        <button
          type="button"
          onClick={() => {
            onAgentSessionSelect(selectedSessionId);
          }}
          className="self-start rounded px-1 text-2xs text-blue-600 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50 dark:text-blue-400"
        >
          {t('agent.agentToolCards.viewSession', 'View agent session')}
        </button>
      </div>
    );
  }

  return card;
});

interface AgentToolCardProps {
  event: ActEvent;
  observeEvent?: ObserveEvent | undefined;
}

export const AgentToolCard = memo(function AgentToolCard({
  event,
  observeEvent,
}: AgentToolCardProps) {
  const status: 'running' | 'success' | 'error' | 'cancelled' = observeEvent
    ? observeEvent.isError
      ? 'error'
      : 'success'
    : (getPersistedToolStatus(event.execution?.status) ?? 'running');
  const duration = observeEvent
    ? observeEvent.timestamp - event.timestamp
    : event.execution?.duration;
  const errorMsg = observeEvent?.isError
    ? (observeEvent.toolOutput ?? undefined)
    : status === 'error'
      ? (event.execution?.error ?? undefined)
      : undefined;
  const parsed = observeEvent?.toolOutput ? parseResult(observeEvent.toolOutput) : null;
  const params = event.toolInput;
  const toolName = event.toolName;

  let card: React.ReactNode;

  switch (toolName) {
    case 'agent_spawn':
      card = (
        <AgentSpawnCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_stop':
      card = (
        <AgentStopCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_send':
      card = (
        <AgentSendCard
          params={params}
          result={parsed && !Array.isArray(parsed) ? parsed : null}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    case 'agent_list':
      card = <AgentListCard result={parsed} status={status} error={errorMsg} duration={duration} />;
      break;
    case 'agent_sessions':
      card = (
        <AgentSessionsCard result={parsed} status={status} error={errorMsg} duration={duration} />
      );
      break;
    case 'agent_history':
      card = (
        <AgentHistoryCard
          params={params}
          result={parsed}
          status={status}
          error={errorMsg}
          duration={duration}
        />
      );
      break;
    default:
      return null;
  }

  return (
    <div className="flex flex-col gap-1">
      <AgentSection
        icon="smart_toy"
        iconBg="bg-indigo-100 dark:bg-indigo-800/30"
        opacity={status !== 'running'}
      >
        {card}
      </AgentSection>
      <div className="pl-12">
        <TimeBadge timestamp={event.timestamp} />
      </div>
    </div>
  );
});
