import React, { Suspense, useEffect, useState } from 'react';

import {
  type ClientPluginViewComponent,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { getHostAuthToken } from '@/services/hostApiClient';

interface AgiStackHostRuntimeGlobal {
  readonly React: typeof React;
}

declare global {
  interface Window {
    __AGISTACK_HOST__?: AgiStackHostRuntimeGlobal;
  }
}

const PLUGIN_MODULE_PATH_RE =
  /^\/api\/v1\/plugins\/([a-z0-9][a-z0-9._-]{0,127})\/assets\/(?:[a-zA-Z0-9][a-zA-Z0-9._-]*\/)*[a-zA-Z0-9_-][a-zA-Z0-9._-]*\.(?:[mM]?[jJ][sS])$/;
const CANONICAL_REV_QUERY_RE = /^\?rev=[0-9a-f]{64}$/;

function ensureHostRuntimeGlobal(): void {
  if (typeof window === 'undefined') return;
  if (!window.__AGISTACK_HOST__) {
    Object.defineProperty(window, '__AGISTACK_HOST__', {
      value: Object.freeze({ React }),
      writable: false,
      configurable: false,
      enumerable: false,
    });
  }
}

function hasControlOrWhitespace(raw: string): boolean {
  if (/\s/.test(raw)) return true;
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

export function isAllowedPluginModuleUrl(url: string, expectedPluginId: string): boolean {
  if (!url || !expectedPluginId) return false;
  if (!url.startsWith('/api/v1/plugins/')) return false;
  if (
    hasControlOrWhitespace(url) ||
    url.includes('%') ||
    url.includes('\\') ||
    url.includes('#') ||
    url.includes('..') ||
    url.includes('/./')
  ) {
    return false;
  }
  const baseOrigin =
    typeof window !== 'undefined' && window.location?.origin
      ? window.location.origin
      : 'http://localhost';
  let parsed: URL;
  try {
    parsed = new URL(url, baseOrigin);
  } catch {
    return false;
  }
  if (
    parsed.origin !== baseOrigin ||
    parsed.username !== '' ||
    parsed.password !== '' ||
    parsed.hash !== ''
  ) {
    return false;
  }
  if (parsed.search !== '' && !CANONICAL_REV_QUERY_RE.test(parsed.search)) {
    return false;
  }
  if (`${parsed.pathname}${parsed.search}` !== url) {
    return false;
  }
  const match = PLUGIN_MODULE_PATH_RE.exec(parsed.pathname);
  if (!match || match[1] !== expectedPluginId) {
    return false;
  }
  return true;
}

export interface LoadedExternalModule {
  default?: ClientPluginViewComponent;
  View?: ClientPluginViewComponent;
}

export type ExternalModuleLoader = (url: string) => Promise<LoadedExternalModule>;

const defaultModuleLoader: ExternalModuleLoader = (url) =>
  import(/* @vite-ignore */ url) as Promise<LoadedExternalModule>;

export interface ExternalClientModuleHostProps {
  fullViewId: string;
  title: string;
  moduleUrl: string;
  sdk: PluginUiSdk;
  host: HostViewContext;
  moduleLoader?: ExternalModuleLoader;
}

/**
 * Dynamically imports a verified external `client_module` ES module served from
 * `/api/v1/plugins/{id}/assets/{entry}?rev={sha256}` (only emitted by the Host
 * when the plugin has been explicitly granted `ui:client_module`).
 *
 * In Cloud JWT mode, fetches the asset with `Authorization: Bearer <token>`,
 * verifies JavaScript `Content-Type`, imports via an ephemeral Blob URL, and
 * revokes the Blob URL immediately in `finally`.
 */
export function ExternalClientModuleHost({
  fullViewId,
  title,
  moduleUrl,
  sdk,
  host,
  moduleLoader,
}: ExternalClientModuleHostProps): React.JSX.Element {
  const [Component, setComponent] = useState<ClientPluginViewComponent | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    setComponent(null);
    setError(null);

    if (!isAllowedPluginModuleUrl(moduleUrl, sdk.pluginId)) {
      setError(`Blocked untrusted plugin module URL: ${moduleUrl}`);
      return () => {
        cancelled = true;
        controller.abort();
      };
    }

    ensureHostRuntimeGlobal();
    const loader = moduleLoader ?? defaultModuleLoader;

    void (async () => {
      let blobUrl: string | null = null;
      try {
        const token = getHostAuthToken()?.trim();
        let importTarget = moduleUrl;
        if (token) {
          const res = await fetch(moduleUrl, {
            headers: { Authorization: `Bearer ${token}` },
            signal: controller.signal,
          });
          if (!res.ok) {
            throw new Error(`HTTP ${res.status}: failed to fetch external plugin module`);
          }
          const rawContentType = (res.headers.get('content-type') ?? '').trim();
          const mimeType = (rawContentType.split(';', 1)[0] ?? '').trim().toLowerCase();
          if (mimeType !== 'application/javascript' && mimeType !== 'text/javascript') {
            throw new Error(
              `Blocked non-JavaScript content-type '${rawContentType || 'unknown'}' for external plugin module`,
            );
          }
          const source = await res.text();
          if (cancelled) return;
          blobUrl = URL.createObjectURL(
            new Blob([source], { type: 'application/javascript' }),
          );
          importTarget = blobUrl;
        }
        const mod = await loader(importTarget);
        const resolved = mod.default ?? mod.View;
        if (typeof resolved !== 'function') {
          throw new Error(
            `External client_module '${fullViewId}' must export a default or named 'View' React component`,
          );
        }
        if (!cancelled) {
          setComponent(() => resolved);
        }
      } catch (err) {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : String(err));
        }
      } finally {
        if (blobUrl) {
          URL.revokeObjectURL(blobUrl);
        }
      }
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [fullViewId, moduleLoader, moduleUrl, sdk.pluginId]);

  if (error) {
    return (
      <div className="workspace-body">
        <div className="card" data-testid={`external-module-error-${fullViewId}`}>
          <div className="card-title">{title}</div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Failed to load external client module <code>{fullViewId}</code>: {error}
          </div>
        </div>
      </div>
    );
  }

  if (!Component) {
    return (
      <div className="workspace-body">
        <div
          className="card"
          data-testid={`external-module-loading-${fullViewId}`}
          style={{ fontSize: 12, color: 'var(--text-muted)' }}
        >
          Loading plugin view <code>{fullViewId}</code>...
        </div>
      </div>
    );
  }

  return (
    <Suspense
      fallback={
        <div className="workspace-body">
          <div className="card" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            Loading plugin view <code>{fullViewId}</code>...
          </div>
        </div>
      }
    >
      <Component sdk={sdk} host={host} />
    </Suspense>
  );
}
