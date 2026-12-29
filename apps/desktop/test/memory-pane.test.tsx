// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import {
  CommandRejectedError,
  type MemoryInspection,
  type MemoryPage,
  type MemoryRetention,
  type MemorySummary,
} from "conversation-runtime/browser";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MemoryPane } from "../src/components/MemoryPane.js";
import { button, deferred, FakeSession, memoryState } from "./support.js";

afterEach(cleanup);

const at = 1_750_000_000_000n;

function summary(id: bigint, contentPreview: string, changes: Partial<MemorySummary> = {}): MemorySummary {
  return { id, contentPreview, kind: "semantic", state: "active", pinned: false, updatedAtMs: at, ...changes };
}

function inspection(record: MemorySummary, changes: Partial<MemoryInspection["record"]> = {}): MemoryInspection {
  return {
    record: {
      id: record.id, kind: record.kind, content: record.contentPreview, state: record.state,
      confidence: 840n, createdAtMs: 1_740_000_000_000n, updatedAtMs: record.updatedAtMs, pinned: record.pinned,
      revision: 3n, retention: { kind: "until_deleted" }, lastUsedAtMs: null, lastRetrievalReason: "exact_phrase",
      ...changes,
    },
    sources: [
      { kind: "user_provided", sourceId: "source-older", sourceTimestampMs: at, actor: "local-user" },
      { kind: "user_edited", sourceId: "source-newer", sourceTimestampMs: at, actor: "local-user" },
    ],
    approvals: [{ confirmationId: "confirmation-1", actor: "local-user", confirmedAtMs: at, approvedRevision: 2n }],
    sourcesTruncated: false,
    approvalsTruncated: false,
  };
}

function refusal(code: "memory_not_found" | "memory_unavailable" | "memory_conflict") {
  return new CommandRejectedError({ code, kind: "invalid_state", stage: "memory", message: code });
}

const coffee = summary(7n, "Likes pour-over coffee");
const sister = summary(8n, "Has a sister called Xiaoyu", { kind: "relationship", state: "candidate" });
const trip = summary(6n, "Goes to Melbourne in January", { kind: "episodic" });
const friend = summary(5n, "Jack is a friend", { kind: "relationship" });
const expired = summary(4n, "An old plan", { kind: "episodic", state: "expired" });

function show(records: MemorySummary[] | MemoryPage[], props: Partial<Parameters<typeof MemoryPane>[0]> = {}) {
  const session = new FakeSession(memoryState());
  const pages = records.length > 0 && "records" in records[0]!
    ? records as MemoryPage[]
    : [{ records: records as MemorySummary[], nextCursor: null }];
  for (const page of pages) session.listMemories.mockResolvedValueOnce(page);
  const all = pages.flatMap((page) => page.records);
  session.inspectMemory.mockImplementation(async (id) => inspection(all.find((record) => record.id === id)!));
  const onChanged = vi.fn();
  const element = (refreshSignal: number) => (
    <MemoryPane available canChange onChanged={onChanged} onChangeSetup={vi.fn()} refreshSignal={refreshSignal} session={session} {...props} />
  );
  const view = render(element(0));
  return { onChanged, refresh: () => view.rerender(element(1)), session };
}

function row(text: string | RegExp): HTMLElement {
  return screen.getByText(text).closest("li")!;
}

