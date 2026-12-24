import { ipcRenderer } from 'electron';

// Hidden capture window preload: isolated IPC-only worker with zero main-world globals.
// Strictly handles host-authenticated video recording (silent video/webm) and
// reserves a clean AudioWorkletNode PCM16 capture hook surface for Task 13.

interface RecordStartPayload {
  readonly recordingId: string;
  readonly sourceId: string;
  readonly fps: number;
  readonly maxDurationMs: number;
  readonly maxBytes: number;
  readonly mimeType: string;
  readonly audio: false;
}

interface RecordStopPayload {
  readonly recordingId: string;
}

interface ActiveMediaRecording {
  readonly recordingId: string;
  readonly recorder: MediaRecorder;
  readonly stream: MediaStream;
  readonly startedAtMs: number;
  readonly maxBytes: number;
  readonly timer: ReturnType<typeof setTimeout>;
  totalBytes: number;
  aborted: boolean;
  terminalError: string | null;
  finalizeScheduled: boolean;
  terminalSent: boolean;
  pendingChunks: Promise<void>;
}

let activeRecording: ActiveMediaRecording | null = null;
let startingRecordingId: string | null = null;
let startingCancelled = false;

function isRecordStartPayload(raw: unknown): raw is RecordStartPayload {
  if (!raw || typeof raw !== 'object') return false;
  const p = raw as Record<string, unknown>;
  return (
    typeof p.recordingId === 'string' &&
    p.recordingId.length > 0 &&
    typeof p.sourceId === 'string' &&
    p.sourceId.length > 0 &&
    typeof p.fps === 'number' &&
    Number.isFinite(p.fps) &&
    typeof p.maxDurationMs === 'number' &&
    Number.isFinite(p.maxDurationMs) &&
    typeof p.maxBytes === 'number' &&
    Number.isFinite(p.maxBytes) &&
    p.audio === false
  );
}

function selectWebmMimeType(): string {
  const candidates = [
    'video/webm;codecs=vp9',
    'video/webm;codecs=vp8',
    'video/webm',
  ];
  if (typeof MediaRecorder !== 'undefined' && typeof MediaRecorder.isTypeSupported === 'function') {
    for (const mime of candidates) {
      if (MediaRecorder.isTypeSupported(mime)) {
        return mime;
      }
    }
  }
  return 'video/webm';
}

function stopStreamTracks(stream: MediaStream): void {
  for (const track of stream.getTracks()) {
    try {
      track.stop();
    } catch {
      // Ignore already-stopped track errors during cleanup
    }
  }
}

function emitTerminalOnce(rec: ActiveMediaRecording): void {
  if (rec.terminalSent) return;
  rec.terminalSent = true;
  if (rec.terminalError !== null) {
    ipcRenderer.send('capture:record-error', {
      recordingId: rec.recordingId,
      message: rec.terminalError,
    });
    return;
  }
  ipcRenderer.send('capture:record-ended', {
    recordingId: rec.recordingId,
    mimeType: 'video/webm',
    durationMs: Math.max(0, Date.now() - rec.startedAtMs),
  });
}

function finalizeRecording(rec: ActiveMediaRecording, errorMessage?: string): void {
  clearTimeout(rec.timer);
  if (errorMessage && rec.terminalError === null) {
    rec.aborted = true;
    rec.terminalError = errorMessage;
  }
  if (activeRecording === rec) {
    activeRecording = null;
  }
  stopStreamTracks(rec.stream);
  if (rec.finalizeScheduled) return;
  rec.finalizeScheduled = true;

  void rec.pendingChunks
    .catch((err) => {
      if (rec.terminalError === null) {
        rec.aborted = true;
        rec.terminalError =
          err instanceof Error ? err.message : 'Failed to finalize MediaRecorder chunks';
      }
    })
    .finally(() => {
      emitTerminalOnce(rec);
    });
}

