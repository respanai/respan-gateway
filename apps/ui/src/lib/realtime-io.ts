// The browser's side of a realtime session: the mic into 24 kHz PCM16 chunks
// and the model's audio back out, both through one AudioContext, so the
// browser's echo canceller hears what is played and takes it out of the mic.
// The PCM conversion and timing helpers live in realtime-audio.

import {
  MIC_WORKLET,
  REALTIME_RATE,
  base64ToPcm16,
  encodeMic,
  pcm16ToFloat,
  pcmMs,
} from "@/lib/realtime-audio";

/** Seconds of mic audio sent per chunk. */
const CHUNK_SECONDS = 0.04;

export interface Mic {
  stop: () => void;
}

/**
 * Captures the mic, in `player`'s AudioContext, and calls `onChunk` with
 * base64 PCM16 at 24 kHz, ~40 ms apiece. Releases the microphone if setup fails.
 */
export async function startMic(
  player: Player,
  onChunk: (base64: string) => void,
  onLevel: (level: number) => void,
): Promise<Mic> {
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: {
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
    },
  });
  let tap: AudioWorkletNode | undefined;
  let source: MediaStreamAudioSourceNode | undefined;
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    stream.getTracks().forEach((t) => t.stop());
    if (tap) tap.port.onmessage = null;
    // Cleanup is best-effort: a failed disconnect must not prevent the other
    // node from being released or replace the original setup error.
    for (const node of [source, tap]) {
      try {
        node?.disconnect();
      } catch {
        // The audio graph may no longer be available.
      }
    }
    source = undefined;
    tap = undefined;
  };
  try {
    // What the browser applied, which may not be what was asked: without echo
    // cancellation, the speaker's audio comes back through the mic.
    console.info("[realtime] microphone settings", stream.getAudioTracks()[0]?.getSettings());
    const { context } = player;
    const url = URL.createObjectURL(new Blob([MIC_WORKLET], { type: "text/javascript" }));
    try {
      await context.audioWorklet.addModule(url);
    } finally {
      URL.revokeObjectURL(url);
    }
    tap = new AudioWorkletNode(context, "mic-tap");
    const wanted = Math.round(context.sampleRate * CHUNK_SECONDS);
    let pending: Float32Array[] = [];
    let count = 0;
    tap.port.onmessage = (e: MessageEvent<Float32Array>) => {
      pending.push(e.data);
      count += e.data.length;
      if (count < wanted) return;
      const chunk = new Float32Array(count);
      let at = 0;
      for (const part of pending) {
        chunk.set(part, at);
        at += part.length;
      }
      pending = [];
      count = 0;
      let sum = 0;
      for (const v of chunk) sum += v * v;
      onLevel(Math.min(1, Math.sqrt(sum / chunk.length) * 4));
      onChunk(encodeMic(chunk, context.sampleRate));
    };
    source = context.createMediaStreamSource(stream);
    source.connect(tap);
    return {
      stop() {
        if (released) return;
        release();
        onLevel(0);
      },
    };
  } catch (error) {
    release();
    throw error;
  }
}

interface AudioPart {
  id: string;
  index: number;
}

const partKey = (part: AudioPart) => JSON.stringify([part.id, part.index]);

interface Scheduled {
  part: AudioPart;
  start: number;
  end: number;
  /** PCM samples in this part before this source, excluding gaps. */
  offset: number;
}

/** Playback may outlast generation. Track each source on the audio clock. */
export class Player {
  readonly context = new AudioContext();
  private sources = new Map<AudioBufferSourceNode, Scheduled>();
  private next = 0;
  private samples = new Map<string, number>();
  private finished = new Set<string>();
  private closed = false;
  private changed: (playing: boolean) => void;

  constructor(changed: (playing: boolean) => void) {
    this.changed = changed;
  }

  play(base64: string, part: AudioPart): void {
    if (this.closed) return;
    const pcm = base64ToPcm16(base64);
    if (pcm.length === 0) return;
    const buffer = this.context.createBuffer(1, pcm.length, REALTIME_RATE);
    buffer.copyToChannel(pcm16ToFloat(pcm) as Float32Array<ArrayBuffer>, 0);
    const source = this.context.createBufferSource();
    source.buffer = buffer;
    source.connect(this.context.destination);
    const now = this.context.currentTime;
    // A delayed ended event can leave an expired source in the queue.
    const start = this.sources.size > 0 && this.next > now ? this.next : now + 0.05;
    source.start(start);
    this.next = start + buffer.duration;
    const key = partKey(part);
    const offset = this.samples.get(key) ?? 0;
    this.sources.set(source, { part, start, end: this.next, offset });
    this.samples.set(key, offset + pcm.length);
    if (this.sources.size === 1) this.changed(true);
    source.onended = () => {
      if (!this.sources.delete(source)) return;
      if (this.finished.has(key) && !Array.from(this.sources.values()).some((s) => partKey(s.part) === key)) {
        this.samples.delete(key);
        this.finished.delete(key);
      }
      if (!this.sources.size) this.changed(false);
    };
  }

  /** Keep offsets until the finished response's queued parts drain. */
  finishResponse(): void {
    const queued = new Set(Array.from(this.sources.values(), (s) => partKey(s.part)));
    for (const key of this.samples.keys()) {
      if (queued.has(key)) this.finished.add(key);
      else this.samples.delete(key);
    }
  }

  /** Stop all audio and report the first unheard position in each queued part. */
  stop(): (AudioPart & { heardMs: number })[] {
    const now = this.context.currentTime;
    const cuts: (AudioPart & { heardMs: number })[] = [];
    for (const [source, { part, start, end, offset }] of this.sources) {
      if (now < end && !cuts.some((cut) => cut.id === part.id && cut.index === part.index)) {
        const played = Math.min(Math.max(0, now - start), end - start);
        const heardMs = Math.round(pcmMs(offset) + played * 1000);
        cuts.push({ ...part, heardMs });
      }
      source.onended = null;
      try {
        source.stop();
      } catch {
        // Already finished.
      }
    }
    if (this.sources.size) this.changed(false);
    this.sources.clear();
    this.samples.clear();
    this.finished.clear();
    return cuts;
  }

  close(): void {
    this.closed = true;
    this.stop();
    void this.context.close();
  }
}
