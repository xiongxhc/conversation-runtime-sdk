import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

import type { MemorySummary } from "conversation-runtime/browser";

import type { DesktopSession } from "../../App.js";
import { answerMemory, isWaiting, readPage, readToEnd } from "../memory-actions.js";

export type RememberedLine = {
  id: bigint;
  text: string;
  /** It is not used until the person says yes. */
  question: boolean;
  status: "open" | "working" | "failed" | "changed" | "gone";
  updatedAtMs: bigint;
  /** The turn it appeared under; undefined when nothing had been said yet. */
  afterTurnId: string | undefined;
};

export interface Remembered {
  lines: readonly RememberedLine[];
  /** Something was remembered, but it could not be read back. */
  unread: boolean;
  /** How many memories wait for an answer. */
  waiting: number;
  /** Counts up with every extraction, so an open memory page knows to read again. */
  signal: number;
  clear(): void;
  /** Both settle once the answer is on screen, whether it worked or not. */
  forget(id: bigint): Promise<void>;
  keep(id: bigint): Promise<void>;
  /** The memories were changed somewhere else. */
  refresh(): void;
}

/**
 * Follows what the runtime remembers. The event says only how many, so the records are read back,
 * and that is possible only between replies and with voice off: until then the count is held.
 */
export function useRemembered({
  canRead,
  currentTurnId,
  enabled,
  onRemembered,
  session,
}: {
  canRead: boolean;
  currentTurnId(): string | undefined;
  enabled: boolean;
  onRemembered(): void;
  session: DesktopSession;
}): Remembered {
  const [lines, setLines] = useState<readonly RememberedLine[]>([]);
  const [unread, setUnread] = useState(false);
  const [waiting, setWaiting] = useState(0);
  const [signal, setSignal] = useState(0);
  const held = useRef<{ count: number; afterTurnId: string | undefined }>({ count: 0, afterTurnId: undefined });
  const generation = useRef(0);
  /** The list has to be read: at the start, after a change, and when a read did not get through. */
  const readDue = useRef(true);
  const canReadRef = useRef(canRead);
  const linesRef = useRef(lines);
  const onRememberedRef = useRef(onRemembered);
  const currentTurnIdRef = useRef(currentTurnId);
  useLayoutEffect(() => {
    canReadRef.current = canRead;
    linesRef.current = lines;
    onRememberedRef.current = onRemembered;
    currentTurnIdRef.current = currentTurnId;
  });

  const read = useCallback(async () => {
    const run = ++generation.current;
    const { afterTurnId, count } = held.current;
    try {
      const page = await readPage(session);
      if (run !== generation.current) return;
      if (count > 0) {
        held.current = { count: 0, afterTurnId: undefined };
        const shown = new Set(linesRef.current.map((line) => line.id));
        const fresh = page.records.slice(0, count).filter((record) => !shown.has(record.id)).reverse();
        setUnread(false);
        setLines((current) => [...current, ...fresh.map((record) => ({
          id: record.id,
          text: record.contentPreview,
          question: isWaiting(record),
          status: "open" as const,
          updatedAtMs: record.updatedAtMs,
          afterTurnId,
        }))]);
      }
      const records = await readToEnd(session, page);
      if (run !== generation.current) return;
      readDue.current = false;
      setWaiting(records.filter(isWaiting).length);
      setLines((current) => settle(current, records));
    } catch {
      // A reply or voice may have started in the meantime; then it is read afterwards.
      if (run !== generation.current || !canReadRef.current || count === 0) return;
      held.current = { count: 0, afterTurnId: undefined };
      setUnread(true);
    }
  }, [session]);

  useLayoutEffect(() => session.onMemoryExtracted((summary) => {
    if (held.current.count === 0) held.current.afterTurnId = currentTurnIdRef.current();
    held.current.count += summary.created;
    readDue.current = true;
    setSignal((value) => value + 1);
    onRememberedRef.current();
    if (canReadRef.current) void read();
  }), [read, session]);
  useEffect(() => {
    if (enabled && canRead && readDue.current) void read();
  }, [canRead, enabled, read]);

  const answer = async (id: bigint, choice: "keep" | "forget") => {
    const line = linesRef.current.find((candidate) => candidate.id === id);
    if (!line) return;
    const update = (changes: Partial<RememberedLine>) => setLines((current) =>
      current.map((candidate) => candidate.id === id ? { ...candidate, ...changes } : candidate));
    update({ status: "working" });
    const outcome = await answerMemory(session, { ...line, contentPreview: line.text }, choice);
    if (outcome.kind === "done") {
      update(choice === "forget"
        ? { status: "gone" }
        : {
          question: false,
          status: "open",
          updatedAtMs: outcome.inspection?.record.updatedAtMs ?? line.updatedAtMs,
        });
    } else {
      update({ status: outcome.kind === "gone" || outcome.kind === "changed" ? outcome.kind : "failed" });
    }
    refresh();
  };
  const refresh = () => {
    readDue.current = true;
    if (canReadRef.current) void read();
  };

  return {
    lines,
    unread,
    waiting,
    signal,
    clear: () => {
      setLines([]);
      setUnread(false);
    },
    forget: (id) => answer(id, "forget"),
    keep: (id) => answer(id, "keep"),
    refresh,
  };
}

/** What the lines say once the whole list was read: a memory may have been answered on its page. */
function settle(lines: readonly RememberedLine[], records: readonly MemorySummary[]): RememberedLine[] {
  const stored = new Map(records.map((record) => [record.id, record]));
  return lines.flatMap((line) => {
    // The answer given here stays in sight, and one on its way is settled by its own result.
    if (line.status === "gone" || line.status === "working") return [line];
    const record = stored.get(line.id);
    return record
      ? [{
        ...line,
        text: record.contentPreview,
        question: isWaiting(record),
        updatedAtMs: record.updatedAtMs,
      }]
      : [];
  });
}
