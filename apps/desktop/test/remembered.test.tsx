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
    session.approveMemory.mockResolvedValue(inspectionOf({ ...sister, state: "active" }, 4n));
    session.deleteMemory.mockResolvedValue(9n);

    fireEvent.click(within(line("Has a sister")).getByRole("button", { name: "Keep" }));
    await waitFor(() => expect(line("Has a sister").textContent).toContain("Remembered:"));
    expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n);

    fireEvent.click(within(line("Likes pour-over coffee")).getByRole("button", { name: "Forget" }));
    expect(await screen.findByText("Forgotten.")).toBeTruthy();
    expect(session.deleteMemory).toHaveBeenCalledWith(7n, 3n);
  });

  it("does not keep something other than what was shown", async () => {
    const session = await remember([sister]);
    session.inspectMemory.mockResolvedValue(inspectionOf({ ...sister, updatedAtMs: 1n }));
    fireEvent.click(button("Keep"));
    expect((await screen.findByRole("alert")).textContent).toBe("That did not work. Try again.");
    expect(session.approveMemory).not.toHaveBeenCalled();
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
    fireEvent.click(button("Open"));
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
});
