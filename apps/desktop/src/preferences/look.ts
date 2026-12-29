import type { StorageLike } from "./preferences.js";

/** The colours of the app and of its pearl. `styles/looks.css` holds one block for each. */
export const looks = [
  { id: "natural", label: "Natural" },
  { id: "moonstone", label: "Moonstone" },
  { id: "dusk", label: "Dusk rose" },
] as const;

export type Look = (typeof looks)[number]["id"];

export const lookStorageKey = "conversation-desktop.look";

export function loadLook(storage: StorageLike): Look {
  try {
    const stored = storage.getItem(lookStorageKey);
    return looks.find((look) => look.id === stored)?.id ?? looks[0].id;
  } catch {
    return looks[0].id;
  }
}

/** Colours the whole app. It is kept for the next start when the storage allows it. */
export function chooseLook(storage: StorageLike, look: Look): void {
  showLook(look);
  try {
    storage.setItem(lookStorageKey, look);
  } catch {
    // The colours still change now; only the next start will not know them.
  }
}

export function showLook(look: Look): void {
  document.documentElement.dataset.look = look;
}
