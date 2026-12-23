import { useEffect, useRef } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { OpenskyI18nKey } from './locale';
import type { OpenskyCommandRequest } from '@agistack/opensky-contracts/generated/OpenskyCommandRequest';
import type { OpenskyCommandResponse } from '@agistack/opensky-contracts/generated/OpenskyCommandResponse';
import type { OpenskyDiagnosticsDto } from '@agistack/opensky-contracts/generated/OpenskyDiagnosticsDto';
import type { OpenskyDisplayDto } from '@agistack/opensky-contracts/generated/OpenskyDisplayDto';
import type { OpenskyLessonDto } from '@agistack/opensky-contracts/generated/OpenskyLessonDto';
import type { OpenskyRecordingDto } from '@agistack/opensky-contracts/generated/OpenskyRecordingDto';
import type { OpenskyStatusDto } from '@agistack/opensky-contracts/generated/OpenskyStatusDto';
import type { OpenskyStreamEvent } from '@agistack/opensky-contracts/generated/OpenskyStreamEvent';
import type { OpenskyVoiceActionRequest } from '@agistack/opensky-contracts/generated/OpenskyVoiceActionRequest';
import type { OpenskyVoiceStatusDto } from '@agistack/opensky-contracts/generated/OpenskyVoiceStatusDto';
import type { OpenskyWorkflowDto } from '@agistack/opensky-contracts/generated/OpenskyWorkflowDto';
import type { OpenskyWorkflowRunRequest } from '@agistack/opensky-contracts/generated/OpenskyWorkflowRunRequest';

export interface SurfaceBarBridge {
  resize?: (width: number, height: number) => Promise<boolean>;
  hide?: () => Promise<boolean>;
  focusMain?: () => Promise<boolean>;
}

export function getSurfaceBarBridge(): SurfaceBarBridge | undefined {
  if (typeof window === 'undefined') return undefined;
  return (window as unknown as { agistackSurfaceBar?: SurfaceBarBridge }).agistackSurfaceBar;
}

export interface DesktopRevealBridge {
  revealPath?: (targetPath: string) => Promise<boolean>;
}

export function getDesktopRevealBridge(): DesktopRevealBridge | undefined {
  if (typeof window === 'undefined') return undefined;
  return (window as unknown as { agistackDesktop?: DesktopRevealBridge }).agistackDesktop;
}

export interface StopResponse {
  stopped: boolean;
  status?: OpenskyStatusDto;
}

export interface WorkflowRunResponse {
  workflow_id: string;
  run_id: string;
  steps_executed: number;
  status: string;
}

export interface WindowLockResponse {
  window_locked: boolean;
  window_id: string | null;
  title: string | null;
}

export interface PermissionsSnapshotResponse {
  permissions: Record<string, unknown> | null;
  bridge_permissions?: Record<string, unknown> | null;
  driver_helpers?: Record<string, unknown> | null;
  surface_bridge_connected?: boolean;
  platform: string;
}

export interface OpenPermissionSettingsResponse {
  opened: boolean;
  permission: string;
  guidance: string;
}

export type DesktopPermissionTarget = 'accessibility' | 'screen' | 'microphone';

