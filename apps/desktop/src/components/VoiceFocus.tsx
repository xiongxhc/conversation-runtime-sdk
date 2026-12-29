import { useEffect, useLayoutEffect, useRef } from "react";

import { focusScenes, resolveScene } from "../focus-scenes/registry.js";
import type { VoiceVisualState } from "../focus-scenes/types.js";
import type { Preferences } from "../preferences/preferences.js";
import type { VoiceSessionState } from "../runtime/conversation-session.js";
import { Icon, type IconName } from "./Icon.js";
import { Pearl, type PearlState } from "./Pearl.js";

export interface VoiceFocusProps {
  /** What the person is saying or has just said. */
  heard: string;
  /** What the companion is saying. */
  reply: string;
  preferences: Preferences;
  /** What went wrong, in words. */
  problem?: string;
  /** Does again what failed. */
  retry?: () => void;
  reducedMotion: boolean;
  toast?: string;
  voice: VoiceSessionState;
  onBack(): void;
  onEnd(): void;
  onMute(muted: boolean): void;
  onPreferencesChange(preferences: Preferences): void;
}

export function VoiceFocus({
  heard,
  preferences,
  problem,
  reducedMotion,
  reply,
  retry,
  toast,
  voice,
  onBack,
  onEnd,
  onMute,
  onPreferencesChange,
}: VoiceFocusProps) {
  const backButton = useRef<HTMLButtonElement>(null);
  const captions = useRef<HTMLDivElement>(null);
  const onBackRef = useRef(onBack);
  const scene = resolveScene(preferences.focusScene);
  const captionsShown = captionsVisible(preferences);
  const muted = voice.capture === "paused";
  const running = voice.session === "active";

  // Before the next key press can arrive, so it never meets the previous state.
  useLayoutEffect(() => {
    onBackRef.current = onBack;
  }, [onBack]);
  useEffect(() => {
    backButton.current?.focus();
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") onBackRef.current();
    };
    document.addEventListener("keydown", escape);
    return () => document.removeEventListener("keydown", escape);
  }, []);
  // A long answer is read from its end, where the voice is heading.
  useLayoutEffect(() => {
    const element = captions.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [captionsShown, heard, reply]);

  return (
    <section aria-label="Voice" aria-modal="true" className="voice" data-scene={scene.id} data-state={voice.visual} role="dialog">
      <div aria-hidden="true" className="voice-scene">
        <scene.Renderer
          intensity={preferences.focusIntensity}
          reducedMotion={reducedMotion}
          state={voice.visual}
        />
      </div>

      <header className="voice-head" data-tauri-drag-region="">
        <button className="button button-quiet" onClick={onBack} ref={backButton} type="button">
          <Icon name="back" />
          Back to chat
        </button>
      </header>

      <div className="voice-room">
        {scene.integratesVoicePresence ? <div className="voice-scene-space" /> : (
          <Pearl moving size="var(--voice-pearl)" state={pearlState(voice)} />
        )}
        <p aria-live="polite" className="voice-state">{voiceStateLabel(voice)}</p>
        {voice.session === "starting" ? (
          <p className="voice-hint voice-hint-late">If macOS asks, let me use the microphone.</p>
        ) : null}
        {problem ? (
          <div className="voice-problem">
            <p role="alert">{problem}</p>
            {retry ? <button className="button" onClick={retry} type="button">Try again</button> : null}
          </div>
        ) : null}
        <div className="voice-captions" data-shown={captionsShown || undefined} ref={captions}>
          {captionsShown && (heard || reply) ? (
            <div aria-label="Captions" role="group">
              {heard ? <p className="voice-heard">{heard}</p> : null}
              {reply ? <p>{reply}</p> : null}
            </div>
          ) : null}
        </div>
      </div>

      <footer className="voice-foot">
        <p className="voice-device">{voice.devices ? voice.devices.inputLabel : null}</p>
        <div className="voice-controls">
          <VoiceControl
            disabled={!running || (voice.capture !== "listening" && !muted)}
            icon={muted ? "micOff" : "mic"}
            label={muted ? "Unmute" : "Mute"}
            onPress={() => onMute(!muted)}
          />
          <VoiceControl
            icon="captions"
            label="Captions"
            onPress={() => onPreferencesChange({
              ...preferences,
              rememberTranscriptVisibility: true,
              transcriptVisible: !captionsShown,
            })}
            pressed={captionsShown}
          />
          <VoiceControl
            danger
            disabled={voice.session === "stopping"}
            icon="end"
            label={voice.session === "stopping" ? "Ending…" : "End"}
            onPress={onEnd}
          />
        </div>
        <label className="voice-background">
          <span>Background</span>
          <select
            onChange={(event) => onPreferencesChange({
              ...preferences,
              focusScene: event.target.value as Preferences["focusScene"],
            })}
            value={preferences.focusScene}
          >
            {focusScenes.map((choice) => (
              <option key={choice.id} value={choice.id}>{choice.label}</option>
            ))}
          </select>
        </label>
      </footer>
      {toast ? <p className="voice-toast floating" role="status">{toast}</p> : null}
    </section>
  );
}

function VoiceControl({
  danger = false,
  disabled = false,
  icon,
  label,
  onPress,
  pressed,
}: {
  danger?: boolean;
  disabled?: boolean;
  icon: IconName;
  label: string;
  onPress(): void;
  pressed?: boolean;
}) {
  return (
    <button
      aria-pressed={pressed}
      className="voice-control"
      data-danger={danger || undefined}
      disabled={disabled}
      onClick={onPress}
      type="button"
    >
      <span className="voice-control-face"><Icon name={icon} /></span>
      {label}
    </button>
  );
}

/** Until the person has chosen, captions show: they are how you see that you were heard. */
export function captionsVisible(preferences: Preferences): boolean {
  return !preferences.rememberTranscriptVisibility || preferences.transcriptVisible;
}

export function voiceStateLabel(voice: VoiceSessionState): string {
  if (voice.session === "stopping") return "Ending";
  if (voice.session === "error" && voice.sessionId === undefined) return "Voice is off";
  if (voice.session === "idle" || voice.session === "starting") return "Starting";
  if (voice.capture === "paused" || voice.capture === "pausing") return "Paused";
  const labels: Record<VoiceVisualState, string> = {
    error: "Listening",
    idle: "Listening",
    interrupted: "Listening",
    listening: "Listening",
    paused: "Paused",
    requesting_permission: "Starting",
    speaking: "Speaking",
    thinking: "Thinking",
  };
  return labels[voice.visual];
}

export function pearlState(voice: VoiceSessionState): PearlState {
  if (voice.visual === "error") return "error";
  if (voice.session !== "active") return "idle";
  if (voice.capture === "paused" || voice.capture === "pausing") return "paused";
  switch (voice.visual) {
    case "speaking":
    case "thinking":
    case "paused":
      return voice.visual;
    default:
      return "listening";
  }
}
