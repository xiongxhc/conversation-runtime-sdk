import {
  RuntimeClient,
  type ConversationContextExchange,
  type MemoryCursor,
  type MemoryExtractedSummary,
  type MemoryInspection,
  type MemoryPage,
  type PersonaState,
  type RuntimeEvent,
  type RuntimeFailure,
  type RuntimeStatus,
  type RuntimeTransport,
  type RuntimeTurn,
  type VoiceSession as RuntimeVoiceSession,
  type VoiceSessionEvent,
} from "conversation-runtime/browser";

export type ConversationTurnState = {
  turnId: bigint;
  transcript: string;
  response: string;
  state: "streaming" | "completed" | "cancelled" | "failed";
  failure: RuntimeFailure | undefined;
};

export type CarriedConversationContext = {
  sourceId: string;
  sourceTitle: string;
  operationId: string;
  exchanges: readonly ConversationContextExchange[];
  bytes: number;
};

export type ConversationContinuationState = {
  inProgress: boolean;
  carriedContext?: CarriedConversationContext;
};

export type ConversationSessionState = {
  phase: "ready" | "streaming" | "failed" | "closed";
  status: RuntimeStatus;
  turns: readonly ConversationTurnState[];
  activeTurn: ConversationTurnState | undefined;
  continuation: ConversationContinuationState;
  voice: VoiceSessionState;
  error: Error | undefined;
};

export type VoiceSessionState = {
  availability: "unavailable" | "configured";
  session: "idle" | "starting" | "active" | "stopping" | "error";
  capture: "stopped" | "starting" | "listening" | "pausing" | "paused" | "resuming";
  visual:
    | "idle"
    | "requesting_permission"
    | "listening"
    | "thinking"
    | "speaking"
    | "interrupted"
    | "paused"
    | "error";
  sessionId?: bigint;
  devices?: {
    inputLabel: string;
    outputLabel: string;
  };
  lastHeardTranscript?: string;
  partialTranscript: string;
  error?: RuntimeFailure;
};

type SessionListener = (state: ConversationSessionState) => void;

const voiceCleanupTimeoutMs = 2_000;
const lastHeardTranscriptCharacters = 160;
/** The player holds back this much sound at most. Nothing reports the end of a reply being spoken. */
const playbackTailMs = 2_000;
/** Words follow a sound within this time, or it was only a noise. */
const noWordsMs = 3_000;

/** The runtime sends something off this Mac, or does not say that it does not. */
export class NotLocalOnlyError extends Error {}

export class ConversationSession {
  private readonly listeners = new Set<SessionListener>();
  private readonly turns: ConversationTurnState[] = [];
  private activeTurn: ConversationTurnState | undefined;
  private activeTurnSource: "typed" | "voice" | undefined;
  private closePromise: Promise<void> | undefined;
  private continuationInProgress = false;
  private carriedContext: CarriedConversationContext | undefined;
  private error: Error | undefined;
  private phase: ConversationSessionState["phase"] = "ready";
  private startPending = false;
  private voice: VoiceSessionState;
  private voiceSession: RuntimeVoiceSession | undefined;
  private voiceStartPromise: Promise<void> | undefined;
  private voiceEventsPromise: Promise<void> | undefined;
  private voiceStopPromise: Promise<void> | undefined;
  private resting: ReturnType<typeof setTimeout> | undefined;

  private constructor(
    private readonly client: RuntimeClient,
    private readonly status: RuntimeStatus,
  ) {
    this.voice = initialVoiceState(status);
    this.unsubscribeUnexpectedFailure = client.onUnexpectedFailure((error) => this.fail(error));
  }

  private readonly unsubscribeUnexpectedFailure: () => void;

  static async connect(transport: RuntimeTransport): Promise<ConversationSession> {
    const client = await RuntimeClient.connect(transport);
    try {
      const status = await client.status();
      validateLocalStatus(status);
      return new ConversationSession(client, status);
    } catch (error) {
      await client.close().catch(() => undefined);
      throw error;
    }
  }

  get state(): ConversationSessionState {
    return {
      phase: this.phase,
      status: this.status,
      turns: this.turns.map(copyTurn),
      activeTurn: this.activeTurn ? copyTurn(this.activeTurn) : undefined,
      continuation: {
        inProgress: this.continuationInProgress,
        ...(this.carriedContext
          ? { carriedContext: copyCarriedContext(this.carriedContext) }
          : {}),
      },
      voice: { ...this.voice },
      error: this.error,
    };
  }

  subscribe(listener: SessionListener): () => void {
    this.listeners.add(listener);
    this.notifyListener(listener, this.state);
    return () => this.listeners.delete(listener);
  }