function postJson<T>(sdk: PluginUiSdk, path: string, body: unknown): Promise<T> {
  return sdk.routes.fetch<T>(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
}

export function fetchStatus(sdk: PluginUiSdk): Promise<OpenskyStatusDto> {
  return sdk.routes.fetch<OpenskyStatusDto>('/status');
}

export function submitCommand(
  sdk: PluginUiSdk,
  req: OpenskyCommandRequest,
): Promise<OpenskyCommandResponse> {
  return postJson<OpenskyCommandResponse>(sdk, '/command', req);
}

export function triggerEmergencyStop(sdk: PluginUiSdk): Promise<StopResponse> {
  return sdk.routes.fetch<StopResponse>('/stop', { method: 'POST' });
}

export function fetchVoiceStatus(sdk: PluginUiSdk): Promise<OpenskyVoiceStatusDto> {
  return sdk.routes.fetch<OpenskyVoiceStatusDto>('/voice');
}

export function controlVoice(
  sdk: PluginUiSdk,
  req: OpenskyVoiceActionRequest,
): Promise<OpenskyVoiceStatusDto> {
  return postJson<OpenskyVoiceStatusDto>(sdk, '/voice', req);
}

export function fetchDiagnostics(sdk: PluginUiSdk): Promise<OpenskyDiagnosticsDto> {
  return sdk.routes.fetch<OpenskyDiagnosticsDto>('/diagnostics');
}

export function fetchWorkflows(sdk: PluginUiSdk): Promise<OpenskyWorkflowDto[]> {
  return sdk.routes.fetch<OpenskyWorkflowDto[]>('/workflows');
}

export function createWorkflow(
  sdk: PluginUiSdk,
  body: { name: string; description: string; lines: string[] },
): Promise<OpenskyWorkflowDto> {
  return postJson<OpenskyWorkflowDto>(sdk, '/workflows', body);
}

export function deleteWorkflow(
  sdk: PluginUiSdk,
  id: string,
): Promise<{ deleted: boolean; id: string }> {
  return sdk.routes.fetch<{ deleted: boolean; id: string }>(
    `/workflows/${encodeURIComponent(id)}`,
    { method: 'DELETE' },
  );
}

export function runWorkflow(
  sdk: PluginUiSdk,
  id: string,
  req: OpenskyWorkflowRunRequest,
): Promise<WorkflowRunResponse> {
  return postJson<WorkflowRunResponse>(
    sdk,
    `/workflows/${encodeURIComponent(id)}/run`,
    req,
  );
}

export function startLearning(sdk: PluginUiSdk, name: string): Promise<OpenskyLessonDto> {
  return postJson<OpenskyLessonDto>(sdk, '/learning/start', { name });
}

export function reviewLearning(sdk: PluginUiSdk): Promise<OpenskyLessonDto> {
  return sdk.routes.fetch<OpenskyLessonDto>('/learning/review', { method: 'POST' });
}

export function saveLearning(
  sdk: PluginUiSdk,
  body: { name?: string; lines?: string[] } = {},
): Promise<OpenskyWorkflowDto> {
  return postJson<OpenskyWorkflowDto>(sdk, '/learning/save', body);
}

export function cancelLearning(sdk: PluginUiSdk): Promise<OpenskyLessonDto> {
  return sdk.routes.fetch<OpenskyLessonDto>('/learning/cancel', { method: 'POST' });
}

export function fetchDisplays(sdk: PluginUiSdk): Promise<OpenskyDisplayDto[]> {
  return sdk.routes.fetch<OpenskyDisplayDto[]>('/displays');
}

export function selectDisplay(
  sdk: PluginUiSdk,
  displayId: string | null,
): Promise<{ selected_display_id: string | null }> {
  return postJson<{ selected_display_id: string | null }>(sdk, '/displays', {
    display_id: displayId,
  });
}

export function fetchWindowLock(sdk: PluginUiSdk): Promise<WindowLockResponse> {
  return sdk.routes.fetch<WindowLockResponse>('/window-lock');
}

export function setWindowLock(
  sdk: PluginUiSdk,
  body: { lock?: boolean; release?: boolean; window_id?: string },
): Promise<WindowLockResponse> {
  return postJson<WindowLockResponse>(sdk, '/window-lock', body);
}

export function fetchRecordings(sdk: PluginUiSdk): Promise<OpenskyRecordingDto[]> {
  return sdk.routes.fetch<OpenskyRecordingDto[]>('/recordings');
}

export function controlRecording(
  sdk: PluginUiSdk,
  body: {
    action: 'start' | 'stop';
    duration_seconds?: number;
    display_id?: string | null;
    recording_id?: string;
  },
): Promise<OpenskyRecordingDto | { stopped: boolean; recording_id: string }> {
  return postJson(sdk, '/recordings', body);
}

export function fetchPermissions(sdk: PluginUiSdk): Promise<PermissionsSnapshotResponse> {
  return sdk.routes.fetch<PermissionsSnapshotResponse>('/permissions');
}

export function requestPermission(
  sdk: PluginUiSdk,
  permission: DesktopPermissionTarget,
): Promise<PermissionsSnapshotResponse & { requested: string }> {
  return postJson(sdk, '/permissions', { permission });
}

export function openPermissionSettings(
  sdk: PluginUiSdk,
  permission: DesktopPermissionTarget,
): Promise<OpenPermissionSettingsResponse> {
  return postJson<OpenPermissionSettingsResponse>(sdk, '/permissions/open-settings', {
    permission,
  });
}

function parseStreamEvent(raw: unknown): OpenskyStreamEvent | null {
  if (raw && typeof raw === 'object' && 'kind' in raw) {
    return raw as OpenskyStreamEvent;
  }
  if (typeof raw === 'string') {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === 'object' && 'kind' in parsed) {
        return parsed as OpenskyStreamEvent;
      }
    } catch {
      return null;
    }
  }
  return null;
}

