import { render, screen, waitFor } from "@testing-library/react";
import { expect, vi } from "vitest";
import {
  CommandRejectedError,
  type MemoryCursor,
  type MemoryExtractedSummary,
  type MemoryInspection,
  type MemoryPage,
  type PersonaState,
} from "conversation-runtime/browser";

import { App, type AppProps, type DesktopSession } from "../src/App.js";
import type {
  ContinuationState,
  ConversationHistory,
  ConversationHistoryStore,
  ConversationHistoryWrite,
  ConversationSummary,
  HistoryRevision,
  PreparedContinuation,
} from "../src/history/conversation-history.js";
import { setupStorageKey } from "../src/preferences/setup.js";
import type { ConversationSessionState } from "../src/runtime/conversation-session.js";
import type { RuntimeSetupClient } from "../src/runtime/runtime-setup.js";
import type { RuntimePaths } from "../src/runtime/tauri-transport.js";

export const savedPaths: RuntimePaths = { gatewayPath: "/app/gateway", configPath: "/app/runtime.toml" };

/** The app as it starts for someone who has set it up before. */
export function renderApp({
  connectSession,
  historyStore = new FakeHistoryStore(),
  session = new FakeSession(localState()),
  setupClient = fakeSetupClient(),
  storage = memoryStorage(),
}: Partial<AppProps> & { session?: DesktopSession; storage?: Storage } = {}) {
  storage.setItem(setupStorageKey, JSON.stringify({ version: 1, ...savedPaths }));
  const connect = vi.fn(connectSession ?? (async () => session));
  const view = render(
    <App connectSession={connect} historyStore={historyStore} setupClient={setupClient} storage={storage} />,
  );
  return { ...view, connect, storage };
}

/** Connected, with past chats settled, so that everything can start. */
export async function ready() {
  await screen.findByLabelText("Message");
  await waitFor(() => expect(screen.queryAllByText("Your chats are still loading.")).toHaveLength(0));
}

export function button(name: string | RegExp): HTMLButtonElement {
  return screen.getByRole("button", { name });
}

export function isOff(name: string | RegExp): boolean {
  const element = button(name);
  return element.disabled || element.getAttribute("aria-disabled") === "true";
}

export function message(): HTMLTextAreaElement {
  return screen.getByLabelText<HTMLTextAreaElement>("Message");
}

export function fakeSetupClient(models: string[] = ["first-local", "second-local"]) {
  return {
    discoverModels: vi.fn(async () => models),
    checkLatency: vi.fn(async () => ({ firstDeltaMs: 420, totalMs: 1_310 })),
    cancelLatencyCheck: vi.fn(async () => undefined),
    prepareConnection: vi.fn(async () => savedPaths),
  } satisfies RuntimeSetupClient;
}

export class FakeSession implements DesktopSession {
  state: ConversationSessionState;
  readonly close = vi.fn(async () => undefined);
  readonly continueWithSeed = vi.fn<DesktopSession["continueWithSeed"]>(async (context) => {
    this.emit({
      ...this.state,
      activeTurn: undefined,
      continuation: {
        inProgress: false,
        carriedContext: {
          ...context,
          exchanges: context.exchanges.map((exchange) => ({ ...exchange })),
        },
      },
      turns: [],
    });
  });
  readonly interrupt = vi.fn(async () => undefined);
  readonly inspectMemory = vi.fn<(memoryId: bigint) => Promise<MemoryInspection>>();
  readonly approveMemory = vi.fn<DesktopSession["approveMemory"]>();
  readonly deleteMemory = vi.fn<DesktopSession["deleteMemory"]>();
  readonly onMemoryExtracted = vi.fn((listener: (summary: MemoryExtractedSummary) => void) => {
    this.memoryExtractedListeners.add(listener);
    return () => this.memoryExtractedListeners.delete(listener);
  });
  readonly listMemories = vi.fn<(cursor?: MemoryCursor | null) => Promise<MemoryPage>>(
    async () => ({ records: [], nextCursor: null }),
  );
  readonly getPersona = vi.fn<() => Promise<PersonaState>>();
  readonly updatePersona = vi.fn<(persona: PersonaState) => Promise<PersonaState>>();
  readonly pauseVoiceCapture = vi.fn(async () => undefined);
  readonly resumeVoiceCapture = vi.fn(async () => undefined);
  readonly send = vi.fn(async () => 1n);
  readonly startVoice = vi.fn(async () => undefined);
  readonly stopVoice = vi.fn(async () => undefined);
  private readonly listeners = new Set<(state: ConversationSessionState) => void>();
  private readonly memoryExtractedListeners = new Set<(summary: MemoryExtractedSummary) => void>();