  async send(transcript: string): Promise<bigint> {
    this.ensureReady();
    this.startPending = true;
    let turn: RuntimeTurn;
    try {
      turn = await this.client.startTurn(transcript);
    } catch (error) {
      const failure = asError(error);
      this.error = failure;
      this.publish();
      throw failure;
    } finally {
      this.startPending = false;
    }
    const state: ConversationTurnState = {
      turnId: turn.turnId,
      transcript,
      response: "",
      state: "streaming",
      failure: undefined,
    };
    this.turns.push(state);
    this.activeTurn = state;
    this.activeTurnSource = "typed";
    this.phase = "streaming";
    this.publish();
    void this.consumeTurn(state, turn.events);
    return turn.turnId;
  }

  async continueWithSeed(context: CarriedConversationContext): Promise<void> {
    this.ensureReady();
    if (!this.isVoiceIdle()) {
      throw new Error("voice session is not idle");
    }
    const snapshot = copyCarriedContext(context);
    this.continuationInProgress = true;
    this.publish();
    try {
      await this.client.seedConversationContext(snapshot.exchanges, snapshot.operationId);
      this.turns.length = 0;
      this.activeTurn = undefined;
      this.activeTurnSource = undefined;
      this.carriedContext = snapshot;
    } finally {
      this.continuationInProgress = false;
      this.publish();
    }
  }

  async listMemories(cursor: MemoryCursor | null = null): Promise<MemoryPage> {
    this.ensureMemoryReady();
    return this.client.listMemories(cursor);
  }

  async inspectMemory(memoryId: bigint): Promise<MemoryInspection> {
    this.ensureMemoryReady();
    return this.client.inspectMemory(memoryId);
  }

  async approveMemory(memoryId: bigint, expectedRevision: bigint): Promise<MemoryInspection> {
    this.ensureMemoryReady();
    return this.client.approveMemory(memoryId, expectedRevision);
  }

  async deleteMemory(memoryId: bigint, expectedRevision: bigint): Promise<bigint> {
    this.ensureMemoryReady();
    return this.client.deleteMemory(memoryId, expectedRevision);
  }

  onMemoryExtracted(listener: (summary: MemoryExtractedSummary) => void): () => void {
    return this.client.onMemoryExtracted(listener);
  }

  async getPersona(): Promise<PersonaState> {
    this.ensurePersonaReady();
    return this.client.getPersona();
  }

  async updatePersona(persona: PersonaState): Promise<PersonaState> {
    this.ensurePersonaReady();
    return this.client.updatePersona(persona);
  }

  async interrupt(): Promise<void> {
    const activeTurn = this.activeTurn;
    if (!activeTurn) {
      throw new Error("no active turn to interrupt");
    }
    if (this.activeTurnSource === "voice") {
      // The gateway interrupts typed turns only; a spoken reply ends with its voice session.
      await this.stopVoice();
      return;
    }
    await this.client.interrupt(activeTurn.turnId);
  }

  startVoice(): Promise<void> {
    try {
      this.ensureReady();
    } catch (error) {
      return Promise.reject(asError(error));
    }
    if (this.voice.availability === "unavailable") {
      return Promise.reject(new Error("voice is not configured for this runtime"));
    }
    if (this.voiceSession || this.voiceStartPromise || this.voiceStopPromise) {
      return Promise.reject(new Error("a voice session is already active"));
    }
    this.voice = {
      ...this.voice,
      session: "starting",
      capture: "starting",
      visual: "requesting_permission",
      devices: undefined,
      lastHeardTranscript: undefined,
      partialTranscript: "",
      error: undefined,
    };
    this.publish();
    const pending = this.openVoiceSession();
    const tracked = pending.finally(() => {
      if (this.voiceStartPromise === tracked) {
        this.voiceStartPromise = undefined;
      }
    });
    this.voiceStartPromise = tracked;
    return tracked;
  }

  private async openVoiceSession(): Promise<void> {
    try {
      const voiceSession = await this.client.startVoiceSession();
      this.voiceSession = voiceSession;
      const consuming = this.consumeVoice(voiceSession);
      const tracked = consuming.finally(() => {
        if (this.voiceEventsPromise === tracked) {
          this.voiceEventsPromise = undefined;
        }
      });
      this.voiceEventsPromise = tracked;
    } catch (error) {
      if (!this.closePromise) {
        this.voice = {
          ...this.voice,
          session: "error",
          capture: "stopped",
          visual: "error",
        };
        this.publish();
      }
      throw asError(error);
    }
  }

