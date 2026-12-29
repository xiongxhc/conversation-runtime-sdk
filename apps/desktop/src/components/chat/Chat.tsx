import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
  type RefObject,
} from "react";

import { Icon } from "../Icon.js";
import { Pearl } from "../Pearl.js";
import type { Availability } from "../shell/Sidebar.js";
import { Markdown, plainText } from "./Markdown.js";
import { MemoryLines } from "./MemoryLines.js";
import type { Remembered } from "./use-remembered.js";

export type ChatTurn = {
  id: string;
  mine: string;
  reply: string;
  state: "streaming" | "completed" | "cancelled" | "failed";
  problem?: string;
};

export type ChatAction = Availability & { onSelect(): void };

export interface ChatProps {
  carried?: { title: string; exchanges: readonly { user: string; assistant: string }[] };
  composer: {
    canSend: boolean;
    disabled: boolean;
    /** Why sending is off right now, or what the microphone does meanwhile. */
    hint?: string;
    notice?: string;
    ref: RefObject<HTMLTextAreaElement | null>;
    value: string;
  };
  /** The assistant itself is not usable. */
  fault?: { message: string; restart: ChatAction; changeSetup: ChatAction };
  /** Smaller trouble that does not stop the chat. */
  notice?: string;
  remembered: Pick<Remembered, "forget" | "keep" | "lines" | "unread"> & { canAnswer: boolean };
  /** A new chat is on its way: empty, and not yet able to answer. */
  starting: boolean;
  streaming: boolean;
  /** Absent when voice is not set up. */
  talk?: ChatAction & { buttonRef: Ref<HTMLButtonElement> };
  turns: readonly ChatTurn[];
  voiceBar?: ReactNode;
  onBlur(): void;
  onChange(value: string): void;
  onFocus(): void;
  onOpenMemory(): void;
  /** Absent while the assistant cannot answer. */
  onRetry?: (turnId: string) => void;
  onSend(): void;
  onStop(): void;
}

/** How many pixels from the end still count as reading the end. */
const followDistance = 48;
const composerLines = 8;

export function Chat({
  carried,
  composer,
  fault,
  notice,
  remembered,
  starting,
  streaming,
  talk,
  turns,
  voiceBar,
  onBlur,
  onChange,
  onFocus,
  onOpenMemory,
  onRetry,
  onSend,
  onStop,
}: ChatProps) {
  const scroller = useRef<HTMLDivElement>(null);
  const followLatest = useRef(true);
  const announcement = useAnnouncement(turns, remembered.lines, voiceBar !== undefined);
  const empty = turns.length === 0 && !carried;

  useLayoutEffect(() => {
    const element = scroller.current;
    if (element && followLatest.current) element.scrollTop = element.scrollHeight;
  }, [remembered.lines, turns, voiceBar === undefined]);
  // The field grows with what is written, up to a point.
  useLayoutEffect(() => {
    const field = composer.ref.current;
    if (!field) return;
    field.style.height = "";
    const style = getComputedStyle(field);
    const limit = Number.parseFloat(style.lineHeight) * composerLines
      + Number.parseFloat(style.paddingTop) + Number.parseFloat(style.paddingBottom);
    if (field.scrollHeight > 0) field.style.height = `${Math.min(field.scrollHeight, limit || Infinity)}px`;
  }, [composer.ref, composer.value]);

  const pressKey = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key !== "Enter" || event.shiftKey || event.altKey) return;
    // An Enter that accepts an input-method choice belongs to the input method. WebKit reports
    // that one as already finished composing, and only its key code still says so.
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    event.preventDefault();
    if (composer.canSend && !streaming) onSend();
  };

  const linesAfter = (turnId: string | undefined) => {
    const lines = remembered.lines.filter((line) => line.afterTurnId === turnId);
    return lines.length > 0 ? (
      <MemoryLines
        canAnswer={remembered.canAnswer}
        lines={lines}
        onForget={remembered.forget}
        onKeep={remembered.keep}
      />
    ) : null;
  };

  return (
    <section aria-label="Chat" className="chat">
      <div
        className="chat-scroll"
        onScroll={({ currentTarget: element }) => {
          followLatest.current =
            element.scrollHeight - element.scrollTop - element.clientHeight < followDistance;
        }}
        ref={scroller}
      >
        {carried ? (
          <details aria-label={`Continued from ${carried.title}`} className="carried">
            <summary>Continued from <strong>{carried.title}</strong></summary>
            {carried.exchanges.map((exchange, index) => (
              <TurnView
                key={index}
                turn={{ id: `carried-${index}`, mine: exchange.user, reply: exchange.assistant, state: "completed" }}
              />
            ))}
          </details>
        ) : null}
        {empty ? (
          <EmptyChat starting={starting} talk={voiceBar === undefined ? talk : undefined} typed={!voiceBar} />
        ) : (
          // Read aloud once per reply by the line below, not word by word as it is written.
          <div aria-busy={streaming} aria-label="Messages" aria-live="off" className="turns" role="log">
            {linesAfter(undefined)}
            {turns.map((turn) => (
              <Fragment key={turn.id}>
                <TurnView live onRetry={onRetry ? () => onRetry(turn.id) : undefined} turn={turn} />
                {linesAfter(turn.id)}
              </Fragment>
            ))}
            {remembered.unread ? (
              <p className="memory-unread">
                Remembered something new.{" "}
                <button className="button" onClick={onOpenMemory} type="button">Open Memory</button>
              </p>
            ) : null}
          </div>
        )}
        <p aria-live="polite" className="visually-hidden" role="status">{announcement}</p>
      </div>

      <div className="chat-foot">
        {fault ? (
          <div className="fault" role="alert">
            <p>{fault.message}</p>
            <div className="ask">
              <ActionButton action={fault.restart} className="button" label="Restart" />
              <ActionButton action={fault.changeSetup} className="button button-quiet" label="Change setup" />
            </div>
          </div>
        ) : null}
        {notice ? <p className="chat-hint" role="status">{notice}</p> : null}
        {voiceBar}
        <form
          className="composer floating"
          onSubmit={(event) => {
            event.preventDefault();
            if (composer.canSend && !streaming) onSend();
          }}
        >
          <label className="visually-hidden" htmlFor="chat-message">Message</label>
          <textarea
            aria-describedby={composer.hint ? "chat-hint" : undefined}
            disabled={composer.disabled}
            id="chat-message"
            onBlur={onBlur}
            onChange={(event) => onChange(event.target.value)}
            onFocus={onFocus}
            onKeyDown={pressKey}
            placeholder="Message"
            ref={composer.ref}
            rows={1}
            value={composer.value}
          />
          {streaming ? (
            <button aria-label="Stop" className="round round-stop" onClick={onStop} title="Stop" type="button">
              <Icon name="stop" />
            </button>
          ) : (
            <button
              aria-label="Send"
              className="round round-send"
              disabled={!composer.canSend}
              title="Send"
              type="submit"
            >
              <Icon name="send" />
            </button>
          )}
          {talk && !empty && voiceBar === undefined ? (
            <button
              aria-disabled={!talk.enabled || undefined}
              aria-label="Talk"
              className="round round-talk"
              onClick={() => {
                if (talk.enabled) talk.onSelect();
              }}
              ref={talk.buttonRef}
              title={talk.enabled ? "Talk" : talk.reason}
              type="button"
            >
              <Pearl size={36} />
            </button>
          ) : null}
        </form>
        {composer.notice ? <p className="chat-hint problem" role="status">{composer.notice}</p> : null}
        {composer.hint ? <p className="chat-hint chat-hint-late" id="chat-hint">{composer.hint}</p> : null}
      </div>
    </section>
  );
}

