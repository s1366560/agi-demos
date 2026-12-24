import type { IpcSenderEventLike } from './securityGuards';

export const CAPTURE_PARTITION_NAME = 'ephemeral-capture';
export const CAPTURE_PARTITION_PREFIX = 'ephemeral-capture-';
export const CAPTURE_WINDOW_ORIGIN = 'https://capture.agistack.invalid';
export const CAPTURE_WINDOW_URL = `${CAPTURE_WINDOW_ORIGIN}/index.html`;
export const CAPTURE_PCM_WORKLET_URL = `${CAPTURE_WINDOW_ORIGIN}/pcm-worklet.js`;
export const CAPTURE_WINDOW_CSP =
  "default-src 'none'; script-src 'self'; worker-src 'self'; connect-src 'none'; img-src 'none'; media-src 'self' mediastream:;";
export const CAPTURE_MIN_DURATION_MS = 1_000;
export const CAPTURE_MAX_DURATION_MS = 15_000;
export const CAPTURE_DEFAULT_DURATION_MS = 5_000;
export const CAPTURE_DEFAULT_FPS = 15;
export const CAPTURE_MIN_FPS = 1;
export const CAPTURE_MAX_FPS = 30;
export const CAPTURE_MAX_ENCODED_BYTES = 32 * 1024 * 1024;
export const CAPTURE_ALLOWED_MIME_TYPE = 'video/webm';
export const CAPTURE_DEFAULT_AUDIO_SAMPLE_RATE_HZ = 16_000;
export const CAPTURE_ALLOWED_AUDIO_SAMPLE_RATES = Object.freeze([16_000, 24_000] as const);
export const CAPTURE_DEFAULT_AUDIO_FRAME_MS = 20;
export const CAPTURE_MIN_AUDIO_FRAME_MS = 10;
export const CAPTURE_MAX_AUDIO_FRAME_MS = 100;
export const CAPTURE_MAX_AUDIO_FRAME_BYTES = 64 * 1024;
export const CAPTURE_MIN_PLAYBACK_SAMPLE_RATE_HZ = 8_000;
export const CAPTURE_MAX_PLAYBACK_SAMPLE_RATE_HZ = 48_000;
export const CAPTURE_MAX_PLAYBACK_FRAME_BYTES = 128 * 1024;
export const CAPTURE_MAX_PLAYBACK_BASE64_LEN =
  Math.ceil(CAPTURE_MAX_PLAYBACK_FRAME_BYTES / 3) * 4 + 16;
export const CAPTURE_MAX_PLAYBACK_QUEUE_MS = 10_000;
export const CAPTURE_RPC_METHODS = Object.freeze([
  'capture.record_start',
  'capture.record_stop',
  'capture.audio_start',
  'capture.audio_stop',
  'capture.audio_play',
  'capture.audio_stop_playback',
] as const);

export const RECORDING_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;
export const AUDIO_SESSION_ID_RE = /^[A-Za-z0-9._:-]{1,96}$/;

export interface CaptureDesktopSourceLike {
  readonly id: string;
  readonly name: string;
  readonly display_id: string;
}

export interface CaptureProtocolLike {
  handle(
    scheme: string,
    handler: (request: { readonly url: string }) => Response | Promise<Response>,
  ): void;
  unhandle?(scheme: string): void;
}

