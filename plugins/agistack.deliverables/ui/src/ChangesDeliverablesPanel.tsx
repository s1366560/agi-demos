import React, { useCallback, useState } from 'react';
import { Copy, FileCode2, FileDiff, PackageCheck, RefreshCw, RotateCcw } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { Button, ConfirmDialog, MarkdownBody, Panel } from '@agistack/ui-primitives';
import type { WorkspaceChangeDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceChangeDto';
import { lookupDeliverablesMessage } from './locale';
import type { DeliverablesMessageKey } from './locale';
import { copyPath } from './copyPath';
import { useChanges, changeKey as fileKey, diffLineClass } from './useChanges';

function statusPillClass(status: string): string {
  const lower = status.toLowerCase();
  if (lower.includes('add') || lower.includes('new') || lower.includes('untracked')) {
    return 'pill ok';
  }
  if (lower.includes('del') || lower.includes('rem')) {
    return 'pill err';
  }
  return 'pill warn';
}

const displayName = (file: WorkspaceChangeDto) =>
  file.folder_name ? `${file.folder_name}/${file.path}` : file.path;

export function ChangesDeliverablesPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const i18n = useI18n();
  const tr = useCallback(
    (key: DeliverablesMessageKey, params?: Record<string, string | number>): string => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      const sdkVal = sdk.ui.translate(key, params);
      if (sdkVal !== key) return sdkVal;
      return lookupDeliverablesMessage(i18n.locale, key, params);
    },
    [i18n, sdk],
  );
  const {
    failure,
    copy,
    changes,
    selectedKey: selectedPath,
    setSelectedKey: setSelectedPath,
    busyKey: busyPath,
    load,
    revert,
    deliverables,
    inspection,
  } = useChanges(sdk);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [clipboard, setClipboard] = useState<'copy' | 'copied'>();
  const [pendingRevert, setPendingRevert] = useState<WorkspaceChangeDto | null>(null);

  const handleRevert = async (file: WorkspaceChangeDto): Promise<void> => {
    const path = displayName(file);
    setStatusMsg(null);
    setClipboard(undefined);
    try {
      const res = await revert(file);
      setStatusMsg(
        res.reverted
          ? tr('deliverables.reverted', { path })
          : tr('deliverables.noRevertNeeded', { path }),
      );
    } catch {
      // useChanges records failure='revert' and reports safe notice without leaking diagnostics.
    }
  };

  const handleConfirmRevert = (): void => {
    const target = pendingRevert;
    setPendingRevert(null);
    if (target) void handleRevert(target);
  };

  const handleCopyPath = async (path: string): Promise<void> => {
    setStatusMsg(null);
    try {
      await copyPath(path);
      setClipboard('copied');
    } catch {
      setClipboard('copy');
    }
  };

  const activeChange = changes.find((c) => fileKey(c) === selectedPath) ?? changes[0] ?? null;
  const totalAdded = changes.reduce((acc, c) => acc + c.added_lines, 0);
  const totalRemoved = changes.reduce((acc, c) => acc + c.removed_lines, 0);
  const loadingText = (() => {
    const common = sdk.ui.translate('common.loading');
    return common !== 'common.loading' ? common : tr('deliverables.loading');
  })();

  return (
    <Panel className="workspace-body panel-stack">
      {failure && failure !== 'changes' && (
        <div role="alert" className="pill warn">
          {copy[failure]}
        </div>
      )}
      {!failure && statusMsg && (
        <div>
          <span className="pill ok" role="status">
            {statusMsg}
          </span>
        </div>
      )}
      {!failure && !statusMsg && clipboard && (
        <div>
          <span
            className={clipboard === 'copy' ? 'pill err' : 'pill ok'}
            role={clipboard === 'copy' ? 'alert' : 'status'}
          >
            {copy[clipboard]}
          </span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <FileDiff size={15} />
            {tr('deliverables.title')}
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{tr('deliverables.filesCount', { count: changes.length })}</span>
            {changes.length > 0 && (
              <span className="pill">
                <span className="diff-add">+{totalAdded}</span>
                <span>/</span>
                <span className="diff-del">-{totalRemoved}</span>
              </span>
            )}
            <Button
              type="button"
              className="btn sm"
              disabled={busyPath !== null}
              onClick={() => void load()}
            >
              <RefreshCw size={12} />
              {tr('deliverables.refresh')}
            </Button>
          </div>
        </div>

        {inspection === 'unavailable' ? (
          <div className="empty-state">{tr('rightbar.changes.workspaceRequired')}</div>
        ) : inspection === 'failed' ? (
          <div role="alert" className="empty-state">
            {tr('rightbar.changes.failed')}
          </div>
        ) : inspection === 'loading' ? (
          <div role="status" className="empty-state">
            {loadingText}
          </div>
        ) : changes.length === 0 ? (
          <div className="empty-state">{tr('deliverables.cleanFull')}</div>
        ) : (
          <div className="diff-split">
            <div className="diff-file-pane">
              <div className="diff-pane-header">
                <span>{tr('deliverables.modifiedFiles')}</span>
                <span className="count-badge">{changes.length}</span>
              </div>
              <div className="diff-file-list">
                {changes.map((item) => {
                  const isSelected = activeChange && fileKey(activeChange) === fileKey(item);
                  return (
                    <div
                      key={fileKey(item)}
                      className={`diff-file-item ${isSelected ? 'selected' : ''}`}
                    >
                      <Button
                        type="button"
                        className="diff-file-select"
                        onClick={() => setSelectedPath(fileKey(item))}
                      >
                        <span className="diff-file-path" title={item.folder_root ?? item.path}>
                          {displayName(item)}
                        </span>
                        <span className={statusPillClass(item.status)}>{item.status}</span>
                      </Button>
                      <div className="diff-file-meta">
                        <span className="diff-stats">
                          <span className="diff-add">+{item.added_lines}</span>
                          <span className="diff-del">-{item.removed_lines}</span>
                        </span>
                        <Button
                          type="button"
                          className="btn sm danger"
                          disabled={busyPath !== null || failure === 'revert'}
                          onClick={() => setPendingRevert(item)}
                        >
                          <RotateCcw size={11} />
                          {tr('deliverables.revert')}
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>

            {activeChange && (
              <div className="diff-code-pane">
                <div className="diff-code-header">
                  <span
                    className="mono"
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 7,
                      color: 'var(--text-primary)',
                      minWidth: 0,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                    }}
                  >
                    <FileCode2
                      size={14}
                      style={{ color: 'var(--text-secondary)', flexShrink: 0 }}
                    />
                    <span>{displayName(activeChange)}</span>
                  </span>
                  <Button
                    type="button"
                    className="btn sm"
                    onClick={() =>
                      void handleCopyPath(
                        activeChange.folder_root
                          ? `${activeChange.folder_root}/${activeChange.path}`
                          : activeChange.path,
                      )
                    }
                  >
                    <Copy size={11} />
                    {tr('deliverables.copyPath')}
                  </Button>
                </div>
                <div className="diff-code-scroll">
                  {(activeChange.diff || tr('deliverables.noDiff'))
                    .split('\n')
                    .map((line, idx) => (
                      <div key={idx} className={diffLineClass(line)}>
                        <span className="diff-line-num">{idx + 1}</span>
                        <span>{line || ' '}</span>
                      </div>
                    ))}
                </div>
              </div>
            )}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <PackageCheck size={15} />
            {tr('deliverables.sectionTitle')}
          </span>
          <span className="count-badge">{deliverables.length}</span>
        </div>

        {deliverables.length === 0 ? (
          <div className="empty-state">{tr('deliverables.empty')}</div>
        ) : (
          <div className="panel-grid-2">
            {deliverables.map((d) => (
              <article key={d.id} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <strong>{d.title}</strong>
                  <span className="pill ok">{d.kind}</span>
                </div>
                {d.path && (
                  <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                    {d.path}
                  </div>
                )}
                <div className="deliverable-preview">
                  <MarkdownBody text={d.content} />
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      <ConfirmDialog
        open={pendingRevert !== null}
        destructive
        busy={busyPath !== null}
        title={tr('deliverables.confirmRevertTitle')}
        description={
          pendingRevert
            ? tr('deliverables.confirmRevertDescription', { path: displayName(pendingRevert) })
            : undefined
        }
        confirmLabel={tr('deliverables.confirmRevertAction')}
        cancelLabel={tr('deliverables.cancel')}
        onConfirm={handleConfirmRevert}
        onCancel={() => setPendingRevert(null)}
      />
    </Panel>
  );
}
