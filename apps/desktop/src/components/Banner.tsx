import type { Availability } from "./shell/Sidebar.js";

export interface BannerProps {
  actions: readonly (Availability & { label: string; onSelect(): void })[];
  message: string;
}

/** Something that has to be decided before going on, in sight on whatever page the person is. */
export function Banner({ actions, message }: BannerProps) {
  return (
    <div className="fault" role="alert">
      <p>{message}</p>
      <div className="ask">
        {actions.map((action, index) => (
          <button
            className={index === 0 ? "button" : "button button-quiet"}
            disabled={!action.enabled}
            key={action.label}
            onClick={action.onSelect}
            title={action.enabled ? undefined : action.reason}
            type="button"
          >
            {action.label}
          </button>
        ))}
      </div>
    </div>
  );
}
