// @vitest-environment jsdom

import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { captionsVisible, pearlState, voiceStateLabel } from "../src/components/VoiceFocus.js";
import { focusScenes, registerSceneRenderer, resetSceneRenderersForTests } from "../src/focus-scenes/registry.js";
import { defaultPreferences, preferencesStorageKey } from "../src/preferences/preferences.js";
import type { ConversationSessionState, VoiceSessionState } from "../src/runtime/conversation-session.js";
import {
  activeVoice,
  button,
  configuredVoiceState,
  conversationTurn,
  deferred,
  FakeSession,
  isOff,
  localState,
  memoryStorage,
  message,
  ready,
  renderApp,
} from "./support.js";

const drawn: string[] = [];
beforeEach(() => {
  drawn.length = 0;
  registerSceneRenderer("threads", ({ state }) => {
    drawn.push(state);
    return <div data-focus-scene="threads" />;
  });
});
afterEach(() => {
  cleanup();
  resetSceneRenderersForTests();
});

const said = [conversationTurn(1n, "Hello", "Hi")];

function speaking(changes: Partial<VoiceSessionState> = {}, state: Partial<ConversationSessionState> = {}) {
  return configuredVoiceState({ turns: said, voice: { ...activeVoice(), ...changes }, ...state });
}

function room() {
  return screen.getByRole("dialog", { name: "Voice" });
}

function noRoom() {
  expect(screen.queryByRole("dialog", { name: "Voice" })).toBeNull();
}

/** Voice as the session layer reports it: starting at once, then listening. */
function realistic(session: FakeSession, turns = said) {
  session.startVoice.mockImplementation(async () => {
    session.emit(configuredVoiceState({ turns, voice: { ...activeVoice(), session: "starting", capture: "starting", visual: "requesting_permission", sessionId: undefined } }));
    session.emit(configuredVoiceState({ turns, voice: activeVoice() }));
  });
  session.stopVoice.mockImplementation(async () => {
    session.emit(configuredVoiceState({ turns }));
  });
  return session;
}

