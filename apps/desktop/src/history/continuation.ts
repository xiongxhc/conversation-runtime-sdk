import { CommandRejectedError } from "conversation-runtime/browser";

import type { CarriedConversationContext } from "../runtime/conversation-session.js";
import type {
  ConversationHistory,
  ConversationHistoryStore,
  ConversationSummary,
} from "./conversation-history.js";

const messageByteLimit = 16_384;

/** Why a chat cannot be picked up again, found before anything is prepared for it. */
export function continuationProblem(chat: ConversationHistory): string | undefined {
  const latest = chat.turns.filter((turn) =>
    turn.state === "completed"
    && turn.transcript.trim().length > 0
    && turn.response.trim().length > 0).at(-1);
  if (!latest) return "There is no finished reply in this chat to continue from.";
  return utf8Bytes(latest.transcript) > messageByteLimit || utf8Bytes(latest.response) > messageByteLimit
    ? "The last message in this chat is too long to continue from."
    : undefined;
}

export function preparationProblem(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/not found/i.test(message)) return "This chat no longer exists.";
  if (/revision conflict/i.test(message)) return "This chat changed in the meantime. Open it again to continue.";
  if (/latest exchange is too large/i.test(message)) {
    return "The last message in this chat is too long to continue from.";
  }
  if (/no completed exchanges/i.test(message)) return "There is no finished reply in this chat to continue from.";
  return "This chat could not be made ready. Try again.";
}

export function deletionProblem(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/not found/i.test(message)) return "This chat no longer exists.";
  if (/revision conflict/i.test(message)) return "This chat changed in the meantime. Open it again before you delete it.";
  return "This chat could not be deleted. Try again.";
}

export function contextBytes(exchanges: readonly { user: string; assistant: string }[]): number {
  return exchanges.reduce(
    (total, exchange) => total + utf8Bytes(exchange.user) + utf8Bytes(exchange.assistant),
    0,
  );
}

export function utf8Bytes(value: string): number {
  return new TextEncoder().encode(value).byteLength;
}

export function isDefiniteContinuationRejection(error: unknown): boolean {
  if (error instanceof CommandRejectedError) return true;
  const message = error instanceof Error ? error.message : String(error);
  return /conversation session is closed|continuation is in progress|conversation turn is already active|voice session is not idle/i
    .test(message);
}

export function carriedContextOf(
  branch: ConversationHistory,
): CarriedConversationContext | undefined {
  if (!branch.continuedFromId || !branch.continuationOperationId) return undefined;
  const exchanges = branch.turns
    .filter((turn) => turn.origin === "continued_context")
    .map((turn) => ({ user: turn.transcript, assistant: turn.response }));
  const sourceTitle = branch.title.startsWith("Continued: ")
    ? branch.title.slice("Continued: ".length)
    : branch.title;
  return {
    sourceId: branch.continuedFromId,
    sourceTitle,
    operationId: branch.continuationOperationId,
    exchanges,
    bytes: contextBytes(exchanges),
  };
}

export async function confirmContinuationState(
  store: ConversationHistoryStore,
  branch: ConversationHistory,
): Promise<{ branch: ConversationHistory; verified: boolean }> {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      const result = await store.setContinuationState(
        branch.id,
        branch.revision,
        "confirmed",
      );
      return {
        branch: { ...branch, continuationState: "confirmed", revision: result.revision },
        verified: true,
      };
    } catch {
      // Retry once with the same revision: the native transition is idempotent after a lost reply.
    }
  }
  try {
    const stored = await store.get(branch.id);
    if (stored) {
      return { branch: stored, verified: stored.continuationState === "confirmed" };
    }
  } catch {
    // Preserve the prepared snapshot when local verification itself is unavailable.
  }
  return { branch, verified: false };
}

export async function reconcilePreparingHistory(
  store: ConversationHistoryStore,
  conversations: ConversationSummary[],
  lastOperationId: string | null,
): Promise<{
  conversations: ConversationSummary[];
  activeBranch?: ConversationHistory;
  confirmationPending: boolean;
}> {
  const reconciled: ConversationSummary[] = [];
  let activeBranch: ConversationHistory | undefined;
  let confirmationPending = false;
  for (const conversation of conversations) {
    const exactMatch = conversation.continuationOperationId !== null
      && conversation.continuationOperationId === lastOperationId;
    if (exactMatch && conversation.continuationState !== null) {
      try {
        const stored = await store.get(conversation.id);
        if (stored) {
          const confirmation = stored.continuationState === "confirmed"
            ? { branch: stored, verified: true }
            : await confirmContinuationState(store, stored);
          activeBranch ??= confirmation.branch;
          confirmationPending ||= !confirmation.verified;
          reconciled.push(summaryOf(confirmation.branch));
          continue;
        }
      } catch {
        // Leave the summary available when the full matched branch cannot be loaded.
      }
      reconciled.push(conversation);
      continue;
    }
    if (conversation.continuationState !== "preparing") {
      reconciled.push(conversation);
      continue;
    }
    try {
      const result = await store.setContinuationState(
        conversation.id,
        conversation.revision,
        "unconfirmed",
      );
      reconciled.push({
        ...conversation,
        continuationState: "unconfirmed",
        revision: result.revision,
      });
    } catch {
      reconciled.push(conversation);
    }
  }
  return {
    conversations: reconciled,
    ...(activeBranch ? { activeBranch } : {}),
    confirmationPending,
  };
}

export function createConversationId(timestamp: number): string {
  const randomId = globalThis.crypto?.randomUUID?.();
  return randomId ?? `conversation-${timestamp}-${Math.random().toString(16).slice(2)}`;
}

export function conversationTitle(transcript: string): string {
  const normalized = transcript.replace(/\s+/g, " ").replace(/\p{Cc}/gu, "").trim();
  if (normalized.length <= 72) return normalized;
  const clipped = normalized.slice(0, 69);
  const wholeCodePoints = /[\uD800-\uDBFF]$/.test(clipped) ? clipped.slice(0, -1) : clipped;
  return `${wholeCodePoints.trimEnd()}…`;
}

export function summaryOf(conversation: ConversationHistory): ConversationSummary {
  const { turns: _turns, ...summary } = conversation;
  return summary;
}

export function mergeHistory(
  stored: ConversationSummary[],
  current: ConversationSummary[],
): ConversationSummary[] {
  const merged = new Map(stored.map((conversation) => [conversation.id, conversation]));
  for (const conversation of current) {
    const storedConversation = merged.get(conversation.id);
    if (!storedConversation || conversation.updatedAtMs > storedConversation.updatedAtMs) {
      merged.set(conversation.id, conversation);
    }
  }
  return [...merged.values()].sort((left, right) =>
    right.updatedAtMs - left.updatedAtMs || left.id.localeCompare(right.id));
}
