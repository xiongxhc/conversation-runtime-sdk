// The audio thread's half of a browser call. Loaded with `audioWorklet.addModule`, so it must stay
// one file with no imports.

/** Changes a stream's sample rate with a windowed-sinc filter, which also removes what the lower
 * rate cannot hold. State carries over between chunks. */
export class Resampler {
  private static readonly HALF_WIDTH = 16;
  private readonly step: number;
  private readonly cutoff: number;
  private readonly reach: number;
  private history: Float32Array;
  /** Position of the next output sample, in input samples from the start of `history`. */
  private position: number;

  constructor(from: number, to: number) {
    this.step = from / to;
    this.cutoff = Math.min(1, to / from);
    this.reach = Math.ceil(Resampler.HALF_WIDTH / this.cutoff);
    this.history = new Float32Array(this.reach);
    this.position = this.reach;
  }

  push(input: Float32Array): Float32Array {
    if (this.step === 1) return input.slice();
    const samples = new Float32Array(this.history.length + input.length);
    samples.set(this.history);
    samples.set(input, this.history.length);
    const output: number[] = [];
    while (this.position + this.reach < samples.length) {
      const first = Math.floor(this.position) - this.reach + 1;
      let sum = 0;
      for (let index = first; index < first + 2 * this.reach; index += 1) {
        sum += (samples[index] ?? 0) * this.weight(index - this.position);
      }
      output.push(sum);
      this.position += this.step;
    }
    const drop = Math.max(0, Math.floor(this.position) - this.reach);
    this.history = samples.slice(drop);
    this.position -= drop;
    return Float32Array.from(output);
  }

  private weight(distance: number): number {
    const phase = Math.PI * distance * this.cutoff;
    const sinc = Math.abs(phase) < 1e-9 ? 1 : Math.sin(phase) / phase;
    const window = 0.5 + 0.5 * Math.cos((Math.PI * distance) / this.reach);
    return this.cutoff * sinc * window;
  }
}

export type WorkletCommand =
  | { type: "begin"; rate: number }
  | { type: "play"; sequence: number; rate: number; pcm: ArrayBuffer }
  | { type: "flush" };

export type WorkletReport =
  | { type: "capture"; pcm: ArrayBuffer }
  | { type: "played"; sequence: number };

const CAPTURE_CHUNK_SECONDS = 0.02;

/** Capture and playback without the browser, so that it can be tested. */
export class CallAudioEngine {
  private capture: { resampler: Resampler; chunk: Int16Array; filled: number } | undefined;
  private playback: { rate: number; resampler: Resampler } | undefined;
  private queue: { sequence: number; samples: Float32Array; at: number }[] = [];

  constructor(
    private readonly deviceRate: number,
    private readonly report: (message: WorkletReport) => void,
  ) {}

  command(command: WorkletCommand): void {
    switch (command.type) {
      case "begin":
        this.capture = {
          resampler: new Resampler(this.deviceRate, command.rate),
          chunk: new Int16Array(Math.round(command.rate * CAPTURE_CHUNK_SECONDS)),
          filled: 0,
        };
        return;
      case "play": {
        if (this.playback?.rate !== command.rate) {
          this.playback = {
            rate: command.rate,
            resampler: new Resampler(command.rate, this.deviceRate),
          };
        }
        const pcm = new Int16Array(command.pcm);
        const samples = Float32Array.from(pcm, (sample) => sample / 32_768);
        this.queue.push({
          sequence: command.sequence,
          samples: this.playback.resampler.push(samples),
          at: 0,
        });
        return;
      }
      case "flush":
        this.queue = [];
        this.playback = undefined;
    }
  }

  process(input: Float32Array | undefined, output: Float32Array): void {
    if (this.capture !== undefined && input !== undefined) this.hear(this.capture, input);
    let filled = 0;
    while (this.queue.length > 0) {
      const item = this.queue[0]!;
      const taken = item.samples.subarray(item.at, item.at + output.length - filled);
      output.set(taken, filled);
      filled += taken.length;
      item.at += taken.length;
      if (item.at < item.samples.length) return;
      this.queue.shift();
      this.report({ type: "played", sequence: item.sequence });
    }
  }

  private hear(capture: NonNullable<CallAudioEngine["capture"]>, input: Float32Array): void {
    for (const sample of capture.resampler.push(input)) {
      const clipped = Math.max(-1, Math.min(1, sample));
      capture.chunk[capture.filled] = Math.round(clipped * 32_767);
      capture.filled += 1;
      if (capture.filled === capture.chunk.length) {
        this.report({ type: "capture", pcm: capture.chunk.slice().buffer });
        capture.filled = 0;
      }
    }
  }
}

interface WorkletPort {
  onmessage: ((event: { data: WorkletCommand }) => void) | null;
  postMessage(message: WorkletReport, transfer?: ArrayBuffer[]): void;
}

interface WorkletScope {
  sampleRate: number;
  AudioWorkletProcessor: new () => { port: WorkletPort };
  registerProcessor(name: string, processor: unknown): void;
}

const scope = globalThis as unknown as Partial<WorkletScope>;

if (scope.AudioWorkletProcessor !== undefined && scope.registerProcessor !== undefined) {
  const rate = scope.sampleRate!;
  scope.registerProcessor(
    "conversation-call",
    class extends scope.AudioWorkletProcessor {
      private readonly engine: CallAudioEngine;

      constructor() {
        super();
        this.engine = new CallAudioEngine(rate, (message) => {
          this.port.postMessage(message, message.type === "capture" ? [message.pcm] : []);
        });
        this.port.onmessage = (event) => this.engine.command(event.data);
      }

      process(inputs: Float32Array[][], outputs: Float32Array[][]): boolean {
        const output = outputs[0]?.[0];
        if (output !== undefined) this.engine.process(inputs[0]?.[0], output);
        return true;
      }
    },
  );
}
