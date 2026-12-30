import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";

import type { ConversationSummary, HistoryRevision } from "../../history/conversation-history.js";
import { Icon, type IconName } from "../Icon.js";

export type SidebarPlace = "chat" | "past" | "memory" | "personality" | "appearance";

/** A control that is on, or off for a reason the person can read. */
export type Availability = { enabled: boolean; reason?: string };

export interface SidebarProps {
  /** The chat on screen, live or past. */
  activeChatId?: string;
  chats: readonly ConversationSummary[];
  chatsProblem?: string;
  memory: Availability & { waiting: number };
  newChat: Availability;
  /** On a narrow window the sidebar is a drawer, opened with the button in `opener`. */
  open: boolean;
  opener: RefObject<HTMLButtonElement | null>;
  personality: Availability;
  place: SidebarPlace;
  onAppearance(): void;
  onClose(): void;
  onDeleteChat(id: string, revision: HistoryRevision): Promise<void>;
  onMemory(): void;
  onNewChat(): void;
  onOpenChat(id: string): void;
  onPersonality(): void;
  /** Reads the past chats again; set while they could not be read. */
  onRetryChats?: () => void;
}

export function Sidebar({
  activeChatId,
  chats,
  chatsProblem,
  memory,
  newChat,
  open,
  opener,
  personality,
  place,
  onAppearance,
  onClose,
  onDeleteChat,
  onMemory,
  onNewChat,
  onOpenChat,
  onPersonality,
  onRetryChats,
}: SidebarProps) {
  const [confirmId, setConfirmId] = useState<string>();
  const [deletingId, setDeletingId] = useState<string>();
  const [focusTarget, setFocusTarget] = useState<{ kind: "open" | "delete" | "new"; id?: string }>();
  const openButtons = useRef(new Map<string, HTMLButtonElement>());
  const deleteButtons = useRef(new Map<string, HTMLButtonElement>());
  const confirmButton = useRef<HTMLButtonElement>(null);
  const newChatButton = useRef<HTMLButtonElement>(null);
  const drawer = useRef<HTMLElement>(null);
  const onCloseRef = useRef(onClose);
  useLayoutEffect(() => {
    onCloseRef.current = onClose;
  });
  useEffect(() => {
    if (!open) return;
    const element = drawer.current!;
    (element.querySelector<HTMLElement>("[aria-current=page]") ?? newChatButton.current)?.focus();
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCloseRef.current();
    };
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("keydown", escape);
      // It is out of sight now, so the focus must not stay in it.
      if (element.contains(document.activeElement)) opener.current?.focus();
    };
  }, [open, opener]);

  useEffect(() => {
    if (confirmId) confirmButton.current?.focus();
  }, [confirmId]);
  // Focus follows the list: the row a deletion leaves behind, or the button that asked.
  useEffect(() => {
    if (!focusTarget) return;
    const target = focusTarget.kind === "new"
      ? newChatButton.current
      : (focusTarget.kind === "open" ? openButtons : deleteButtons).current.get(focusTarget.id ?? "");
    target?.focus();
    setFocusTarget(undefined);
  }, [chats, focusTarget]);

  const cancelDelete = (id: string) => {
    setConfirmId(undefined);
    setFocusTarget({ kind: "delete", id });
  };

  const confirmDelete = async (chat: ConversationSummary) => {
    if (deletingId) return;
    const index = chats.findIndex((item) => item.id === chat.id);
    const neighbour = chats[index + 1]?.id ?? chats[index - 1]?.id;
    setDeletingId(chat.id);
    try {
      await onDeleteChat(chat.id, chat.revision);
      setFocusTarget(neighbour ? { kind: "open", id: neighbour } : { kind: "new" });
    } catch {
      setFocusTarget({ kind: "delete", id: chat.id });
    } finally {
      setConfirmId(undefined);
      setDeletingId(undefined);
    }
  };

  const row = (chat: ConversationSummary) => {
    const title = chatTitle(chat);
    const unfinished = unfinishedNote(chat);
    const deleting = deletingId === chat.id;
    if (confirmId === chat.id) {
      return (
        <li key={chat.id}>
          <div aria-label={`Delete ${title}?`} className="chat-row chat-row-ask" role="group">
            <p className="chat-row-title"><strong>{title}</strong></p>
            <p>Delete this chat and its messages? It cannot be undone.</p>
            <div className="ask">
              <button
                className="button button-danger"
                disabled={deleting}
                onClick={() => void confirmDelete(chat)}
                ref={confirmButton}
                type="button"
              >
                {deleting ? "Deleting…" : "Delete"}
              </button>
              <button
                className="button button-quiet"
                disabled={deleting}
                onClick={() => cancelDelete(chat.id)}
                type="button"
              >
                Cancel
              </button>
            </div>
          </div>
        </li>
      );
    }
    return (
      <li key={chat.id}>
        <div className="chat-row" data-current={activeChatId === chat.id || undefined}>
          <button
            aria-current={activeChatId === chat.id ? "page" : undefined}
            aria-label={`Open ${title}${unfinished ? `, ${unfinished.toLowerCase()}` : ""}`}
            className="chat-row-open"
            onClick={() => onOpenChat(chat.id)}
            ref={(button) => keep(openButtons.current, chat.id, button)}
            title={title}
            type="button"
          >
            {chat.continuedFromId ? <Icon name="continued" /> : null}
            <span className="chat-row-title">{title}</span>
            {unfinished ? <span className="chat-row-note">{unfinished}</span> : null}
          </button>
          <button
            aria-label={`Delete ${title}`}
            className="icon-button chat-row-delete"
            onClick={() => setConfirmId(chat.id)}
            ref={(button) => keep(deleteButtons.current, chat.id, button)}
            title="Delete"
            type="button"
          >
            <Icon name="trash" />
          </button>
        </div>
      </li>
    );
  };

  return (
    <>
      <div className="sidebar-shade" data-open={open || undefined} onClick={onClose} />
      <nav
        aria-label="Chats and settings"
        className="sidebar"
        data-open={open || undefined}
        ref={drawer}
      >
        <div className="sidebar-top" data-tauri-drag-region="" />
        <PlaceButton
          availability={newChat}
          buttonRef={newChatButton}
          icon="plus"
          label="New chat"
          onSelect={onNewChat}
          title="New chat (⌘N)"
        />
        <div className="chat-list">
          {onRetryChats ? (
            <div className="sidebar-note" role="alert">
              <p className="problem">Your past chats could not be read.</p>
              <button className="button" onClick={onRetryChats} type="button">Try again</button>
            </div>
          ) : null}
          {chatsProblem ? <p className="problem sidebar-note" role="alert">{chatsProblem}</p> : null}
          {groupChats(chats, Date.now()).map((group) => (
            <section aria-label={group.label} key={group.label}>
              <h2>{group.label}</h2>
              <ul>{group.chats.map(row)}</ul>
            </section>
          ))}
        </div>
        <div className="sidebar-places">
          <PlaceButton
            availability={memory}
            badge={memory.waiting > 0
              ? { text: String(memory.waiting), spoken: `${memory.waiting} waiting for your answer` }
              : undefined}
            current={place === "memory"}
            icon="memory"
            label="Memory"
            onSelect={onMemory}
          />
          <PlaceButton
            availability={personality}
            current={place === "personality"}
            icon="personality"
            label="Personality"
            onSelect={onPersonality}
          />
          <PlaceButton
            availability={{ enabled: true }}
            current={place === "appearance"}
            icon="appearance"
            label="Appearance"
            onSelect={onAppearance}
          />
        </div>
      </nav>
    </>
  );
}

