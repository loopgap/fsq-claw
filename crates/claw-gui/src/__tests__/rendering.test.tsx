import { describe, expect, it } from "vitest";
import { looksLikeStandaloneHtml, sanitizeHtmlDocument } from "@/components/chat/MessageBubble";

describe("chat rendering safety", () => {
  it("keeps markdown-style standalone HTML previewable while stripping active capabilities", () => {
    const sanitized = sanitizeHtmlDocument(
      '<section onclick="alert(1)"><script>alert(2)</script><a href="javascript:alert(3)">open</a><p>safe</p></section>',
    );
    expect(sanitized).toContain("<p>safe</p>");
    expect(sanitized).not.toContain("<script");
    expect(sanitized).not.toContain("onclick");
    expect(sanitized).not.toContain("javascript:");
  });

  it("only treats complete HTML-like blocks as standalone previews", () => {
    expect(looksLikeStandaloneHtml("<article><p>Hello</p></article>")).toBe(true);
    expect(looksLikeStandaloneHtml("Use <div> as an example.")).toBe(false);
  });
});
