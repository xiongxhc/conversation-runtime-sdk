import type { RememberedLine } from "./use-remembered.js";

export interface MemoryLinesProps {
  /** Off while a reply or voice is running: the runtime answers memory requests only in between. */
  canAnswer: boolean;
  lines: readonly RememberedLine[];
  onForget(id: bigint): void;
  onKeep(id: bigint): void;
}

/** What was just remembered, said quietly where it was said. */
export function MemoryLines({ canAnswer, lines, onForget, onKeep }: MemoryLinesProps) {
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
                    onClick={() => onKeep(line.id)}
                    type="button"
                  >
                    Keep
                  </button>
                ) : null}
                <button
                  className="button button-quiet"
                  disabled={!canAnswer || line.status === "working"}
                  onClick={() => onForget(line.id)}
                  type="button"
                >
                  {line.question ? "Don't keep" : "Forget"}
                </button>
              </span>
              {line.status === "failed" ? (
                <p className="problem" role="alert">That did not work. Try again.</p>
              ) : null}
            </>
          )}
        </li>
      ))}
    </ul>
  );
}
