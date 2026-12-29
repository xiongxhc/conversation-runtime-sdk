import { useEffect, useRef, useState } from "react";

import type { PersonaState } from "conversation-runtime/browser";

import type { DesktopSession } from "../App.js";
import type { Preferences } from "../preferences/preferences.js";
import { focusLater } from "./focus.js";

export interface PersonalityPaneProps {
  session: DesktopSession;
  preferences: Preferences;
  /** `fresh` when the runtime started a new chat because the personality really changed. */
  onPersonaApplied(applied: { fresh: boolean }): void;
  onPreferencesChange(preferences: Preferences): void;
}

const modes: { value: PersonaState["mode"]; label: string; about: string }[] = [
  { value: "companionship", label: "Companion", about: "Warm and chatty, keeps you company" },
  { value: "direct_answer", label: "Straight answers", about: "Short, direct, to the point" },
  { value: "brainstorming", label: "Brainstorm", about: "Builds on your ideas and adds its own" },
  { value: "reflective", label: "Listener", about: "Reflects back and gives you room" },
];

type Level = Exclude<keyof PersonaState, "mode">;

const levels: { key: Level; label: string; low: string; high: string }[] = [
  { key: "warmth", label: "Warmth", low: "Cool", high: "Warm" },
  { key: "humor", label: "Humor", low: "Serious", high: "Playful" },
  { key: "teasing", label: "Teasing", low: "Never teases", high: "Teases often" },
  { key: "initiative", label: "Initiative", low: "Follows", high: "Leads" },
  { key: "directness", label: "Directness", low: "Gentle", high: "Blunt" },
  { key: "intimacy", label: "Closeness", low: "Reserved", high: "Close" },
  { key: "verbosity", label: "Length", low: "Brief", high: "Talkative" },
  { key: "followUpFrequency", label: "Questions", low: "Rarely asks", high: "Often asks" },
];

const noticeMs = 6_000;