  stopVoice(): Promise<void> {
    if (this.voiceStopPromise) {
      return this.voiceStopPromise;
    }
    const pendingStart = this.voiceStartPromise;
    const previousSession = this.voice.session;
    if (!this.voiceSession && !pendingStart) {
      return Promise.resolve();
    }
    this.voice = { ...this.voice, session: "stopping", partialTranscript: "" };
    this.publish();
    this.voiceStopPromise = (async () => {
      await pendingStart?.catch(() => undefined);
      const voiceSession = this.voiceSession;
      if (!voiceSession) {
        return;
      }
      try {
        await voiceSession.stop();
      } catch (error) {
        if (
          !this.closePromise &&
          this.voiceSession === voiceSession &&
          this.voice.session === "stopping"
        ) {
          this.voice = {
            ...this.voice,
            session: this.voice.sessionId === undefined ? previousSession : "active",
          };
          this.publish();
        }
        throw asError(error);
      }
      await this.voiceEventsPromise;
    })().finally(() => {
      this.voiceStopPromise = undefined;
    });
    return this.voiceStopPromise;
  }

  async pauseVoiceCapture(): Promise<void> {
    const voiceSession = this.requireVoiceSession();
    const previous = this.voice.capture;
    this.voice = { ...this.voice, capture: "pausing" };
    this.publish();
    try {
      await voiceSession.pauseCapture();
    } catch (error) {
      this.voice = { ...this.voice, capture: previous };
      this.publish();
      throw asError(error);
    }
  }

  async resumeVoiceCapture(): Promise<void> {
    const voiceSession = this.requireVoiceSession();
    const previous = this.voice.capture;
    this.voice = { ...this.voice, capture: "resuming" };
    this.publish();
    try {
      await voiceSession.resumeCapture();
    } catch (error) {
      this.voice = { ...this.voice, capture: previous };
      this.publish();
      throw asError(error);
    }
  }

  close(): Promise<void> {
    if (this.activeConversationWork() === "continuation") {
      return Promise.reject(new Error("continuation is in progress"));
    }
    if (this.closePromise) {
      return this.closePromise;
    }
    this.closePromise = this.closeSession();
    return this.closePromise;
  }

  private async closeSession(): Promise<void> {
    clearTimeout(this.resting);
    await withTimeout(this.stopVoice(), voiceCleanupTimeoutMs);
    if (this.phase !== "failed") this.phase = "closed";
    this.activeTurn = undefined;
    this.activeTurnSource = undefined;
    this.voice = {
      ...this.voice,
      session: "idle",
      capture: "stopped",
      visual: "idle",
      sessionId: undefined,
      devices: undefined,
      lastHeardTranscript: undefined,
      partialTranscript: "",
    };
    this.unsubscribeUnexpectedFailure();
    this.publish();
    await this.client.close();
  }

  private async consumeTurn(
    state: ConversationTurnState,
    events: AsyncIterable<RuntimeEvent>,
  ): Promise<void> {
    try {
      for await (const event of events) {
        this.applyEvent(state, event);
      }
    } catch (error) {
      this.fail(asError(error));
    }
  }

  private applyEvent(state: ConversationTurnState, event: RuntimeEvent): void {
    if (this.phase === "closed" || this.phase === "failed") {
      return;
    }
    switch (event.type) {
      case "text_delta":
        state.response += event.delta;
        break;
      case "text_completed":
        state.response = event.text;
        break;
      case "speech_started":
        if (this.voiceSession) {
          this.voice = { ...this.voice, visual: "speaking" };
        }
        break;
      case "turn_completed":
        state.state = "completed";
        this.finishTurn(state);
        break;
      case "turn_cancelled":
        state.state = "cancelled";
        this.finishTurn(state);
        break;
      case "turn_failed":
        state.state = "failed";
        state.failure = event.error;
        this.finishTurn(state);
        break;
      default:
        return;
    }
    this.publish();
  }

  private async consumeVoice(voiceSession: RuntimeVoiceSession): Promise<void> {
    try {
      for await (const event of voiceSession.events()) {
        this.applyVoiceEvent(event);
      }
    } catch (error) {
      if (!this.closePromise) {
        this.fail(asError(error));
      }
    } finally {
      if (this.voiceSession === voiceSession) {
        this.voiceSession = undefined;
      }
    }
  }

