import { Check, ShieldAlert } from 'lucide-react';

import { useDecision } from './ActionSessions';
import { nameFor, type BotClient } from './client';
import { FileComparison } from './FileComparison';
import { useBotI18n } from './i18n';
import { formatWorkspace } from './shared';
import { DeepView, DeepViewActions, DeepViewOptions } from './ui/DeepView';
import { DeepViewDiff } from './ui/DeepViewDiff';
import { parseUnifiedDiffToBeforeAfter } from './ui/diff';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotOutcome } from '@agistack/bot-contracts/generated/BotOutcome';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

// Limit the preview to an exact typed write. Other tools and unrecognized
// arguments retain their full request to avoid hiding details of an operation.
export function writePreview(task: BotTask) {
  const grant = task.approval;
  if (
    task.state !== 'waiting_approval' ||
    grant?.kind !== 'tool' ||
    grant.tool !== 'write' ||
    grant.target !== task.target ||
    !grant.workspace ||
    !grant.arguments
  ) {
    return;
  }
  try {
    const args = JSON.parse(grant.arguments);
    if (
      typeof args?.path === 'string' &&
      args.path &&
      typeof args.content === 'string' &&
      Object.keys(args).length === 2
    ) {
      return { path: String(args.path), content: String(args.content), workspace: grant.workspace };
    }
  } catch {
    /* The full request is shown below. */
  }
}

export type LocalFileEditPreview =
  | { kind: 'edit'; path: string; before: string; after: string; workspace: string }
  | { kind: 'patch'; path: string; before: string; after: string; workspace: string };

export function localEditOrPatchPreview(task: BotTask): LocalFileEditPreview | undefined {
  const grant = task.approval;
  if (
    task.state !== 'waiting_approval' ||
    grant?.kind !== 'tool' ||
    grant.target !== task.target ||
    !grant.workspace ||
    !grant.arguments
  ) {
    return;
  }
  try {
    const args = JSON.parse(grant.arguments) as Record<string, unknown>;
    if (!args || typeof args !== 'object' || typeof args.path !== 'string' || !args.path) return;
    const keys = Object.keys(args);

    if (grant.tool === 'edit') {
      const allowed = new Set(['path', 'old_text', 'new_text', 'old_string', 'new_string', 'replace_all']);
      if (!keys.every((k) => allowed.has(k))) return;
      const before = typeof args.old_text === 'string'
        ? args.old_text
        : typeof args.old_string === 'string'
          ? args.old_string
          : undefined;
      const after = typeof args.new_text === 'string'
        ? args.new_text
        : typeof args.new_string === 'string'
          ? args.new_string
          : undefined;
      if (before !== undefined && after !== undefined) {
        return { kind: 'edit', path: args.path, before, after, workspace: grant.workspace };
      }
      return;
    }

    if (grant.tool === 'patch') {
      const allowed = new Set(['path', 'unified_diff', 'patch']);
      if (!keys.every((k) => allowed.has(k))) return;
      const rawDiff = typeof args.unified_diff === 'string'
        ? args.unified_diff
        : typeof args.patch === 'string'
          ? args.patch
          : undefined;
      if (!rawDiff) return;
      const parsed = parseUnifiedDiffToBeforeAfter(rawDiff);
      if (!parsed) return;
      return {
        kind: 'patch',
        path: args.path,
        before: parsed.before,
        after: parsed.after,
        workspace: grant.workspace,
      };
    }
  } catch {
    /* Fall back to raw tool request preview below. */
  }
}

function ApprovalBody({ task }: { task: BotTask }) {
  const { bt } = useBotI18n();
  const file = task.changes?.find((item) => item.status === 'pending');
  if (file && (!task.approval || task.approval.kind === 'file')) {
    return (
      <>
        <strong>
          {bt('bot.action.writeFile')} · <code dir="ltr">{file.path}</code>
        </strong>
        <FileComparison file={file} />
        <small>{bt('bot.action.writeFileHint')}</small>
      </>
    );
  }

  const write = writePreview(task);
  if (write) {
    return (
      <>
        <strong className="bot-text">
          {bt('bot.action.writeFile')} · {formatWorkspace(write.workspace, bt)}
        </strong>
        <small>{write.content ? bt('bot.action.contentPreview') : bt('bot.action.emptyFileWrite')}</small>
        {write.content ? (
          <DeepViewDiff
            path={write.path}
            before={null}
            content={write.content}
            previewClassName="bot-write-preview"
          />
        ) : (
          <code dir="ltr" className="bot-text">
            {write.path}
          </code>
        )}
        <details>
          <summary>{bt('bot.action.fullRequest')}</summary>
          <pre>{task.blocked_tool ? task.approval?.arguments : task.approval_text || task.approval?.arguments}</pre>
        </details>
      </>
    );
  }

  const editOrPatch = localEditOrPatchPreview(task);
  if (editOrPatch) {
    const heading = editOrPatch.kind === 'edit' ? bt('bot.action.editFile') : bt('bot.action.patchFile');
    return (
      <>
        <strong className="bot-text">
          {heading} · {formatWorkspace(editOrPatch.workspace, bt)}
        </strong>
        <DeepViewDiff path={editOrPatch.path} before={editOrPatch.before} content={editOrPatch.after} />
        <details>
          <summary>{bt('bot.action.fullRequest')}</summary>
          <pre>{task.blocked_tool ? task.approval?.arguments : task.approval_text || task.approval?.arguments}</pre>
        </details>
      </>
    );
  }

  if (task.approval?.kind === 'tool' || (!task.approval && task.target.startsWith('bot:'))) {
    try {
      const grant = task.approval ?? JSON.parse(task.approval_text);
      if (typeof grant.tool === 'string' && grant.arguments && typeof grant.workspace === 'string') {
        return (
          <>
            <div className="bot-row bot-wrap">
              <code>{grant.tool}</code>
              {grant.workspace && !grant.tool.startsWith('mcp__') && (
                <code>{formatWorkspace(grant.workspace, bt)}</code>
              )}
              {grant.tool === 'bash' && (
                <span className="pill warn">
                  {grant.network ? bt('bot.action.networkOn') : bt('bot.action.networkOff')}
                </span>
              )}
            </div>
            <pre>{task.approval ? task.approval.arguments : JSON.stringify(grant.arguments, null, 2)}</pre>
            <details>
              <summary>{bt('bot.action.fullRequest')}</summary>
              <pre>{task.approval_text}</pre>
            </details>
          </>
        );
      }
    } catch {
      /* Unstructured approval details are shown verbatim. */
    }
  }
  return <pre>{task.approval_text}</pre>;
}

