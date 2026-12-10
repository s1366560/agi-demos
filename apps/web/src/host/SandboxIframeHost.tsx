import React, { useEffect, useRef, useState } from 'react';
import { ShieldCheck } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import { useTheme } from '@/theme/themeRuntime';

import type { PluginUiSdk } from '@/host/PluginUiSdk';

interface IframeSdkRequest {
  type: 'agistack:sdk:request';
  id: number | string;
  method: string;
  params?: Record<string, unknown>;
}

export interface SandboxIframeHostProps {
  pluginId: string;
  title: string;
  assetUrl: string;
  sdk: PluginUiSdk;
  height?: number | string;
}

/**
 * Mounts third-party external plugin HTML UI inside a strict opaque-origin
 * sandboxed iframe (`sandbox="allow-scripts"` -- NO `allow-same-origin`!)
 * communicating solely over a typed `postMessage` bridge scoped to `sdk`,
 * while automatically pushing Host theme and locale context updates.
 */
export function SandboxIframeHost({
  pluginId,
  title,
  assetUrl,
  sdk,
  height = 560,
}: SandboxIframeHostProps): React.JSX.Element {
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  const [bridgeCount, setBridgeCount] = useState(0);
  const theme = useTheme();
  const { locale } = useI18n();

  const pushHostContext = (): void => {
    const win = iframeRef.current?.contentWindow;
    if (!win) return;
    win.postMessage(
      {
        type: 'agistack:sdk:host-context',
        theme: theme.resolved,
        themePreference: theme.preference,
        locale,
        fontSizes: theme.fontSizes,
      },
      '*',
    );
  };

  useEffect(() => {
    pushHostContext();
  }, [theme.resolved, theme.preference, theme.fontSizes, locale]);

  useEffect(() => {
    const onMessage = async (event: MessageEvent): Promise<void> => {
      const iframeWindow = iframeRef.current?.contentWindow;
      if (!iframeWindow || event.source !== iframeWindow) return;
      const data = event.data as Partial<IframeSdkRequest> | null;
      if (!data || data.type !== 'agistack:sdk:request' || data.id === undefined) return;

      const reply = (payload: { result?: unknown; error?: string }): void => {
        iframeWindow.postMessage(
          { type: 'agistack:sdk:response', id: data.id, ...payload },
          '*',
        );
      };

      setBridgeCount((c) => c + 1);
      try {
        const params = data.params ?? {};
        switch (data.method) {
          case 'routes.fetch': {
            const path = String(params.path ?? '/');
            const method = String(params.method ?? 'GET').toUpperCase();
            const body =
              params.body !== undefined && method !== 'GET'
                ? JSON.stringify(params.body)
                : undefined;
            const res = await sdk.routes.fetch(path, { method, body });
            reply({ result: res });
            break;
          }
          case 'settings.get': {
            const cfg = await sdk.settings.get();
            reply({ result: cfg });
            break;
          }
          case 'settings.update': {
            const next = (params.config as Record<string, unknown> | undefined) ?? {};
            const saved = await sdk.settings.update(next);
            reply({ result: saved });
            break;
          }
          case 'events.publish': {
            const topic = String(params.topic ?? '');
            const payload = (params.payload as Record<string, unknown> | undefined) ?? {};
            const out = await sdk.events.publish(topic, payload);
            reply({ result: out });
            break;
          }
          case 'ui.notify': {
            sdk.ui.notify(String(params.message ?? ''));
            reply({ result: { ok: true } });
            break;
          }
          case 'host.context': {
            reply({
              result: {
                theme: theme.resolved,
                themePreference: theme.preference,
                locale,
                fontSizes: theme.fontSizes,
              },
            });
            break;
          }
          case 'auth.principal': {
            reply({ result: sdk.auth.getPrincipal() });
            break;
          }
          default:
            reply({ error: `unsupported SDK method '${String(data.method)}'` });
        }
      } catch (err) {
        reply({ error: err instanceof Error ? err.message : String(err) });
      }
    };

    const handler = (ev: MessageEvent): void => {
      void onMessage(ev);
    };
    window.addEventListener('message', handler);
    return () => window.removeEventListener('message', handler);
  }, [locale, sdk, theme.fontSizes, theme.preference, theme.resolved]);

  return (
    <div
      className="card"
      data-testid={`sandbox-iframe-host-${pluginId}`}
      style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
    >
      <div className="card-title">
        <span>{title}</span>
        <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
          <span className="pill ok" style={{ fontSize: 11 }}>
            <ShieldCheck size={11} />
            sandbox_iframe
          </span>
          <span className="pill mono" style={{ fontSize: 11 }}>
            {pluginId}
          </span>
          {bridgeCount > 0 && (
            <span className="pill" style={{ fontSize: 11 }}>
              SDK calls: {bridgeCount}
            </span>
          )}
        </div>
      </div>

      <iframe
        ref={iframeRef}
        title={`${title} (${pluginId})`}
        src={assetUrl}
        sandbox="allow-scripts"
        onLoad={pushHostContext}
        style={{
          width: '100%',
          height,
          border: '1px solid var(--border-subtle)',
          borderRadius: 8,
          background: 'var(--bg-canvas)',
        }}
      />
    </div>
  );
}
