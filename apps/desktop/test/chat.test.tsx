// @vitest-environment jsdom

import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConversationSessionState } from "../src/runtime/conversation-session.js";
import {
  activeVoice,
  button,
  commandRejection,
  configuredVoiceState,
  conversationTurn,
  deferred,
  FakeHistoryStore,
  FakeSession,
  isOff,
  localState,
  memoryState,
  message,
  ready,
  renderApp,
  storedConversation,
} from "./support.js";
import type { DesktopSession } from "../src/App.js";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function replying(transcript = "Continue", response = "Working"): ConversationSessionState {
  const turn = conversationTurn(1n, transcript, response, "streaming");
  return localState({ phase: "streaming", turns: [turn], activeTurn: turn });
}

function type(text: string) {
  fireEvent.change(message(), { target: { value: text } });
}

describe("writing and reading", () => {
  it("sends with Enter, shows the reply as it is written, stops it, and marks it stopped", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const session = new FakeSession(localState());
    renderApp({ session });
    await ready();
    expect(document.activeElement).toBe(message());
    type("Explain the tide");
    fireEvent.keyDown(message(), { key: "Enter" });
    expect(session.send).toHaveBeenCalledWith("Explain the tide");
    expect(message().value).toBe("");

    act(() => session.emit(replying("Explain the tide", "")));
    expect(screen.getByText("Thinking")).toBeTruthy();
    expect(screen.getByText("This can take a few seconds.")).toBeTruthy();
    act(() => session.emit(replying("Explain the tide", "It is **going** out")));
    expect(screen.queryByText("This can take a few seconds.")).toBeNull();
    expect(screen.getByText("going").tagName).toBe("STRONG");
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
    act(() => vi.advanceTimersByTime(400));
    fireEvent.click(button("Stop"));
    await waitFor(() => expect(session.interrupt).toHaveBeenCalledOnce());

    act(() => session.emit(localState({
      turns: [conversationTurn(1n, "Explain the tide", "It is going", "cancelled")],
    })));
    expect(screen.getByText("Stopped")).toBeTruthy();
  });

  it("breaks the line with Shift or Option and never sends while an input method is choosing", async () => {
    const session = new FakeSession(localState());
    renderApp({ session });
    await ready();
    type("今天");

    fireEvent.keyDown(message(), { key: "Enter", shiftKey: true });
    fireEvent.keyDown(message(), { key: "Enter", altKey: true });
    fireEvent.keyDown(message(), { key: "Enter", isComposing: true });
    // What WebKit sends for the Enter that accepts a choice: composing is already over.
    fireEvent.keyDown(message(), { key: "Enter", isComposing: false, keyCode: 229 });
    expect(session.send).not.toHaveBeenCalled();

    fireEvent.keyDown(message(), { key: "Enter", keyCode: 13 });
    expect(session.send).toHaveBeenCalledWith("今天");
  });

  it("neither sends nothing nor a second message while a reply is coming", async () => {
    const session = new FakeSession(localState());
    renderApp({ session });
    await ready();
    type("   ");
    fireEvent.keyDown(message(), { key: "Enter" });
    act(() => session.emit(replying()));
    type("And another thing");
    fireEvent.keyDown(message(), { key: "Enter" });

    expect(session.send).not.toHaveBeenCalled();
    expect(message().value).toBe("And another thing");
  });

  it("reads a finished reply aloud once and not word by word", async () => {
    const session = new FakeSession(localState());
    renderApp({ session });
    await ready();
    act(() => session.emit(replying("Hello", "Good")));
    const log = screen.getByRole("log", { name: "Messages" });
    expect(log.getAttribute("aria-live")).toBe("off");
    expect(log.getAttribute("aria-busy")).toBe("true");
    const spoken = () => screen.getAllByRole("status").map((status) => status.textContent);
    expect(spoken()).not.toContain("Good");

    act(() => session.emit(localState({ turns: [conversationTurn(1n, "Hello", "Good **morning**")] })));

    expect(spoken().filter((text) => text === "Good morning")).toHaveLength(1);
    expect(screen.getByRole("log").getAttribute("aria-busy")).toBe("false");
  });

  it.each([
    [{ code: "adapter_failure", kind: "adapter", stage: "language_model", message: "Ollama request failed" } as const, "The model did not answer. Check that Ollama is open, then try again."],
    [undefined, "I could not finish this reply."],
  ])("says in plain words that no reply came, and sends the message again when asked", async (failure, text) => {
    const session = new FakeSession(localState({
      turns: [{ ...conversationTurn(1n, "Please try once more", ""), state: "failed", failure }],
    }));
    renderApp({ session });
    await ready();

    expect(screen.getByRole("alert").textContent).toBe(text);
    type("Something else meanwhile");
    fireEvent.click(button("Try again"));

    expect(session.send).toHaveBeenCalledExactlyOnceWith("Please try once more");
    expect(message().value).toBe("Something else meanwhile");
    expect(document.activeElement).toBe(message());
  });

  it.each([
    ["x".repeat(16_385), "This message is too long to send. Shorten it and try again."],
    ["short", "The message was not sent. Try again."],
  ])("keeps an unsent message and says why", async (text, notice) => {
    const session = new FakeSession(localState());
    session.send.mockRejectedValueOnce(new Error("refused"));
    renderApp({ session });
    await ready();
    type(text);
    fireEvent.click(button("Send"));

    expect(await screen.findByText(notice)).toBeTruthy();
    expect(message().value).toBe(text);
    expect(button("Send").disabled).toBe(false);
    type("shorter");
    expect(screen.queryByText(notice)).toBeNull();
  });

  it("says when Stop did not work and offers a restart", async () => {
    const session = new FakeSession(replying());
    session.interrupt.mockRejectedValueOnce(new Error("native stop detail"));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Stop"));

    expect((await screen.findByRole("alert")).textContent).toContain("I could not stop the reply.");
    expect(button("Restart").disabled).toBe(false);
  });

  it.each([
    ["the runtime refuses it", replying(), commandRejection()],
    ["the reply has just ended", localState(), new Error("no active turn to interrupt")],
  ])("stays usable when Stop is late: %s", async (_name, after, rejection) => {
    const session = new FakeSession(replying());
    session.interrupt.mockImplementationOnce(async () => {
      session.emit(after);
      throw rejection;
    });
    renderApp({ session });
    await ready();
    await act(async () => fireEvent.click(button("Stop")));

    expect(session.interrupt).toHaveBeenCalledOnce();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(button("Private")).toBeTruthy();
  });

  it("does not stop the reply with the second click of a double click on Send", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const session = new FakeSession(localState());
    renderApp({ session });
    await ready();
    type("Tell me a story");
    fireEvent.click(button("Send"));
    act(() => session.emit(replying("Tell me a story", "Once")));
    fireEvent.click(button("Stop"));
    expect(session.interrupt).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(400));
    fireEvent.click(button("Stop"));
    expect(session.interrupt).toHaveBeenCalledOnce();
  });

  it("does not announce a reply that is spoken aloud", async () => {
    const said = [conversationTurn(1n, "Hello", "Hi")];
    const session = new FakeSession(configuredVoiceState({ turns: said, voice: activeVoice() }));
    renderApp({ session });
    await ready();
    act(() => session.emit(configuredVoiceState({
      turns: [...said, conversationTurn(2n, "And now?", "Read by the voice")],
      voice: activeVoice(),
    })));
    expect(screen.getAllByText("Read by the voice")).toHaveLength(1);
  });
});

