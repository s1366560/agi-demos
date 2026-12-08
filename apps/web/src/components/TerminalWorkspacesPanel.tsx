import React, { useCallback, useEffect, useRef, useState } from 'react';
import { FolderGit2, Plug, Plus, Terminal, Trash2, XCircle } from 'lucide-react';

import { apiClient, AgiStackTerminalWsClient } from '@/services/apiClient';

import type { TerminalSessionDto } from '@/generated/TerminalSessionDto';
import type { WorktreeDto } from '@/generated/WorktreeDto';

// Strip basic ANSI CSI/OSC escape codes for crisp plain-text terminal rendering
// without pulling in heavy terminal emulator bundles.
function stripAnsi(raw: string): string {
  return raw
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, '');
}

export function TerminalWorkspacesPanel(): React.JSX.Element {
  const [terminals, setTerminals] = useState<TerminalSessionDto[]>([]);
  const [activeTermId, setActiveTermId] = useState<string | null>(null);
  const [termOutput, setTermOutput] = useState<string>('');
  const [termConnected, setTermConnected] = useState(false);
  const [cmdInput, setCmdInput] = useState('');
  const wsRef = useRef<AgiStackTerminalWsClient | null>(null);
  const outputEndRef = useRef<HTMLDivElement | null>(null);

  const [worktrees, setWorktrees] = useState<WorktreeDto[]>([]);
  const [wtBranch, setWtBranch] = useState('');
  const [wtDir, setWtDir] = useState('');

  const [execdName, setExecdName] = useState('');
  const [execdMode, setExecdMode] = useState<'local' | 'docker' | 'ssh'>('local');
  const [execdTarget, setExecdTarget] = useState('');
  const [execdWorkspace, setExecdWorkspace] = useState('.');
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

  const loadAll = useCallback(async () => {
    try {
      const [terms, wts] = await Promise.all([
        apiClient.listTerminals(),
        apiClient.listWorktrees(),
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
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  useEffect(() => {
    wsRef.current?.close();
    wsRef.current = null;
    setTermConnected(false);
    setTermOutput('');
    if (!activeTermId) return;

    const client = new AgiStackTerminalWsClient(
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
  }, [activeTermId]);

  useEffect(() => {
    if (typeof outputEndRef.current?.scrollIntoView === 'function') {
      outputEndRef.current.scrollIntoView({ behavior: 'auto' });
    }
  }, [termOutput]);

  const handleSpawnTerminal = async (): Promise<void> => {
    try {
      const created = await apiClient.createTerminal({ cwd: null, cols: 100, rows: 28 });
      setTerminals((prev) => [...prev, created]);
      setActiveTermId(created.terminal_id);
      setStatusMsg(`Spawned PTY terminal ${created.terminal_id} (${created.shell}).`);
    } catch (err) {
      setStatusMsg(`Failed to spawn terminal: ${String(err)}`);
    }
  };

  const handleCloseTerminal = async (id: string): Promise<void> => {
    try {
      await apiClient.closeTerminal(id);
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
      const created = await apiClient.createWorktree({
        branch: wtBranch.trim(),
        dir_name: wtDir.trim(),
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
    if (!execdName.trim() || !execdWorkspace.trim()) return;
    try {
      const mounted = await apiClient.connectExecdWorkspace({
        name: execdName.trim(),
        mode: execdMode,
        target: execdMode === 'local' ? null : execdTarget.trim() || null,
        workspace_root: execdWorkspace.trim(),
        binary_path: null,
        call_timeout_ms: 30000,
      });
      setStatusMsg(
        `Mounted ${mounted.transport} execd workspace "${mounted.name}" (${mounted.tool_count} tools).`,
      );
      setExecdName('');
      setExecdTarget('');
    } catch (err) {
      setStatusMsg(`execd mount failed: ${String(err)}`);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {statusMsg && <div className="pill ok">{statusMsg}</div>}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <Terminal size={15} />
            Embedded Local PTY Terminal
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className={termConnected ? 'pill ok' : 'pill'}>
              {termConnected ? 'connected' : 'idle'}
            </span>
            <button type="button" className="btn primary" onClick={() => void handleSpawnTerminal()}>
              <Plus size={13} />
              New Terminal
            </button>
          </div>
        </div>

        {terminals.length > 0 && (
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            {terminals.map((t) => (
              <div
                key={t.terminal_id}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  padding: '4px 8px',
                  borderRadius: 6,
                  border: `1px solid ${t.terminal_id === activeTermId ? 'var(--accent)' : 'var(--border-subtle)'}`,
                  background:
                    t.terminal_id === activeTermId ? 'var(--accent-soft)' : 'var(--bg-elevated)',
                }}
              >
                <button
                  type="button"
                  className="mono"
                  style={{
                    background: 'transparent',
                    border: 'none',
                    cursor: 'pointer',
                    fontSize: 12,
                    padding: 0,
                  }}
                  onClick={() => setActiveTermId(t.terminal_id)}
                >
                  {t.terminal_id}
                </button>
                <button
                  type="button"
                  aria-label={`Close ${t.terminal_id}`}
                  style={{
                    background: 'transparent',
                    border: 'none',
                    cursor: 'pointer',
                    color: 'var(--text-muted)',
                    padding: 0,
                    display: 'inline-flex',
                  }}
                  onClick={() => void handleCloseTerminal(t.terminal_id)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            ))}
          </div>
        )}

        <div
          data-testid="pty-output"
          className="mono"
          style={{
            background: '#060910',
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
            padding: 12,
            minHeight: 210,
            maxHeight: 340,
            overflowY: 'auto',
            fontSize: 12,
            lineHeight: 1.45,
            whiteSpace: 'pre-wrap',
            color: '#d1fae5',
          }}
        >
          {activeTermId
            ? termOutput || '(PTY ready — type a shell command below)'
            : 'Click "New Terminal" to spawn a real local PTY shell in the active workspace.'}
          <div ref={outputEndRef} />
        </div>

        <form onSubmit={handleSendCmd} style={{ display: 'flex', gap: 8 }}>
          <input
            aria-label="Terminal command"
            className="text-input mono"
            style={{ flex: 1 }}
            placeholder="Type command and press Enter (e.g. git status, cargo test)..."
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
      </div>

      <div className="panel-grid">
        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <FolderGit2 size={15} />
              Git Worktrees
            </span>
            <span className="pill">{worktrees.length}</span>
          </div>

          <form onSubmit={(e) => void handleCreateWorktree(e)} style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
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
            <div style={{ color: 'var(--text-muted)' }}>No Git worktrees detected in workspace.</div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {worktrees.map((wt) => (
                <div
                  key={wt.path}
                  style={{
                    padding: 8,
                    borderRadius: 6,
                    background: 'var(--bg-elevated)',
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <span className="mono" style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                    {wt.path}
                  </span>
                  <span className="pill ok">{wt.branch ?? 'detached'}</span>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Plug size={15} />
              Unified agistack-execd Workspace Mount
            </span>
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            Mount a Local, Docker container, or SSH workspace via `agistack-execd` stdio MCP for byte-identical tool semantics across environments.
          </div>
          <form onSubmit={(e) => void handleConnectExecd(e)} style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                aria-label="Mount name"
                className="text-input"
                style={{ flex: 1 }}
                placeholder="Mount name (e.g. devbox)"
                value={execdName}
                onChange={(e) => setExecdName(e.target.value)}
                required
              />
              <select
                aria-label="Execd transport mode"
                className="select-input"
                value={execdMode}
                onChange={(e) => setExecdMode(e.target.value as 'local' | 'docker' | 'ssh')}
              >
                <option value="local">Local</option>
                <option value="docker">Docker (docker exec -i)</option>
                <option value="ssh">SSH (ssh -T)</option>
              </select>
            </div>
            {execdMode !== 'local' && (
              <input
                aria-label="Execd target"
                className="text-input mono"
                placeholder={execdMode === 'docker' ? 'Container ID or name' : 'user@host'}
                value={execdTarget}
                onChange={(e) => setExecdTarget(e.target.value)}
                required
              />
            )}
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                aria-label="Execd workspace root"
                className="text-input mono"
                style={{ flex: 1 }}
                placeholder="Workspace path (e.g. /workspace)"
                value={execdWorkspace}
                onChange={(e) => setExecdWorkspace(e.target.value)}
                required
              />
              <button type="submit" className="btn primary">
                <Plug size={13} />
                Mount
              </button>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}
