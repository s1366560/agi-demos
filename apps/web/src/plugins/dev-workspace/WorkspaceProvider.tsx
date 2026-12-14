import { createContext, useContext, useEffect, useMemo } from 'react';

import { folderBasename } from '@/components/workspace/workspaceUtils';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { ClientPluginProviderProps, PluginUiSdk } from '@/host/PluginUiSdk';
import { resolveWorkspaceClient } from '@/plugins/dev-workspace/workspaceClient';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { PLUGIN_IDS } from '@/services/httpBase';

function createRuntime(sdk: PluginUiSdk) {
  const client = resolveWorkspaceClient(sdk);
  let flight: Promise<WorkspaceInfoDto | null> | undefined;
  let generation = 0;

  function refresh() {
    const token = ++generation;
    flight = client.getWorkspaceInfo().then((info) => {
      if (generation === token) useWorkspaceStore.getState().setWorkspaceInfo(info);
      return useWorkspaceStore.getState().workspaceInfo;
    }).catch(() => {
      if (generation === token) useWorkspaceStore.getState().setWorkspaceInfo(null);
      return null;
    }).finally(() => {
      if (generation === token) flight = undefined;
    });
    return flight;
  }

  return {
    sdk, client, refresh,
    ensure: () => flight ?? Promise.resolve(useWorkspaceStore.getState().workspaceInfo ?? refresh()),
    dispose: () => {
      generation++;
      flight = undefined;
      useWorkspaceStore.getState().retire();
    },
    async reload() {
      try {
        await sdk.routes.fetch('/workspace/reload', { method: 'POST' });
        await refresh();
        sdk.ui.notify('Workspace reloaded');
      } catch (error) {
        sdk.ui.notify(String(error));
      }
    },
  };
}

const Context = createContext<ReturnType<typeof createRuntime> | null>(null);
export const useWorkspaceRuntime = () => useContext(Context);

export function WorkspaceProvider({ sdk, hostRuntime, children }: ClientPluginProviderProps) {
  const runtime = useMemo(() => createRuntime(sdk), [sdk]);
  useEffect(() => {
    const off = sdk.events.subscribe('workspace.switched', (frame) => {
      if (frame.source_plugin === PLUGIN_IDS.DEV_WORKSPACE) void runtime.refresh();
    });
    void runtime.ensure();
    return () => {
      off();
      runtime.dispose();
    };
  }, [runtime, sdk]);

  useEffect(() => {
    let active = true;
    const visible = () => active && hostRuntime.isViewActive?.() !== false;
    const report = (error: unknown) => {
      if (visible()) sdk.ui.notify(String(error));
    };
    const picked = window.agistackDesktop?.onWorkspacePicked?.((path) => {
      if (!visible() || !path) return;
      void runtime.ensure().then(async (current) => {
        if (!current || !visible()) return;
        const info = await runtime.client.switchWorkspace({ path, revision: current.revision });
        if (visible()) sdk.ui.notify(folderBasename(info.current_root));
      }).catch(report);
    });
    const added = window.agistackDesktop?.onFoldersAdded?.((paths) => {
      if (!visible() || !paths.length) return;
      void runtime.ensure().then(async (current) => {
        if (!current) return;
        const workspace_root = current.current_root;
        let revision = current.revision;
        for (const path of paths) {
          if (!visible()) return;
          const next = await runtime.client.addWorkspaceFolder({
            path, workspace_root, revision, make_primary: false,
          });
          revision = next.revision;
        }
      }).catch(report);
    });
    return () => {
      active = false;
      picked?.();
      added?.();
    };
  }, [runtime, hostRuntime, sdk]);

  return <Context.Provider value={runtime}>{children}</Context.Provider>;
}