export interface CaptureSessionLike {
  readonly protocol: CaptureProtocolLike;
  setPermissionCheckHandler(
    handler:
      | ((
          wc: unknown,
          permission: string,
          origin: string,
          details?: { mediaType?: string; mediaTypes?: string[]; requestingUrl?: string },
        ) => boolean)
      | null,
  ): void;
  setPermissionRequestHandler(
    handler:
      | ((
          wc: unknown,
          permission: string,
          callback: (permissionGranted: boolean) => void,
          details?: {
            mediaType?: string;
            mediaTypes?: string[];
            requestingUrl?: string;
            securityOrigin?: string;
          },
        ) => void)
      | null,
  ): void;
  setDevicePermissionHandler?(handler: (() => boolean) | null): void;
  on(event: 'will-download', listener: (event: { preventDefault(): void }) => void): void;
  readonly webRequest: {
    onBeforeRequest(
      listener: (
        details: { url: string; resourceType?: string },
        callback: (response: { cancel?: boolean }) => void,
      ) => void,
    ): void;
    onHeadersReceived(
      listener: (
        details: { resourceType?: string; responseHeaders?: Record<string, string[]> },
        callback: (response: { responseHeaders?: Record<string, string[]> }) => void,
      ) => void,
    ): void;
  };
  closeAllConnections?(): Promise<void> | void;
  clearCache?(): Promise<void> | void;
  clearStorageData?(): Promise<void> | void;
  clearData?(): Promise<void> | void;
}

export interface CaptureWindowWebPreferences {
  readonly session: CaptureSessionLike;
  readonly preload: string;
  readonly sandbox: true;
  readonly contextIsolation: true;
  readonly nodeIntegration: false;
  readonly nodeIntegrationInWorker: false;
  readonly nodeIntegrationInSubFrames: false;
  readonly webviewTag: false;
  readonly devTools: false;
  readonly navigateOnDragDrop: false;
  readonly disableDialogs: true;
  readonly spellcheck: false;
  readonly backgroundThrottling: false;
  readonly webSecurity: true;
  readonly allowRunningInsecureContent: false;
}

export interface CaptureWindowSpec {
  readonly width: number;
  readonly height: number;
  readonly show: false;
  readonly frame: false;
  readonly focusable: false;
  readonly skipTaskbar: true;
  readonly resizable: false;
  readonly autoHideMenuBar: true;
  readonly fullscreenable: false;
  readonly partition: string;
  readonly partitionCache: false;
  readonly csp: string;
  readonly webPreferences: CaptureWindowWebPreferences;
}

export interface CaptureWindowLike {
  readonly webContents: {
    readonly id: number;
    readonly mainFrame: IpcSenderEventLike['senderFrame'];
    isDestroyed(): boolean;
    send(channel: string, payload: unknown): void;
    setWindowOpenHandler(handler: () => { action: 'deny' }): void;
    setWebRTCIPHandlingPolicy(policy: string): void;
    on(event: string, listener: (...args: unknown[]) => void): void;
    once(event: string, listener: (...args: unknown[]) => void): void;
  };
  loadURL(url: string): Promise<void>;
  removeMenu?(): void;
  isDestroyed(): boolean;
  destroy(): void;
  on(event: string, listener: (...args: unknown[]) => void): void;
  once(event: string, listener: (...args: unknown[]) => void): void;
}

export interface CaptureIpcMainLike {
  on(channel: string, listener: (event: IpcSenderEventLike, payload: unknown) => void): void;
  removeListener(
    channel: string,
    listener: (event: IpcSenderEventLike, payload: unknown) => void,
  ): void;
}

export interface CaptureWindowControllerDeps {
  readonly ipcMain: CaptureIpcMainLike;
  readonly createSession: (
    partition: string,
    options: { cache: false },
  ) => CaptureSessionLike;
  readonly createWindow: (spec: CaptureWindowSpec) => CaptureWindowLike;
  readonly getDesktopSources: (opts: {
    types: ('screen' | 'window')[];
    thumbnailSize: { width: number; height: number };
  }) => Promise<readonly CaptureDesktopSourceLike[]>;
  readonly preloadPath?: string;
  readonly pcmWorkletSource?: string;
  readonly now?: () => number;
  readonly randomUUID?: () => string;
  readonly stopFlushTimeoutMs?: number;
  readonly safetyGraceMs?: number;
  readonly onRecordingCompleted?: (info: {
    recording_id: string;
    plugin_id: string;
    duration_ms: number;
    byte_length: number;
  }) => void;
}