  constructor(state: ConversationSessionState) {
    this.state = state;
  }

  subscribe(listener: (state: ConversationSessionState) => void) {
    this.listeners.add(listener);
    listener(this.state);
    return () => this.listeners.delete(listener);
  }

  emit(state: ConversationSessionState) {
    this.state = state;
    for (const listener of this.listeners) listener(state);
  }

  emitMemoryExtracted(summary: MemoryExtractedSummary) {
    for (const listener of this.memoryExtractedListeners) listener(summary);
  }
}

export class FakeHistoryStore implements ConversationHistoryStore {
  readonly deleted: string[] = [];
  readonly deleteArguments: { id: string; revision: HistoryRevision }[] = [];
  readonly operations: string[] = [];
  readonly saved: ConversationHistory[] = [];
  readonly continuationStates: {
    id: string;
    revision: HistoryRevision;
    state: ContinuationState;
  }[] = [];
  private readonly conversations = new Map<string, ConversationHistory>();
  private nextList: ReturnType<typeof deferred<void>> | undefined;
  private nextSave: ReturnType<typeof deferred<void>> | undefined;
  private deleteFailure: Error | undefined;
  private prepareFailure: Error | undefined;
  private failingSaves = 0;
  private nextDelete: ReturnType<typeof deferred<void>> | undefined;
  private continuationSequence = 0;

  constructor(initial: ConversationHistory[] = []) {
    for (const conversation of initial) {
      this.conversations.set(conversation.id, conversation);
    }
  }

  readonly reveal = vi.fn(async () => undefined);

  async list(): Promise<ConversationSummary[]> {
    const pendingList = this.nextList;
    this.nextList = undefined;
    await pendingList?.promise;
    return [...this.conversations.values()]
      .sort((left, right) => right.updatedAtMs - left.updatedAtMs)
      .map(({ turns: _turns, ...summary }) => summary);
  }

  async get(id: string) {
    return this.conversations.get(id);
  }

  async save(
    write: ConversationHistoryWrite,
    expectedRevision?: HistoryRevision,
  ) {
    const pendingSave = this.nextSave;
    this.nextSave = undefined;
    await pendingSave?.promise;
    if (this.failingSaves > 0) {
      this.failingSaves -= 1;
      throw new Error("conversation history database operation failed");
    }
    if (write.turns.length > 512) throw new Error("conversation history turn count is invalid");
    const existing = this.conversations.get(write.id);
    if (existing && existing.revision !== expectedRevision) {
      throw new Error("conversation history revision conflict");
    }
    if (!existing && expectedRevision !== undefined) {
      throw new Error("conversation history was not found");
    }
    const revision = existing ? `${BigInt(existing.revision) + 1n}` : "1";
    const conversation = { ...write, revision };
    this.saved.push(conversation);
    this.operations.push(`save:${conversation.id}`);
    this.conversations.set(conversation.id, conversation);
    return { revision };
  }

  async delete(id: string, expectedRevision: HistoryRevision) {
    const pendingDelete = this.nextDelete;
    this.nextDelete = undefined;
    await pendingDelete?.promise;
    if (this.deleteFailure) {
      const failure = this.deleteFailure;
      this.deleteFailure = undefined;
      throw failure;
    }
    const conversation = this.conversations.get(id);
    if (!conversation) throw new Error("conversation history was not found");
    if (conversation.revision !== expectedRevision) {
      throw new Error("conversation history revision conflict");
    }
    this.deleted.push(id);
    this.deleteArguments.push({ id, revision: expectedRevision });
    this.operations.push(`delete:${id}`);
    this.conversations.delete(id);
  }

