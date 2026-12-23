import assert from "node:assert/strict";
import test from "node:test";

import { CallAudioEngine, Resampler, type WorkletReport } from "../src/call-worklet.js";
import { CallClient, CallError, type CallAudio, type CallOptions } from "../src/call.js";

class FakeSocket {
  readyState = 0;
  bufferedAmount = 0;
  binaryType = "";
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string | ArrayBuffer }) => void) | null = null;
  onclose: (() => void) | null = null;
  sent: (Record<string, unknown> | ArrayBuffer)[] = [];
  closed = false;

  send(data: string | ArrayBuffer): void {
    this.sent.push(typeof data === "string" ? (JSON.parse(data) as Record<string, unknown>) : data);
  }

  close(): void {
    this.closed = true;
    this.readyState = 3;
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.();
  }

  say(message: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(message) });
  }

  sound(sequence: number, generation: number): void {
    const data = new ArrayBuffer(20);
    const view = new DataView(data);
    [sequence, generation, 24_000, 0].forEach((value, index) => view.setUint32(index * 4, value));
    this.onmessage?.({ data });
  }
}

class FakeAudio implements CallAudio {
  log: string[] = [];
  capture: ((pcm: ArrayBuffer) => void) | undefined;
  played: ((sequence: number) => void) | undefined;
  lose: (() => void) | undefined;
  refuse = false;
  opening: Promise<void> = Promise.resolve();

  async open(): Promise<void> {
    await this.opening;
    if (this.refuse) throw new Error("private browser words");
  }
  begin(
    rate: number,
    capture: (pcm: ArrayBuffer) => void,
    played: (sequence: number) => void,
    lose: () => void,
  ): void {
    this.log.push(`begin ${rate}`);
    this.capture = capture;
    this.played = played;
    this.lose = lose;
  }
  play(sequence: number, rate: number, pcm: ArrayBuffer): void {
    this.log.push(`play ${sequence} ${rate} ${pcm.byteLength}`);
  }
  flush(): void {
    this.log.push("flush");
  }
  close(): void {
    this.log.push("close");
  }
}

function setUp(options: Partial<CallOptions> = {}) {
  const socket = new FakeSocket();
  const audio = new FakeAudio();
  const events: unknown[][] = [];
  const note =
    (name: string) =>
    (...values: unknown[]): void => {
      events.push([name, ...values]);
    };
  const call = new CallClient({
    url: "wss://product.example/v1/call",
    ticket: "ticket-1",
    audio,
    createSocket: () => socket as unknown as WebSocket,
    onState: note("state"),
    onTranscript: note("transcript"),
    onAnswer: note("answer"),
    onAnswerEnd: note("answerEnd"),
    onAgentEvent: note("agentEvent"),
    onProblem: note("problem"),
    onEnded: note("ended"),
    ...options,
  });
  return { socket, audio, events, call };
}

const settled = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

async function running(options: Partial<CallOptions> = {}) {
  const parts = setUp(options);
  const started = parts.call.start();
  await settled();
  parts.socket.open();
  parts.socket.say({ type: "ready", call_id: "c", capture_rate: 16_000 });
  await started;
  parts.socket.sent = [];
  return parts;
}

test("a call starts with its ticket and reports what the server says", async () => {
  const { socket, audio, events, call } = setUp();
  const started = call.start();
  await settled();
  socket.open();
  assert.deepEqual(socket.sent, [{ type: "start", version: 1, ticket: "ticket-1" }]);
  socket.say({ type: "ready", call_id: "c", capture_rate: 16_000 });
  await started;
  assert.deepEqual(audio.log, ["begin 16000"]);

  socket.say({ type: "state", state: "hearing" });
  socket.say({ type: "transcript", text: "hello", final: true });
  socket.say({ type: "answer", turn: 1, delta: "Hi." });
  socket.say({ type: "answer_end", turn: 1, outcome: "completed" });
  socket.say({ type: "agent_event", event: { event: "confirmation_required" } });
  socket.say({ type: "problem", code: "speech" });
  socket.say({ type: "something_new" });
  socket.say({ type: "ended", reason: "idle" });
  socket.onclose?.();
  assert.deepEqual(events, [
    ["state", "hearing"],
    ["transcript", "hello", true],
    ["answer", 1, "Hi."],
    ["answerEnd", 1, "completed"],
    ["agentEvent", { event: "confirmation_required" }],
    ["problem", "speech"],
    ["ended", "idle"],
  ]);
  assert.ok(socket.closed);
  assert.equal(audio.log.at(-1), "close");
  await assert.rejects(call.start(), /one call/);
});

test("a flush empties the speaker, is confirmed, and drops late sound of that answer", async () => {
  const { socket, audio } = await running();
  audio.log = [];
  socket.sound(1, 4);
  audio.played?.(1);
  socket.say({ type: "flush", generation: 4 });
  socket.sound(2, 4);
  socket.sound(3, 5);
  assert.deepEqual(audio.log, ["play 1 24000 4", "flush", "play 3 24000 4"]);
  assert.deepEqual(socket.sent, [
    { type: "played", sequence: 1 },
    { type: "flushed", generation: 4 },
  ]);
});

test("nothing is sent while muted, and late sound is not queued behind a slow network", async () => {
  const { socket, audio, call } = await running();
  const pcm = new ArrayBuffer(640);
  audio.capture?.(pcm);
  call.setMuted(true);
  call.setMuted(true);
  audio.capture?.(pcm);
  call.setMuted(false);
  socket.bufferedAmount = 64_000;
  audio.capture?.(pcm);
  assert.deepEqual(socket.sent, [
    pcm,
    { type: "mute", muted: true },
    { type: "mute", muted: false },
  ]);
});

