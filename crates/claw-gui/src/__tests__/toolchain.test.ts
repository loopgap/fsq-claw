import { describe, expect, it } from "vitest";
import packageJson from "../../package.json";
import globalsCss from "../styles/globals.css?raw";

describe("Tailwind 4 toolchain contract", () => {
  it("uses the CSS-first Vite integration without the legacy config chain", () => {
    expect(packageJson.devDependencies?.tailwindcss).toMatch(/^\^?4\./);
    expect(packageJson.devDependencies?.["@tailwindcss/vite"]).toMatch(/^\^?4\./);
    expect(packageJson.scripts?.build).toContain("check:tailwind4");
    expect(packageJson.scripts?.["check:tailwind4"]).toBe("node scripts/check-tailwind4-output.mjs");
    expect(globalsCss).toContain('@import "tailwindcss";');
    expect(globalsCss).toContain("@theme inline");
    expect(globalsCss).toContain("@custom-variant dark");
    expect(globalsCss).not.toMatch(/^@tailwind\s/m);
    const devDependencies = packageJson.devDependencies as Record<string, string>;
    expect(devDependencies.autoprefixer).toBeUndefined();
    expect(devDependencies.postcss).toBeUndefined();
  });

  it("keeps the runtime-facing theme and interaction tokens", () => {
    for (const token of [
      "--color-claw-500",
      "--color-surface-primary",
      "--color-text-muted",
      "--color-border-primary",
      "--animate-fade-in",
      "--animate-slide-down",
      ".min-h-11",
      ".min-w-11",
    ]) {
      expect(globalsCss).toContain(token);
    }
  });
});
