import type {
  ClientCommand,
  ClientProtocolVersion,
  MemoryPage,
  PersonaState,
  RuntimeTransport,
} from "conversation-runtime/browser";

import { AsyncQueue } from "../src/runtime/async-queue.js";

export const localStatus = {
  transport: "stdio",
  privacy_mode: "local_only",
  language_location: "local",
  model_id: "local-model",
  memory_enabled: false,
  memory_location: null,
  telemetry_enabled: false,
  capabilities: ["text"],
  components: [
    { kind: "language_model", execution_location: "local", provider_label: "Local language" },
  ],
};

export const localVoiceStatus = {
  ...localStatus,
  capabilities: ["text", "voice_session"],
  components: [
    { kind: "speech_recognition", execution_location: "local", provider_label: "Local speech recognition" },
    { kind: "language_model", execution_location: "local", provider_label: "Local language" },
    { kind: "speech_synthesis", execution_location: "local", provider_label: "Local speech synthesis" },
    { kind: "audio_io", execution_location: "local", provider_label: "System audio" },
  ],
};

export const memoryPage: MemoryPage = {
  records: [{
    id: 7n,
    contentPreview: "Prefers concise explanations",
    kind: "semantic",
    state: "active",
    pinned: false,
    updatedAtMs: 1_750_000_000_000n,
  }],
  nextCursor: null,
};

export const personaState: PersonaState = {
  mode: "companionship",
  warmth: 70,
  humor: 40,
  teasing: 15,
  initiative: 55,
  directness: 60,
  intimacy: 25,
  verbosity: 45,
  followUpFrequency: 35,
};

export function personaWire(persona: PersonaState): Record<string, unknown> {
  return {
    mode: persona.mode,
    warmth: persona.warmth,
    humor: persona.humor,
    teasing: persona.teasing,
    initiative: persona.initiative,
    directness: persona.directness,
    intimacy: persona.intimacy,
    verbosity: persona.verbosity,
    follow_up_frequency: persona.followUpFrequency,
  };
}

/** A gateway that answers in memory, for tests of the real client and session. */
export class InMemoryTransport implements RuntimeTransport {
  readonly messages = new AsyncQueue<unknown>();
  readonly sent: ClientCommand[] = [];
  readonly sentVersions: ClientProtocolVersion[] = [];
  closeCalls = 0;
  holdStartAcceptance = false;
  holdVoiceStartAcceptance = false;
  holdSeedAcceptance = false;
  failNextSeedSend = false;
  rejectNextSeed = false;
  rejectNextVoiceStart = false;
  rejectNextVoiceStop = false;
  rejectNextStart = false;
  private heldStart: ClientCommand | undefined;
  private heldSeed: ClientCommand | undefined;
  private heldVoiceStart: ClientCommand | undefined;
  private turnCounter = 0n;

  constructor(
    private readonly status: Record<string, unknown>,
    private readonly protocolVersion: ClientProtocolVersion = 1,
  ) {}

