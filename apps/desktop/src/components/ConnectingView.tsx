import { useEffect, useState } from "react";

import { Pearl } from "./Pearl.js";

export interface ConnectingViewProps {
  connecting: boolean;
  /** Why the last attempt ended; absent after a disconnect or a cancel. */
  problem?: string;
  onCancel(): void;
  onChangeSetup(): void;
  onStart(): void;
}

/** Long enough that a normal start is over before anyone thinks of stopping it. */
const cancelAfterMs = 3_000;

export function ConnectingView({ connecting, problem, onCancel, onChangeSetup, onStart }: ConnectingViewProps) {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    if (!connecting) return;
    const timer = setTimeout(() => setSlow(true), cancelAfterMs);
    return () => clearTimeout(timer);
  }, [connecting]);

  return (
    <main className="welcome welcome-center">
      <div className="welcome-drag" data-tauri-drag-region="" />
      <Pearl moving={connecting} size="clamp(112px, 24vh, 184px)" state={problem ? "error" : "idle"} />
      {connecting ? (
        <>
          <div role="status"><h1>Waking up</h1></div>
          <div className="welcome-actions">
            {slow ? <button className="button button-quiet" onClick={onCancel} type="button">Cancel</button> : null}
          </div>
        </>
      ) : (
        <>
          <h1>{problem ? "I'm not running" : "I'm off"}</h1>
          {problem ? <p className="problem" role="alert">{problem}</p> : <p className="quiet">Nothing is running.</p>}
          <div className="welcome-actions">
            <button className="button button-main" onClick={onStart} type="button">
              {problem ? "Try again" : "Start"}
            </button>
            <button className="button" onClick={onChangeSetup} type="button">Change setup</button>
          </div>
        </>
      )}
    </main>
  );
}
