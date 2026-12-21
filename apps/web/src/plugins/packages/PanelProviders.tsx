import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { deliverablesPorts, PackageBindings, usePackageBindings, workspacePorts } from './composition';
import { WorkspaceBindings } from './WorkspaceProvider';

// The initial workspace revision invalidates outstanding terminal requests.
// Wait for that first read before accepting input. A later switch is a real
// revision change and remains the panel's responsibility.
function ReadyWorkspace({ children }: { children: ReactNode }) {
  const runtime = usePackageBindings().workspace!.useWorkspaceRuntime();
  const [ready, setReady] = useState<typeof runtime>(null);
  useEffect(() => {
    if (!runtime) return;
    let live = true;
    void runtime.ensure().then(() => { if (live) setReady(runtime); });
    return () => { live = false; };
  }, [runtime]);
  return runtime && ready === runtime ? children : null;
}

// A tab has its own ESM URL and therefore its own React contexts. Bind the
// module from this tab's lease, even if the page has a different generation.
export function PanelProviders({ sdk, loaded, children }: {
  sdk: PluginUiSdk;
  loaded: { exports?: object; version?: string };
  children: ReactNode;
}) {
  const page = usePackageBindings();
  const id = sdk.pluginId;
  const ports = useMemo(() => {
    const entry = { loaded, scoped: false };
    if (id === 'agistack.dev-workspace') return { ...page, workspace: workspacePorts(entry) };
    if (id === 'agistack.deliverables') return { ...page, deliverables: deliverablesPorts(entry) };
    return page;
  }, [id, page, loaded.exports, loaded.version]);
  if (id === 'agistack.deliverables') {
    const Provider = ports.deliverables?.DeliverablesProvider;
    return Provider ? <Provider sdk={sdk}>{children}</Provider> : null;
  }
  if (id !== 'agistack.dev-workspace') return children;
  const hostRuntime = page.runtimes?.get(id);
  const Provider = ports.workspace?.MountedWorkspaceProvider;
  // Desktop events have one subscriber, the page provider. Each panel
  // independently follows the workspace through its own authorized SDK.
  if (!Provider || !hostRuntime) return null;
  return <PackageBindings value={ports}>
    <Provider sdk={sdk} hostRuntime={hostRuntime} panel>
      <ReadyWorkspace>
        <WorkspaceBindings sdk={sdk}>{children}</WorkspaceBindings>
      </ReadyWorkspace>
    </Provider>
  </PackageBindings>;
}
