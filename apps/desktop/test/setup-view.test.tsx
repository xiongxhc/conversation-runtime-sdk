// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { App } from "../src/App.js";
import { modelName } from "../src/components/model-name.js";
import { RuntimeSetupError, type LocalModelLatency } from "../src/runtime/runtime-setup.js";
import {
  button,
  deferred,
  FakeHistoryStore,
  FakeSession,
  fakeSetupClient,
  localState,
  memoryStorage,
  ready,
  renderApp,
  savedPaths,
} from "./support.js";

afterEach(cleanup);

const address = "http://127.0.0.1:11434";

function firstRun(setupClient = fakeSetupClient(), connect = vi.fn(async () => new FakeSession(localState()))) {
  render(<App connectSession={connect} historyStore={new FakeHistoryStore()} setupClient={setupClient} storage={memoryStorage()} />);
  return { connect, setupClient };
}

describe("the first run", () => {
  it("looks for models by itself, offers them by name, and starts with memory on", async () => {
    const { connect, setupClient } = firstRun();
    expect(screen.getByText("Looking for models on this Mac")).toBeTruthy();
    expect(setupClient.discoverModels).toHaveBeenCalledWith(address);
    expect(await screen.findByRole<HTMLInputElement>("radio", { name: /^First Local/ })).toHaveProperty("checked", true);
    fireEvent.click(screen.getByRole("radio", { name: /second-local/ }));
    expect(screen.getByRole("switch", { name: "Remember things between chats" }).getAttribute("aria-checked")).toBe("true");
    fireEvent.click(button("Start"));

    expect(await screen.findByLabelText("Message")).toBeTruthy();
    expect(setupClient.prepareConnection).toHaveBeenCalledWith(address, "second-local", { memory: true });
    expect(connect).toHaveBeenCalledWith(savedPaths, expect.any(AbortSignal));
  });

  it("remembers nothing when the switch is off", async () => {
    const { setupClient } = firstRun();
    fireEvent.click(await screen.findByRole("switch"));
    expect(screen.getByRole("switch").getAttribute("aria-checked")).toBe("false");
    fireEvent.click(button("Start"));
    await waitFor(() => expect(setupClient.prepareConnection).toHaveBeenCalledWith(address, "first-local", { memory: false }));
  });

  it("says what to do without models, and looks again", async () => {
    const setupClient = fakeSetupClient();
    setupClient.discoverModels.mockResolvedValueOnce([]);
    firstRun(setupClient);
    expect((await screen.findByRole("alert")).textContent).toBe("Ollama is running, but it has no models yet. Add one there, then look again.");
    expect(screen.queryByRole("button", { name: "Start" })).toBeNull();
    fireEvent.click(button("Look again"));
    expect(await screen.findByRole("radio", { name: /First Local/ })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it.each([
    ["invalid_endpoint", "The model address must be on this Mac"],
    ["provider_startup_timeout", "Ollama is taking too long to start."],
    ["unknown", "Setup did not finish."],
  ] as const)("explains %s without private detail", async (category, text) => {
    const setupClient = fakeSetupClient();
    setupClient.discoverModels.mockRejectedValueOnce(new RuntimeSetupError(category));
    firstRun(setupClient);
    expect((await screen.findByRole("alert")).textContent).toContain(text);
  });

  it("does not connect when the setup cannot be saved", async () => {
    const setupClient = fakeSetupClient();
    setupClient.prepareConnection.mockRejectedValueOnce(new RuntimeSetupError("configuration_failed"));
    const { connect } = firstRun(setupClient);
    await screen.findAllByRole("radio");
    await act(async () => fireEvent.click(button("Start")));
    expect(screen.getByRole("alert").textContent).toContain("The setup could not be saved on this Mac.");
    expect(connect).not.toHaveBeenCalled();
  });

  it("forgets the models of another address, also those still on their way", async () => {
    const setupClient = fakeSetupClient();
    const late = deferred<string[]>();
    setupClient.discoverModels.mockReturnValueOnce(late.promise);
    firstRun(setupClient);
    fireEvent.change(screen.getByLabelText("Model address"), { target: { value: "http://127.0.0.1:11435" } });
    await act(async () => late.resolve(["from-the-old-address"]));
    expect(screen.queryByRole("radio")).toBeNull();
    fireEvent.click(button("Look here"));
    expect(await screen.findAllByRole("radio")).toHaveLength(2);
    expect(setupClient.discoverModels).toHaveBeenLastCalledWith("http://127.0.0.1:11435");
  });

  it("keeps the rest behind More options, with a response-time check that can be cancelled", async () => {
    const setupClient = fakeSetupClient();
    const pending = deferred<LocalModelLatency>();
    setupClient.checkLatency.mockReturnValueOnce(pending.promise);
    setupClient.cancelLatencyCheck.mockImplementation(async () => {
      pending.reject(new RuntimeSetupError("benchmark_cancelled"));
      return undefined;
    });
    firstRun(setupClient);
    await screen.findAllByRole("radio");
    expect(screen.getByText("More options").closest("details")?.open).toBe(false);
    fireEvent.click(button("Check response time"));
    expect(button("Start").disabled).toBe(true);
    fireEvent.click(button("Cancel check"));
    expect(await screen.findByText("Check cancelled.")).toBeTruthy();
    fireEvent.click(button("Check response time"));
    expect(await screen.findByText(/First words after 420 ms, full reply after 1\.3 s\./)).toBeTruthy();
    expect(setupClient.checkLatency).toHaveBeenLastCalledWith(address, "first-local");
  });

  it.each(["provider_unavailable", "model_discovery_failed"] as const)("says what it needs and where to get it, not that something is wrong: %s", async (category) => {
    const setupClient = fakeSetupClient();
    setupClient.discoverModels.mockRejectedValueOnce(new RuntimeSetupError(category));
    firstRun(setupClient);
    const address = await screen.findByText("ollama.com");
    expect(address.closest("p")!.textContent).toBe(
      "I need Ollama, the app that runs the model on this Mac. Get it from ollama.com or open it, then look again.",
    );
    expect(screen.queryByRole("alert")).toBeNull();
    fireEvent.click(button("Look again"));
    expect(await screen.findByRole("radio", { name: /First Local/ })).toBeTruthy();
    expect(screen.queryByText("ollama.com")).toBeNull();
  });

  it("keeps the current setup by default when it is only being changed", async () => {
    const setupClient = fakeSetupClient();
    const { connect } = renderApp({ setupClient });
    await ready();
    fireEvent.click(button("Private"));
    fireEvent.click(button("Change setup"));
    const replace = await screen.findByRole("button", { name: "Use this model instead" });
    expect(button("Keep my current setup").className).toContain("button-main");
    expect(replace.className).not.toContain("button-main");
    expect(screen.getByText("This replaces your current setup.")).toBeTruthy();

    fireEvent.click(button("Keep my current setup"));

    await waitFor(() => expect(connect).toHaveBeenCalledTimes(2));
    expect(connect).toHaveBeenLastCalledWith(savedPaths, expect.any(AbortSignal));
    expect(setupClient.prepareConnection).not.toHaveBeenCalled();
  });
});

describe("model names", () => {
  it.each([
    ["qwen4-35b-chat:latest", "Qwen4 35B Chat"],
    ["registry.example/team/llama3.2:3b", "Llama3.2 3B"],
    ["plain", "Plain"],
    [":latest", ":latest"],
  ])("%s", (id, name) => expect(modelName(id)).toBe(name));
});
