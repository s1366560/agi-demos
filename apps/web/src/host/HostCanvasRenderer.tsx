import React, { useRef } from 'react';
import {
  Activity,
  Box,
  Braces,
  Brain,
  CalendarClock,
  FileDiff,
  FileText,
  GitBranch,
  MessageSquare,
  Plug,
  Terminal,
} from 'lucide-react';

import { PluginsPanel } from '@/components/PluginsPanel';
import { DeclarativeViewRenderer } from '@/host/DeclarativeViewRenderer';
import { ExternalClientModuleHost } from '@/host/ExternalClientModuleHost';
import { HostEventRouteInspector } from '@/host/HostEventRouteInspector';
import { HostSecurityAdminPanel } from '@/host/HostSecurityAdminPanel';
import {
  clientPluginRegistry,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

const ICON_MAP: Record<string, React.ComponentType<{ size?: number }>> = {
  'message-square': MessageSquare,
  'file-diff': FileDiff,
  terminal: Terminal,
  'git-branch': GitBranch,
  brain: Brain,
  'calendar-clock': CalendarClock,
  plug: Plug,
  activity: Activity,
  braces: Braces,
  'file-text': FileText,
};

export function ViewIcon({ name }: { name: string }): React.JSX.Element {
  const Icon = ICON_MAP[name] ?? Box;
  return <Icon size={15} />;
}

export interface ResizeHandleProps {
  side: 'left' | 'right';
  label: string;
  onDragDelta: (deltaX: number) => void;
}

export function ResizeHandle({ side, label, onDragDelta }: ResizeHandleProps): React.JSX.Element {
  const startXRef = useRef<number | null>(null);

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      tabIndex={0}
      className={`layout-drag-handle handle-${side}`}
      onPointerDown={(e) => {
        startXRef.current = e.clientX;
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (startXRef.current === null) return;
        const delta = e.clientX - startXRef.current;
        startXRef.current = e.clientX;
        onDragDelta(side === 'left' ? delta : -delta);
      }}
      onPointerUp={(e) => {
        startXRef.current = null;
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      }}
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') {
          e.preventDefault();
          onDragDelta(side === 'left' ? -16 : 16);
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          onDragDelta(side === 'left' ? 16 : -16);
        }
      }}
    />
  );
}

export interface HostCanvasRendererProps {
  activeViewId: string;
  activePluginView: UiAssemblyViewDto | undefined;
  assembly: UiAssemblyDto;
  principal: PrincipalDto | null;
  hostContext: HostViewContext;
  makeSdk: (pluginId: string) => PluginUiSdk;
  onNavigateView: (viewId: string) => void;
  onNotify: (msg: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

export function HostCanvasRenderer({
  activeViewId,
  activePluginView,
  assembly,
  principal,
  hostContext,
  makeSdk,
  onNavigateView,
  onNotify,
  onRefreshAssembly,
}: HostCanvasRendererProps): React.JSX.Element {
  const { t } = useI18n();

  if (activeViewId === 'host:plugins') {
    return (
      <div className="workspace-body">
        <PluginsPanel
          onOpenPlugins={(targetView) => onNavigateView(targetView ?? 'host:plugins')}
          onAssemblyChanged={onRefreshAssembly}
        />
      </div>
    );
  }
  if (activeViewId === 'host:settings') {
    return (
      <div className="workspace-body">
        <UnifiedSettingsAssembler
          sections={assembly.settings_sections}
          principal={principal}
          onNavigateView={onNavigateView}
          onNotify={onNotify}
          onRefreshAssembly={onRefreshAssembly}
        />
      </div>
    );
  }
  if (activeViewId === 'host:security') {
    return (
      <div className="workspace-body">
        <HostSecurityAdminPanel />
      </div>
    );
  }
  if (activeViewId === 'host:inspector') {
    return (
      <div className="workspace-body">
        <HostEventRouteInspector />
      </div>
    );
  }

  if (!activePluginView) {
    return (
      <div className="workspace-body">
        <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
          {t('shell.noActiveView')}
        </div>
      </div>
    );
  }

  const sdk = makeSdk(activePluginView.plugin_id);

  const content = (() => {
    if (activePluginView.view.renderer === 'sandbox_iframe' && activePluginView.asset_url) {
      return (
        <div className="workspace-body">
          <SandboxIframeHost
            pluginId={activePluginView.plugin_id}
            title={activePluginView.view.title}
            assetUrl={activePluginView.asset_url}
            sdk={sdk}
          />
        </div>
      );
    }
    if (activePluginView.view.renderer === 'declarative') {
      return (
        <div className="workspace-body">
          <DeclarativeViewRenderer
            pluginId={activePluginView.plugin_id}
            title={activePluginView.view.title}
            description={activePluginView.view.description}
            spec={activePluginView.view.declarative_spec}
            sdk={sdk}
          />
        </div>
      );
    }
    const ClientComp = clientPluginRegistry.getView(activePluginView.full_view_id);
    if (ClientComp) {
      return <ClientComp sdk={sdk} host={hostContext} />;
    }
    if (activePluginView.module_url) {
      return (
        <ExternalClientModuleHost
          fullViewId={activePluginView.full_view_id}
          title={activePluginView.view.title}
          moduleUrl={activePluginView.module_url}
          sdk={sdk}
          host={hostContext}
        />
      );
    }
    return (
      <div className="workspace-body">
        <div className="card">
          <div className="card-title">{activePluginView.view.title}</div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Client view module <code>{activePluginView.full_view_id}</code> is not registered in this
            browser bundle.
          </div>
        </div>
      </div>
    );
  })();

  return (
    <SlotEntryBoundary
      key={activePluginView.full_view_id}
      entryId={activePluginView.full_view_id}
      onAbdicate={() =>
        onNotify(`Plugin view '${activePluginView.full_view_id}' crashed and was isolated.`)
      }
      fallback={
        <div className="workspace-body">
          <div className="card" data-testid="plugin-view-crashed">
            <div className="card-title">{t('shell.viewIsolated')}</div>
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              View <code>{activePluginView.full_view_id}</code> threw an error and was isolated by
              the Host error boundary.
            </div>
          </div>
        </div>
      }
    >
      {content}
    </SlotEntryBoundary>
  );
}
