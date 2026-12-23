// A voice call from a web page to `conversation-call-server`. The contract is in
// docs/browser-call-server.md.

import type { WorkletCommand, WorkletReport } from "./call-worklet.js";

export type CallState = "listening" | "hearing" | "thinking" | "speaking";
export type AnswerOutcome = "completed" | "interrupted" | "failed";
export type CallProblem = "recognition" | "agent" | "speech" | "playback" | "internal";
export type CallEndReason =
  | "hangup"
  | "ticket"
  | "version"
  | "busy"
  | "protocol"
  | "network"
  | "idle"
  | "time_limit"
  | "server_stopping"
  | "failed"
  /** The browser took the microphone away. */
  | "microphone";

/** Why `CallClient.start` could not start a call. */
export class CallError extends Error {
  constructor(readonly reason: CallEndReason) {
    super(`the call could not start: ${reason}`);
    this.name = "CallError";
  }
}

export interface CallEvents {
  onState?(state: CallState): void;
  /** What the person said. A draft is replaced by the next one until `final` is true. */
  onTranscript?(text: string, final: boolean): void;
  onAnswer?(turn: number, delta: string): void;
  onAnswerEnd?(turn: number, outcome: AnswerOutcome): void;
  onAgentEvent?(event: Record<string, unknown>): void;
  /** Something failed and the call goes on. */
  onProblem?(code: CallProblem): void;
  /** Called once, last, for a call that had started. */
  onEnded?(reason: CallEndReason): void;
}

export interface CallOptions extends CallEvents {
  /** The `wss://` address of `/v1/call`. */
  url: string;
  ticket: string;
  /** Where `@conversation/runtime/call-worklet` is served, when the bundler does not find it. */
  workletUrl?: string | URL;
  /** Replaces the browser's microphone and speaker. */
  audio?: CallAudio;
  /** Replaces the browser's WebSocket. */
  createSocket?(url: string): WebSocket;
}

export interface CallAudio {
  /** Asks for the microphone. Rejects when the person or the browser refuses. */
  open(): Promise<void>;
  begin(
    captureRate: number,
    onCapture: (pcm: ArrayBuffer) => void,
    onPlayed: (sequence: number) => void,
    /** The microphone is gone, for example because the headset was unplugged. */
    onLost: () => void,
  ): void;
  play(sequence: number, sampleRate: number, pcm: ArrayBuffer): void;
  flush(): void;
  close(): void;
}

const PROTOCOL_VERSION = 1;
const AUDIO_HEADER_BYTES = 16;
const READY_TIMEOUT_MS = 15_000;
const HANGUP_TIMEOUT_MS = 3_000;
/** About two seconds of microphone sound. More than this waiting means the network is too slow,
 * and late sound is worth less than new sound. */
const MAX_UNSENT_BYTES = 64_000;

export class CallClient {
  private readonly audio: CallAudio;
  private socket: WebSocket | undefined;
  private phase: "new" | "starting" | "running" | "ended" = "new";
  private settleStart: ((error?: CallError) => void) | undefined;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private muted = false;
  private flushedGeneration = 0;

  constructor(private readonly options: CallOptions) {
    this.audio = options.audio ?? new BrowserCallAudio(options.workletUrl);
  }

  /** Call this from a click, or the browser may refuse to play sound. Works once. */
  async start(): Promise<void> {
    if (this.phase !== "new") throw new Error("a CallClient starts one call");
    this.phase = "starting";
    try {
      await this.audio.open();
    } catch {
      this.finish("microphone");
      throw new CallError("microphone");
    }
    // `end` was called while the person was deciding about the microphone.
    if (this.hasEnded()) {
      this.audio.close();
      throw new CallError("hangup");
    }
    await new Promise<void>((resolve, reject) => {
      this.settleStart = (error) => (error === undefined ? resolve() : reject(error));
      this.timer = setTimeout(() => this.finish("network"), READY_TIMEOUT_MS);
      const { url, createSocket } = this.options;
      let socket: WebSocket;
      try {
        socket = createSocket?.(url) ?? new WebSocket(url);
      } catch {
        return this.finish("failed");
      }
      this.socket = socket;
      socket.binaryType = "arraybuffer";
      socket.onopen = () => {
        this.send({ type: "start", version: PROTOCOL_VERSION, ticket: this.options.ticket });
      };
      socket.onmessage = (event: MessageEvent<string | ArrayBuffer>) => this.receive(event.data);
      socket.onclose = () => this.finish("network");
    });
  }

  get isMuted(): boolean {
    return this.muted;
  }

  setMuted(muted: boolean): void {
    if (this.muted === muted) return;
    this.muted = muted;
    if (this.phase === "running") this.send({ type: "mute", muted });
  }

