import { type FormEvent, useEffect, useId, useRef, useState } from "react";

import {
  defaultLocalModelEndpoint,
  RuntimeSetupError,
  type LocalModelLatency,
  type RuntimeSetupClient,
} from "../runtime/runtime-setup.js";
import type { RuntimePaths } from "../runtime/tauri-transport.js";
import { modelName } from "./model-name.js";
import { Pearl } from "./Pearl.js";

export interface SetupViewProps {
  connecting: boolean;
  error?: string;
  /** Empty before the first setup. */
  initialPaths: RuntimePaths;
  onCancelConnect(): void;
  onConnect(paths: RuntimePaths): Promise<void>;
  setupClient: RuntimeSetupClient;
}

type PathErrors = Partial<Record<keyof RuntimePaths, string>>;
type Step = "idle" | "looking" | "checking" | "preparing";
type Origin = "saved" | "model" | "paths";
type LatencyOutcome = { kind: "report"; report: LocalModelLatency } | { kind: "cancelled" };

export function SetupView({
  connecting,
  error,
  initialPaths,
  onCancelConnect,
  onConnect,
  setupClient,
}: SetupViewProps) {
  const [gatewayPath, setGatewayPath] = useState(initialPaths.gatewayPath);
  const [configPath, setConfigPath] = useState(initialPaths.configPath);
  const [pathErrors, setPathErrors] = useState<PathErrors>({});
  const [endpoint, setEndpoint] = useState(defaultLocalModelEndpoint);
  const [models, setModels] = useState<string[]>();
  const [model, setModel] = useState<string>();
  const [memory, setMemory] = useState(true);
  const [step, setStep] = useState<Step>("looking");
  const [latency, setLatency] = useState<LatencyOutcome>();
  const [problem, setProblem] = useState<string>();
  /** Not a fault: a part that has to be there first, and most people do not have it yet. */
  const [needsOllama, setNeedsOllama] = useState(false);
  const [origin, setOrigin] = useState<Origin>("model");
  const latestLook = useRef(0);
  const memoryHintId = useId();

  const busy = step !== "idle" || connecting;
  const saved = initialPaths.gatewayPath !== "" && initialPaths.configPath !== "";

  const look = async () => {
    const run = ++latestLook.current;
    setStep("looking");
    setProblem(undefined);
    setNeedsOllama(false);
    setLatency(undefined);
    try {
      const found = await setupClient.discoverModels(endpoint);
      if (run !== latestLook.current) return;
      setModels(found);
      setModel(found[0]);
      if (found.length === 0) setProblem("Ollama is running, but it has no models yet. Add one there, then look again.");
    } catch (caught) {
      if (run !== latestLook.current) return;
      setModels(undefined);
      if (isOllamaMissing(caught)) setNeedsOllama(true);
      else setProblem(setupGuidance(caught));
    }
    setStep("idle");
  };
  useEffect(() => {
    void look();
    return () => {
      latestLook.current += 1;
    };
  }, []);

  const checkLatency = async () => {
    if (!model) return;
    setStep("checking");
    setProblem(undefined);
    setLatency(undefined);
    try {
      setLatency({ kind: "report", report: await setupClient.checkLatency(endpoint, model) });
    } catch (caught) {
      if (caught instanceof RuntimeSetupError && caught.category === "benchmark_cancelled") {
        setLatency({ kind: "cancelled" });
      } else {
        setProblem(setupGuidance(caught));
      }
    } finally {
      setStep("idle");
    }
  };

  const start = async () => {
    if (!model) return;
    setStep("preparing");
    setProblem(undefined);
    setOrigin("model");
    try {
      const paths = await setupClient.prepareConnection(endpoint, model, { memory });
      setStep("idle");
      await onConnect(paths);
    } catch (caught) {
      setProblem(setupGuidance(caught));
      setStep("idle");
    }
  };

  const submitPaths = (event: FormEvent) => {
    event.preventDefault();
    const nextErrors: PathErrors = {};
    if (!gatewayPath.startsWith("/")) nextErrors.gatewayPath = "Enter the full path, beginning with /.";
    if (!configPath.startsWith("/")) nextErrors.configPath = "Enter the full path, beginning with /.";
    setPathErrors(nextErrors);
    if (Object.keys(nextErrors).length === 0) {
      setOrigin("paths");
      void onConnect({ gatewayPath, configPath });
    }
  };

  const connectionProblem = error && !connecting ? <p className="problem" role="alert">{error}</p> : null;
  const cancel = connecting ? (
    <button className="button button-quiet" onClick={onCancelConnect} type="button">Cancel</button>
  ) : null;

  return (
    <main className="welcome">
      <div className="welcome-drag" data-tauri-drag-region="" />
      <section aria-labelledby="setup-title" className="welcome-column">
        <Pearl moving={step === "looking" || connecting} size={104} state="idle" />
        <h1 id="setup-title">Let&apos;s get started</h1>
        <p className="quiet">Everything runs on this Mac. Nothing you say leaves it.</p>

        {saved ? (
          <div className="welcome-saved">
            <button
              className="button button-main"
              disabled={busy && step !== "looking"}
              onClick={() => {
                setOrigin("saved");
                void onConnect(initialPaths);
              }}
              type="button"
            >
              {connecting && origin === "saved" ? "Starting…" : "Keep my current setup"}
            </button>
            {origin === "saved" ? cancel : null}
            {origin === "saved" ? connectionProblem : null}
          </div>
        ) : null}

        <div className="welcome-models">
          {step === "looking" ? <p className="quiet" role="status">Looking for models on this Mac</p> : null}
          {models && models.length > 0 ? (
            <fieldset disabled={busy}>
              <legend>{saved ? "Or choose a model" : "Choose a model"}</legend>
              {models.map((id) => (
                <label className="model" key={id}>
                  <input
                    checked={model === id}
                    name="setup-model"
                    onChange={() => {
                      setModel(id);
                      setLatency(undefined);
                    }}
                    type="radio"
                    value={id}
                  />
                  <span className="model-name">{modelName(id)}</span>
                  <span className="model-id">{id}</span>
                </label>
              ))}
            </fieldset>
          ) : null}
          {problem ? <p className="problem" role="alert">{problem}</p> : null}
          {needsOllama ? (
            <p className="welcome-need" role="status">
              I need Ollama, the app that runs the model on this Mac. Get it from{" "}
              <span className="address">ollama.com</span> or open it, then look again.
            </p>
          ) : null}
          {step !== "looking" && !(models && models.length > 0) ? (
            <button className="button button-main" disabled={busy} onClick={() => void look()} type="button">
              Look again
            </button>
          ) : null}
        </div>

        {models && models.length > 0 ? (
          <>
            <div className="switch-row">
              <div>
                <span id={`${memoryHintId}-label`}>Remember things between chats</span>
                <p className="quiet" id={memoryHintId}>
                  Saved only on this Mac. You can see and delete everything.
                </p>
              </div>
              <button
                aria-checked={memory}
                aria-describedby={memoryHintId}
                aria-labelledby={`${memoryHintId}-label`}
                className="switch"
                disabled={busy}
                onClick={() => setMemory((current) => !current)}
                role="switch"
                type="button"
              />
            </div>
            <div className="welcome-actions">
              <button
                aria-describedby={saved ? `${memoryHintId}-replaces` : undefined}
                className={saved ? "button" : "button button-main"}
                disabled={busy}
                onClick={() => void start()}
                type="button"
              >
                {step === "preparing" || (connecting && origin === "model")
                  ? "Starting…"
                  : saved ? "Use this model instead" : "Start"}
              </button>
              {origin === "model" ? cancel : null}
              {saved ? (
                <p className="quiet" id={`${memoryHintId}-replaces`}>This replaces your current setup.</p>
              ) : null}
            </div>
            {origin === "model" ? connectionProblem : null}
          </>
        ) : null}

        <details className="more" open={origin === "paths" || undefined}>
          <summary>More options</summary>
          <form
            className="more-part"
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              void look();
            }}
          >
            <label htmlFor="setup-endpoint">Model address</label>
            <div className="more-line">
              <input
                autoComplete="off"
                className="field"
                id="setup-endpoint"
                onChange={(event) => {
                  latestLook.current += 1;
                  setEndpoint(event.target.value);
                  setModels(undefined);
                  setModel(undefined);
                  setLatency(undefined);
                  setProblem(undefined);
                  setNeedsOllama(false);
                  setStep("idle");
                }}
                spellCheck={false}
                value={endpoint}
              />
              <button className="button" disabled={busy} type="submit">Look here</button>
            </div>
          </form>

          {model ? (
            <div className="more-part">
              <p>Response time</p>
              <div className="more-line">
                {step === "checking" ? (
                  <button className="button" onClick={() => void setupClient.cancelLatencyCheck()} type="button">
                    Cancel check
                  </button>
                ) : (
                  <button className="button" disabled={busy} onClick={() => void checkLatency()} type="button">
                    Check response time
                  </button>
                )}
              </div>
              <div className="quiet" role="status">
                {step === "checking" ? <p>Checking…</p> : null}
                {latency?.kind === "report" ? (
                  <p>
                    First words after {formatDuration(latency.report.firstDeltaMs)}, full reply after{" "}
                    {formatDuration(latency.report.totalMs)}. This is one short test of speed, not of quality.
                  </p>
                ) : null}
                {latency?.kind === "cancelled" ? <p>Check cancelled.</p> : null}
              </div>
            </div>
          ) : null}

          <form aria-label="Use my own configuration" className="more-part" noValidate onSubmit={submitPaths}>
            <p>Use my own configuration</p>
            <p className="quiet">For a setup you manage yourself.</p>
            <PathField
              error={pathErrors.gatewayPath}
              id="gateway-path"
              label="Runtime program"
              onChange={(value) => {
                setGatewayPath(value);
                if (value.startsWith("/")) setPathErrors((current) => ({ ...current, gatewayPath: undefined }));
              }}
              value={gatewayPath}
            />
            <PathField
              error={pathErrors.configPath}
              id="config-path"
              label="Configuration file"
              onChange={(value) => {
                setConfigPath(value);
                if (value.startsWith("/")) setPathErrors((current) => ({ ...current, configPath: undefined }));
              }}
              value={configPath}
            />
            {origin === "paths" ? connectionProblem : null}
            <div className="more-line">
              <button
                className="button"
                disabled={connecting || (step !== "idle" && step !== "looking")}
                type="submit"
              >
                {connecting && origin === "paths" ? "Starting…" : "Start with this configuration"}
              </button>
              {origin === "paths" ? cancel : null}
            </div>
          </form>
        </details>
      </section>
    </main>
  );
}