  private applyVoiceEvent(event: VoiceSessionEvent): void {
    if (this.phase === "closed" || this.phase === "failed") {
      return;
    }
    switch (event.type) {
      case "voice_session_started":
        this.voice = {
          ...this.voice,
          session: this.voiceStopPromise ? "stopping" : "active",
          capture: "listening",
          visual: "listening",
          sessionId: event.sessionId,
          error: undefined,
        };
        break;
      case "voice_device_status":
        this.voice = {
          ...this.voice,
          devices: {
            inputLabel: event.inputLabel,
            outputLabel: event.outputLabel,
          },
        };
        break;
      case "voice_capture_paused":
        this.voice = { ...this.voice, capture: "paused", visual: this.unlessSpeaking("paused") };
        break;
      case "voice_capture_resumed":
        this.voice = { ...this.voice, capture: "listening", visual: this.unlessSpeaking("listening") };
        break;
      case "voice_activity":
        if (!this.voice.error) {
          if (
            event.activity.type === "speech_started"
            || event.activity.type === "speech_continued"
            || event.activity.type === "capture_discontinuity"
          ) {
            this.voice = { ...this.voice, visual: "listening" };
          } else {
            this.voice = { ...this.voice, visual: "thinking" };
            // A noise ends without words, and then no answer is coming.
            this.restAfter(noWordsMs);
          }
        }
        break;
      case "voice_transcript_partial":
        this.voice = {
          ...this.voice,
          lastHeardTranscript: diagnosticExcerpt(event.text),
          partialTranscript: event.text,
          visual: "listening",
          error: undefined,
        };
        break;
      case "voice_transcript_final":
        this.voice = {
          ...this.voice,
          lastHeardTranscript: undefined,
          partialTranscript: "",
          visual: "thinking",
          error: undefined,
        };
        if (event.turnId !== null) {
          this.beginTurn(event.turnId, event.text);
        }
        break;
      case "voice_barge_in":
        this.voice = { ...this.voice, visual: "interrupted" };
        break;
      case "voice_turn_event": {
        const state = this.activeTurn;
        if (!state || state.turnId !== event.generationId) {
          this.fail(new Error("voice runtime event did not match the active turn"));
          return;
        }
        this.applyEvent(state, event.event);
        return;
      }
      case "voice_playback":
        if (event.state === "rendered") {
          this.voice = { ...this.voice, visual: "speaking" };
        } else if (event.state === "flushed") {
          this.voice = { ...this.voice, visual: "listening" };
        }
        break;
      case "voice_session_failed":
        this.voice = {
          ...this.voice,
          session: event.recovery === "new_session" ? "error" : "active",
          capture: event.recovery === "new_session" ? "stopped" : this.voice.capture,
          visual: "error",
          partialTranscript: "",
          error: event.error,
        };
        if (event.recovery === "new_session") {
          if (this.activeTurn && this.activeTurnSource === "voice") {
            const activeTurn = this.activeTurn;
            activeTurn.state = "failed";
            activeTurn.failure = event.error;
            this.finishTurn(activeTurn);
          }
          this.voiceSession = undefined;
          this.voice = { ...this.voice, sessionId: undefined, devices: undefined };
        }
        break;
      case "voice_session_ended":
        this.voiceSession = undefined;
        this.voice = {
          ...this.voice,
          session: "idle",
          capture: "stopped",
          visual: "idle",
          sessionId: undefined,
          devices: undefined,
          lastHeardTranscript: undefined,
          partialTranscript: "",
          error: undefined,
        };
        break;
      case "voice_timing":
        return;
    }
    this.publish();
  }

  private beginTurn(turnId: bigint, transcript: string): void {
    if (this.activeTurn || this.startPending) {
      this.fail(new Error("voice transcript arrived while another turn was active"));
      return;
    }
    const state: ConversationTurnState = {
      turnId,
      transcript,
      response: "",
      state: "streaming",
      failure: undefined,
    };
    this.turns.push(state);
    this.activeTurn = state;
    this.activeTurnSource = "voice";
    this.phase = "streaming";
  }

  private finishTurn(state: ConversationTurnState): void {
    if (this.activeTurn !== state) {
      return;
    }
    if (this.activeTurnSource === "voice") this.restAfter(playbackTailMs);
    this.activeTurn = undefined;
    this.activeTurnSource = undefined;
    this.phase = "ready";
  }

  /** A reply goes on being spoken while the microphone is muted or turned on again. */
  private unlessSpeaking(visual: "paused" | "listening"): VoiceSessionState["visual"] {
    return this.voice.visual === "speaking" ? "speaking" : visual;
  }

  private restAfter(delayMs: number): void {
    clearTimeout(this.resting);
    this.resting = setTimeout(() => this.rest(), delayMs);
  }

  /** Back to listening once nothing is being answered or spoken any more. */
  private rest(): void {
    const busy = this.voice.visual === "speaking" || this.voice.visual === "thinking";
    if (!busy || this.activeTurn) {
      return;
    }
    this.voice = { ...this.voice, visual: this.voice.capture === "paused" ? "paused" : "listening" };
    this.publish();
  }

