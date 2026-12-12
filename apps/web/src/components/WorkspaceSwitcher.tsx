import React, { useEffect, useState } from 'react';
import { FolderOpen, RefreshCw } from 'lucide-react';

import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';

import type { SwitchWorkspaceRequest } from '@/generated/SwitchWorkspaceRequest';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

interface WorkspaceSwitcherProps {
  onSwitched: (res: SwitchWorkspaceResponse) => void;
  onError: (msg: string) => void;
}

function basename(path: string): string {
  const cleaned = path.replace(/[\\/]+$/, '');
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || path || 'workspace';
}

export function WorkspaceSwitcher({
  onSwitched,
  onError,
}: WorkspaceSwitcherProps): React.JSX.Element {
  const [info, setInfo] = useState<WorkspaceInfoDto | null>(null);
  const [open, setOpen] = useState(false);
  const [draftPath, setDraftPath] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace')
      .then((res) => {
        setInfo(res);
        setDraftPath(res.current_root);
      })
      .catch(() => null);
  }, []);

  const performSwitch = async (targetPath: string): Promise<void> => {
    const trimmed = targetPath.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const raw = await pluginFetch<{ current_root: string; recent_workspaces: string[] }>(
        PLUGIN_IDS.DEV_WORKSPACE,
        '/workspace/switch',
        {
          method: 'POST',
          body: JSON.stringify({ path: trimmed } satisfies SwitchWorkspaceRequest),
        },
      );
      const res: SwitchWorkspaceResponse = {
        current_root: raw.current_root,
        recent_workspaces: raw.recent_workspaces,
        skills_count: 0,
        workflows_count: 0,
        rules_count: 0,
        lsp_active: false,
        lsp_language: null,
      };
      setInfo({
        current_root: res.current_root,
        recent_workspaces: res.recent_workspaces,
      });
      setDraftPath(res.current_root);
      setOpen(false);
      onSwitched(res);
    } catch (err) {
      onError(`Workspace switch failed: ${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    const unsub = window.agistackDesktop?.onWorkspacePicked?.((picked) => {
      void performSwitch(picked);
    });
    return () => {
      unsub?.();
    };
  }, []);

  const handleOpenClick = async (): Promise<void> => {
    if (window.agistackDesktop?.pickWorkspace) {
      const picked = await window.agistackDesktop.pickWorkspace();
      if (picked) {
        await performSwitch(picked);
      }
      return;
    }
    setOpen((prev) => !prev);
  };

  return (
    <div
      style={{
        padding: '6px 8px',
        borderRadius: 8,
        background: 'var(--bg-elevated)',
        border: '1px solid var(--border-subtle)',
        display: 'flex',
        flexDirection: 'column',
        gap: 6,
      }}
    >
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
        <span
          className="mono"
          title={info?.current_root ?? 'Active workspace'}
          style={{
            fontSize: 11,
            color: 'var(--text-secondary)',
            overflow: 'hidden',
            textOverflow: 'ellipsis',
            whiteSpace: 'nowrap',
          }}
        >
          {info ? basename(info.current_root) : 'workspace'}
        </span>
        <button
          type="button"
          className="btn"
          style={{ padding: '2px 7px', fontSize: 11 }}
          disabled={busy}
          onClick={() => void handleOpenClick()}
          title="Switch active workspace folder"
        >
          {busy ? <RefreshCw size={11} /> : <FolderOpen size={11} />}
          Open
        </button>
      </div>

      {open && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void performSwitch(draftPath);
          }}
          style={{ display: 'flex', flexDirection: 'column', gap: 6 }}
        >
          <input
            aria-label="Workspace path"
            className="text-input mono"
            style={{ fontSize: 11, padding: '4px 6px' }}
            placeholder="/path/to/repo"
            value={draftPath}
            onChange={(e) => setDraftPath(e.target.value)}
          />
          <div style={{ display: 'flex', gap: 4 }}>
            <button type="submit" className="btn primary" style={{ padding: '3px 8px', fontSize: 11 }} disabled={busy}>
              Switch
            </button>
            <button
              type="button"
              className="btn"
              style={{ padding: '3px 8px', fontSize: 11 }}
              onClick={() => setOpen(false)}
            >
              Cancel
            </button>
          </div>
          {info && info.recent_workspaces.length > 1 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
              {info.recent_workspaces.slice(0, 5).map((p) => (
                <button
                  key={p}
                  type="button"
                  className="btn"
                  style={{
                    justifyContent: 'flex-start',
                    padding: '2px 6px',
                    fontSize: 11,
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                  }}
                  title={p}
                  onClick={() => void performSwitch(p)}
                >
                  {basename(p)}
                </button>
              ))}
            </div>
          )}
        </form>
      )}
    </div>
  );
}
