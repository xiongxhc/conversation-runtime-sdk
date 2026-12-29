// @vitest-environment jsdom

import { readFileSync } from "node:fs";

import { cleanup, fireEvent, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { loadLook, looks, lookStorageKey, showLook } from "../src/preferences/look.js";
import { button, conversationTurn, FakeSession, localState, memoryStorage, ready, renderApp } from "./support.js";

afterEach(() => {
  cleanup();
  delete document.documentElement.dataset.look;
});

const shown = () => document.documentElement.dataset.look;
const choice = (name: string) => screen.getByRole<HTMLInputElement>("radio", { name });

describe("choosing a look", () => {
  it("colours the app at once and is remembered at the next start", async () => {
    const storage = memoryStorage();
    renderApp({ storage });
    await ready();
    fireEvent.click(button("Appearance"));
    expect(looks.map((look) => choice(look.label).checked)).toEqual([true, false, false]);

    fireEvent.click(choice("Moonstone"));

    expect(shown()).toBe("moonstone");
    expect(choice("Moonstone").checked).toBe(true);
    expect(loadLook(storage)).toBe("moonstone");
  });

  it("is open while a reply comes in", async () => {
    const turn = conversationTurn(1n, "Hello", "Hi", "streaming");
    renderApp({ session: new FakeSession(localState({ activeTurn: turn, turns: [turn] })) });
    await ready();
    fireEvent.click(button("Appearance"));
    fireEvent.click(choice("Dusk rose"));
    expect(shown()).toBe("dusk");
  });

  it("starts with the first look when nothing usable is stored", () => {
    const storage = memoryStorage();
    expect(loadLook(storage)).toBe("natural");
    storage.setItem(lookStorageKey, "celadon");
    expect(loadLook(storage)).toBe("natural");
  });

  it("changes the colours even when the choice cannot be stored", async () => {
    const storage = memoryStorage();
    renderApp({ storage });
    await ready();
    fireEvent.click(button("Appearance"));
    storage.setItem = () => {
      throw new Error("full");
    };
    fireEvent.click(choice("Moonstone"));
    expect(shown()).toBe("moonstone");
  });

  it("puts the look on the page itself", () => {
    showLook("dusk");
    expect(shown()).toBe("dusk");
  });
});

/** The variables of each look, read from the stylesheet. */
const palettes = new Map(
  [...readFileSync("src/styles/looks.css", "utf8").matchAll(/\[data-look="(\w+)"\] \{([^}]*)\}/g)].map(
    ([, id, body]) => [id, new Map([...body!.matchAll(/--([\w-]+): (#[0-9a-f]{6});/g)].map(([, name, value]) => [name!, value!]))],
  ),
);

function contrast(one: string, other: string): number {
  const light = (color: string) => {
    const [red, green, blue] = [1, 3, 5]
      .map((at) => Number.parseInt(color.slice(at, at + 2), 16) / 255)
      .map((part) => part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4);
    return 0.2126 * red! + 0.7152 * green! + 0.0722 * blue!;
  };
  const [dark, bright] = [light(one), light(other)].sort((left, right) => left - right);
  return (bright! + 0.05) / (dark! + 0.05);
}

describe("the colours of a look", () => {
  it("exist for every look, the same ones, and the page starts in the first", () => {
    expect([...palettes.keys()]).toEqual(looks.map((look) => look.id));
    const names = [...palettes.get(looks[0].id)!.keys()];
    expect(names).toHaveLength(24);
    for (const palette of palettes.values()) expect([...palette.keys()]).toEqual(names);
    expect(readFileSync("index.html", "utf8")).toContain(`data-look="${looks[0].id}"`);
  });

  it.each(looks.flatMap((look) => ["light", "dark"].map((theme) => [look.id, theme])))(
    "keep words readable: %s, %s",
    (look, theme) => {
      const color = (name: string) => palettes.get(look!)!.get(`${theme}-${name}`)!;
      for (const [words, behind] of [
        ["ink", "porcelain"], ["ink", "glaze"], ["quiet", "porcelain"], ["quiet", "glaze"], ["quiet", "surface"],
        ["accent", "porcelain"], ["accent", "glaze"], ["on-accent", "accent"],
      ] as const) {
        expect(contrast(color(words), color(behind)), `${words} on ${behind}`).toBeGreaterThanOrEqual(4.5);
      }
    },
  );
});