function PathField({ error, id, label, onChange, value }: {
  error?: string;
  id: string;
  label: string;
  onChange(value: string): void;
  value: string;
}) {
  return (
    <>
      <label htmlFor={id}>{label}</label>
      <input
        aria-describedby={error ? `${id}-error` : undefined}
        aria-invalid={error ? true : undefined}
        autoComplete="off"
        className="field"
        id={id}
        onChange={(event) => onChange(event.target.value)}
        spellCheck={false}
        value={value}
      />
      {error ? <p className="problem" id={`${id}-error`}>{error}</p> : null}
    </>
  );
}

function formatDuration(milliseconds: number): string {
  if (milliseconds < 1_000) return `${milliseconds} ms`;
  return `${(milliseconds / 1_000).toFixed(1)} s`;
}

function isOllamaMissing(error: unknown): boolean {
  return error instanceof RuntimeSetupError && [
    "provider_unavailable",
    "provider_spawn_failed",
    "provider_exited_before_ready",
    "provider_startup_cancelled",
    "model_discovery_failed",
  ].includes(error.category);
}

function setupGuidance(error: unknown): string {
  if (isOllamaMissing(error)) return "I can't reach Ollama any more. Open it, then try again.";
  const category = error instanceof RuntimeSetupError ? error.category : "unknown";
  switch (category) {
    case "invalid_endpoint":
      return "The model address must be on this Mac, such as http://127.0.0.1:11434.";
    case "provider_startup_timeout":
      return "Ollama is taking too long to start. Give it a moment, then look again.";
    case "benchmark_failed":
      return "The check did not finish. Make sure Ollama is still running, then try again.";
    case "configuration_failed":
      return "The setup could not be saved on this Mac. Check that the disk is not full, then try again.";
    case "bundled_runtime_missing":
      return "A part of this app is missing. Install the app again, or use your own configuration under More options.";
    default:
      return "Setup did not finish. Try again, or use your own configuration under More options.";
  }
}
