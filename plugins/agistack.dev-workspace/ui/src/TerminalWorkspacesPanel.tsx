import { useWorkspacePorts } from './ports';
import { useWorkspaceRuntime } from './WorkspaceProvider';
import { TerminalDockTab } from './rightbar/TerminalDockTab';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import React, { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { FolderGit2, Plug, Plus, Terminal } from 'lucide-react';

import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';
import type { CreateWorktreeRequest } from '@agistack/dev-workspace-contracts/generated/CreateWorktreeRequest';
import { useWorkspaceStore } from './activeWorkspace';
import type { WorktreeDto } from '@agistack/dev-workspace-contracts/generated/WorktreeDto';

const idle = () => () => {};

export function TerminalWorkspacesPanel({ sdk }: { sdk?: PluginUiSdk } = {}): React.JSX.Element {
  const { files: { routes }, mcp } = useWorkspacePorts();
  const scope = useWorkspaceStore((s) => s.workspaceInfo);
  const source = useWorkspaceRuntime()?.sdk.scope ?? sdk?.scope;
  const sessionId = useSyncExternalStore(source?.subscribe ?? idle, () => source?.getSnapshot().sessionId ?? null);
  const selections = useRef(new Map<string | null, string>());
  const { t } = useI18n();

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

  const loadWorktrees = useCallback(async () => {
    try {
      setWorktrees(await routes.fetch<WorktreeDto[]>('/worktrees'));
    } catch (err) {
      setStatusMsg(`Failed to load workspace services: ${String(err)}`);
    }
  }, [routes, scope?.revision]);

  useEffect(() => {
    void loadWorktrees();
  }, [loadWorktrees]);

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
      await loadWorktrees();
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
            {t('rightbar.tab.terminal')}
          </span>
        </div>
        <div className="pty-panel">
          <TerminalDockTab key={JSON.stringify(sessionId)} sessionId={sessionId}
            selected={selections.current.get(sessionId)} onSelect={id => {
              if (id) selections.current.set(sessionId, id);
              else selections.current.delete(sessionId);
            }} />
        </div>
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
