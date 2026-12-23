import type { SurfaceLeaseTag } from './surfaceBridge';
import {
  CAPTURE_MAX_PLAYBACK_QUEUE_MS,
  decodeStrictPcm16Base64,
  normalizeCapturePlaybackSampleRate,
  type AudioPlayParams,
  type AudioPlayResult,
  type AudioStopPlaybackResult,
  type CaptureWindowLike,
} from './captureWindowPolicy';

const DRAIN_FALLBACK_BUFFER_MS = 750;

interface StartingPlaybackAttempt {
  readonly epoch: number;
  readonly lease: SurfaceLeaseTag;
}

export interface AudioPlaybackHostCallbacks {
  readonly now: () => number;
  readonly isDisposed: () => boolean;
  readonly ensureWindow: () => Promise<CaptureWindowLike>;
  readonly getWindow: () => CaptureWindowLike | null;
  readonly cleanupWindowIfIdle: () => Promise<void>;
}

function sameLeaseOwner(a: SurfaceLeaseTag, b: SurfaceLeaseTag): boolean {
  return a.plugin_id === b.plugin_id && a.generation === b.generation;
}

/**
 * Orchestrates hidden mono PCM16 speaker playback (`capture.audio_play`,
 * `capture.audio_stop_playback`) inside Electron's isolated capture window with
 * strict lease-owner exclusivity, bounded queue cap, generation-scoped drain
 * verification, and deterministic teardown across barge-in, approval mute,
 * release/revoke, or disconnect.
 */
export class CaptureAudioPlaybackManager {
  private readonly host: AudioPlaybackHostCallbacks;
  private activeOwner: SurfaceLeaseTag | null = null;
  private startingAttempt: StartingPlaybackAttempt | null = null;
  private nextStartEpoch = 0;
  private generation = 0;
  private scheduledEndMs = 0;
  private drainFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  private bridgeEmitter: ((method: string, params: Record<string, unknown>) => void) | null = null;

  constructor(host: AudioPlaybackHostCallbacks) {
    this.host = host;
  }

  setBridgeEmitter(
    emitter: ((method: string, params: Record<string, unknown>) => void) | null,
  ): void {
    this.bridgeEmitter = emitter;
  }

  isActive(): boolean {
    return this.activeOwner !== null || this.startingAttempt !== null;
  }

  isPlaying(): boolean {
    return this.activeOwner !== null;
  }

  async play(params: AudioPlayParams, lease: SurfaceLeaseTag): Promise<AudioPlayResult> {
    if (this.host.isDisposed()) {
      throw new Error('Capture window controller has been disposed');
    }
    if (
      params.channels !== undefined &&
      params.channels !== null &&
      params.channels !== 1
    ) {
      throw new Error('Only mono (channels=1) PCM16 audio playback is supported');
    }

    const sampleRateHz = normalizeCapturePlaybackSampleRate(params.sample_rate_hz);
    const pcmBytes = decodeStrictPcm16Base64(params.pcm_base64);

    if (this.activeOwner && !sameLeaseOwner(this.activeOwner, lease)) {
      throw new Error('Desktop audio playback is owned by a different plugin or generation');
    }
    if (this.startingAttempt && !sameLeaseOwner(this.startingAttempt.lease, lease)) {
      throw new Error(
        'Desktop audio playback startup is owned by a different plugin or generation',
      );
    }

    const currentMs = this.host.now();
    const queuedMs = Math.max(0, this.scheduledEndMs - currentMs);
    const durationMs = Math.max(1, Math.ceil(((pcmBytes.byteLength / 2) / sampleRateHz) * 1000));
    if (queuedMs >= CAPTURE_MAX_PLAYBACK_QUEUE_MS) {
      return {
        ok: true,
        accepted: false,
        dropped: 'queue_full',
        sample_rate_hz: sampleRateHz,
        channels: 1,
        byte_length: pcmBytes.byteLength,
        duration_ms: durationMs,
        queued_ms: queuedMs,
      };
    }

    let win = this.host.getWindow();
    if (!win) {
      const attempt: StartingPlaybackAttempt = {
        epoch: ++this.nextStartEpoch,
        lease,
      };
      this.startingAttempt = attempt;
      try {
        win = await this.host.ensureWindow();
        if (this.host.isDisposed() || this.startingAttempt !== attempt) {
          if (this.startingAttempt === attempt) {
            this.startingAttempt = null;
          }
          await this.host.cleanupWindowIfIdle();
          throw new Error('Audio playback start cancelled by lifecycle teardown');
        }
        this.startingAttempt = null;
      } catch (err) {
        if (this.startingAttempt === attempt) {
          this.startingAttempt = null;
        }
        await this.host.cleanupWindowIfIdle();
        throw err;
      } finally {
        if (this.startingAttempt === attempt) {
          this.startingAttempt = null;
        }
      }
    }

    if (this.host.isDisposed() || win.isDestroyed()) {
      await this.host.cleanupWindowIfIdle();
      throw new Error('Hidden capture window closed before playback could start');
    }
    if (this.activeOwner && !sameLeaseOwner(this.activeOwner, lease)) {
      throw new Error('Desktop audio playback is owned by a different plugin or generation');
    }

    const postAwaitNow = this.host.now();
    const effectiveQueuedMs = Math.max(0, this.scheduledEndMs - postAwaitNow);
    if (effectiveQueuedMs >= CAPTURE_MAX_PLAYBACK_QUEUE_MS) {
      return {
        ok: true,
        accepted: false,
        dropped: 'queue_full',
        sample_rate_hz: sampleRateHz,
        channels: 1,
        byte_length: pcmBytes.byteLength,
        duration_ms: durationMs,
        queued_ms: effectiveQueuedMs,
      };
    }

    if (!this.activeOwner) {
      this.generation += 1;
      this.activeOwner = lease;
    }
    const gen = this.generation;
    this.scheduledEndMs = Math.max(postAwaitNow, this.scheduledEndMs) + durationMs;
    const nextQueuedMs = Math.max(0, this.scheduledEndMs - postAwaitNow);
    this.armDrainFallbackTimer(gen, nextQueuedMs + DRAIN_FALLBACK_BUFFER_MS);

    win.webContents.send('capture:audio-play', {
      generation: gen,
      sampleRateHz,
      channels: 1,
      pcm16: pcmBytes,
    });

    return {
      ok: true,
      accepted: true,
      sample_rate_hz: sampleRateHz,
      channels: 1,
      byte_length: pcmBytes.byteLength,
      duration_ms: durationMs,
      queued_ms: nextQueuedMs,
    };
  }