async function startDesktopVideoRecording(payload: RecordStartPayload): Promise<void> {
  if (activeRecording || startingRecordingId !== null) {
    ipcRenderer.send('capture:record-error', {
      recordingId: payload.recordingId,
      message: 'Another recording is already running in capture window',
    });
    return;
  }

  const maxDurationMs = Math.max(1_000, Math.min(15_000, Math.round(payload.maxDurationMs)));
  const fps = Math.max(1, Math.min(30, Math.round(payload.fps)));
  const maxBytes = Math.max(1, Math.min(32 * 1024 * 1024, Math.round(payload.maxBytes)));

  startingRecordingId = payload.recordingId;
  startingCancelled = false;

  let stream: MediaStream;
  try {
    // Electron desktopCapturer constraint syntax for silent video-only capture.
    const constraints = {
      audio: false,
      video: {
        mandatory: {
          chromeMediaSource: 'desktop',
          chromeMediaSourceId: payload.sourceId,
          maxFrameRate: fps,
        },
      },
    } as unknown as MediaStreamConstraints;
    stream = await navigator.mediaDevices.getUserMedia(constraints);
  } catch (err) {
    startingRecordingId = null;
    startingCancelled = false;
    ipcRenderer.send('capture:record-error', {
      recordingId: payload.recordingId,
      message: err instanceof Error ? err.message : 'Failed to acquire desktop video stream',
    });
    return;
  }

  const wasCancelled = startingCancelled || startingRecordingId !== payload.recordingId;
  startingRecordingId = null;
  startingCancelled = false;
  if (wasCancelled) {
    stopStreamTracks(stream);
    ipcRenderer.send('capture:record-error', {
      recordingId: payload.recordingId,
      message: 'Recording stopped before media capture initialized',
    });
    return;
  }

  let recorder: MediaRecorder;
  try {
    const mimeType = selectWebmMimeType();
    recorder = new MediaRecorder(stream, { mimeType });
  } catch (err) {
    stopStreamTracks(stream);
    ipcRenderer.send('capture:record-error', {
      recordingId: payload.recordingId,
      message: err instanceof Error ? err.message : 'Failed to initialize WebM MediaRecorder',
    });
    return;
  }

  const rec: ActiveMediaRecording = {
    recordingId: payload.recordingId,
    recorder,
    stream,
    startedAtMs: Date.now(),
    maxBytes,
    totalBytes: 0,
    aborted: false,
    terminalError: null,
    finalizeScheduled: false,
    terminalSent: false,
    pendingChunks: Promise.resolve(),
    timer: setTimeout(() => {
      if (recorder.state !== 'inactive') {
        try {
          recorder.stop();
        } catch {
          finalizeRecording(rec);
        }
      }
    }, maxDurationMs),
  };
  activeRecording = rec;

  recorder.ondataavailable = (event: BlobEvent) => {
    if (rec.aborted || !event.data || event.data.size === 0) return;
    const blob = event.data;
    rec.pendingChunks = rec.pendingChunks
      .then(async () => {
        if (rec.aborted) return;
        const buf = await blob.arrayBuffer();
        const bytes = new Uint8Array(buf);
        if (rec.totalBytes + bytes.byteLength > rec.maxBytes) {
          rec.aborted = true;
          rec.terminalError = 'Recording exceeded 32 MiB byte limit';
          try {
            if (recorder.state !== 'inactive') recorder.stop();
          } catch {
            // Ignore secondary stop errors
          }
          finalizeRecording(rec, 'Recording exceeded 32 MiB byte limit');
          return;
        }
        rec.totalBytes += bytes.byteLength;
        ipcRenderer.send('capture:record-chunk', {
          recordingId: rec.recordingId,
          chunk: bytes,
        });
      })
      .catch((err) => {
        const message =
          err instanceof Error ? err.message : 'Failed to read MediaRecorder chunk';
        rec.aborted = true;
        if (rec.terminalError === null) {
          rec.terminalError = message;
        }
        try {
          if (recorder.state !== 'inactive') recorder.stop();
        } catch {
          // Ignore secondary stop errors
        }
        finalizeRecording(rec, message);
      });
  };

  recorder.onerror = () => {
    finalizeRecording(rec, 'MediaRecorder encountered an encoding error');
  };

  recorder.onstop = () => {
    finalizeRecording(rec);
  };

  try {
    recorder.start(250);
  } catch (err) {
    finalizeRecording(
      rec,
      err instanceof Error ? err.message : 'Failed to start WebM MediaRecorder',
    );
  }
}