describe("talking", () => {
  it("turns the microphone on with one press, ends with one press, and gives the focus back", async () => {
    const session = realistic(new FakeSession(configuredVoiceState({ turns: said })));
    renderApp({ session });
    await ready();
    expect(session.startVoice).not.toHaveBeenCalled();
    fireEvent.click(button("Talk"));

    expect(session.startVoice).toHaveBeenCalledOnce();
    expect(within(room()).getByText("Listening").getAttribute("aria-live")).toBe("polite");
    expect(document.activeElement).toBe(button("Back to chat"));
    await act(async () => fireEvent.click(button("End")));

    noRoom();
    expect(session.stopVoice).toHaveBeenCalledOnce();
    expect(document.activeElement).toBe(button("Talk"));
  });

  it("starts from the pearl of an empty chat too", async () => {
    const session = realistic(new FakeSession(configuredVoiceState()), []);
    renderApp({ session });
    await ready();
    expect(screen.queryByRole("button", { name: "Talk" })).toBeNull();
    fireEvent.click(button("Click to talk"));
    expect(session.startVoice).toHaveBeenCalledOnce();
  });

  it("offers no voice where none is set up", async () => {
    renderApp({ session: new FakeSession(localState()) });
    await ready();
    expect(screen.queryByRole("button", { name: /talk/i })).toBeNull();
    expect(screen.getByText("Type a message to start.")).toBeTruthy();
  });

  it("cannot start while a reply is coming, and says why", async () => {
    const session = new FakeSession(configuredVoiceState({ phase: "streaming", turns: said }));
    renderApp({ session });
    await ready();
    expect(isOff("Talk")).toBe(true);
    expect(button("Talk").title).toBe("Wait for the reply to finish, or stop it.");
    fireEvent.click(button("Talk"));
    noRoom();
  });

  it.each(["button", "Escape"])("goes back to the chat with voice still on (%s), always in sight", async (way) => {
    const session = realistic(new FakeSession(configuredVoiceState({ turns: said })));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Talk"));
    if (way === "button") fireEvent.click(button("Back to chat"));
    else fireEvent.keyDown(document, { key: "Escape" });

    noRoom();
    expect(session.stopVoice).not.toHaveBeenCalled();
    const bar = screen.getByRole("region", { name: "Voice" });
    expect(within(bar).getByText("Listening")).toBeTruthy();
    // Not the message field, which would pause the microphone.
    expect(document.activeElement).toBe(within(bar).getByRole("button", { name: "Back to voice" }));
    expect(session.pauseVoiceCapture).not.toHaveBeenCalled();
    fireEvent.click(within(bar).getByRole("button", { name: "Back to voice" }));
    expect(room()).toBeTruthy();
    expect(session.startVoice).toHaveBeenCalledOnce();
  });

  it("mutes and unmutes", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    fireEvent.click(button("Mute"));
    expect(session.pauseVoiceCapture).toHaveBeenCalledOnce();
    act(() => session.emit(speaking({ capture: "paused", visual: "paused" })));
    expect(within(room()).getByText("Muted")).toBeTruthy();
    fireEvent.click(button("Unmute"));
    expect(session.resumeVoiceCapture).toHaveBeenCalledOnce();
  });

  it("closes the room when voice ends by itself, without touching the focus of other updates", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    button("Captions").focus();
    act(() => session.emit(speaking({ visual: "thinking" })));
    expect(document.activeElement).toBe(button("Captions"));
    act(() => session.emit(configuredVoiceState({ turns: said })));
    noRoom();
  });

  it("keeps everything behind the room out of reach", async () => {
    renderApp({ session: new FakeSession(speaking()) });
    await ready();
    const behind = message().closest(".shell")!;
    expect(behind.hasAttribute("inert")).toBe(false);
    fireEvent.click(button("Back to voice"));
    expect(behind.hasAttribute("inert")).toBe(true);
    fireEvent.click(button("Back to chat"));
    expect(behind.hasAttribute("inert")).toBe(false);
  });

  it("gives the focus to the pearl after End in the chat", async () => {
    const session = realistic(new FakeSession(speaking()));
    renderApp({ session });
    await ready();
    button("End").focus();
    await act(async () => fireEvent.click(button("End")));
    expect(document.activeElement).toBe(button("Talk"));
  });

  it("shows at the button whether the microphone is on, and how to interrupt only when that works", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    const tinted = (name: string) => button(name).hasAttribute("data-on");
    expect(tinted("Mute")).toBe(true);
    expect(screen.queryByText("Start talking to interrupt")).toBeNull();
    act(() => session.emit(speaking({ visual: "speaking" })));
    expect(screen.getByText("Start talking to interrupt")).toBeTruthy();
    act(() => session.emit(speaking({ capture: "paused", visual: "speaking" })));
    expect(within(room()).getByText("Speaking")).toBeTruthy();
    expect(tinted("Unmute")).toBe(false);
    expect(screen.queryByText("Start talking to interrupt")).toBeNull();
  });

  it("says that it heard when an answer takes long, for example while the model loads", async () => {
    const asked = [conversationTurn(1n, "Can you hear me?", "", "streaming")];
    const answering = { phase: "streaming", turns: asked, activeTurn: asked[0] } as const;
    const session = new FakeSession(speaking({ visual: "thinking" }, answering));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    expect(screen.getByText("I heard you. This can take a few seconds.").dataset.late).toBe("later");
    // After a mere noise nothing was asked.
    act(() => session.emit(speaking({ visual: "thinking" })));
    expect(screen.queryByText(/^I heard you/)).toBeNull();
    act(() => session.emit(speaking({ visual: "speaking" })));
    expect(screen.queryByText(/^I heard you/)).toBeNull();
  });

  it("leaves the focus where the person put it while voice was still ending", async () => {
    const session = new FakeSession(speaking());
    const stopping = deferred<undefined>();
    session.stopVoice.mockImplementation(() => stopping.promise);
    renderApp({ session });
    await ready();
    fireEvent.click(button("End"));
    act(() => session.emit(speaking({ session: "stopping" })));
    act(() => message().focus());
    await act(async () => {
      session.emit(configuredVoiceState({ turns: said }));
      stopping.resolve(undefined);
    });
    // On the pearl, the next space would turn the microphone on again.
    expect(document.activeElement).toBe(message());
    expect(session.startVoice).not.toHaveBeenCalled();
  });
});

