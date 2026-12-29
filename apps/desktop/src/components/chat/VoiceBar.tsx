import type { Ref } from "react";

import { Pearl, type PearlState } from "../Pearl.js";

export interface VoiceBarProps {
  label: string;
  openRef?: Ref<HTMLButtonElement>;
  problem?: string;
  retry?: () => void;
  state: PearlState;
  stopping: boolean;
  /** Set once voice has stopped for good: there is nothing left to open or end. */
  onDismiss?: () => void;
  onEnd(): void;
  onOpen(): void;
}

/** Voice is on while the person looks at something else, so this is always in sight. */
export function VoiceBar({ label, openRef, problem, retry, state, stopping, onDismiss, onEnd, onOpen }: VoiceBarProps) {
  return (
    <section aria-label="Voice" className="voice-bar floating">
      <Pearl moving size={30} state={state} />
      <div className="voice-bar-text">
        {onDismiss ? null : <p aria-live="polite">{label}</p>}
        {problem ? <p className="problem" role="alert">{problem}</p> : null}
      </div>
      {retry ? <button className="button" onClick={retry} type="button">Try again</button> : null}
      {onDismiss ? (
        <button className="button" onClick={onDismiss} type="button">Dismiss</button>
      ) : (
        <>
          <button className="button" onClick={onOpen} ref={openRef} type="button">Back to voice</button>
          <button className="button button-danger" disabled={stopping} onClick={onEnd} type="button">End</button>
        </>
      )}
    </section>
  );
}