ipcRenderer.on('capture:record-start', (_event, raw: unknown) => {
  if (!isRecordStartPayload(raw)) return;
  void startDesktopVideoRecording(raw);
});

ipcRenderer.on('capture:record-stop', (_event, raw: unknown) => {
  const payload = raw as RecordStopPayload | null | undefined;
  const rec = activeRecording;
  if (!rec) {
    if (
      startingRecordingId !== null &&
      (!payload ||
        typeof payload.recordingId !== 'string' ||
        payload.recordingId === startingRecordingId)
    ) {
      startingCancelled = true;
    }
    return;
  }
  if (payload && typeof payload.recordingId === 'string' && payload.recordingId !== rec.recordingId) {
    return;
  }
  clearTimeout(rec.timer);
  try {
    if (rec.recorder.state !== 'inactive') {
      rec.recorder.stop();
    } else {
      finalizeRecording(rec);
    }
  } catch {
    finalizeRecording(rec);
  }
});

// Host-authenticated AudioWorkletNode 20ms mono PCM16 capture channels:
// 'capture:audio-start' / 'capture:audio-stop' -> 'capture:audio-frame' / 'capture:audio-error'
// Kept strictly behind ipcRenderer with zero main-world globals.

interface AudioStartPayload {
  readonly sessionId: string;
  readonly sampleRateHz: number;
  readonly frameMs: number;
  readonly workletUrl: string;
}

interface AudioStopPayload {
  readonly sessionId?: string;
}

interface ActiveAudioCapture {
  readonly sessionId: string;
  readonly stream: MediaStream;
  readonly context: AudioContext;
  readonly source: MediaStreamAudioSourceNode;
  readonly workletNode: AudioWorkletNode;
  readonly silentGain: GainNode;
}

let activeAudio: ActiveAudioCapture | null = null;
let startingAudioSessionId: string | null = null;
let startingAudioCancelled = false;

function isAudioStartPayload(raw: unknown): raw is AudioStartPayload {
  if (!raw || typeof raw !== 'object') return false;
  const p = raw as Record<string, unknown>;
  return (
    typeof p.sessionId === 'string' &&
    p.sessionId.length > 0 &&
    typeof p.sampleRateHz === 'number' &&
    (p.sampleRateHz === 16_000 || p.sampleRateHz === 24_000) &&
    typeof p.frameMs === 'number' &&
    Number.isFinite(p.frameMs) &&
    typeof p.workletUrl === 'string' &&
    p.workletUrl === 'https://capture.agistack.invalid/pcm-worklet.js'
  );
}

function teardownActiveAudio(target?: ActiveAudioCapture | null): void {
  const cap = target ?? activeAudio;
  if (!cap) return;
  if (activeAudio === cap) {
    activeAudio = null;
  }
  try {
    cap.workletNode.port.onmessage = null;
    cap.workletNode.port.postMessage({ type: 'stop' });
  } catch {
    // Ignore port shutdown errors
  }
  try {
    cap.source.disconnect();
  } catch {
    // Ignore disconnect errors
  }
  try {
    cap.workletNode.disconnect();
  } catch {
    // Ignore disconnect errors
  }
  try {
    cap.silentGain.disconnect();
  } catch {
    // Ignore disconnect errors
  }
  stopStreamTracks(cap.stream);
  try {
    void cap.context.close().catch(() => undefined);
  } catch {
    // Ignore close errors
  }
}