describe("a new chat", () => {
  const finished = localState({ turns: [conversationTurn(1n, "Old question", "Old answer")] });

  it("connects again for a fresh context and shows the empty chat at once", async () => {
    const historyStore = new FakeHistoryStore();
    const [first, second] = [new FakeSession(finished), new FakeSession(localState())];
    const pending = deferred<DesktopSession>();
    const connect = vi.fn().mockResolvedValueOnce(first).mockReturnValueOnce(pending.promise);
    renderApp({ connectSession: connect, historyStore });
    await ready();
    first.close.mockImplementation(async () => {
      first.emit({ ...finished, phase: "closed" });
    });

    fireEvent.click(button("New chat"));

    expect(screen.queryByText("Old answer")).toBeNull();
    expect(message().disabled).toBe(true);
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(first.close).toHaveBeenCalledOnce();
    expect(screen.queryByRole("alert")).toBeNull();

    await act(async () => pending.resolve(second));
    await ready();
    expect(message().disabled).toBe(false);
    expect(document.activeElement).toBe(message());
    expect(button("Open Old question")).toBeTruthy();
    type("New question");
    fireEvent.click(button("Send"));
    expect(second.send).toHaveBeenCalledWith("New question");
    expect(first.send).not.toHaveBeenCalled();
  });

  it("starts with Command N, and only moves the cursor when the chat is still empty", async () => {
    const session = new FakeSession(localState());
    const { connect } = renderApp({ session });
    await ready();
    message().blur();
    fireEvent.keyDown(document, { key: "n", metaKey: true });
    expect(document.activeElement).toBe(message());
    expect(session.close).not.toHaveBeenCalled();

    act(() => session.emit(finished));
    fireEvent.keyDown(document, { key: "n", metaKey: true });
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
  });

  it.each([
    ["a reply is coming", replying(), "Wait for the reply to finish, or stop it."],
    ["voice is on", configuredVoiceState({ voice: activeVoice() }), "End voice first."],
  ])("is off while %s and says so", async (_name, state, reason) => {
    const session = new FakeSession(state);
    renderApp({ session });
    await ready();
    expect(isOff("New chat")).toBe(true);
    expect(button("New chat").title).toBe(reason);
    fireEvent.click(button("New chat"));
    fireEvent.keyDown(document, { key: "n", metaKey: true });
    expect(session.close).not.toHaveBeenCalled();
  });

  it("shows why when the assistant does not come back", async () => {
    const connect = vi.fn().mockResolvedValueOnce(new FakeSession(finished)).mockRejectedValueOnce(new Error("no"));
    renderApp({ connectSession: connect });
    await ready();
    fireEvent.click(button("New chat"));

    expect((await screen.findByRole("alert")).textContent).toContain("could not start");
    expect(button("Try again")).toBeTruthy();
  });

  it("keeps what was being typed", async () => {
    const [first, second] = [new FakeSession(finished), new FakeSession(localState())];
    const connect = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(second);
    renderApp({ connectSession: connect });
    await ready();
    type("Half a thought");
    fireEvent.click(button("New chat"));
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    await ready();
    expect(message().value).toBe("Half a thought");
  });

  it("can be given up when it takes long", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const signals: AbortSignal[] = [];
    const connect = vi.fn()
      .mockResolvedValueOnce(new FakeSession(finished))
      .mockImplementationOnce((_paths: unknown, signal: AbortSignal) => {
        signals.push(signal);
        return new Promise(() => undefined);
      });
    renderApp({ connectSession: connect });
    await ready();
    fireEvent.click(button("New chat"));
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    act(() => vi.advanceTimersByTime(3_000));
    fireEvent.click(button("Cancel"));

    expect(screen.getByRole("heading", { name: "I'm off" })).toBeTruthy();
    expect(signals[0]!.aborted).toBe(true);
  });

  it("leaves a past chat open that was opened while it starts", async () => {
    const pending = deferred<DesktopSession>();
    const connect = vi.fn().mockResolvedValueOnce(new FakeSession(finished)).mockReturnValueOnce(pending.promise);
    renderApp({ connectSession: connect, historyStore: new FakeHistoryStore([storedConversation()]) });
    await ready();
    fireEvent.click(button("New chat"));
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    fireEvent.click(button("Open Saved conversation"));
    expect(await screen.findByRole("heading", { name: "Saved conversation" })).toBeTruthy();

    await act(async () => pending.resolve(new FakeSession(localState())));

    expect(await screen.findByRole("heading", { name: "Saved conversation" })).toBeTruthy();
    await waitFor(() => expect(isOff("New chat")).toBe(false));
    fireEvent.click(button("New chat"));
    // The new chat was already there, empty: only the cursor moves into it.
    await waitFor(() => expect(document.activeElement).toBe(message()));
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it("stays off when it is cancelled while the old one is still closing, and keeps the draft", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const first = new FakeSession(finished);
    const closing = deferred<undefined>();
    first.close.mockImplementation(() => closing.promise);
    const connect = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(new FakeSession(localState()));
    renderApp({ connectSession: connect });
    await ready();
    type("Half a thought");
    fireEvent.click(button("New chat"));
    act(() => vi.advanceTimersByTime(3_000));
    fireEvent.click(button("Cancel"));
    await act(async () => {
      closing.resolve(undefined);
      await vi.advanceTimersByTimeAsync(20);
    });

    expect(connect).toHaveBeenCalledOnce();
    expect(screen.getByRole("heading", { name: "I'm off" })).toBeTruthy();
    fireEvent.click(button("Start"));
    await ready();
    expect(message().value).toBe("Half a thought");
  });

  it("gives way to Change setup", async () => {
    const pending = deferred<DesktopSession>();
    const late = new FakeSession(localState());
    const connect = vi.fn().mockResolvedValueOnce(new FakeSession(finished)).mockReturnValueOnce(pending.promise);
    renderApp({ connectSession: connect });
    await ready();
    fireEvent.click(button("New chat"));
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    fireEvent.click(button("Memory"));
    fireEvent.click(button("Change setup"));
    expect(await screen.findByRole("heading", { name: "Let's get started" })).toBeTruthy();

    await act(async () => pending.resolve(late));

    expect(screen.getByRole("heading", { name: "Let's get started" })).toBeTruthy();
    expect(late.close).toHaveBeenCalledOnce();
  });
});

