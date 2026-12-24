import type React from 'react';
import { useEffect, useState } from 'react';

import { HostAppShell } from '@/host/HostAppShell';
import { HostSurfaceView, parseSurfaceRoute } from '@/host/HostSurfaceView';

function currentSurfaceRoute() {
  return typeof window !== 'undefined' ? parseSurfaceRoute(window.location.hash) : null;
}

export function App(): React.JSX.Element {
  const [surfaceRoute, setSurfaceRoute] = useState(currentSurfaceRoute);

  useEffect(() => {
    const sync = (): void => setSurfaceRoute(currentSurfaceRoute());
    window.addEventListener('hashchange', sync);
    return () => window.removeEventListener('hashchange', sync);
  }, []);

  if (surfaceRoute) {
    return (
      <HostSurfaceView
        key={`${surfaceRoute.pluginId}:${surfaceRoute.viewId}`}
        pluginId={surfaceRoute.pluginId}
        viewId={surfaceRoute.viewId}
      />
    );
  }
  return <HostAppShell />;
}