async function startMicPcmCapture(payload: AudioStartPayload): Promise<void> {
  teardownActiveAudio();
  startingAudioSessionId = payload.sessionId;
  startingAudioCancelled = false;

  let stream: MediaStream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({
      video: false,
      audio: {
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });
  } catch (err) {
    if (startingAudioSessionId === payload.sessionId) {
      startingAudioSessionId = null;
      startingAudioCancelled = false;
    }
    ipcRenderer.send('capture:audio-error', {
      sessionId: payload.sessionId,
      message: err instanceof Error ? err.message : 'Failed to acquire microphone stream',
    });
    return;
  }

  if (startingAudioCancelled || startingAudioSessionId !== payload.sessionId) {
    stopStreamTracks(stream);
    if (startingAudioSessionId === payload.sessionId) {
      startingAudioSessionId = null;
      startingAudioCancelled = false;
    }
    return;
  }

  let context: AudioContext;
  try {
    try {
      context = new AudioContext({ sampleRate: payload.sampleRateHz });
    } catch {
      context = new AudioContext();
    }
  } catch (err) {
    stopStreamTracks(stream);
    if (startingAudioSessionId === payload.sessionId) {
      startingAudioSessionId = null;
      startingAudioCancelled = false;
    }
    ipcRenderer.send('capture:audio-error', {
      sessionId: payload.sessionId,
      message: err instanceof Error ? err.message : 'Failed to create AudioContext',
    });
    return;
  }

  try {
    await context.audioWorklet.addModule(payload.workletUrl);
  } catch (err) {
    stopStreamTracks(stream);
    try {
      void context.close().catch(() => undefined);
    } catch {
      // Ignore close errors
    }
    if (startingAudioSessionId === payload.sessionId) {
      startingAudioSessionId = null;
      startingAudioCancelled = false;
    }
    ipcRenderer.send('capture:audio-error', {
      sessionId: payload.sessionId,
      message: err instanceof Error ? err.message : 'Failed to initialize AudioWorklet PCM capture',
    });
    return;
  }

  const cancelledAfterModule =
    startingAudioCancelled || startingAudioSessionId !== payload.sessionId;
  if (startingAudioSessionId === payload.sessionId) {
    startingAudioSessionId = null;
    startingAudioCancelled = false;
  }
  if (cancelledAfterModule) {
    stopStreamTracks(stream);
    try {
      void context.close().catch(() => undefined);
    } catch {
      // Ignore close errors
    }
    return;
  }

  let capture: ActiveAudioCapture | null = null;
  try {
    const source = context.createMediaStreamSource(stream);
    const workletNode = new AudioWorkletNode(context, 'agistack-pcm16-capture', {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      channelCount: 1,
      processorOptions: {
        targetSampleRate: payload.sampleRateHz,
        frameMs: Math.max(10, Math.min(100, Math.round(payload.frameMs))),
      },
    });
    const silentGain = context.createGain();
    silentGain.gain.value = 0;

    const localCapture: ActiveAudioCapture = {
      sessionId: payload.sessionId,
      stream,
      context,
      source,
      workletNode,
      silentGain,
    };
    capture = localCapture;
    activeAudio = localCapture;

    workletNode.port.onmessage = (event: MessageEvent) => {
      if (activeAudio !== localCapture) return;
      const data = event.data as
        | { pcm16?: Uint8Array; sampleRate?: number; rms?: number }
        | null
        | undefined;
      if (!data || !(data.pcm16 instanceof Uint8Array) || data.pcm16.byteLength === 0) return;
      ipcRenderer.send('capture:audio-frame', {
        sessionId: localCapture.sessionId,
        streamId: localCapture.sessionId,
        pcm16: data.pcm16,
        sampleRate: data.sampleRate ?? payload.sampleRateHz,
        rms: typeof data.rms === 'number' ? data.rms : 0,
        timestampMs: Date.now(),
      });
    };

    for (const track of stream.getAudioTracks()) {
      track.onended = () => {
        if (activeAudio === localCapture) {
          teardownActiveAudio(localCapture);
          ipcRenderer.send('capture:audio-error', {
            sessionId: localCapture.sessionId,
            message: 'Microphone track ended unexpectedly',
          });
        }
      };
    }

    source.connect(workletNode);
    workletNode.connect(silentGain);
    silentGain.connect(context.destination);
    if (context.state === 'suspended') {
      await context.resume();
    }
  } catch (err) {
    if (capture) {
      const wasActive = activeAudio === capture;
      teardownActiveAudio(capture);
      if (wasActive) {
        ipcRenderer.send('capture:audio-error', {
          sessionId: payload.sessionId,
          message: err instanceof Error ? err.message : 'Failed to start AudioWorklet pipeline',
        });
      }
    } else {
      stopStreamTracks(stream);
      try {
        void context.close().catch(() => undefined);
      } catch {
        // Ignore close errors
      }
      ipcRenderer.send('capture:audio-error', {
        sessionId: payload.sessionId,
        message: err instanceof Error ? err.message : 'Failed to start AudioWorklet pipeline',
      });
    }
  }
}

