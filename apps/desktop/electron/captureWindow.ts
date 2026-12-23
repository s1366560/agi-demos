import { randomUUID } from 'node:crypto';
import path from 'node:path';
import type { IpcSenderEventLike } from './securityGuards';
import type { SurfaceLeaseTag } from './surfaceBridge';
import { CaptureAudioPlaybackManager } from './captureAudioPlayback';
import { CaptureAudioStreamManager } from './captureAudioStream';
import {
  attachCaptureWindowToBridge,
  createElectronCaptureWindowController as createElectronCaptureWindowControllerImpl,
} from './captureWindowFactory';
import { createHardenedCaptureSessionAndWindow } from './captureWindowSession';
import {
  CAPTURE_ALLOWED_MIME_TYPE, CAPTURE_MAX_DURATION_MS, CAPTURE_MAX_ENCODED_BYTES, CAPTURE_WINDOW_URL,
  clampCaptureDurationMs, clampCaptureFps, RECORDING_ID_RE,
  type AudioPlayParams, type AudioPlayResult, type AudioStartParams, type AudioStartResult,
  type AudioStopParams, type AudioStopPlaybackResult, type AudioStopResult,
  type CaptureAudioFrameListener, type CaptureBridgeEmitter, type CaptureSessionLike,
  type CaptureWindowControllerDeps, type CaptureWindowLike,
  type RecordStartParams, type RecordStartResult, type RecordStopResult,
} from './captureWindowPolicy';

export * from './captureWindowPolicy';
export { attachCaptureWindowToBridge };

const DEFAULT_STOP_FLUSH_TIMEOUT_MS = 5_000;
const DEFAULT_SAFETY_GRACE_MS = 1_500;
const COMPLETED_RECORDING_TTL_MS = 60_000;
const MAX_COMPLETED_RECORDINGS = 4;
const MAX_FAILED_RECORDINGS = 8;

interface ActiveRecordingState {
  readonly recordingId: string;
  readonly lease: SurfaceLeaseTag;
  readonly displayId: string | null;
  readonly windowId: string | null;
  readonly maxDurationMs: number;
  readonly startedAtMs: number;
  readonly chunks: Buffer[];
  totalBytes: number;
  settled: boolean;
  safetyTimer: ReturnType<typeof setTimeout> | null;
  hardStopTimer: ReturnType<typeof setTimeout> | null;
  readonly donePromise: Promise<RecordStopResult>;
  readonly resolveDone: (result: RecordStopResult) => void;
  readonly rejectDone: (err: Error) => void;
}

interface CompletedRecordingEntry {
  readonly lease: SurfaceLeaseTag;
  readonly result: RecordStopResult;
  readonly expiresAtMs: number;
}

interface FailedRecordingEntry {
  readonly lease: SurfaceLeaseTag;
  readonly error: Error;
  readonly expiresAtMs: number;
}

interface ManagedCaptureWindow {
  readonly partition: string;
  readonly session: CaptureSessionLike;
  readonly win: CaptureWindowLike;
  readonly readyPromise: Promise<void>;
  cleanedUp: boolean;
  cleanupPromise: Promise<void> | null;
}

export class CaptureWindowController {
  private readonly deps: CaptureWindowControllerDeps;
  private readonly preloadPath: string;
  private readonly now: () => number;
  private readonly nextUuid: () => string;
  private readonly stopFlushTimeoutMs: number;
  private readonly safetyGraceMs: number;
  private managed: ManagedCaptureWindow | null = null;
  private activeRecording: ActiveRecordingState | null = null;
  private startingLease: SurfaceLeaseTag | null = null;
  private startCancelled = false;
  private lifecycleEpoch = 0;
  private readonly completedRecordings = new Map<string, CompletedRecordingEntry>();
  private readonly failedRecordings = new Map<string, FailedRecordingEntry>();
  private readonly pendingCleanups = new Set<Promise<void>>();
  private readonly audioManager: CaptureAudioStreamManager;
  private readonly playbackManager: CaptureAudioPlaybackManager;
  private disposed = false;

