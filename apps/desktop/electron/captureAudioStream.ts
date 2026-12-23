import type { SurfaceLeaseTag } from './surfaceBridge';
import {
  AUDIO_SESSION_ID_RE,
  CAPTURE_MAX_AUDIO_FRAME_BYTES,
  CAPTURE_PCM_WORKLET_URL,
  clampCaptureAudioFrameMs,
  normalizeCaptureAudioSampleRate,
  type AudioStartParams,
  type AudioStartResult,
  type AudioStopParams,
  type AudioStopResult,
  type CaptureAudioFrameListener,
  type CaptureBridgeEmitter,
  type CaptureWindowLike,
} from './captureWindowPolicy';

interface ActiveAudioSession {
  readonly sessionId: string;
  readonly lease: SurfaceLeaseTag;
  readonly sampleRateHz: number;
  readonly frameMs: number;
  readonly startedAtMs: number;
}

interface StartingAudioAttempt {
  readonly epoch: number;
  readonly sessionId: string;
  readonly lease: SurfaceLeaseTag;
}

export interface AudioStreamHostCallbacks {
  readonly now: () => number;
  readonly nextUuid: () => string;
  readonly isDisposed: () => boolean;
  readonly ensureWindow: () => Promise<CaptureWindowLike>;
  readonly getWindow: () => CaptureWindowLike | null;
  readonly cleanupWindowIfIdle: () => Promise<void>;
}

function sameLeaseOwner(a: SurfaceLeaseTag, b: SurfaceLeaseTag): boolean {
  return a.plugin_id === b.plugin_id && a.generation === b.generation;
}

/**
 * Orchestrates hidden mono PCM16 microphone streaming (`capture.audio_start`,
 * `capture.audio_stop`, `capture.audio_frame`) on top of `CaptureWindowController`
 * with strict lease-owner exclusivity, atomic in-flight start cancellation, and
 * deterministic teardown across stop, replacement, lease revocation, or disconnect.
 */
export class CaptureAudioStreamManager {
  private readonly host: AudioStreamHostCallbacks;
  private activeSession: ActiveAudioSession | null = null;
  private startingAttempt: StartingAudioAttempt | null = null;
  private nextStartEpoch = 0;
  private listener: CaptureAudioFrameListener | null = null;
  private bridgeEmitter: CaptureBridgeEmitter | null = null;

  constructor(host: AudioStreamHostCallbacks) {
    this.host = host;
  }

  isActive(): boolean {
    return (
      this.activeSession !== null || this.startingAttempt !== null || this.listener !== null
    );
  }

  hasActiveSession(): boolean {
    return this.activeSession !== null;
  }

  setFrameListener(listener: CaptureAudioFrameListener | null): void {
    this.listener = listener;
  }

  setBridgeEmitter(emitter: CaptureBridgeEmitter | null): void {
    this.bridgeEmitter = emitter;
  }