describe("captions and background", () => {
  it("shows both sides live until the person hides them, and remembers that", async () => {
    const storage = memoryStorage();
    const session = new FakeSession(speaking({ partialTranscript: "What is the" }));
    renderApp({ session, storage });
    await ready();
    fireEvent.click(button("Back to voice"));
    expect(within(room()).getByText("What is the")).toBeTruthy();
    const turn = conversationTurn(2n, "What is the tide doing?", "Going out", "streaming");
    act(() => session.emit(speaking({ visual: "speaking" }, { phase: "streaming", turns: [...said, turn], activeTurn: turn })));
    expect(within(room()).getByText("What is the tide doing?")).toBeTruthy();
    expect(within(room()).getByText("Going out")).toBeTruthy();
    // The reply is complete long before its voice is.
    act(() => session.emit(speaking({ visual: "speaking" }, { turns: [...said, { ...turn, state: "completed" }] })));
    expect(within(room()).getByText("Going out")).toBeTruthy();

    expect(button("Captions").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(button("Captions"));
    expect(within(room()).queryByText("Going out")).toBeNull();
    expect(JSON.parse(storage.getItem(preferencesStorageKey) ?? "")).toMatchObject({
      rememberTranscriptVisibility: true,
      transcriptVisible: false,
    });
  });

  it("treats captions never chosen as shown", () => {
    expect(captionsVisible(defaultPreferences)).toBe(true);
    expect(captionsVisible({ ...defaultPreferences, rememberTranscriptVisibility: true, transcriptVisible: false })).toBe(false);
  });

  it("keeps all scenes, saves the choice, and never draws one for a runtime that is gone", async () => {
    const storage = memoryStorage();
    const session = new FakeSession(speaking());
    renderApp({ session, storage });
    await ready();
    fireEvent.click(button("Back to voice"));
    const background = screen.getByLabelText<HTMLSelectElement>("Background");
    expect(background.value).toBe("none");
    expect([...background.options].map((option) => option.text)).toEqual(focusScenes.map((scene) => scene.label));
    fireEvent.change(background, { target: { value: "threads" } });
    expect(JSON.parse(storage.getItem(preferencesStorageKey) ?? "").focusScene).toBe("threads");
    expect(drawn.length).toBeGreaterThan(0);

    drawn.length = 0;
    act(() => session.emit(localState({ phase: "failed", error: new Error("gateway exited") })));
    expect(drawn).toEqual([]);
    noRoom();
    expect(screen.getByRole("alert").textContent).toContain("I stopped working.");
  });

  it("keeps what was said last until the person speaks again, and nothing from before voice", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    expect(within(room()).queryByText("Hi")).toBeNull();
    const turns = [...said, conversationTurn(2n, "What is the tide?", "It is going out.")];
    act(() => session.emit(speaking({ visual: "listening" }, { turns })));
    expect(within(room()).getByText("What is the tide?")).toBeTruthy();
    expect(within(room()).getByText("It is going out.")).toBeTruthy();
    act(() => session.emit(speaking({ partialTranscript: "And tomorrow" }, { turns })));
    expect(within(room()).getByText("And tomorrow")).toBeTruthy();
    expect(within(room()).queryByText("It is going out.")).toBeNull();
  });
});