describe("what can be opened", () => {
  it.each([
    ["a reply is coming", memoryState({ phase: "streaming", turns: [conversationTurn(1n, "Q", "A", "streaming")] })],
    ["the assistant failed", memoryState({ phase: "failed" })],
  ])("turns Memory and Personality off while %s, with past chats still there", async (_name, state) => {
    const session = new FakeSession(memoryState());
    renderApp({ historyStore: new FakeHistoryStore([]), session });
    await ready();
    fireEvent.click(button("Memory"));
    expect(await screen.findByRole("heading", { name: "Memory" })).toBeTruthy();

    act(() => session.emit(state));

    expect(await screen.findByLabelText("Message")).toBeTruthy();
    for (const name of ["Memory", "Personality"]) {
      expect(isOff(name)).toBe(true);
      expect(button(name).getAttribute("aria-describedby")).toBeTruthy();
    }
  });

  it("says that memory is off, and never asks a runtime for what it cannot do", async () => {
    const session = new FakeSession(localState({
      status: { ...localState().status, capabilities: ["text"], memoryEnabled: true, memoryLocation: "local" },
    }));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Personality"));
    expect(button("Personality").title).toBe("This setup does not let you change the personality.");
    fireEvent.click(button("Memory"));

    expect(await screen.findByText("Memory is off.")).toBeTruthy();
    expect(session.listMemories).not.toHaveBeenCalled();
    expect(session.getPersona).not.toHaveBeenCalled();
    fireEvent.click(button("Change setup"));
    expect(await screen.findByRole("heading", { name: "Let's get started" })).toBeTruthy();
  });

  it("states only what the runtime reports in the Private menu", async () => {
    const session = new FakeSession(configuredVoiceState({
      voice: { ...activeVoice(), devices: { inputLabel: "Desk microphone", outputLabel: "陈的 AirPods" } },
    }));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Private"));
    const menu = screen.getByRole("group", { name: "Private" });
    const text = menu.textContent ?? "";
    for (const part of ["Everything stays on this Mac", "Local Model", "Desk microphone", "陈的 AirPods", "On this Mac"]) {
      expect(text).toContain(part);
    }
    expect(within(menu).getByText("Memory").nextSibling?.textContent).toBe("Off");
    expect(text).not.toMatch(/\b(STT|LLM|TTS)\b|local-model/);

    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("group", { name: "Private" })).toBeNull();
    expect(document.activeElement).toBe(button("Private"));
  });

  it("does not claim privacy when a part runs elsewhere", async () => {
    const base = localState();
    renderApp({ session: new FakeSession(localState({
      status: {
        ...base.status,
        components: [...base.status.components, { kind: "speech_synthesis", executionLocation: "remote", providerLabel: "x" }],
      },
    })) });
    await ready();
    fireEvent.click(button("Not fully private"));
    expect(screen.getByText("Some parts run outside this Mac")).toBeTruthy();
    expect(screen.queryByText("Everything stays on this Mac")).toBeNull();
  });

  it("opens the narrow drawer with the focus in it, and never leaves the focus behind", async () => {
    renderApp({ session: new FakeSession(memoryState()) });
    await ready();
    const opener = button("Chats and settings");
    const drawer = screen.getByRole("navigation", { name: "Chats and settings" });

    fireEvent.click(opener);
    expect(drawer.hasAttribute("data-open")).toBe(true);
    expect(drawer.contains(document.activeElement)).toBe(true);
    // From anywhere, also from the button that opened it.
    opener.focus();
    fireEvent.keyDown(opener, { key: "Escape" });
    expect(drawer.hasAttribute("data-open")).toBe(false);

    fireEvent.click(opener);
    button("Memory").focus();
    fireEvent.click(button("Memory"));
    expect(drawer.hasAttribute("data-open")).toBe(false);
    expect(document.activeElement).toBe(opener);
    expect(screen.getByRole("heading", { name: "Memory" })).toBeTruthy();
  });

  it("says under an entry that is off why it is, once it is pressed", async () => {
    const session = new FakeSession(replying());
    renderApp({ session });
    await ready();
    const shown = () => screen.getAllByRole("status").filter((status) => status.textContent === "Wait for the reply to finish, or stop it.");
    expect(shown()).toHaveLength(0);
    fireEvent.click(button("Personality"));
    expect(shown()).toHaveLength(1);
    expect(shown()[0]!.className).not.toContain("visually-hidden");
    act(() => session.emit(localState()));
    expect(shown()).toHaveLength(0);
  });

  it("says that the microphone is off, and shows where the chats are", async () => {
    const historyStore = new FakeHistoryStore();
    renderApp({ historyStore, session: new FakeSession(configuredVoiceState()) });
    await ready();
    fireEvent.click(button("Private"));
    const menu = screen.getByRole("group", { name: "Private" });
    expect(within(menu).getByText("Microphone").nextSibling?.textContent).toBe("Off");
    fireEvent.click(button("Show in Finder"));
    expect(historyStore.reveal).toHaveBeenCalledOnce();
    historyStore.reveal.mockRejectedValueOnce(new Error("open failed"));
    fireEvent.click(button("Show in Finder"));
    expect(await screen.findByText("Finder could not be opened.")).toBeTruthy();
  });
});