  async start(params: AudioStartParams, lease: SurfaceLeaseTag): Promise<AudioStartResult> {
    if (this.host.isDisposed()) {
      throw new Error('Capture window controller has been disposed');
    }
    if (
      params.channels !== undefined &&
      params.channels !== null &&
      params.channels !== 1
    ) {
      throw new Error('Only mono (channels=1) PCM16 audio capture is supported');
    }

    // Enforce single-owner exclusivity before mutating any state.
    if (this.activeSession && !sameLeaseOwner(this.activeSession.lease, lease)) {
      throw new Error('Desktop audio stream is owned by a different plugin or generation');
    }
    if (this.startingAttempt && !sameLeaseOwner(this.startingAttempt.lease, lease)) {
      throw new Error('Desktop audio stream startup is owned by a different plugin or generation');
    }

    const requestedId =
      typeof params.session_id === 'string' ? params.session_id.trim() : '';
    const sessionId = requestedId
      ? (() => {
          if (!AUDIO_SESSION_ID_RE.test(requestedId)) {
            throw new Error('Invalid audio session_id format');
          }
          return requestedId;
        })()
      : `aud-${this.host.nextUuid().replace(/-/g, '').slice(0, 16)}`;

    const sampleRateHz = normalizeCaptureAudioSampleRate(params.sample_rate_hz);
    const frameMs = clampCaptureAudioFrameMs(params.frame_ms);

    // Same-owner replacement: supersede any prior in-flight start and notify Host of replaced session.
    if (this.startingAttempt) {
      this.startingAttempt = null;
    }
    if (this.activeSession) {
      const replacedId = this.activeSession.sessionId;
      this.activeSession = null;
      this.sendStopToWindow(replacedId);
      this.bridgeEmitter?.('capture.audio_stopped', {
        session_id: replacedId,
        reason: 'replaced_by_new_session',
      });
    }

    const attempt: StartingAudioAttempt = {
      epoch: ++this.nextStartEpoch,
      sessionId,
      lease,
    };
    this.startingAttempt = attempt;

    let createdSession: ActiveAudioSession | null = null;
    try {
      const win = await this.host.ensureWindow();
      if (this.host.isDisposed() || this.startingAttempt !== attempt) {
        if (this.startingAttempt === attempt) {
          this.startingAttempt = null;
        }
        await this.host.cleanupWindowIfIdle();
        throw new Error('Audio capture start cancelled by lifecycle teardown');
      }

      const startedAtMs = this.host.now();
      this.startingAttempt = null;
      createdSession = {
        sessionId,
        lease,
        sampleRateHz,
        frameMs,
        startedAtMs,
      };
      this.activeSession = createdSession;
      win.webContents.send('capture:audio-start', {
        sessionId,
        sampleRateHz,
        frameMs,
        workletUrl: CAPTURE_PCM_WORKLET_URL,
      });

      return {
        ok: true,
        session_id: sessionId,
        sample_rate_hz: sampleRateHz,
        channels: 1,
        frame_ms: frameMs,
        status: 'streaming',
        started_at_ms: startedAtMs,
      };
    } catch (err) {
      if (this.startingAttempt === attempt) {
        this.startingAttempt = null;
      }
      if (createdSession && this.activeSession === createdSession) {
        this.activeSession = null;
      }
      await this.host.cleanupWindowIfIdle();
      throw err;
    } finally {
      if (this.startingAttempt === attempt) {
        this.startingAttempt = null;
      }
    }
  }

  async stop(params: AudioStopParams, lease: SurfaceLeaseTag): Promise<AudioStopResult> {
    const requestedId =
      typeof params.session_id === 'string' && params.session_id.trim().length > 0
        ? params.session_id.trim()
        : null;

    let cancelledStartingId: string | null = null;
    if (this.startingAttempt) {
      const matchesRequested =
        !requestedId || this.startingAttempt.sessionId === requestedId;
      if (matchesRequested) {
        if (!sameLeaseOwner(this.startingAttempt.lease, lease)) {
          throw new Error('Desktop audio stream startup is owned by a different plugin or generation');
        }
        cancelledStartingId = this.startingAttempt.sessionId;
        this.startingAttempt = null;
      }
    }

    const active = this.activeSession;
    if (!active) {
      await this.host.cleanupWindowIfIdle();
      return {
        ok: true,
        stopped: cancelledStartingId !== null,
        session_id: cancelledStartingId ?? requestedId,
      };
    }
    if (requestedId && requestedId !== active.sessionId) {
      if (cancelledStartingId !== null) {
        await this.host.cleanupWindowIfIdle();
        return { ok: true, stopped: true, session_id: cancelledStartingId };
      }
      return { ok: true, stopped: false, session_id: requestedId };
    }
    if (active.lease.plugin_id !== lease.plugin_id) {
      throw new Error('Desktop audio stream is owned by a different plugin');
    }
    if (active.lease.generation !== lease.generation) {
      throw new Error('Desktop audio stream is owned by a different plugin generation');
    }

    const stoppedId = active.sessionId;
    this.activeSession = null;
    this.sendStopToWindow(stoppedId);
    await this.host.cleanupWindowIfIdle();
    return { ok: true, stopped: true, session_id: stoppedId };
  }

  handleAudioFrameIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as {
      sessionId?: unknown;
      streamId?: unknown;
      pcm16?: unknown;
      sampleRate?: unknown;
      rms?: unknown;
      timestampMs?: unknown;
    };

    const rawId =
      typeof msg.sessionId === 'string' && msg.sessionId.length > 0
        ? msg.sessionId
        : typeof msg.streamId === 'string'
          ? msg.streamId
          : '';
    if (!rawId) return;

    let bytes: Uint8Array;
    if (Buffer.isBuffer(msg.pcm16)) {
      bytes = msg.pcm16;
    } else if (msg.pcm16 instanceof Uint8Array) {
      bytes = msg.pcm16;
    } else {
      return;
    }
    if (
      bytes.byteLength === 0 ||
      bytes.byteLength % 2 !== 0 ||
      bytes.byteLength > CAPTURE_MAX_AUDIO_FRAME_BYTES
    ) {
      return;
    }

