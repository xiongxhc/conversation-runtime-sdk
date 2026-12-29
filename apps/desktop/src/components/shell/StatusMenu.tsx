import { useEffect, useId, useRef, useState } from "react";

import { Icon } from "../Icon.js";
import type { Availability } from "./Sidebar.js";

export interface StatusReading {
  label: string;
  value: string;
  action?: { label: string; onSelect(): void };
}

export interface StatusMenuProps {
  /** Something stopped working. The chat says what; this says where to look. */
  attention: boolean;
  /** Every part the runtime reported runs on this Mac. */
  local: boolean;
  readings: readonly StatusReading[];
  changeSetup: Availability & { onSelect(): void };
  turnOff: Availability & { onSelect(): void };
}

export function StatusMenu({ attention, changeSetup, local, readings, turnOff }: StatusMenuProps) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const panelId = useId();

  useEffect(() => {
    if (!open) return;
    const pressOutside = (event: PointerEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      button.current?.focus();
    };
    document.addEventListener("pointerdown", pressOutside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", pressOutside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  const label = attention ? "Needs attention" : local ? "Private" : "Not fully private";
  const reason = [changeSetup, turnOff].find((action) => !action.enabled && action.reason)?.reason;
  return (
    <div
      className="status"
      onBlur={(event) => {
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) setOpen(false);
      }}
      ref={root}
    >
      <button
        aria-controls={open ? panelId : undefined}
        aria-expanded={open}
        className="status-button"
        data-attention={attention || !local || undefined}
        onClick={() => setOpen((current) => !current)}
        ref={button}
        type="button"
      >
        <Icon name={attention || !local ? "warning" : "lock"} />
        {label}
      </button>
      {open ? (
        <div aria-label={label} className="status-panel floating" id={panelId} role="group">
          <h2>
            {attention
              ? "I am not running"
              : local
                ? "Everything stays on this Mac"
                : "Some parts run outside this Mac"}
          </h2>
          <dl>
            {readings.map((reading) => (
              <div key={reading.label}>
                <dt>{reading.label}</dt>
                <dd>
                  {reading.value}
                  {reading.action ? (
                    <button className="button status-action" onClick={reading.action.onSelect} type="button">
                      {reading.action.label}
                    </button>
                  ) : null}
                </dd>
              </div>
            ))}
          </dl>
          <div className="ask">
            <button
              className="button"
              disabled={!changeSetup.enabled}
              onClick={changeSetup.onSelect}
              type="button"
            >
              Change setup
            </button>
            <button
              className="button button-quiet"
              disabled={!turnOff.enabled}
              onClick={turnOff.onSelect}
              type="button"
            >
              Turn off
            </button>
          </div>
          {reason ? <p className="quiet status-reason">{reason}</p> : null}
        </div>
      ) : null}
    </div>
  );
}
