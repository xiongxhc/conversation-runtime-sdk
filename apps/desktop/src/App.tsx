import { useEffect, useRef, useState } from "react";

import type {
  MemoryCursor,
  MemoryExtractedSummary,
  MemoryInspection,
  MemoryPage,
  PersonaState,
} from "conversation-runtime/browser";

import { ConnectingView } from "./components/ConnectingView.js";
import { SetupView } from "./components/SetupView.js";
import { Workspace } from "./components/Workspace.js";
import {
  conversationHistoryStore,
  type ConversationHistoryStore,
} from "./history/conversation-history.js";
import type { StorageLike } from "./preferences/preferences.js";
import {
  loadSetupPaths,
  saveSetupPaths,
  SetupPathsError,
} from "./preferences/setup.js";
import {
  ConversationSession,
  NotLocalOnlyError,
  type CarriedConversationContext,
  type ConversationSessionState,
} from "./runtime/conversation-session.js";
import { runtimeSetupClient, type RuntimeSetupClient } from "./runtime/runtime-setup.js";
import {
  RuntimeOpenError,
  TauriGatewayTransport,
  type RuntimePaths,
} from "./runtime/tauri-transport.js";

export interface DesktopSession {
  readonly state: ConversationSessionState;
  subscribe(listener: (state: ConversationSessionState) => void): () => void;
  send(transcript: string): Promise<bigint>;
  continueWithSeed(context: CarriedConversationContext): Promise<void>;
  listMemories(cursor?: MemoryCursor | null): Promise<MemoryPage>;
  inspectMemory(memoryId: bigint): Promise<MemoryInspection>;
  approveMemory(memoryId: bigint, expectedRevision: bigint): Promise<MemoryInspection>;
  deleteMemory(memoryId: bigint, expectedRevision: bigint): Promise<bigint>;
  onMemoryExtracted(listener: (summary: MemoryExtractedSummary) => void): () => void;
  getPersona(): Promise<PersonaState>;
  updatePersona(persona: PersonaState): Promise<PersonaState>;
  interrupt(): Promise<void>;
  startVoice(): Promise<void>;
  stopVoice(): Promise<void>;
  pauseVoiceCapture(): Promise<void>;
  resumeVoiceCapture(): Promise<void>;
  close(): Promise<void>;
}

export interface AppProps {
  connectSession?: (paths: RuntimePaths, signal: AbortSignal) => Promise<DesktopSession>;
  historyStore?: ConversationHistoryStore;
  setupClient?: RuntimeSetupClient;
  storage?: StorageLike;
}

const defaultConnectSession = async (
  paths: RuntimePaths,
  signal: AbortSignal,
): Promise<DesktopSession> => {
  const transport = await TauriGatewayTransport.start(paths);
  const cancel = () => void transport.close().catch(() => undefined);
  signal.addEventListener("abort", cancel, { once: true });
  if (signal.aborted) cancel();
  try {
    return await ConversationSession.connect(transport);
  } finally {
    signal.removeEventListener("abort", cancel);
  }
};

