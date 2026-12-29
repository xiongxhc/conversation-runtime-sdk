import { useEffect, useRef, useState } from "react";

import type {
  MemoryCursor,
  MemoryInspection,
  MemoryPage,
  MemoryRetention,
  MemorySummary,
} from "conversation-runtime/browser";

import type { DesktopSession } from "../App.js";
import { answerMemory, isWaiting, memoryFailure, type MemoryAnswer } from "./memory-actions.js";

export interface MemoryPaneProps {
  /** Off when this setup keeps no memory; then the page says how to turn it on. */
  available: boolean;
  canChange: boolean;
  /** Counts up when something new was remembered. */
  refreshSignal: number;
  session: DesktopSession;
  onChanged(): void;
  onChangeSetup(): void;
}

type Problem = { message: string; cursor: MemoryCursor | null; replace: boolean };

const groups: { label: string; kinds: readonly MemorySummary["kind"][] }[] = [
  { label: "About you", kinds: ["semantic", "identity"] },
  { label: "People", kinds: ["relationship"] },
  { label: "Recent", kinds: ["episodic", "working"] },
];

export function MemoryPane({
  available,
  canChange,
  refreshSignal,
  session,
  onChanged,
  onChangeSetup,
}: MemoryPaneProps) {
  const [records, setRecords] = useState<readonly MemorySummary[]>([]);
  const [loading, setLoading] = useState(available);
  const [problem, setProblem] = useState<Problem>();
  const [notice, setNotice] = useState<string>();
  const [openId, setOpenId] = useState<bigint>();
  const [details, setDetails] = useState<MemoryInspection>();
  const [askingId, setAskingId] = useState<bigint>();
  const [busyId, setBusyId] = useState<bigint>();
  const listRun = useRef(0);
  const openRun = useRef(0);
  const heading = useRef<HTMLHeadingElement>(null);
  const rows = useRef(new Map<bigint, HTMLButtonElement>());
  const forgetButtons = useRef(new Map<bigint, HTMLButtonElement>());
  const confirmButton = useRef<HTMLButtonElement>(null);

  // Everything is read, page after page, because the groups only make sense when complete.
  const load = async (from: MemoryCursor | null, replace: boolean) => {
    const run = ++listRun.current;
    setLoading(true);
    setProblem(undefined);
    let cursor = from;
    let first = replace;
    try {
      do {
        const page: MemoryPage = await session.listMemories(cursor);
        if (run !== listRun.current) return;
        const known = first ? [] : undefined;
        setRecords((current) => merge(known ?? current, page.records));
        first = false;
        cursor = page.nextCursor;
      } while (cursor);
    } catch (error) {
      if (run !== listRun.current) return;
      setProblem({
        cursor,
        message: memoryFailure(error).kind === "unavailable"
          ? "Memory is not available for a moment."
          : "Your memories could not be read.",
        replace: first,
      });
    }
    if (run === listRun.current) setLoading(false);
  };
  useEffect(() => {
    if (available) void load(null, true);
    return () => {
      listRun.current += 1;
      openRun.current += 1;
    };
  }, [available, refreshSignal, session]);
  useEffect(() => {
    if (askingId !== undefined) confirmButton.current?.focus();
  }, [askingId]);

  const close = () => {
    openRun.current += 1;
    setOpenId(undefined);
    setDetails(undefined);
  };

  const toggle = async (id: bigint) => {
    if (openId === id) {
      close();
      return;
    }
    const run = ++openRun.current;
    setOpenId(id);
    setDetails(undefined);
    setNotice(undefined);
    try {
      const inspection = await session.inspectMemory(id);
      if (run === openRun.current) setDetails(inspection);
    } catch (error) {
      if (run !== openRun.current) return;
      setOpenId(undefined);
      if (memoryFailure(error).kind === "gone") {
        setNotice("That memory is already gone.");
        await load(null, true);
      } else {
        setNotice("The details could not be read. Try again.");
      }
    }
  };

  const answer = async (record: MemorySummary, choice: MemoryAnswer) => {
    if (busyId !== undefined) return;
    const position = records.findIndex((candidate) => candidate.id === record.id);
    const neighbour = records[position + 1]?.id ?? records[position - 1]?.id;
    setBusyId(record.id);
    setNotice(undefined);
    const outcome = await answerMemory(session, record, choice);
    setBusyId(undefined);
    setAskingId(undefined);
    if (openId === record.id) close();
    switch (outcome.kind) {
      case "done":
        if (choice === "forget") {
          setRecords((current) => current.filter((candidate) => candidate.id !== record.id));
          setNotice(isWaiting(record) ? "Not kept." : "Forgotten.");
          focusLater(() => (neighbour === undefined ? undefined : rows.current.get(neighbour)) ?? heading.current);
        } else {
          const kept = outcome.inspection?.record;
          setRecords((current) => current.map((candidate) => candidate.id === record.id
            ? { ...candidate, state: "active", updatedAtMs: kept?.updatedAtMs ?? candidate.updatedAtMs }
            : candidate));
          setNotice("I'll remember that.");
          focusLater(() => rows.current.get(record.id) ?? heading.current);
        }
        onChanged();
        break;
      case "changed":
        setNotice("That memory changed in the meantime. Read it again before you answer.");
        await load(null, true);
        break;
      case "gone":
        setNotice("That memory is already gone.");
        await load(null, true);
        break;
      default:
        setNotice(choice === "keep" ? "It could not be kept. Try again." : "It could not be forgotten. Try again.");
        focusLater(() => forgetButtons.current.get(record.id) ?? heading.current);
    }
  };

  const waiting = records.filter(isWaiting);
  const active = records.filter((record) => record.state === "active");
  const expired = records.filter((record) => record.state === "expired");

  const row = (record: MemorySummary) => {
    const open = openId === record.id;
    const full = open ? details?.record.content : undefined;
    return (
      <li className="memory" key={record.id.toString()}>
        <div className="memory-main">
          <button
            aria-expanded={open}
            className="memory-open"
            onClick={() => void toggle(record.id)}
            ref={(button) => keep(rows.current, record.id, button)}
            type="button"
          >
            <span className="memory-text">{full ?? record.contentPreview}</span>
            <span className="memory-date">
              {formatDay(record.updatedAtMs)}
              {record.pinned ? <span className="memory-pinned">Pinned</span> : null}
            </span>
          </button>
          {isWaiting(record) && canChange ? (
            <span className="ask memory-answers">
              <button className="button" disabled={busyId !== undefined} onClick={() => void answer(record, "keep")} type="button">
                Keep
              </button>
              <button
                className="button button-quiet"
                disabled={busyId !== undefined}
                onClick={() => void answer(record, "forget")}
                ref={(button) => keep(forgetButtons.current, record.id, button)}
                type="button"
              >
                Don&apos;t keep
              </button>
            </span>
          ) : canChange && askingId !== record.id ? (
            <button
              className="button button-quiet memory-forget"
              disabled={busyId !== undefined}
              onClick={() => setAskingId(record.id)}
              ref={(button) => keep(forgetButtons.current, record.id, button)}
              type="button"
            >
              Forget
            </button>
          ) : null}
        </div>
        {askingId === record.id ? (
          <div aria-label="Forget this?" className="ask memory-ask" role="group">
            <span>Forget this? It cannot be undone.</span>
            <button
              className="button button-danger"
              disabled={busyId !== undefined}
              onClick={() => void answer(record, "forget")}
              ref={confirmButton}
              type="button"
            >
              Forget
            </button>
            <button
              className="button button-quiet"
              disabled={busyId !== undefined}
              onClick={() => {
                setAskingId(undefined);
                focusLater(() => forgetButtons.current.get(record.id));
              }}
              type="button"
            >
              Cancel
            </button>
          </div>
        ) : null}
        {open ? details ? <Details inspection={details} /> : <p className="quiet memory-details">Reading…</p> : null}
      </li>
    );
  };

  return (
    <section aria-busy={loading} aria-labelledby="memory-title" className="page">
      <div className="page-column">
        <h1 id="memory-title" ref={heading} tabIndex={-1}>Memory</h1>
        {!available ? (
          <div className="memory-off">
            <p>Memory is off.</p>
            <p className="quiet">Turn it on in the setup, and I can remember things between chats.</p>
            <button className="button" onClick={onChangeSetup} type="button">Change setup</button>
          </div>
        ) : (
          <>
            <p className="quiet">What I know about you. It stays on this Mac.</p>
            <p className="memory-notice" role="status">{notice}</p>
            {problem ? (
              <div className="ask" role="alert">
                <p className="problem">{problem.message}</p>
                <button className="button" onClick={() => void load(problem.cursor, problem.replace)} type="button">
                  Try again
                </button>
              </div>
            ) : null}
            {!loading && !problem && records.length === 0 ? (
              <p className="memory-empty">
                Nothing yet. Tell me something about yourself and I&apos;ll remember it.
              </p>
            ) : null}
            {waiting.length > 0 ? (
              <section aria-labelledby="memory-waiting" className="memory-group">
                <h2 id="memory-waiting">Should I remember this?</h2>
                <ul>{waiting.map(row)}</ul>
              </section>
            ) : null}
            {groups.map((group) => {
              const members = active.filter((record) => group.kinds.includes(record.kind));
              return members.length > 0 ? (
                <section aria-label={group.label} className="memory-group" key={group.label}>
                  <h2>{group.label}</h2>
                  <ul>{members.map(row)}</ul>
                </section>
              ) : null;
            })}
            {expired.length > 0 ? (
              <details className="memory-group more">
                <summary>No longer used</summary>
                <ul>{expired.map(row)}</ul>
              </details>
            ) : null}
          </>
        )}
      </div>
    </section>
  );
}