ipcRenderer.on('capture:audio-start', (_event, raw: unknown) => {
  if (!isAudioStartPayload(raw)) return;
  void startMicPcmCapture(raw);
});

ipcRenderer.on('capture:audio-stop', (_event, raw: unknown) => {
  const payload = raw as AudioStopPayload | null | undefined;
  const targetId = typeof payload?.sessionId === 'string' ? payload.sessionId : null;
  if (startingAudioSessionId !== null && (!targetId || targetId === startingAudioSessionId)) {
    startingAudioCancelled = true;
  }
  if (activeAudio && (!targetId || targetId === activeAudio.sessionId)) {
    teardownActiveAudio(activeAudio);
  }
});

// ---------------------------------------------------------------------------
// Mono PCM16 speaker playback via Web Audio API (zero non-electron imports)
// ---------------------------------------------------------------------------

interface AudioPlayPayload {
  readonly generation: number;
  readonly chunkSeq?: number;
  readonly sampleRateHz: number;
  readonly channels: number;
  readonly pcm16: Uint8Array;
}

interface AudioStopPlaybackPayload {
  readonly generation?: number;
}

interface ActiveAudioPlayback {
  readonly generation: number;
  readonly context: AudioContext;
  readonly sources: Set<AudioBufferSourceNode>;
  nextStartTimeSec: number;
  lastChunkSeq: number;
  resumePending: boolean;
}

const MAX_PLAYBACK_QUEUE_SEC = 10;
const PLAYBACK_JITTER_CUSHION_SEC = 0.015;
const PLAYBACK_UNDERRUN_EPSILON_SEC = 0.005;

let playbackMinGeneration = 0;
let activePlayback: ActiveAudioPlayback | null = null;

function isAudioPlayPayload(raw: unknown): raw is AudioPlayPayload {
  if (!raw || typeof raw !== 'object') return false;
  const p = raw as Record<string, unknown>;
  const bytes = p.pcm16;
  const validBytes = bytes instanceof Uint8Array && bytes.byteLength >= 2 && bytes.byteLength % 2 === 0;
  return (
    typeof p.generation === 'number' &&
    Number.isFinite(p.generation) &&
    typeof p.sampleRateHz === 'number' &&
    Number.isFinite(p.sampleRateHz) &&
    p.sampleRateHz >= 8_000 &&
    p.sampleRateHz <= 48_000 &&
    p.channels === 1 &&
    validBytes
  );
}

function teardownActivePlayback(target?: ActiveAudioPlayback | null): void {
  const pb = target ?? activePlayback;
  if (!pb) return;
  if (activePlayback === pb) {
    activePlayback = null;
  }
  for (const source of [...pb.sources]) {
    pb.sources.delete(source);
    source.onended = null;
    try {
      source.stop();
    } catch {
      // Ignore already-stopped source errors
    }
    try {
      source.disconnect();
    } catch {
      // Ignore already-disconnected source errors
    }
  }
  try {
    void pb.context.close().catch(() => undefined);
  } catch {
    // Ignore close errors
  }
}

