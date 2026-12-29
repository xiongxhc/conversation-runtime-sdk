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
            "radial-gradient(circle at 20% 20%, color-mix(in srgb, var(--pearl-sheen) 50%, transparent), transparent 48%), radial-gradient(circle at 80% 70%, color-mix(in srgb, var(--pearl-sheen-cool) 34%, transparent), transparent 52%), var(--dark-porcelain)",
          inset: 0,
          opacity: boundedIntensity,
          pointerEvents: "none",
          position: "absolute",
        } satisfies CSSProperties
      }
    />
  );
}
