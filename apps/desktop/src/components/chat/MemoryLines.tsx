import type { RefObject } from "react";

import { focusLater } from "../focus.js";
import type { RememberedLine } from "./use-remembered.js";

export interface MemoryLinesProps {
  /** Off while a reply or voice is running: the runtime answers memory requests only in between. */
  canAnswer: boolean;
  lines: readonly RememberedLine[];
  /** Where the focus goes once there is nothing left to answer. */
  next: RefObject<HTMLElement | null>;
  onForget(id: bigint): Promise<void>;
  onKeep(id: bigint): Promise<void>;
}

/** What was just remembered, said quietly where it was said. */
export function MemoryLines({ canAnswer, lines, next, onForget, onKeep }: MemoryLinesProps) {
  const answer = async (button: HTMLElement, give: () => Promise<void>) => {
    const row = button.closest("li")!;
    await give();
    // The pressed button is gone: on to the next one, unless the person already went elsewhere.
    focusLater(() => {
      const active = document.activeElement as HTMLElement | null;
      if (active && active !== document.body && !row.contains(active)) return active;
      for (let item: Element | null = row; item; item = item.nextElementSibling) {
        const open = item.querySelector<HTMLButtonElement>("button:not(:disabled)");
        if (open) return open;
      }
      return next.current;
    });
  };
  return (
    <ul className="memory-lines">
      {lines.map((line) => (
        <li key={line.id.toString()}>
          {line.status === "gone" ? (
            <p>{line.question ? "Not kept." : "Forgotten."}</p>
          ) : (
            <>
              <p>
                {line.question ? "Should I remember this?" : "Remembered:"}{" "}
                <span className="memory-line-text">{line.text}</span>
              </p>
              <span className="ask">
                {line.question ? (
                  <button
                    className="button"
                    disabled={!canAnswer || line.status === "working"}
                    onClick={(event) => void answer(event.currentTarget, () => onKeep(line.id))}
                    type="button"
                  >
                    Keep
                  </button>
                ) : null}
                <button
                  className="button button-quiet"
                  disabled={!canAnswer || line.status === "working"}
                  onClick={(event) => void answer(event.currentTarget, () => onForget(line.id))}
                  type="button"
                >
                  {line.question ? "Don't keep" : "Forget"}
                </button>
              </span>
              {line.status === "failed" || line.status === "changed" ? (
                <p className="problem" role="alert">
                  {line.status === "failed"
                    ? "That did not work. Try again."
                    : "It changed in the meantime. Read it again before you answer."}
                </p>
              ) : null}
            </>
          )}
        </li>
      ))}
    </ul>
  );
}
