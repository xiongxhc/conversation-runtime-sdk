import {
  CommandRejectedError,
  type MemoryCursor,
  type MemoryInspection,
  type MemoryPage,
  type MemorySummary,
} from "conversation-runtime/browser";

import type { DesktopSession } from "../App.js";

export type MemoryAnswer = "keep" | "forget";

export type MemoryOutcome =
  | { kind: "done"; inspection?: MemoryInspection }
  /** What is stored is not what was shown, so the person has not read it. */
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
  shown: Pick<MemorySummary, "contentPreview" | "id" | "updatedAtMs">,
  answer: MemoryAnswer,
): Promise<MemoryOutcome> {
  try {
    const { record } = await session.inspectMemory(shown.id);
    if (record.updatedAtMs !== shown.updatedAtMs) return { kind: "changed" };
    if (answer === "forget") {
      await session.deleteMemory(record.id, record.revision);
      return { kind: "done" };
    }
    // The date alone does not tell: the text may have been cut.
    if (oneLine(record.content) !== oneLine(shown.contentPreview)) return { kind: "changed" };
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

/**
 * One page of the list, with the whole text of what waits for an answer: nobody can agree to words
 * they cannot see. A preview that was cut ends in an ellipsis.
 */
export async function readPage(
  session: Pick<DesktopSession, "inspectMemory" | "listMemories">,
  cursor: MemoryCursor | null = null,
): Promise<MemoryPage> {
  const page = await session.listMemories(cursor);
  const records: MemorySummary[] = [];
  for (const record of page.records) {
    const cut = isWaiting(record) && record.contentPreview.endsWith("…");
    records.push(cut ? await inFull(session, record) : record);
  }
  return { ...page, records };
}

/** The page that was read and all that follow it. */
export async function readToEnd(
  session: Pick<DesktopSession, "inspectMemory" | "listMemories">,
  first: MemoryPage,
): Promise<MemorySummary[]> {
  const records = [...first.records];
  let page = first;
  while (page.nextCursor) {
    page = await readPage(session, page.nextCursor);
    records.push(...page.records);
  }
  return records;
}

async function inFull(
  session: Pick<DesktopSession, "inspectMemory">,
  record: MemorySummary,
): Promise<MemorySummary> {
  try {
    const { content, updatedAtMs } = (await session.inspectMemory(record.id)).record;
    return { ...record, contentPreview: content, updatedAtMs };
  } catch {
    // The list is still good. The start of a text cannot be kept, so nothing is agreed to unseen.
    return record;
  }
}

/** The form a preview is written in. */
function oneLine(text: string): string {
  return text.split(/[\s\u0085]+/).filter(Boolean).join(" ");
}
