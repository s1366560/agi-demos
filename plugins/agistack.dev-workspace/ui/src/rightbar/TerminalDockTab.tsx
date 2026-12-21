import { useWorkspaceHealth } from '../WorkspaceHealth';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FolderOpen, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useI18n, type PluginSlotProps, type PluginUiSdk, type RightbarTabProps } from '@agistack/plugin-ui-sdk';
import type { CreateTerminalRequest } from '@agistack/dev-workspace-contracts/generated/CreateTerminalRequest';
import type { TerminalSessionDto } from '@agistack/dev-workspace-contracts/generated/TerminalSessionDto';
import { useFeedbackCopy, useTabIssue } from '../feedback';
import { useSessionFolders } from '../useSessionFolders';
import { useWorkspacePorts } from '../ports';
import { folderBasename, getActiveWorkspaceFolders } from '../workspaceUtils';

const TerminalScreen = lazy(() => import('./TerminalScreen'));

function terminalName(item: TerminalSessionDto) {
  return folderBasename(item.shell) + ' · ' + item.terminal_id.slice(-6);
}

/** Closing, moving or hiding a tab only detaches the stream. Only Terminate deletes a PTY. */
export function TerminalTabSlot({ sdk, props, sessionId }: PluginSlotProps<RightbarTabProps>) {
  return <TerminalDockTab key={JSON.stringify([sessionId, props.id])} sessionId={sessionId} sdk={sdk} tab={props} />;
}