export function App({
  connectSession = defaultConnectSession,
  historyStore = conversationHistoryStore,
  setupClient = runtimeSetupClient,
  storage = window.localStorage,
}: AppProps) {
  const [setupPaths, setSetupPaths] = useState(() => loadSetupPaths(storage));
  const [connection, setConnection] =
    useState<{ session: DesktopSession; draft: string; openChatId?: string; run: number }>();
  /** What is shown while no assistant is connected. */
  const [place, setPlace] = useState<"setup" | "launch">(() => hasPaths(setupPaths) ? "launch" : "setup");
  const [problem, setProblem] = useState<string>();
  const [connecting, setConnecting] = useState(place === "launch");
  const latestConnectionRequest = useRef(0);
  const connectionAbort = useRef<AbortController | undefined>(undefined);
  /** What goes with the person from one connection to the next. */
  const keptDraft = useRef("");
  const pastChatOnScreen = useRef<string | undefined>(undefined);

  const connect = async (paths: RuntimePaths, options: { openChatId?: string; save?: boolean } = {}) => {
    const requestId = ++latestConnectionRequest.current;
    const abort = new AbortController();
    connectionAbort.current = abort;
    setConnecting(true);
    setProblem(undefined);
    try {
      if (options.save) {
        saveSetupPaths(storage, paths);
        setSetupPaths(paths);
      }
      const session = await connectSession(paths, abort.signal);
      if (requestId !== latestConnectionRequest.current || abort.signal.aborted) {
        await session.close().catch(() => undefined);
        return;
      }
      setConnection({
        session,
        draft: keptDraft.current,
        // What is being read stays; it is known only while the last workspace is still there.
        openChatId: pastChatOnScreen.current ?? options.openChatId,
        run: requestId,
      });
      keptDraft.current = "";
    } catch (error) {
      if (requestId !== latestConnectionRequest.current || abort.signal.aborted) return;
      setConnection(undefined);
      setProblem(connectionGuidance(error));
    } finally {
      if (requestId === latestConnectionRequest.current) setConnecting(false);
    }
  };
  useEffect(() => {
    if (place === "launch") void connect(setupPaths);
  }, []);

  const cancel = () => {
    latestConnectionRequest.current += 1;
    connectionAbort.current?.abort();
    setConnecting(false);
  };
  const leaveFor = (next: "setup" | "launch") => {
    setConnection(undefined);
    setProblem(undefined);
    setPlace(next);
  };

  if (connection) {
    return (
      <Workspace
        historyStore={historyStore}
        initialDraft={connection.draft}
        // Another connection is another conversation: nothing of the last one may stay behind.
        key={connection.run}
        onChangeSetup={() => {
          // A new chat may be on its way.
          cancel();
          leaveFor("setup");
        }}
        onCancelNewChat={(draft) => {
          keptDraft.current = draft;
          cancel();
          leaveFor("launch");
        }}
        onDisconnected={() => leaveFor("launch")}
        onNewChat={({ draft, openChatId }) => {
          keptDraft.current = draft;
          setPlace("launch");
          void connect(setupPaths, { openChatId });
        }}
        onPastChat={(id) => {
          pastChatOnScreen.current = id;
        }}
        onRestart={({ draft, openChatId }) => {
          keptDraft.current = draft;
          leaveFor("launch");
          void connect(setupPaths, { openChatId });
        }}
        openChatId={connection.openChatId}
        session={connection.session}
        storage={storage}
      />
    );
  }

  return place === "setup" ? (
    <SetupView
      connecting={connecting}
      error={problem}
      initialPaths={setupPaths}
      onCancelConnect={cancel}
      onConnect={(paths) => connect(paths, { save: true })}
      setupClient={setupClient}
    />
  ) : (
    <ConnectingView
      connecting={connecting}
      onCancel={cancel}
      onChangeSetup={() => leaveFor("setup")}
      onStart={() => void connect(setupPaths)}
      problem={problem}
    />
  );
}

function hasPaths(paths: RuntimePaths): boolean {
  return paths.gatewayPath !== "" && paths.configPath !== "";
}

function connectionGuidance(error: unknown): string {
  if (error instanceof SetupPathsError) {
    switch (error.category) {
      case "path_too_long":
        return "A path is too long. Use paths of up to 4096 characters.";
      case "storage":
        return "The setup could not be saved on this Mac. Check that the disk is not full, then try again.";
      default:
        return "Both paths must be full paths, beginning with /.";
    }
  }
  if (error instanceof RuntimeOpenError) {
    switch (error.category) {
      case "startup":
        return "The runtime program could not start. Check that the file in your setup is there and may be run, and that the configuration file can be read.";
      case "busy":
        return "I am still open somewhere else. Close that one, then try again.";
      default:
        return "I could not start. Check the runtime program and the configuration file in your setup.";
    }
  }
  if (error instanceof NotLocalOnlyError) {
    return "This setup does not keep everything on this Mac, so I did not connect. Choose one that does.";
  }
  const message = error instanceof Error ? error.message : "";
  if (/stdout ended|process exited|before ready/i.test(message)) {
    return "I stopped before I was ready. Make sure Ollama is open and your configuration file is correct, then try again.";
  }
  return "I could not start. Try again, or change the setup.";
}