function EmptyChat({ starting, talk, typed }: { starting: boolean; talk: ChatProps["talk"]; typed: boolean }) {
  if (!typed) return <div className="chat-empty" />;
  if (!talk) {
    return (
      <div className="chat-empty">
        <p className="quiet">{starting ? "Getting a new chat ready" : "Type a message to start."}</p>
      </div>
    );
  }
  return (
    <div className="chat-empty">
      <button
        aria-disabled={!talk.enabled || undefined}
        className="talk"
        onClick={() => {
          if (talk.enabled) talk.onSelect();
        }}
        ref={talk.buttonRef}
        title={talk.enabled ? undefined : talk.reason}
        type="button"
      >
        <Pearl moving size="clamp(112px, 24vh, 184px)" />
        <span>{starting ? "Getting a new chat ready" : "Tap to talk"}</span>
      </button>
      <p className="quiet">or type below</p>
    </div>
  );
}

/** One thing said and its answer. Also used for chats read back later. */
export function TurnView({ live = false, onRetry, turn }: {
  live?: boolean;
  onRetry?: () => void;
  turn: ChatTurn;
}) {
  const waiting = turn.state === "streaming" && turn.reply === "";
  return (
    <article className="turn">
      <p className="turn-mine">{turn.mine}</p>
      {turn.reply ? <Markdown text={turn.reply} /> : null}
      {waiting ? (
        <p className="turn-waiting">
          <Pearl moving size={26} state="thinking" />
          <span className="visually-hidden">Thinking</span>
        </p>
      ) : null}
      {turn.state === "cancelled" ? <p className="turn-note">Stopped</p> : null}
      {turn.state === "completed" && !turn.reply ? <p className="turn-note">No reply</p> : null}
      {turn.state === "failed" ? (
        <div className="turn-problem">
          <p role={live ? "alert" : undefined}>{turn.problem ?? "This reply could not be finished."}</p>
          {onRetry ? <button className="button" onClick={onRetry} type="button">Try again</button> : null}
        </div>
      ) : null}
    </article>
  );
}

function ActionButton({ action, className, label }: { action: ChatAction; className: string; label: string }) {
  return (
    <button
      className={className}
      disabled={!action.enabled}
      onClick={action.onSelect}
      title={action.enabled ? undefined : action.reason}
      type="button"
    >
      {label}
    </button>
  );
}

/** Each finished reply and each memory once, and nothing that is spoken aloud anyway. */
function useAnnouncement(
  turns: readonly ChatTurn[],
  lines: Remembered["lines"],
  spoken: boolean,
): string {
  const [announcement, setAnnouncement] = useState("");
  const lastFinished = turns.filter((turn) => turn.state === "completed").at(-1);
  const lastLine = lines.at(-1);
  const seen = useRef({ line: lastLine?.id, turn: lastFinished?.id });
  useEffect(() => {
    const newTurn = lastFinished && lastFinished.id !== seen.current.turn ? lastFinished : undefined;
    seen.current.turn = lastFinished?.id;
    if (newTurn && !spoken) setAnnouncement(plainText(newTurn.reply));
    // Another chat: nothing of the last one may linger, least of all a deleted one.
    if (!lastFinished) setAnnouncement("");
  }, [lastFinished?.id]);
  useEffect(() => {
    const newLine = lastLine && lastLine.id !== seen.current.line ? lastLine : undefined;
    seen.current.line = lastLine?.id;
    if (newLine) {
      setAnnouncement(`${newLine.question ? "Should I remember this?" : "Remembered:"} ${newLine.text}`);
    }
  }, [lastLine?.id]);
  return announcement;
}