  async prepareContinuation(
    sourceId: string,
    expectedRevision: HistoryRevision,
  ): Promise<PreparedContinuation> {
    if (this.prepareFailure) {
      const failure = this.prepareFailure;
      this.prepareFailure = undefined;
      throw failure;
    }
    const source = this.conversations.get(sourceId);
    if (!source) throw new Error("conversation history was not found");
    if (source.revision !== expectedRevision) {
      throw new Error("conversation history revision conflict");
    }
    this.continuationSequence += 1;
    const branchId = `continued-${this.continuationSequence}`;
    const operationId = `continuation-operation-${this.continuationSequence}`;
    const eligible = source.turns.filter((turn) =>
      turn.state === "completed"
      && turn.transcript.trim().length > 0
      && turn.response.trim().length > 0);
    const seed = eligible.slice(-16).map((turn) => ({
      user: turn.transcript,
      assistant: turn.response,
    }));
    const branch: ConversationHistory = {
      id: branchId,
      title: `Continued: ${source.title}`,
      createdAtMs: source.updatedAtMs + 1,
      updatedAtMs: source.updatedAtMs + 1,
      revision: "1",
      continuedFromId: source.id,
      continuationOperationId: operationId,
      continuationState: "preparing",
      turns: seed.map((exchange, index) => ({
        turnId: `${index + 1}`,
        transcript: exchange.user,
        response: exchange.assistant,
        state: "completed",
        failureMessage: null,
        origin: "continued_context",
      })),
    };
    this.operations.push(`prepare:${sourceId}`);
    this.conversations.set(branch.id, branch);
    return { branch, operationId, seed };
  }

  async setContinuationState(
    branchId: string,
    expectedRevision: HistoryRevision,
    state: ContinuationState,
  ) {
    const branch = this.conversations.get(branchId);
    if (!branch) throw new Error("conversation history was not found");
    if (branch.continuationState === state) {
      const repeatedPreviousRevision = `${BigInt(expectedRevision) + 1n}` === branch.revision;
      if (branch.revision === expectedRevision || repeatedPreviousRevision) {
        return { revision: branch.revision };
      }
      throw new Error("conversation history revision conflict");
    }
    if (branch.revision !== expectedRevision) {
      throw new Error("conversation history revision conflict");
    }
    const revision = `${BigInt(branch.revision) + 1n}`;
    const updated = { ...branch, continuationState: state, revision };
    this.conversations.set(branchId, updated);
    this.continuationStates.push({ id: branchId, revision: expectedRevision, state });
    this.operations.push(`state:${branchId}:${state}`);
    return { revision };
  }

  pauseNextSave() {
    this.nextSave = deferred<void>();
    return this.nextSave;
  }

  pauseNextDelete() {
    this.nextDelete = deferred<void>();
    return this.nextDelete;
  }

  pauseNextList() {
    this.nextList = deferred<void>();
    return this.nextList;
  }

  failNextDelete(error = new Error("conversation history database operation failed")) {
    this.deleteFailure = error;
  }

  failNextSaves(count: number) {
    this.failingSaves = count;
  }

  failNextPrepare(error: Error) {
    this.prepareFailure = error;
  }
}

export function memoryState(
  overrides: Partial<ConversationSessionState> = {},
): ConversationSessionState {
  return localState({
    status: {
      ...localState().status,
      memoryEnabled: true,
      memoryLocation: "local",
      capabilities: [
        "text",
        "persona_control",
        "memory_inspection",
        "memory_mutation",
      ],
    },
    ...overrides,
  });
}

export function localState(
  overrides: Partial<ConversationSessionState> = {},
): ConversationSessionState {
  const state: ConversationSessionState = {
    phase: "ready",
    status: {
      profile: "offline",
      transport: "stdio",
      privacyMode: "local_only",
      languageLocation: "local",
      modelId: "local-model",
      memoryEnabled: false,
      memoryLocation: null,
      telemetryEnabled: false,
      capabilities: ["text", "persona_control"],
      components: [{ kind: "language_model", executionLocation: "local", providerLabel: "Local language" }],
    },
    turns: [],
    activeTurn: undefined,
    continuation: { inProgress: false },
    voice: {
      availability: "unavailable",
      session: "idle",
      capture: "stopped",
      visual: "idle",
      partialTranscript: "",
    },
    error: undefined,
  };
  return {
    ...state,
    ...overrides,
    continuation: overrides.continuation ?? state.continuation,
  };
}

export function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() {
      return values.size;
    },
    clear() {
      values.clear();
    },
    getItem(key) {
      return values.get(key) ?? null;
    },
    key(index) {
      return [...values.keys()][index] ?? null;
    },
    removeItem(key) {
      values.delete(key);
    },
    setItem(key, value) {
      values.set(key, value);
    },
  };
}

