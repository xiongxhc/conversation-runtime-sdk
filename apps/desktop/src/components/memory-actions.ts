import {
  CommandRejectedError,
  type MemoryInspection,
  type MemoryPage,
  type MemorySummary,
} from "conversation-runtime/browser";

import type { DesktopSession } from "../App.js";

export type MemoryAnswer = "keep" | "forget";

export type MemoryOutcome =
  | { kind: "done"; inspection?: MemoryInspection }
  /** Someone else changed it, so the person has not read what is stored now. */
  | { kind: "changed" }
  | { kind: "gone" }
  | { kind: "unavailable" }
  | { kind: "failed" };

/**
 * Keeps or forgets the memory the person has just read. A summary carries no revision, so the
 * record is read first, and the answer is refused when it is no longer the one that was shown.
 */
export async function answerMemory(
  session: Pick<DesktopSession, "approveMemory" | "deleteMemory" | "inspectMemory">,
  shown: Pick<MemorySummary, "id" | "updatedAtMs">,
  answer: MemoryAnswer,
): Promise<MemoryOutcome> {
  try {
    const { record } = await session.inspectMemory(shown.id);
    if (record.updatedAtMs !== shown.updatedAtMs) return { kind: "changed" };
    if (answer === "forget") {
      await session.deleteMemory(record.id, record.revision);
      return { kind: "done" };
    }
    return { kind: "done", inspection: await session.approveMemory(record.id, record.revision) };
  } catch (error) {
    return memoryFailure(error);
  }
}

export function memoryFailure(error: unknown): Exclude<MemoryOutcome, { kind: "done" }> {
  if (error instanceof CommandRejectedError) {
    if (error.code === "memory_conflict") return { kind: "changed" };
    if (error.code === "memory_not_found") return { kind: "gone" };
    if (error.code === "memory_unavailable") return { kind: "unavailable" };
  }
  return { kind: "failed" };
}

/** Waits for an answer before the assistant may use it. */
export function isWaiting(record: Pick<MemorySummary, "state">): boolean {
  return record.state === "candidate";
}

/** The page that was read and all that follow it. */
export async function readToEnd(
  session: Pick<DesktopSession, "listMemories">,
  first: MemoryPage,
): Promise<MemorySummary[]> {
  const records = [...first.records];
  let page = first;
  while (page.nextCursor) {
    page = await session.listMemories(page.nextCursor);
    records.push(...page.records);
  }
  return records;
}