export function PersonalityPane({
  session,
  preferences,
  onPersonaApplied,
  onPreferencesChange,
}: PersonalityPaneProps) {
  const [saved, setSaved] = useState<PersonaState>();
  const [draft, setDraft] = useState<PersonaState>();
  const [loadFailed, setLoadFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string>();
  const [problem, setProblem] = useState<string>();
  const [presetName, setPresetName] = useState("");
  const [presetProblem, setPresetProblem] = useState<string>();
  const run = useRef(0);
  const presetsHeading = useRef<HTMLHeadingElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  // A change that takes a while must land on the preferences of that moment, not on the ones it
  // started from: another preset may have been saved or deleted meanwhile.
  const preferencesRef = useRef(preferences);
  preferencesRef.current = preferences;

  const load = async () => {
    const current = ++run.current;
    setLoadFailed(false);
    try {
      const persona = await session.getPersona();
      if (current !== run.current) return;
      setSaved(persona);
      setDraft(persona);
    } catch {
      if (current === run.current) setLoadFailed(true);
    }
  };
  useEffect(() => {
    void load();
    return () => {
      run.current += 1;
    };
  }, [session]);
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(undefined), noticeMs);
    return () => clearTimeout(timer);
  }, [notice]);

  const change = (changes: Partial<PersonaState>) => {
    setNotice(undefined);
    setDraft((current) => current ? { ...current, ...changes } : current);
  };

  const apply = async (persona: PersonaState, presetName?: string) => {
    setBusy(true);
    setNotice(undefined);
    setProblem(undefined);
    try {
      const applied = await session.updatePersona(persona);
      const fresh = saved === undefined || !samePersona(saved, applied);
      setSaved(applied);
      setDraft(applied);
      setNotice(fresh ? "Saved. A new chat has started." : "Saved.");
      // Save goes away with the change it was for.
      if (!presetName) focusLater(() => title.current);
      onPersonaApplied({ fresh });
      const current = preferencesRef.current;
      const active = presetName ?? current.personaPresets.find(
        (preset) => preset.name === current.activePresetName && samePersona(preset.persona, applied),
      )?.name ?? null;
      onPreferencesChange({ ...current, activePresetName: active, persona: applied });
    } catch {
      setProblem("The personality could not be changed. Try again.");
    } finally {
      setBusy(false);
    }
  };

  const savePreset = () => {
    if (!draft) return;
    const name = presetName.trim();
    if (name.length < 1 || name.length > 64) {
      setPresetProblem("Give it a name of up to 64 characters.");
      return;
    }
    setPresetProblem(undefined);
    const current = preferencesRef.current;
    onPreferencesChange({
      ...current,
      personaPresets: [
        ...current.personaPresets.filter((preset) => preset.name !== name),
        { name, persona: draft },
      ],
    });
    setPresetName("");
  };

  const deletePreset = (name: string) => {
    const current = preferencesRef.current;
    onPreferencesChange({
      ...current,
      personaPresets: current.personaPresets.filter((preset) => preset.name !== name),
      activePresetName: current.activePresetName === name ? null : current.activePresetName,
    });
    presetsHeading.current?.focus();
  };

  const changed = saved !== undefined && draft !== undefined && !samePersona(saved, draft);
  return (
    <>
      <section aria-busy={!draft && !loadFailed} aria-labelledby="personality-title" className="page">
        <div className="page-column">
          <h1 id="personality-title" ref={title} tabIndex={-1}>Personality</h1>
          <p className="quiet">How I talk with you.</p>
          {loadFailed ? (
            <div className="ask" role="alert">
              <p className="problem">The personality could not be read.</p>
              <button className="button" onClick={() => void load()} type="button">Try again</button>
            </div>
          ) : null}
          {draft ? (
            <>
              <fieldset className="modes">
                <legend className="visually-hidden">Style</legend>
                {modes.map((mode) => (
                  <label className="mode" key={mode.value}>
                    <input
                      checked={draft.mode === mode.value}
                      name="persona-mode"
                      onChange={() => change({ mode: mode.value })}
                      type="radio"
                      value={mode.value}
                    />
                    <span className="mode-name">{mode.label}</span>
                    <span className="quiet">{mode.about}</span>
                  </label>
                ))}
              </fieldset>

              <details className="more">
                <summary>Fine-tune</summary>
                <div className="tune">
                  {levels.map((level) => (
                    <div className="level" key={level.key}>
                      <span aria-hidden="true" className="level-low">{level.low}</span>
                      <input
                        aria-label={level.label}
                        aria-valuetext={`${draft[level.key]} of 100, from ${level.low.toLowerCase()} to ${level.high.toLowerCase()}`}
                        max={100}
                        min={0}
                        onChange={(event) => change({
                          [level.key]: Math.min(100, Math.max(0, Math.round(Number(event.target.value)))),
                        })}
                        style={{ "--level": `${draft[level.key]}%` } as React.CSSProperties}
                        type="range"
                        value={draft[level.key]}
                      />
                      <span aria-hidden="true" className="level-high">{level.high}</span>
                    </div>
                  ))}
                </div>
              </details>

              <h2 className="tune-title" ref={presetsHeading} tabIndex={-1}>Saved personalities</h2>
              {preferences.personaPresets.length > 0 ? (
                <ul className="presets">
                  {preferences.personaPresets.map((preset) => (
                    <li key={preset.name}>
                      <span className="preset-name">{preset.name}</span>
                      {preferences.activePresetName === preset.name ? <span className="quiet">In use</span> : null}
                      <button
                        aria-label={`Use ${preset.name}`}
                        className="button"
                        disabled={busy}
                        onClick={() => void apply(preset.persona, preset.name)}
                        type="button"
                      >
                        Use
                      </button>
                      <button
                        aria-label={`Delete ${preset.name}`}
                        className="button button-quiet"
                        onClick={() => deletePreset(preset.name)}
                        type="button"
                      >
                        Delete
                      </button>
                    </li>
                  ))}
                </ul>
              ) : null}
              <form
                className="more-line"
                noValidate
                onSubmit={(event) => {
                  event.preventDefault();
                  savePreset();
                }}
              >
                <input
                  aria-label="Name"
                  className="field"
                  onChange={(event) => setPresetName(event.target.value)}
                  placeholder="Name this personality"
                  type="text"
                  value={presetName}
                />
                <button className="button" type="submit">Save as</button>
              </form>
              {presetProblem ? <p className="problem" role="alert">{presetProblem}</p> : null}
            </>
          ) : null}
        </div>
      </section>
      {/* Outside what scrolls, so a change and the way to keep it are always in sight together. */}
      <div className="chat-foot save-foot">
        {problem ? <p className="problem" role="alert">{problem}</p> : null}
        <div className="save-line">
          {draft && (changed || busy) ? (
            <button className="button button-main" disabled={busy} onClick={() => void apply(draft)} type="button">
              {busy ? "Saving…" : "Save"}
            </button>
          ) : null}
          <p className="quiet" role="status">
            {notice ?? (changed ? "This starts a new chat. Your memories stay." : null)}
          </p>
        </div>
      </div>
    </>
  );
}

function samePersona(left: PersonaState, right: PersonaState): boolean {
  return left.mode === right.mode && levels.every(({ key }) => left[key] === right[key]);
}