export function deferred<T>() {
  let resolvePromise!: (value: T) => void;
  let rejectPromise!: (error: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => {
    resolvePromise = resolve;
    rejectPromise = reject;
  });
  return { promise, reject: rejectPromise, resolve: resolvePromise };
}

export function personaState(overrides: Partial<PersonaState> = {}): PersonaState {
  return {
    mode: "companionship",
    warmth: 70,
    humor: 40,
    teasing: 15,
    initiative: 55,
    directness: 60,
    intimacy: 25,
    verbosity: 45,
    followUpFrequency: 35,
    ...overrides,
  };
}

export function conversationTurn(
  turnId: bigint,
  transcript: string,
  response: string,
  state: "streaming" | "completed" | "cancelled" = "completed",
): ConversationSessionState["turns"][number] {
  return { turnId, transcript, response, state, failure: undefined };
}

export function continuationReadyState(
  overrides: Partial<ConversationSessionState> = {},
): ConversationSessionState {
  const base = localState();
  return localState({
    status: {
      ...base.status,
      capabilities: ["text", "persona_control", "conversation_context_seed"],
      lastContextSeedOperationId: null,
    },
    ...overrides,
  });
}

export function storedTurn(
  turnId: string,
  transcript: string,
  response: string,
  state: "streaming" | "completed" | "cancelled" | "failed",
) {
  return {
    turnId,
    transcript,
    response,
    state,
    failureMessage: state === "failed" ? "Saved failure" : null,
    origin: "live" as const,
  };
}

export function storedConversationWith(
  id: string,
  title: string,
  updatedAtMs: number,
  turns = [storedTurn("1", title, "Saved answer", "completed")],
): ConversationHistory {
  return {
    id,
    title,
    createdAtMs: 1,
    updatedAtMs,
    revision: "1",
    continuedFromId: null,
    continuationOperationId: null,
    continuationState: null,
    turns,
  };
}

export function continuedConversation(
  id: string,
  operationId: string,
  continuationState: ContinuationState,
): ConversationHistory {
  const source = storedConversationWith(id, `Continued: ${id}`, 10);
  return {
    ...source,
    continuedFromId: "deleted-source",
    continuationOperationId: operationId,
    continuationState,
    turns: source.turns.map((turn) => ({ ...turn, origin: "continued_context" })),
  };
}

export function commandRejection(): CommandRejectedError {
  return new CommandRejectedError({
    code: "invalid_state",
    kind: "invalid_state",
    stage: "runtime",
    message: "seed rejected",
  });
}

export function storedConversation(): ConversationHistory {
  return {
    id: "saved-conversation",
    title: "Saved conversation",
    createdAtMs: 1,
    updatedAtMs: 2,
    revision: "1",
    continuedFromId: null,
    continuationOperationId: null,
    continuationState: null,
    turns: [{
      turnId: "1",
      transcript: "Saved conversation",
      response: "Saved answer",
      state: "completed",
      failureMessage: null,
      origin: "live",
    }],
  };
}

export function configuredVoiceState(
  overrides: Partial<ConversationSessionState> = {},
): ConversationSessionState {
  return localState({
    status: {
      profile: "offline",
      transport: "stdio",
      privacyMode: "local_only",
      languageLocation: "local",
      modelId: "local-model",
      memoryEnabled: false,
      memoryLocation: null,
      telemetryEnabled: false,
      capabilities: ["text", "voice_session"],
      components: [
        { kind: "speech_recognition", executionLocation: "local", providerLabel: "Local speech recognition" },
        { kind: "language_model", executionLocation: "local", providerLabel: "Local language" },
        { kind: "speech_synthesis", executionLocation: "local", providerLabel: "Local speech synthesis" },
        { kind: "audio_io", executionLocation: "local", providerLabel: "System audio" },
      ],
    },
    voice: {
      availability: "configured",
      session: "idle",
      capture: "stopped",
      visual: "idle",
      partialTranscript: "",
    },
    ...overrides,
  });
}

export function activeVoice(): ConversationSessionState["voice"] {
  return {
    availability: "configured",
    session: "active",
    capture: "listening",
    visual: "listening",
    sessionId: 1n,
    partialTranscript: "",
  };
}