  private ensureReady(): void {
    this.ensureOpen();
    const activeWork = this.activeConversationWork();
    if (activeWork === "continuation") {
      throw new Error("continuation is in progress");
    }
    if (activeWork === "turn") {
      throw new Error("a conversation turn is already active");
    }
  }

  private activeConversationWork(): "turn" | "continuation" | undefined {
    if (this.continuationInProgress) {
      return "continuation";
    }
    if (this.activeTurn || this.startPending) {
      return "turn";
    }
    return undefined;
  }

  private isVoiceIdle(): boolean {
    return (
      (this.voice.session === "idle" || this.voice.session === "error")
      && this.voice.capture === "stopped"
      && this.voiceSession === undefined
      && this.voiceStartPromise === undefined
      && this.voiceEventsPromise === undefined
      && this.voiceStopPromise === undefined
    );
  }

  private ensureOpen(): void {
    if (this.phase === "failed") {
      throw this.error ?? new Error("conversation session failed");
    }
    if (this.phase === "closed" || this.closePromise) {
      throw new Error("conversation session is closed");
    }
  }

  private requireVoiceSession(): RuntimeVoiceSession {
    this.ensureOpen();
    if (!this.voiceSession) {
      throw new Error("no active voice session");
    }
    return this.voiceSession;
  }

  private ensureMemoryReady(): void {
    if (this.phase === "streaming") {
      throw new Error("finish or stop the active response before inspecting memory");
    }
    if (this.phase === "closed") {
      throw new Error("conversation session is closed");
    }
    if (this.phase === "failed") {
      throw this.error ?? new Error("conversation session failed");
    }
  }

  private ensurePersonaReady(): void {
    if (this.activeConversationWork() === "continuation") {
      throw new Error("continuation is in progress");
    }
    if (this.phase === "streaming") {
      throw new Error("finish or stop the active response before changing persona");
    }
    if (this.phase === "closed") {
      throw new Error("conversation session is closed");
    }
    if (this.phase === "failed") {
      throw this.error ?? new Error("conversation session failed");
    }
  }

  private fail(error: Error): void {
    if (this.phase === "closed" || this.phase === "failed") {
      return;
    }
    if (this.activeTurn) {
      this.activeTurn.state = "failed";
    }
    this.activeTurn = undefined;
    this.error = error;
    this.phase = "failed";
    this.voice = {
      ...this.voice,
      session: "error",
      capture: "stopped",
      visual: "error",
      partialTranscript: "",
    };
    this.publish();
    // Nothing can use the gateway any more, and it may still hold the microphone.
    this.closePromise ??= this.closeSession();
    void this.closePromise.catch(() => undefined);
  }

  private publish(): void {
    const state = this.state;
    for (const listener of this.listeners) {
      this.notifyListener(listener, state);
    }
  }

  private notifyListener(listener: SessionListener, state: ConversationSessionState): void {
    try {
      listener(state);
    } catch {
      return;
    }
  }
}

function validateLocalStatus(status: RuntimeStatus): void {
  const value = status as unknown as {
    privacyMode: unknown;
    languageLocation: unknown;
    telemetryEnabled: unknown;
  };
  if (
    value.privacyMode !== "local_only" ||
    value.languageLocation !== "local" ||
    value.telemetryEnabled !== false
  ) {
    throw new NotLocalOnlyError("runtime must report a local-only status");
  }
}

function copyTurn(turn: ConversationTurnState): ConversationTurnState {
  return { ...turn };
}

function copyCarriedContext(context: CarriedConversationContext): CarriedConversationContext {
  return {
    ...context,
    exchanges: context.exchanges.map((exchange) => ({ ...exchange })),
  };
}

function initialVoiceState(status: RuntimeStatus): VoiceSessionState {
  return {
    availability: status.capabilities.some((capability) => capability === "voice_session")
      ? "configured"
      : "unavailable",
    session: "idle",
    capture: "stopped",
    visual: "idle",
    partialTranscript: "",
  };
}

function diagnosticExcerpt(transcript: string): string {
  return [...transcript].slice(0, lastHeardTranscriptCharacters).join("");
}

function asError(value: unknown): Error {
  return value instanceof Error ? value : new Error("runtime session failed");
}

async function withTimeout(promise: Promise<void>, timeoutMs: number): Promise<void> {
  let timeout: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    promise.catch(() => undefined),
    new Promise<void>((resolve) => {
      timeout = setTimeout(resolve, timeoutMs);
    }),
  ]);
  if (timeout !== undefined) {
    clearTimeout(timeout);
  }
}