function PlaceButton({
  availability,
  badge,
  buttonRef,
  current = false,
  icon,
  label,
  onSelect,
  title,
}: {
  availability: Availability;
  badge?: { text: string; spoken: string };
  buttonRef?: React.Ref<HTMLButtonElement>;
  current?: boolean;
  icon: IconName;
  label: string;
  onSelect(): void;
  title?: string;
}) {
  const reasonId = `${label.toLowerCase().replaceAll(" ", "-")}-reason`;
  const reason = availability.enabled ? undefined : availability.reason;
  const [asked, setAsked] = useState(false);
  useEffect(() => {
    if (availability.enabled) setAsked(false);
  }, [availability.enabled]);
  return (
    <>
      {/* Stays reachable by keyboard while it is off, so its reason can be read. */}
      <button
        aria-current={current ? "page" : undefined}
        aria-describedby={reason ? reasonId : undefined}
        aria-disabled={!availability.enabled || undefined}
        className="place"
        onClick={() => {
          if (availability.enabled) onSelect();
          else setAsked(true);
        }}
        ref={buttonRef}
        title={reason ?? title}
        type="button"
      >
        <Icon name={icon} />
        <span>{label}</span>
        {badge ? (
          <span className="badge">
            <span aria-hidden="true">{badge.text}</span>
            <span className="visually-hidden">{badge.spoken}</span>
          </span>
        ) : null}
      </button>
      {reason && !asked ? <span className="visually-hidden" id={reasonId}>{reason}</span> : null}
      <p className="place-reason" id={asked ? reasonId : undefined} role="status">{asked ? reason : null}</p>
    </>
  );
}

/** A continued chat is stored as "Continued: <title>"; the arrow beside it says that already. */
export function chatTitle(chat: Pick<ConversationSummary, "continuedFromId" | "title">): string {
  const prefix = "Continued: ";
  return chat.continuedFromId && chat.title.startsWith(prefix)
    ? chat.title.slice(prefix.length)
    : chat.title;
}

function unfinishedNote(chat: ConversationSummary): string | undefined {
  switch (chat.continuationState) {
    case "unconfirmed":
      return "Not fully continued";
    case "preparing":
      return "Getting ready";
    default:
      return undefined;
  }
}

/** Chats by when they were last used, newest first, in the words a person would use. */
export function groupChats(
  chats: readonly ConversationSummary[],
  now: number,
): { label: string; chats: ConversationSummary[] }[] {
  const midnight = new Date(now);
  midnight.setHours(0, 0, 0, 0);
  const daysAgo = (days: number) => {
    const day = new Date(midnight);
    day.setDate(day.getDate() - days);
    return day.getTime();
  };
  const groups = [
    { label: "Today", from: midnight.getTime() },
    { label: "Yesterday", from: daysAgo(1) },
    { label: "This week", from: daysAgo(6) },
    { label: "Earlier", from: -Infinity },
  ].map((group) => ({ ...group, chats: [] as ConversationSummary[] }));
  for (const chat of [...chats].sort((left, right) => right.updatedAtMs - left.updatedAtMs)) {
    groups.find((group) => chat.updatedAtMs >= group.from)!.chats.push(chat);
  }
  return groups.filter((group) => group.chats.length > 0)
    .map(({ label, chats: members }) => ({ label, chats: members }));
}

function keep(map: Map<string, HTMLButtonElement>, id: string, button: HTMLButtonElement | null) {
  if (button) map.set(id, button);
  else map.delete(id);
}
