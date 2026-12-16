import { useWorkspacePorts, type TerminalSocket } from './ports';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { FolderGit2, Plug, Plus, Terminal, Trash2, XCircle } from 'lucide-react';


import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';
import type { CreateTerminalRequest } from '@agistack/dev-workspace-contracts/generated/CreateTerminalRequest';
import type { CreateWorktreeRequest } from '@agistack/dev-workspace-contracts/generated/CreateWorktreeRequest';
import { useWorkspaceStore } from './activeWorkspace';
import type { TerminalSessionDto } from '@agistack/dev-workspace-contracts/generated/TerminalSessionDto';
import type { WorktreeDto } from '@agistack/dev-workspace-contracts/generated/WorktreeDto';

// Strip basic ANSI CSI/OSC escape codes for crisp plain-text terminal rendering
// without pulling in heavy terminal emulator bundles.
function stripAnsi(raw: string): string {
  return raw
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, '');
}

export function TerminalWorkspacesPanel(): React.JSX.Element {
  const { terminal, files: { routes }, mcp } = useWorkspacePorts();
  const scope = useWorkspaceStore((s) => s.workspaceInfo);

  const [terminals, setTerminals] = useState<TerminalSessionDto[]>([]);
  const [activeTermId, setActiveTermId] = useState<string | null>(null);
  const [termOutput, setTermOutput] = useState<string>('');
  const [termConnected, setTermConnected] = useState(false);
  const [cmdInput, setCmdInput] = useState('');
  const wsRef = useRef<TerminalSocket | null>(null);
  const outputEndRef = useRef<HTMLDivElement | null>(null);

  const [worktrees, setWorktrees] = useState<WorktreeDto[]>([]);
  const [wtBranch, setWtBranch] = useState('');
  const [wtDir, setWtDir] = useState('');

  const [execdName, setExecdName] = useState('');
  const [execdTarget, setExecdTarget] = useState('');
  const [execdWorkspace, setExecdWorkspace] = useState('.');
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [selectedMode, setExecdMode] = useState('');
  const [execdBusy, setExecdBusy] = useState(false);
  const mountEpoch = useRef(0);
  const [access, setAccess] = useState<{ owner: typeof mcp; modes: string[] }>();
  const modes = access?.owner === mcp ? access.modes : [];
  const execdMode = modes.includes(selectedMode) ? selectedMode : modes[0];
  useEffect(() => {
    const epoch = ++mountEpoch.current;
    setExecdName('');
    setExecdTarget('');
    setExecdMode('');
    setExecdWorkspace('.');
    setExecdBusy(false);
    if (!mcp) return;
    void mcp.execdModes().then(modes => {
      if (mountEpoch.current === epoch) setAccess({ owner: mcp, modes });
    }).catch(() => { if (mountEpoch.current === epoch) setAccess(undefined); });
    return () => { ++mountEpoch.current; };
  }, [mcp]);

  const loadAll = useCallback(async () => {
    try {
      const [terms, wts] = await Promise.all([
        routes.fetch<TerminalSessionDto[]>('/terminals'),
        routes.fetch<WorktreeDto[]>('/worktrees'),
      ]);
      setTerminals(terms);
      setWorktrees(wts);
      setActiveTermId((prev) =>
        prev && terms.some((t) => t.terminal_id === prev)
          ? prev
          : (terms[0]?.terminal_id ?? null),
      );
    } catch (err) {
      setStatusMsg(`Failed to load workspace services: ${String(err)}`);
    }
  }, [routes, scope?.revision]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  useEffect(() => {
    wsRef.current?.close();
    wsRef.current = null;
    setTermConnected(false);
    setTermOutput('');
    if (!activeTermId) return;

    const client = terminal(
      activeTermId,
      (frame) => {
        if (frame.type === 'output') {
          setTermOutput((prev) => (prev + stripAnsi(frame.data)).slice(-65_536));
        } else if (frame.type === 'exit') {
          setTermOutput((prev) => `${prev}\n[${frame.message}]\n`);
        }
      },
      setTermConnected,
    );
    wsRef.current = client;
    client.connect();

    return () => {
      client.close();
      wsRef.current = null;
    };
  }, [activeTermId, terminal]);

  useEffect(() => {
    if (typeof outputEndRef.current?.scrollIntoView === 'function') {
      outputEndRef.current.scrollIntoView({ behavior: 'auto' });
    }
  }, [termOutput]);

  const handleSpawnTerminal = async (): Promise<void> => {
    try {
      const created = await routes.fetch<TerminalSessionDto>('/terminals', {
        method: 'POST',
        body: JSON.stringify({ cwd: null, cols: 100, rows: 28 } satisfies CreateTerminalRequest),
      });
      setTerminals((prev) => [...prev, created]);
      setActiveTermId(created.terminal_id);
      setStatusMsg(`Spawned PTY terminal ${created.terminal_id} (${created.shell}).`);
    } catch (err) {
      setStatusMsg(`Failed to spawn terminal: ${String(err)}`);
    }
  };

  const handleCloseTerminal = async (id: string): Promise<void> => {
    try {
      await routes.fetch<{ terminal_id: string; closed: boolean }>(
        `/terminals/${encodeURIComponent(id)}`,
        { method: 'DELETE' },
      );
      setStatusMsg(`Closed terminal ${id}.`);
      await loadAll();
    } catch (err) {
      setStatusMsg(`Failed to close terminal: ${String(err)}`);
    }
  };

  const handleSendCmd = (e: React.FormEvent): void => {
    e.preventDefault();
    if (!activeTermId) return;
    wsRef.current?.send({ type: 'input', data: `${cmdInput}\n` });
    setCmdInput('');
  };

  const handleCreateWorktree = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!wtBranch.trim() || !wtDir.trim()) return;
    try {
      const created = await routes.fetch<WorktreeDto>('/worktrees', {
        method: 'POST',
        body: JSON.stringify({
          folder_root: scope?.current_root,
          revision: scope?.revision,
          branch: wtBranch.trim(),
          dir_name: wtDir.trim(),
        } satisfies CreateWorktreeRequest),
      });
      setStatusMsg(`Created Git worktree "${created.branch}" at ${created.path}.`);
      setWtBranch('');
      setWtDir('');
      await loadAll();
    } catch (err) {
      setStatusMsg(`Worktree creation failed: ${String(err)}`);
    }
  };

  const handleConnectExecd = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!mcp || !execdMode || execdBusy || !execdName.trim() || !execdWorkspace.trim()) return;
    if (execdMode !== 'local' && !execdTarget.trim()) return;
    const epoch = mountEpoch.current;
    setExecdBusy(true);
    try {
      const req: ConnectExecdRequest = {
        name: execdName.trim(),
        mode: execdMode,
        target: execdMode === 'local' ? null : execdTarget.trim() || null,
        workspace_root: execdWorkspace.trim(),
        binary_path: null,
        call_timeout_ms: 30000,
      };
      const mounted = await mcp.mountExecd(req);
      if (mountEpoch.current !== epoch) return;
      setStatusMsg(
        `Mounted ${execdMode} execd workspace "${mounted.name}" (${mounted.tool_count} tools).`,
      );
      setExecdName('');
      setExecdTarget('');
    } catch {
      if (mountEpoch.current === epoch) setStatusMsg('Mount unconfirmed. Check the MCP server list.');
    } finally {
      if (mountEpoch.current === epoch) setExecdBusy(false);
    }
  };

  return (
    <div className="panel-stack">
      {statusMsg && (
        <div>
          <span className="pill ok">{statusMsg}</span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Terminal size={15} />
            Embedded Local PTY Terminal
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className={termConnected ? 'pill ok' : 'pill'}>
              <span className={`status-dot ${termConnected ? 'ok' : ''}`} />
              {termConnected ? 'connected' : 'idle'}
            </span>
            <button type="button" className="btn primary" onClick={() => void handleSpawnTerminal()}>
              <Plus size={13} />
              New Terminal
            </button>
          </div>
        </div>

        {terminals.length > 0 && (
          <div className="terminal-tabs">
            {terminals.map((t) => (
              <div
                key={t.terminal_id}
                className={`terminal-tab ${t.terminal_id === activeTermId ? 'active' : ''}`}
              >
                <button
                  type="button"
                  className="terminal-tab-btn"
                  onClick={() => setActiveTermId(t.terminal_id)}
                >
                  {t.terminal_id}
                </button>
                <button
                  type="button"
                  aria-label={`Close ${t.terminal_id}`}
                  className="terminal-tab-close"
                  onClick={() => void handleCloseTerminal(t.terminal_id)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            ))}
          </div>
        )}

        <div data-testid="pty-output" className="terminal-viewport">
          {activeTermId
            ? termOutput || '(PTY ready — type a shell command below)'
            : 'Click "New Terminal" to spawn a real local PTY shell in the active workspace.'}
          <div ref={outputEndRef} />
        </div>

        <form onSubmit={handleSendCmd} className="terminal-cmd-bar">
          <input
            aria-label="Terminal command"
            className="text-input mono"
            style={{ flex: 1, minWidth: 0 }}
            placeholder="$ Type command and press Enter (e.g. git status, cargo test)..."
            value={cmdInput}
            disabled={!activeTermId}
            onChange={(e) => setCmdInput(e.target.value)}
          />
          <button
            type="button"
            className="btn"
            disabled={!activeTermId}
            onClick={() => wsRef.current?.send({ type: 'input', data: '\u0003' })}
            title="Send Ctrl+C"
          >
            <XCircle size={13} />
            Ctrl+C
          </button>
          <button
            type="button"
            className="btn"
            disabled={!activeTermId}
            onClick={() => setTermOutput('')}
          >
            Clear
          </button>
          <button type="submit" className="btn primary" disabled={!activeTermId}>
            Run
          </button>
        </form>
      </section>

      <div className="panel-grid-2">
        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <FolderGit2 size={15} />
              Git Worktrees
            </span>
            <span className="count-badge">{worktrees.length}</span>
          </div>

          <form
            onSubmit={(e) => void handleCreateWorktree(e)}
            style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}
          >
            <input
              aria-label="Worktree branch"
              className="text-input mono"
              style={{ flex: 1, minWidth: 130 }}
              placeholder="New branch (e.g. feat/refactor)"
              value={wtBranch}
              onChange={(e) => setWtBranch(e.target.value)}
              required
            />
            <input
              aria-label="Worktree directory"
              className="text-input mono"
              style={{ flex: 1, minWidth: 130 }}
              placeholder="Directory name"
              value={wtDir}
              onChange={(e) => setWtDir(e.target.value)}
              required
            />
            <button type="submit" className="btn primary">
              <Plus size={13} />
              Create
            </button>
          </form>

          {worktrees.length === 0 ? (
            <div className="empty-state">No Git worktrees detected in workspace.</div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {worktrees.map((wt) => (
                <div key={wt.path} className="worktree-row">
                  <span
                    className="mono"
                    style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
                  >
                    {wt.path}
                  </span>
                  <span className="pill ok">{wt.branch ?? 'detached'}</span>
                </div>
              ))}
            </div>
          )}
        </section>

        {execdMode && <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Plug size={15} />
              Mount an execd workspace
            </span>
          </div>
          <div className="card-subtitle">
            Manage connected workspaces in MCP Servers.
          </div>
          <form
            onSubmit={(e) => void handleConnectExecd(e)}
            style={{ display: 'flex', flexDirection: 'column', gap: 8 }}
          >
            <div className="execd-form-grid">
              <input
                aria-label="Mount name"
                disabled={execdBusy}
                className="text-input"
                placeholder="Mount name (e.g. devbox)"
                value={execdName}
                onChange={(e) => setExecdName(e.target.value)}
                required
              />
              <select
                aria-label="Execd transport mode"
                disabled={execdBusy}
                className="select-input"
                value={execdMode}
                onChange={(e) => { setExecdMode(e.target.value); setExecdTarget(''); }}
              >
                {modes.map(mode => <option key={mode} value={mode}>
                  {mode === 'local' ? 'Local' : mode === 'docker' ? 'Docker' : 'SSH'}
                </option>)}
              </select>
            </div>
            {execdMode !== 'local' && (
              <input
                aria-label="Execd target"
                disabled={execdBusy}
                className="text-input mono"
                placeholder={execdMode === 'docker' ? 'Container ID or name' : 'user@host'}
                value={execdTarget}
                onChange={(e) => setExecdTarget(e.target.value)}
                required
              />
            )}
            <div className="execd-submit-row">
              <input
                aria-label="Execd workspace root"
                disabled={execdBusy}
                className="text-input mono"
                style={{ flex: 1, minWidth: 0 }}
                placeholder="Workspace path (e.g. /workspace)"
                value={execdWorkspace}
                onChange={(e) => setExecdWorkspace(e.target.value)}
                required
              />
              <button type="submit" className="btn primary" disabled={execdBusy}>
                <Plug size={13} />
                Mount
              </button>
            </div>
          </form>
        </section>}
      </div>
    </div>
  );
}
