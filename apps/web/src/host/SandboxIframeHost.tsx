import React, { useCallback, useEffect, useRef, useState } from 'react';
import { ShieldCheck } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient, isAllowedPluginAssetUrl } from '@/services/hostApiClient';
import { getHostAuthToken } from '@/services/httpBase';
import { validateEventTopicPattern } from '@/services/hostEventStream';
import { useTheme } from '@/theme/themeRuntime';

import { parsePluginNotice } from './notifications/noticeSchema';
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

const ALLOWED_FETCH_METHODS = new Set(['GET', 'POST', 'PUT', 'PATCH', 'DELETE']);
const MAX_FETCH_PATH_LEN = 2048;
const MAX_NOTIFY_LEN = 500;
const MAX_IFRAME_SUBSCRIPTIONS = 16;
const SUBSCRIPTION_ID_RE = /^[a-zA-Z0-9._:-]{1,64}$/;

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isRestrictedIframeEventNamespace(topic: string): boolean {
  const lower = topic.trim().toLowerCase();
  return (
    lower === 'wire' ||
    lower.startsWith('wire.') ||
    lower === 'host' ||
    lower.startsWith('host.')
  );
}

function validateIframeSubscribeTopic(rawTopic: string): string {
  const topic = validateEventTopicPattern(rawTopic);
  if (topic.includes('..') || topic.endsWith('.')) {
    throw new Error(`Invalid empty topic segment in '${topic}' for sandboxed iframe`);
  }
  if (topic === '*' || (topic.includes('*') && !topic.endsWith('.*'))) {
    throw new Error(`Disallowed event subscription topic '${topic}' for sandboxed iframe`);
  }
  if (isRestrictedIframeEventNamespace(topic)) {
    throw new Error(`Disallowed event subscription topic '${topic}' for sandboxed iframe`);
  }
  return topic;
}

