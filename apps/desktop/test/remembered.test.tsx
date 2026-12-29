// @vitest-environment jsdom

import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { CommandRejectedError, type MemoryInspection, type MemorySummary } from "conversation-runtime/browser";
import { afterEach, describe, expect, it } from "vitest";

import type { ConversationSessionState } from "../src/runtime/conversation-session.js";
import {
  activeVoice,
  button,
  conversationTurn,
  FakeSession,
  memoryState,
  message,
  personaState,
  ready,
  renderApp,
} from "./support.js";

afterEach(cleanup);

function summary(id: bigint, contentPreview: string, changes: Partial<MemorySummary> = {}): MemorySummary {
  return { id, contentPreview, kind: "semantic", state: "active", pinned: false, updatedAtMs: 1_750_000_000_000n, ...changes };
}

function inspectionOf(record: MemorySummary, revision = 3n): MemoryInspection {
  return {
    record: {
      id: record.id, kind: record.kind, content: record.contentPreview, state: record.state, confidence: 900n,
      createdAtMs: record.updatedAtMs, updatedAtMs: record.updatedAtMs, pinned: false, revision,
      retention: { kind: "until_deleted" }, lastUsedAtMs: null, lastRetrievalReason: null,
    },
    sources: [], approvals: [], sourcesTruncated: false, approvalsTruncated: false,
  };
}

const said = [conversationTurn(1n, "I like pour-over", "Noted.")];
const coffee = summary(7n, "Likes pour-over coffee");
const sister = summary(8n, "Has a sister", { kind: "relationship", state: "candidate" });

async function remember(records: MemorySummary[], created = records.length) {
  const session = new FakeSession(memoryState({ turns: said }));
  renderApp({ session });
  await ready();
  await waitFor(() => expect(session.listMemories).toHaveBeenCalled());
  session.listMemories.mockResolvedValue({ records, nextCursor: null });
  session.inspectMemory.mockImplementation(async (id) => inspectionOf(records.find((record) => record.id === id)!));
  await act(async () => session.emitMemoryExtracted({ created, activated: created, pendingApproval: 0 }));
  return session;
}

function line(text: string): HTMLElement {
  return screen.getByText(text).closest("li")!;
}

