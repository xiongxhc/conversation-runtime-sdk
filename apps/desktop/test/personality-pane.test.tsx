// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import type { PersonaState } from "conversation-runtime/browser";
import { afterEach, describe, expect, it, vi } from "vitest";

import { PersonalityPane } from "../src/components/PersonalityPane.js";
import { defaultPreferences, preferencesStorageKey, type Preferences } from "../src/preferences/preferences.js";
import {
  button,
  conversationTurn,
  deferred,
  FakeHistoryStore,
  FakeSession,
  localState,
  memoryStorage,
  personaState,
  ready,
  renderApp,
} from "./support.js";

afterEach(cleanup);

const calm = { name: "Calm", persona: personaState({ mode: "reflective", warmth: 30 }) };
const focused = { name: "Focused", persona: personaState({ mode: "direct_answer", warmth: 20 }) };

/** The pane with a parent that keeps preferences, as the app does. */
async function show(session: FakeSession, start: Partial<Preferences> = {}, persona = personaState()) {
  if (!session.getPersona.getMockImplementation()) session.getPersona.mockResolvedValue(persona);
  session.updatePersona.mockImplementation(async (value) => value);
  const applied = vi.fn();
  const latest = { preferences: { ...defaultPreferences, ...start } as Preferences };
  function Parent() {
    const [preferences, setPreferences] = useState(latest.preferences);
    return (
      <PersonalityPane
        onPersonaApplied={applied}
        onPreferencesChange={(next) => {
          latest.preferences = next;
          setPreferences(next);
        }}
        preferences={preferences}
        session={session}
      />
    );
  }
  render(<Parent />);
  await screen.findByLabelText("Warmth");
  return { applied, latest };
}

function set(name: string, value: number) {
  fireEvent.change(screen.getByLabelText(name), { target: { value: String(value) } });
}

describe("the personality page", () => {
  it("shows the four styles and the levels in words, with the number only for assistive tools", async () => {
    await show(new FakeSession(localState()));
    expect(screen.getByRole<HTMLInputElement>("radio", { name: /^Companion/ }).checked).toBe(true);
    for (const name of [/^Straight answers/, /^Brainstorm/, /^Listener/]) expect(screen.getByRole("radio", { name })).toBeTruthy();
    // The finer points are there for whoever looks for them.
    const fine = screen.getByText("Fine-tune").closest("details")!;
    expect(fine.open).toBe(false);
    fine.open = true;
    const warmth = screen.getByLabelText("Warmth");
    expect(warmth).toHaveProperty("value", "70");
    expect(warmth.getAttribute("aria-valuetext")).toBe("70 of 100, from cool to warm");
    expect(document.body.textContent).not.toContain("70");
    expect(screen.getAllByRole("slider").map((slider) => slider.getAttribute("aria-label"))).toEqual([
      "Warmth", "Humor", "Teasing", "Initiative", "Directness", "Closeness", "Length", "Questions",
    ]);
  });

  it("saves only a real change, and remembers it for the next start", async () => {
    const session = new FakeSession(localState());
    const { applied, latest } = await show(session);
    const noSave = () => expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    noSave();
    set("Warmth", 90);
    expect(screen.getByText("This starts a new chat. Your memories stay.")).toBeTruthy();
    // Outside the part that scrolls, so it is in sight wherever the change was made.
    expect(button("Save").closest(".page")).toBeNull();
    set("Warmth", 70);
    noSave();
    set("Warmth", 90);
    fireEvent.click(screen.getByRole("radio", { name: /^Listener/ }));
    fireEvent.click(button("Save"));

    const chosen = personaState({ mode: "reflective", warmth: 90 });
    expect(session.updatePersona).toHaveBeenCalledWith(chosen);
    expect(await screen.findByText("Saved. A new chat has started.")).toBeTruthy();
    expect(applied).toHaveBeenCalledWith({ fresh: true });
    expect(latest.preferences).toMatchObject({ activePresetName: null, persona: chosen });
    noSave();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("heading", { name: "Personality" })));
  });

  it("keeps the draft when saving fails", async () => {
    const session = new FakeSession(localState());
    const { applied, latest } = await show(session);
    session.updatePersona.mockRejectedValueOnce(new Error("boom"));
    set("Warmth", 90);
    fireEvent.click(button("Save"));
    expect((await screen.findByRole("alert")).textContent).toBe("The personality could not be changed. Try again.");
    expect(screen.getByLabelText("Warmth")).toHaveProperty("value", "90");
    expect(applied).not.toHaveBeenCalled();
    expect(latest.preferences.persona).toBeUndefined();
  });

  it("offers another try when it cannot be read", async () => {
    const session = new FakeSession(localState());
    session.getPersona.mockRejectedValueOnce(new Error("boom")).mockResolvedValueOnce(personaState());
    render(<PersonalityPane onPersonaApplied={vi.fn()} onPreferencesChange={vi.fn()} preferences={defaultPreferences} session={session} />);
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    expect(await screen.findByLabelText("Warmth")).toHaveProperty("value", "70");
  });

  it("saves a personality by name, and refuses one without", async () => {
    const { applied, latest } = await show(new FakeSession(localState()));
    fireEvent.click(button("Save as"));
    expect(screen.getByRole("alert").textContent).toBe("Give it a name of up to 64 characters.");
    set("Warmth", 82);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: " Evening " } });
    fireEvent.click(button("Save as"));
    expect(latest.preferences.personaPresets).toEqual([{ name: "Evening", persona: personaState({ warmth: 82 }) }]);
    expect(applied).not.toHaveBeenCalled();
  });

  it("uses a saved one, marks it, and drops the mark once it is changed", async () => {
    const session = new FakeSession(localState());
    const { applied, latest } = await show(session, { personaPresets: [focused] });
    fireEvent.click(button("Use Focused"));
    expect(await screen.findByText("In use")).toBeTruthy();
    expect(applied).toHaveBeenLastCalledWith({ fresh: true });
    expect(latest.preferences).toMatchObject({ activePresetName: "Focused", persona: focused.persona });
    // Using it again changes nothing, so the chat goes on.
    fireEvent.click(button("Use Focused"));
    await waitFor(() => expect(applied).toHaveBeenLastCalledWith({ fresh: false }));
    set("Warmth", 55);
    fireEvent.click(button("Save"));
    await waitFor(() => expect(screen.queryByText("In use")).toBeNull());
    expect(latest.preferences.activePresetName).toBeNull();
  });

  it("does not bring back one that was deleted while another was being applied", async () => {
    const session = new FakeSession(localState());
    const { latest } = await show(session, { personaPresets: [calm, focused] });
    const pending = deferred<PersonaState>();
    session.updatePersona.mockReturnValueOnce(pending.promise);
    fireEvent.click(button("Use Calm"));
    fireEvent.click(button("Delete Focused"));
    expect(document.activeElement?.textContent).toBe("Saved personalities");
    await act(async () => pending.resolve(calm.persona));
    expect(latest.preferences).toMatchObject({ activePresetName: "Calm", personaPresets: [calm] });
  });

  it("forgets the mark when the one in use is deleted", async () => {
    const { latest } = await show(new FakeSession(localState()), { activePresetName: "Calm", personaPresets: [calm] }, calm.persona);
    fireEvent.click(button("Delete Calm"));
    expect(latest.preferences).toMatchObject({ activePresetName: null, personaPresets: [] });
  });
});

