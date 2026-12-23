import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import {
  Activity, BookOpen, CalendarClock, Check, ChevronRight, Cpu,
  FolderOpen, Pencil, Settings, Shield, X,
} from 'lucide-react';

import { errorText, isActive, type BotClient } from './client';
import type { BotSection } from './Editors';
import { useBotI18n } from './i18n';
import { useModelSummary } from './ModelSettings';
import { modeOf } from './Permissions';
import { BotAvatar, type AvatarState } from './ui/Avatar';
import { MiddleEllipsis } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import { displayFolder } from './WorkspaceFolder';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface BotDetailsProps {
  bot: BotDefinition;
  tasks: BotTask[];
  client: BotClient;
  onOpenEditor: (section?: BotSection) => void;
  onOpenMemoryModal?: () => void;
  onOpenRoutines?: () => void;
}

export function formatCompactTokens(total: number): string {
  if (total >= 1_000_000) return `${(total / 1_000_000).toFixed(1)}M`;
  if (total >= 1_000) return `${(total / 1_000).toFixed(1)}K`;
  return String(total);
}

function shouldFoldText(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  return trimmed.split('\n').length > 5 || trimmed.length > 240;
}

export function BotDetails({
  bot,
  tasks,
  client,
  onOpenEditor,
  onOpenMemoryModal,
  onOpenRoutines,
}: BotDetailsProps): JSX.Element {
  const { bt } = useBotI18n();
  const [editingField, setEditingField] = useState<'name' | 'role' | 'instructions' | null>(null);
  const [draft, setDraft] = useState('');
  const [expandedInstructions, setExpandedInstructions] = useState(false);
  const [saving, setSaving] = useState(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setEditingField(null);
    setDraft('');
    setExpandedInstructions(false);
  }, [bot.id]);

  const modelSummary = useModelSummary(bot);
  const approvalMode = modeOf(bot);

  const avatarState: AvatarState = useMemo(() => {
    const active = tasks.filter((t) => !t.control && isActive(t));
    if (active.some((t) => t.state === 'waiting_approval' || t.state === 'waiting_input' || t.state === 'unknown')) {
      return 'waiting';
    }
    if (active.length > 0) return 'working';
    if (bot.model_blocked) return 'failed';
    return 'idle';
  }, [tasks, bot.model_blocked]);

  const usageStats = useMemo(() => {
    const work = tasks.filter((t) => !t.control);
    const totalTokens = work.reduce((sum, item) => sum + (item.tokens || 0), 0);
    return { totalTokens, calls: work.length };
  }, [tasks]);

  const approvalLabel = bot.autonomous
    ? bt('bot.permissions.autonomousMode')
    : approvalMode === 'read_only'
      ? bt('bot.permissions.readOnlyLabel')
      : approvalMode === 'ask_before_action'
        ? bt('bot.permissions.askLabel')
        : approvalMode === 'auto'
          ? bt('bot.permissions.autoLabel')
          : bt('bot.permissions.keepExisting');

  function startEdit(field: 'name' | 'role' | 'instructions') {
    if (saving) return;
    setEditingField(field);
    setDraft(field === 'name' ? bot.name : field === 'role' ? bot.role : bot.instructions);
  }

  function cancelEdit() {
    setEditingField(null);
    setDraft('');
  }

  async function savePatch(patch: Partial<BotDefinition>, closeInline = true) {
    if (saving) return;
    setSaving(true);
    try {
      await client.saveBot({ ...bot, ...patch });
      if (mountedRef.current && closeInline) {
        setEditingField(null);
        setDraft('');
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function commitName() {
    const nextName = draft.trim();
    if (!nextName) return;
    if (nextName === bot.name) {
      cancelEdit();
      return;
    }
    await savePatch({ name: nextName });
  }

  async function commitRole() {
    const nextRole = draft.trim();
    if (nextRole === bot.role) {
      cancelEdit();
      return;
    }
    await savePatch({ role: nextRole });
  }

  async function commitInstructions() {
    const nextInstructions = draft;
    if (nextInstructions === bot.instructions) {
      cancelEdit();
      return;
    }
    await savePatch({ instructions: nextInstructions });
  }

  const instructionsFoldable = shouldFoldText(bot.instructions);
  const folderText = displayFolder(bot.workspace, undefined, bt);

  return (
    <div className="bt-details">
      <section className="bt-details-hero">
        <BotAvatar bot={bot} size={64} state={avatarState} showBadge />

        {editingField === 'name' ? (
          <div className="bt-inline-edit">
            <div className="bt-inline-edit-row">
              <input
                type="text"
                className="text-input"
                aria-label={bt('bot.editor.botName')}
                value={draft}
                maxLength={60}
                autoFocus
                disabled={saving}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    cancelEdit();
                  } else if (e.key === 'Enter') {
                    e.preventDefault();
                    void commitName();
                  }
                }}
              />
              <button
                type="button"
                className="btn primary icon-only sm"
                aria-label={bt('bot.common.save')}
                disabled={saving || !draft.trim()}
                onClick={() => void commitName()}
              >
                <Check size={14} />
              </button>
              <button
                type="button"
                className="btn ghost icon-only sm"
                aria-label={bt('bot.common.cancel')}
                disabled={saving}
                onMouseDown={(e) => e.preventDefault()}
                onClick={cancelEdit}
              >
                <X size={14} />
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="bt-details-name-btn"
            aria-label={bt('bot.details.renameBot', { name: bot.name })}
            onClick={() => startEdit('name')}
          >
            <span className="bot-cut">{bot.name}</span>
            <Pencil size={12} className="bt-details-edit-ico" aria-hidden="true" />
          </button>
        )}

        {editingField === 'role' ? (
          <div className="bt-inline-edit">
            <div className="bt-inline-edit-row">
              <input
                type="text"
                className="text-input"
                aria-label={bt('bot.editor.role')}
                value={draft}
                maxLength={120}
                autoFocus
                disabled={saving}
                placeholder={bt('bot.details.addRole')}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    cancelEdit();
                  } else if (e.key === 'Enter') {
                    e.preventDefault();
                    void commitRole();
                  }
                }}
              />
              <button
                type="button"
                className="btn primary icon-only sm"
                aria-label={bt('bot.common.save')}
                disabled={saving}
                onClick={() => void commitRole()}
              >
                <Check size={14} />
              </button>
              <button
                type="button"
                className="btn ghost icon-only sm"
                aria-label={bt('bot.common.cancel')}
                disabled={saving}
                onMouseDown={(e) => e.preventDefault()}
                onClick={cancelEdit}
              >
                <X size={14} />
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="bt-details-role-btn"
            aria-label={bt('bot.details.editRole')}
            onClick={() => startEdit('role')}
          >
            <span className={bot.role ? 'bot-cut' : 'bot-cut bt-details-placeholder'}>
              {bot.role || bt('bot.details.addRole')}
            </span>
            <Pencil size={11} className="bt-details-edit-ico" aria-hidden="true" />
          </button>
        )}

        {(bot.is_main || bot.private || bot.disabled) && (
          <div className="bt-details-badges">
            {bot.is_main && <span className="pill">{bt('bot.details.mainBotBadge')}</span>}
            {bot.private && <span className="pill">{bt('bot.details.privateBadge')}</span>}
            {bot.disabled && <span className="pill">{bt('bot.workspace.disabled')}</span>}
          </div>
        )}

        <div className="bt-details-hero-actions">
          <button
            type="button"
            className="btn ghost sm"
            aria-label={bt('bot.details.fullSettings')}
            onClick={() => onOpenEditor()}
          >
            <Settings size={14} aria-hidden="true" />
            <span>{bt('bot.details.fullSettings')}</span>
          </button>
        </div>
      </section>

      <div className="bt-details-stack-rows">
        <button
          type="button"
          className="bt-details-row"
          onClick={() => onOpenEditor('model')}
        >
          <span className="bt-details-row-lead">
            <Cpu size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.model')}</span>
              <span className="bt-details-row-value bot-cut">
                {modelSummary}
                {bot.reasoning ? ` · ${bot.reasoning}` : ''}
              </span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            {bot.model_blocked && <span className="pill err">{bt('bot.details.modelBlocked')}</span>}
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>

        <button
          type="button"
          className="bt-details-row"
          onClick={() => onOpenEditor('permissions')}
        >
          <span className="bt-details-row-lead">
            <Shield size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.permissions')}</span>
              <span className="bt-details-row-value bot-cut">{approvalLabel}</span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <span>{bt('bot.details.configure')}</span>
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>

        <button
          type="button"
          className="bt-details-row"
          onClick={() => onOpenEditor('permissions')}
        >
          <span className="bt-details-row-lead">
            <FolderOpen size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.workingFolder')}</span>
              <span className="bt-details-row-value">
                {bot.workspace ? <MiddleEllipsis text={folderText} kind="path" /> : folderText}
              </span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>
      </div>

      <section className="bt-details-card">
        <div className="bt-details-card-head">
          <span className="bt-details-card-title">{bt('bot.editor.behaviorInstructions')}</span>
          {editingField !== 'instructions' && (
            <button
              type="button"
              className="btn ghost sm"
              aria-label={bt('bot.details.editInstructions')}
              onClick={() => startEdit('instructions')}
            >
              <Pencil size={12} aria-hidden="true" />
              <span>{bt('bot.common.edit')}</span>
            </button>
          )}
        </div>

        {editingField === 'instructions' ? (
          <div className="bt-inline-edit">
            <textarea
              className="text-area"
              rows={5}
              aria-label={bt('bot.editor.behaviorInstructions')}
              value={draft}
              autoFocus
              disabled={saving}
              placeholder={bt('bot.details.addInstructions')}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  cancelEdit();
                } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                  e.preventDefault();
                  void commitInstructions();
                }
              }}
            />
            <div className="bt-inline-edit-actions">
              <small>{bt('bot.details.saveHint')}</small>
              <div>
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={saving}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={cancelEdit}
                >
                  {bt('bot.common.cancel')}
                </button>
                <button
                  type="button"
                  className="btn primary sm"
                  disabled={saving}
                  onClick={() => void commitInstructions()}
                >
                  {bt('bot.common.save')}
                </button>
              </div>
            </div>
          </div>
        ) : bot.instructions.trim() ? (
          <>
            <div
              className={
                instructionsFoldable && !expandedInstructions
                  ? 'bt-instructions-body bt-clamp-5'
                  : 'bt-instructions-body'
              }
            >
              {bot.instructions}
            </div>
            {instructionsFoldable && (
              <button
                type="button"
                className="bt-details-link-btn"
                onClick={() => setExpandedInstructions((prev) => !prev)}
              >
                {expandedInstructions ? bt('bot.details.showLess') : bt('bot.inspector.showMore')}
              </button>
            )}
          </>
        ) : (
          <button
            type="button"
            className="bt-details-role-btn"
            onClick={() => startEdit('instructions')}
          >
            <span className="bt-details-placeholder">{bt('bot.details.addInstructions')}</span>
          </button>
        )}
      </section>

      <div className="bt-details-stack-rows">
        <button
          type="button"
          className="bt-details-row"
          onClick={() => (onOpenMemoryModal ? onOpenMemoryModal() : onOpenEditor('memory'))}
        >
          <span className="bt-details-row-lead">
            <BookOpen size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.memory')}</span>
              <span className="bt-details-row-value">
                {bot.memory.trim() ? bt('bot.details.memoryConfigured') : bt('bot.details.manageAction')}
              </span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <span>{bt('bot.details.manageAction')}</span>
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>

        <div className="bt-details-row">
          <span className="bt-details-row-lead">
            <Activity size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.usage')}</span>
              <span className="bt-details-row-value">
                {usageStats.calls > 0
                  ? bt('bot.details.usageSummary', {
                      tokens: formatCompactTokens(usageStats.totalTokens),
                      calls: usageStats.calls,
                    })
                  : bt('bot.details.usageEmpty')}
              </span>
            </span>
          </span>
        </div>

        <button
          type="button"
          className="bt-details-row"
          onClick={() => onOpenRoutines?.()}
        >
          <span className="bt-details-row-lead">
            <CalendarClock size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.routines.title')}</span>
              <span className="bt-details-row-value">{bt('bot.routines.scheduleTaskOrReport')}</span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <span>{bt('bot.details.manageAction')}</span>
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>
      </div>
    </div>
  );
}
