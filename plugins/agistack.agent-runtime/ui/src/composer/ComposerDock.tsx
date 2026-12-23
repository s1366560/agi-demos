import { SessionOptions } from './SessionOptions';
import { ContextMeter } from './ContextMeter';
import { usePlusMenuPosition } from './usePlusMenuPosition';
import { useComposerSize } from './useComposerSize';
import { useAgentRuntime } from '../AgentRuntimeContext';
import { useSessionStore } from '../sessionStore';
import { useAgentPorts } from '../ports';
import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUp,
  AtSign,
  ChevronRight,
  Compass,
  Download,
  FileCode,
  Folder,
  GitFork,
  Minimize2,
  Paperclip,
  Plus,
  RefreshCw,
  Shield,
  ShieldAlert,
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
} from './inputTrigger';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@agistack/plugin-ui-sdk';
import { useAttachmentUrl } from '@agistack/ui-primitives';

import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { PresetSummaryDto } from '@agistack/plugin-contracts/generated/PresetSummaryDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';

export interface ComposerDockProps {
  activeSessionId: string | null;
  draft: string;
  onDraftChange: (next: string) => void;
  isStreaming: boolean;
  isWelcomeEmpty: boolean;
  executionMode: string;
  permissionPreset: string | null;
  unavailablePreset: boolean;
  steer: boolean;
  reviewing?: boolean;
  canSubmit: boolean;
  presets: readonly PresetSummaryDto[];
  selectedPresetId: string | null;
  onSelectPreset: (presetId: string | null) => void;
  onOpenPermissionsSettings?: () => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void | Promise<void>;
  onOpenModelsSettings?: () => void;
  stagedAttachments: readonly AttachmentMetaDto[];
  uploading: boolean;
  uploadErr: string | null;
  onAttachFiles: (files: FileList | null) => Promise<void>;
  onRemoveAttachment: (id: string) => void;
  snapshot?: SessionSnapshotDto;
  slashCommands: ReadonlyMap<string, (() => void) | undefined>;
  onSubmit: () => void;
  onCancel: () => void;
  textareaRef: React.RefObject<HTMLTextAreaElement | null>;
}

