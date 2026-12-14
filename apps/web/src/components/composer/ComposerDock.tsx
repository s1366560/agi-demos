import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUp,
  AtSign,
  ChevronDown,
  ChevronRight,
  ClipboardList,
  Compass,
  Download,
  FileCode,
  Folder,
  GitFork,
  Paperclip,
  Plus,
  RefreshCw,
  Shield,
  Sparkles,
  Square,
  Trash2,
  X,
  Zap,
} from 'lucide-react';

import {
  buildCommandItems,
  detectDraftTrigger,
  filterTriggerItems,
  type TriggerItem,
  type TriggerMode,
} from '@/components/composer/inputTrigger';
import { ModelSelector } from '@/components/composer/ModelSelector';
import { useI18n } from '@/i18n/localeRuntime';
import { useWorkspaceRuntime } from '@/plugins/dev-workspace/WorkspaceProvider';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { useListSkills } from '@/plugins/skills-rules/SkillsProvider';
import { SlotHost } from '@/slots/SlotRegistry';

import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { PresetSummaryDto } from '@/generated/PresetSummaryDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SkillSummaryDto } from '@/generated/SkillSummaryDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { WorkspaceFileEntryDto } from '@/generated/WorkspaceFileEntryDto';

export interface ComposerDockProps {
  activeSessionId: string | null;
  draft: string;
  onDraftChange: (next: string) => void;
  isStreaming: boolean;
  isWelcomeEmpty: boolean;
  executionMode: string;
  permissionPreset: string;
  presets: readonly PresetSummaryDto[];
  selectedPresetId: string | null;
  onSelectPreset: (presetId: string | null) => void;
  onChangePermissionPreset?: (preset: string) => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
  onOpenModelsSettings?: () => void;
  stagedAttachments: readonly AttachmentMetaDto[];
  uploading: boolean;
  uploadErr: string | null;
  onAttachFiles: (files: FileList | null) => Promise<void>;
  onRemoveAttachment: (id: string) => void;
  todos: readonly TodoItemDto[];
  snapshot?: SessionSnapshotDto;
  onExecuteCommand: (cmd: string) => boolean;
  onSubmit: () => void;
  onCancel: () => void;
  textareaRef: React.RefObject<HTMLTextAreaElement | null>;
}

function TriggerIcon({ icon }: { icon: TriggerItem['icon'] }): React.JSX.Element {
  switch (icon) {
    case 'file':
      return <Paperclip size={13} />;
    case 'plan':
    case 'execute':
      return <Compass size={13} />;
    case 'at':
      return <AtSign size={13} />;
    case 'fork':
      return <GitFork size={13} />;
    case 'reload':
      return <RefreshCw size={13} />;
    case 'shield':
      return <Shield size={13} />;
    case 'export':
      return <Download size={13} />;
    case 'clear':
      return <Trash2 size={13} />;
    case 'folder':
      return <Folder size={13} />;
    case 'code':
      return <FileCode size={13} />;
    default:
      return <Sparkles size={13} />;
  }
}

