import { useEffect, useLayoutEffect, useRef, useState } from "react";

import type { ConversationHistory } from "../history/conversation-history.js";
import { TurnView } from "./chat/Chat.js";
import { Icon } from "./Icon.js";
import { chatTitle, type Availability } from "./shell/Sidebar.js";

export interface PastChatProps {
  chat: ConversationHistory;
  continuing: boolean;
  continueChat: Availability & { onSelect(): void };
  problem?: string;
  onDelete(): Promise<void>;
}

/** A chat from before: to read, to pick up again, or to delete. */
export function PastChat({ chat, continuing, continueChat, problem, onDelete }: PastChatProps) {
  const [menuOpen, setMenuOpen] = useState(false);
  const [asking, setAsking] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const menu = useRef<HTMLDivElement>(null);
  const menuButton = useRef<HTMLButtonElement>(null);
  const confirmButton = useRef<HTMLButtonElement>(null);
  const scroller = useRef<HTMLElement>(null);
  const title = chatTitle(chat);
  const carried = chat.turns.filter((turn) => turn.origin === "continued_context");
  const own = chat.turns.filter((turn) => turn.origin === "live");

  // Before the chat just opened can be clicked, so a quick press never answers for the last one.
  useLayoutEffect(() => {
    setAsking(false);
    setMenuOpen(false);
    if (scroller.current) scroller.current.scrollTop = 0;
  }, [chat.id]);
  useEffect(() => {
    if (asking) confirmButton.current?.focus();
  }, [asking]);
  useEffect(() => {
    if (!menuOpen) return;
    const close = (event: Event) => {
      if (event instanceof KeyboardEvent) {
        if (event.key !== "Escape") return;
        menuButton.current?.focus();
      } else if (menu.current?.contains(event.target as Node)) {
        return;
      }
      setMenuOpen(false);
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [menuOpen]);

  const confirmDelete = async () => {
    setDeleting(true);
    try {
      await onDelete();
    } catch {
      setAsking(false);
      setDeleting(false);
      // Once the button can be pressed again; a disabled one cannot take the focus.
      setTimeout(() => menuButton.current?.focus(), 0);
    }
  };

  return (
    <>
      <section aria-labelledby="past-chat-title" className="page past" ref={scroller}>
        <div className="page-column">
          <header className="past-head">
            <h1 id="past-chat-title">{title}</h1>
            <div className="past-menu" ref={menu}>
              <button
                aria-expanded={menuOpen}
                aria-label="More"
                className="icon-button"
                disabled={continuing || deleting}
                onClick={() => setMenuOpen((current) => !current)}
                ref={menuButton}
                type="button"
              >
                <Icon name="more" />
              </button>
              {menuOpen ? (
                <div className="past-menu-panel floating">
                  <button
                    className="button button-danger"
                    onClick={() => {
                      setMenuOpen(false);
                      setAsking(true);
                    }}
                    type="button"
                  >
                    Delete chat
                  </button>
                </div>
              ) : null}
            </div>
          </header>
          <p className="quiet">{formatDay(chat.updatedAtMs)}</p>
          {asking ? (
            <div aria-label={`Delete ${title}?`} className="past-ask" role="group">
              <p>Delete this chat? It cannot be undone.</p>
              <div className="ask">
                <button
                  className="button button-danger"
                  disabled={deleting}
                  onClick={() => void confirmDelete()}
                  ref={confirmButton}
                  type="button"
                >
                  {deleting ? "Deleting…" : "Delete"}
                </button>
                <button
                  className="button button-quiet"
                  disabled={deleting}
                  onClick={() => {
                    setAsking(false);
                    menuButton.current?.focus();
                  }}
                  type="button"
                >
                  Cancel
                </button>
              </div>
            </div>
          ) : null}
          {chat.continuationState === "unconfirmed" ? (
            <p className="past-note" role="status">
              The assistant stopped while this chat was being continued. Nothing is lost. Continue it to go on.
            </p>
          ) : chat.continuationState === "preparing" ? (
            <p className="past-note" role="status">This chat is still being made ready to continue.</p>
          ) : null}
          {carried.length > 0 ? (
            <details aria-label={`Continued from ${title}`} className="carried">
              <summary>Continued from <strong>{title}</strong></summary>
              {carried.map((turn, index) => (
                <TurnView
                  key={index}
                  turn={{ id: turn.turnId, mine: turn.transcript, reply: turn.response, state: "completed" }}
                />
              ))}
            </details>
          ) : null}
          <div className="turns">
            {own.map((turn, index) => (
              <TurnView
                key={`${turn.turnId}-${index}`}
                turn={{
                  id: turn.turnId,
                  mine: turn.transcript,
                  reply: turn.response,
                  // Saved in the middle of a reply that was never finished.
                  state: turn.state === "streaming" ? "cancelled" : turn.state,
                  problem: turn.failureMessage ?? undefined,
                }}
              />
            ))}
          </div>
        </div>
      </section>
      <div className="chat-foot past-foot">
        {problem ? <p className="chat-hint problem" role="alert">{problem}</p> : null}
        <div className="past-continue">
          <button
            aria-describedby="past-continue-hint"
            className="button button-main"
            disabled={!continueChat.enabled || continuing}
            onClick={continueChat.onSelect}
            type="button"
          >
            {continuing ? "Getting it ready…" : "Continue this chat"}
          </button>
          <p className="quiet" id="past-continue-hint">
            {continueChat.enabled || continuing
              ? "It will remember the last part of this chat."
              : continueChat.reason}
          </p>
        </div>
      </div>
    </>
  );
}

function formatDay(timestamp: number): string {
  return new Intl.DateTimeFormat(undefined, { dateStyle: "long", timeStyle: "short" }).format(timestamp);
}
