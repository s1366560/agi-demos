import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Plus, Terminal, Trash2 } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import {
  folderBasename,
  getActiveWorkspaceFolders,
} from '@/components/workspace/workspaceUtils';
import { useI18n } from '@/i18n/localeRuntime';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { AgiStackTerminalWsClient, PLUGIN_IDS } from '@/services/httpBase';

import type { CreateTerminalRequest } from '@/generated/CreateTerminalRequest';
import type { TerminalSessionDto } from '@/generated/TerminalSessionDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

function stripAnsi(raw: string): string {
  return raw
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, '');
}

export function TerminalDockTab({ sdk }: { sdk?: PluginUiSdk } = {}): React.JSX.Element {
  const { t } = useI18n();
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.DEV_WORKSPACE, sdk), [sdk]);
  const [terminals, setTerminals] = useState<TerminalSessionDto[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [selectedFolder, setSelectedFolder] = useState<string>('');
  const [output, setOutput] = useState('');
  const [connected, setConnected] = useState(false);
  const [cmdInput, setCmdInput] = useState('');
  const wsRef = useRef<AgiStackTerminalWsClient | null>(null);
  const endRef = useRef<HTMLDivElement | null>(null);

  const { workspaceInfo } = useWorkspaceStore(
    useShallow((s) => ({
      workspaceInfo: s.workspaceInfo,
    })),
  );

  const folders = useMemo(() => getActiveWorkspaceFolders(workspaceInfo), [workspaceInfo]);
  const isMultiFolder = folders.length > 1;

  useEffect(() => {
    if (folders.length === 0) {
      setSelectedFolder('');
      return;
    }
    setSelectedFolder((prev) =>
      prev && folders.some((f) => f.path === prev) ? prev : folders[0].path,
    );
  }, [folders]);

  const loadTerminals = useCallback(async () => {
    try {
      const list = await routes.fetch<TerminalSessionDto[]>('/terminals');
      setTerminals(list);
      setActiveId((prev) =>
        prev && list.some((item) => item.terminal_id === prev)
          ? prev
          : (list[0]?.terminal_id ?? null),
      );
    } catch {
      // Optional when dev-workspace plugin disabled
    }
  }, [routes, workspaceInfo?.revision]);

  useEffect(() => {
    void loadTerminals();
  }, [loadTerminals]);

  useEffect(() => {
    wsRef.current?.close();
    wsRef.current = null;
    setConnected(false);
    setOutput('');
    if (!activeId) return;

    const client = new AgiStackTerminalWsClient(
      activeId,
      (frame) => {
        if (frame.type === 'output') {
          setOutput((prev) => (prev + stripAnsi(frame.data)).slice(-65_536));
        } else if (frame.type === 'exit') {
          setOutput((prev) => `${prev}\n[${frame.message}]\n`);
        }
      },
      setConnected,
      sdk?.routes.wsUrl,
    );
    wsRef.current = client;
    client.connect();

    return () => {
      client.close();
      wsRef.current = null;
    };
  }, [activeId, sdk]);

  useEffect(() => {
    if (typeof endRef.current?.scrollIntoView === 'function') {
      endRef.current.scrollIntoView({ behavior: 'auto' });
    }
  }, [output]);

  const handleCreate = async (): Promise<void> => {
    try {
      const cwd = isMultiFolder && selectedFolder ? selectedFolder : null;
      const created = await routes.fetch<TerminalSessionDto>('/terminals', {
        method: 'POST',
        body: JSON.stringify({ cwd, cols: 100, rows: 24 } satisfies CreateTerminalRequest),
      });
      setTerminals((prev) => [...prev, created]);
      setActiveId(created.terminal_id);
    } catch {
      // Ignore spawn error
    }
  };

  const handleClose = async (id: string): Promise<void> => {
    try {
      await routes.fetch<{ terminal_id: string; closed: boolean }>(
        `/terminals/${encodeURIComponent(id)}`,
        { method: 'DELETE' },
      );
      await loadTerminals();
    } catch {
      // Ignore close error
    }
  };

  const handleSubmit = (e: React.FormEvent): void => {
    e.preventDefault();
    if (!activeId) return;
    wsRef.current?.send({ type: 'input', data: `${cmdInput}\n` });
    setCmdInput('');
  };

  return (
    <div className="terminal-dock-tab" data-testid="rightbar-terminal-tab">
      <div className="rightbar-toolbar">
        <div className="terminal-tabs-inline">
          {terminals.map((term, idx) => (
            <div
              key={term.terminal_id}
              className={`terminal-pill ${term.terminal_id === activeId ? 'active' : ''}`}
              title={term.cwd}
            >
              <button
                type="button"
                className="terminal-pill-btn"
                onClick={() => setActiveId(term.terminal_id)}
              >
                <Terminal size={11} />
                <span>
                  {term.shell.split(/[\\/]/).pop() ?? 'sh'}
                  {isMultiFolder && term.cwd ? ` · ${folderBasename(term.cwd)}` : ''} #{idx + 1}
                </span>
              </button>
              <button
                type="button"
                className="terminal-pill-close"
                aria-label={`${t('common.close')} ${term.terminal_id}`}
                onClick={() => void handleClose(term.terminal_id)}
              >
                <Trash2 size={10} />
              </button>
            </div>
          ))}
          {isMultiFolder && (
            <select
              aria-label={t('workspace.spawnInFolder')}
              className="select-input compact-select terminal-folder-select"
              value={selectedFolder}
              onChange={(e) => setSelectedFolder(e.target.value)}
              data-testid="terminal-folder-select"
            >
              {folders.map((folder) => (
                <option key={folder.path} value={folder.path}>
                  {folder.name}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => void handleCreate()}
          >
            <Plus size={12} />
            {t('rightbar.tab.terminal')}
          </button>
        </div>
        <span className={`pill ${connected ? 'ok' : 'neutral'}`}>
          {connected ? t('shell.online') : t('shell.offline')}
        </span>
      </div>

      {!activeId ? (
        <div className="rightbar-empty">
          <button type="button" className="btn primary sm" onClick={() => void handleCreate()}>
            <Plus size={13} />
            {t('rightbar.tab.terminal')}
          </button>
        </div>
      ) : (
        <>
          <pre className="terminal-dock-output">
            {output || '$ '}
            <div ref={endRef} />
          </pre>
          <form className="terminal-dock-input" onSubmit={handleSubmit}>
            <span className="terminal-prompt">$</span>
            <input
              type="text"
              className="terminal-cmd-field"
              aria-label="Terminal command input"
              placeholder="Run command..."
              value={cmdInput}
              onChange={(e) => setCmdInput(e.target.value)}
            />
          </form>
        </>
      )}
    </div>
  );
}