test("hanging up silences at once and ends when the server has let go", async () => {
  const { socket, audio, events, call } = await running();
  call.end();
  assert.equal(audio.log.at(-1), "close");
  assert.deepEqual(socket.sent, [{ type: "end" }]);
  assert.deepEqual(events, []);
  socket.say({ type: "ended", reason: "hangup" });
  assert.deepEqual(events, [["ended", "hangup"]]);
});

test("a lost connection ends the call once", async () => {
  const { socket, events } = await running();
  socket.onclose?.();
  assert.deepEqual(events, [["ended", "network"]]);
});

test("a call that cannot start rejects with the reason and releases the microphone", async () => {
  const refused = setUp();
  const started = refused.call.start();
  await settled();
  refused.socket.open();
  refused.socket.say({ type: "ended", reason: "busy" });
  await assert.rejects(started, (error) => error instanceof CallError && error.reason === "busy");
  assert.deepEqual(refused.audio.log, ["close"]);
  assert.deepEqual(refused.events, []);

  const denied = setUp();
  denied.audio.refuse = true;
  await assert.rejects(denied.call.start(), (error) => {
    return error instanceof CallError && error.reason === "microphone";
  });
  assert.deepEqual(denied.socket.sent, []);
});

test("an address the browser refuses fails the start and releases the microphone at once", async () => {
  const { audio, call } = setUp({
    createSocket: () => {
      throw new SyntaxError("private browser words");
    },
  });
  await assert.rejects(call.start(), (error) => {
    return error instanceof CallError && error.reason === "failed";
  });
  assert.deepEqual(audio.log, ["close"]);
});

test("losing the microphone ends the call and says so", async () => {
  const { socket, audio, events } = await running();
  audio.lose?.();
  assert.deepEqual(events, [["ended", "microphone"]]);
  assert.ok(socket.closed);
});

test("ending while the microphone question is open never opens a socket", async () => {
  let allow = (): void => {};
  const { audio, call, socket, events } = setUp();
  audio.opening = new Promise((resolve) => (allow = resolve));
  const started = call.start();
  call.end();
  allow();
  await assert.rejects(started, (error) => {
    return error instanceof CallError && error.reason === "hangup";
  });
  assert.equal(socket.onopen, null);
  assert.deepEqual(events, []);
});

function tone(frequency: number, rate: number, samples: number): Float32Array {
  return Float32Array.from({ length: samples }, (_, index) =>
    Math.sin((2 * Math.PI * frequency * index) / rate),
  );
}

function level(samples: Float32Array): number {
  const middle = samples.subarray(200, samples.length - 200);
  return Math.sqrt(middle.reduce((sum, sample) => sum + sample * sample, 0) / middle.length);
}

function resample(from: number, to: number, input: Float32Array, chunk: number): Float32Array {
  const resampler = new Resampler(from, to);
  const output: number[] = [];
  for (let at = 0; at < input.length; at += chunk) {
    output.push(...resampler.push(input.subarray(at, at + chunk)));
  }
  return Float32Array.from(output);
}

test("resampling keeps speech, removes what would fold back, and ignores chunk sizes", () => {
  for (const device of [44_100, 48_000]) {
    const speech = resample(device, 16_000, tone(1_000, device, device), 128);
    assert.ok(Math.abs(speech.length - 16_000) < 40, `${speech.length}`);
    assert.ok(Math.abs(level(speech) - Math.SQRT1_2) < 0.01, `${level(speech)}`);
    assert.ok(level(resample(device, 16_000, tone(12_000, device, device), 128)) < 0.01);
    const whole = resample(device, 16_000, tone(1_000, device, 4_096), 4_096);
    const pieces = resample(device, 16_000, tone(1_000, device, 4_096), 100);
    assert.equal(whole.length, pieces.length);
    whole.forEach((sample, index) => assert.ok(Math.abs(sample - pieces[index]!) < 1e-5));
  }
  const up = resample(24_000, 48_000, tone(1_000, 24_000, 24_000), 480);
  assert.ok(Math.abs(level(up) - Math.SQRT1_2) < 0.01);
});

test("the engine sends 20 ms of microphone at a time and reports sound once it was heard", () => {
  const reports: WorkletReport[] = [];
  const engine = new CallAudioEngine(48_000, (message) => reports.push(message));
  const output = new Float32Array(128);
  engine.process(tone(440, 48_000, 128), output);
  assert.equal(reports.length, 0, "nothing is captured before the call begins");

  engine.command({ type: "begin", rate: 16_000 });
  for (let block = 0; block < 100; block += 1) engine.process(tone(440, 48_000, 128), output);
  const chunks = reports.filter((report) => report.type === "capture");
  assert.equal(chunks.length, 13);
  assert.ok(chunks.every((chunk) => chunk.type === "capture" && chunk.pcm.byteLength === 640));

  reports.length = 0;
  const pcm = (): ArrayBuffer => new Int16Array(256).fill(16_384).buffer;
  engine.command({ type: "play", sequence: 7, rate: 48_000, pcm: pcm() });
  engine.command({ type: "play", sequence: 8, rate: 48_000, pcm: pcm() });
  engine.process(undefined, output);
  assert.equal(reports.length, 0);
  assert.equal(output[127], 0.5);
  engine.process(undefined, output);
  assert.deepEqual(reports, [{ type: "played", sequence: 7 }]);

  engine.command({ type: "flush" });
  output.fill(0);
  engine.process(undefined, output);
  assert.ok(output.every((sample) => sample === 0));
  assert.equal(reports.length, 1, "flushed sound is not reported as heard");
});