function validateIframePublishTopic(rawTopic: string): string {
  const topic = validateEventTopicPattern(rawTopic);
  if (topic.includes('..') || topic.endsWith('.')) {
    throw new Error(`Invalid empty topic segment in '${topic}' for sandboxed iframe`);
  }
  if (topic.includes('*')) {
    throw new Error(`Wildcard topic rejected for events.publish: '${topic}'`);
  }
  if (isRestrictedIframeEventNamespace(topic)) {
    throw new Error(`Disallowed event publish topic '${topic}' for sandboxed iframe`);
  }
  return topic;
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
  const subscriptionsRef = useRef<Map<string, () => void>>(new Map());
  const nextSubIdRef = useRef(0);
  const bridgeGenerationRef = useRef(0);
  const [bridgeCount, setBridgeCount] = useState(0);
  const theme = useTheme();
  const { locale, t } = useI18n();

  const assetUrlAllowed = isAllowedPluginAssetUrl(assetUrl, pluginId);
  const authToken = getHostAuthToken();
  const needsTicket = assetUrlAllowed && Boolean(authToken);
  const [ticketState, setTicketState] = useState<'loading' | 'ready' | 'error'>(
    needsTicket ? 'loading' : 'ready',
  );
  const [ticketAttempt, setTicketAttempt] = useState(0);

  useEffect(() => {
    if (!needsTicket) {
      setTicketState('ready');
      return;
    }
    const controller = new AbortController();
    setTicketState('loading');
    void hostApiClient
      .mintPluginAssetTicket(pluginId, controller.signal)
      .then(() => {
        if (!controller.signal.aborted) setTicketState('ready');
      })
      .catch(() => {
        if (!controller.signal.aborted) setTicketState('error');
      });
    return () => {
      controller.abort();
    };
  }, [assetUrl, authToken, needsTicket, pluginId, ticketAttempt]);

  const hostContextRef = useRef({
    theme: theme.resolved,
    themePreference: theme.preference,
    locale,
    fontSizes: theme.fontSizes,
  });
  hostContextRef.current = {
    theme: theme.resolved,
    themePreference: theme.preference,
    locale,
    fontSizes: theme.fontSizes,
  };

  const notices = useRef(new Map<string, string>());
  const clearAllSubscriptions = useCallback((invalidateGeneration = true): number => {
    if (invalidateGeneration) {
      bridgeGenerationRef.current += 1;
      for (const id of notices.current.values()) sdk.ui.withdrawNotice?.(id);
      notices.current.clear();
    }
    const map = subscriptionsRef.current;
    const cleared = map.size;
    for (const dispose of map.values()) {
      try {
        dispose();
      } catch {
        // Isolate subscriber teardown errors
      }
    }
    map.clear();
    return cleared;
  }, [sdk]);

  const pushHostContext = useCallback((): void => {
    const win = iframeRef.current?.contentWindow;
    if (!win) return;
    const ctx = hostContextRef.current;
    win.postMessage(
      {
        type: 'agistack:sdk:host-context',
        theme: ctx.theme,
        themePreference: ctx.themePreference,
        locale: ctx.locale,
        fontSizes: ctx.fontSizes,
      },
      '*',
    );
  }, []);

  const handleIframeLoad = useCallback((): void => {
    clearAllSubscriptions();
    pushHostContext();
  }, [clearAllSubscriptions, pushHostContext]);

  useEffect(() => {
    if (!assetUrlAllowed) return;
    pushHostContext();
  }, [assetUrlAllowed, locale, pushHostContext, theme.fontSizes, theme.preference, theme.resolved]);

  useEffect(() => {
    clearAllSubscriptions();
    return () => {
      clearAllSubscriptions();
    };
  }, [assetUrl, clearAllSubscriptions, pluginId, sdk]);

  useEffect(() => {
    let disposed = false;

    const onMessage = async (event: MessageEvent): Promise<void> => {
      const iframeWindow = iframeRef.current?.contentWindow;
      if (!iframeWindow || event.source !== iframeWindow) return;
      if (event.origin !== 'null' && event.origin !== '') return;

      const data = event.data as Partial<IframeSdkRequest> | null;
      if (!data || data.type !== 'agistack:sdk:request' || data.id === undefined) return;
      if (typeof data.id !== 'number' && typeof data.id !== 'string') return;

      const reqGen = bridgeGenerationRef.current;
      const isCurrentBridge = (): boolean =>
        !disposed &&
        bridgeGenerationRef.current === reqGen &&
        iframeRef.current?.contentWindow === iframeWindow;

      const reply = (payload: { result?: unknown; error?: string }): void => {
        if (!isCurrentBridge()) return;
        iframeWindow.postMessage(
          { type: 'agistack:sdk:response', id: data.id, ...payload },
          '*',
        );
      };

      setBridgeCount((c) => c + 1);
      try {
        if (data.params !== undefined && !isPlainObject(data.params)) {
          throw new Error('SDK request params must be a plain object');
        }
        const params = data.params ?? {};
        switch (data.method) {
          case 'routes.fetch': {
            if (
              typeof params.path !== 'string' ||
              params.path.length === 0 ||
              params.path.length > MAX_FETCH_PATH_LEN
            ) {
              throw new Error(`routes.fetch requires a string path (1..=${MAX_FETCH_PATH_LEN} chars)`);
            }
            const rawMethod = params.method === undefined ? 'GET' : params.method;
            if (typeof rawMethod !== 'string') {
              throw new Error('routes.fetch method must be a string');
            }
            const method = rawMethod.toUpperCase();
            if (!ALLOWED_FETCH_METHODS.has(method)) {
              throw new Error(`Disallowed HTTP method '${method}' for routes.fetch`);
            }
            const body =
              params.body !== undefined && method !== 'GET'
                ? JSON.stringify(params.body)
                : undefined;
            const res = await sdk.routes.fetch(params.path, { method, body });
            reply({ result: res });
            break;
          }
          case 'settings.get': {
            const cfg = await sdk.settings.get();
            reply({ result: cfg });
            break;
          }
          case 'settings.update': {
            if (!isPlainObject(params.config)) {
              throw new Error('settings.update requires a plain object config');
            }
            const saved = await sdk.settings.update(params.config);
            reply({ result: saved });
            break;
          }
          case 'events.publish': {
            if (typeof params.topic !== 'string') {
              throw new Error('events.publish requires a string topic');
            }
            const topic = validateIframePublishTopic(params.topic);
            const payload = params.payload === undefined ? {} : params.payload;
            if (!isPlainObject(payload)) {
              throw new Error('events.publish requires a plain object payload');
            }
            const out = await sdk.events.publish(topic, payload);
            reply({ result: out });
            break;
          }
          case 'events.subscribe': {
            if (typeof params.topic !== 'string') {
              throw new Error('events.subscribe requires a string topic');
            }
            const topic = validateIframeSubscribeTopic(params.topic);
            const subs = subscriptionsRef.current;
            if (subs.size >= MAX_IFRAME_SUBSCRIPTIONS) {
              throw new Error(
                `Maximum iframe event subscriptions (${MAX_IFRAME_SUBSCRIPTIONS}) exceeded`,
              );
            }
            let subscriptionId: string;
            if (params.subscriptionId !== undefined) {
              if (
                typeof params.subscriptionId !== 'string' ||
                !SUBSCRIPTION_ID_RE.test(params.subscriptionId)
              ) {
                throw new Error('Invalid subscriptionId format');
              }
              if (subs.has(params.subscriptionId)) {
                throw new Error(`Duplicate subscriptionId '${params.subscriptionId}'`);
              }
              subscriptionId = params.subscriptionId;
            } else {
              do {
                nextSubIdRef.current += 1;
                subscriptionId = `sub-${nextSubIdRef.current}`;
              } while (subs.has(subscriptionId));
            }

            let subDisposed = false;
            subs.set(subscriptionId, () => {
              subDisposed = true;
            });
            try {
              const dispose = sdk.events.subscribe(topic, (frame) => {
                const normalizedTopic = typeof frame?.topic === 'string' ? frame.topic.trim() : '';
                if (
                  subDisposed ||
                  !isCurrentBridge() ||
                  !subscriptionsRef.current.has(subscriptionId) ||
                  normalizedTopic.length === 0 ||
                  isRestrictedIframeEventNamespace(normalizedTopic)
                ) {
                  return;
                }
                iframeWindow.postMessage(
                  {
                    type: 'agistack:sdk:event',
                    subscriptionId,
                    topic: normalizedTopic,
                    event: frame,
                  },
                  '*',
                );
              });
              subs.set(subscriptionId, () => {
                subDisposed = true;
                dispose();
              });
            } catch (err) {
              subDisposed = true;
              subs.delete(subscriptionId);
              throw err;
            }
            reply({ result: { subscriptionId, topic } });
            break;
          }
          case 'events.unsubscribe': {
            if (params.all === true) {
              const cleared = clearAllSubscriptions(false);
              reply({ result: { unsubscribed: true, cleared } });
              break;
            }
            if (
              typeof params.subscriptionId !== 'string' ||
              !SUBSCRIPTION_ID_RE.test(params.subscriptionId)
            ) {
              throw new Error('events.unsubscribe requires a valid subscriptionId or all: true');
            }
            const subs = subscriptionsRef.current;
            const dispose = subs.get(params.subscriptionId);
            if (dispose) {
              subs.delete(params.subscriptionId);
              dispose();
              reply({ result: { unsubscribed: true, subscriptionId: params.subscriptionId } });
            } else {
              reply({ result: { unsubscribed: false, subscriptionId: params.subscriptionId } });
            }
            break;
          }
          case 'ui.publishNotice': {
            const notice = parsePluginNotice(params);
            if (!notice || notice.action || notice.kind === 'action_required' || notice.id.length > 450) {
              throw new Error('Invalid embedded notice');
            }
            const previous = notices.current.get(notice.id);
            if (!previous && notices.current.size >= 64) throw new Error('Too many embedded notices');
            const id = previous ?? crypto.randomUUID() + '/' + notice.id;
            notices.current.set(notice.id, id);
            sdk.ui.publishNotice?.({ ...notice, id });
            reply({ result: { ok: true } });
            break;
          }
          case 'ui.withdrawNotice': {
            const {id, reason} = params;
            if (typeof id !== 'string' || (reason !== undefined && reason !== 'resolved' && reason !== 'removed')) {
              throw new Error('Invalid embedded withdrawal');
            }
            const key = notices.current.get(id);
            notices.current.delete(id);
            if (key) sdk.ui.withdrawNotice?.(key,reason);
            reply({ result: { ok: true } });
            break;
          }
          case 'ui.notify': {
            if (typeof params.message !== 'string') {
              throw new Error('ui.notify requires a string message');
            }
            sdk.ui.notify(params.message.slice(0, MAX_NOTIFY_LEN));
            reply({ result: { ok: true } });
            break;
          }
          case 'host.context': {
            const ctx = hostContextRef.current;
            reply({
              result: {
                theme: ctx.theme,
                themePreference: ctx.themePreference,
                locale: ctx.locale,
                fontSizes: ctx.fontSizes,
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
    return () => {
      disposed = true;
      window.removeEventListener('message', handler);
      clearAllSubscriptions();
    };
  }, [clearAllSubscriptions, sdk]);

  if (!assetUrlAllowed) {
    return (
      <div
        className="card"
        data-testid={`sandbox-iframe-error-${pluginId}`}
        style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
      >
        <div className="card-title">{title}</div>
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          Blocked untrusted sandbox iframe asset URL for plugin <code>{pluginId}</code>:{' '}
          <code>{assetUrl}</code>
        </div>
      </div>
    );
  }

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

      {ticketState === 'ready' ? (
        <iframe
          key={`${pluginId}:${assetUrl}:${ticketAttempt}`}
          ref={iframeRef}
          title={`${title} (${pluginId})`}
          src={assetUrl}
          sandbox="allow-scripts"
          onLoad={handleIframeLoad}
          style={{
            width: '100%',
            height,
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
            background: 'var(--bg-canvas)',
          }}
        />
      ) : ticketState === 'error' ? (
        <div
          role="alert"
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 10,
            fontSize: 12,
            color: 'var(--text-muted)',
            padding: 12,
          }}
        >
          <span>{t('auth.loadFailed')}</span>
          <button
            type="button"
            className="btn sm"
            onClick={() => setTicketAttempt((n) => n + 1)}
          >
            {t('auth.retry')}
          </button>
        </div>
      ) : (
        <div role="status" style={{ fontSize: 12, color: 'var(--text-muted)', padding: 12 }}>
          {t('common.loading')}
        </div>
      )}
    </div>
  );
}
