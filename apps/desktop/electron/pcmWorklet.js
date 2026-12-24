/* global AudioWorkletProcessor, registerProcessor, sampleRate */

// Generic AudioWorkletProcessor capturing mono 16-bit little-endian PCM frames
// at a requested target sample rate (16000 Hz or 24000 Hz) in fixed frameMs chunks
// (default 20ms) with normalized RMS level reporting.

class Pcm16CaptureProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const opts = (options && options.processorOptions) || {};
    const requestedRate = Number(opts.targetSampleRate);
    this.targetSampleRate =
      requestedRate === 24000 || requestedRate === 16000 ? requestedRate : 16000;
    const requestedFrameMs = Number(opts.frameMs);
    this.frameMs =
      Number.isFinite(requestedFrameMs) && requestedFrameMs >= 10 && requestedFrameMs <= 100
        ? Math.round(requestedFrameMs)
        : 20;
    this.samplesPerFrame = Math.max(
      1,
      Math.round((this.targetSampleRate * this.frameMs) / 1000),
    );
    this.inputRate = typeof sampleRate === 'number' && sampleRate > 0 ? sampleRate : this.targetSampleRate;
    this.ratio = this.inputRate / this.targetSampleRate;
    this.phase = 0;
    this.prevSample = 0;
    this.hasPrev = false;
    this.frameSamples = new Int16Array(this.samplesPerFrame);
    this.frameWriteIndex = 0;
    this.sumSquares = 0;
    this.stopped = false;

    this.port.onmessage = (event) => {
      const msg = event && event.data;
      if (msg && msg.type === 'stop') {
        this.stopped = true;
      }
    };
  }

  emitFrame() {
    const byteLength = this.samplesPerFrame * 2;
    const bytes = new Uint8Array(byteLength);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < this.samplesPerFrame; i += 1) {
      view.setInt16(i * 2, this.frameSamples[i], true);
    }
    const rms = Math.min(1, Math.sqrt(this.sumSquares / this.samplesPerFrame));
    this.frameWriteIndex = 0;
    this.sumSquares = 0;
    this.port.postMessage(
      {
        pcm16: bytes,
        sampleRate: this.targetSampleRate,
        rms,
      },
      [bytes.buffer],
    );
  }

  pushSample(rawFloat) {
    const finite = Number.isFinite(rawFloat) ? rawFloat : 0;
    const clamped = finite < -1 ? -1 : finite > 1 ? 1 : finite;
    this.sumSquares += clamped * clamped;
    const pcm = clamped < 0 ? Math.round(clamped * 32768) : Math.round(clamped * 32767);
    this.frameSamples[this.frameWriteIndex] = Math.max(-32768, Math.min(32767, pcm));
    this.frameWriteIndex += 1;
    if (this.frameWriteIndex >= this.samplesPerFrame) {
      this.emitFrame();
    }
  }

  process(inputs) {
    if (this.stopped) {
      return false;
    }
    const input = inputs && inputs[0];
    if (!input || input.length === 0 || !input[0] || input[0].length === 0) {
      return true;
    }

    const channelCount = input.length;
    const length = input[0].length;
    let mono;
    if (channelCount === 1) {
      mono = input[0];
    } else {
      mono = new Float32Array(length);
      for (let i = 0; i < length; i += 1) {
        let sum = 0;
        let validChannels = 0;
        for (let c = 0; c < channelCount; c += 1) {
          const ch = input[c];
          if (ch && i < ch.length) {
            sum += Number.isFinite(ch[i]) ? ch[i] : 0;
            validChannels += 1;
          }
        }
        mono[i] = validChannels > 0 ? sum / validChannels : 0;
      }
    }

    if (Math.abs(this.ratio - 1) < 1e-6) {
      for (let i = 0; i < length; i += 1) {
        this.pushSample(mono[i]);
      }
      this.prevSample = mono[length - 1];
      this.hasPrev = true;
      return true;
    }

    let pos = this.phase;
    while (pos < length) {
      const idx = Math.floor(pos);
      const frac = pos - idx;
      const s0 = idx < 0 ? (this.hasPrev ? this.prevSample : mono[0]) : mono[idx];
      const nextIdx = idx + 1;
      if (nextIdx >= length) {
        break;
      }
      const s1 = mono[nextIdx];
      this.pushSample(s0 + (s1 - s0) * frac);
      pos += this.ratio;
    }
    this.phase = pos - length;
    this.prevSample = mono[length - 1];
    this.hasPrev = true;
    return true;
  }
}

if (typeof registerProcessor === 'function') {
  registerProcessor('agistack-pcm16-capture', Pcm16CaptureProcessor);
}
