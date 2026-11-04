import type { SVGProps } from "react";

export type ProductGlyphName =
  | "chat"
  | "run-center"
  | "agents"
  | "context"
  | "worktree"
  | "process"
  | "memory"
  | "tools"
  | "debug"
  | "settings"
  | "provider"
  | "confirmation"
  | "recovery"
  | "audit";

interface ProductGlyphProps extends Omit<SVGProps<SVGSVGElement>, "title"> {
  name: ProductGlyphName;
  size?: number | string;
  label?: string;
}

const common = {
  fill: "none",
  stroke: "currentColor",
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  strokeWidth: 1.7,
};

/** Product-specific navigation/status glyphs. Familiar action icons remain Lucide. */
export function ProductGlyph({ name, size = 18, label, className, ...props }: ProductGlyphProps) {
  return (
    <svg
      {...props}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      className={className}
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      focusable="false"
      {...common}
    >
      {name === "chat" && <><path d="M4.5 5.5h15v10h-9l-5.5 3v-3h-.5Z" /><path d="M8 9h8M8 12h5" /></>}
      {name === "run-center" && <><path d="M5 6.5h14M5 12h14M5 17.5h9" /><circle cx="18" cy="17.5" r="2.5" /></>}
      {name === "agents" && <><circle cx="9" cy="8" r="3" /><circle cx="17" cy="9" r="2.5" /><path d="M3.8 18.5c.6-3 2.2-4.5 5.2-4.5s4.6 1.5 5.2 4.5M14.2 14.5c2.8-.5 4.8.7 5.8 3" /></>}
      {name === "context" && <><path d="m12 4 7.5 4-7.5 4-7.5-4L12 4Z" /><path d="m4.5 12 7.5 4 7.5-4M4.5 16l7.5 4 7.5-4" /></>}
      {name === "worktree" && <><path d="M5 5.5h6l2 2h6v11H5Z" /><path d="M12 7.5v6M12 13.5l-3 2.5M12 13.5l3 2.5" /></>}
      {name === "process" && <><path d="M3.5 13h3l2-5 3.2 9 2.2-6 1.6 2h4" /><path d="M4 4.5h16" opacity="0.45" /></>}
      {name === "memory" && <><ellipse cx="12" cy="6.5" rx="6.5" ry="2.5" /><path d="M5.5 6.5v5c0 1.4 2.9 2.5 6.5 2.5s6.5-1.1 6.5-2.5v-5M5.5 11.5v5c0 1.4 2.9 2.5 6.5 2.5s6.5-1.1 6.5-2.5v-5" /></>}
      {name === "tools" && <><path d="m14.5 5.5 4 4M15.3 4.7a3.4 3.4 0 0 0-3.8 4.6l-6.2 6.2a1.8 1.8 0 1 0 2.5 2.5L14 11.8a3.4 3.4 0 0 0 4.6-3.8l-2 2-2.2-.4-.4-2.2Z" /></>}
      {name === "debug" && <><path d="M8 8.5h8v7a4 4 0 0 1-8 0v-7ZM10 5.5h4M7 11H4.5M19.5 11H17M7 15H4.5M19.5 15H17" /><path d="M10 8.5V6M14 8.5V6" /></>}
      {name === "settings" && <><path d="M12 3.8v2M12 18.2v2M20.2 12h-2M5.8 12h-2M17.8 6.2l-1.4 1.4M7.6 16.4l-1.4 1.4M17.8 17.8l-1.4-1.4M7.6 7.6 6.2 6.2" /><circle cx="12" cy="12" r="3.4" /><circle cx="12" cy="12" r="8.2" opacity="0.45" /></>}
      {name === "provider" && <><path d="M5 8.5h5l2-2h7v9H5Z" /><path d="M8 12h8M8 14.5h4" /></>}
      {name === "confirmation" && <><path d="M12 3.8 19 6.5v5.2c0 4.1-2.7 7.3-7 8.5-4.3-1.2-7-4.4-7-8.5V6.5l7-2.7Z" /><path d="m8.8 12.1 2.1 2.1 4.4-4.4" /></>}
      {name === "recovery" && <><path d="M7.2 7.2A7 7 0 1 1 5 14" /><path d="M7.2 3.8v3.4H3.8" /><path d="M12 9v3.5l2.5 1.5" /></>}
      {name === "audit" && <><path d="M7 4.5h10v15H7Z" /><path d="M9.5 8h5M9.5 11.5h5M9.5 15h2.5" /><path d="m14.8 15.2 1.3 1.3 2.7-2.7" /></>}
    </svg>
  );
}
