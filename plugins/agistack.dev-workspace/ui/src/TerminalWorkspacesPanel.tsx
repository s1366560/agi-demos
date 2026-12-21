import { useFeedbackCopy } from './feedback';
import { useWorkspacePorts } from './ports';
import { useWorkspaceRuntime } from './WorkspaceProvider';
import { TerminalDockTab } from './rightbar/TerminalDockTab';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import React, { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { Plug, Terminal } from 'lucide-react';

import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';
import { WorkspaceWorktrees } from './WorkspaceWorktrees';

const idle = () => () => {};

export function TerminalWorkspacesPanel({ sdk }: { sdk?: PluginUiSdk } = {}): React.JSX.Element {
  const { mcp } = useWorkspacePorts();
  const source = useWorkspaceRuntime()?.sdk.scope ?? sdk?.scope;
  const sessionId = useSyncExternalStore(source?.subscribe ?? idle, () => source?.getSnapshot().sessionId ?? null);
  const selections = useRef(new Map<string | null, string>());
  const { t } = useI18n();
  const copy = useFeedbackCopy();

  const [execdName, setExecdName] = useState('');
  const [execdTarget, setExecdTarget] = useState('');
  const [execdWorkspace, setExecdWorkspace] = useState('.');
  const [statusMsg, setStatusMsg] = useState<'remote' | 'connected' | null>(null);
  const [selectedMode, setExecdMode] = useState('');
  const [execdBusy, setExecdBusy] = useState(false);
  const mountEpoch = useRef(0);
  const [access, setAccess] = useState<{ owner: typeof mcp; modes: string[] }>();
  const modes = access?.owner === mcp ? access.modes : [];
  const execdMode = modes.includes(selectedMode) ? selectedMode : modes[0];
  useEffect(() => {
    const epoch = ++mountEpoch.current;
    setStatusMsg(null);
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
      await mcp.mountExecd(req);
      if (mountEpoch.current !== epoch) return;
      setStatusMsg('connected');
      setExecdName('');
      setExecdTarget('');
    } catch {
      if (mountEpoch.current === epoch) setStatusMsg('remote');
    } finally {
      if (mountEpoch.current === epoch) setExecdBusy(false);
    }
  };

  return (
    <div className="panel-stack">
      {statusMsg && (
        <div>
          <span className={statusMsg === 'remote' ? 'ws-inline-issue' : 'pill ok'}
            role={statusMsg === 'remote' ? 'alert' : 'status'}>{copy[statusMsg]}</span>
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
          <WorkspaceWorktrees />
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
