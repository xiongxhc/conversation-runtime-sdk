const paths = {
  plus: "M12 5v14M5 12h14",
  send: "M12 19V5M6 11l6-6 6 6",
  back: "M15 5l-7 7 7 7",
  more: "M6 12h.01M12 12h.01M18 12h.01",
  menu: "M5 8h14M5 16h14",
  trash: "M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12",
  lock: "M7 11V8a5 5 0 0 1 10 0v3M6 11h12v9H6z",
  warning: "M12 4l9 16H3zM12 10v4M12 17h.01",
  memory: "M7 4h10v16l-5-4-5 4z",
  personality: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM9 10h.01M15 10h.01M8.5 14.5c2 2 5 2 7 0",
  appearance: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 3v18M12 8h6.5M12 12h9M12 16h6.5",
  continued: "M6 5v6a3 3 0 0 0 3 3h9M14 10l4 4-4 4",
  mic: "M12 15a3 3 0 0 0 3-3V7a3 3 0 0 0-6 0v5a3 3 0 0 0 3 3zM6 12a6 6 0 0 0 12 0M12 18v3",
  micOff: "M9 9v3a3 3 0 0 0 4.6 2.5M15 11V7a3 3 0 0 0-5.7-1.3M6 12a6 6 0 0 0 9.5 4.9M18 12a6 6 0 0 1-.6 2.6M12 18v3M4 4l16 16",
  captions: "M4 6h16v12H4zM8 13h3M14 13h2M8 10h2M13 10h3",
  end: "M7 7l10 10M17 7L7 17",
} as const;

export type IconName = keyof typeof paths | "stop";

export function Icon({ name }: { name: IconName }) {
  return (
    <svg aria-hidden="true" className="icon" data-icon={name} focusable="false" viewBox="0 0 24 24">
      {name === "stop" ? (
        <rect fill="currentColor" height="10" rx="2" stroke="none" width="10" x="7" y="7" />
      ) : (
        <path d={paths[name]} />
      )}
    </svg>
  );
}
