import { AttachmentUrlProvider } from '@agistack/ui-primitives';
import type { ReactNode } from 'react';
import { render as renderReact, type RenderOptions } from '@testing-library/react';
import { PluginSurface } from '@/host/PluginSurface';
import { createPluginUiSdk, packages } from './packages';
import { PackageBindings } from '@/plugins/packages/composition';

const active = ['agent-runtime', 'mcp', 'dev-workspace', 'llm-router', 'skills-rules', 'workflows',
  'orchestration', 'lsp', 'tools-workspace', 'browser', 'cua'].map(id => 'agistack.' + id);

export const host = {
  getPrincipal: () => null, getActivePlugins: () => active,
  notify: () => {}, navigate: () => {}, setRuntimeError: () => {},
  setConnectionStatus: () => {}, setActiveScopeKey: () => {},
};
export const testSdk = (id: string) => createPluginUiSdk('agistack.' + id, host);

export function render(ui: ReactNode, options?: RenderOptions) {
  const Wrapper = options?.wrapper;
  const sdk = testSdk('agent-runtime');
  return renderReact(ui, {
    ...options,
    wrapper: ({ children }) => <PackageBindings value={packages}><PluginSurface>
      <AttachmentUrlProvider value={id => sdk.routes.url('/attachments/' + encodeURIComponent(id))}>
        {Wrapper ? <Wrapper>{children}</Wrapper> : children}
      </AttachmentUrlProvider>
    </PluginSurface></PackageBindings>,
  });
}