  /** Hangs up. Sound stops at once; `onEnded` follows when the server has let go. */
  end(): void {
    if (this.phase === "starting") return this.finish("hangup");
    if (this.phase !== "running") return;
    this.audio.close();
    this.send({ type: "end" });
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.finish("hangup"), HANGUP_TIMEOUT_MS);
  }

  private hasEnded(): boolean {
    return this.phase === "ended";
  }

  private receive(data: string | ArrayBuffer): void {
    if (this.hasEnded()) return;
    if (typeof data !== "string") return this.receiveAudio(data);
    let message: Record<string, unknown>;
    try {
      message = JSON.parse(data) as Record<string, unknown>;
    } catch {
      return this.finish("protocol");
    }
    const { options } = this;
    switch (message.type) {
      case "ready":
        return this.begin(message.capture_rate as number);
      case "state":
        return options.onState?.(message.state as CallState);
      case "transcript":
        return options.onTranscript?.(message.text as string, message.final as boolean);
      case "answer":
        return options.onAnswer?.(message.turn as number, message.delta as string);
      case "answer_end":
        return options.onAnswerEnd?.(message.turn as number, message.outcome as AnswerOutcome);
      case "flush": {
        const generation = message.generation as number;
        this.flushedGeneration = Math.max(this.flushedGeneration, generation);
        this.audio.flush();
        return this.send({ type: "flushed", generation });
      }
      case "agent_event":
        return options.onAgentEvent?.(message.event as Record<string, unknown>);
      case "problem":
        return options.onProblem?.(message.code as CallProblem);
      case "ended":
        return this.finish(message.reason as CallEndReason);
      // A newer server may say more than this client knows.
      default:
    }
  }

  private receiveAudio(data: ArrayBuffer): void {
    if (data.byteLength <= AUDIO_HEADER_BYTES) return this.finish("protocol");
    const header = new DataView(data, 0, AUDIO_HEADER_BYTES);
    if (header.getUint32(4) <= this.flushedGeneration) return;
    this.audio.play(header.getUint32(0), header.getUint32(8), data.slice(AUDIO_HEADER_BYTES));
  }

  private begin(captureRate: number): void {
    if (this.phase !== "starting") return this.finish("protocol");
    clearTimeout(this.timer);
    this.phase = "running";
    if (this.muted) this.send({ type: "mute", muted: true });
    this.audio.begin(
      captureRate,
      (pcm) => {
        const socket = this.socket;
        if (this.phase !== "running" || this.muted || socket === undefined) return;
        if (socket.readyState === 1 && socket.bufferedAmount < MAX_UNSENT_BYTES) socket.send(pcm);
      },
      (sequence) => this.send({ type: "played", sequence }),
      () => this.finish("microphone"),
    );
    this.settleStart?.();
  }

  private send(message: Record<string, unknown>): void {
    if (this.socket?.readyState === 1) this.socket.send(JSON.stringify(message));
  }

  private finish(reason: CallEndReason): void {
    if (this.phase === "ended") return;
    const wasRunning = this.phase === "running";
    this.phase = "ended";
    clearTimeout(this.timer);
    this.audio.close();
    const socket = this.socket;
    if (socket !== undefined) {
      socket.onmessage = null;
      socket.onclose = null;
      socket.close();
    }
    if (wasRunning) this.options.onEnded?.(reason);
    else this.settleStart?.(new CallError(reason));
  }
}

/** The browser's own microphone and speaker. */
class BrowserCallAudio implements CallAudio {
  private context: AudioContext | undefined;
  private node: AudioWorkletNode | undefined;
  private stream: MediaStream | undefined;
  private closed = false;

  constructor(private readonly workletUrl: string | URL | undefined) {}

  async open(): Promise<void> {
    try {
      // Created before the first wait, while the click still counts as the person's wish.
      const context = new AudioContext();
      this.context = context;
      const resumed = context.resume();
      this.stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          // Gain control lifts a quiet room into the range of speech.
          autoGainControl: false,
        },
      });
      await context.audioWorklet.addModule(
        this.workletUrl ?? new URL("./call-worklet.js", import.meta.url),
      );
      await resumed;
      if (this.closed) return this.release();
      const node = new AudioWorkletNode(context, "conversation-call", {
        channelCount: 1,
        channelCountMode: "explicit",
        outputChannelCount: [1],
      });
      this.node = node;
      context.createMediaStreamSource(this.stream).connect(node).connect(context.destination);
    } catch (error) {
      this.close();
      throw error;
    }
  }

  begin(
    captureRate: number,
    onCapture: (pcm: ArrayBuffer) => void,
    onPlayed: (sequence: number) => void,
    onLost: () => void,
  ): void {
    if (this.node === undefined) return;
    for (const track of this.stream?.getTracks() ?? []) {
      if (track.readyState === "ended") return onLost();
      track.onended = onLost;
    }
    this.node.port.onmessage = (event: MessageEvent<WorkletReport>) => {
      if (event.data.type === "capture") onCapture(event.data.pcm);
      else onPlayed(event.data.sequence);
    };
    this.command({ type: "begin", rate: captureRate });
  }

  play(sequence: number, sampleRate: number, pcm: ArrayBuffer): void {
    this.command({ type: "play", sequence, rate: sampleRate, pcm }, [pcm]);
  }

  flush(): void {
    this.command({ type: "flush" });
  }

  close(): void {
    this.closed = true;
    this.release();
  }

  private release(): void {
    for (const track of this.stream?.getTracks() ?? []) track.stop();
    this.stream = undefined;
    this.node?.disconnect();
    if (this.node !== undefined) this.node.port.onmessage = null;
    this.node = undefined;
    if (this.context !== undefined && this.context.state !== "closed") void this.context.close();
    this.context = undefined;
  }

  private command(command: WorkletCommand, transfer: ArrayBuffer[] = []): void {
    this.node?.port.postMessage(command, transfer);
  }
}