function Details({ inspection }: { inspection: MemoryInspection }) {
  const { record } = inspection;
  const source = inspection.sources[0];
  return (
    <div aria-label="Details" className="memory-details" role="group">
      <dl>
        <Fact label="Learned" value={formatMoment(record.createdAtMs)} />
        <Fact label="From" value={source ? sourceName(source.kind) : "Unknown"} />
        <Fact label="Kept" value={keptUntil(record.retention)} />
        <Fact label="Last used" value={record.lastUsedAtMs === null ? "Not yet" : formatMoment(record.lastUsedAtMs)} />
      </dl>
      <details className="more">
        <summary>Technical details</summary>
        <dl>
          <Fact label="Memory ID" value={record.id.toString()} />
          <Fact label="Kind" value={words(record.kind)} />
          <Fact label="State" value={words(record.state)} />
          <Fact label="Confidence" value={`${record.confidence} of 1000`} />
          <Fact label="Revision" value={record.revision.toString()} />
          <Fact label="Updated" value={formatMoment(record.updatedAtMs)} />
          <Fact label="Pinned" value={record.pinned ? "Yes" : "No"} />
          <Fact label="Retention" value={words(record.retention.kind)} />
          {record.retention.kind === "session" ? (
            <Fact label="Session" value={record.retention.sessionId.toString()} />
          ) : null}
          <Fact
            label="Last found by"
            value={record.lastRetrievalReason === null ? "Not found yet" : words(record.lastRetrievalReason)}
          />
        </dl>
        <h3>Where it came from</h3>
        <ul>
          {inspection.sources.map((entry, index) => (
            <li key={index}>
              {words(entry.kind)}, <code>{entry.sourceId}</code>, by <code>{entry.actor}</code>,{" "}
              {formatMoment(entry.sourceTimestampMs)}
            </li>
          ))}
        </ul>
        {inspection.sourcesTruncated ? <p>Older entries are not shown.</p> : null}
        <h3>Approvals</h3>
        {inspection.approvals.length === 0 ? <p>None.</p> : (
          <ul>
            {inspection.approvals.map((entry, index) => (
              <li key={index}>
                <code>{entry.confirmationId}</code>, by <code>{entry.actor}</code>, revision{" "}
                {entry.approvedRevision.toString()}, {formatMoment(entry.confirmedAtMs)}
              </li>
            ))}
          </ul>
        )}
        {inspection.approvalsTruncated ? <p>Older approvals are not shown.</p> : null}
      </details>
    </div>
  );
}