    const sampleRate =
      typeof msg.sampleRate === 'number' && Number.isFinite(msg.sampleRate) && msg.sampleRate > 0
        ? Math.round(msg.sampleRate)
        : 0;
    if (sampleRate === 0) return;

    const rms =
      typeof msg.rms === 'number' && Number.isFinite(msg.rms)
        ? Math.max(0, Math.min(1, msg.rms))
        : computePcm16Rms(bytes);
    const timestampMs =
      typeof msg.timestampMs === 'number' && Number.isFinite(msg.timestampMs)
        ? Math.round(msg.timestampMs)
        : this.host.now();

    if (this.listener) {
      this.listener({
        streamId: rawId,
        pcm16: bytes,
        sampleRate,
        rms,
        timestampMs,
      });
    }

    const active = this.activeSession;
    if (!active || active.sessionId !== rawId || !this.bridgeEmitter) {
      return;
    }
    const pcmBase64 = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString(
      'base64',
    );
    this.bridgeEmitter('capture.audio_frame', {
      session_id: active.sessionId,
      sample_rate_hz: sampleRate,
      pcm_base64: pcmBase64,
      rms,
      timestamp_ms: timestampMs,
    });
  }

  handleAudioErrorIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { sessionId?: unknown; message?: unknown };
    const active = this.activeSession;
    if (!active) return;
    if (typeof msg.sessionId === 'string' && msg.sessionId !== active.sessionId) return;
    const sessionId = active.sessionId;
    this.activeSession = null;
    this.bridgeEmitter?.('capture.audio_stopped', {
      session_id: sessionId,
      reason:
        typeof msg.message === 'string' && msg.message.trim().length > 0
          ? msg.message.trim()
          : 'Audio capture error',
    });
    void this.host.cleanupWindowIfIdle();
  }

  onWindowClosed(): void {
    const active = this.activeSession;
    this.startingAttempt = null;
    this.activeSession = null;
    if (active) {
      this.bridgeEmitter?.('capture.audio_stopped', {
        session_id: active.sessionId,
        reason: 'Hidden capture window closed',
      });
    }
  }

  async releaseGeneration(pluginId: string, generation: number): Promise<void> {
    let changed = false;
    if (
      this.startingAttempt &&
      this.startingAttempt.lease.plugin_id === pluginId &&
      this.startingAttempt.lease.generation === generation
    ) {
      this.startingAttempt = null;
      changed = true;
    }
    if (
      this.activeSession &&
      this.activeSession.lease.plugin_id === pluginId &&
      this.activeSession.lease.generation === generation
    ) {
      const stoppedId = this.activeSession.sessionId;
      this.activeSession = null;
      this.sendStopToWindow(stoppedId);
      changed = true;
    }
    if (changed) {
      await this.host.cleanupWindowIfIdle();
    }
  }

  async revokePlugin(pluginId: string): Promise<void> {
    let changed = false;
    if (this.startingAttempt?.lease.plugin_id === pluginId) {
      this.startingAttempt = null;
      changed = true;
    }
    if (this.activeSession && this.activeSession.lease.plugin_id === pluginId) {
      const stoppedId = this.activeSession.sessionId;
      this.activeSession = null;
      this.sendStopToWindow(stoppedId);
      changed = true;
    }
    if (changed) {
      await this.host.cleanupWindowIfIdle();
    }
  }

  stopAllForTeardown(): void {
    this.startingAttempt = null;
    const active = this.activeSession;
    this.activeSession = null;
    if (active) {
      this.sendStopToWindow(active.sessionId);
    }
  }

  private sendStopToWindow(sessionId: string): void {
    const win = this.host.getWindow();
    if (win && !win.isDestroyed()) {
      win.webContents.send('capture:audio-stop', { sessionId });
    }
  }
}

function computePcm16Rms(bytes: Uint8Array): number {
  const sampleCount = Math.floor(bytes.byteLength / 2);
  if (sampleCount === 0) return 0;
  const view = new DataView(bytes.buffer, bytes.byteOffset, sampleCount * 2);
  let sumSq = 0;
  for (let i = 0; i < sampleCount; i += 1) {
    const norm = view.getInt16(i * 2, true) / 32_768;
    sumSq += norm * norm;
  }
  return Math.min(1, Math.sqrt(sumSq / sampleCount));
}
