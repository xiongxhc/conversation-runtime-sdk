// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { App, type DesktopSession } from "../src/App.js";
import { preferencesStorageKey } from "../src/preferences/preferences.js";
import { setupStorageKey } from "../src/preferences/setup.js";
import type { ConversationSessionState } from "../src/runtime/conversation-session.js";
import { RuntimeOpenError, type RuntimePaths } from "../src/runtime/tauri-transport.js";
import {
  button,
  continuationReadyState,
  continuedConversation,
  conversationTurn,
  deferred,
  FakeHistoryStore,
  FakeSession,
  fakeSetupClient,
  isOff,
  localState,
  memoryState,
  memoryStorage,
  message,
  personaState,
  ready,
  renderApp,
  savedPaths,
} from "./support.js";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

/** Fills in the path form of the setup screen, as someone with their own configuration would. */
function submitPaths(gatewayPath = savedPaths.gatewayPath, configPath = savedPaths.configPath) {
  fireEvent.change(screen.getByLabelText("Runtime program"), { target: { value: gatewayPath } });
  fireEvent.change(screen.getByLabelText("Configuration file"), { target: { value: configPath } });
  fireEvent.submit(screen.getByRole("form", { name: "Use my own configuration" }));
}

function renderSetup(connectSession: (paths: RuntimePaths, signal: AbortSignal) => Promise<DesktopSession>, storage = memoryStorage()) {
  render(<App connectSession={connectSession} historyStore={new FakeHistoryStore()} setupClient={fakeSetupClient()} storage={storage} />);
}

async function openPrivateMenu() {
  await ready();
  fireEvent.click(button("Private"));
}