  async send(command: ClientCommand, version: ClientProtocolVersion): Promise<void> {
    if (version !== this.protocolVersion) {
      throw new Error(`expected protocol version ${this.protocolVersion}, received ${version}`);
    }
    this.sent.push(command);
    this.sentVersions.push(version);
    if (command.type === "seed_conversation_context" && this.failNextSeedSend) {
      this.failNextSeedSend = false;
      throw new Error("seed transport failed");
    }
    if (command.type === "seed_conversation_context" && this.holdSeedAcceptance) {
      this.heldSeed = command;
      return;
    }
    if (command.type === "seed_conversation_context" && this.rejectNextSeed) {
      this.rejectNextSeed = false;
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_rejected",
        request_id: command.requestId,
        error: {
          code: "invalid_state",
          kind: "invalid_state",
          stage: "runtime",
          message: "seed rejected",
        },
      });
      return;
    }
    if (command.type === "start_turn" && this.holdStartAcceptance) {
      this.heldStart = command;
      return;
    }
    if (command.type === "start_voice_session" && this.holdVoiceStartAcceptance) {
      this.heldVoiceStart = command;
      return;
    }
    if (command.type === "start_voice_session" && this.rejectNextVoiceStart) {
      this.rejectNextVoiceStart = false;
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_rejected",
        request_id: command.requestId,
        error: {
          code: "adapter_failure",
          kind: "adapter",
          stage: "audio_capture",
          message: "microphone unavailable",
        },
      });
      return;
    }
    if (command.type === "start_turn" && this.rejectNextStart) {
      this.rejectNextStart = false;
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_rejected",
        request_id: command.requestId,
        error: {
          code: "invalid_state",
          kind: "invalid_state",
          stage: "runtime",
          message: "voice capture is not paused",
        },
      });
      return;
    }
    if (command.type === "stop_voice_session" && this.rejectNextVoiceStop) {
      this.rejectNextVoiceStop = false;
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_rejected",
        request_id: command.requestId,
        error: {
          code: "invalid_state",
          kind: "invalid_state",
          stage: "runtime",
          message: "voice stop rejected",
        },
      });
      return;
    }
    this.emit(
      command.type === "start_turn"
        ? {
          protocol_version: this.protocolVersion,
          type: "command_accepted",
          request_id: command.requestId,
          turn_id: (++this.turnCounter).toString(),
        }
        : {
          protocol_version: this.protocolVersion,
          type: "command_accepted",
          request_id: command.requestId,
        },
    );
    if (command.type === "status") {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "status",
        request_id: command.requestId,
        status: this.status,
      });
    } else if (command.type === "memory_list") {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "memory_list",
        request_id: command.requestId,
        records: memoryPage.records.map((record) => ({
          id: record.id.toString(),
          content_preview: record.contentPreview,
          kind: record.kind,
          state: record.state,
          pinned: record.pinned,
          updated_at_ms: record.updatedAtMs.toString(),
        })),
        next_cursor: null,
      });
    } else if (command.type === "memory_inspect") {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "memory_inspection",
        request_id: command.requestId,
        inspection: {
          record: {
            id: "7",
            kind: "semantic",
            content: "Prefers concise explanations",
            state: "active",
            confidence: "840",
            created_at_ms: "1740000000000",
            updated_at_ms: "1750000000000",
            pinned: false,
            revision: "2",
            retention: { kind: "until_deleted" },
            last_used_at_ms: null,
            last_retrieval_reason: null,
          },
          sources: [{
            kind: "user_provided",
            source_id: "conversation-1",
            source_timestamp_ms: "1740000000000",
            actor: "local-user",
          }],
          approvals: [],
          sources_truncated: false,
          approvals_truncated: false,
        },
      });
    } else if (command.type === "persona_get") {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "persona_state",
        request_id: command.requestId,
        persona: personaWire(personaState),
      });
    } else if (command.type === "persona_update") {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "persona_state",
        request_id: command.requestId,
        persona: personaWire(command.persona),
      });
    }
  }

  async close(): Promise<void> {
    this.closeCalls += 1;
    this.messages.finish();
  }

  releaseStartAcceptance(): void {
    const command = this.heldStart;
    this.heldStart = undefined;
    if (command) {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_accepted",
        request_id: command.requestId,
        turn_id: (++this.turnCounter).toString(),
      });
    }
  }

  releaseVoiceStartAcceptance(): void {
    const command = this.heldVoiceStart;
    this.heldVoiceStart = undefined;
    if (command) {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_accepted",
        request_id: command.requestId,
      });
    }
  }

  releaseSeedAcceptance(): void {
    const command = this.heldSeed;
    this.heldSeed = undefined;
    if (command) {
      this.emit({
        protocol_version: this.protocolVersion,
        type: "command_accepted",
        request_id: command.requestId,
      });
    }
  }

  ready(): void {
    this.emit({ protocol_version: this.protocolVersion, type: "ready", status: this.status });
  }

  turnEvent(event: Record<string, unknown>): void {
    this.emit({ protocol_version: this.protocolVersion, type: "runtime_event", event });
  }

  voiceEvent(event: Record<string, unknown>): void {
    if (event.type === "voice_transcript_final" && event.turn_id !== null) {
      const turnId = BigInt(String(event.turn_id));
      if (turnId > this.turnCounter) {
        this.turnCounter = turnId;
      }
    }
    this.emit({ protocol_version: this.protocolVersion, type: "voice_event", event });
  }

  voiceTurnEvent(generationId: bigint, event: Record<string, unknown>): void {
    this.voiceEvent({
      type: "voice_turn_event",
      session_id: "1",
      generation_id: generationId.toString(),
      event,
    });
  }

  emit(message: unknown): void {
    this.messages.push(message);
  }
}
