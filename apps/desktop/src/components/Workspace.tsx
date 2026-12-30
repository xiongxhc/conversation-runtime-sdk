import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { CommandRejectedError, MAX_CONVERSATION_MESSAGE_BYTES } from "conversation-runtime/browser";

import type { DesktopSession } from "../App.js";
import {
  carriedContextOf,
  confirmContinuationState,
  contextBytes,
  continuationProblem,
  conversationTitle,
  createConversationId,
  deletionProblem,
  isDefiniteContinuationRejection,
  mergeHistory,
  preparationProblem,
  reconcilePreparingHistory,
  summaryOf,
  utf8Bytes,
} from "../history/continuation.js";
import type {
  ConversationHistory,
  ConversationHistoryStore,
  ConversationHistoryWrite,
  ConversationSummary,
  HistoryRevision,
  PreparedContinuation,
} from "../history/conversation-history.js";
import {
  loadPreferences,
  savePreferences,
  type Preferences,
  type StorageLike,
} from "../preferences/preferences.js";
import type {
  CarriedConversationContext,
  ConversationSessionState,
  VoiceSessionState,
} from "../runtime/conversation-session.js";
import { AppearancePane } from "./AppearancePane.js";
import { Banner } from "./Banner.js";
import { focusLater } from "./focus.js";
import { Chat } from "./chat/Chat.js";
import { useRemembered } from "./chat/use-remembered.js";
import { VoiceBar } from "./chat/VoiceBar.js";
import { Icon } from "./Icon.js";
import { MemoryPane } from "./MemoryPane.js";
import { modelName } from "./model-name.js";
import { PastChat } from "./PastChat.js";
import { PersonalityPane } from "./PersonalityPane.js";
import { chatTitle, Sidebar } from "./shell/Sidebar.js";
import { StatusMenu, type StatusReading } from "./shell/StatusMenu.js";
import { pearlState, VoiceFocus, voiceStateLabel } from "./VoiceFocus.js";

export interface WorkspaceProps {
  historyStore: ConversationHistoryStore;
  initialDraft?: string;
  /** The past chat to show first, such as the one a restart interrupted. */
  openChatId?: string;
  session: DesktopSession;
  storage: StorageLike;
  /** Gives up on the new chat that is on its way. */
  onCancelNewChat(draft: string): void;
  /** Which past chat is on screen, so that it can stay there when the assistant is a new one. */
  onPastChat(id: string | undefined): void;
  /** Each of these is called once the session has been closed. */
  onChangeSetup(): void;
  onDisconnected(): void;
  onNewChat(next: NextChat): void;
  onRestart(next: NextChat): void;
}

type NextChat = { draft: string; openChatId?: string };

type View = "chat" | "past" | "memory" | "personality" | "appearance";
/** Where the person goes when the session is closed on purpose. */
type Exit = "new-chat" | "restart" | "setup" | "off";
type VoiceFault = { message: string; retry: () => Promise<void> };
type ActiveConversation = ConversationHistoryWrite & { revision?: HistoryRevision };
type HistoryReconciliationCheckpoint = {
  historyStore: ConversationHistoryStore;
  operationId: string | null;
};

const toastMs = 6_000;
/** Long enough that a normal start is over before anyone thinks of stopping it. */
const slowStartMs = 3_000;
/** The second click of a double click on Send lands on Stop, which has just taken its place. */
const doubleClickMs = 400;
/** The native history store refuses a conversation with more turns than this. */
const storedTurnLimit = 512;

