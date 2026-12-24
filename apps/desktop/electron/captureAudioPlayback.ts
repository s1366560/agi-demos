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

export interface AudioPlaybackHostCallbacks {
  readonly now: () => number;
  readonly isDisposed: () => boolean;
  readonly ensureWindow: () => Promise<CaptureWindowLike>;
  readonly getReadyWindow: () => CaptureWindowLike | null;
  readonly getWindow: () => CaptureWindowLike | null;
  readonly cleanupWindowIfIdle: () => Promise<void>;
}

function sameLeaseOwner(a: SurfaceLeaseTag, b: SurfaceLeaseTag): boolean {
  return a.plugin_id === b.plugin_id && a.generation === b.generation;
}

/**
 * Orchestrates hidden mono PCM16 speaker playback (`capture.audio_play`,
 * `capture.audio_stop_playback`) inside Electron's isolated capture window with
 * strict lease-owner exclusivity, FIFO startup serialization, bounded queue cap,
 * generation-scoped drain notifications, and deterministic teardown across
 * barge-in, approval mute, release/revoke, or disconnect.
 */
export class CaptureAudioPlaybackManager {
  private readonly host: AudioPlaybackHostCallbacks;
  private activeOwner: SurfaceLeaseTag | null = null;
  private readonly pendingStarts = new Set<{
    readonly epoch: number;
    readonly lease: SurfaceLeaseTag;
  }>();
  private startEpoch = 0;
  private startupTail: Promise<void> = Promise.resolve();
  private generation = 0;
  private chunkSeq = 0;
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
    return this.activeOwner !== null || this.pendingStarts.size > 0;
  }

  isPlaying(): boolean {
    return this.activeOwner !== null;
  }

  private getPendingStartOwner(): SurfaceLeaseTag | null {
    const first = this.pendingStarts.values().next().value;
    return first ? first.lease : null;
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
    const pendingOwner = this.getPendingStartOwner();
    if (pendingOwner && !sameLeaseOwner(pendingOwner, lease)) {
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

    // Serialize through startupTail whenever the capture window is not yet ready
    // OR an earlier same-owner play() is still awaiting window readiness, preserving
    // strict FIFO chunk order and preventing IPC dispatch to an unloaded window.
    let win = this.pendingStarts.size === 0 ? this.host.getReadyWindow() : null;
    if (!win) {
      const myEpoch = this.startEpoch;
      const startToken = { epoch: myEpoch, lease };
      this.pendingStarts.add(startToken);

      const prevTail = this.startupTail;
      let releaseTurn!: () => void;
      const myTurnDone = new Promise<void>((resolve) => {
        releaseTurn = resolve;
      });
      this.startupTail = prevTail.then(() => myTurnDone);

      let released = false;
      const releaseToken = (): void => {
        if (!released) {
          released = true;
          this.pendingStarts.delete(startToken);
          releaseTurn();
        }
      };

      try {
        await prevTail;
        if (this.host.isDisposed() || this.startEpoch !== myEpoch) {
          throw new Error('Audio playback start cancelled by lifecycle teardown');
        }
        win = this.host.getReadyWindow();
        if (!win) {
          win = await this.host.ensureWindow();
        }
        if (this.host.isDisposed() || this.startEpoch !== myEpoch) {
          throw new Error('Audio playback start cancelled by lifecycle teardown');
        }
        return this.dispatchPlayToReadyWindow(win, lease, sampleRateHz, pcmBytes, durationMs);
      } catch (err) {
        releaseToken();
        await this.host.cleanupWindowIfIdle();
        throw err;
      } finally {
        releaseToken();
      }
    }

    return this.dispatchPlayToReadyWindow(win, lease, sampleRateHz, pcmBytes, durationMs);
  }

  private dispatchPlayToReadyWindow(
    win: CaptureWindowLike,
    lease: SurfaceLeaseTag,
    sampleRateHz: number,
    pcmBytes: Uint8Array,
    durationMs: number,
  ): AudioPlayResult {
    if (this.host.isDisposed() || win.isDestroyed()) {
      void this.host.cleanupWindowIfIdle();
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

    const prevOwner = this.activeOwner;
    const prevGen = this.generation;
    const prevChunkSeq = this.chunkSeq;
    const prevScheduledEndMs = this.scheduledEndMs;
    if (!this.activeOwner) {
      this.generation += 1;
      this.chunkSeq = 0;
      this.activeOwner = lease;
    }
    const gen = this.generation;
    this.chunkSeq += 1;
    const seq = this.chunkSeq;
    this.scheduledEndMs = Math.max(postAwaitNow, this.scheduledEndMs) + durationMs;
    const nextQueuedMs = Math.max(0, this.scheduledEndMs - postAwaitNow);

    try {
      win.webContents.send('capture:audio-play', {
        generation: gen,
        chunkSeq: seq,
        sampleRateHz,
        channels: 1,
        pcm16: pcmBytes,
      });
    } catch (err) {
      this.activeOwner = prevOwner;
      this.generation = prevGen;
      this.chunkSeq = prevChunkSeq;
      this.scheduledEndMs = prevScheduledEndMs;
      if (!prevOwner) {
        this.clearDrainTimer();
        void this.host.cleanupWindowIfIdle();
      }
      throw err;
    }

    this.armDrainFallbackTimer(gen, nextQueuedMs + DRAIN_FALLBACK_BUFFER_MS);
    return {
      ok: true,
      accepted: true,
      generation: gen,
      sample_rate_hz: sampleRateHz,
      channels: 1,
      byte_length: pcmBytes.byteLength,
      duration_ms: durationMs,
      queued_ms: nextQueuedMs,
    };
  }

  async stopPlayback(lease: SurfaceLeaseTag): Promise<AudioStopPlaybackResult> {
    const pendingOwner = this.getPendingStartOwner();
    if (pendingOwner && !sameLeaseOwner(pendingOwner, lease)) {
      throw new Error(
        'Desktop audio playback startup is owned by a different plugin or generation',
      );
    }
    if (this.activeOwner && !sameLeaseOwner(this.activeOwner, lease)) {
      throw new Error('Desktop audio playback is owned by a different plugin or generation');
    }

    const hadActivity = this.activeOwner !== null || this.pendingStarts.size > 0;
    this.clearStateAndAdvanceGeneration();
    this.sendStopToWindow(this.generation);
    await this.host.cleanupWindowIfIdle();
    return { ok: true, stopped: hadActivity };
  }

  handlePlaybackDrainedIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { generation?: unknown; lastChunkSeq?: unknown };
    if (
      typeof msg.generation !== 'number' ||
      msg.generation !== this.generation ||
      typeof msg.lastChunkSeq !== 'number' ||
      msg.lastChunkSeq !== this.chunkSeq
    ) {
      return;
    }
    const owner = this.activeOwner;
    if (!owner) return;
    const drainedGen = this.generation;
    this.clearDrainTimer();
    this.activeOwner = null;
    this.chunkSeq = 0;
    this.scheduledEndMs = 0;
    this.emitDrained(drainedGen, owner);
    void this.host.cleanupWindowIfIdle();
  }

  handlePlaybackErrorIpc(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { generation?: unknown };
    if (typeof msg.generation !== 'number' || msg.generation !== this.generation) {
      return;
    }
    const owner = this.activeOwner;
    if (!owner) return;
    const failedGen = this.generation;
    this.clearDrainTimer();
    this.activeOwner = null;
    this.chunkSeq = 0;
    this.scheduledEndMs = 0;
    this.generation += 1;
    this.sendStopToWindow(this.generation);
    this.emitDrained(failedGen, owner);
    void this.host.cleanupWindowIfIdle();
  }

  onWindowClosed(): void {
    const owner = this.activeOwner;
    const gen = this.generation;
    this.clearStateAndAdvanceGeneration();
    if (owner) {
      this.emitDrained(gen, owner);
    }
  }

  async releaseGeneration(pluginId: string, generation: number): Promise<void> {
    let changed = false;
    let cancelledPending = false;
    for (const token of [...this.pendingStarts]) {
      if (token.lease.plugin_id === pluginId && token.lease.generation === generation) {
        this.pendingStarts.delete(token);
        cancelledPending = true;
      }
    }
    if (cancelledPending) {
      this.startEpoch += 1;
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
    let cancelledPending = false;
    for (const token of [...this.pendingStarts]) {
      if (token.lease.plugin_id === pluginId) {
        this.pendingStarts.delete(token);
        cancelledPending = true;
      }
    }
    if (cancelledPending) {
      this.startEpoch += 1;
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
    const hadActive = this.activeOwner !== null || this.pendingStarts.size > 0;
    this.clearStateAndAdvanceGeneration();
    if (hadActive) {
      this.sendStopToWindow(this.generation);
    }
  }

  private emitDrained(gen: number, owner: SurfaceLeaseTag): void {
    this.bridgeEmitter?.('capture.audio_playback_drained', {
      generation: gen,
      plugin_id: owner.plugin_id,
      lease_generation: owner.generation,
    });
  }

  private clearDrainTimer(): void {
    if (this.drainFallbackTimer !== null) {
      clearTimeout(this.drainFallbackTimer);
      this.drainFallbackTimer = null;
    }
  }

  private armDrainFallbackTimer(expectedGeneration: number, delayMs: number): void {
    this.clearDrainTimer();
    const clampedDelay = Math.max(50, Math.min(30_000, Math.ceil(delayMs)));
    this.drainFallbackTimer = setTimeout(() => {
      this.drainFallbackTimer = null;
      const owner = this.activeOwner;
      if (this.generation !== expectedGeneration || !owner) {
        return;
      }
      const remainingMs = this.scheduledEndMs - this.host.now();
      if (remainingMs > 0) {
        this.armDrainFallbackTimer(expectedGeneration, remainingMs + DRAIN_FALLBACK_BUFFER_MS);
        return;
      }
      this.activeOwner = null;
      this.chunkSeq = 0;
      this.scheduledEndMs = 0;
      this.generation += 1;
      this.sendStopToWindow(this.generation);
      this.emitDrained(expectedGeneration, owner);
      void this.host.cleanupWindowIfIdle();
    }, clampedDelay);
    this.drainFallbackTimer.unref?.();
  }

  private clearStateAndAdvanceGeneration(): void {
    this.clearDrainTimer();
    this.startEpoch += 1;
    this.pendingStarts.clear();
    this.activeOwner = null;
    this.chunkSeq = 0;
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