describe("remembered lines", () => {
  it("shows only what is new, where it was said, and asks about what waits for an answer", async () => {
    await remember([sister, coffee, summary(3n, "Old news")], 2);

    expect(line("Likes pour-over coffee").textContent).toContain("Remembered:");
    expect(line("Has a sister").textContent).toContain("Should I remember this?");
    expect(screen.queryByText("Old news")).toBeNull();
    expect(within(button(/^Memory/)).getByText("1 waiting for your answer")).toBeTruthy();
    expect(screen.getAllByRole("status").some((status) => status.textContent === "Should I remember this? Has a sister")).toBe(true);
  });

  it("keeps, declines and forgets with the revision that was read", async () => {
    const session = await remember([sister, coffee]);
    session.approveMemory.mockImplementation(async () => {
      session.listMemories.mockResolvedValue({ records: [{ ...sister, state: "active" }, coffee], nextCursor: null });
      return inspectionOf({ ...sister, state: "active" }, 4n);
    });
    session.deleteMemory.mockResolvedValue(9n);

    fireEvent.click(within(line("Has a sister")).getByRole("button", { name: "Keep" }));
    await waitFor(() => expect(line("Has a sister").textContent).toContain("Remembered:"));
    expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n);

    fireEvent.click(within(line("Likes pour-over coffee")).getByRole("button", { name: "Forget" }));
    expect(await screen.findByText("Forgotten.")).toBeTruthy();
    expect(session.deleteMemory).toHaveBeenCalledWith(7n, 3n);
  });

  it.each([
    ["a later change", { updatedAtMs: 1n }],
    ["other words with the same date", { contentPreview: "Has a sister and a brother" }],
  ])("does not keep something other than what was shown: %s", async (_, changes) => {
    const session = await remember([sister]);
    session.inspectMemory.mockResolvedValue(inspectionOf({ ...sister, ...changes }));
    fireEvent.click(button("Keep"));
    expect((await screen.findByRole("alert")).textContent).toBe("It changed in the meantime. Read it again before you answer.");
    expect(session.approveMemory).not.toHaveBeenCalled();
  });

  it("asks with the whole text, and not with the start of it", async () => {
    const whole = "Has a sister who lives in Oslo, works nights and is allergic to peanuts";
    const session = new FakeSession(memoryState({ turns: said }));
    renderApp({ session });
    await ready();
    await waitFor(() => expect(session.listMemories).toHaveBeenCalled());
    const cut = { ...sister, contentPreview: "Has a sister who lives in…" };
    session.listMemories.mockResolvedValue({ records: [cut, coffee], nextCursor: null });
    session.inspectMemory.mockResolvedValue(inspectionOf({ ...sister, contentPreview: whole }));
    session.approveMemory.mockResolvedValue(inspectionOf({ ...sister, state: "active" }, 4n));
    await act(async () => session.emitMemoryExtracted({ created: 2, activated: 1, pendingApproval: 1 }));

    expect(line(whole).textContent).toContain("Should I remember this?");
    expect(line("Likes pour-over coffee")).toBeTruthy();
    fireEvent.click(button("Keep"));
    await waitFor(() => expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n));
  });

  it("waits for the reply to finish before reading back what is new", async () => {
    const session = new FakeSession(memoryState({ turns: said }));
    renderApp({ session });
    await ready();
    const streaming = conversationTurn(2n, "And you?", "Me", "streaming");
    act(() => session.emit(memoryState({ phase: "streaming", turns: [...said, streaming], activeTurn: streaming })));
    session.listMemories.mockClear().mockResolvedValue({ records: [coffee], nextCursor: null });
    act(() => session.emitMemoryExtracted({ created: 1, activated: 1, pendingApproval: 0 }));
    expect(session.listMemories).not.toHaveBeenCalled();

    act(() => session.emit(memoryState({ turns: [...said, conversationTurn(2n, "And you?", "Me too")] })));

    expect(await screen.findByText("Likes pour-over coffee")).toBeTruthy();
    // It stands under the turn it came from, not under the newest one.
    const order = screen.getByRole("log").textContent ?? "";
    expect(order.indexOf("Likes pour-over coffee")).toBeLessThan(order.indexOf("And you?"));
  });

  it("shows a short note in voice mode, and the words once voice is off", async () => {
    const voiceState = {
      ...memoryState().status,
      capabilities: [...memoryState().status.capabilities, "voice_session"],
    } as ConversationSessionState["status"];
    const session = new FakeSession(memoryState({ status: voiceState, turns: said, voice: activeVoice() }));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    act(() => session.emitMemoryExtracted({ created: 1, activated: 1, pendingApproval: 0 }));
    expect(within(screen.getByRole("dialog", { name: "Voice" })).getByText("Remembered something new")).toBeTruthy();
    expect(session.listMemories).not.toHaveBeenCalled();

    session.listMemories.mockResolvedValue({ records: [coffee], nextCursor: null });
    act(() => session.emit(memoryState({ status: voiceState, turns: said, voice: { ...activeVoice(), session: "idle", capture: "stopped", visual: "idle", sessionId: undefined } })));
    expect(await screen.findByText("Likes pour-over coffee")).toBeTruthy();
  });

  it("says that something was remembered even when it cannot be read back", async () => {
    const session = new FakeSession(memoryState({ turns: said }));
    renderApp({ session });
    await ready();
    session.listMemories.mockRejectedValue(new CommandRejectedError({
      code: "memory_unavailable", kind: "invalid_state", stage: "memory", message: "x",
    }));
    await act(async () => session.emitMemoryExtracted({ created: 1, activated: 1, pendingApproval: 0 }));
    expect(screen.getByText(/Remembered something new/)).toBeTruthy();
    fireEvent.click(button("Open Memory"));
    expect(await screen.findByRole("heading", { name: "Memory" })).toBeTruthy();
  });

  it("reads an open memory page again when something new arrives", async () => {
    const session = new FakeSession(memoryState());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Memory"));
    expect(await screen.findByText(/^Nothing yet\./)).toBeTruthy();
    session.listMemories.mockResolvedValue({ records: [coffee], nextCursor: null });
    await act(async () => session.emitMemoryExtracted({ created: 1, activated: 1, pendingApproval: 0 }));
    expect(await screen.findByText("Likes pour-over coffee")).toBeTruthy();
  });

  it("shows the new fact and not an older one that was only given a new date", async () => {
    const redated = summary(3n, "Lives in Oslo", { updatedAtMs: 1_750_000_000_900n });
    await remember([summary(9n, "Works nights now", { updatedAtMs: 1_750_000_001_000n }), redated, coffee], 1);
    expect(screen.getByText("Works nights now")).toBeTruthy();
    expect(screen.queryByText("Lives in Oslo")).toBeNull();
    expect(screen.queryByText("Likes pour-over coffee")).toBeNull();
  });

  it.each(["Keep", "Don't keep"])("follows an answer given on the Memory page: %s", async (choice) => {
    const session = await remember([sister, coffee]);
    session.approveMemory.mockImplementation(async () => {
      const kept = { ...sister, state: "active" as const };
      session.listMemories.mockResolvedValue({ records: [kept, coffee], nextCursor: null });
      return inspectionOf(kept, 4n);
    });
    session.deleteMemory.mockImplementation(async () => {
      session.listMemories.mockResolvedValue({ records: [coffee], nextCursor: null });
      return 9n;
    });
    fireEvent.click(button(/^Memory/));
    fireEvent.click(await screen.findByRole("button", { name: choice }));
    await waitFor(() => expect(screen.queryByRole("button", { name: choice })).toBeNull());
    fireEvent.click(button("Open I like pour-over"));

    await screen.findByLabelText("Message");
    if (choice === "Keep") expect(line("Has a sister").textContent).toContain("Remembered:");
    else expect(screen.queryByText("Has a sister")).toBeNull();
    expect(screen.queryByText(/Should I remember this/, { selector: "li p" })).toBeNull();
    expect(line("Likes pour-over coffee").textContent).toContain("Remembered:");
  });

  it("does not take a line away because the list was only read in part", async () => {
    const session = await remember([coffee]);
    session.listMemories
      .mockResolvedValueOnce({ records: [sister], nextCursor: { beforeId: 8n } })
      .mockResolvedValueOnce({ records: [coffee], nextCursor: null });
    await act(async () => session.emitMemoryExtracted({ created: 1, activated: 0, pendingApproval: 1 }));
    expect(line("Likes pour-over coffee")).toBeTruthy();
    expect(line("Has a sister")).toBeTruthy();
  });

  it("moves the focus on after an answer", async () => {
    const session = await remember([sister, coffee]);
    session.approveMemory.mockResolvedValue(inspectionOf({ ...sister, state: "active" }, 4n));
    session.deleteMemory.mockResolvedValue(9n);
    const press = (text: string, name: string) => {
      const target = within(line(text)).getByRole("button", { name });
      target.focus();
      fireEvent.click(target);
    };
    press("Likes pour-over coffee", "Forget");
    await waitFor(() => expect(document.activeElement).toBe(within(line("Has a sister")).getByRole("button", { name: "Keep" })));
    session.listMemories.mockResolvedValue({ records: [{ ...sister, state: "active" }], nextCursor: null });
    press("Has a sister", "Keep");
    await waitFor(() => expect(document.activeElement).toBe(within(line("Has a sister")).getByRole("button", { name: "Forget" })));
    press("Has a sister", "Forget");
    await waitFor(() => expect(document.activeElement).toBe(message()));
  });

  it("starts without lines in another chat", async () => {
    const session = new FakeSession(memoryState());
    session.getPersona.mockResolvedValue(personaState());
    session.updatePersona.mockImplementation(async (persona) => persona);
    renderApp({ session });
    await ready();
    session.listMemories.mockResolvedValue({ records: [coffee], nextCursor: null });
    // Noted from the chat before this one, so it stands above everything said here.
    await act(async () => session.emitMemoryExtracted({ created: 1, activated: 1, pendingApproval: 0 }));
    act(() => session.emit(memoryState({ turns: said })));
    expect(line("Likes pour-over coffee")).toBeTruthy();

    fireEvent.click(button("Personality"));
    fireEvent.click(await screen.findByRole("radio", { name: /^Straight answers/ }));
    fireEvent.click(button("Save"));
    await waitFor(() => expect(session.updatePersona).toHaveBeenCalled());
    fireEvent.click(button("New chat"));
    await screen.findByLabelText("Message");
    act(() => session.emit(memoryState({ turns: [...said, conversationTurn(2n, "Hello again", "Hello")] })));

    expect(within(screen.getByRole("log")).getByText("Hello again")).toBeTruthy();
    expect(screen.queryByText("Likes pour-over coffee")).toBeNull();
  });
});