export interface RecordStartParams {
  readonly recording_id?: unknown;
  readonly display_id?: unknown;
  readonly window_id?: unknown;
  readonly fps?: unknown;
  readonly max_duration_ms?: unknown;
  readonly duration_seconds?: unknown;
}

export interface RecordStartResult {
  readonly ok: true;
  readonly recording_id: string;
  readonly status: 'recording';
  readonly mime_type: typeof CAPTURE_ALLOWED_MIME_TYPE;
  readonly max_duration_ms: number;
  readonly duration_seconds: number;
  readonly fps: number;
  readonly source_id: string;
  readonly display_id: string | null;
  readonly window_id: string | null;
  readonly started_at_ms: number;
}

export interface RecordStopResult {
  readonly ok: true;
  readonly recording_id: string;
  readonly mime_type: typeof CAPTURE_ALLOWED_MIME_TYPE;
  readonly duration_ms: number;
  readonly byte_length: number;
  readonly data_base64: string;
  readonly display_id: string | null;
  readonly window_id: string | null;
}

export interface AudioStartParams {
  readonly session_id?: unknown;
  readonly sample_rate_hz?: unknown;
  readonly frame_ms?: unknown;
  readonly channels?: unknown;
}

export interface AudioStartResult {
  readonly ok: true;
  readonly session_id: string;
  readonly sample_rate_hz: number;
  readonly channels: 1;
  readonly frame_ms: number;
  readonly status: 'streaming';
  readonly started_at_ms: number;
}

export interface AudioStopParams {
  readonly session_id?: unknown;
}

export interface AudioStopResult {
  readonly ok: true;
  readonly stopped: boolean;
  readonly session_id: string | null;
}

export interface AudioPlayParams {
  readonly sample_rate_hz?: unknown;
  readonly channels?: unknown;
  readonly pcm_base64?: unknown;
}

export interface AudioPlayResult {
  readonly ok: true;
  readonly accepted: boolean;
  readonly generation?: number;
  readonly dropped?: 'queue_full';
  readonly sample_rate_hz: number;
  readonly channels: 1;
  readonly byte_length: number;
  readonly duration_ms: number;
  readonly queued_ms: number;
}

export interface AudioStopPlaybackResult {
  readonly ok: true;
  readonly stopped: boolean;
}

export type CaptureBridgeEmitter = (method: string, params: Record<string, unknown>) => void;

/** Callback contract for 20ms mono PCM16 AudioWorklet frames. */
export type CaptureAudioFrameListener = (frame: {
  readonly streamId: string;
  readonly pcm16: Uint8Array;
  readonly sampleRate: number;
  readonly rms?: number;
  readonly timestampMs?: number;
}) => void;

export function clampCaptureDurationMs(rawDurationMs: unknown, rawDurationSeconds?: unknown): number {
  if (typeof rawDurationMs === 'number' && Number.isFinite(rawDurationMs)) {
    return Math.max(
      CAPTURE_MIN_DURATION_MS,
      Math.min(CAPTURE_MAX_DURATION_MS, Math.round(rawDurationMs)),
    );
  }
  if (typeof rawDurationSeconds === 'number' && Number.isFinite(rawDurationSeconds)) {
    return Math.max(
      CAPTURE_MIN_DURATION_MS,
      Math.min(CAPTURE_MAX_DURATION_MS, Math.round(rawDurationSeconds * 1000)),
    );
  }
  return CAPTURE_DEFAULT_DURATION_MS;
}

export function clampCaptureFps(rawFps: unknown): number {
  if (typeof rawFps !== 'number' || !Number.isFinite(rawFps)) {
    return CAPTURE_DEFAULT_FPS;
  }
  return Math.max(CAPTURE_MIN_FPS, Math.min(CAPTURE_MAX_FPS, Math.round(rawFps)));
}