function Fact({ label, value }: { label: string; value: string }) {
  return <div><dt>{label}</dt><dd>{value}</dd></div>;
}

function merge(current: readonly MemorySummary[], added: readonly MemorySummary[]): MemorySummary[] {
  const known = new Set(current.map((record) => record.id));
  return [...current, ...added.filter((record) => !known.has(record.id))];
}

function sourceName(kind: MemoryInspection["sources"][number]["kind"]): string {
  switch (kind) {
    case "user_provided":
      return "You told me";
    case "user_edited":
      return "You changed it";
    case "completed_exchange":
      return "One of our chats";
    default:
      return "Another app";
  }
}

function keptUntil(retention: MemoryRetention): string {
  switch (retention.kind) {
    case "until":
    case "working":
      return `Until ${formatMoment(retention.expiresAtMs)}`;
    case "session":
      return "Until this chat ends";
    default:
      return "Until you delete it";
  }
}

const dayFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });
const momentFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

function formatDay(timestamp: bigint): string {
  return format(dayFormat, timestamp);
}

function formatMoment(timestamp: bigint): string {
  return format(momentFormat, timestamp);
}

/** The runtime's clock is a 64-bit number; a JavaScript date holds less. */
function format(formatter: Intl.DateTimeFormat, timestamp: bigint): string {
  if (timestamp < 0n || timestamp > 8_640_000_000_000_000n) return "Unknown date";
  return formatter.format(new Date(Number(timestamp)));
}

function words(value: string): string {
  const text = value.replaceAll("_", " ");
  return `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

function keep(map: Map<bigint, HTMLButtonElement>, id: bigint, button: HTMLButtonElement | null) {
  if (button) map.set(id, button);
  else map.delete(id);
}

/** After React has shown the change that made the old place disappear. */
function focusLater(target: () => HTMLElement | null | undefined) {
  setTimeout(() => target()?.focus(), 0);
}
