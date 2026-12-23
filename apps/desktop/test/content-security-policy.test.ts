import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const configPath = fileURLToPath(new URL("../src-tauri/tauri.conf.json", import.meta.url));

describe("content security policy", () => {
  it("lets the page run only its own scripts and reach only the native bridge", () => {
    const config = JSON.parse(readFileSync(configPath, "utf8")) as {
      app: { security: { csp: string | null } };
    };
    const directives = config.app.security.csp?.split(";").map((directive) => directive.trim()) ?? [];

    expect(directives).toContain("default-src 'self'");
    expect(directives).toContain("connect-src ipc: http://ipc.localhost");
    expect(config.app.security.csp).not.toMatch(/script-src|unsafe-eval/);
  });
});
