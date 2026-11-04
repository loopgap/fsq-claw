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
 * Claw's identity mark: a guarded runtime core surrounded by three controlled
 * arcs. It is inline SVG so the shell, empty states, and status surfaces share
 * one crisp vector language at every scale.
 */
export function ClawMark({ size = 24, label, className, ...props }: ClawMarkProps) {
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
        fill="currentColor"
        fillOpacity="0.1"
        stroke="currentColor"
        strokeWidth="1.65"
        strokeLinejoin="round"
      />
      <path d="m24 16.2 4.7 2.6v5.4L24 26.8l-4.7-2.6v-5.4l4.7-2.6Z" fill="currentColor" />
      <circle cx="24" cy="21.5" r="1.45" fill="currentColor" fillOpacity="0.72" />
      <path d="M10.25 21.4h3.1M34.65 26.6h3.1" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" opacity="0.72" />
    </svg>
  );
}

export function ClawLogo({ compact = false, className = "" }: ClawLogoProps) {
  return (
    <div
      className={`flex min-w-0 items-center gap-2.5 ${className}`}
      role={compact ? "img" : undefined}
      aria-label={compact ? "Claw Kernel" : undefined}
    >
      <span className="brand-mark-frame" aria-hidden="true">
        <ClawMark size={compact ? 24 : 26} />
      </span>
      {!compact && (
        <span className="min-w-0 leading-none">
          <span className="block truncate text-[13px] font-semibold tracking-[0.02em] text-text-primary">Claw Kernel</span>
          <span className="mt-1 block truncate text-[9px] font-medium uppercase tracking-[0.14em] text-text-muted">Runtime</span>
        </span>
      )}
    </div>
  );
}