describe("starting the app", () => {
  it("connects by itself with the saved setup and never shows the form first", async () => {
    const pending = deferred<DesktopSession>();
    const { connect } = renderApp({ connectSession: () => pending.promise });

    expect(screen.getByRole("heading", { name: "Waking up" })).toBeTruthy();
    expect(screen.queryByLabelText("Runtime program")).toBeNull();
    expect(connect).toHaveBeenCalledOnce();
    expect(connect).toHaveBeenCalledWith(savedPaths, expect.any(AbortSignal));

    await act(async () => pending.resolve(new FakeSession(localState())));
    expect(await screen.findByLabelText("Message")).toBeTruthy();
  });

  it("offers Cancel once the start takes long, and can start again afterwards", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const session = new FakeSession(localState());
    const connect = vi.fn()
      .mockImplementationOnce((_paths: unknown, signal: AbortSignal) => new Promise((_resolve, reject) => {
        signal.addEventListener("abort", () => reject(new Error("runtime transport ended")));
      }))
      .mockResolvedValueOnce(session);
    renderApp({ connectSession: connect });

    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    act(() => vi.advanceTimersByTime(3_000));
    fireEvent.click(button("Cancel"));

    expect(await screen.findByRole("heading", { name: "Not connected" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    fireEvent.click(button("Start"));
    expect(await screen.findByLabelText("Message")).toBeTruthy();
  });

  it("closes a session that arrives after the start was cancelled", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const pending = deferred<DesktopSession>();
    const late = new FakeSession(localState());
    renderApp({ connectSession: () => pending.promise });
    act(() => vi.advanceTimersByTime(3_000));
    fireEvent.click(button("Cancel"));

    await act(async () => pending.resolve(late));

    expect(late.close).toHaveBeenCalledOnce();
    expect(screen.queryByLabelText("Message")).toBeNull();
  });

  it.each([
    [new Error("gateway stdout ended before ready"), /stopped before it was ready.*Ollama is running/],
    [new RuntimeOpenError("startup", "private detail"), /runtime program could not start/],
    [new RuntimeOpenError("unknown", "private detail"), /could not be opened/],
    [new Error("private detail"), /could not start/],
  ])("explains a failed start in plain words and tries again: %s", async (failure, text) => {
    const connect = vi.fn().mockRejectedValueOnce(failure).mockResolvedValueOnce(new FakeSession(localState()));
    renderApp({ connectSession: connect });

    expect((await screen.findByRole("alert")).textContent).toMatch(text);
    expect(screen.queryByText(/stdout ended|private detail/)).toBeNull();
    fireEvent.click(button("Try again"));
    expect(await screen.findByLabelText("Message")).toBeTruthy();
  });

  it("leads from a failed start to the setup", async () => {
    renderApp({ connectSession: async () => { throw new Error("no"); } });

    fireEvent.click(await screen.findByRole("button", { name: "Change setup" }));

    expect(screen.getByRole("heading", { name: "Let's get you talking" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByLabelText("Runtime program")).toHaveProperty("value", savedPaths.gatewayPath);
  });

  it("refuses a session that does not verify local-only execution", async () => {
    const session = new FakeSession(localState({
      status: { ...localState().status, privacyMode: "remote" } as unknown as ConversationSessionState["status"],
    }));
    renderApp({ session });

    expect((await screen.findByRole("alert")).textContent).toContain("does not keep everything on this Mac");
    expect(screen.queryByLabelText("Message")).toBeNull();
    expect(session.close).toHaveBeenCalledOnce();
  });
});

describe("the path form", () => {
  it("rejects relative paths inline without connecting", async () => {
    const connect = vi.fn();
    renderSetup(connect);

    submitPaths("bin/runtime-gateway", "runtime.toml");
    expect(await screen.findAllByText("Enter the full path, beginning with /.")).toHaveLength(2);
    expect(connect).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Runtime program").getAttribute("aria-invalid")).toBe("true");

    fireEvent.change(screen.getByLabelText("Runtime program"), { target: { value: "/bin/gateway" } });
    fireEvent.change(screen.getByLabelText("Configuration file"), { target: { value: "/runtime.toml" } });
    expect(screen.getByLabelText("Runtime program").hasAttribute("aria-invalid")).toBe(false);
    expect(screen.queryByText("Enter the full path, beginning with /.")).toBeNull();
  });

  it("saves absolute paths for the next start", async () => {
    const storage = memoryStorage();
    renderSetup(async () => new FakeSession(localState()), storage);

    submitPaths("/Applications/My App/gateway", "/etc/runtime.toml");

    await screen.findByLabelText("Message");
    expect(JSON.parse(storage.getItem(setupStorageKey) ?? "")).toEqual({
      version: 1,
      gatewayPath: "/Applications/My App/gateway",
      configPath: "/etc/runtime.toml",
    });
  });

  it.each(["latest first", "stale first"])("uses only the latest of two connections: %s", async (order) => {
    const [first, second] = [deferred<DesktopSession>(), deferred<DesktopSession>()];
    const stale = new FakeSession(localState());
    const latest = new FakeSession(localState({ turns: [conversationTurn(1n, "From the latest", "Yes")] }));
    renderSetup(vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise));
    submitPaths("/one", "/one.toml");
    submitPaths("/two", "/two.toml");

    const settle = [
      () => act(async () => second.resolve(latest)),
      () => act(async () => first.resolve(stale)),
    ];
    for (const step of order === "latest first" ? settle : settle.reverse()) await step();

    expect(await screen.findByText("From the latest", { selector: ".turn-mine" })).toBeTruthy();
    expect(stale.close).toHaveBeenCalledOnce();
    expect(latest.close).not.toHaveBeenCalled();
  });

  it.each([
    ["storage fails", "/two", "The setup could not be saved on this Mac."],
    ["a path is too long", `/${"r".repeat(4_096)}`, "A path is too long."],
  ])("recovers during an overlapping connection when %s", async (_name, secondPath, text) => {
    const first = deferred<DesktopSession>();
    const stale = new FakeSession(localState());
    const storage = memoryStorage();
    const write = storage.setItem.bind(storage);
    let writes = 0;
    vi.spyOn(storage, "setItem").mockImplementation((key, value) => {
      if (key === setupStorageKey && ++writes === 2) throw new Error("private storage detail");
      write(key, value);
    });
    const connect = vi.fn().mockReturnValueOnce(first.promise);
    renderSetup(connect, storage);
    submitPaths("/one", "/one.toml");
    submitPaths(secondPath, "/two.toml");

    expect((await screen.findByRole("alert")).textContent).toContain(text);
    await act(async () => first.resolve(stale));
    expect(stale.close).toHaveBeenCalledOnce();
    expect(connect).toHaveBeenCalledOnce();
  });
});

describe("leaving and failing", () => {
  it("disconnects on purpose, stays disconnected, and starts again when asked", async () => {
    const session = new FakeSession(localState());
    const { connect } = renderApp({ session });
    await openPrivateMenu();

    fireEvent.click(button("Disconnect"));

    expect(await screen.findByRole("heading", { name: "Not connected" })).toBeTruthy();
    expect(screen.getByText("Nothing is running.")).toBeTruthy();
    expect(session.close).toHaveBeenCalledOnce();
    expect(connect).toHaveBeenCalledOnce();
    fireEvent.click(button("Start"));
    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
  });

  it("keeps preferences changed in one connection for the next one", async () => {
    const storage = memoryStorage();
    const session = new FakeSession(localState());
    session.getPersona.mockResolvedValue(personaState());
    renderApp({ session, storage });
    await ready();
    fireEvent.click(button("Personality"));
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Evening" } });
    fireEvent.click(button("Save as"));
    fireEvent.click(button("Private"));
    fireEvent.click(button("Disconnect"));
    fireEvent.click(await screen.findByRole("button", { name: "Start" }));
    await ready();

    fireEvent.click(button("Personality"));

    expect(await screen.findByText("Evening")).toBeTruthy();
    expect(JSON.parse(storage.getItem(preferencesStorageKey) ?? "").personaPresets).toHaveLength(1);
  });

  it("makes a runtime that did not close unusable until it is restarted, and keeps the draft", async () => {
    const session = new FakeSession(memoryState());
    session.close.mockRejectedValue(new Error("native close detail"));
    renderApp({ session });
    await openPrivateMenu();
    fireEvent.click(button("Disconnect"));

    expect((await screen.findByRole("alert")).textContent).toContain("The assistant did not stop cleanly.");
    expect(button("Needs attention")).toBeTruthy();
    fireEvent.change(message(), { target: { value: "Keep this draft" } });
    fireEvent.submit(message().closest("form")!);
    expect(session.send).not.toHaveBeenCalled();
    expect(message().value).toBe("Keep this draft");
    for (const name of ["Send", "New chat", "Memory", "Personality"]) expect(isOff(name)).toBe(true);
    expect(screen.getAllByText("Restart the assistant first.").length).toBeGreaterThan(0);
  });

  it("restarts directly after a failure and brings the interrupted chat back", async () => {
    const historyStore = new FakeHistoryStore();
    const failed = new FakeSession(localState());
    const next = new FakeSession(continuationReadyState());
    failed.close.mockRejectedValue(new Error("already gone"));
    const connect = vi.fn().mockResolvedValueOnce(failed).mockResolvedValueOnce(next);
    renderApp({ connectSession: connect, historyStore });
    await ready();
    act(() => failed.emit(localState({ turns: [conversationTurn(1n, "Before the crash", "Yes")] })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    act(() => failed.emit(localState({
      phase: "failed",
      error: new Error("gateway exited"),
      turns: [conversationTurn(1n, "Before the crash", "Yes")],
    })));

    expect((await screen.findByRole("alert")).textContent).toContain("The assistant stopped working.");
    expect(screen.queryByText(/gateway exited/)).toBeNull();
    fireEvent.click(button("Restart"));

    expect(await screen.findByRole("heading", { name: "Before the crash" })).toBeTruthy();
    expect(button("Continue this chat").disabled).toBe(false);
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it.each(["failed", "closed"] as const)("holds the way out of a %s runtime until chats are settled", async (phase) => {
    const historyStore = new FakeHistoryStore([continuedConversation("branch", "operation", "preparing")]);
    const session = new FakeSession(continuationReadyState());
    renderApp({ historyStore, session });
    await ready();
    const list = historyStore.pauseNextList();
    act(() => session.emit(continuationReadyState({
      phase,
      status: { ...session.state.status, lastContextSeedOperationId: "operation" },
    })));

    expect(button("Restart").disabled).toBe(true);
    expect(button("Change setup").disabled).toBe(true);
    await act(async () => list.resolve());

    expect(await screen.findByRole("group", { name: "Continued from branch" })).toBeTruthy();
    await waitFor(() => expect(button("Change setup").disabled).toBe(false));
    fireEvent.click(button("Change setup"));
    expect(await screen.findByRole("heading", { name: "Let's get you talking" })).toBeTruthy();
    expect(session.close).toHaveBeenCalledOnce();
  });

  it("holds everything that starts something until past chats are settled", async () => {
    const historyStore = new FakeHistoryStore();
    const list = historyStore.pauseNextList();
    const session = new FakeSession(memoryState());
    renderApp({ historyStore, session });
    fireEvent.change(await screen.findByLabelText("Message"), { target: { value: "Not yet" } });

    for (const name of ["Send", "New chat", "Memory", "Personality"]) expect(isOff(name)).toBe(true);
    fireEvent.click(button("Private"));
    expect(button("Disconnect").disabled).toBe(true);
    fireEvent.submit(message().closest("form")!);
    expect(session.send).not.toHaveBeenCalled();

    await act(async () => list.reject(new Error("history unavailable")));

    await waitFor(() => expect(button("Send").disabled).toBe(false));
    expect(screen.getByText("Your past chats could not be read.")).toBeTruthy();
    expect(isOff("Memory")).toBe(false);
  });
});
