import type { CSSProperties } from "react";

import type { FocusSceneProps } from "./types.js";

export function StillGradient({ intensity }: FocusSceneProps) {
  const boundedIntensity = Number.isFinite(intensity)
    ? Math.min(1, Math.max(0, intensity))
    : 0.55;

  return (
    <div
      aria-hidden="true"
      data-focus-scene="still-gradient"
      style={
        {
          background:
            "radial-gradient(circle at 20% 20%, rgba(95, 183, 156, 0.5), transparent 48%), radial-gradient(circle at 80% 70%, rgba(156, 196, 207, 0.34), transparent 52%), #17211e",
          inset: 0,
          opacity: boundedIntensity,
          pointerEvents: "none",
          position: "absolute",
        } satisfies CSSProperties
      }
    />
  );
}
