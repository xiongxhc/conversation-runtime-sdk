// @vitest-environment jsdom

import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { chatTitle, groupChats } from "../src/components/shell/Sidebar.js";
import type { ConversationHistory } from "../src/history/conversation-history.js";
import {
  activeVoice,
  button,
  commandRejection,
  configuredVoiceState,
  continuationReadyState,
  continuedConversation,
  conversationTurn,
  deferred,
  FakeHistoryStore,
  FakeSession,
  isOff,
  localState,
  message,
  ready,
  renderApp,
  storedConversation,
  storedConversationWith,
  storedTurn,
} from "./support.js";

afterEach(cleanup);

async function openChat(title: string) {
  await ready();
  fireEvent.click(await screen.findByRole("button", { name: `Open ${title}` }));
  await screen.findByRole("heading", { name: title });
}

function chat(id: string, at: number): ConversationHistory {
  return { ...storedConversationWith(id, id, at) };
}

describe("the list", () => {
  it("groups by day, newest first", () => {
    const now = new Date(2026, 11, 29, 9).getTime();
    const day = (days: number, hour = 12) => new Date(2026, 11, 29 - days, hour).getTime();
    const groups = groupChats(
      [chat("old", day(20)), chat("late yesterday", day(1, 23)), chat("early", day(0, 0)), chat("week", day(5)), chat("now", now)],
      now,
    );
    expect(groups.map((group) => [group.label, group.chats.map((item) => item.id)])).toEqual([
      ["Today", ["now", "early"]],
      ["Yesterday", ["late yesterday"]],
      ["This week", ["week"]],
      ["Earlier", ["old"]],
    ]);
  });

  it("shows a continued chat under its own title", () => {
    expect(chatTitle({ continuedFromId: "x", title: "Continued: Trip" })).toBe("Trip");
    expect(chatTitle({ continuedFromId: null, title: "Continued: my own words" })).toBe("Continued: my own words");
  });

  it("opens a chat to read, and goes back to the current one from the list", async () => {
    const session = new FakeSession(localState());
    renderApp({ historyStore: new FakeHistoryStore([storedConversation()]), session });
    await ready();
    act(() => session.emit(localState({ turns: [conversationTurn(1n, "Current", "Yes")] })));
    await openChat("Saved conversation");
    expect(screen.getByText("Saved answer")).toBeTruthy();
    expect(screen.queryByLabelText("Message")).toBeNull();
    expect(button("Open Saved conversation").getAttribute("aria-current")).toBe("page");

    fireEvent.click(button("Open Current"));
    expect(message()).toBeTruthy();
    expect(session.close).not.toHaveBeenCalled();
  });

  it("says when a chat cannot be opened any more", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    renderApp({ historyStore });
    await ready();
    vi.spyOn(historyStore, "get").mockResolvedValueOnce(undefined);
    fireEvent.click(button("Open Saved conversation"));
    expect(await screen.findByText("That chat no longer exists.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open Saved conversation" })).toBeNull();
  });

  it("puts the cursor in the field when a new chat is started from an old one", async () => {
    renderApp({ historyStore: new FakeHistoryStore([storedConversation()]) });
    await openChat("Saved conversation");
    fireEvent.click(button("New chat"));
    await waitFor(() => expect(document.activeElement).toBe(message()));
  });

  it("does not show the engine's own words for a reply that failed", async () => {
    const failed = storedConversationWith("failed", "Failed", 5, [storedTurn("1", "Failed", "", "failed")]);
    renderApp({ historyStore: new FakeHistoryStore([failed]) });
    await openChat("Failed");
    expect(screen.getByText("I could not finish this reply.")).toBeTruthy();
    expect(screen.queryByText(/Saved failure/)).toBeNull();
  });
});