export function TerminalDockTab({ sessionId = null, tab, selected, onSelect, sdk }: {
  sdk?: PluginUiSdk;
  sessionId?: string | null;
  tab?: RightbarTabProps;
  selected?: string;
  onSelect?: (id?: string) => void;
} = {}) {
  const { files: { routes } } = useWorkspacePorts();
  const { t } = useI18n();
  const {workspaceInfo:info} = useSessionFolders(sessionId);
  const folders = useMemo(() => getActiveWorkspaceFolders(info), [info]);
  const [directory, setDirectory] = useState('');
  const [bound, setBound] = useState(selected);
  const [items, setItems] = useState<TerminalSessionDto[]>();
  const [exited, setExited] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<'start'|'end'|'terminal'>();
  const [offline, setOffline] = useState(false);
  const visible = tab?.visible !== false;
  const wasVisible = useRef(visible);
  const copy = useFeedbackCopy();
  const failure = error ?? (offline ? 'offline' : undefined);
  useTabIssue(sdk, tab, sessionId, 'terminal', failure && copy[failure]);
  const report = useWorkspaceHealth()?.terminal;
  useEffect(() => {
    if (!tab && report && !busy && (failure || items)) {
      report(failure ? {session: sessionId, failure} : undefined);
    }
  }, [failure, items, busy, sessionId, report, tab]);
  const [refresh, setRefresh] = useState(0);
  const serial = useRef(0);
  const focusRequested = useRef(false);
  const scope = sessionId == null ? '' : '?session_id=' + encodeURIComponent(sessionId);
  const terminalId = tab ? (typeof tab.params?.terminalId === 'string' ? tab.params.terminalId : undefined) : bound;
  const active = items?.find(item => item.terminal_id === terminalId);
  const update = tab?.update;
  const cwd = folders.length > 1 && folders.some(f => f.path === directory) ? directory : null;
  const canChoose = !tab || !active?.alive;
  const markExited = useCallback((id: string) => {
    setExited(id);
    setItems(list => list?.map(item => item.terminal_id === id ? { ...item, alive: false } : item));
  }, []);

  // Keep failures while a tab is parked. Detach the stream, then verify
  // the list on return without creating or terminating a terminal.
  useEffect(() => {
    if (visible && !wasVisible.current && !busy) setRefresh(n => n + 1);
    wasVisible.current = visible;
  }, [visible, busy]);

  // The saved layout intentionally omits titles. Derive the chip from the verified PTY.
  useEffect(() => {
    if (active) update?.({ title: terminalName(active) });
  }, [active, update]);

  useEffect(() => {
    const request = ++serial.current;
    const controller = new AbortController();
    setBusy(false);
    setItems(undefined);
    setExited(undefined);
    void routes.fetch<TerminalSessionDto[]>('/terminals' + scope, { signal: controller.signal }).then(list => {
      if (serial.current !== request) return;
      // Never resume an unbound or foreign shell from a stale server response.
      const current = list.filter(item => (item.session_id ?? null) === sessionId);
      setItems(current);
      setError(undefined);
      if (!current.some(item=>item.terminal_id === terminalId && item.alive)) setOffline(false);
    }).catch(() => {
      if (serial.current === request) setError(previous => previous ?? 'terminal');
    });
    return () => { serial.current++; controller.abort(); };
  }, [routes, scope, sessionId, info?.revision, refresh]);

  const bind = (item?: TerminalSessionDto) => {
    setExited(undefined);
    setOffline(false);
    focusRequested.current = !!item?.alive;
    setBound(item?.terminal_id);
    onSelect?.(item?.terminal_id);
    tab?.update({
      title: item ? terminalName(item) : t('rightbar.tab.terminal'),
      contentId: item?.terminal_id ?? tab.id,
      params: item ? { terminalId: item.terminal_id } : {},
    });
  };

  const mutate = async (end?: TerminalSessionDto) => {
    if (busy || error) return;
    const request = ++serial.current;
    setBusy(true);
    setError(undefined);
    try {
      if (end) {
        await routes.fetch('/terminals/' + encodeURIComponent(end.terminal_id) + scope, { method: 'DELETE' });
        if (request !== serial.current) return;
        setItems(list => list?.filter(item => item.terminal_id !== end.terminal_id));
        bind();
      } else {
        const created = await routes.fetch<TerminalSessionDto>('/terminals', {
          method: 'POST',
          body: JSON.stringify({
            session_id: sessionId ?? undefined, cwd, cols: null, rows: 24,
          } satisfies CreateTerminalRequest),
        });
        if (request !== serial.current) return;
        if ((created.session_id ?? null) !== sessionId) throw new Error(t('terminal.missing'));
        setItems(list => [...(list ?? []), created]);
        bind(created);
      }
    } catch {
      if (request === serial.current) setError(end ? 'end' : 'start');
    } finally {
      if (request === serial.current) setBusy(false);
    }
  };

  if (!visible) return null;
  return <div className="terminal-dock-tab" data-testid="rightbar-terminal-tab">
    <div className="pty-actions">
      {canChoose && !!items?.length && <select
        data-testid="terminal-select" aria-label={t('terminal.select')} disabled={busy}
        className="select-input compact-select" value={active?.terminal_id ?? ''}
        onChange={e => bind(items.find(item => item.terminal_id === e.target.value))}>
        <option value="">{t('terminal.select')}</option>
        {items.map(item => <option key={item.terminal_id} value={item.terminal_id}>
          {terminalName(item)} · {folderBasename(item.cwd)}{item.alive ? '' : ' · ' + t('terminal.exited')}
        </option>)}
      </select>}
      {!canChoose && active && <span className="pty-name" title={active.cwd}>
        <FolderOpen size={13} /><span>{folderBasename(active.cwd)}</span>
      </span>}
      {canChoose && folders.length > 1 && <select
        className="select-input compact-select terminal-folder-select" disabled={busy}
        data-testid="terminal-folder-select" aria-label={t('workspace.spawnInFolder')}
        value={cwd ?? ''} onChange={e => setDirectory(e.target.value)}>
        <option value="">{t('terminal.defaultFolder')}</option>
        {folders.map(folder => <option key={folder.path} value={folder.path}>{folder.name}</option>)}
      </select>}
      {canChoose && <button className="btn primary sm" type="button" disabled={busy || !!error}
        data-testid="terminal-create" onClick={() => void mutate()}>
        <Plus size={13} />{t('terminal.new')}
      </button>}
      <button className="btn ghost sm" type="button" disabled={busy}
        aria-label={t('terminal.reload')} title={t('terminal.reload')} onClick={() => setRefresh(n => n + 1)}>
        <RefreshCw size={13} />
      </button>
      {active && <button type="button" className="btn ghost sm" data-testid="terminal-terminate"
        disabled={busy || !!error} title={t('terminal.terminate')} aria-label={t('terminal.terminate')}
        onClick={() => void mutate(active)}>
        <Trash2 size={13} />
      </button>}
    </div>
    {error && <div className="pty-feedback" role="alert">{copy[error]}</div>}
    {active && (active.alive || exited === active.terminal_id) ? <Suspense fallback={<div className="pty-feedback">{t('common.loading')}</div>}>
      <TerminalScreen key={active.terminal_id} terminalId={active.terminal_id} sessionId={sessionId}
        focusRequested={focusRequested} onExit={markExited} onOffline={setOffline} />
    </Suspense> : !error && <div className="pty-feedback" role="status">
      {!items ? t('common.loading') : active ? t('terminal.exited') :
        terminalId ? t('terminal.missing') : t('terminal.choose')}
    </div>}
  </div>;
}
