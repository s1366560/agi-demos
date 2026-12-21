import { useFeedbackCopy } from './feedback';
import React, { useEffect, useState } from 'react';
import { FolderOpen, Layers, RefreshCw } from 'lucide-react';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { SwitchWorkspaceResponse } from '@agistack/dev-workspace-contracts/generated/SwitchWorkspaceResponse';
import { folderBasename, getActiveWorkspaceFolders } from './workspaceUtils';
import { useWorkspaceSelection } from './WorkspaceProvider';

interface WorkspaceSwitcherProps {
  sdk: PluginUiSdk;
  pickWorkspace?: () => Promise<string | null>;
  onSwitched: (res: SwitchWorkspaceResponse) => void;
  onError: (msg: string) => void;
}

export function WorkspaceSwitcher({
  sdk, pickWorkspace, onSwitched, onError,
}: WorkspaceSwitcherProps): React.JSX.Element {
  const { client: workspaceClient, store: useStore } = useWorkspaceSelection(sdk);
  const copy = useFeedbackCopy();
  const info = useStore(state => state.workspaceInfo);
  const [open, setOpen] = useState(false);
  const [draftPath, setDraftPath] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (info) {
      setDraftPath(info.current_root);
    } else {
      let current = true;
      void workspaceClient.getWorkspaceInfo().then(value => {
        if (current) useStore.getState().setWorkspaceInfo(value);
      }).catch(() => { if (current) onError(copy.load); });
      return () => { current = false; };
    }
  }, [info, useStore, workspaceClient]);

  const performSwitch = async (targetPath: string): Promise<void> => {
    const trimmed = targetPath.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const res = await workspaceClient.switchWorkspace({ path: trimmed });
      setDraftPath(res.current_root);
      setOpen(false);
      onSwitched(res);
    } catch {
      onError(copy.check);
    } finally {
      setBusy(false);
    }
  };

  const handleOpenClick = async (): Promise<void> => {
    if (pickWorkspace) {
      const picked = await pickWorkspace().catch(() => {
        onError(copy.folder);
        return null;
      });
      if (picked) {
        await performSwitch(picked);
      }
      return;
    }
    setOpen((prev) => !prev);
  };

  const activeFolders = getActiveWorkspaceFolders(info);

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
          title={
            activeFolders.length > 1
              ? activeFolders.map((f) => f.path).join('\n')
              : (info?.current_root ?? 'Active workspace')
          }
          style={{
            fontSize: 11,
            color: 'var(--text-secondary)',
            overflow: 'hidden',
            textOverflow: 'ellipsis',
            whiteSpace: 'nowrap',
            display: 'inline-flex',
            alignItems: 'center',
            gap: 5,
          }}
        >
          {info ? folderBasename(info.current_root) : 'workspace'}
          {activeFolders.length > 1 && (
            <span className="ws-folder-count-pill">
              <Layers size={10} />
              {activeFolders.length}
            </span>
          )}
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
                  {folderBasename(p)}
                </button>
              ))}
            </div>
          )}
        </form>
      )}
    </div>
  );
}