  async stopPlayback(lease: SurfaceLeaseTag): Promise<AudioStopPlaybackResult> {
    if (this.startingAttempt && !sameLeaseOwner(this.startingAttempt.lease, lease)) {
      throw new Error(
        'Desktop audio playback startup is owned by a different plugin or generation',
      );
    }
    if (this.activeOwner && !sameLeaseOwner(this.activeOwner, lease)) {
      throw new Error('Desktop audio playback is owned by a different plugin or generation');
    }

    const hadActivity = this.activeOwner !== null || this.startingAttempt !== null;
    this.clearStateAndAdvanceGeneration();
    this.sendStopToWindow(this.generation);
    await this.host.cleanupWindowIfIdle();
    return { ok: true, stopped: hadActivity };
  }

  handlePlaybackDrainedIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { generation?: unknown };
    if (typeof msg.generation !== 'number' || msg.generation !== this.generation) {
      return;
    }
    if (!this.activeOwner) return;
    const drainedGen = this.generation;
    this.clearDrainTimer();
    this.activeOwner = null;
    this.scheduledEndMs = 0;
    this.bridgeEmitter?.('capture.audio_playback_drained', { generation: drainedGen });
    void this.host.cleanupWindowIfIdle();
  }

  handlePlaybackErrorIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { generation?: unknown };
    if (typeof msg.generation === 'number' && msg.generation !== this.generation) {
      return;
    }
    if (!this.activeOwner) return;
    const failedGen = this.generation;
    this.clearDrainTimer();
    this.activeOwner = null;
    this.scheduledEndMs = 0;
    this.bridgeEmitter?.('capture.audio_playback_drained', { generation: failedGen });
    void this.host.cleanupWindowIfIdle();
  }

  onWindowClosed(): void {
    const hadActive = this.activeOwner !== null;
    const gen = this.generation;
    this.clearStateAndAdvanceGeneration();
    if (hadActive) {
      this.bridgeEmitter?.('capture.audio_playback_drained', { generation: gen });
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
      this.activeOwner &&
      this.activeOwner.plugin_id === pluginId &&
      this.activeOwner.generation === generation
    ) {
      this.clearStateAndAdvanceGeneration();
      this.sendStopToWindow(this.generation);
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
    if (this.activeOwner?.plugin_id === pluginId) {
      this.clearStateAndAdvanceGeneration();
      this.sendStopToWindow(this.generation);
      changed = true;
    }
    if (changed) {
      await this.host.cleanupWindowIfIdle();
    }
  }

  stopAllForTeardown(): void {
    const hadActive = this.activeOwner !== null || this.startingAttempt !== null;
    this.clearStateAndAdvanceGeneration();
    if (hadActive) {
      this.sendStopToWindow(this.generation);
    }
  }

  private clearDrainTimer(): void {
    if (this.drainFallbackTimer !== null) {
      clearTimeout(this.drainFallbackTimer);
      this.drainFallbackTimer = null;
    }
  }

  private armDrainFallbackTimer(expectedGeneration: number, delayMs: number): void {
    this.clearDrainTimer();
    const clampedDelay = Math.max(50, Math.min(CAPTURE_MAX_PLAYBACK_QUEUE_MS + 2_000, delayMs));
    this.drainFallbackTimer = setTimeout(() => {
      this.drainFallbackTimer = null;
      if (this.generation !== expectedGeneration || !this.activeOwner) {
        return;
      }
      if (this.host.now() < this.scheduledEndMs) {
        return;
      }
      this.activeOwner = null;
      this.scheduledEndMs = 0;
      this.bridgeEmitter?.('capture.audio_playback_drained', { generation: expectedGeneration });
      void this.host.cleanupWindowIfIdle();
    }, clampedDelay);
    this.drainFallbackTimer.unref?.();
  }

  private clearStateAndAdvanceGeneration(): void {
    this.clearDrainTimer();
    this.startingAttempt = null;
    this.activeOwner = null;
    this.scheduledEndMs = 0;
    this.generation += 1;
  }

  private sendStopToWindow(generation: number): void {
    const win = this.host.getWindow();
    if (win && !win.isDestroyed()) {
      win.webContents.send('capture:audio-stop-playback', { generation });
    }
  }
}