describe("the memory page", () => {
  it("asks first, then groups the rest by what it is about", async () => {
    show([sister, coffee, trip, friend, expired, summary(3n, "Is called Chen", { kind: "identity", pinned: true })]);
    await screen.findByText("Likes pour-over coffee");
    expect(screen.getByText("What I know about you. It stays on this Mac.")).toBeTruthy();
    const inside = (name: string) => within(screen.getByRole("region", { name })).getAllByRole("listitem").map((item) => item.textContent);
    expect(inside("Should I remember this?")).toEqual([expect.stringContaining("Xiaoyu")]);
    expect(inside("About you")).toEqual([expect.stringContaining("coffee"), expect.stringMatching(/^Is called Chen(?!.*Pinned)/)]);
    expect(inside("People")).toEqual([expect.stringContaining("Jack")]);
    expect(inside("Recent")).toEqual([expect.stringContaining("Melbourne")]);
    expect(row("An old plan").closest("details")?.open).toBe(false);
    expect(document.body.textContent).not.toMatch(/candidate|semantic|episodic/i);
  });

  it("invites when nothing is known yet, and says how to turn memory on when it is off", async () => {
    const pending = deferred<MemoryPage>();
    const session = new FakeSession(memoryState());
    session.listMemories.mockReturnValueOnce(pending.promise);
    const onChangeSetup = vi.fn();
    const props = { canChange: true, onChanged: vi.fn(), onChangeSetup, refreshSignal: 0, session };
    const view = render(<MemoryPane available {...props} />);
    expect(screen.queryByText(/^Nothing yet\./)).toBeNull();
    await act(async () => pending.resolve({ records: [], nextCursor: null }));
    expect(screen.getByText("Nothing yet. Tell me something about yourself and I'll remember it.")).toBeTruthy();

    view.rerender(<MemoryPane {...props} available={false} />);
    expect(screen.getByText("Memory is off.")).toBeTruthy();
    fireEvent.click(button("Change setup"));
    expect(onChangeSetup).toHaveBeenCalledOnce();
  });

  it("reads every page without repeating a row, and picks up a failed one where it stopped", async () => {
    const { session } = show([]);
    await screen.findByText(/^Nothing yet\./);
    cleanup();
    session.listMemories.mockReset()
      .mockResolvedValueOnce({ records: [coffee, trip], nextCursor: { beforeId: 6n } })
      .mockRejectedValueOnce(refusal("memory_unavailable"))
      .mockResolvedValueOnce({ records: [trip, friend], nextCursor: null });
    render(<MemoryPane available canChange onChanged={vi.fn()} onChangeSetup={vi.fn()} refreshSignal={0} session={session} />);
    expect((await screen.findByRole("alert")).textContent).toContain("Memory is not available for a moment.");
    expect(screen.getByText("Likes pour-over coffee")).toBeTruthy();
    fireEvent.click(button("Try again"));
    expect(await screen.findByText("Jack is a friend")).toBeTruthy();
    expect(screen.getAllByText("Goes to Melbourne in January")).toHaveLength(1);
    expect(session.listMemories.mock.calls.map(([cursor]) => cursor)).toEqual([null, { beforeId: 6n }, { beforeId: 6n }]);
  });

  it("reads again when something new was remembered", async () => {
    const { refresh, session } = show([coffee]);
    await screen.findByText("Likes pour-over coffee");
    session.listMemories.mockResolvedValueOnce({ records: [trip], nextCursor: null });
    refresh();
    expect(await screen.findByText("Goes to Melbourne in January")).toBeTruthy();
    expect(screen.queryByText("Likes pour-over coffee")).toBeNull();
  });
});

