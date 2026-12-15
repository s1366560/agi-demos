import { PluginSurface } from '@/host/PluginSurface';
import type React from 'react';

import { HostAppShell } from '@/host/HostAppShell';
import { registerPackagedClientPlugins } from '@/plugins/packages';

registerPackagedClientPlugins();

export function App(): React.JSX.Element {
  return <PluginSurface><HostAppShell /></PluginSurface>;
}