describe("what is saved", () => {
  it("keeps partial speech out and stores finished spoken turns", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    renderApp({ historyStore, session });
    await ready();
    act(() => session.emit(configuredVoiceState({
      voice: { ...activeVoice(), partialTranscript: "unfinished words", lastHeardTranscript: "unfinished words" },
    })));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(historyStore.saved).toHaveLength(0);

    act(() => session.emit(configuredVoiceState({
      turns: [conversationTurn(1n, "Spoken question", "Spoken answer")],
      voice: activeVoice(),
    })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    expect(historyStore.saved[0]!.turns).toEqual([{
      turnId: "1",
      transcript: "Spoken question",
      response: "Spoken answer",
      state: "completed",
      failureMessage: null,
      origin: "live",
    }]);
  });

  it("makes titles that can be stored from control characters and split surrogate pairs", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    renderApp({ historyStore, session });
    await ready();
    act(() => session.emit(localState({
      turns: [conversationTurn(1n, `Fix\u0007 the \u001bbug ${"🚀".repeat(40)}`, "Done")],
    })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    expect(historyStore.saved[0]!.title).toBe(`Fix the bug ${"🚀".repeat(28)}…`);
  });

  it("goes on in another stored chat at the store's turn limit", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    renderApp({ historyStore, session });
    await ready();
    const turns = Array.from({ length: 513 }, (_, index) =>
      conversationTurn(BigInt(index + 1), `Question ${index + 1}`, "Answer"));
    const save = historyStore.pauseNextSave();
    act(() => session.emit(localState({ turns: turns.slice(0, 512) })));
    act(() => session.emit(localState({ turns })));
    await act(async () => save.resolve());

    await waitFor(() => expect(historyStore.saved.at(-1)?.turns.at(-1)?.transcript).toBe("Question 513"));
    const [first, second] = [historyStore.saved[0]!, historyStore.saved.at(-1)!];
    expect(second.id).not.toBe(first.id);
    expect([first.turns.length, second.turns.length]).toEqual([512, 1]);
    expect(screen.queryByText("This chat could not be saved on this Mac.")).toBeNull();
  });
});