describe("answers", () => {
  it("keeps what waits, with the revision that was read, and counts again", async () => {
    const { onChanged, session } = show([sister]);
    session.approveMemory.mockResolvedValueOnce(inspection({ ...sister, state: "active" }, { revision: 4n }));
    fireEvent.click(await screen.findByRole("button", { name: "Keep" }));
    expect(await screen.findByText("I'll remember that.")).toBeTruthy();
    expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n);
    expect(within(screen.getByRole("region", { name: "People" })).getByText(/Xiaoyu/)).toBeTruthy();
    expect(onChanged).toHaveBeenCalledOnce();
  });

  it("drops what waits without asking twice", async () => {
    const { session } = show([sister]);
    session.deleteMemory.mockResolvedValueOnce(4n);
    fireEvent.click(await screen.findByRole("button", { name: "Don't keep" }));
    expect(await screen.findByText("Not kept.")).toBeTruthy();
    expect(session.deleteMemory).toHaveBeenCalledWith(8n, 3n);
    expect(screen.queryByText(/Xiaoyu/)).toBeNull();
  });

  it("asks once before it forgets, and moves the focus on", async () => {
    const { session } = show([coffee, trip]);
    session.deleteMemory.mockResolvedValueOnce(4n);
    await screen.findByText("Likes pour-over coffee");
    fireEvent.click(within(row("Likes pour-over coffee")).getByRole("button", { name: "Forget" }));
    const question = screen.getByRole("group", { name: "Forget this?" });
    expect(document.activeElement).toBe(within(question).getByRole("button", { name: "Forget" }));
    fireEvent.click(within(question).getByRole("button", { name: "Cancel" }));
    expect(session.deleteMemory).not.toHaveBeenCalled();
    await waitFor(() => expect(document.activeElement).toBe(within(row("Likes pour-over coffee")).getByRole("button", { name: "Forget" })));

    fireEvent.click(within(row("Likes pour-over coffee")).getByRole("button", { name: "Forget" }));
    fireEvent.click(within(screen.getByRole("group", { name: "Forget this?" })).getByRole("button", { name: "Forget" }));
    expect(await screen.findByText("Forgotten.")).toBeTruthy();
    expect(screen.queryByText("Likes pour-over coffee")).toBeNull();
    await waitFor(() => expect(document.activeElement?.textContent).toContain("Melbourne"));
  });

  it.each([
    ["memory_conflict", "That memory changed in the meantime. Read it again before you answer.", 2],
    ["memory_not_found", "That memory is already gone.", 2],
    ["memory_unavailable", "It could not be kept. Try again.", 1],
  ] as const)("says what happened on %s", async (code, text, reads) => {
    const { onChanged, session } = show([sister]);
    session.approveMemory.mockRejectedValueOnce(refusal(code));
    fireEvent.click(await screen.findByRole("button", { name: "Keep" }));
    expect(await screen.findByText(text)).toBeTruthy();
    await waitFor(() => expect(session.listMemories).toHaveBeenCalledTimes(reads));
    expect(onChanged).not.toHaveBeenCalled();
  });

  it.each([
    ["a later change", { updatedAtMs: at + 1n }],
    ["other words with the same date", { content: "Has a sister called Xiaoyu and a brother" }],
  ])("never keeps what is no longer what was shown: %s", async (_, changes) => {
    const { session } = show([sister]);
    session.inspectMemory.mockResolvedValue(inspection(sister, changes));
    fireEvent.click(await screen.findByRole("button", { name: "Keep" }));
    expect(await screen.findByText(/changed in the meantime/)).toBeTruthy();
    expect(session.approveMemory).not.toHaveBeenCalled();
  });

  it("shows all of what waits for an answer, and keeps it with one press", async () => {
    const whole = "Has a sister called Xiaoyu who lives in Oslo,\nworks nights and is allergic to peanuts";
    const cut = { ...sister, contentPreview: "Has a sister called Xiaoyu who lives…" };
    const long = { ...coffee, contentPreview: "Likes pour-over coffee from…" };
    const { session } = show([cut, long]);
    session.inspectMemory.mockImplementation(async () => inspection(cut, { content: whole }));
    session.approveMemory.mockResolvedValueOnce(inspection({ ...cut, state: "active" }, { content: whole, revision: 4n }));
    expect(await screen.findByText(/works nights and is allergic to peanuts/)).toBeTruthy();
    // Only what waits is read in full.
    expect(session.inspectMemory.mock.calls).toEqual([[8n]]);
    fireEvent.click(button("Keep"));
    expect(await screen.findByText("I'll remember that.")).toBeTruthy();
    expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n);
  });

  it("does not keep a text that could only be shown in part, and then shows it all", async () => {
    const cut = { ...sister, contentPreview: "Has a sister called Xiaoyu who lives…" };
    const { session } = show([cut]);
    session.listMemories.mockResolvedValue({ records: [cut], nextCursor: null });
    session.inspectMemory
      .mockRejectedValueOnce(refusal("memory_unavailable"))
      .mockResolvedValue(inspection(cut, { content: "Has a sister called Xiaoyu who lives in Oslo" }));
    fireEvent.click(await screen.findByRole("button", { name: "Keep" }));
    expect(await screen.findByText("Has a sister called Xiaoyu who lives in Oslo")).toBeTruthy();
    expect(session.approveMemory).not.toHaveBeenCalled();
    fireEvent.click(button("Keep"));
    await waitFor(() => expect(session.approveMemory).toHaveBeenCalledWith(8n, 3n));
  });

  it("does not keep the stored words while open details still show older ones", async () => {
    const { refresh, session } = show([sister]);
    fireEvent.click(await screen.findByRole("button", { name: /Xiaoyu/ }));
    await screen.findByRole("group", { name: "Details" });
    const changed = { ...sister, contentPreview: "Has a brother", updatedAtMs: at + 1n };
    session.listMemories.mockResolvedValue({ records: [changed], nextCursor: null });
    session.inspectMemory.mockResolvedValue(inspection(changed));
    refresh();
    await waitFor(() => expect(session.listMemories).toHaveBeenCalledTimes(2));

    expect(screen.getByText("Has a sister called Xiaoyu")).toBeTruthy();
    fireEvent.click(button("Keep"));
    expect(await screen.findByText(/changed in the meantime/)).toBeTruthy();
    expect(session.approveMemory).not.toHaveBeenCalled();
    expect(screen.getByText("Has a brother")).toBeTruthy();
  });

  it("only shows memories when the runtime does not allow changes", async () => {
    show([sister, coffee], { canChange: false });
    await screen.findByText("Likes pour-over coffee");
    for (const name of ["Keep", "Don't keep", "Forget"]) expect(screen.queryByRole("button", { name })).toBeNull();
  });
});