const STREAM_INITIAL_BACKOFF_MS = 1000;
const STREAM_MAX_BACKOFF_MS = 30_000;

function extractErrorStatus(err: unknown): number | undefined {
  if (!err || typeof err !== 'object') return undefined;
  const candidate = (err as { status?: unknown }).status;
  return typeof candidate === 'number' ? candidate : undefined;
}

export function extractOpenskyErrorCode(err: unknown): string | undefined {
  if (!err || typeof err !== 'object') return undefined;
  const failure = (err as { failure?: { code?: unknown } }).failure;
  if (failure && typeof failure.code === 'string' && failure.code.trim()) {
    return failure.code.trim();
  }
  const status = extractErrorStatus(err);
  return status && status > 0 ? `HTTP_${status}` : undefined;
}

/**
 * Formats host/sandbox route errors into clear user-facing denial/failure prompts.
 * In sandboxed plugin frames, `guest.tsx` emits `Error('Plugin request failed')`
 * carrying `{ status, failure: { code } }`; surface the HTTP status and code
 * rather than leaving an opaque generic error.
 */
export function formatOpenskyError(
  err: unknown,
  tr: (key: OpenskyI18nKey, params?: Record<string, string | number>) => string,
): string {
  const status = extractErrorStatus(err);
  const code =
    err && typeof err === 'object'
      ? (() => {
          const raw = (err as { failure?: { code?: unknown } }).failure?.code;
          return typeof raw === 'string' && raw.trim() ? raw.trim() : undefined;
        })()
      : undefined;
  const rawMessage = err instanceof Error ? err.message.trim() : String(err).trim();
  const isGeneric = !rawMessage || rawMessage === 'Plugin request failed';

  const statusText =
    status === 401
      ? tr('opensky.error.unauthorized')
      : status === 403
        ? tr('opensky.error.forbidden')
        : status === 400
          ? tr('opensky.error.rejected')
          : status === 409
            ? tr('opensky.error.conflict')
            : status === 503
              ? tr('opensky.error.unavailable')
              : null;

  const base = statusText
    ? !isGeneric && !rawMessage.includes(statusText)
      ? `${statusText} (${rawMessage})`
      : statusText
    : !isGeneric
      ? rawMessage
      : status && status > 0
        ? `Request failed (HTTP ${status})`
        : 'Plugin request failed';

  return code && !base.includes(code) ? `${base} [${code}]` : base;
}

/** Subscribes to `GET /api/v1/p/agistack.opensky/stream` via scoped SDK eventSource. */
export function useOpenskyStream(
  sdk: PluginUiSdk,
  onEvent: (event: OpenskyStreamEvent) => void,
): void {
  const onEventRef = useRef(onEvent);
  onEventRef.current = onEvent;

  useEffect(() => {
    const openStream = sdk.routes.eventSource;
    if (typeof openStream !== 'function') return;
    const controller = new AbortController();
    let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
    let disposed = false;
    let attempt = 0;

    const scheduleReconnect = (): void => {
      if (disposed || controller.signal.aborted) return;
      const delay = Math.min(STREAM_MAX_BACKOFF_MS, STREAM_INITIAL_BACKOFF_MS * 2 ** attempt);
      attempt += 1;
      reconnectTimer = setTimeout(() => {
        reconnectTimer = undefined;
        void connect();
      }, delay);
    };

    const connect = async (): Promise<void> => {
      if (disposed || controller.signal.aborted) return;
      try {
        const stream = openStream<OpenskyStreamEvent>('/stream', {
          signal: controller.signal,
        });
        for await (const frame of stream) {
          if (disposed || controller.signal.aborted) return;
          const event = parseStreamEvent(frame);
          if (event) {
            attempt = 0;
            onEventRef.current(event);
          }
        }
        scheduleReconnect();
      } catch (err) {
        if (disposed || controller.signal.aborted) return;
        const status = extractErrorStatus(err);
        if (status === 401 || status === 403) {
          return;
        }
        scheduleReconnect();
      }
    };

    void connect();
    return () => {
      disposed = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      controller.abort();
    };
  }, [sdk]);
}