export function StagedImage({file}:{file:Pick<AttachmentMetaDto,'id'|'filename'|'url'>}) {
  const source=useAttachmentUrl();
  const Preview=source?.Preview;
  const thumbnail=(src?:string) => <img src={src} alt={file.filename}
    style={{width:16,height:16,borderRadius:4,objectFit:'cover'}}/>;
  if (!source || file.id.startsWith('local-')) return thumbnail(file.url);
  return Preview ? <Preview id={file.id}>{thumbnail}</Preview> : thumbnail(source(file.id));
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
    case 'compact':
      return <Minimize2 size={13} />;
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
  onOpenPermissionsSettings,
  unavailablePreset,
  canSubmit: readyToSubmit,
  steer,
  reviewing,
  onChangeExecutionMode,
  onOpenModelsSettings,
  stagedAttachments,
  uploading,
  uploadErr,
  onAttachFiles,
  onRemoveAttachment,
  snapshot,
  slashCommands,
  onSubmit,
  onCancel,
  textareaRef,
}: ComposerDockProps): React.JSX.Element {
  const { t } = useI18n();
  const { localSession, editDraft, copyEnvironment } = useAgentRuntime();
  const summary = useSessionStore(s => activeSessionId ? s.sessionSummaries[activeSessionId] : undefined);
  const selection = localSession?.selection;
  const { workspace, workspaceRevision: revision, skillsRevision, listSkills, ModelSelector, ModeToggle, TodoDock } = useAgentPorts();
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [plusOpen, setPlusOpen] = useState(false);
  const [changingMode, setChangingMode] = useState(false);
  const canSubmit = readyToSubmit && !changingMode;
  const [activeIndex, setActiveIndex] = useState(0);
  const [atFiles, setAtFiles] = useState<WorkspaceFileEntryDto[]>([]);
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [dismissed, setDismissed] = useState(false);
  const suggestions = useRef<HTMLDivElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const [draggingFiles, setDraggingFiles] = useState(false);
  const canAttach = !isStreaming;
  const showSubmit = !isStreaming || reviewing || !!draft.trim() || stagedAttachments.length > 0;
  usePlusMenuPosition(plusOpen, addButton, suggestions);

  const detected = useMemo(() => detectDraftTrigger(draft), [draft]);
  const activeMode: TriggerMode = plusOpen ? 'plus' : dismissed ||
    (detected?.mode === 'at' && !workspace) ? null : detected?.mode ?? null;
  const dismiss = () => {
    setPlusOpen(false);
    setDismissed(true);
  };

  useEffect(() => {
    if (!activeMode) return;
    const outside = (e: Event) => {
      const target = e.target as Node;
      if (addButton.current?.contains(target) || suggestions.current?.contains(target) ||
          textareaRef.current?.contains(target)) return;
      dismiss();
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
    };
  }, [activeMode, textareaRef]);

  const placeholder = steer
    ? t(reviewing ? 'supervision.placeholder' : 'composer.placeholderSteer')
    : executionMode === 'plan'
      ? t('composer.placeholderPlan')
      : t('composer.placeholder');
  useComposerSize(textareaRef, draft, isWelcomeEmpty, placeholder);

  useEffect(() => {
    setAtFiles([]);
    if (activeMode !== 'at' || !workspace || (!activeSessionId && workspace.draft && !selection)) return;
    const params = new URLSearchParams({ q: detected?.query ?? '', limit: '12' });
    if (activeSessionId) params.set('session_id', activeSessionId);
    let cancelled = false;
    const timer = setTimeout(() => {
      void workspace.files(params,selection)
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
  }, [activeMode, activeSessionId, detected?.query, workspace, revision, selection]);

  useEffect(() => {
    setSkills([]);
    if (activeMode !== 'slash') return;
    let cancelled = false;
    const draftScope = !activeSessionId && workspace?.draft && !selection ? null : selection;
    void listSkills(activeSessionId, draftScope)
      .then((list) => {
        if (!cancelled) {
          setSkills(
            list.filter((s) => s.enabled && (s.invocation?.user_invocable ?? true)),
          );
        }
      })
      .catch(() => {
        if (!cancelled) setSkills([]);
      });
    return () => {
      cancelled = true;
    };
  }, [activeMode, activeSessionId, listSkills, revision, skillsRevision, selection, workspace]);

  // Document-level drag & drop intake
  useEffect(() => {
    if (!canAttach) {
      setDraggingFiles(false);
      return undefined;
    }
    let depth = 0;
    const isModalDrop = (e: DragEvent) => e.defaultPrevented ||
      (e.target instanceof Element && e.target.closest('dialog[open], [aria-modal="true"]'));
    const onDragEnter = (e: DragEvent): void => {
      if (isModalDrop(e)) return;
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
      if (!canAttach) return;
      if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
        const blocked = isModalDrop(e);
        e.preventDefault();
        if (!blocked) void onAttachFiles(e.dataTransfer.files);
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
  }, [canAttach, onAttachFiles]);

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
      const base = buildCommandItems({ executionMode, t: (k) => t(k) })
        .filter(item => {
          if (activeMode === 'plus') {
            if (item.section === 'add') {
              return item.icon === 'at'
                ? !!workspace
                : canAttach && (!!activeSessionId || !!localSession);
            }
            // The mode switch in this menu changes modes without clearing a draft.
            return item.section === 'commands' && item.icon !== 'plan' && item.icon !== 'execute'
              && !!slashCommands.get(item.value);
          }
          return item.section === 'commands' && !!slashCommands.get(item.value);
        });
      const skillItems: TriggerItem[] =
        activeMode === 'slash'
          ? skills.map((s) => ({
              id: `skill:${s.name}`,
              section: 'skills',
              label: `/${s.name}`,
              description: s.description,
              shortcut: s.invocation && !s.invocation.model_invocable
                ? t('composer.skill.userOnly')
                : undefined,
              icon: 'skill',
              value: `/${s.name} `,
            }))
          : [];
      const query = activeMode === 'slash' && detected?.mode === 'slash' ? detected.query : '';
      return filterTriggerItems([...base, ...skillItems], query);
    }
    return [];
  }, [activeMode, activeSessionId, atFiles, canAttach, detected, executionMode, slashCommands, skills, t, workspace, localSession]);

  useEffect(() => {
    setActiveIndex(0);
  }, [activeMode, detected?.query, popoverItems.length]);

  useEffect(() => {
    suggestions.current?.querySelector('.popover-row.active')?.scrollIntoView?.({ block: 'nearest' });
  }, [activeIndex]);

  const applyItem = (item: TriggerItem, drill = false): void => {
    if (item.section === 'files') {
      if (drill && item.drillPath) {
        onDraftChange(draft.replace(/@[^\s@]*$/, `@${item.drillPath}`));
      } else {
        onDraftChange(draft.replace(/@[^\s@]*$/, `@${item.value} `));
        setAtFiles([]);
      }
      textareaRef.current?.focus();
      return;
    }
    if (item.value === '__attach__') {
      dismiss();
      if (!canAttach) return;
      fileInputRef.current?.click();
      return;
    }
    if (item.value === '__mention__') {
      setPlusOpen(false);
      setDismissed(false);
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
    slashCommands.get(item.value)?.();
    textareaRef.current?.focus();
  };

  const closeMenu = () => {
    dismiss();
    textareaRef.current?.focus();
  };

  const permissions = permissionPreset ? t('composer.perm.' + permissionPreset) : t('permissions.unknown');
  const permissionLabel = t('permissions.global') + ' · ' + permissions;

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

        <TodoDock />

        {activeMode && (plusOpen || flatIndexed.length > 0) && (
          <div
            key={activeMode}
            ref={suggestions}
            className={plusOpen ? 'composer-popover composer-menu' : 'composer-popover'}
            role={plusOpen ? 'dialog' : 'listbox'}
            aria-label={plusOpen ? t('composer.plusAria') : undefined}
            onKeyDown={e => {
              if (!plusOpen || e.nativeEvent.isComposing || e.key !== 'Escape') return;
              e.preventDefault();
              e.stopPropagation();
              closeMenu();
            }}
            data-testid={
              activeMode === 'at'
                ? 'at-file-popover'
                : activeMode === 'plus'
                  ? 'plus-command-popover'
                  : 'slash-popover'
            }
          >
            {plusOpen && (
              <div className="composer-menu-settings">
                <ModeToggle draftMode={localSession?.mode} onChangeExecutionMode={mode => {
                  const change = onChangeExecutionMode?.(mode);
                  if (change) {
                    // Keep the draft editable while the session saves its new mode.
                    setChangingMode(true);
                    const settled = () => setChangingMode(false);
                    void change.then(settled, settled);
                  }
                  closeMenu();
                }} />
                {(activeSessionId || localSession) && (
                  <SessionOptions presets={presets} selectedPresetId={selectedPresetId} onSelectPreset={onSelectPreset} />
                )}
                <SlotHost name="composer.input.left" props={{ sessionId: activeSessionId }} />
                <SlotHost name="composer.input.right" props={{ sessionId: activeSessionId }} />
              </div>
            )}
            {atCrumbs.length > 0 && (
              <div className="trigger-breadcrumbs">
                <button
                  type="button"
                  className="miller-crumb-btn"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => onDraftChange(draft.replace(/@[^\s@]*$/, '@'))}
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
                        onClick={() => onDraftChange(draft.replace(/@[^\s@]*$/, `@${prefix}`))}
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
                      role={plusOpen ? undefined : 'option'}
                      aria-selected={plusOpen ? undefined : idx === activeIndex}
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
                        {item.shortcut ?? (plusOpen ? '' : item.description)}
                        {item.drillPath && <ChevronRight size={12} />}
                      </span>
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
        )}

        <div className="composer-environment" role="group" aria-label={t('composer.environment')}>
          {workspace?.WorkspaceSelector && (summary || localSession) &&
            <React.Suspense fallback={null}>
              <div className="composer-workspace">
                <div data-plugin="agistack.dev-workspace">
                  <workspace.WorkspaceSelector session={summary ?? null} disabled={uploading}
                    value={selection ?? null} onChange={value => editDraft?.({selection:value})}
                    onCopy={value => copyEnvironment?.(value)}/>
                </div>
              </div>
            </React.Suspense>}
          <div className="composer-environment-actions">
            <SlotHost name="composer.toolbar" props={{ sessionId: activeSessionId }} />
          </div>
        </div>
        <div className="composer-pill">
          {unavailablePreset && <div role="alert" className="pill warn">{t('composer.missingPreset')}</div>}
          {uploadErr && <div className="pill err">{uploadErr}</div>}

          {reviewing && stagedAttachments.length > 0 &&
            <div role="status" className="hitl-reason">{t('supervision.noAttachments')}</div>}
          {stagedAttachments.length > 0 && (
            <div className="composer-attachments">
              {stagedAttachments.map((att) => (
                <span key={att.id} className="pill neutral">
                  {att.mime_type.startsWith('image/') && <StagedImage file={att}/>}
                  <span title={att.filename}>{att.filename}</span>
                  <button
                    type="button"
                    aria-label={t('composer.removeAttachment', { filename: att.filename })}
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
            aria-label={t('composer.message')}
            rows={isWelcomeEmpty ? 2 : 1}
            placeholder={placeholder}
            value={draft}
            onChange={(e) => {
              setDismissed(false);
              onDraftChange(e.target.value);
              if (plusOpen) setPlusOpen(false);
            }}
            onPaste={(e) => {
              if (!canAttach) return;
              const files = e.clipboardData?.files;
              if (files && files.length > 0) {
                e.preventDefault();
                void onAttachFiles(files);
              }
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (activeMode && e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                dismiss();
                return;
              }
              if (plusOpen && e.key === 'Tab') {
                if (e.shiftKey) {
                  dismiss();
                  return;
                }
                e.preventDefault();
                suggestions.current?.querySelector<HTMLElement>('button:enabled, select:enabled')?.focus();
                return;
              }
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
                if (canSubmit) onSubmit();
              }
            }}
          />

          <div className="composer-actions">
            <div className="composer-actions-left">
              <input
                ref={fileInputRef}
                type="file"
                aria-label={t('composer.attachLocalFile')}
                multiple
                disabled={isStreaming}
                style={{ display: 'none' }}
                onChange={(e) => {
                  if (!canAttach) return;
                  void onAttachFiles(e.target.files).finally(() => {
                    if (fileInputRef.current) fileInputRef.current.value = '';
                  });
                }}
              />
              <button
                type="button"
                ref={addButton}
                className="composer-plus-btn"
                data-testid="composer-plus-btn"
                aria-haspopup="dialog"
                aria-expanded={plusOpen}
                aria-label={t('composer.plusAria')}
                title={t('composer.plusAria')}
                disabled={uploading || changingMode}
                aria-busy={changingMode}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  setDismissed(true);
                  setPlusOpen((v) => !v);
                  textareaRef.current?.focus();
                }}
              >
                <Plus size={20} />
              </button>

              <button
                type="button"
                className={`session-action-btn permission-link ${permissionPreset ?? ''}`}
                aria-label={permissionLabel}
                title={permissionLabel}
                disabled={!onOpenPermissionsSettings}
                onClick={onOpenPermissionsSettings}
              >
                {permissionPreset === 'full_access' ? <ShieldAlert size={17} /> : <Shield size={17} />}
              </button>
            </div>

            <div className="composer-actions-right">
              <ContextMeter
                snapshot={snapshot}
                canCompact={Boolean(slashCommands.get('/compact')) && !isStreaming}
                onCompact={() => slashCommands.get('/compact')?.()}
              />
              <ModelSelector onOpenModelsSettings={onOpenModelsSettings} />
            </div>

            <div className="composer-submit">
              {isStreaming && (
                <button
                  type="button"
                  className="btn primary icon-only composer-stop-btn"
                  onClick={onCancel}
                  title={t('composer.stop')}
                  aria-label={t('composer.stop')}
                >
                  <Square size={12} fill="currentColor" />
                </button>
              )}
              {showSubmit && (
                <button
                  type="button"
                  className={`btn primary composer-send-btn${steer ? '' : ' icon-only'}`}
                  aria-label={t(steer ? 'composer.steer' : 'composer.send')}
                  title={t(steer ? 'composer.steer' : 'composer.send')}
                  disabled={!canSubmit}
                  onClick={onSubmit}
                >
                  {steer ? <><Zap size={15} /><span>{t('composer.steer')}</span></> : <ArrowUp size={19} />}
                </button>
              )}
            </div>
          </div>
        </div>

      </footer>
    </SlotHost>
  );
}