describe("deleting", () => {
  it("asks once in the list, and Cancel gives the focus back", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    renderApp({ historyStore });
    await ready();
    fireEvent.click(button("Delete Saved conversation"));
    const question = screen.getByRole("group", { name: "Delete Saved conversation?" });
    expect(document.activeElement).toBe(within(question).getByRole("button", { name: "Delete" }));
    fireEvent.click(within(question).getByRole("button", { name: "Cancel" }));
    expect(document.activeElement).toBe(button("Delete Saved conversation"));
    expect(historyStore.deleted).toEqual([]);
  });

  it("blocks a second answer while a deletion runs", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const pending = deferred<void>();
    const remove = historyStore.delete.bind(historyStore);
    const spy = vi.spyOn(historyStore, "delete").mockImplementation(async (...args) => {
      await pending.promise;
      return remove(...args);
    });
    renderApp({ historyStore });
    await ready();
    fireEvent.click(button("Delete Saved conversation"));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(spy).toHaveBeenCalledTimes(1));
    expect(button("Deleting…").disabled).toBe(true);
    expect(button("Cancel").disabled).toBe(true);
    await act(async () => pending.resolve());
    expect(historyStore.deleteArguments).toEqual([{ id: "saved-conversation", revision: "1" }]);
  });

  it("keeps a chat that could not be deleted, says so, and can try again", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    historyStore.failNextDelete();
    renderApp({ historyStore });
    await ready();
    fireEvent.click(button("Delete Saved conversation"));
    fireEvent.click(button("Delete"));
    expect((await screen.findByRole("alert")).textContent).toBe("This chat could not be deleted. Try again.");
    expect(document.activeElement).toBe(button("Delete Saved conversation"));
    fireEvent.click(button("Delete Saved conversation"));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(historyStore.deleted).toEqual(["saved-conversation"]));
    await waitFor(() => expect(document.activeElement).toBe(button("New chat")));
  });

  it.each([["First", "Open Second"], ["Third", "Open Second"]])("after deleting %s, focus goes to %s", async (title, next) => {
    renderApp({ historyStore: new FakeHistoryStore([
      storedConversationWith("1", "First", 30),
      storedConversationWith("2", "Second", 20),
      storedConversationWith("3", "Third", 10),
    ]) });
    await ready();
    fireEvent.click(button(`Delete ${title}`));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(document.activeElement).toBe(button(next)));
  });

  it("deletes the chat on screen from its menu and returns to the current one", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    historyStore.failNextDelete();
    renderApp({ historyStore });
    await openChat("Saved conversation");
    for (const attempt of ["fails", "works"]) {
      fireEvent.click(button("More"));
      fireEvent.click(button("Delete chat"));
      fireEvent.click(within(screen.getByRole("group", { name: "Delete Saved conversation?" })).getByRole("button", { name: "Delete" }));
      if (attempt === "fails") {
        expect((await screen.findByRole("alert")).textContent).toContain("could not be deleted");
        await waitFor(() => expect(document.activeElement).toBe(button("More")));
      }
    }
    expect(await screen.findByLabelText("Message")).toBeTruthy();
    expect(historyStore.deleted).toEqual(["saved-conversation"]);
    await waitFor(() => expect(document.activeElement).toBe(message()));
  });

  it("makes the assistant forget the current chat when that is the one deleted", async () => {
    const historyStore = new FakeHistoryStore();
    const [first, second] = [new FakeSession(localState()), new FakeSession(localState())];
    const connect = vi.fn().mockResolvedValueOnce(first).mockResolvedValueOnce(second);
    renderApp({ connectSession: connect, historyStore });
    await ready();
    act(() => first.emit(localState({ turns: [conversationTurn(1n, "Secret", "Noted")] })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    fireEvent.click(button("Delete Secret"));
    fireEvent.click(button("Delete"));

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    await ready();
    expect(first.close).toHaveBeenCalledOnce();
    expect(screen.queryByText("Noted")).toBeNull();
    expect(historyStore.deleted).toEqual([historyStore.saved[0]!.id]);
  });

  it("deletes the current chat after its pending save, and stores what follows as another one", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const first = conversationTurn(1n, "First question", "First answer");
    act(() => session.emit(localState({ turns: [first] })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    const deletedId = historyStore.saved[0]!.id;
    const save = historyStore.pauseNextSave();
    const second = conversationTurn(2n, "Second question", "Part", "streaming");
    act(() => session.emit(localState({ phase: "streaming", turns: [first, second], activeTurn: second })));
    fireEvent.click(button("Delete First question"));
    fireEvent.click(button("Delete"));
    expect(historyStore.deleted).toEqual([]);
    await act(async () => save.resolve());
    await waitFor(() => expect(historyStore.deleted).toEqual([deletedId]));
    expect(screen.queryByText("First answer")).toBeNull();

    act(() => session.emit(localState({ turns: [
      first,
      conversationTurn(2n, "Second question", "Second answer"),
      conversationTurn(3n, "Third question", "Third answer"),
    ] })));
    await waitFor(() => expect(historyStore.saved.at(-1)!.turns.map((turn) => turn.transcript)).toEqual(["Third question"]));
    expect(historyStore.saved.at(-1)!.id).not.toBe(deletedId);
    expect(historyStore.operations.slice(-3, -1)).toEqual([`save:${deletedId}`, `delete:${deletedId}`]);
    // Now that nothing runs, the assistant is made to forget it too.
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(session.close).toHaveBeenCalledOnce();
  });

  it.each([
    ["a reply runs", localState({ phase: "streaming" }), localState()],
    ["voice runs", configuredVoiceState({ voice: activeVoice() }), configuredVoiceState()],
  ])("makes the assistant forget a chat deleted while %s, as soon as it can", async (_name, busy, idle) => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession({ ...busy, phase: "ready", voice: idle.voice });
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const turns = [conversationTurn(1n, "Secret", "Noted")];
    act(() => session.emit({ ...busy, turns }));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    fireEvent.click(button("Delete Secret"));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(historyStore.deleted).toHaveLength(1));
    expect(screen.queryByText("Noted")).toBeNull();
    expect(session.close).not.toHaveBeenCalled();

    act(() => session.emit({ ...idle, turns }));

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(session.close).toHaveBeenCalledOnce();
    expect(historyStore.saved).toHaveLength(1);
  });

  it("does not bring a deleted chat back by trying its save again", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const secret = conversationTurn(1n, "Secret", "Noted");
    act(() => session.emit(localState({ turns: [secret] })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    historyStore.failNextSaves(1);
    act(() => session.emit(localState({ turns: [secret, conversationTurn(2n, "More", "Of it")] })));
    await screen.findByText("This chat could not be saved on this Mac.");
    fireEvent.click(button("Delete Secret"));
    fireEvent.click(button("Delete"));

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(await historyStore.list()).toEqual([]);
  });

  it("shows what was said after the deletion again once the assistant has forgotten the rest", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(configuredVoiceState());
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(continuationReadyState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const secret = conversationTurn(1n, "Secret", "Noted");
    act(() => session.emit(configuredVoiceState({ turns: [secret], voice: activeVoice() })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    fireEvent.click(button("Delete Secret"));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(historyStore.deleted).toHaveLength(1));
    const turns = [secret, conversationTurn(2n, "Something else", "Sure")];
    act(() => session.emit(configuredVoiceState({ turns, voice: activeVoice() })));
    act(() => session.emit(configuredVoiceState({ turns })));

    expect(await screen.findByRole("heading", { name: "Something else" })).toBeTruthy();
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it("can delete a chat that was changed elsewhere once it was opened again", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    renderApp({ historyStore });
    await ready();
    const remove = async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Delete Saved conversation" }));
      fireEvent.click(button("Delete"));
    };
    await screen.findByRole("button", { name: "Open Saved conversation" });
    const { revision, ...write } = storedConversation();
    await historyStore.save(write, revision);
    await remove();
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(historyStore.deleted).toEqual([]);

    await openChat("Saved conversation");
    await remove();

    await waitFor(() => expect(historyStore.deleted).toEqual(["saved-conversation"]));
  });

  it("does not call a chat unsaved whose reply ended while it was being deleted", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const streaming = conversationTurn(1n, "Secret", "No", "streaming");
    act(() => session.emit(localState({ phase: "streaming", turns: [streaming], activeTurn: streaming })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    const deletion = historyStore.pauseNextDelete();
    fireEvent.click(button("Delete Secret"));
    await act(async () => fireEvent.click(button("Delete")));
    act(() => session.emit(localState({ turns: [conversationTurn(1n, "Secret", "Noted")] })));
    await act(async () => deletion.resolve());

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(screen.queryByText(/could not (be saved|save)|could not be deleted/)).toBeNull();
    expect(await historyStore.list()).toEqual([]);
  });

  it("leaves a past chat on screen when the assistant has to be started anew behind it", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const session = new FakeSession(configuredVoiceState());
    const connect = vi.fn().mockResolvedValueOnce(session).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect, historyStore });
    await ready();
    const secret = conversationTurn(1n, "Secret", "Noted");
    act(() => session.emit(configuredVoiceState({ turns: [secret], voice: activeVoice() })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    fireEvent.click(button("Delete Secret"));
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(historyStore.deleted).toHaveLength(1));
    const turns = [secret, conversationTurn(2n, "Something else", "Sure")];
    act(() => session.emit(configuredVoiceState({ turns, voice: activeVoice() })));
    await openPast();
    act(() => session.emit(configuredVoiceState({ turns })));

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(isOff("New chat")).toBe(false));
    expect(screen.getByRole("heading", { name: "Saved conversation" })).toBeTruthy();

    async function openPast() {
      fireEvent.click(button("Open Saved conversation"));
      await screen.findByRole("heading", { name: "Saved conversation" });
    }
  });
});