describe("trouble", () => {
  it("says in the room that voice did not start, and tries again there", async () => {
    const session = new FakeSession(configuredVoiceState({ turns: said }));
    session.startVoice.mockRejectedValueOnce(new Error("denied"));
    renderApp({ session });
    await ready();
    await act(async () => fireEvent.click(button("Talk")));
    expect(within(room()).getByRole("alert").textContent).toContain("Voice could not start.");
    fireEvent.click(button("Try again"));
    expect(session.startVoice).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps listening through a small failure and shows what it last heard", async () => {
    const session = new FakeSession(speaking({
      capture: "listening",
      visual: "error",
      lastHeardTranscript: "background narration",
      error: { code: "adapter_failure", kind: "adapter", stage: "speech_recognizer", message: "recognizer needs attention" },
    }));
    renderApp({ session });
    await ready();
    expect(screen.getByRole("alert").textContent).toBe("Something went wrong, but I'm still listening. Say it again.");
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    fireEvent.click(button("Back to voice"));
    expect(within(room()).getByText("background narration")).toBeTruthy();
    expect(within(room()).queryByRole("button", { name: "Try again" })).toBeNull();
    expect(session.stopVoice).not.toHaveBeenCalled();
  });

  it("starts again after voice stopped for good", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    act(() => session.emit(speaking({
      session: "error", capture: "stopped", visual: "error", sessionId: undefined,
      error: { code: "adapter_failure", kind: "adapter", stage: "audio_capture", message: "microphone disconnected" },
    })));
    expect(within(room()).getByText("Voice is off")).toBeTruthy();
    expect(within(room()).getByRole("alert").textContent).toBe("Voice stopped working. Check the microphone, then try again.");
    fireEvent.click(button("Try again"));
    expect(session.startVoice).toHaveBeenCalledOnce();
    fireEvent.click(button("End"));
    noRoom();
    expect(session.stopVoice).not.toHaveBeenCalled();
    expect(screen.queryByRole("region", { name: "Voice" })).toBeNull();
  });

  it("says in the chat that voice stopped, once for each time, and tries again from there", async () => {
    const lost = {
      session: "error", capture: "stopped", visual: "error", sessionId: undefined,
      error: { code: "adapter_failure", kind: "adapter", stage: "audio_capture", message: "microphone disconnected" },
    } as const;
    const session = realistic(new FakeSession(speaking()));
    renderApp({ session });
    await ready();
    act(() => session.emit(speaking(lost)));
    const bar = screen.getByRole("region", { name: "Voice" });
    expect(within(bar).getByRole("alert").textContent).toBe("Voice stopped working. Check the microphone, then try again.");
    expect(within(bar).queryByRole("button", { name: "End" })).toBeNull();
    fireEvent.click(button("Dismiss"));
    expect(screen.queryByRole("region", { name: "Voice" })).toBeNull();

    act(() => session.emit(speaking()));
    act(() => session.emit(speaking(lost)));
    await act(async () => fireEvent.click(button("Try again")));
    expect(session.startVoice).toHaveBeenCalledOnce();
    expect(room()).toBeTruthy();
  });

  it("keeps a failed End in sight and tries it again", async () => {
    const session = realistic(new FakeSession(speaking()));
    session.stopVoice.mockRejectedValueOnce(new Error("stop failed"));
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    await act(async () => fireEvent.click(button("End")));
    expect(within(room()).getByRole("alert").textContent).toBe("Voice could not stop. Try again.");
    await act(async () => fireEvent.click(button("Try again")));
    expect(session.stopVoice).toHaveBeenCalledTimes(2);
    noRoom();
  });

  it("shows the newest failure when an older one settles late", async () => {
    const session = new FakeSession(speaking());
    const pause = deferred<undefined>();
    session.pauseVoiceCapture.mockReturnValueOnce(pause.promise);
    session.stopVoice.mockRejectedValueOnce(new Error("stop failed"));
    renderApp({ session });
    await ready();
    act(() => message().blur());
    fireEvent.focus(message());
    await act(async () => fireEvent.click(button("End")));
    await act(async () => pause.resolve(undefined));
    expect(screen.getByRole("alert").textContent).toBe("Voice could not stop. Try again.");
  });

  it("does not claim to listen while the microphone is muted", async () => {
    const session = new FakeSession(speaking());
    renderApp({ session });
    await ready();
    fireEvent.click(button("Back to voice"));
    const error = { code: "adapter_failure", kind: "adapter", stage: "speech_recognizer", message: "decoder" } as const;
    act(() => session.emit(speaking({ capture: "paused", visual: "error", error })));
    const said = within(room()).getByRole("alert").textContent!;
    expect(said).not.toContain("still listening");
    expect(said).toContain("muted");
  });
});