export interface ActionCardProps {
  task: BotTask;
  bots: BotDefinition[];
  control: BotClient['control'];
  settled?: boolean;
  settledLabel?: string;
}

export function ActionCard({ task, control, bots, settled, settledLabel }: ActionCardProps) {
  const { bt } = useBotI18n();
  const { text: result, outcome, working, patch, submit } = useDecision(task, control);
  const choices: [BotOutcome, string][] = [
    ['verified', bt('bot.action.outcomeVerified')],
    ['unsatisfactory', bt('bot.action.outcomeUnsatisfactory')],
    ['not_executed', bt('bot.action.outcomeNotExecuted')],
    ['uncertain', bt('bot.action.outcomeUncertain')],
  ];
  const approval = task.state === 'waiting_approval';
  const details = task.approval;
  const question =
    approval &&
    (details ? details.kind === 'question' : task.approval_text.split('\n')[0].trim() === 'ask_user');
  const supported =
    !details ||
    (details.target === task.target &&
      (details.kind === 'peer' ||
        details.kind === 'question' ||
        (details.kind === 'file' && task.changes?.some((item) => item.status === 'pending')) ||
        (details.kind === 'tool' &&
          details.tool &&
          details.arguments &&
          typeof details.workspace === 'string')));
  if (!approval && task.state !== 'unknown') return null;

  const actions = approval ? (
    <DeepViewActions>
      <button
        type="button"
        className="btn primary sm"
        disabled={working || !supported || !task.approval_id || (question && !result.trim())}
        onClick={() => void submit('approve')}
      >
        <Check size={14} />
        {question ? bt('bot.action.sendAnswer') : bt('bot.action.approveOnce')}
      </button>
      <button type="button" className="btn ghost sm" disabled={working} onClick={() => void submit('deny')}>
        {bt('bot.action.deny')}
      </button>
    </DeepViewActions>
  ) : (
    <DeepViewActions>
      {!task.tracking_stopped && (
        <button
          type="button"
          className="btn sm"
          disabled={working}
          onClick={() => void submit('stop_tracking')}
        >
          {bt('bot.action.stopTracking')}
        </button>
      )}
      <button
        type="button"
        className="btn primary sm"
        disabled={working || !outcome || (outcome !== 'uncertain' && !result.trim())}
        onClick={() => void submit('resolve')}
      >
        {bt('bot.action.confirmOutcome')}
      </button>
    </DeepViewActions>
  );

  return (
    <DeepView
      title={approval ? bt('bot.action.approvalNeeded') : bt('bot.action.verifyOutcome')}
      detail={`${nameFor(task.target, bots)} · ${task.objective}`}
      icon={<ShieldAlert size={16} />}
      dotTone="warn"
      settled={settled}
      settledLabel={settledLabel}
      error={approval && !supported ? bt('bot.action.cannotVerify') : undefined}
      actions={actions}
    >
      {approval && task.blocked_tool && task.failure?.effect === 'none' && (
        <small className="bot-text">
          {task.blocked_tool} · {task.failure.code} · {bt('bot.action.notRun')}
        </small>
      )}
      {working && <small role="status">{bt('bot.action.checkingReceipt')}</small>}
      {approval ? <ApprovalBody task={task} /> : <pre>{task.result || task.progress}</pre>}
      {question && (
        <textarea
          className="text-area"
          placeholder={bt('bot.action.enterAnswer')}
          value={result}
          disabled={working}
          onChange={(e) => patch({ text: e.target.value })}
        />
      )}
      {!approval && (
        <>
          {task.tracking_stopped && <small>{bt('bot.action.trackingStopped')}</small>}
          <DeepViewOptions legend={bt('bot.action.chooseOutcome')} className="bot-outcome">
            {choices.map(([id, label]) => (
              <label className="bot-row bot-check" key={id}>
                <input
                  type="radio"
                  disabled={working}
                  checked={outcome === id}
                  onChange={() => patch({ outcome: id })}
                />
                {label}
              </label>
            ))}
          </DeepViewOptions>
          <textarea
            className="text-area"
            placeholder={bt('bot.action.evidencePlaceholder')}
            value={result}
            disabled={working}
            onChange={(e) => patch({ text: e.target.value })}
          />
        </>
      )}
    </DeepView>
  );
}