describe("continuing", () => {
  it("prepares, hands over, confirms, and goes on in a copy that leaves the original alone", async () => {
    const source = storedConversationWith("source", "Source chat", 10, [
      storedTurn("1", "Earlier question", "Earlier answer", "completed"),
    ]);
    const historyStore = new FakeHistoryStore([source]);
    const prepare = vi.spyOn(historyStore, "prepareContinuation");
    const confirm = vi.spyOn(historyStore, "setContinuationState");
    const session = new FakeSession(continuationReadyState());
    renderApp({ historyStore, session });
    await openChat("Source chat");
    expect(screen.getByText("I'll remember the last part of this chat.")).toBeTruthy();
    fireEvent.click(button("Continue this chat"));

    await waitFor(() => expect(document.activeElement).toBe(message()));
    expect(prepare).toHaveBeenCalledWith("source", "1");
    expect(session.continueWithSeed).toHaveBeenCalledWith({
      sourceId: "source",
      sourceTitle: "Source chat",
      operationId: "continuation-operation-1",
      exchanges: [{ user: "Earlier question", assistant: "Earlier answer" }],
      bytes: 30,
    });
    await waitFor(() => expect(confirm).toHaveBeenCalledWith("continued-1", "1", "confirmed"));
    const order = [prepare, session.continueWithSeed, confirm].map((spy) => spy.mock.invocationCallOrder[0]!);
    expect(order).toEqual([...order].sort((left, right) => left - right));
    expect(await historyStore.get("source")).toEqual(source);
    const carried = screen.getByRole<HTMLDetailsElement>("group", { name: "Continued from Source chat" });
    expect(carried.open).toBe(false);
    expect(within(carried).getByText("Earlier answer")).toBeTruthy();

    act(() => session.emit({ ...session.state, turns: [conversationTurn(20n, "New question", "New answer")] }));
    await waitFor(() => expect(historyStore.saved.at(-1)?.id).toBe("continued-1"));
    expect(historyStore.saved.at(-1)?.turns.map(({ origin, transcript }) => [origin, transcript])).toEqual([
      ["continued_context", "Earlier question"],
      ["live", "New question"],
    ]);
    // The copy stands on its own.
    fireEvent.click(screen.getAllByRole("button", { name: "Delete Source chat" })[1]!);
    fireEvent.click(button("Delete"));
    await waitFor(() => expect(historyStore.deleted).toEqual(["source"]));
    expect(screen.getByRole("group", { name: "Continued from Source chat" })).toBeTruthy();
  });

  it.each([
    ["the setup cannot", localState(), "This setup cannot continue old chats."],
    ["a reply is coming", continuationReadyState({ phase: "streaming" }), "Wait for the reply in the other chat to finish."],
    ["voice is on", continuationReadyState({ voice: activeVoice() }), "End voice before you continue this chat."],
    ["voice failed but its session lives", continuationReadyState({ voice: { ...activeVoice(), session: "error", capture: "stopped" } }), "End voice before you continue this chat."],
    ["the assistant failed", continuationReadyState({ phase: "failed" }), "Restart me before you continue this chat."],
  ])("is off when %s, and says so", async (_name, state, reason) => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const session = new FakeSession(continuationReadyState());
    renderApp({ historyStore, session });
    await openChat("Saved conversation");
    act(() => session.emit(state));
    expect(button("Continue this chat").disabled).toBe(true);
    expect(screen.getByText(reason)).toBeTruthy();
    fireEvent.click(button("Continue this chat"));
    expect(historyStore.operations).toEqual([]);
  });

  it("is possible after voice failed to start", async () => {
    renderApp({
      historyStore: new FakeHistoryStore([storedConversation()]),
      session: new FakeSession(continuationReadyState({
        voice: { availability: "configured", session: "error", capture: "stopped", visual: "error", partialTranscript: "" },
      })),
    });
    await openChat("Saved conversation");
    expect(button("Continue this chat").disabled).toBe(false);
  });

  it("looks at the runtime again after waiting for a save", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const session = new FakeSession(continuationReadyState());
    renderApp({ historyStore, session });
    await openChat("Saved conversation");
    const save = historyStore.pauseNextSave();
    act(() => session.emit(continuationReadyState({ turns: [conversationTurn(1n, "Queued", "Saved")] })));
    fireEvent.click(button("Continue this chat"));
    act(() => session.emit(continuationReadyState({ phase: "streaming" })));
    await act(async () => save.resolve());
    expect(await screen.findByText("Wait for the reply in the other chat to finish.")).toBeTruthy();
    expect(historyStore.operations).not.toContain("prepare:saved-conversation");
  });

  it.each([
    [storedTurn("1", "", "No pair", "completed"), "There is no finished reply in this chat to continue from."],
    [storedTurn("1", "x".repeat(16_385), "Answer", "completed"), "The last message in this chat is too long to continue from."],
  ])("refuses what cannot be continued before anything is prepared", async (turn, text) => {
    const historyStore = new FakeHistoryStore([storedConversationWith("source", "Source", 10, [turn])]);
    renderApp({ historyStore, session: new FakeSession(continuationReadyState()) });
    await openChat("Source");
    fireEvent.click(button("Continue this chat"));
    expect((await screen.findByRole("alert")).textContent).toBe(text);
    expect(historyStore.operations).toEqual([]);
  });

  it.each([
    ["conversation history was not found", "This chat no longer exists."],
    ["conversation history revision conflict", "This chat changed in the meantime. Open it again to continue."],
    ["anything else", "This chat could not be made ready. Try again."],
  ])("explains a preparation that fails with: %s", async (failure, text) => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    historyStore.failNextPrepare(new Error(failure));
    renderApp({ historyStore, session: new FakeSession(continuationReadyState()) });
    await openChat("Saved conversation");
    fireEvent.click(button("Continue this chat"));
    expect((await screen.findByRole("alert")).textContent).toBe(text);
    expect(screen.getByRole("heading", { name: "Saved conversation" })).toBeTruthy();
  });

  it("holds everything else while a chat is made ready", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const pending = deferred<void>();
    const prepare = historyStore.prepareContinuation.bind(historyStore);
    const spy = vi.spyOn(historyStore, "prepareContinuation").mockImplementation(async (...args) => {
      await pending.promise;
      return prepare(...args);
    });
    renderApp({ historyStore, session: new FakeSession(continuationReadyState()) });
    await openChat("Saved conversation");
    fireEvent.click(button("Continue this chat"));
    await waitFor(() => expect(spy).toHaveBeenCalledTimes(1));
    expect(button("Getting it ready…").disabled).toBe(true);
    expect(button("More").disabled).toBe(true);
    expect(isOff("New chat")).toBe(true);
    fireEvent.click(button("Private"));
    expect(button("Turn off").disabled).toBe(true);
    await act(async () => pending.resolve());
    expect(await screen.findByLabelText("Message")).toBeTruthy();
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it.each([["the runtime refuses", commandRejection()], ["voice is not idle", new Error("voice session is not idle")]])(
    "removes its copy and changes nothing when %s",
    async (_name, rejection) => {
      const historyStore = new FakeHistoryStore([storedConversation()]);
      const session = new FakeSession(continuationReadyState());
      session.continueWithSeed.mockRejectedValueOnce(rejection);
      renderApp({ historyStore, session });
      await openChat("Saved conversation");
      fireEvent.click(button("Continue this chat"));
      expect((await screen.findByRole("alert")).textContent).toBe("This chat could not be continued. Nothing was changed.");
      expect(historyStore.deleteArguments).toEqual([{ id: "continued-1", revision: "1" }]);
      expect(historyStore.continuationStates).toEqual([]);
    },
  );

  it("keeps and marks its copy when nobody knows whether the runtime took it", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    const session = new FakeSession(continuationReadyState());
    session.continueWithSeed.mockRejectedValueOnce(new Error("runtime transport ended"));
    renderApp({ historyStore, session });
    await openChat("Saved conversation");
    fireEvent.click(button("Continue this chat"));
    expect((await screen.findByRole("alert")).textContent).toContain("A copy is saved in your chats.");
    expect(historyStore.continuationStates).toEqual([{ id: "continued-1", revision: "1", state: "unconfirmed" }]);
    fireEvent.click(button("Open Saved conversation, not fully continued"));
    expect(await screen.findByText(/stopped while this chat was being continued. Nothing is lost/)).toBeTruthy();
    expect(historyStore.deleted).toEqual([]);
  });

  it("goes on when only the note about it could not be saved, and settles a lost answer by itself", async () => {
    const historyStore = new FakeHistoryStore([storedConversation()]);
    vi.spyOn(historyStore, "setContinuationState").mockRejectedValue(new Error("database failed"));
    const session = new FakeSession(continuationReadyState());
    renderApp({ historyStore, session });
    await openChat("Saved conversation");
    fireEvent.click(button("Continue this chat"));
    expect(await screen.findByText(/You can go on\. One detail about this chat is not saved yet/)).toBeTruthy();
    act(() => session.emit({ ...session.state, turns: [conversationTurn(20n, "Follow-up", "Answer")] }));
    await waitFor(() => expect(historyStore.saved.at(-1)?.id).toBe("continued-1"));
    cleanup();

    const again = new FakeHistoryStore([storedConversation()]);
    const real = again.setContinuationState.bind(again);
    vi.spyOn(again, "setContinuationState")
      .mockImplementationOnce(async (...args) => {
        await real(...args);
        throw new Error("the answer was lost");
      })
      .mockImplementation(real);
    renderApp({ historyStore: again, session: new FakeSession(continuationReadyState()) });
    await openChat("Saved conversation");
    fireEvent.click(button("Continue this chat"));
    await waitFor(async () => expect((await again.get("continued-1"))?.continuationState).toBe("confirmed"));
    expect(screen.queryByText(/not saved yet/)).toBeNull();
  });

  it("settles unfinished copies at the start by the exact operation, and goes on in the one the runtime holds", async () => {
    const matched = continuedConversation("matched", "operation-match", "preparing");
    const historyStore = new FakeHistoryStore([matched, continuedConversation("other", "operation-other", "preparing")]);
    const session = new FakeSession(continuationReadyState({
      status: { ...continuationReadyState().status, lastContextSeedOperationId: "operation-match" },
    }));
    renderApp({ historyStore, session });
    const carried = await screen.findByRole("group", { name: "Continued from matched" });
    expect(within(carried).getByText(matched.turns[0]!.transcript)).toBeTruthy();
    expect(historyStore.continuationStates).toEqual(expect.arrayContaining([
      { id: "matched", revision: "1", state: "confirmed" },
      { id: "other", revision: "1", state: "unconfirmed" },
    ]));
    expect(button("Open other, not fully continued")).toBeTruthy();

    act(() => session.emit({ ...session.state, turns: [conversationTurn(77n, "Follow-up", "Answer")] }));
    await waitFor(() => expect(historyStore.saved.at(-1)?.id).toBe("matched"));
    expect(historyStore.saved.at(-1)?.turns.map((turn) => turn.origin)).toEqual(["continued_context", "live"]);
  });

  it("lets a live chat keep running while an old one is read, with voice in sight", async () => {
    const session = new FakeSession(configuredVoiceState({ voice: activeVoice() }));
    renderApp({ historyStore: new FakeHistoryStore([storedConversation()]), session });
    await openChat("Saved conversation");
    const bar = screen.getByRole("region", { name: "Voice" });
    expect(within(bar).getByText("Listening")).toBeTruthy();
    fireEvent.click(within(bar).getByRole("button", { name: "End" }));
    expect(session.stopVoice).toHaveBeenCalledOnce();
  });
});