export function normalizeCaptureAudioSampleRate(rawRate: unknown): number {
  if (rawRate === undefined || rawRate === null) {
    return CAPTURE_DEFAULT_AUDIO_SAMPLE_RATE_HZ;
  }
  if (typeof rawRate === 'number' && Number.isFinite(rawRate)) {
    const rounded = Math.round(rawRate);
    if (rounded === 16_000 || rounded === 24_000) {
      return rounded;
    }
  }
  throw new Error('Unsupported audio sample_rate_hz (expected 16000 or 24000)');
}

export function normalizeCapturePlaybackSampleRate(rawRate: unknown): number {
  if (typeof rawRate === 'number' && Number.isFinite(rawRate)) {
    const rounded = Math.round(rawRate);
    if (
      rounded >= CAPTURE_MIN_PLAYBACK_SAMPLE_RATE_HZ &&
      rounded <= CAPTURE_MAX_PLAYBACK_SAMPLE_RATE_HZ
    ) {
      return rounded;
    }
  }
  throw new Error('Unsupported audio playback sample_rate_hz (expected 8000..=48000)');
}

const STRICT_BASE64_RE = /^[A-Za-z0-9+/]+={0,2}$/;

export function decodeStrictPcm16Base64(rawBase64: unknown): Uint8Array {
  if (typeof rawBase64 !== 'string') {
    throw new Error('Invalid pcm_base64 payload (expected base64 string)');
  }
  const clean = rawBase64.trim();
  if (clean.length === 0) {
    throw new Error('Empty pcm_base64 payload');
  }
  if (clean.length > CAPTURE_MAX_PLAYBACK_BASE64_LEN) {
    throw new Error('Audio playback PCM16 chunk exceeds 128 KiB limit');
  }
  if (clean.length % 4 !== 0 || !STRICT_BASE64_RE.test(clean)) {
    throw new Error('Invalid base64 encoding in pcm_base64');
  }
  const decoded = Buffer.from(clean, 'base64');
  if (
    decoded.byteLength === 0 ||
    decoded.byteLength % 2 !== 0 ||
    decoded.byteLength > CAPTURE_MAX_PLAYBACK_FRAME_BYTES
  ) {
    throw new Error('Invalid PCM16 playback byte length (must be non-empty even bytes <= 128 KiB)');
  }
  return new Uint8Array(decoded.buffer, decoded.byteOffset, decoded.byteLength);
}

export function clampCaptureAudioFrameMs(rawFrameMs: unknown): number {
  if (typeof rawFrameMs !== 'number' || !Number.isFinite(rawFrameMs)) {
    return CAPTURE_DEFAULT_AUDIO_FRAME_MS;
  }
  return Math.max(
    CAPTURE_MIN_AUDIO_FRAME_MS,
    Math.min(CAPTURE_MAX_AUDIO_FRAME_MS, Math.round(rawFrameMs)),
  );
}

/**
 * Allows strictly the pinned in-process synthetic HTTPS document URL
 * (`https://capture.agistack.invalid/index.html`) and its pinned AudioWorklet
 * module (`https://capture.agistack.invalid/pcm-worklet.js`) so Chromium grants
 * a real SecureContext (`navigator.mediaDevices` + `AudioContext.audioWorklet`)
 * with zero external network egress.
 */
export function isAllowedCaptureRequestUrl(rawUrl: string): boolean {
  if (typeof rawUrl !== 'string') return false;
  const trimmed = rawUrl.trim();
  return trimmed === CAPTURE_WINDOW_URL || trimmed === CAPTURE_PCM_WORKLET_URL;
}

export function buildCaptureBlankDocumentHtml(): string {
  return (
    '<!doctype html><html><head><meta charset="utf-8">' +
    `<meta http-equiv="Content-Security-Policy" content="${CAPTURE_WINDOW_CSP}">` +
    '</head><body></body></html>'
  );
}