function enqueuePcm16Playback(payload: AudioPlayPayload): void {
  if (payload.generation < playbackMinGeneration) {
    return;
  }
  playbackMinGeneration = Math.max(playbackMinGeneration, payload.generation);

  if (activePlayback && activePlayback.generation !== payload.generation) {
    teardownActivePlayback(activePlayback);
  }

  let pb = activePlayback;
  const chunkSeq =
    typeof payload.chunkSeq === 'number' && Number.isFinite(payload.chunkSeq)
      ? payload.chunkSeq
      : 0;
  if (!pb) {
    let context: AudioContext;
    try {
      context = new AudioContext();
    } catch (err) {
      ipcRenderer.send('capture:audio-playback-error', {
        generation: payload.generation,
        message: err instanceof Error ? err.message : 'Failed to create playback AudioContext',
      });
      return;
    }
    pb = {
      generation: payload.generation,
      context,
      sources: new Set(),
      nextStartTimeSec: 0,
      lastChunkSeq: chunkSeq,
      resumePending: false,
    };
    activePlayback = pb;
  } else if (chunkSeq > pb.lastChunkSeq) {
    pb.lastChunkSeq = chunkSeq;
  }

  const nowSec = Number.isFinite(pb.context.currentTime) ? pb.context.currentTime : 0;
  if (pb.nextStartTimeSec - nowSec >= MAX_PLAYBACK_QUEUE_SEC) {
    return;
  }

  const sampleCount = Math.floor(payload.pcm16.byteLength / 2);
  if (sampleCount === 0) return;

  try {
    const buffer = pb.context.createBuffer(1, sampleCount, Math.round(payload.sampleRateHz));
    const channelData = buffer.getChannelData(0);
    const view = new DataView(
      payload.pcm16.buffer,
      payload.pcm16.byteOffset,
      sampleCount * 2,
    );
    for (let i = 0; i < sampleCount; i += 1) {
      const sample = view.getInt16(i * 2, true) / 32_768;
      channelData[i] = sample < -1 ? -1 : sample > 1 ? 1 : sample;
    }

    const source = pb.context.createBufferSource();
    source.buffer = buffer;
    source.connect(pb.context.destination);

    const startAtSec =
      pb.nextStartTimeSec < nowSec + PLAYBACK_UNDERRUN_EPSILON_SEC
        ? nowSec + PLAYBACK_JITTER_CUSHION_SEC
        : pb.nextStartTimeSec;
    pb.nextStartTimeSec = startAtSec + buffer.duration;

    const ownerPlayback = pb;
    pb.sources.add(source);
    source.onended = () => {
      ownerPlayback.sources.delete(source);
      try {
        source.disconnect();
      } catch {
        // Ignore disconnect errors
      }
      if (activePlayback === ownerPlayback && ownerPlayback.sources.size === 0) {
        const drainedGen = ownerPlayback.generation;
        const lastSeq = ownerPlayback.lastChunkSeq;
        teardownActivePlayback(ownerPlayback);
        ipcRenderer.send('capture:audio-playback-drained', {
          generation: drainedGen,
          lastChunkSeq: lastSeq,
        });
      }
    };

    if (pb.context.state === 'suspended' && !pb.resumePending) {
      pb.resumePending = true;
      void pb.context
        .resume()
        .catch((err: unknown) => {
          if (activePlayback !== ownerPlayback) return;
          teardownActivePlayback(ownerPlayback);
          ipcRenderer.send('capture:audio-playback-error', {
            generation: ownerPlayback.generation,
            message: err instanceof Error ? err.message : 'Failed to resume playback AudioContext',
          });
        })
        .finally(() => {
          ownerPlayback.resumePending = false;
        });
    }
    source.start(startAtSec);
  } catch (err) {
    teardownActivePlayback(pb);
    ipcRenderer.send('capture:audio-playback-error', {
      generation: payload.generation,
      message: err instanceof Error ? err.message : 'Failed to schedule PCM16 playback chunk',
    });
  }
}

ipcRenderer.on('capture:audio-play', (_event, raw: unknown) => {
  if (!isAudioPlayPayload(raw)) return;
  enqueuePcm16Playback(raw);
});

ipcRenderer.on('capture:audio-stop-playback', (_event, raw: unknown) => {
  const payload = raw as AudioStopPlaybackPayload | null | undefined;
  if (typeof payload?.generation === 'number' && Number.isFinite(payload.generation)) {
    playbackMinGeneration = Math.max(playbackMinGeneration, payload.generation);
  } else {
    playbackMinGeneration += 1;
  }
  teardownActivePlayback();
});
