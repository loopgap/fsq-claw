import { describe, expect, it } from "vitest";
import globalsCss from "../styles/globals.css?raw";
import navigationSource from "../navigation.ts?raw";
import appSource from "../App.tsx?raw";
import chatPanelSource from "../components/chat/ChatPanel.tsx?raw";
import messageBubbleSource from "../components/chat/MessageBubble.tsx?raw";
import brandMarkSource from "../components/BrandMark.tsx?raw";
import productGlyphSource from "../components/ProductGlyph.tsx?raw";

const guiSources = import.meta.glob(["../**/*.{ts,tsx,css}", "!../**/__tests__/**"], {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;
const fontFiles = import.meta.glob("../../public/fonts/*", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

describe("Claw Control Ledger design contract", () => {
  it("ships locally hosted fonts with a platform fallback", () => {
    expect(globalsCss).toContain("@font-face");
    expect(globalsCss).toContain('font-family: "IBM Plex Sans"');
    expect(globalsCss).toContain('font-family: "IBM Plex Mono"');
    expect(globalsCss).toContain("font-display: swap");
    expect(globalsCss).toContain("Noto Sans SC");
    expect(globalsCss).toContain('url("/fonts/');
    const fonts = [...globalsCss.matchAll(/url\("\/fonts\/([^"/]+\.woff2)"\)/g)];
    expect(fonts.length).toBeGreaterThan(0);
    for (const [, name] of fonts) {
      const source = fontFiles[`../../public/fonts/${name}`];
      expect(source, name).toMatch(/^wOF2/);
      expect(source.length, name).toBeGreaterThan(48);
    }
    expect(fontFiles["../../public/fonts/OFL.txt"]).toContain("SIL OPEN FONT LICENSE");
  });

  it("keeps the semantic OKLCH token layer and a theme-aware focus ring", () => {
    for (const token of [
      "--surface-canvas:",
      "--surface-primary:",
      "--surface-inset:",
      "--text-primary:",
      "--border-primary:",
      "--state-danger:",
      "--focus-ring:",
      "--color-surface-primary: oklch(var(--surface-primary))",
      "--color-text-primary: oklch(var(--text-primary))",
      "--color-border-primary: oklch(var(--border-primary))",
    ]) {
      expect(globalsCss).toContain(token);
    }
    expect(globalsCss).toContain("oklch(");
    expect(globalsCss).toMatch(/\.dark\s*\{[\s\S]*--focus-ring:/);
  });

  it("uses flat industrial surfaces instead of gradients, glow or glass", () => {
    expect(globalsCss).not.toMatch(/linear-gradient\(145deg/);
    expect(globalsCss).not.toMatch(/radial-gradient/);
    expect(globalsCss).not.toContain("backdrop-filter: blur");
    expect(globalsCss).not.toContain("will-change");
    expect(appSource).not.toContain("gradient");
    expect(chatPanelSource).not.toContain("brand-hero-mark");
    expect(chatPanelSource).not.toContain("animate-typing");
    expect(brandMarkSource).not.toContain("Gradient");
  });

  it("keeps a single navigation icon source and consistent glyph stroke", () => {
    expect(navigationSource).not.toContain("lucide-react");
    expect(navigationSource).not.toMatch(/\bicon:/);
    expect(navigationSource).toContain("glyph:");
    expect(productGlyphSource).toContain("strokeWidth: 1.75");
    expect(productGlyphSource).toContain("viewBox=\"0 0 24 24\"");
  });

  it("provides the shared interaction and ledger primitives", () => {
    for (const selector of [
      ".ui-btn",
      ".ui-btn-primary",
      ".ui-btn-danger",
      ".ui-icon-btn",
      ".ui-field",
      ".ui-label",
      ".ui-meta",
      ".ui-panel",
      ".ui-badge",
      ".ui-state-success",
      ".ui-empty",
      ".ui-skeleton",
      ".ledger-row",
      ".meter-band",
      ".gate-ticks",
      ".md-body",
      ".motion-progress",
    ]) {
      expect(globalsCss).toContain(selector);
    }
  });

  it("renders markdown with theme-specific code highlighting", () => {
    expect(messageBubbleSource).toContain("oneDark");
    expect(messageBubbleSource).toContain("oneLight");
    expect(messageBubbleSource).not.toContain("prose-invert");
    expect(messageBubbleSource).toContain("md-body");
  });

  it("never reintroduces broad layout transitions or per-frame hints", () => {
    for (const [path, source] of Object.entries(guiSources)) {
      expect(source, path).not.toContain("transition" + "-all");
      expect(source, path).not.toContain("will-change");
      expect(source, path).not.toMatch(/transition-\[(width|height)\]/);
    }
  });
});
