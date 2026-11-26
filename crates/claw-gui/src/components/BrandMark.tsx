import type { SVGProps } from "react";

interface ClawMarkProps extends Omit<SVGProps<SVGSVGElement>, "title"> {
  size?: number | string;
  label?: string;
}

interface ClawLogoProps {
  compact?: boolean;
  className?: string;
}

/**
 * Claw's identity mark: three controlled arcs around a gated core. The core is
 * drawn as three short bars, the same tick language used for selection,
 * progress and checkpoints across the shell. Monochrome by design so the mark
 * inherits the oxide accent instead of carrying a second brand gradient.
 */
export function ClawMark({ size = 20, label, className, ...props }: ClawMarkProps) {
  return (
    <svg
      {...props}
      width={size}
      height={size}
      viewBox="0 0 48 48"
      fill="none"
      className={className}
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      focusable="false"
    >
      <path
        d="M24 4.5a17.5 17.5 0 0 1 15.15 8.75M39.15 30.75A17.5 17.5 0 0 1 24 39.5M8.85 30.75A17.5 17.5 0 0 1 8.85 13.25"
        stroke="currentColor"
        strokeWidth="3.1"
        strokeLinecap="round"
      />
      <path
        d="M24 10.5 34.25 16v12L24 33.5 13.75 28V16L24 10.5Z"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinejoin="round"
      />
      <path
        d="M19.75 19.5v9M24 18.5v11M28.25 19.5v9"
        stroke="currentColor"
        strokeWidth="2.2"
        strokeLinecap="round"
      />
    </svg>
  );
}

export function ClawLogo({ compact = false, className = "" }: ClawLogoProps) {
  return (
    <div
      className={"flex min-w-0 items-center gap-2.5 " + className}
      role={compact ? "img" : undefined}
      aria-label={compact ? "Claw Kernel" : undefined}
    >
      <span className="brand-mark-frame" aria-hidden="true">
        <ClawMark size={compact ? 22 : 24} />
      </span>
      {!compact && (
        <span className="min-w-0 leading-none">
          <span className="block truncate text-sm font-semibold text-text-primary">Claw Kernel</span>
          <span className="mt-1.5 block truncate font-mono text-[10px] text-text-muted">runtime console</span>
        </span>
      )}
    </div>
  );
}