describe("details", () => {
  it("opens in place in plain words, with the technical part closed but complete", async () => {
    const { session } = show([coffee]);
    session.inspectMemory.mockResolvedValue(inspection(coffee, { content: "Likes pour-over coffee, in full" }));
    const open = await screen.findByRole("button", { name: /Likes pour-over coffee/ });
    fireEvent.click(open);
    const details = await screen.findByRole("group", { name: "Details" });
    expect(open.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("Likes pour-over coffee, in full")).toBeTruthy();
    expect(details.textContent).toMatch(/FromYou told me.*KeptUntil you delete it.*Last usedNot yet/);
    const technical = within(details).getByText("Technical details").closest("details")!;
    expect(technical.open).toBe(false);
    const text = technical.textContent ?? "";
    for (const part of ["Memory ID7", "KindSemantic", "StateActive", "Confidence840 of 1000", "Revision3", "PinnedNo", "Exact phrase", "confirmation-1"]) {
      expect(text).toContain(part);
    }
    expect(text.indexOf("source-older")).toBeLessThan(text.indexOf("source-newer"));
    fireEvent.click(open);
    expect(screen.queryByRole("group", { name: "Details" })).toBeNull();
  });

  it.each([
    [{ kind: "until", expiresAtMs: at }, /^KeptUntil .*2025/],
    [{ kind: "working", expiresAtMs: at }, /^KeptUntil .*2025/],
    [{ kind: "session", sessionId: 42n }, /^KeptUntil this chat ends$/],
  ] as [MemoryRetention, RegExp][])("says how long it is kept: %#", async (retention, text) => {
    const { session } = show([coffee]);
    session.inspectMemory.mockResolvedValue(inspection(coffee, { retention }));
    fireEvent.click(await screen.findByRole("button", { name: /coffee/ }));
    expect((await screen.findByText("Kept")).parentElement?.textContent).toMatch(text);
  });

  it("survives a clock beyond JavaScript's dates, and says that older entries are missing", async () => {
    const { session } = show([coffee]);
    session.inspectMemory.mockResolvedValue({
      ...inspection(coffee, { createdAtMs: 9_000_000_000_000_000n }),
      approvalsTruncated: true,
      sourcesTruncated: true,
    });
    fireEvent.click(await screen.findByRole("button", { name: /coffee/ }));
    expect(await screen.findByText("Unknown date")).toBeTruthy();
    expect(screen.getByText("Older entries are not shown.")).toBeTruthy();
    expect(screen.getByText("Older approvals are not shown.")).toBeTruthy();
  });

  it("ignores details that arrive after another row was opened", async () => {
    const slow = deferred<MemoryInspection>();
    const { session } = show([coffee, trip]);
    session.inspectMemory
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce(inspection(trip, { content: "Goes to Melbourne in January, in full" }));
    fireEvent.click(await screen.findByRole("button", { name: /coffee/ }));
    fireEvent.click(screen.getByRole("button", { name: /Melbourne/ }));
    expect(await screen.findByText("Goes to Melbourne in January, in full")).toBeTruthy();
    await act(async () => slow.resolve(inspection(coffee, { content: "Likes pour-over coffee, in full" })));
    expect(screen.queryByText("Likes pour-over coffee, in full")).toBeNull();
  });

  it.each([
    ["memory_not_found", "That memory is already gone.", 2],
    ["memory_unavailable", "The details could not be read. Try again.", 1],
  ] as const)("explains details that cannot be read: %s", async (code, text, reads) => {
    const { session } = show([coffee]);
    session.inspectMemory.mockRejectedValue(refusal(code));
    fireEvent.click(await screen.findByRole("button", { name: /coffee/ }));
    expect(await screen.findByText(text)).toBeTruthy();
    expect(session.listMemories).toHaveBeenCalledTimes(reads);
  });

  it("finishes reading the details when the list is read again meanwhile", async () => {
    const session = new FakeSession(memoryState());
    session.listMemories.mockResolvedValue({ records: [coffee], nextCursor: null });
    const details = deferred<MemoryInspection>();
    session.inspectMemory.mockReturnValue(details.promise);
    const page = (refreshSignal: number) => (
      <MemoryPane available canChange onChanged={vi.fn()} onChangeSetup={vi.fn()} refreshSignal={refreshSignal} session={session} />
    );
    const view = render(page(0));
    fireEvent.click(await screen.findByRole("button", { name: /^Likes pour-over coffee/ }));
    expect(screen.getByText("Reading…")).toBeTruthy();
    view.rerender(page(1));
    await act(async () => details.resolve(inspection(coffee)));
    expect(screen.queryByText("Reading…")).toBeNull();
    expect(screen.getByRole("group", { name: "Details" })).toBeTruthy();
  });
});