export function ComposerDock({
  activeSessionId,
  draft,
  onDraftChange,
  isStreaming,
  isWelcomeEmpty,
  executionMode,
  permissionPreset,
  presets,
  selectedPresetId,
  onSelectPreset,
  onChangePermissionPreset,
  onChangeExecutionMode,
  onOpenModelsSettings,
  stagedAttachments,
  uploading,
  uploadErr,
  onAttachFiles,
  onRemoveAttachment,
  todos,
  snapshot,
  onExecuteCommand,
  onSubmit,
  onCancel,
  textareaRef,
}: ComposerDockProps): React.JSX.Element {
  const { t } = useI18n();
  const workspace = useWorkspaceRuntime();
  const revision = useWorkspaceStore((s) => s.workspaceInfo?.revision);
  const listSkills = useListSkills();
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [plusOpen, setPlusOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  const [atFiles, setAtFiles] = useState<WorkspaceFileEntryDto[]>([]);
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [todoExpanded, setTodoExpanded] = useState(false);
  const [riskConfirmOpen, setRiskConfirmOpen] = useState(false);
  const [draggingFiles, setDraggingFiles] = useState(false);

  const detected = useMemo(() => detectDraftTrigger(draft), [draft]);
  const activeMode: TriggerMode = detected ? detected.mode : plusOpen ? 'plus' : null;

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const maxHeight = 168;
    el.style.height = 'auto';
    const nextHeight = Math.min(el.scrollHeight, maxHeight);
    if (nextHeight > 0) {
      el.style.height = `${nextHeight}px`;
    }
    el.style.overflowY = el.scrollHeight > maxHeight ? 'auto' : 'hidden';
  }, [draft, isWelcomeEmpty, textareaRef]);

  useEffect(() => {
    setAtFiles([]);
    if (activeMode !== 'at' || !workspace) return;
    const params = new URLSearchParams({ q: detected?.query ?? '', limit: '12' });
    if (activeSessionId) params.set('session_id', activeSessionId);
    let cancelled = false;
    const timer = setTimeout(() => {
      void workspace.sdk.routes.fetch<WorkspaceFileEntryDto[]>(`/files?${params}`)
        .then((files) => {
          if (!cancelled) setAtFiles(files);
        })
        .catch(() => {
          if (!cancelled) setAtFiles([]);
        });
    }, 90);
    return () => {
      clearTimeout(timer);
      cancelled = true;
    };
  }, [activeMode, activeSessionId, detected?.query, workspace, revision]);

  useEffect(() => {
    setSkills([]);
    if (activeMode !== 'slash' && activeMode !== 'plus') return;
    let cancelled = false;
    void listSkills(activeSessionId)
      .then((list) => {
        if (!cancelled) setSkills(list.filter((s) => s.enabled));
      })
      .catch(() => {
        if (!cancelled) setSkills([]);
      });
    return () => {
      cancelled = true;
    };
  }, [activeMode, activeSessionId, listSkills, revision]);

  // Document-level drag & drop intake
  useEffect(() => {
    let depth = 0;
    const onDragEnter = (e: DragEvent): void => {
      if (e.dataTransfer?.types?.includes('Files')) {
        depth += 1;
        setDraggingFiles(true);
      }
    };
    const onDragOver = (e: DragEvent): void => {
      if (e.dataTransfer?.types?.includes('Files')) {
        e.preventDefault();
      }
    };
    const onDragLeave = (): void => {
      depth = Math.max(0, depth - 1);
      if (depth === 0) setDraggingFiles(false);
    };
    const onDrop = (e: DragEvent): void => {
      depth = 0;
      setDraggingFiles(false);
      if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
        e.preventDefault();
        void onAttachFiles(e.dataTransfer.files);
      }
    };
    window.addEventListener('dragenter', onDragEnter);
    window.addEventListener('dragover', onDragOver);
    window.addEventListener('dragleave', onDragLeave);
    window.addEventListener('drop', onDrop);
    return () => {
      window.removeEventListener('dragenter', onDragEnter);
      window.removeEventListener('dragover', onDragOver);
      window.removeEventListener('dragleave', onDragLeave);
      window.removeEventListener('drop', onDrop);
    };
  }, [onAttachFiles]);

  const popoverItems = useMemo<TriggerItem[]>(() => {
    if (activeMode === 'at') {
      return atFiles.map((f) => {
        const meta = f.is_dir ? t('composer.drillHint') : `${f.size_bytes} B`;
        const desc = f.folder_name ? `${f.folder_name} · ${meta}` : meta;
        return {
          id: `file:${f.folder_root ?? ''}:${f.path}`,
          section: 'files',
          label: f.path,
          description: desc,
          icon: f.is_dir ? 'folder' : 'code',
          drillPath: f.is_dir ? `${f.path.replace(/\/$/, '')}/` : undefined,
          value: f.folder_root ? `${f.folder_root.replace(/[/\\]$/, '')}/${f.path}` : f.path,
        };
      });
    }
    if (activeMode === 'plus' || activeMode === 'slash') {
      const base = buildCommandItems({ executionMode, t: (k) => t(k) });
      const skillItems: TriggerItem[] =
        activeMode === 'slash'
          ? skills.map((s) => ({
              id: `skill:${s.name}`,
              section: 'skills',
              label: `/${s.name}`,
              description: s.description,
              icon: 'skill',
              value: `/${s.name} `,
            }))
          : [];
      const query = detected?.mode === 'slash' ? detected.query : '';
      return filterTriggerItems([...base, ...skillItems], query);
    }
    return [];
  }, [activeMode, atFiles, detected, executionMode, skills, t]);

  useEffect(() => {
    setActiveIndex(0);
  }, [activeMode, popoverItems.length]);

  const applyItem = (item: TriggerItem, drill = false): void => {
    if (item.section === 'files') {
      if (drill && item.drillPath) {
        onDraftChange(draft.replace(/@[\w./-]*$/, `@${item.drillPath}`));
      } else {
        onDraftChange(draft.replace(/@[\w./-]*$/, `@${item.value} `));
        setAtFiles([]);
      }
      textareaRef.current?.focus();
      return;
    }
    if (item.value === '__attach__') {
      setPlusOpen(false);
      fileInputRef.current?.click();
      return;
    }
    if (item.value === '__mention__') {
      setPlusOpen(false);
      const sep = draft && !draft.endsWith(' ') ? ' ' : '';
      onDraftChange(`${draft}${sep}@`);
      textareaRef.current?.focus();
      return;
    }
    if (item.section === 'skills') {
      setPlusOpen(false);
      onDraftChange(item.value);
      textareaRef.current?.focus();
      return;
    }
    setPlusOpen(false);
    onExecuteCommand(item.value);
    textareaRef.current?.focus();
  };

  const handlePermissionChange = (nextPreset: string): void => {
    if (nextPreset === 'full_access' && permissionPreset !== 'full_access') {
      setRiskConfirmOpen(true);
      return;
    }
    onChangePermissionPreset?.(nextPreset);
  };

  const completedTodos = todos.filter((item) => item.status === 'completed').length;
  const todoPct = todos.length > 0 ? Math.round((completedTodos / todos.length) * 100) : 0;

  const groupedSections = useMemo(() => {
    const order: TriggerItem['section'][] = ['add', 'commands', 'skills', 'files', 'sessions'];
    return order
      .map((sec) => ({
        sec,
        items: popoverItems.filter((it) => it.section === sec),
      }))
      .filter((g) => g.items.length > 0);
  }, [popoverItems]);

  const flatIndexed = useMemo(
    () => groupedSections.flatMap((g) => g.items),
    [groupedSections],
  );

  const atCrumbs =
    activeMode === 'at' && detected?.query && detected.query.includes('/')
      ? detected.query.split('/').filter(Boolean)
      : [];

  return (
    <SlotHost name="chat.composer_wrap" props={{ sessionId: activeSessionId, isStreaming }}>
      {draggingFiles && <div className="drop-overlay">{t('composer.dropHint')}</div>}

      <footer className={`composer-dock ${isWelcomeEmpty ? 'centered' : ''}`}>
        <SlotHost name="composer.input.dock" props={{ sessionId: activeSessionId }} />

        {todos.length > 0 && (
          <div className="todo-dock-strip" data-testid="todo-checklist">
            <button
              type="button"
              className="todo-dock-header"
              aria-expanded={todoExpanded}
              onClick={() => setTodoExpanded((v) => !v)}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                <ClipboardList size={13} />
                <span>{t('composer.todoDock', { done: completedTodos, total: todos.length })}</span>
              </span>
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                <span className="pill ok">
                  {completedTodos}/{todos.length} done
                </span>
                {todoExpanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              </span>
            </button>
            <div className="checklist-track" style={{ borderRadius: 0 }} aria-hidden="true">
              <div className="checklist-fill" style={{ width: `${todoPct}%` }} />
            </div>
            {todoExpanded && (
              <div className="checklist-items" style={{ padding: 8 }}>
                {todos.map((item) => (
                  <div
                    key={item.id}
                    className={`checklist-row ${item.status === 'completed' ? 'done' : ''}`}
                  >
                    <span>{item.content}</span>
                    <span
                      className={
                        item.status === 'completed'
                          ? 'pill ok'
                          : item.status === 'in_progress'
                            ? 'pill warn'
                            : 'pill'
                      }
                    >
                      {item.status}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        {activeMode && flatIndexed.length > 0 && (
          <div
            className="composer-popover"
            role="listbox"
            data-testid={
              activeMode === 'at'
                ? 'at-file-popover'
                : activeMode === 'plus'
                  ? 'plus-command-popover'
                  : 'slash-popover'
            }
          >
            {atCrumbs.length > 0 && (
              <div className="trigger-breadcrumbs">
                <button
                  type="button"
                  className="miller-crumb-btn"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => onDraftChange(draft.replace(/@[\w./-]*$/, '@'))}
                >
                  /
                </button>
                {atCrumbs.map((seg, i) => {
                  const prefix = `${atCrumbs.slice(0, i + 1).join('/')}/`;
                  return (
                    <React.Fragment key={prefix}>
                      <span>/</span>
                      <button
                        type="button"
                        className="miller-crumb-btn"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => onDraftChange(draft.replace(/@[\w./-]*$/, `@${prefix}`))}
                      >
                        {seg}
                      </button>
                    </React.Fragment>
                  );
                })}
              </div>
            )}

            {groupedSections.map((group) => (
              <div key={group.sec}>
                {(activeMode === 'plus' || groupedSections.length > 1) && (
                  <div className="popover-section-header">
                    {t(`composer.section.${group.sec}`)}
                  </div>
                )}
                {group.items.map((item) => {
                  const idx = flatIndexed.indexOf(item);
                  return (
                    <button
                      key={item.id}
                      type="button"
                      role="option"
                      aria-selected={idx === activeIndex}
                      className={`popover-row ${idx === activeIndex ? 'active' : ''}`}
                      onMouseDown={(e) => e.preventDefault()}
                      onMouseEnter={() => setActiveIndex(idx)}
                      onClick={() => applyItem(item, false)}
                    >
                      <span
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 8,
                          minWidth: 0,
                          overflow: 'hidden',
                        }}
                      >
                        <TriggerIcon icon={item.icon} />
                        <span
                          className={item.section === 'files' ? 'mono' : ''}
                          style={{
                            fontWeight: 500,
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                            whiteSpace: 'nowrap',
                          }}
                        >
                          {item.label}
                        </span>
                      </span>
                      <span
                        className="mono"
                        style={{
                          color: 'var(--text-muted)',
                          fontSize: 11,
                          flexShrink: 0,
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 6,
                        }}
                      >
                        {item.shortcut ?? item.description ?? ''}
                        {item.drillPath && <ChevronRight size={12} />}
                      </span>
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
        )}

        <div className="composer-pill">
          {uploadErr && <div className="pill err">{uploadErr}</div>}

          {stagedAttachments.length > 0 && (
            <div className="composer-attachments">
              {stagedAttachments.map((att) => (
                <span key={att.id} className="pill neutral">
                  {att.mime_type.startsWith('image/') && (
                    <img
                      src={att.url}
                      alt={att.filename}
                      style={{ width: 16, height: 16, borderRadius: 4, objectFit: 'cover' }}
                    />
                  )}
                  <span>{att.filename}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${att.filename}`}
                    className="terminal-tab-close"
                    onClick={() => onRemoveAttachment(att.id)}
                  >
                    <X size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}

          <textarea
            ref={textareaRef}
            className="composer-textarea"
            rows={isWelcomeEmpty ? 2 : 1}
            placeholder={
              isStreaming
                ? t('composer.placeholderSteer')
                : executionMode === 'plan'
                  ? t('composer.placeholderPlan')
                  : t('composer.placeholder')
            }
            value={draft}
            onChange={(e) => {
              onDraftChange(e.target.value);
              if (plusOpen) setPlusOpen(false);
            }}
            onPaste={(e) => {
              const files = e.clipboardData?.files;
              if (files && files.length > 0) {
                e.preventDefault();
                void onAttachFiles(files);
              }
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (activeMode && flatIndexed.length > 0) {
                if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  setActiveIndex((i) => (i + 1) % flatIndexed.length);
                  return;
                }
                if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  setActiveIndex((i) => (i - 1 + flatIndexed.length) % flatIndexed.length);
                  return;
                }
                if (e.key === 'Escape') {
                  e.preventDefault();
                  setPlusOpen(false);
                  setAtFiles([]);
                  return;
                }
                if (e.key === 'Tab') {
                  e.preventDefault();
                  const chosen = flatIndexed[activeIndex] ?? flatIndexed[0];
                  if (chosen) applyItem(chosen, Boolean(chosen.drillPath));
                  return;
                }
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  const chosen = flatIndexed[activeIndex] ?? flatIndexed[0];
                  if (chosen) applyItem(chosen, false);
                  return;
                }
              }
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault();
                onSubmit();
              }
            }}
          />

          <div className="composer-actions">
            <div className="composer-actions-left">
              <input
                ref={fileInputRef}
                type="file"
                aria-label="Attach local file"
                multiple
                style={{ display: 'none' }}
                onChange={(e) => {
                  void onAttachFiles(e.target.files).finally(() => {
                    if (fileInputRef.current) fileInputRef.current.value = '';
                  });
                }}
              />
              <button
                type="button"
                className="composer-plus-btn"
                data-testid="composer-plus-btn"
                aria-haspopup="listbox"
                aria-expanded={plusOpen}
                aria-label={t('composer.plusAria')}
                title={t('composer.plusAria')}
                disabled={uploading}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  setPlusOpen((v) => !v);
                  textareaRef.current?.focus();
                }}
              >
                <Plus size={15} />
              </button>

              <label className="perm-select-wrap" title="Live tool execution permission tier">
                <Shield size={12} style={{ color: 'var(--success-text)', flexShrink: 0 }} />
                <select
                  aria-label="Permission preset"
                  className="select-input perm-select"
                  value={permissionPreset}
                  onChange={(e) => handlePermissionChange(e.target.value)}
                >
                  <option value="read_only">{t('composer.perm.read_only')}</option>
                  <option value="workspace_write">{t('composer.perm.workspace_write')}</option>
                  <option value="full_access">{t('composer.perm.full_access')}</option>
                </select>
              </label>

              {executionMode === 'plan' && (
                <button
                  type="button"
                  className="plan-active-chip"
                  onClick={() => onChangeExecutionMode?.('execute')}
                  title={t('composer.cmd.execute')}
                >
                  <Compass size={12} />
                  <span>{t('composer.planChip')}</span>
                  <X size={11} />
                </button>
              )}

              <SlotHost name="composer.input.left" props={{ sessionId: activeSessionId }} />
              <SlotHost name="composer.toolbar" props={{ sessionId: activeSessionId }} />
            </div>

            <div className="composer-actions-right">
              <SlotHost name="composer.input.right" props={{ sessionId: activeSessionId }} />

              {presets.length > 0 && (
                <select
                  aria-label="Agent preset"
                  className="model-select"
                  value={selectedPresetId ?? ''}
                  onChange={(e) => onSelectPreset(e.target.value || null)}
                >
                  {presets.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.display_name} ({p.model})
                    </option>
                  ))}
                </select>
              )}

              {isStreaming && (
                <button
                  type="button"
                  className="btn danger sm"
                  onClick={onCancel}
                  title={t('composer.stop')}
                >
                  <Square size={12} />
                  {t('composer.stop')}
                </button>
              )}
              <button
                type="button"
                className="btn primary composer-send-btn"
                disabled={(!draft.trim() && stagedAttachments.length === 0) || uploading}
                onClick={onSubmit}
              >
                {isStreaming ? (
                  <>
                    <Zap size={13} />
                    {t('composer.steer')}
                  </>
                ) : (
                  <>
                    <ArrowUp size={14} />
                    {t('composer.send')}
                  </>
                )}
              </button>
            </div>
          </div>
        </div>

        <div className="composer-subbar">
          <ModelSelector onOpenModelsSettings={onOpenModelsSettings} />
          {snapshot && (
            <div className="composer-footer-meter">
              <span>turn {snapshot.current_turn}</span>
              <span>·</span>
              <span>in {snapshot.total_usage.prompt_tokens}</span>
              <span>·</span>
              <span>out {snapshot.total_usage.completion_tokens}</span>
              <span>·</span>
              <span>cache_r {snapshot.total_usage.cached_tokens}</span>
              <span>·</span>
              <span>cache_w {snapshot.total_usage.cache_write_tokens}</span>
            </div>
          )}
        </div>
      </footer>

      {riskConfirmOpen && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={t('composer.perm.riskTitle')}
          onClick={() => setRiskConfirmOpen(false)}
        >
          <div
            className="card"
            style={{ maxWidth: 420, background: 'var(--bg-elevated-card)', boxShadow: 'var(--shadow-modal)' }}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="card-title">{t('composer.perm.riskTitle')}</div>
            <div className="card-subtitle">{t('composer.perm.riskBody')}</div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button type="button" className="btn ghost" onClick={() => setRiskConfirmOpen(false)}>
                {t('common.cancel')}
              </button>
              <button
                type="button"
                className="btn danger"
                onClick={() => {
                  setRiskConfirmOpen(false);
                  onChangePermissionPreset?.('full_access');
                }}
              >
                {t('composer.perm.riskConfirm')}
              </button>
            </div>
          </div>
        </div>
      )}
    </SlotHost>
  );
}