  private readonly onChunkIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handleChunkIpc(event, payload);
  };

  private readonly onEndedIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handleEndedIpc(event, payload);
  };

  private readonly onErrorIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    this.handleErrorIpc(event, payload);
  };

  private readonly onAudioFrameIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    if (this.isTrustedCaptureSender(event)) {
      this.audioManager.handleAudioFrameIpc(payload);
    }
  };

  private readonly onAudioErrorIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    if (this.isTrustedCaptureSender(event)) {
      this.audioManager.handleAudioErrorIpc(payload);
    }
  };

  private readonly onPlaybackDrainedIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    if (this.isTrustedCaptureSender(event)) {
      this.playbackManager.handlePlaybackDrainedIpc(payload);
    }
  };

  private readonly onPlaybackErrorIpc = (event: IpcSenderEventLike, payload: unknown): void => {
    if (this.isTrustedCaptureSender(event)) {
      this.playbackManager.handlePlaybackErrorIpc(payload);
    }
  };

  constructor(deps: CaptureWindowControllerDeps) {
    this.deps = deps;
    this.preloadPath = deps.preloadPath ?? path.join(__dirname, 'capturePreload.js');
    this.now = deps.now ?? (() => Date.now());
    this.nextUuid = deps.randomUUID ?? (() => randomUUID());
    this.stopFlushTimeoutMs = deps.stopFlushTimeoutMs ?? DEFAULT_STOP_FLUSH_TIMEOUT_MS;
    this.safetyGraceMs = deps.safetyGraceMs ?? DEFAULT_SAFETY_GRACE_MS;

    const getLiveWindow = (): CaptureWindowLike | null =>
      this.managed && !this.managed.cleanedUp && !this.managed.win.isDestroyed()
        ? this.managed.win
        : null;
    const cleanupIfIdle = async (): Promise<void> => {
      if (
        this.managed &&
        !this.activeRecording &&
        !this.startingLease &&
        !this.audioManager.isActive() &&
        !this.playbackManager.isActive()
      ) {
        await this.cleanupWindow(this.managed);
      }
    };

    this.audioManager = new CaptureAudioStreamManager({
      now: this.now,
      nextUuid: this.nextUuid,
      isDisposed: () => this.disposed,
      ensureWindow: async () => (await this.ensureCaptureWindow()).win,
      getWindow: getLiveWindow,
      cleanupWindowIfIdle: cleanupIfIdle,
    });

    this.playbackManager = new CaptureAudioPlaybackManager({
      now: this.now,
      isDisposed: () => this.disposed,
      ensureWindow: async () => (await this.ensureCaptureWindow()).win,
      getWindow: getLiveWindow,
      cleanupWindowIfIdle: cleanupIfIdle,
    });

    this.deps.ipcMain.on('capture:record-chunk', this.onChunkIpc);
    this.deps.ipcMain.on('capture:record-ended', this.onEndedIpc);
    this.deps.ipcMain.on('capture:record-error', this.onErrorIpc);
    this.deps.ipcMain.on('capture:audio-frame', this.onAudioFrameIpc);
    this.deps.ipcMain.on('capture:audio-error', this.onAudioErrorIpc);
    this.deps.ipcMain.on('capture:audio-playback-drained', this.onPlaybackDrainedIpc);
    this.deps.ipcMain.on('capture:audio-playback-error', this.onPlaybackErrorIpc);
  }

  isRecording(): boolean {
    return this.activeRecording !== null;
  }

  isAudioStreaming(): boolean {
    return this.audioManager.hasActiveSession();
  }

  isAudioPlaying(): boolean {
    return this.playbackManager.isPlaying();
  }

  setAudioFrameListener(listener: CaptureAudioFrameListener | null): void {
    this.audioManager.setFrameListener(listener);
  }

  setBridgeEmitter(emitter: CaptureBridgeEmitter | null): void {
    this.audioManager.setBridgeEmitter(emitter);
    this.playbackManager.setBridgeEmitter(emitter);
  }

  startAudioStream(params: AudioStartParams, lease: SurfaceLeaseTag): Promise<AudioStartResult> {
    return this.audioManager.start(params, lease);
  }

  stopAudioStream(params: AudioStopParams, lease: SurfaceLeaseTag): Promise<AudioStopResult> {
    return this.audioManager.stop(params, lease);
  }

  playAudioPcm(params: AudioPlayParams, lease: SurfaceLeaseTag): Promise<AudioPlayResult> {
    return this.playbackManager.play(params, lease);
  }

  stopAudioPlayback(lease: SurfaceLeaseTag): Promise<AudioStopPlaybackResult> {
    return this.playbackManager.stopPlayback(lease);
  }

  private isTrustedCaptureSender(event: IpcSenderEventLike): boolean {
    const entry = this.managed;
    if (!entry || entry.cleanedUp || entry.win.isDestroyed()) return false;
    const wc = entry.win.webContents;
    if (wc.isDestroyed()) return false;
    return (
      event.sender.id === wc.id &&
      event.senderFrame !== null &&
      wc.mainFrame !== null &&
      event.senderFrame === wc.mainFrame
    );
  }

  private pruneExpiredResults(): void {
    const currentMs = this.now();
    for (const [id, entry] of this.completedRecordings.entries()) {
      if (entry.expiresAtMs <= currentMs) this.completedRecordings.delete(id);
    }
    for (const [id, entry] of this.failedRecordings.entries()) {
      if (entry.expiresAtMs <= currentMs) this.failedRecordings.delete(id);
    }
  }

  private async ensureCaptureWindow(): Promise<ManagedCaptureWindow> {
    while (this.managed && !this.managed.cleanedUp && !this.managed.win.isDestroyed()) {
      const existing = this.managed;
      await existing.readyPromise;
      if (this.disposed) {
        throw new Error('Capture window controller has been disposed');
      }
      if (this.managed === existing && !existing.cleanedUp && !existing.win.isDestroyed()) {
        return existing;
      }
    }

    const { partition, session: isolatedSession, win } = createHardenedCaptureSessionAndWindow(
      this.deps,
      {
        partitionSuffix: this.nextUuid(),
        preloadPath: this.preloadPath,
        isRecordingActive: () => this.activeRecording !== null || this.startingLease !== null,
        isAudioStreamActive: () => this.audioManager.isActive(),
      },
    );

    const readyPromise = win.loadURL(CAPTURE_WINDOW_URL);
    const entry: ManagedCaptureWindow = {
      partition,
      session: isolatedSession,
      win,
      readyPromise,
      cleanedUp: false,
      cleanupPromise: null,
    };
    win.once('closed', () => {
      this.abortActiveRecording('Hidden capture window closed unexpectedly', true);
      this.audioManager.onWindowClosed();
      this.playbackManager.onWindowClosed();
      void this.cleanupWindow(entry);
    });
    this.managed = entry;

    try {
      await readyPromise;
    } catch (err) {
      await this.cleanupWindow(entry);
      throw err;
    }
    if (entry.cleanedUp || win.isDestroyed()) {
      await this.cleanupWindow(entry);
      throw new Error('Hidden capture window closed before initialization finished');
    }
    return entry;
  }

  private assertStartStillValid(startEpoch: number): void {
    if (this.disposed || this.startCancelled || this.lifecycleEpoch !== startEpoch) {
      throw new Error('Desktop recording cancelled by lifecycle teardown');
    }
  }

  async startRecording(
    params: RecordStartParams,
    lease: SurfaceLeaseTag,
  ): Promise<RecordStartResult> {
    this.pruneExpiredResults();
    if (this.disposed) {
      throw new Error('Capture window controller has been disposed');
    }
    if (this.activeRecording || this.startingLease) {
      throw new Error('A desktop screen recording is already active');
    }
    const startEpoch = this.lifecycleEpoch;
    this.startingLease = lease;
    this.startCancelled = false;
    try {
      return await this.startRecordingLocked(params, lease, startEpoch);
    } catch (err) {
      if (
        (this.disposed || this.startCancelled || this.lifecycleEpoch !== startEpoch) &&
        this.managed &&
        !this.audioManager.isActive()
      ) {
        await this.cleanupWindow(this.managed);
      }
      throw err;
    } finally {
      this.startingLease = null;
      this.startCancelled = false;
    }
  }

  private async startRecordingLocked(
    params: RecordStartParams,
    lease: SurfaceLeaseTag,
    startEpoch: number,
  ): Promise<RecordStartResult> {
    const requestedId =
      typeof params.recording_id === 'string' ? params.recording_id.trim() : '';
    const recordingId = requestedId
      ? (() => {
          if (!RECORDING_ID_RE.test(requestedId)) {
            throw new Error('Invalid recording_id format');
          }
          return requestedId;
        })()
      : `rec-${this.nextUuid().replace(/-/g, '').slice(0, 16)}`;

    const maxDurationMs = clampCaptureDurationMs(params.max_duration_ms, params.duration_seconds);
    const fps = clampCaptureFps(params.fps);
    const requestedWindowId =
      typeof params.window_id === 'string' && params.window_id.trim().length > 0
        ? params.window_id.trim()
        : null;
    const requestedDisplayId =
      typeof params.display_id === 'string' && params.display_id.trim().length > 0
        ? params.display_id.trim()
        : null;

    const sources = await this.deps.getDesktopSources({
      types: [requestedWindowId ? 'window' : 'screen'],
      thumbnailSize: { width: 0, height: 0 },
    });
    this.assertStartStillValid(startEpoch);

    const target = requestedWindowId
      ? sources.find((s) => s.id === requestedWindowId)
      : requestedDisplayId
        ? sources.find((s) => s.display_id === requestedDisplayId || s.id === requestedDisplayId)
        : sources[0];
    if (!target) {
      throw new Error('Requested capture source not found');
    }

    const entry = await this.ensureCaptureWindow();
    this.assertStartStillValid(startEpoch);
    const startedAtMs = this.now();

    let resolveDone!: (res: RecordStopResult) => void;
    let rejectDone!: (err: Error) => void;
    const donePromise = new Promise<RecordStopResult>((resolve, reject) => {
      resolveDone = resolve;
      rejectDone = reject;
    });
    donePromise.catch(() => undefined);

    const rec: ActiveRecordingState = {
      recordingId,
      lease,
      displayId: target.display_id || requestedDisplayId,
      windowId: requestedWindowId,
      maxDurationMs,
      startedAtMs,
      chunks: [],
      totalBytes: 0,
      settled: false,
      safetyTimer: null,
      hardStopTimer: null,
      donePromise,
      resolveDone,
      rejectDone,
    };

    const safetyTimer = setTimeout(() => {
      if (this.activeRecording !== rec || rec.settled) return;
      if (!entry.win.isDestroyed()) {
        entry.win.webContents.send('capture:record-stop', { recordingId });
      }
      const hardTimer = setTimeout(() => {
        if (this.activeRecording !== rec || rec.settled) return;
        this.abortActiveRecording(
          'Timed out waiting for capture window to auto-stop WebM recording',
          true,
        );
        if (this.managed) {
          void this.cleanupWindow(this.managed);
        }
      }, this.stopFlushTimeoutMs);
      if (typeof hardTimer.unref === 'function') hardTimer.unref();
      rec.hardStopTimer = hardTimer;
    }, maxDurationMs + this.safetyGraceMs);
    if (typeof safetyTimer.unref === 'function') safetyTimer.unref();
    rec.safetyTimer = safetyTimer;
    this.activeRecording = rec;

    entry.win.webContents.send('capture:record-start', {
      recordingId,
      sourceId: target.id,
      fps,
      maxDurationMs,
      maxBytes: CAPTURE_MAX_ENCODED_BYTES,
      mimeType: CAPTURE_ALLOWED_MIME_TYPE,
      audio: false,
    });

    return {
      ok: true,
      recording_id: recordingId,
      status: 'recording',
      mime_type: CAPTURE_ALLOWED_MIME_TYPE,
      max_duration_ms: maxDurationMs,
      duration_seconds: Math.max(1, Math.min(15, Math.round(maxDurationMs / 1000))),
      fps,
      source_id: target.id,
      display_id: rec.displayId,
      window_id: rec.windowId,
      started_at_ms: startedAtMs,
    };
  }

  async stopRecording(
    params: { recording_id?: unknown },
    lease: SurfaceLeaseTag,
  ): Promise<RecordStopResult> {
    this.pruneExpiredResults();
    const requestedId =
      typeof params.recording_id === 'string' && params.recording_id.trim().length > 0
        ? params.recording_id.trim()
        : this.activeRecording?.recordingId ?? '';
    if (!requestedId) {
      throw new Error('No active desktop recording to stop');
    }

    const failed = this.failedRecordings.get(requestedId);
    if (failed) {
      this.assertLeaseOwner(failed.lease, lease);
      this.failedRecordings.delete(requestedId);
      throw failed.error;
    }

    const completed = this.completedRecordings.get(requestedId);
    if (completed) {
      this.assertLeaseOwner(completed.lease, lease);
      this.completedRecordings.delete(requestedId);
      return completed.result;
    }

    const rec = this.activeRecording;
    if (!rec || rec.recordingId !== requestedId) {
      throw new Error(`Desktop recording '${requestedId}' is not active`);
    }
    this.assertLeaseOwner(rec.lease, lease);

    const entry = this.managed;
    if (entry && !entry.cleanedUp && !entry.win.isDestroyed()) {
      entry.win.webContents.send('capture:record-stop', { recordingId: rec.recordingId });
    }

    let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
    let timedOut = false;
    try {
      const timeoutPromise = new Promise<never>((_resolve, reject) => {
        timeoutHandle = setTimeout(() => {
          timedOut = true;
          reject(new Error('Timed out waiting for capture window to flush WebM recording'));
        }, this.stopFlushTimeoutMs);
      });
      const result = await Promise.race([rec.donePromise, timeoutPromise]);
      this.completedRecordings.delete(requestedId);
      return result;
    } catch (err) {
      if (timedOut) {
        this.abortActiveRecording('Timed out waiting for capture window to flush WebM recording');
        if (this.managed) {
          await this.cleanupWindow(this.managed);
        }
      }
      throw err;
    } finally {
      if (timeoutHandle) clearTimeout(timeoutHandle);
    }
  }

  async releaseGeneration(pluginId: string, generation: number): Promise<void> {
    await this.audioManager.releaseGeneration(pluginId, generation);
    await this.playbackManager.releaseGeneration(pluginId, generation);
    for (const [id, entry] of this.completedRecordings.entries()) {
      if (entry.lease.plugin_id === pluginId && entry.lease.generation === generation) {
        this.completedRecordings.delete(id);
      }
    }
    for (const [id, entry] of this.failedRecordings.entries()) {
      if (entry.lease.plugin_id === pluginId && entry.lease.generation === generation) {
        this.failedRecordings.delete(id);
      }
    }
    let cancelledStart = false;
    if (
      this.startingLease?.plugin_id === pluginId &&
      this.startingLease.generation === generation
    ) {
      cancelledStart = true;
      this.startCancelled = true;
      this.lifecycleEpoch += 1;
    }
    const audioIdle = !this.audioManager.isActive() && !this.playbackManager.isActive();
    if (
      this.activeRecording &&
      this.activeRecording.lease.plugin_id === pluginId &&
      this.activeRecording.lease.generation === generation
    ) {
      this.abortActiveRecording('Plugin generation released during recording');
      if (this.managed && audioIdle) {
        await this.cleanupWindow(this.managed);
      }
    } else if (cancelledStart && this.managed && audioIdle) {
      await this.cleanupWindow(this.managed);
    }
    await Promise.allSettled([...this.pendingCleanups]);
  }

  async revokePlugin(pluginId: string): Promise<void> {
    await this.audioManager.revokePlugin(pluginId);
    await this.playbackManager.revokePlugin(pluginId);
    for (const [id, entry] of this.completedRecordings.entries()) {
      if (entry.lease.plugin_id === pluginId) this.completedRecordings.delete(id);
    }
    for (const [id, entry] of this.failedRecordings.entries()) {
      if (entry.lease.plugin_id === pluginId) this.failedRecordings.delete(id);
    }
    let cancelledStart = false;
    if (this.startingLease?.plugin_id === pluginId) {
      cancelledStart = true;
      this.startCancelled = true;
      this.lifecycleEpoch += 1;
    }
    const audioIdle = !this.audioManager.isActive() && !this.playbackManager.isActive();
    if (this.activeRecording && this.activeRecording.lease.plugin_id === pluginId) {
      this.abortActiveRecording('Plugin revoked during recording');
      if (this.managed && audioIdle) {
        await this.cleanupWindow(this.managed);
      }
    } else if (cancelledStart && this.managed && audioIdle) {
      await this.cleanupWindow(this.managed);
    }
    await Promise.allSettled([...this.pendingCleanups]);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.startCancelled = true;
    this.lifecycleEpoch += 1;
    this.audioManager.stopAllForTeardown();
    this.playbackManager.stopAllForTeardown();
    this.deps.ipcMain.removeListener('capture:record-chunk', this.onChunkIpc);
    this.deps.ipcMain.removeListener('capture:record-ended', this.onEndedIpc);
    this.deps.ipcMain.removeListener('capture:record-error', this.onErrorIpc);
    this.deps.ipcMain.removeListener('capture:audio-frame', this.onAudioFrameIpc);
    this.deps.ipcMain.removeListener('capture:audio-error', this.onAudioErrorIpc);
    this.deps.ipcMain.removeListener('capture:audio-playback-drained', this.onPlaybackDrainedIpc);
    this.deps.ipcMain.removeListener('capture:audio-playback-error', this.onPlaybackErrorIpc);
  }

  async destroy(): Promise<void> {
    this.startCancelled = true;
    this.lifecycleEpoch += 1;
    this.completedRecordings.clear();
    this.failedRecordings.clear();
    this.abortActiveRecording('Hidden capture window destroyed');
    this.audioManager.stopAllForTeardown();
    this.playbackManager.stopAllForTeardown();
    if (this.managed) {
      await this.cleanupWindow(this.managed);
    }
    await Promise.allSettled([...this.pendingCleanups]);
  }

  private assertLeaseOwner(owner: SurfaceLeaseTag, caller: SurfaceLeaseTag): void {
    if (owner.plugin_id !== caller.plugin_id) {
      throw new Error('Desktop recording is owned by a different plugin');
    }
    if (owner.generation !== caller.generation) {
      throw new Error('Desktop recording is owned by a different plugin generation');
    }
  }

  private clearActiveRecording(rec: ActiveRecordingState): void {
    if (rec.safetyTimer) {
      clearTimeout(rec.safetyTimer);
      rec.safetyTimer = null;
    }
    if (rec.hardStopTimer) {
      clearTimeout(rec.hardStopTimer);
      rec.hardStopTimer = null;
    }
    if (this.activeRecording === rec) {
      this.activeRecording = null;
    }
  }

  private recordFailure(rec: ActiveRecordingState, err: Error): void {
    if (this.failedRecordings.size >= MAX_FAILED_RECORDINGS) {
      const oldest = this.failedRecordings.keys().next().value;
      if (oldest) this.failedRecordings.delete(oldest);
    }
    this.failedRecordings.set(rec.recordingId, {
      lease: rec.lease,
      error: err,
      expiresAtMs: this.now() + COMPLETED_RECORDING_TTL_MS,
    });
  }

  private abortActiveRecording(message: string, preserveFailure = false): void {
    const rec = this.activeRecording;
    if (!rec) return;
    const err = new Error(message);
    if (preserveFailure) {
      this.recordFailure(rec, err);
    }
    rec.chunks.length = 0;
    if (!rec.settled) {
      rec.settled = true;
      rec.rejectDone(err);
    }
    this.clearActiveRecording(rec);
  }

  private handleChunkIpc(event: IpcSenderEventLike, raw: unknown): void {
    if (!this.isTrustedCaptureSender(event) || !raw || typeof raw !== 'object') return;
    const msg = raw as { recordingId?: unknown; chunk?: unknown };
    const rec = this.activeRecording;
    if (!rec || rec.settled || msg.recordingId !== rec.recordingId) return;

    let buf: Buffer;
    if (Buffer.isBuffer(msg.chunk)) {
      buf = msg.chunk;
    } else if (msg.chunk instanceof Uint8Array) {
      buf = Buffer.from(msg.chunk.buffer, msg.chunk.byteOffset, msg.chunk.byteLength);
    } else {
      return;
    }

    if (rec.totalBytes + buf.byteLength > CAPTURE_MAX_ENCODED_BYTES) {
      const recordingId = rec.recordingId;
      this.abortActiveRecording('Recording exceeded 32 MiB byte limit', true);
      if (this.managed && !this.managed.win.isDestroyed()) {
        this.managed.win.webContents.send('capture:record-stop', { recordingId });
      }
      return;
    }

    rec.chunks.push(Buffer.from(buf));
    rec.totalBytes += buf.byteLength;
  }

  private handleEndedIpc(event: IpcSenderEventLike, raw: unknown): void {
    if (!this.isTrustedCaptureSender(event) || !raw || typeof raw !== 'object') return;
    const msg = raw as { recordingId?: unknown; durationMs?: unknown };
    const rec = this.activeRecording;
    if (!rec || rec.settled || msg.recordingId !== rec.recordingId) return;

    rec.settled = true;
    this.clearActiveRecording(rec);

    const combined = Buffer.concat(rec.chunks);
    rec.chunks.length = 0;
    if (combined.byteLength === 0) {
      const err = new Error('Capture window produced an empty WebM recording');
      this.recordFailure(rec, err);
      rec.rejectDone(err);
      return;
    }
    if (combined.byteLength > CAPTURE_MAX_ENCODED_BYTES) {
      const err = new Error('Recording exceeded 32 MiB byte limit');
      this.recordFailure(rec, err);
      rec.rejectDone(err);
      return;
    }

    const durationMs =
      typeof msg.durationMs === 'number' && Number.isFinite(msg.durationMs) && msg.durationMs > 0
        ? Math.min(CAPTURE_MAX_DURATION_MS, Math.round(msg.durationMs))
        : Math.min(CAPTURE_MAX_DURATION_MS, Math.max(0, this.now() - rec.startedAtMs));

    const result: RecordStopResult = {
      ok: true,
      recording_id: rec.recordingId,
      mime_type: CAPTURE_ALLOWED_MIME_TYPE,
      duration_ms: durationMs,
      byte_length: combined.byteLength,
      data_base64: combined.toString('base64'),
      display_id: rec.displayId,
      window_id: rec.windowId,
    };

    if (this.completedRecordings.size >= MAX_COMPLETED_RECORDINGS) {
      const oldest = this.completedRecordings.keys().next().value;
      if (oldest) this.completedRecordings.delete(oldest);
    }
    this.completedRecordings.set(rec.recordingId, {
      lease: rec.lease,
      result,
      expiresAtMs: this.now() + COMPLETED_RECORDING_TTL_MS,
    });
    rec.resolveDone(result);
    this.deps.onRecordingCompleted?.({
      recording_id: rec.recordingId,
      plugin_id: rec.lease.plugin_id,
      duration_ms: durationMs,
      byte_length: combined.byteLength,
    });
  }

  private handleErrorIpc(event: IpcSenderEventLike, raw: unknown): void {
    if (!this.isTrustedCaptureSender(event) || !raw || typeof raw !== 'object') return;
    const msg = raw as { recordingId?: unknown; message?: unknown };
    const rec = this.activeRecording;
    if (!rec || rec.settled || msg.recordingId !== rec.recordingId) return;
    const message =
      typeof msg.message === 'string' && msg.message.trim().length > 0
        ? msg.message.trim()
        : 'Capture window recording failed';
    this.abortActiveRecording(message, true);
  }

  private cleanupWindow(entry: ManagedCaptureWindow): Promise<void> {
    if (entry.cleanupPromise) {
      return entry.cleanupPromise;
    }
    entry.cleanedUp = true;
    if (this.managed === entry) {
      this.managed = null;
    }

    // Assign cleanupPromise BEFORE synchronous win.destroy() so a re-entrant
    // 'closed' event shares this exact task instead of running partition clear twice.
    let finish!: () => void;
    const task = new Promise<void>((resolve) => {
      finish = resolve;
    });
    entry.cleanupPromise = task;
    this.pendingCleanups.add(task);

    if (!entry.win.isDestroyed()) {
      try {
        entry.win.destroy();
      } catch {
        // Ignore already-destroyed window errors
      }
    }

    const safeCall = (fn: () => Promise<void> | void | undefined): Promise<void> =>
      Promise.resolve().then(() => fn());
    void Promise.allSettled([
      safeCall(() => entry.session.protocol.unhandle?.('https')),
      safeCall(() => entry.session.closeAllConnections?.()),
      safeCall(() => entry.session.clearCache?.()),
      safeCall(() => entry.session.clearStorageData?.()),
      safeCall(() => entry.session.clearData?.()),
    ]).finally(() => {
      this.pendingCleanups.delete(task);
      finish();
    });

    return task;
  }
}

export function createElectronCaptureWindowController(
  electronMod: typeof import('electron'),
  opts?: {
    readonly onRecordingCompleted?: CaptureWindowControllerDeps['onRecordingCompleted'];
  },
): CaptureWindowController {
  return createElectronCaptureWindowControllerImpl(CaptureWindowController, electronMod, opts);
}