export function Workspace({
  historyStore,
  initialDraft = "",
  openChatId,
  session,
  storage,
  onCancelNewChat,
  onChangeSetup,
  onDisconnected,
  onNewChat,
  onPastChat,
  onRestart,
}: WorkspaceProps) {
  const [sessionState, setSessionState] = useState<ConversationSessionState>(session.state);
  const [draft, setDraft] = useState(initialDraft);
  const [sendNotice, setSendNotice] = useState<string>();
  const [preferences, setPreferences] = useState(() => loadPreferences(storage));
  const preferencesRef = useRef(preferences);
  const personaApplicationGeneration = useRef(0);
  const personaReplaySession = useRef<DesktopSession | undefined>(undefined);
  const [personaNotice, setPersonaNotice] = useState<string>();
  const [view, setView] = useState<View>(openChatId ? "past" : "chat");
  const [menuOpen, setMenuOpen] = useState(false);
  const [voiceOpen, setVoiceOpen] = useState(false);
  const [voiceLossSeen, setVoiceLossSeen] = useState(false);
  const [voiceFault, setVoiceFault] = useState<VoiceFault>();
  const [voiceToast, setVoiceToast] = useState<string>();
  const [history, setHistory] = useState<ConversationSummary[]>([]);
  const [selectedHistory, setSelectedHistory] = useState<ConversationHistory>();
  const [historyError, setHistoryError] = useState<string>();
  /** Counts the readings of the list of chats; the first one failing is the only one asked for again. */
  const [historyReading, setHistoryReading] = useState(1);
  const [historyUnread, setHistoryUnread] = useState(false);
  const [historyReconciliationCheckpoint, setHistoryReconciliationCheckpoint] =
    useState<HistoryReconciliationCheckpoint>();
  const [pastError, setPastError] = useState<string>();
  const [continuationPending, setContinuationPending] = useState(false);
  const [continuationNotice, setContinuationNotice] = useState<string>();
  const [recoveredCarriedContext, setRecoveredCarriedContext] =
    useState<CarriedConversationContext>();
  const [operationError, setOperationError] = useState<string>();
  /** Set while the session is closed on purpose, so its end is not shown as a failure. */
  const [leaving, setLeaving] = useState<Exit>();
  /** Where the person wanted to go when a chat could not be saved. */
  const [heldExit, setHeldExit] = useState<Exit>();
  const [slowStart, setSlowStart] = useState(false);
  /** The runtime still knows a chat that was deleted, until it is started anew. */
  const [restartOwed, setRestartOwed] = useState(false);
  /** The chat on screen: which saved chat it is, and where it begins in the session's turns. */
  const [activeChatId, setActiveChatId] = useState<string>();
  const [chatStart, setChatStart] = useState(0);
  const [contextForgotten, setContextForgotten] = useState(false);
  const currentConversation = useRef<ActiveConversation | undefined>(undefined);
  const historyTurnOffset = useRef(0);
  const lastPersistedState = useRef("");
  const latestSessionState = useRef(session.state);
  const historyWrite = useRef(Promise.resolve());
  const lastSaved = useRef<{ id: string; revision: HistoryRevision } | undefined>(undefined);
  /** What the store refused, by chat; the next successful save of a chat takes it out. */
  const unsavedChats = useRef(new Map<string, ActiveConversation>());
  /** Chats that are gone for good, so that nothing written late brings them back. */
  const deletedChats = useRef(new Set<string>());
  /** Counts the ways out taken: only the last one leads anywhere, and none once this is gone. */
  const exits = useRef(0);
  const sentAt = useRef(0);
  const menuButton = useRef<HTMLButtonElement>(null);
  const content = useRef<HTMLElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  const talkButton = useRef<HTMLButtonElement>(null);
  const voiceBarButton = useRef<HTMLButtonElement>(null);
  const restoreFocusAfterVoice = useRef(false);
  const voiceEnding = useRef(false);
  const voiceHasRun = useRef(false);
  const voiceControlOperation = useRef(0);
  const typedResume = useRef<{ sessionId: bigint; turnCount: number } | undefined>(undefined);
  const pausedForComposerSession = useRef<bigint | undefined>(undefined);
  const composerFocused = useRef(false);
  /** How many turns there were when voice began: older ones are not its captions. */
  const turnsBeforeVoice = useRef(0);
  const captionedVoice = useRef<bigint | undefined>(undefined);
  const firstChatOpened = useRef(false);

  const { phase, status, voice } = sessionState;
  const runtimeHealthy = phase === "ready" || phase === "streaming";
  const personaAvailable = status.capabilities.includes("persona_control");
  const memoryAvailable = status.memoryEnabled
    && status.memoryLocation === "local"
    && status.capabilities.includes("memory_inspection");
  const voiceConfigured = voice.availability === "configured";
  const voiceRunning = voice.session !== "idle"
    && (voice.session !== "error" || voice.sessionId !== undefined);
  const runtimeFailed = phase === "failed" || phase === "closed";
  const continuing = continuationPending || sessionState.continuation.inProgress;
  const lastSeedOperationId = status.lastContextSeedOperationId ?? null;
  const historyReconciliationPending =
    historyReconciliationCheckpoint?.historyStore !== historyStore
    || historyReconciliationCheckpoint?.operationId !== lastSeedOperationId;
  const historyReconciliationPendingRef = useRef(historyReconciliationPending);
  historyReconciliationPendingRef.current = historyReconciliationPending;
  const needsAttention = !leaving && (runtimeFailed || operationError !== undefined);
  /** Why nothing new can start right now; undefined when everything can. */
  const busyReason = leaving
    ? "One moment."
    : historyReconciliationPending
      ? "Your chats are still loading."
      : needsAttention
        ? "Restart me first."
        : continuing
          ? "This chat is being made ready."
          : voiceRunning
            ? "End voice first."
            : phase === "streaming"
              ? "Wait for the reply to finish, or stop it."
              : undefined;
  const carried = contextForgotten
    ? undefined
    : recoveredCarriedContext ?? sessionState.continuation.carriedContext;
  const turns = leaving === "new-chat" ? [] : sessionState.turns.slice(chatStart);
  const canShowVoice = voiceOpen
    && runtimeHealthy
    && voiceConfigured
    && operationError === undefined
    && !historyReconciliationPending;

  const remembered = useRemembered({
    canRead: memoryAvailable && busyReason === undefined,
    currentTurnId: () => latestSessionState.current.turns
      .filter((turn) => turn.state !== "streaming").at(-1)?.turnId.toString(),
    enabled: memoryAvailable,
    onRemembered: () => setVoiceToast("Remembered something new"),
    session,
  });
  useEffect(() => {
    if (!voiceToast) return;
    const timer = setTimeout(() => setVoiceToast(undefined), toastMs);
    return () => clearTimeout(timer);
  }, [remembered.signal, voiceToast]);

  // Listens before the workspace is shown, so nothing sent in between is missed.
  useLayoutEffect(() => session.subscribe((state) => {
    latestSessionState.current = state;
    if (state.voice.sessionId === undefined || state.voice.sessionId !== captionedVoice.current) {
      captionedVoice.current = state.voice.sessionId;
      turnsBeforeVoice.current = state.turns.length;
    }
    setSessionState(state);
    if (state.continuation.carriedContext) {
      setRecoveredCarriedContext(state.continuation.carriedContext);
    }
    persistConversation(state);
  }), [session, historyStore]);
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const conversations = await historyStore.list();
        if (cancelled) return;
        const reconciled = await reconcilePreparingHistory(historyStore, conversations, lastSeedOperationId);
        if (!cancelled) {
          setHistoryUnread(false);
          setHistory((current) => mergeHistory(reconciled.conversations, current));
          if (reconciled.activeBranch && !currentConversation.current) {
            activateContinuationBranch(reconciled.activeBranch, {
              confirmationPending: reconciled.confirmationPending,
              focusComposer: false,
            });
          }
        }
      } catch {
        if (cancelled) return;
        setHistoryUnread(true);
      } finally {
        if (!cancelled) {
          setHistoryReconciliationCheckpoint({ historyStore, operationId: lastSeedOperationId });
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [historyReading, historyStore, lastSeedOperationId]);
  useEffect(() => {
    if (historyReconciliationPending || firstChatOpened.current) return;
    firstChatOpened.current = true;
    if (openChatId && !currentConversation.current) void openHistory(openChatId);
  }, [historyReconciliationPending]);
  useEffect(() => {
    onPastChat(view === "past" ? selectedHistory?.id : undefined);
    return () => onPastChat(undefined);
  }, [selectedHistory?.id, view]);
  useEffect(() => {
    if (leaving !== "new-chat") return;
    const timer = setTimeout(() => setSlowStart(true), slowStartMs);
    return () => {
      clearTimeout(timer);
      setSlowStart(false);
    };
  }, [leaving]);
  useEffect(() => {
    if (!restartOwed || busyReason !== undefined || heldExit) return;
    void leave("new-chat");
  }, [busyReason, heldExit, restartOwed]);
  useEffect(() => composer.current?.focus(), []);
  useEffect(() => () => {
    exits.current += 1;
  }, []);
  useEffect(() => {
    if (voiceOpen || !restoreFocusAfterVoice.current || (voiceEnding.current && voiceRunning)) return;
    restoreFocusAfterVoice.current = voiceEnding.current = false;
    // Only when it was lost: whoever went on typing would press the pearl with the next space.
    if (document.activeElement && document.activeElement !== document.body) return;
    // Never the message field: focusing it pauses the microphone.
    (voiceBarButton.current ?? talkButton.current ?? content.current)?.focus();
  }, [voiceOpen, voiceRunning]);
  useEffect(() => {
    const unavailable = (view === "memory" && memoryAvailable && busyReason !== undefined)
      || (view === "personality" && (!personaAvailable || busyReason !== undefined));
    if (unavailable) setView("chat");
  }, [busyReason, memoryAvailable, personaAvailable, view]);
  useEffect(() => {
    if (historyReconciliationPending || personaReplaySession.current === session) return;
    personaReplaySession.current = session;
    // Once per connected session, after history ownership is settled: the runtime starts with the
    // personality of its configuration file and does not know the one chosen here.
    const chosen = preferencesRef.current;
    const generation = personaApplicationGeneration.current;
    const persona = chosen.persona ?? chosen.personaPresets.find(
      (preset) => preset.name === chosen.activePresetName,
    )?.persona;
    if (!persona || !personaAvailable) return;
    void session.updatePersona(persona).catch(() => {
      const current = preferencesRef.current;
      if (
        personaApplicationGeneration.current !== generation
        || current.activePresetName !== chosen.activePresetName
      ) return;
      updatePreferences({ ...current, activePresetName: null });
      setPersonaNotice("Your chosen personality could not be set. Open Personality to set it again.");
    });
  }, [historyReconciliationPending, session]);
  useEffect(() => {
    const pending = typedResume.current;
    if (voice.session !== "active") typedResume.current = undefined;
    if (pending && voice.sessionId !== pending.sessionId) {
      typedResume.current = undefined;
      return;
    }
    if (
      pending
      && phase === "ready"
      && sessionState.turns.length > pending.turnCount
      && voice.session === "active"
      && voice.capture === "paused"
      && pausedForComposerSession.current === pending.sessionId
    ) {
      typedResume.current = undefined;
      resumeAfterTyping();
    }
  }, [phase, sessionState.turns.length, voice.capture, voice.session, voice.sessionId]);
  useEffect(() => {
    if (!composerFocused.current) resumeIfNothingIsBeingTyped();
  }, [draft, phase, voice.capture, voice.session, voice.sessionId]);
  useEffect(() => {
    const ownedSessionId = pausedForComposerSession.current;
    if (ownedSessionId !== undefined && voice.sessionId !== ownedSessionId) {
      pausedForComposerSession.current = undefined;
    }
    if (
      composerFocused.current
      && voice.session === "active"
      && voice.capture === "listening"
      && voice.sessionId !== undefined
      && pausedForComposerSession.current !== voice.sessionId
    ) {
      requestComposerPause();
    }
  }, [voice.capture, voice.session, voice.sessionId]);
  useEffect(() => {
    if (!voiceOpen) {
      voiceHasRun.current = false;
      return;
    }
    if (!canShowVoice) closeVoice();
    else if (voiceRunning) voiceHasRun.current = true;
    else if (voice.session === "idle" && voiceHasRun.current) closeVoice();
  }, [canShowVoice, voice.session, voiceOpen, voiceRunning]);

  const voiceLost = voice.session === "error" && !voiceRunning;
  useEffect(() => {
    if (voiceRunning) setVoiceLossSeen(false);
    else if (voiceLost && canShowVoice) setVoiceLossSeen(true);
  }, [canShowVoice, voiceLost, voiceRunning]);

  const updatePreferences = (nextPreferences: Preferences) => {
    preferencesRef.current = nextPreferences;
    setPreferences(nextPreferences);
    savePreferences(storage, nextPreferences);
  };

  const persistConversation = (state: ConversationSessionState) => {
    const existing = currentConversation.current;
    const carriedTurns = existing?.turns.filter((turn) => turn.origin === "continued_context") ?? [];
    const capacity = storedTurnLimit - carriedTurns.length;
    const unstored = state.turns.slice(historyTurnOffset.current);
    const stored = unstored.slice(0, capacity);
    const lastTurn = stored.at(-1);
    if (!lastTurn) return;
    const persistenceState = `${historyTurnOffset.current}:${state.turns.length}:${lastTurn.state}:${state.phase}`;
    if (persistenceState === lastPersistedState.current) return;
    lastPersistedState.current = persistenceState;

    const now = Date.now();
    const conversation: ActiveConversation = {
      id: existing?.id ?? createConversationId(now),
      title: existing?.title ?? conversationTitle(stored[0]!.transcript),
      createdAtMs: existing?.createdAtMs ?? now,
      updatedAtMs: now,
      revision: existing?.revision,
      continuedFromId: existing?.continuedFromId ?? null,
      continuationOperationId: existing?.continuationOperationId ?? null,
      continuationState: existing?.continuationState ?? null,
      turns: [
        ...carriedTurns,
        ...stored.map((turn) => ({
          turnId: turn.turnId.toString(),
          transcript: turn.transcript,
          response: turn.response,
          state: turn.state,
          failureMessage: turn.failure?.message ?? null,
          origin: "live" as const,
        })),
      ],
    };
    currentConversation.current = conversation;
    setActiveChatId(conversation.id);
    store(conversation);
    if (unstored.length > capacity) {
      historyTurnOffset.current += capacity;
      currentConversation.current = undefined;
      persistConversation(state);
    }
  };

  const store = (conversation: ActiveConversation) => {
    historyWrite.current = historyWrite.current.then(async () => {
      if (deletedChats.current.has(conversation.id)) return;
      const active = currentConversation.current;
      const expectedRevision = active?.id === conversation.id
        ? active.revision
        : lastSaved.current?.id === conversation.id
          ? lastSaved.current.revision
          : conversation.revision;
      const { revision: _revision, ...write } = conversation;
      const result = await historyStore.save(write, expectedRevision);
      const saved: ConversationHistory = { ...write, revision: result.revision };
      lastSaved.current = { id: conversation.id, revision: result.revision };
      if (unsavedChats.current.delete(conversation.id) && unsavedChats.current.size === 0) {
        setHistoryError((current) => current === notSavedMessage ? undefined : current);
        setHeldExit(undefined);
      }
      if (currentConversation.current?.id === conversation.id) {
        currentConversation.current = { ...currentConversation.current, revision: result.revision };
      }
      setHistory((current) => [
        summaryOf(saved),
        ...current.filter((item) => item.id !== conversation.id),
      ]);
    }).catch(() => {
      unsavedChats.current.set(conversation.id, conversation);
      setHistoryError(notSavedMessage);
    });
  };

  /** Whether everything said is stored, after one more try for what was refused. */
  const chatsStored = async (): Promise<boolean> => {
    await historyWrite.current;
    for (const chat of [...unsavedChats.current.values()]) store(chat);
    await historyWrite.current;
    return unsavedChats.current.size === 0;
  };

  /** What is said from now on is another chat: the runtime no longer knows the one on screen. */
  const beginFreshChat = () => {
    const turnCount = latestSessionState.current.turns.length;
    historyTurnOffset.current = turnCount;
    currentConversation.current = undefined;
    lastPersistedState.current = "";
    setActiveChatId(undefined);
    setChatStart(turnCount);
    setContextForgotten(true);
    setRecoveredCarriedContext(undefined);
    setContinuationNotice(undefined);
    remembered.clear();
  };

  /** Closes the session and goes on from there, unless something said would be lost by it. */
  const leave = async (exit: Exit, { evenUnsaved = false } = {}) => {
    const run = ++exits.current;
    setLeaving(exit);
    setHeldExit(undefined);
    const hold = () => {
      setLeaving(undefined);
      setHeldExit(exit);
    };
    const stored = await chatsStored();
    if (run !== exits.current) return;
    if (!stored && !evenUnsaved) return hold();
    try {
      await session.close();
    } catch {
      if (run !== exits.current) return;
      // Restart and Change setup are the way out of just this.
      if (exit === "new-chat" || exit === "off") {
        setLeaving(undefined);
        setView("chat");
        setOperationError("I did not stop cleanly. Restart me, or change the setup.");
        return;
      }
    }
    // Closing stores the end of the last turn.
    const storedToTheEnd = await chatsStored();
    if (run !== exits.current) return;
    if (!storedToTheEnd && !evenUnsaved) return hold();
    // Restart leads back to what was read; a chat begun after a deletion must not vanish either.
    // One that was never stored cannot be opened again.
    const live = currentConversation.current;
    const interrupted = live?.revision === undefined ? undefined : live.id;
    switch (exit) {
      case "new-chat":
        return onNewChat({ draft, openChatId: restartOwed ? interrupted : undefined });
      case "restart":
        return onRestart({ draft, openChatId: view === "past" ? selectedHistory?.id : interrupted });
      case "setup":
        return onChangeSetup();
      default:
        return onDisconnected();
    }
  };

  const startNewChat = () => {
    setMenuOpen(false);
    if (busyReason !== undefined) return;
    setView("chat");
    // A new gateway is a new memory of the conversation, so this is a real new chat.
    if (restartOwed || turns.length > 0 || carried) void leave("new-chat");
    else if (composer.current) composer.current.focus();
    else focusLater(() => composer.current);
  };
  const startNewChatRef = useRef(startNewChat);
  startNewChatRef.current = startNewChat;
  useEffect(() => {
    const shortcut = (event: KeyboardEvent) => {
      if (!event.metaKey || event.shiftKey || event.altKey || event.key.toLowerCase() !== "n") return;
      event.preventDefault();
      startNewChatRef.current();
    };
    document.addEventListener("keydown", shortcut);
    return () => document.removeEventListener("keydown", shortcut);
  }, []);

  /** A way out that does not wait for a reply or voice, only for the chats to be settled. */
  const leaveOnRequest = (exit: Exit) => {
    if (!historyReconciliationPendingRef.current) void leave(exit);
  };

  const openHistory = async (id: string) => {
    setMenuOpen(false);
    setHistoryError(undefined);
    setPastError(undefined);
    if (currentConversation.current?.id === id) {
      setView("chat");
      return;
    }
    try {
      const conversation = await historyStore.get(id);
      if (!conversation) {
        setHistoryError("That chat no longer exists.");
        setHistory((current) => current.filter((item) => item.id !== id));
        if (!selectedHistory) setView("chat");
        return;
      }
      setSelectedHistory(conversation);
      setHistory((current) => current.map((item) => item.id === id ? summaryOf(conversation) : item));
      setView("past");
    } catch {
      setHistoryError("That chat could not be opened.");
      if (!selectedHistory) setView("chat");
    }
  };

  const deleteHistory = async (id: string, revision: HistoryRevision) => {
    setHistoryError(undefined);
    setPastError(undefined);
    try {
      const deletion = historyWrite.current.then(async () => {
        const current = currentConversation.current;
        await historyStore.delete(id, current?.id === id ? current.revision ?? revision : revision);
        deletedChats.current.add(id);
      });
      historyWrite.current = deletion.catch(() => undefined);
      await deletion;
      const live = currentConversation.current?.id === id;
      setHistory((current) => current.filter((item) => item.id !== id));
      if (selectedHistory?.id === id) {
        setSelectedHistory(undefined);
        setView("chat");
      }
      unsavedChats.current.delete(id);
      if (live) {
        beginFreshChat();
        setRestartOwed(true);
      }
    } catch (error) {
      const message = deletionProblem(error);
      if (selectedHistory?.id === id && view === "past") setPastError(message);
      else setHistoryError(message);
      throw error;
    }
  };

  const activateContinuationBranch = (
    branch: ConversationHistory,
    options: { confirmationPending: boolean; focusComposer: boolean },
  ) => {
    const turnCount = latestSessionState.current.turns.length;
    currentConversation.current = branch;
    historyTurnOffset.current = turnCount;
    lastPersistedState.current = "";
    setActiveChatId(branch.id);
    setChatStart(turnCount);
    setContextForgotten(false);
    setRecoveredCarriedContext(carriedContextOf(branch));
    setContinuationNotice(options.confirmationPending
      ? "You can go on. One detail about this chat is not saved yet and will be put right next time."
      : undefined);
    setHistory((current) => [
      summaryOf(branch),
      ...current.filter((item) => item.id !== branch.id),
    ]);
    setSelectedHistory(undefined);
    setView("chat");
    if (options.focusComposer) {
      remembered.clear();
      setTimeout(() => composer.current?.focus(), 0);
    }
  };

  const continueChat = async () => {
    const source = selectedHistory;
    if (!source || continuing || historyReconciliationPendingRef.current) return;
    const problem = continuationProblem(source);
    setPastError(problem);
    if (problem) return;
    setContinuationPending(true);
    setContinuationNotice(undefined);
    let prepared: PreparedContinuation;
    try {
      await historyWrite.current;
      if (historyReconciliationPendingRef.current) return;
      if (continuationReason(latestSessionState.current, operationError)) return;
      try {
        prepared = await historyStore.prepareContinuation(source.id, source.revision);
      } catch (error) {
        setPastError(preparationProblem(error));
        return;
      }
      try {
        await session.continueWithSeed({
          sourceId: source.id,
          sourceTitle: chatTitle(source),
          operationId: prepared.operationId,
          exchanges: prepared.seed,
          bytes: contextBytes(prepared.seed),
        });
      } catch (error) {
        if (isDefiniteContinuationRejection(error)) {
          try {
            await historyStore.delete(prepared.branch.id, prepared.branch.revision);
            setHistory((current) => current.filter((item) => item.id !== prepared.branch.id));
          } catch {
            // The next start keeps and names any copy whose removal is uncertain.
          }
          setPastError("This chat could not be continued. Nothing was changed.");
          return;
        }
        let branch = prepared.branch;
        try {
          const result = await historyStore.setContinuationState(branch.id, branch.revision, "unconfirmed");
          branch = { ...branch, continuationState: "unconfirmed", revision: result.revision };
        } catch {
          // Keep the copy as it is; a later start recognises it by its operation.
        }
        setHistory((current) => [
          summaryOf(branch),
          ...current.filter((item) => item.id !== branch.id),
        ]);
        setPastError(
          "I stopped before this chat was ready. A copy is saved in your chats. Restart me, then open it and continue.",
        );
        return;
      }

      activateContinuationBranch(prepared.branch, { confirmationPending: false, focusComposer: true });
      const confirmation = await confirmContinuationState(historyStore, prepared.branch);
      activateContinuationBranch(confirmation.branch, {
        confirmationPending: !confirmation.verified,
        focusComposer: false,
      });
    } finally {
      setContinuationPending(false);
    }
  };

  const runVoiceControl = (control: () => Promise<void>, errorMessage: string) => {
    if (historyReconciliationPendingRef.current) return;
    const operation = ++voiceControlOperation.current;
    setVoiceFault(undefined);
    void control().then(
      () => {
        if (voiceControlOperation.current === operation) setVoiceFault(undefined);
      },
      () => {
        if (voiceControlOperation.current === operation) {
          setVoiceFault({ message: errorMessage, retry: control });
        }
      },
    );
  };

  const startVoice = () => runVoiceControl(
    () => session.startVoice(),
    "Voice could not start. Check in System Settings that this app may use the microphone, then try again.",
  );

  /** One press: the person asked to talk, so the microphone goes on. */
  const talk = () => {
    setVoiceOpen(true);
    if (!voiceRunning) startVoice();
  };

  const closeVoice = () => {
    restoreFocusAfterVoice.current = true;
    setVoiceOpen(false);
  };

  /** To the message field, or past it while voice is on: focusing it pauses the microphone. */
  const focusChat = () => focusLater(() => voiceRunning ? voiceBarButton.current : composer.current);

  const endVoice = () => {
    typedResume.current = undefined;
    pausedForComposerSession.current = undefined;
    if (!voiceRunning) {
      setVoiceFault(undefined);
      closeVoice();
      return;
    }
    runVoiceControl(async () => {
      // Said beforehand: what takes the place of End is there the moment voice is over.
      restoreFocusAfterVoice.current = voiceEnding.current = true;
      try {
        await session.stopVoice();
      } catch (error) {
        restoreFocusAfterVoice.current = voiceEnding.current = false;
        throw error;
      }
      setVoiceOpen(false);
    }, "Voice could not stop. Try again.");
  };

  const mute = (muted: boolean) => {
    // From here on the person decides, not the message field.
    typedResume.current = undefined;
    pausedForComposerSession.current = undefined;
    if (muted) {
      runVoiceControl(() => session.pauseVoiceCapture(), "The microphone could not be muted. Try again, or end voice.");
    } else {
      runVoiceControl(() => session.resumeVoiceCapture(), microphoneOffMessage);
    }
  };

  const requestComposerPause = () => {
    const sessionId = voice.sessionId;
    if (sessionId === undefined) return;
    pausedForComposerSession.current = sessionId;
    runVoiceControl(
      () => session.pauseVoiceCapture(),
      "The microphone could not be paused. Try again, or end voice before you type.",
    );
  };

  const resumeAfterTyping = () => {
    pausedForComposerSession.current = undefined;
    runVoiceControl(() => session.resumeVoiceCapture(), microphoneOffMessage);
  };

  const resumeIfNothingIsBeingTyped = () => {
    if (
      draft.trim() === ""
      && phase === "ready"
      && voice.session === "active"
      && voice.capture === "paused"
      && voice.sessionId !== undefined
      && pausedForComposerSession.current === voice.sessionId
      && typedResume.current === undefined
    ) {
      resumeAfterTyping();
    }
  };

  const voiceNeedsPause = voiceRunning && voice.capture !== "paused";
  const canSubmit = phase === "ready" && !voiceNeedsPause && !leaving
    && operationError === undefined && !continuing && !historyReconciliationPending;

  const send = (text: string) => {
    if (voice.sessionId !== undefined && voice.capture === "paused") {
      typedResume.current = { sessionId: voice.sessionId, turnCount: sessionState.turns.length };
    }
    setSendNotice(undefined);
    setPersonaNotice(undefined);
    sentAt.current = Date.now();
    void Promise.resolve(session.send(text)).catch(() => {
      typedResume.current = undefined;
      setDraft((current) => current === "" ? text : current);
      setSendNotice(utf8Bytes(text) > MAX_CONVERSATION_MESSAGE_BYTES
        ? "This message is too long to send. Shorten it and try again."
        : "The message was not sent. Try again.");
    });
  };

  const submit = () => {
    const transcript = draft.trim();
    if (!transcript || !canSubmit || historyReconciliationPendingRef.current) return;
    send(transcript);
    setDraft("");
  };

  const stop = async () => {
    if (Date.now() - sentAt.current < doubleClickMs) return;
    setOperationError(undefined);
    try {
      await session.interrupt();
    } catch (error) {
      if (error instanceof CommandRejectedError || !latestSessionState.current.activeTurn) return;
      setOperationError("I could not stop the reply. Restart me to go on.");
    }
  };

  const voiceProblem = voiceFault?.message ?? voiceErrorText(voice, voiceRunning);
  const retryVoice = voiceFault
    ? () => runVoiceControl(voiceFault.retry, voiceFault.message)
    : voiceLost
      ? talk
      : undefined;
  const voiceBar = (voiceRunning || (voiceLost && !voiceLossSeen)) && !canShowVoice && !leaving && !runtimeFailed ? (
    <VoiceBar
      label={voiceStateLabel(voice)}
      onDismiss={voiceLost ? () => setVoiceLossSeen(true) : undefined}
      onEnd={endVoice}
      onOpen={() => setVoiceOpen(true)}
      openRef={voiceBarButton}
      problem={voiceProblem}
      retry={voiceFault || voiceLost ? retryVoice : undefined}
      state={pearlState(voice)}
      stopping={voice.session === "stopping"}
    />
  ) : undefined;
  // What was said last stays to be read until the person speaks again.
  const spokenTurn = sessionState.activeTurn ?? sessionState.turns.slice(turnsBeforeVoice.current).at(-1);
  const reasonFor = (reason: string | undefined) => ({ enabled: reason === undefined, reason });
  const whenSettled = reasonFor(historyReconciliationPending ? "Your chats are still loading." : undefined);
  const banner = heldExit ? (
    <Banner
      actions={[
        { enabled: true, label: "Try again", onSelect: () => void leave(heldExit) },
        { enabled: true, label: "Go on without saving", onSelect: () => void leave(heldExit, { evenUnsaved: true }) },
      ]}
      message="I could not save this chat on this Mac, so I kept it open. Check that the disk is not full, then try again."
    />
  ) : needsAttention ? (
    <Banner
      actions={[
        { ...whenSettled, label: "Restart", onSelect: () => leaveOnRequest("restart") },
        { ...whenSettled, label: "Change setup", onSelect: () => leaveOnRequest("setup") },
      ]}
      message={operationError ?? "I stopped working. Press Restart and your chat will be here to continue."}
    />
  ) : slowStart ? (
    <Banner
      actions={[{ enabled: true, label: "Cancel", onSelect: () => onCancelNewChat(draft) }]}
      message="The new chat is taking longer than usual."
    />
  ) : undefined;

  return (
    <>
      <div aria-hidden={canShowVoice || undefined} className="shell" inert={canShowVoice}>
        <Sidebar
          activeChatId={view === "past" ? selectedHistory?.id : view === "chat" ? activeChatId : undefined}
          chats={history}
          chatsProblem={historyError}
          onRetryChats={historyUnread
            ? () => {
              setHistoryUnread(false);
              setHistoryReading((current) => current + 1);
            }
            : undefined}
          memory={{ ...reasonFor(memoryAvailable ? busyReason : undefined), waiting: remembered.waiting }}
          newChat={reasonFor(busyReason)}
          onAppearance={() => {
            setMenuOpen(false);
            setView("appearance");
          }}
          onClose={() => setMenuOpen(false)}
          onDeleteChat={deleteHistory}
          onMemory={() => {
            setMenuOpen(false);
            setView("memory");
          }}
          onNewChat={startNewChat}
          onOpenChat={(id) => void openHistory(id)}
          onPersonality={() => {
            setMenuOpen(false);
            setPersonaNotice(undefined);
            setView("personality");
          }}
          open={menuOpen}
          opener={menuButton}
          personality={reasonFor(personaAvailable
            ? busyReason
            : "This setup does not let you change the personality.")}
          place={view}
        />
        <main className="content" ref={content} tabIndex={-1}>
          <header className="topbar" data-tauri-drag-region="">
            <button
              aria-expanded={menuOpen}
              aria-label="Chats and settings"
              className="icon-button menu-button"
              onClick={() => setMenuOpen(true)}
              ref={menuButton}
              type="button"
            >
              <Icon name="menu" />
            </button>
            <StatusMenu
              attention={needsAttention}
              changeSetup={{ ...reasonFor(leavingReason()), onSelect: () => leaveOnRequest("setup") }}
              turnOff={{
                ...reasonFor(needsAttention ? "I am not running." : leavingReason()),
                onSelect: () => leaveOnRequest("off"),
              }}
              local={status.components.every((component) => component.executionLocation === "local")}
              readings={readings()}
            />
          </header>
          {view === "past" ? selectedHistory ? (
            <PastChat
              chat={selectedHistory}
              continueChat={{
                ...reasonFor(leaving || historyReconciliationPending
                  ? busyReason
                  : continuationReason(sessionState, operationError)),
                onSelect: () => void continueChat(),
              }}
              continuing={continuing}
              onDelete={async () => {
                await deleteHistory(selectedHistory.id, selectedHistory.revision);
                focusChat();
              }}
              problem={pastError}
            />
          ) : (
            <div aria-busy="true" className="page" />
          ) : view === "memory" ? (
            <MemoryPane
              available={memoryAvailable}
              canChange={status.capabilities.includes("memory_mutation")}
              onChanged={remembered.refresh}
              onChangeSetup={() => leaveOnRequest("setup")}
              refreshSignal={remembered.signal}
              session={session}
            />
          ) : view === "appearance" ? (
            <AppearancePane storage={storage} />
          ) : view === "personality" && !historyReconciliationPending ? (
            <PersonalityPane
              onPersonaApplied={({ fresh }) => {
                personaApplicationGeneration.current += 1;
                if (fresh) beginFreshChat();
              }}
              onPreferencesChange={updatePreferences}
              preferences={preferences}
              session={session}
            />
          ) : (
            <Chat
              banner={banner}
              carried={carried && leaving !== "new-chat"
                ? { title: carried.sourceTitle, exchanges: carried.exchanges }
                : undefined}
              composer={{
                canSend: canSubmit && draft.trim().length > 0,
                disabled: runtimeFailed || leaving !== undefined,
                hint: composerHint(),
                notice: sendNotice,
                ref: composer,
                value: draft,
              }}
              notice={continuationNotice ?? personaNotice}
              onBlur={() => {
                composerFocused.current = false;
                resumeIfNothingIsBeingTyped();
              }}
              onChange={(value) => {
                setSendNotice(undefined);
                setDraft(value);
              }}
              onFocus={() => {
                composerFocused.current = true;
                if (!historyReconciliationPendingRef.current && voice.capture === "listening") {
                  requestComposerPause();
                }
              }}
              onOpenMemory={() => setView("memory")}
              onRetry={canSubmit
                ? (turnId) => {
                  send(sessionState.turns.find((turn) => turn.turnId.toString() === turnId)!.transcript);
                  composer.current?.focus();
                }
                : undefined}
              onSend={submit}
              onStop={() => void stop()}
              remembered={{
                canAnswer: busyReason === undefined,
                forget: remembered.forget,
                keep: remembered.keep,
                lines: remembered.lines,
                unread: remembered.unread,
              }}
              spoken={voiceRunning}
              starting={leaving === "new-chat"}
              streaming={phase === "streaming"}
              talk={voiceConfigured
                ? { ...reasonFor(voiceRunning ? undefined : busyReason), buttonRef: talkButton, onSelect: talk }
                : undefined}
              turns={turns.map((turn) => ({
                id: turn.turnId.toString(),
                mine: turn.transcript,
                reply: turn.response,
                state: turn.state,
                problem: replyProblem(turn.failure),
              }))}
              voiceBar={voiceBar}
            />
          )}
          {view !== "chat" && (banner || voiceBar) ? <div className="chat-foot">{banner}{voiceBar}</div> : null}
        </main>
      </div>
      {canShowVoice ? (
        <VoiceFocus
          heard={voice.partialTranscript
            || (voice.visual === "error" ? voice.lastHeardTranscript : undefined)
            || spokenTurn?.transcript
            || ""}
          onBack={closeVoice}
          onEnd={endVoice}
          onMute={mute}
          onPreferencesChange={updatePreferences}
          preferences={preferences}
          problem={voiceProblem}
          reducedMotion={prefersReducedMotion()}
          reply={voice.partialTranscript ? "" : spokenTurn?.response ?? ""}
          retry={retryVoice}
          toast={voiceToast}
          voice={voice}
          waiting={phase === "streaming"}
        />
      ) : null}
    </>
  );

  /** Leaving needs only the chats to be settled; a reply or voice is stopped by it. */
  function leavingReason(): string | undefined {
    if (leaving) return "One moment.";
    if (historyReconciliationPending) return "Your chats are still loading.";
    return continuing ? "This chat is being made ready." : undefined;
  }

  function composerHint(): string | undefined {
    if (needsAttention || phase === "streaming") return undefined;
    if (leaving) return leaving === "new-chat" ? "Getting a new chat ready…" : "One moment…";
    if (historyReconciliationPending) return "Your chats are still loading.";
    if (continuing) return "This chat is being made ready.";
    if (!voiceRunning) return undefined;
    if (voice.capture !== "paused") {
      return voice.capture === "pausing" || pausedForComposerSession.current === voice.sessionId
        ? "Pausing the microphone…"
        : "Click the field to type. The microphone pauses meanwhile.";
    }
    return pausedForComposerSession.current === voice.sessionId
      ? "The microphone is paused while you type. It goes on after the reply."
      : undefined;
  }

  function readings(): StatusReading[] {
    const chats: StatusReading = {
      label: "Chats",
      value: "On this Mac",
      action: {
        label: "Show in Finder",
        onSelect: () => void historyStore.reveal().catch(() => setHistoryError("Finder could not be opened.")),
      },
    };
    if (runtimeFailed) return [{ label: "Model", value: "Not running" }, chats];
    const devices = voiceRunning ? voice.devices : undefined;
    return [
      { label: "Model", value: modelName(status.modelId) },
      { label: "Voice", value: voiceReading(voice, voiceRunning) },
      {
        label: "Memory",
        value: memoryAvailable ? "On" : status.memoryEnabled ? "Not available" : "Off",
      },
      ...(voiceConfigured
        ? [{ label: "Microphone", value: !voiceRunning ? "Off" : devices?.inputLabel ?? "On" }]
        : []),
      ...(devices ? [{ label: "Speaker", value: devices.outputLabel }] : []),
      chats,
    ];
  }
}

