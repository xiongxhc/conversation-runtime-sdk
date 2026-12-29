import type { CSSProperties } from "react";

import { crackle, fineCrackle } from "./pearl-crackle.js";

export type PearlState = "idle" | "listening" | "thinking" | "speaking" | "paused" | "error";

export interface PearlProps {
  /** Pixels, or any CSS length. */
  size: number | string;
  state?: PearlState;
  /** Only where it is waiting, listening or speaking. A pearl that is just a button stays still. */
  moving?: boolean;
}

/** The size from which the crackle is wide enough to be seen as lines and not as dirt. */
const crackleFrom = 64;

/** The companion. Decorative: whatever shows it also says the state in words. */
export function Pearl({ moving = false, size, state = "idle" }: PearlProps) {
  const style = { "--pearl": typeof size === "number" ? `${size}px` : size } as CSSProperties;
  return (
    <span
      aria-hidden="true"
      className="pearl"
      data-moving={moving || undefined}
      data-state={state}
      style={style}
    >
      <span className="pearl-ring" />
      <span className="pearl-ring" />
      <span className="pearl-body">
        <span className="pearl-glaze">
          <span className="pearl-pool pearl-pool-deep" />
          <span className="pearl-pool pearl-pool-light" />
          {typeof size === "string" || size >= crackleFrom ? (
            <svg className="pearl-crackle" focusable="false" viewBox="0 0 100 100">
              <path d={fineCrackle} />
              <path d={crackle} />
            </svg>
          ) : null}
        </span>
      </span>
    </span>
  );
}