describe("the chosen personality in the app", () => {
  function storageWith(preferences: Partial<Preferences>) {
    const storage = memoryStorage();
    storage.setItem(preferencesStorageKey, JSON.stringify({ ...defaultPreferences, ...preferences }));
    return storage;
  }
  const stored = (storage: Storage) => JSON.parse(storage.getItem(preferencesStorageKey) ?? "") as Preferences;

  it.each([
    ["the one saved without a name", { persona: calm.persona }],
    ["a named one from an older version", { activePresetName: "Calm", personaPresets: [calm] }],
  ])("is applied once on every connection: %s", async (_name, preferences) => {
    const session = new FakeSession(localState());
    session.updatePersona.mockResolvedValue(calm.persona);
    renderApp({ session, storage: storageWith(preferences) });
    await ready();
    await waitFor(() => expect(session.updatePersona).toHaveBeenCalledWith(calm.persona));
    expect(session.updatePersona).toHaveBeenCalledTimes(1);
  });

  it("applies nothing when nothing was chosen", async () => {
    const session = new FakeSession(localState());
    renderApp({ session, storage: storageWith({ personaPresets: [calm] }) });
    await ready();
    expect(session.updatePersona).not.toHaveBeenCalled();
  });

  it("says when it could not be applied, keeps the choice for next time, and leaves the chat usable", async () => {
    const session = new FakeSession(localState());
    session.updatePersona.mockRejectedValueOnce(new Error("boom"));
    const storage = storageWith({ activePresetName: "Calm", persona: calm.persona, personaPresets: [calm] });
    renderApp({ session, storage });
    await ready();
    expect(await screen.findByText("Your chosen personality could not be set. Open Personality to set it again.")).toBeTruthy();
    expect(stored(storage)).toMatchObject({ activePresetName: null, persona: calm.persona, personaPresets: [calm] });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not undo a newer choice when an older one fails late", async () => {
    const session = new FakeSession(localState());
    const replay = deferred<PersonaState>();
    session.getPersona.mockResolvedValue(personaState());
    session.updatePersona.mockReturnValueOnce(replay.promise).mockResolvedValueOnce(focused.persona);
    const storage = storageWith({ activePresetName: "Calm", personaPresets: [calm, focused] });
    renderApp({ session, storage });
    await ready();
    fireEvent.click(button("Personality"));
    fireEvent.click(await screen.findByRole("button", { name: "Use Focused" }));
    await screen.findByText("In use");
    await act(async () => replay.reject(new Error("late")));
    expect(stored(storage).activePresetName).toBe("Focused");
    expect(screen.queryByText(/could not be set/)).toBeNull();
  });

  it("starts a fresh chat after a change, because the runtime has forgotten the old one", async () => {
    const historyStore = new FakeHistoryStore();
    const session = new FakeSession(localState());
    session.getPersona.mockResolvedValue(personaState());
    session.updatePersona.mockImplementation(async (persona) => persona);
    renderApp({ historyStore, session });
    await ready();
    const first = conversationTurn(1n, "Before", "Old answer");
    act(() => session.emit(localState({ turns: [first] })));
    await waitFor(() => expect(historyStore.saved).toHaveLength(1));
    fireEvent.click(button("Personality"));
    await screen.findByLabelText("Warmth");
    set("Warmth", 5);
    fireEvent.click(button("Save"));
    await screen.findByText("Saved. A new chat has started.");
    fireEvent.click(button("New chat"));
    expect(screen.queryByText("Old answer")).toBeNull();
    expect(session.close).not.toHaveBeenCalled();

    act(() => session.emit(localState({ turns: [first, conversationTurn(2n, "After", "New answer")] })));
    await waitFor(() => expect(historyStore.saved.at(-1)!.turns.map((turn) => turn.transcript)).toEqual(["After"]));
    expect(historyStore.saved.at(-1)!.id).not.toBe(historyStore.saved[0]!.id);
  });
});