describe("typing while voice is on", () => {
  async function chatWithVoice(state = speaking()) {
    const session = new FakeSession(configuredVoiceState({ turns: said }));
    renderApp({ session });
    await ready();
    act(() => message().blur());
    act(() => session.emit(state));
    return session;
  }
  const paused = { capture: "paused", visual: "paused" } as const;

  it("pauses the microphone, sends once it is paused, and goes on after the reply", async () => {
    const session = await chatWithVoice();
    fireEvent.focus(message());
    fireEvent.change(message(), { target: { value: "Typed" } });
    expect(session.pauseVoiceCapture).toHaveBeenCalledOnce();
    act(() => session.emit(speaking({ capture: "pausing" })));
    expect(message().disabled).toBe(false);
    expect(button("Send").disabled).toBe(true);
    expect(screen.getByText("Pausing the microphone…")).toBeTruthy();

    act(() => session.emit(speaking(paused)));
    expect(screen.getByText("The microphone is paused while you type. It goes on after the reply.")).toBeTruthy();
    fireEvent.click(button("Send"));
    expect(session.send).toHaveBeenCalledWith("Typed");
    act(() => session.emit(speaking(paused, { turns: [...said, conversationTurn(2n, "Typed", "Done")] })));
    await waitFor(() => expect(session.resumeVoiceCapture).toHaveBeenCalledOnce());
  });

  it("goes on when the field is left empty, and pauses once a slow start is over", async () => {
    const session = await chatWithVoice(speaking({ capture: "resuming" }));
    fireEvent.focus(message());
    expect(session.pauseVoiceCapture).not.toHaveBeenCalled();
    act(() => session.emit(speaking()));
    await waitFor(() => expect(session.pauseVoiceCapture).toHaveBeenCalledOnce());
    fireEvent.blur(message());
    act(() => session.emit(speaking(paused)));
    await waitFor(() => expect(session.resumeVoiceCapture).toHaveBeenCalledOnce());
  });

  it.each([
    ["another voice session took over", { ...paused, sessionId: 2n }],
    ["voice is already ending", { ...paused, session: "stopping" as const }],
  ])("never turns the microphone on when %s", async (_name, voice) => {
    const session = await chatWithVoice();
    fireEvent.focus(message());
    act(() => session.emit(speaking(paused)));
    fireEvent.change(message(), { target: { value: "Typed" } });
    fireEvent.click(button("Send"));
    act(() => session.emit(speaking(voice, { turns: [...said, conversationTurn(2n, "Typed", "Done")] })));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(session.resumeVoiceCapture).not.toHaveBeenCalled();
  });

  it("offers another try when the microphone does not pause", async () => {
    const session = await chatWithVoice();
    session.pauseVoiceCapture.mockRejectedValueOnce(new Error("pause failed"));
    await act(async () => fireEvent.focus(message()));
    expect(screen.getByRole("alert").textContent).toContain("The microphone could not be paused.");
    fireEvent.click(button("Try again"));
    expect(session.pauseVoiceCapture).toHaveBeenCalledTimes(2);
  });
});

describe("the state in one word", () => {
  const voice = (changes: Partial<VoiceSessionState>): VoiceSessionState => ({ ...activeVoice(), ...changes });
  it.each([
    [voice({ session: "starting", capture: "starting", visual: "requesting_permission" }), "Starting", "idle"],
    [voice({}), "Listening", "listening"],
    [voice({ visual: "interrupted" }), "Listening", "listening"],
    [voice({ visual: "thinking" }), "Thinking", "thinking"],
    [voice({ visual: "speaking" }), "Speaking", "speaking"],
    [voice({ capture: "paused", visual: "paused" }), "Muted", "paused"],
    [voice({ capture: "paused", visual: "speaking" }), "Speaking", "speaking"],
    [voice({ capture: "paused", visual: "listening" }), "Muted", "paused"],
    [voice({ session: "stopping" }), "Ending", "idle"],
    [voice({ session: "error", sessionId: undefined, visual: "error" }), "Voice is off", "error"],
  ])("is right for every state %#", (state, label, pearl) => {
    expect(voiceStateLabel(state)).toBe(label);
    expect(pearlState(state)).toBe(pearl);
  });
});