const modelSilent = "The model did not answer. Check that Ollama is open";
const notSavedMessage = "This chat could not be saved on this Mac.";
const microphoneOffMessage = "The microphone could not be turned on again. Try again, or end voice.";

function continuationReason(
  state: ConversationSessionState,
  operationError: string | undefined,
): string | undefined {
  if (operationError || state.phase === "failed" || state.phase === "closed") {
    return "Restart me before you continue this chat.";
  }
  if (!state.status.capabilities.includes("conversation_context_seed")) {
    return "This setup cannot continue old chats.";
  }
  if (state.continuation.inProgress) return "This chat is being made ready.";
  const voiceSettled = state.voice.session === "idle"
    || (state.voice.session === "error" && state.voice.sessionId === undefined);
  if (!voiceSettled || state.voice.capture !== "stopped") return "End voice before you continue this chat.";
  if (state.phase === "streaming") return "Wait for the reply in the other chat to finish.";
  return undefined;
}

function voiceErrorText(voice: VoiceSessionState, running: boolean): string | undefined {
  if (!running) {
    if (!voice.error && voice.session !== "error") return undefined;
    return voice.error?.stage === "audio_capture"
      ? "Voice stopped working. Check the microphone, then try again."
      : "Voice stopped working. Try again.";
  }
  if (!voice.error) return undefined;
  if (voice.error.stage === "language_model") return `${modelSilent}, then say it again.`;
  return voice.capture === "listening"
    ? "Something went wrong, but I'm still listening. Say it again."
    : "Something went wrong, and you are muted. Unmute to say it again.";
}

/** Never the engine's own words: they name parts that nobody here has to know. */
function replyProblem(failure: ConversationSessionState["turns"][number]["failure"]): string | undefined {
  return failure?.stage === "language_model" ? `${modelSilent}, then try again.` : undefined;
}

function voiceReading(voice: VoiceSessionState, running: boolean): string {
  if (voice.availability === "unavailable") return "Not set up";
  if (voice.error || voice.session === "error") return "Needs attention";
  if (!running) return "Ready";
  return voice.capture === "paused" ? "On, muted" : "On";
}

function prefersReducedMotion(): boolean {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}
